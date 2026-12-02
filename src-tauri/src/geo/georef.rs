//! How a raster maps pixels to the ground: an affine geotransform, or an RPC
//! model projected against a DEM or constant height. Tiles, bounds and pixel
//! queries share one RPC transformer per file and elevation setting.

use crate::geo::dataset_cache::Raster;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};
use terrio::ops::rpc::{DemInterpolation, RpcOptions, RpcTransformer};

/// Pixel-to-ground model used to place a raster on the map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeorefMethod {
    /// Affine geotransform (+ optional projection).
    GeoTransform,
    /// Rational Polynomial Coefficients, projected on the fly against a DEM or constant height.
    Rpc,
    /// No usable georeferencing; displayed in synthetic pixel coordinates.
    #[default]
    None,
}

fn is_identity(gt: &[f64; 6]) -> bool {
    gt[0].abs() < 1e-10
        && (gt[1] - 1.0).abs() < 1e-10
        && gt[2].abs() < 1e-10
        && gt[3].abs() < 1e-10
        && gt[4].abs() < 1e-10
        && ((gt[5] + 1.0).abs() < 1e-10 || (gt[5] - 1.0).abs() < 1e-10)
}

/// Whether the raster carries a real geotransform: one stored in the file
/// that is not the identity, or any stored one when the raster has a CRS.
pub fn has_geotransform(raster: &Raster) -> bool {
    let lazy = &raster.lazy;
    lazy.geotransform_present() && (!is_identity(&lazy.geo_transform()) || !lazy.crs().is_unknown())
}

/// Whether the raster exposes an RPC model (embedded, .RPB or _RPC.TXT sidecar).
pub fn has_rpc(raster: &Raster) -> bool {
    raster.shared().rpc.is_some()
}

/// Pick the georeferencing model. A real geotransform wins over RPC, matching
/// gdalwarp's default precedence.
pub fn georef_method(raster: &Raster) -> GeorefMethod {
    if has_geotransform(raster) {
        GeorefMethod::GeoTransform
    } else if has_rpc(raster) {
        GeorefMethod::Rpc
    } else {
        GeorefMethod::None
    }
}

/// Constant height (meters above ellipsoid) used to intersect RPC rays with the
/// ground. The model's HEIGHT_OFF is the scene's mean height, which is a far
/// better default than 0 for anything above sea level.
pub fn rpc_default_height(raster: &Raster) -> Option<f64> {
    raster
        .shared()
        .rpc
        .as_ref()
        .map(|rpc| rpc.height_off)
        .filter(|h| h.is_finite())
}

/// User-chosen terrain for RPC orthorectification.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RpcElevation {
    /// DEM raster sampled for per-pixel heights. Cells it doesn't cover fall
    /// back to `height` (or the model's HEIGHT_OFF).
    pub dem_path: Option<String>,
    /// Constant height override in meters; replaces HEIGHT_OFF.
    pub height: Option<f64>,
    /// Added to every DEM height, e.g. the geoid undulation for DEMs whose
    /// heights are above the geoid (RPC expects ellipsoidal heights).
    #[serde(default)]
    pub dem_height_offset: Option<f64>,
}

/// Elevation settings keyed by raster path, so every pooled handle of a file
/// (and every layer showing it) uses the same terrain.
static RPC_ELEVATION: LazyLock<RwLock<HashMap<String, RpcElevation>>> =
    LazyLock::new(Default::default);

pub fn set_rpc_elevation(path: &str, elevation: RpcElevation) {
    let mut map = RPC_ELEVATION.write().unwrap();
    if elevation == RpcElevation::default() {
        map.remove(path);
    } else {
        map.insert(path.to_string(), elevation);
    }
}

pub fn get_rpc_elevation(path: &str) -> RpcElevation {
    RPC_ELEVATION
        .read()
        .unwrap()
        .get(path)
        .cloned()
        .unwrap_or_default()
}

/// RPC transformer options for a raster's elevation settings.
fn rpc_options(raster: &Raster, elevation: &RpcElevation) -> RpcOptions {
    let height = elevation.height.or_else(|| rpc_default_height(raster));
    match &elevation.dem_path {
        // With a DEM, the transformer adds `height` to every DEM height, so it
        // carries only the DEM's datum offset; the constant height is just the
        // fill value outside the DEM.
        Some(dem) => RpcOptions {
            dem: Some(dem.clone()),
            dem_interpolation: DemInterpolation::Bilinear,
            height: elevation.dem_height_offset,
            dem_missing_value: height,
            ..Default::default()
        },
        None => RpcOptions {
            height,
            ..Default::default()
        },
    }
}

/// An RPC raster's transformer (which holds the lazily read DEM) and its
/// footprint, for one elevation setting. Shared by a file's pooled handles.
pub struct RpcModel {
    elevation: RpcElevation,
    transformer: Arc<RpcTransformer>,
    bounds: Option<[f64; 4]>,
}

/// Run `f` with the raster's RPC model, rebuilding it when the elevation
/// settings changed since it was built.
fn with_rpc_model<R>(
    raster: &Raster,
    f: impl FnOnce(&mut RpcModel) -> Result<R, String>,
) -> Result<R, String> {
    let rpc = raster
        .shared()
        .rpc
        .as_ref()
        .ok_or("Raster has no RPC model")?;
    let elevation = get_rpc_elevation(raster.path());
    let mut slot = raster.shared().rpc_model.lock().unwrap();
    if slot.as_ref().is_none_or(|m| m.elevation != elevation) {
        let transformer = RpcTransformer::new(rpc, &rpc_options(raster, &elevation))
            .map_err(|e| format!("Failed to create RPC transformer: {}", e))?;
        *slot = Some(RpcModel {
            elevation,
            transformer: Arc::new(transformer),
            bounds: None,
        });
    }
    f(slot.as_mut().expect("model built above"))
}

/// The raster's RPC transformer for its current elevation settings.
pub fn rpc_transformer(raster: &Raster) -> Result<Arc<RpcTransformer>, String> {
    with_rpc_model(raster, |model| Ok(Arc::clone(&model.transformer)))
}

/// Footprint bbox `[min_lon, min_lat, max_lon, max_lat]` of an RPC raster,
/// sampled densely along the image edges since RPC footprints aren't affine.
pub fn rpc_geo_bounds(raster: &Raster) -> Result<[f64; 4], String> {
    let (w, h) = (raster.width() as f64, raster.height() as f64);
    with_rpc_model(raster, |model| {
        if let Some(bounds) = model.bounds {
            return Ok(bounds);
        }
        const STEPS: usize = 16;
        let mut bbox = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for s in 0..STEPS {
            let t = s as f64 / STEPS as f64;
            let edge_points = [(t * w, 0.0), (w, t * h), (w - t * w, h), (0.0, h - t * h)];
            for (px, ln) in edge_points {
                if let Some((lon, lat)) = model.transformer.to_geo(px, ln, 0.0) {
                    bbox[0] = bbox[0].min(lon);
                    bbox[1] = bbox[1].min(lat);
                    bbox[2] = bbox[2].max(lon);
                    bbox[3] = bbox[3].max(lat);
                }
            }
        }
        if !bbox.iter().all(|v| v.is_finite()) {
            return Err("RPC footprint could not be computed".to_string());
        }
        model.bounds = Some(bbox);
        Ok(bbox)
    })
}

/// Map lon/lat (WGS84) points to fractional pixel/line through the RPC model.
/// Points that fail to invert come back as NaN.
pub fn rpc_lonlat_to_pixel(
    raster: &Raster,
    lons: &mut [f64],
    lats: &mut [f64],
) -> Result<(), String> {
    let transformer = rpc_transformer(raster)?;
    for (lon, lat) in lons.iter_mut().zip(lats.iter_mut()) {
        (*lon, *lat) = transformer
            .to_pixel(*lon, *lat, 0.0)
            .unwrap_or((f64::NAN, f64::NAN));
    }
    Ok(())
}

/// Test fixtures: rasters written to a temporary GeoTIFF, since terrio reads
/// RPC models from files.
#[cfg(test)]
pub(crate) mod fixtures {
    use crate::geo::dataset_cache::Raster;
    use terrio::ops::rpc::Rpc;
    use terrio::raster::RasterData;
    use terrio::{DataType, RasterConfig, RasterDataset, RasterWriteOptions};

    /// A unique path in the temp directory for `name`.
    pub fn temp_path(name: &str) -> String {
        let dir = std::env::temp_dir().join("heimdall-tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{}-{}.tif", name, std::process::id()))
            .to_string_lossy()
            .into_owned()
    }

    /// RPC model that is a plain lon/lat grid: 100×100 pixels of 0.01°, north
    /// up, centered on lon 10, lat 45. Each 1000 m of height shifts samples
    /// +5 px east.
    pub fn synthetic_rpc() -> Rpc {
        let coeffs = |lead: &[f64]| {
            let mut c = [0.0; 20];
            c[..lead.len()].copy_from_slice(lead);
            c
        };
        let items: Vec<(String, String)> = [
            ("LINE_OFF", "50"),
            ("SAMP_OFF", "50"),
            ("LAT_OFF", "45"),
            ("LONG_OFF", "10"),
            ("HEIGHT_OFF", "0"),
            ("LINE_SCALE", "50"),
            ("SAMP_SCALE", "50"),
            ("LAT_SCALE", "0.5"),
            ("LONG_SCALE", "0.5"),
            ("HEIGHT_SCALE", "1000"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .chain(
            [
                // Coefficient order: 1, L(lon), P(lat), H, ...
                ("LINE_NUM_COEFF", coeffs(&[0.0, 0.0, -1.0])),
                ("LINE_DEN_COEFF", coeffs(&[1.0])),
                ("SAMP_NUM_COEFF", coeffs(&[0.0, 1.0, 0.0, 0.1])),
                ("SAMP_DEN_COEFF", coeffs(&[1.0])),
            ]
            .iter()
            .map(|(k, c)| {
                let text = c.iter().map(f64::to_string).collect::<Vec<_>>().join(" ");
                (k.to_string(), text)
            }),
        )
        .collect();
        Rpc::from_metadata(&items).unwrap()
    }

    /// Write `ds` as a GeoTIFF (with `rpc`, if any) and open it.
    pub fn write_and_open(name: &str, ds: &RasterDataset, rpc: Option<&Rpc>) -> Raster {
        let path = temp_path(name);
        let mut options = RasterWriteOptions {
            rpc: rpc.map(Rpc::to_tiff_tag).unwrap_or_default(),
            ..Default::default()
        };
        if ds.geotransform_present == Some(false) {
            options
                .creation_options
                .push(("GEOREFERENCED".to_string(), "NO".to_string()));
        }
        terrio::write_raster_dataset(ds, &path, &options).unwrap();
        Raster::open(&path).unwrap()
    }

    /// In-memory raster of `bands` band-major f64 planes, without georeferencing.
    pub fn f64_dataset(w: usize, h: usize, planes: Vec<f64>, nodata: Option<f64>) -> RasterDataset {
        let bands = planes.len() / (w * h);
        let config = RasterConfig {
            cols: w,
            rows: h,
            bands,
            data_type: DataType::F64,
            nodata: nodata.unwrap_or(-9999.0),
            ..Default::default()
        };
        let raster = terrio::Raster::from_data_native(config, RasterData::F64(planes)).unwrap();
        let mut ds = RasterDataset::new(raster, nodata.is_some());
        // No geotransform until a test sets one (else the writer stores a pixel grid).
        ds.geotransform_present = Some(false);
        ds
    }

    /// In-memory raster of u16 bands, with optional per-band nodata.
    pub fn mem_raster(w: usize, h: usize, bands: &[Vec<u16>], nodata: &[Option<f64>]) -> Raster {
        let config = terrio::RasterConfig {
            cols: w,
            rows: h,
            bands: bands.len(),
            data_type: terrio::DataType::U16,
            ..Default::default()
        };
        let planes = bands.concat();
        let data = terrio::raster::RasterData::U16(planes);
        let raster = terrio::Raster::from_data_native(config, data).unwrap();
        let mut ds = terrio::RasterDataset::new(raster, false);
        ds.band_nodata = (0..bands.len())
            .map(|i| nodata.get(i).copied().flatten())
            .collect();
        Raster::from_lazy(terrio::LazyRaster::from(ds), "mem", None)
    }

    /// 100×100 raster (every pixel 7) whose only georeferencing is the RPC model.
    pub fn synthetic_rpc_raster(name: &str) -> Raster {
        let ds = f64_dataset(100, 100, vec![7.0; 100 * 100], None);
        write_and_open(name, &ds, Some(&synthetic_rpc()))
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn test_detects_rpc_when_no_geotransform() {
        let r = synthetic_rpc_raster("detects-rpc");
        assert!(has_rpc(&r));
        assert_eq!(georef_method(&r), GeorefMethod::Rpc);
    }

    #[test]
    fn test_geotransform_wins_over_rpc() {
        let mut ds = f64_dataset(100, 100, vec![7.0; 100 * 100], None);
        ds.set_geo_transform([9.5, 0.01, 0.0, 45.5, 0.0, -0.01]);
        let r = write_and_open("gt-wins", &ds, Some(&synthetic_rpc()));
        assert_eq!(georef_method(&r), GeorefMethod::GeoTransform);
    }

    #[test]
    fn test_no_georeferencing() {
        let ds = f64_dataset(10, 10, vec![1.0; 100], None);
        let r = write_and_open("no-georef", &ds, None);
        assert_eq!(georef_method(&r), GeorefMethod::None);
    }

    #[test]
    fn test_rpc_geo_bounds() {
        let b = rpc_geo_bounds(&synthetic_rpc_raster("rpc-bounds")).unwrap();
        let expected = [9.495, 44.505, 10.495, 45.505];
        for (got, want) in b.iter().zip(expected) {
            assert!(
                (got - want).abs() < 1e-3,
                "bounds {:?} != {:?}",
                b,
                expected
            );
        }
    }

    #[test]
    fn test_rpc_lonlat_to_pixel() {
        let r = synthetic_rpc_raster("rpc-lonlat");
        let mut lons = [10.0, 9.75];
        let mut lats = [45.0, 45.25];
        rpc_lonlat_to_pixel(&r, &mut lons, &mut lats).unwrap();
        // +0.5: RPC addresses pixel centers, pixel space addresses corners.
        assert!((lons[0] - 50.5).abs() < 1e-3 && (lats[0] - 50.5).abs() < 1e-3);
        assert!((lons[1] - 25.5).abs() < 1e-3 && (lats[1] - 25.5).abs() < 1e-3);
    }

    /// Sample/line of lon 10, lat 45 under the raster's current elevation.
    fn center_pixel(r: &Raster) -> (f64, f64) {
        let (mut xs, mut ys) = ([10.0], [45.0]);
        rpc_lonlat_to_pixel(r, &mut xs, &mut ys).unwrap();
        (xs[0], ys[0])
    }

    #[test]
    fn test_rpc_height_override_and_cached_model() {
        let r = synthetic_rpc_raster("rpc-height");
        let west_edge = |r: &Raster| rpc_geo_bounds(r).unwrap()[0];
        assert!((center_pixel(&r).0 - 50.5).abs() < 1e-3);
        let flat_west = west_edge(&r);

        // Raising the terrain shifts samples east, so the footprint moves west.
        set_rpc_elevation(
            r.path(),
            RpcElevation {
                height: Some(1000.0),
                ..Default::default()
            },
        );
        let (x, y) = center_pixel(&r);
        assert!((x - 55.5).abs() < 1e-3, "x = {}", x);
        assert!((y - 50.5).abs() < 1e-3, "y = {}", y);
        assert!((west_edge(&r) - (flat_west - 0.05)).abs() < 1e-3);

        set_rpc_elevation(r.path(), RpcElevation::default());
        assert!((center_pixel(&r).0 - 50.5).abs() < 1e-3);
        assert!((west_edge(&r) - flat_west).abs() < 1e-9);
    }

    #[test]
    fn test_rpc_dem() {
        // Flat 2000 m DEM over the footprint's west half only.
        let mut dem = f64_dataset(50, 100, vec![2000.0; 50 * 100], None);
        dem.set_geo_transform([9.4, 0.012, 0.0, 45.6, 0.0, -0.012]);
        dem.raster.crs = terrio::crs::SpatialRef::from_epsg(4326)
            .unwrap()
            .to_crs_info();
        let dem_path = temp_path("rpc-dem-heights");
        terrio::write_raster_dataset(&dem, &dem_path, &Default::default()).unwrap();

        let r = synthetic_rpc_raster("rpc-dem");
        set_rpc_elevation(
            r.path(),
            RpcElevation {
                dem_path: Some(dem_path),
                height: Some(1000.0),
                dem_height_offset: None,
            },
        );

        // Inside the DEM: 2000 m → +10 px.
        let (mut xs, mut ys) = ([9.75], [45.0]);
        rpc_lonlat_to_pixel(&r, &mut xs, &mut ys).unwrap();
        assert!((xs[0] - 35.5).abs() < 1e-3, "x = {}", xs[0]);

        // Outside the DEM: falls back to the 1000 m height → +5 px.
        let (mut xs, mut ys) = ([10.3], [45.0]);
        rpc_lonlat_to_pixel(&r, &mut xs, &mut ys).unwrap();
        assert!((xs[0] - 85.5).abs() < 1e-3, "x = {}", xs[0]);

        set_rpc_elevation(r.path(), RpcElevation::default());
    }
}

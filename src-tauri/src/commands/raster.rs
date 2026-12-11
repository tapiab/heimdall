#![allow(clippy::too_many_arguments)]

use crate::geo::analysis::{self, RegionStatistics};
use crate::geo::band_info::{self, BandInfo, SourceGroup};
use crate::geo::dataset_cache::{DatasetCache, Raster};
use crate::geo::georef::{self, GeorefMethod};
use crate::geo::image_stats::{self, ImageStatistics, Percentiles};
use crate::geo::tile_extractor::{
    extract_raw_pixel_tile, extract_raw_tile, lonlat_bbox, native_corners, TileRequest,
    TileResampling,
};
use crate::geo::{online_dem, overview};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::ipc::Response;
use tauri::{AppHandle, Emitter, State};
use terrio::crs::{SpatialRef, Transformer};
use terrio::DataType;

static FIRST_TILE_LOGGED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize, Deserialize)]
pub struct RasterMetadata {
    pub id: String,
    pub path: String,
    pub width: usize,
    pub height: usize,
    pub bands: usize,
    pub bounds: [f64; 4], // [minx, miny, maxx, maxy] in EPSG:4326 or pixel coords
    pub native_bounds: [f64; 4], // bounds in native CRS
    pub projection: String,
    pub pixel_size: [f64; 2],
    pub nodata: Option<f64>,
    pub band_stats: Vec<BandStats>, // Stats for each band
    pub is_georeferenced: bool,     // true if image has valid geotransform/projection or RPC
    #[serde(default)]
    pub georef_method: GeorefMethod, // how pixels are placed on the map
    #[serde(default)]
    pub rpc_default_height: Option<f64>, // RPC HEIGHT_OFF, used when no DEM/override is set
    #[serde(default)]
    pub suggest_overviews: bool, // large local raster without overviews: offer to build them
    #[serde(default)]
    pub rgb_bands: Option<[usize; 3]>, // 1-indexed true colour bands: tagged Red/Green/Blue, else by wavelength
    #[serde(default)]
    pub band_info: Vec<BandInfo>, // label and wavelength of each band, in band order
    #[serde(default)]
    pub sources: Vec<SourceGroup>, // a VRT's bands grouped by source file, when there are 2+ files
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BandStats {
    pub band: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub std_dev: f64,
    /// Bits used by unsigned integer samples (NBITS metadata, else the data
    /// type size); `None` for signed and floating-point bands.
    #[serde(default)]
    pub significant_bits: Option<u32>,
}

/// Bits used by an unsigned integer band (1-indexed), from NBITS (e.g. 12 or
/// 14-bit data in 16-bit containers) or the data type size.
pub(crate) fn significant_bits(raster: &Raster, band: usize) -> Option<u32> {
    let type_bits = match raster.lazy.band_data_type(band) {
        DataType::U8 => 8,
        DataType::U16 => 16,
        DataType::U32 => 32,
        DataType::U64 => 64,
        _ => return None,
    };
    let nbits = raster
        .lazy
        .band_metadata_item(band, "NBITS", "IMAGE_STRUCTURE")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .or_else(|| raster.lazy.sample_bits().map(u32::from))
        .filter(|&n| n > 0 && n <= type_bits);
    Some(nbits.unwrap_or(type_bits))
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HistogramData {
    pub band: usize,
    pub min: f64,
    pub max: f64,
    pub bin_count: usize,
    pub counts: Vec<u64>,
    pub bin_edges: Vec<f64>,
    /// Percentiles of the same sample, for stretch presets
    pub percentiles: Option<Percentiles>,
}

/// Compute histogram bins from raw pixel values
/// Returns (counts, bin_edges)
pub fn compute_histogram_bins(
    values: &[f64],
    min: f64,
    max: f64,
    bin_count: usize,
    nodata: Option<f64>,
) -> (Vec<u64>, Vec<f64>) {
    let mut counts = vec![0u64; bin_count];
    let range = max - min;

    if range > 0.0 {
        for &value in values {
            // Skip nodata values
            if let Some(nd) = nodata {
                if (value - nd).abs() < 1e-10 {
                    continue;
                }
            }

            if value >= min && value <= max {
                let bin_idx = ((value - min) / range * (bin_count - 1) as f64).floor() as usize;
                let bin_idx = bin_idx.min(bin_count - 1);
                counts[bin_idx] += 1;
            }
        }
    } else {
        // All values are the same - count non-nodata values
        let valid_count = if let Some(nd) = nodata {
            values.iter().filter(|&&v| (v - nd).abs() >= 1e-10).count()
        } else {
            values.len()
        };
        counts[0] = valid_count as u64;
    }

    // Compute bin edges
    let bin_width = range / bin_count as f64;
    let bin_edges: Vec<f64> = (0..=bin_count)
        .map(|i| min + i as f64 * bin_width)
        .collect();

    (counts, bin_edges)
}

/// Bounds in the native CRS of the four pixel corners, including shear
/// terms, so rotated rasters yield a bbox covering all four actual corners.
fn calculate_native_bounds(raster: &Raster) -> [f64; 4] {
    let corners = native_corners(raster);
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for (x, y) in corners {
        b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
    b
}

/// Transform native bounds to EPSG:4326 `[minLon, minLat, maxLon, maxLat]`.
fn transform_bounds_to_4326(raster: &Raster, native: [f64; 4]) -> Result<[f64; 4], String> {
    let corners = [
        (native[0], native[1]),
        (native[2], native[1]),
        (native[0], native[3]),
        (native[2], native[3]),
    ];
    lonlat_bbox(&raster.lazy.crs(), &corners)
}

/// Bands tagged Red, Green and Blue by their color interpretation, in that
/// order (1-indexed). `None` unless all three are tagged: a multispectral file
/// often stores them out of order (e.g. B, G, R after an untagged band).
pub(crate) fn tagged_rgb_bands(raster: &Raster) -> Option<[usize; 3]> {
    let find =
        |wanted: &str| (1..=raster.band_count()).find(|&i| raster.color_interp(i) == Some(wanted));
    Some([find("Red")?, find("Green")?, find("Blue")?])
}

/// Approximate min/max of a 1-indexed band: stored statistics, else an
/// overview, else sampled blocks (GDAL's approximate ComputeRasterMinMax).
fn band_min_max(raster: &mut Raster, band: usize) -> Result<(f64, f64), String> {
    raster
        .lazy
        .approx_min_max(band)
        .map_err(|e| format!("Failed to compute statistics: {}", e))?
        .ok_or_else(|| format!("Band {} has no valid pixels", band))
}

/// Stats of a band, with mean and std_dev estimated from min/max.
fn band_stats(raster: &mut Raster, band: usize) -> Result<BandStats, String> {
    let (min, max) = band_min_max(raster, band)?;
    Ok(BandStats {
        band,
        min,
        max,
        mean: (min + max) / 2.0,
        std_dev: (max - min) / 4.0,
        significant_bits: significant_bits(raster, band),
    })
}

/// Statistics for every band, one entry per band in band order: the frontend
/// indexes them by position. A band whose min/max can't be computed (no valid
/// pixel in the sample, read error) gets its data type range instead of being
/// dropped, which shifted every later band's stats onto the wrong band.
fn compute_band_stats(raster: &mut Raster) -> Vec<BandStats> {
    (1..=raster.band_count())
        .map(|band| {
            band_stats(raster, band).unwrap_or_else(|e| {
                tracing::warn!("Band {} statistics: {}", band, e);
                let significant_bits = significant_bits(raster, band);
                let max = significant_bits.map_or(1.0, |bits| 2f64.powi(bits as i32) - 1.0);
                BandStats {
                    band,
                    min: 0.0,
                    max,
                    mean: max / 2.0,
                    std_dev: max / 4.0,
                    significant_bits,
                }
            })
        })
        .collect()
}

/// Open a raster file and return metadata
#[tauri::command]
pub async fn open_raster(
    path: String,
    state: State<'_, DatasetCache>,
) -> Result<RasterMetadata, String> {
    let id = uuid::Uuid::new_v4().to_string();
    let (raster, metadata) = tokio::task::spawn_blocking(move || {
        let mut raster =
            Raster::open(&path).map_err(|e| format!("Failed to open raster: {}", e))?;
        let metadata = raster_metadata(&mut raster, id, path)?;
        Ok::<_, String>((raster, metadata))
    })
    .await
    .map_err(|e| e.to_string())??;
    state.add(metadata.id.clone(), raster);
    Ok(metadata)
}

/// Re-read a raster layer's file from disk: replace its open handles (tiles in
/// flight finish on the old ones) and return fresh metadata under the same id.
#[tauri::command]
pub async fn reload_raster(
    id: String,
    state: State<'_, DatasetCache>,
) -> Result<RasterMetadata, String> {
    let path = state.get_path(&id).ok_or("Dataset not found")?;
    let (raster, metadata) = tokio::task::spawn_blocking(move || {
        let mut raster =
            Raster::open(&path).map_err(|e| format!("Failed to reopen raster: {}", e))?;
        let metadata = raster_metadata(&mut raster, id, path)?;
        Ok::<_, String>((raster, metadata))
    })
    .await
    .map_err(|e| e.to_string())??;
    state.add(metadata.id.clone(), raster);
    Ok(metadata)
}

/// Metadata of an open raster, as returned to the frontend.
fn raster_metadata(
    raster: &mut Raster,
    id: String,
    path: String,
) -> Result<RasterMetadata, String> {
    let band_stats = compute_band_stats(raster);
    raster_metadata_with_stats(raster, id, path, band_stats)
}

/// `raster_metadata` with band statistics computed by the caller.
pub(crate) fn raster_metadata_with_stats(
    raster: &mut Raster,
    id: String,
    path: String,
    band_stats: Vec<BandStats>,
) -> Result<RasterMetadata, String> {
    let (width, height) = (raster.width(), raster.height());
    let bands = raster.band_count();
    let method = georef::georef_method(raster);
    let georeferenced = method != GeorefMethod::None;

    let (bounds, native_bounds, pixel_size) = if method == GeorefMethod::Rpc {
        // RPC footprint is already lon/lat; pixel size is an approximate GSD in degrees.
        let bounds = georef::rpc_geo_bounds(raster)?;
        let pixel_size = [
            (bounds[2] - bounds[0]) / width as f64,
            (bounds[3] - bounds[1]) / height as f64,
        ];
        (bounds, bounds, pixel_size)
    } else if georeferenced {
        let native_bounds = calculate_native_bounds(raster);
        let bounds = transform_bounds_to_4326(raster, native_bounds)?;
        let gt = raster.lazy.geo_transform();
        (bounds, native_bounds, [gt[1].abs(), gt[5].abs()])
    } else {
        // Non-georeferenced: use pixel coordinates
        let pixel_bounds = [0.0, 0.0, width as f64, height as f64];
        (pixel_bounds, pixel_bounds, [1.0, 1.0])
    };

    let projection = raster.lazy.crs().to_wkt().unwrap_or_default();
    let nodata = raster.band_nodata(1);

    let (band_info, mut sources) = band_info::describe_bands(raster);
    if method == GeorefMethod::GeoTransform {
        for source in &mut sources {
            source.bounds = transform_bounds_to_4326(raster, source.native_bounds)?;
        }
    } else {
        sources.clear();
    }
    // One sensor's bands, or a file whose bands carry wavelengths: true colour
    // by wavelength. A stack of several sensors has no single true colour.
    let rgb_bands = tagged_rgb_bands(raster).or_else(|| {
        sources
            .is_empty()
            .then(|| band_info::pick_rgb(&band_info, &(1..=bands).collect::<Vec<_>>()))
            .flatten()
    });

    Ok(RasterMetadata {
        id,
        width,
        height,
        bands,
        bounds,
        native_bounds,
        projection,
        pixel_size,
        nodata,
        band_stats,
        is_georeferenced: georeferenced,
        georef_method: method,
        rpc_default_height: georef::rpc_default_height(raster),
        suggest_overviews: overview::should_suggest_overviews(raster, &path),
        rgb_bands,
        band_info,
        sources,
        path,
    })
}

/// Set the terrain used to project an RPC raster: a DEM file, a constant
/// height override, or neither (back to the model's HEIGHT_OFF). Returns the
/// recomputed EPSG:4326 footprint, which moves with the terrain.
#[tauri::command]
pub async fn set_rpc_elevation(
    id: String,
    dem_path: Option<String>,
    height: Option<f64>,
    dem_height_offset: Option<f64>,
    state: State<'_, DatasetCache>,
) -> Result<[f64; 4], String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || {
        if height
            .into_iter()
            .chain(dem_height_offset)
            .any(|h| !h.is_finite())
        {
            return Err("Heights must be finite numbers".to_string());
        }
        let dem_path = dem_path.filter(|p| !p.trim().is_empty());
        if let Some(dem) = &dem_path {
            let dem_raster = Raster::open(dem).map_err(|e| format!("Failed to open DEM: {}", e))?;
            if !georef::has_geotransform(&dem_raster) {
                return Err("DEM has no georeferencing".to_string());
            }
        }

        let guard = pool.checkout();
        if georef::georef_method(&guard) != GeorefMethod::Rpc {
            return Err("Layer is not projected with RPC".to_string());
        }

        let path = pool.path().to_string();
        let previous = georef::get_rpc_elevation(&path);
        georef::set_rpc_elevation(
            &path,
            georef::RpcElevation {
                dem_path,
                height,
                dem_height_offset,
            },
        );
        georef::rpc_geo_bounds(&guard).inspect_err(|_| {
            georef::set_rpc_elevation(&path, previous);
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Online DEM applied to an RPC layer.
#[derive(Clone, Serialize)]
pub struct OnlineDem {
    /// Local VRT mosaicking the remote tiles; pass back as `dem_path`.
    pub dem_path: String,
    /// Geoid undulation added to DEM heights; `None` if it couldn't be looked
    /// up (offline PROJ grid), leaving heights ~tens of meters low/high.
    pub dem_height_offset: Option<f64>,
    /// EPSG:4326 footprint with the DEM applied.
    pub bounds: [f64; 4],
}

/// Project an RPC layer against Copernicus GLO-30, fetched on demand. Keeps the
/// layer's constant height (if any) as the fill outside DEM coverage.
#[tauri::command]
pub async fn use_online_dem(
    id: String,
    height: Option<f64>,
    state: State<'_, DatasetCache>,
) -> Result<OnlineDem, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || {
        let path = pool.path().to_string();
        let guard = pool.checkout();
        if georef::georef_method(&guard) != GeorefMethod::Rpc {
            return Err("Layer is not projected with RPC".to_string());
        }

        // Footprint at the model's mean height: good enough to pick DEM tiles.
        let previous = georef::get_rpc_elevation(&path);
        georef::set_rpc_elevation(&path, georef::RpcElevation::default());
        let flat = georef::rpc_geo_bounds(&guard);
        georef::set_rpc_elevation(&path, previous.clone());
        let flat = flat?;

        let dem_path = online_dem::copernicus_vrt_for(flat)?;
        let center = ((flat[0] + flat[2]) / 2.0, (flat[1] + flat[3]) / 2.0);
        let dem_height_offset = online_dem::egm2008_undulation(center.0, center.1)
            .inspect_err(|e| eprintln!("[RPC] {}; DEM heights left geoid-relative", e))
            .ok();

        georef::set_rpc_elevation(
            &path,
            georef::RpcElevation {
                dem_path: Some(dem_path.clone()),
                height,
                dem_height_offset,
            },
        );
        match georef::rpc_geo_bounds(&guard) {
            Ok(bounds) => Ok(OnlineDem {
                dem_path,
                dem_height_offset,
                bounds,
            }),
            Err(e) => {
                georef::set_rpc_elevation(&path, previous);
                Err(e)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Clone, Serialize)]
struct OverviewProgress {
    id: String,
    progress: f64,
}

/// Build external overviews (`.ovr` next to the file) for a raster layer, then
/// reopen its handles so tiles start reading them. Emits `overview-progress`.
#[tauri::command]
pub async fn build_overviews(
    id: String,
    app: AppHandle,
    state: State<'_, DatasetCache>,
) -> Result<(), String> {
    let path = state.get_path(&id).ok_or("Dataset not found")?;
    let event_id = id.clone();
    tokio::task::spawn_blocking(move || {
        let mut last = -1.0;
        overview::build_external_overviews(&path, |progress| {
            // terrio reports per block; ~100 events is plenty for a progress bar.
            if progress - last >= 0.01 || progress >= 1.0 {
                last = progress;
                let _ = app.emit(
                    "overview-progress",
                    OverviewProgress {
                        id: event_id.clone(),
                        progress,
                    },
                );
            }
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    state.reopen(&id)
}

/// Get raw samples for one tile, for the frontend to stretch and colorize.
///
/// The body is little-endian `f32`, band-sequential, 256×256 per band, with
/// `NaN` for nodata and pixels outside the raster. An empty body means the
/// tile misses the raster. `pixel` selects the synthetic pixel coordinates used
/// for non-georeferenced images. `resampling` picks the kernel (default
/// Lanczos3).
#[tauri::command]
pub async fn get_raw_tile(
    id: String,
    x: i32,
    y: i32,
    z: u8,
    bands: Vec<i32>,
    pixel: bool,
    resampling: Option<TileResampling>,
    state: State<'_, DatasetCache>,
) -> Result<Response, String> {
    if bands.is_empty() {
        return Err("No bands requested".to_string());
    }
    if !FIRST_TILE_LOGGED.swap(true, Ordering::Relaxed) {
        let path = state.get_path(&id).unwrap_or_default();
        println!(
            "[TILE] First tile request: z={} x={} y={} bands={:?} path={}",
            z, x, y, bands, path
        );
    }
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    let bytes = tokio::task::spawn_blocking(move || {
        let mut guard = pool.checkout();
        let request = TileRequest {
            x,
            y,
            z,
            tile_size: 256,
            resampling: resampling.unwrap_or_default(),
        };
        let samples = if pixel {
            extract_raw_pixel_tile(&mut guard, &request, &bands)?
        } else {
            extract_raw_tile(&mut guard, &request, &bands)?
        };
        Ok::<_, String>(
            samples
                .map(|s| s.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())
                .unwrap_or_default(),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(Response::new(bytes))
}

/// Get statistics for a band
#[tauri::command]
pub async fn get_raster_stats(
    id: String,
    band: i32,
    state: State<'_, DatasetCache>,
) -> Result<BandStats, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || band_stats(&mut pool.checkout(), band as usize))
        .await
        .map_err(|e| e.to_string())?
}

/// Get histogram for a band
#[tauri::command]
pub async fn get_histogram(
    id: String,
    band: i32,
    num_bins: Option<usize>,
    state: State<'_, DatasetCache>,
) -> Result<HistogramData, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    // Blocking read: keep it off the async runtime (runs on every layer open)
    tokio::task::spawn_blocking(move || {
        let mut raster = pool.checkout();
        let band = band as usize;
        let (min, max) = band_min_max(&mut raster, band)?;
        let bin_count = num_bins.unwrap_or(256);

        // For large rasters, sample a decimated read (from an overview if any)
        let (width, height) = (raster.width(), raster.height());
        let max_sample_size = 1024;
        let (read_width, read_height) = if width > max_sample_size || height > max_sample_size {
            let scale = (max_sample_size as f64 / width.max(height) as f64).min(1.0);
            (
                ((width as f64 * scale) as usize).max(1),
                ((height as f64 * scale) as usize).max(1),
            )
        } else {
            (width, height)
        };

        let nodata = raster.band_nodata(band);
        let values = raster
            .read_resampled_f64(
                &[band],
                (0.0, 0.0, width as f64, height as f64),
                (read_width, read_height),
                terrio::ops::Resampling::Nearest,
            )
            .map_err(|e| format!("Failed to read band data: {}", e))?;

        let (counts, bin_edges) = compute_histogram_bins(&values, min, max, bin_count, nodata);
        let percentiles = image_stats::percentiles(&values, nodata);

        Ok(HistogramData {
            band,
            min,
            max,
            bin_count,
            counts,
            bin_edges,
            percentiles,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Whole-band statistics at full resolution: summary plus per-column and
/// per-line median, mean and sigma. Reads the entire band, so it takes about
/// a second per 100 Mpx; run on demand only.
#[tauri::command]
pub async fn get_image_statistics(
    id: String,
    band: i32,
    state: State<'_, DatasetCache>,
) -> Result<ImageStatistics, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || {
        image_stats::compute_image_statistics(&mut pool.checkout(), band as usize)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Close a dataset and remove from cache
#[tauri::command]
pub async fn close_dataset(id: String, state: State<'_, DatasetCache>) -> Result<(), String> {
    if let Some(path) = state.remove(&id) {
        // Elevation settings are keyed by path; drop them with the last layer
        // so reopening the file starts from the model's default height.
        if !state.has_path(&path) {
            georef::set_rpc_elevation(&path, georef::RpcElevation::default());
        }
    }
    Ok(())
}

/// Pixel value query result
#[derive(Clone, Serialize, Deserialize)]
pub struct PixelValueResult {
    pub x: i32,
    pub y: i32,
    pub values: Vec<PixelBandValue>,
    pub is_valid: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PixelBandValue {
    pub band: usize,
    pub value: f64,
    pub is_nodata: bool,
}

/// Map lon/lat points (EPSG:4326) to fractional pixel/line positions, through
/// the RPC model or the geotransform (reprojecting into the native CRS first).
fn lonlat_to_pixels(raster: &Raster, coords: &[[f64; 2]]) -> Result<Vec<(f64, f64)>, String> {
    let mut xs: Vec<f64> = coords.iter().map(|c| c[0]).collect();
    let mut ys: Vec<f64> = coords.iter().map(|c| c[1]).collect();

    if georef::georef_method(raster) == GeorefMethod::Rpc {
        georef::rpc_lonlat_to_pixel(raster, &mut xs, &mut ys)?;
        return Ok(xs.into_iter().zip(ys).collect());
    }

    let gt = raster.lazy.geo_transform();
    let crs = raster.lazy.crs();
    if !crs.is_unknown() && !crs.is_geographic() {
        let wgs84 = SpatialRef::from_epsg(4326).map_err(|e| format!("EPSG:4326: {}", e))?;
        let transform = Transformer::new(&wgs84, &crs)
            .map_err(|e| format!("Failed to create coordinate transform: {}", e))?;
        for (x, y) in xs.iter_mut().zip(ys.iter_mut()) {
            (*x, *y) = transform
                .transform(*x, *y)
                .map_err(|e| format!("Failed to transform coordinates: {}", e))?;
        }
    }

    // Inverse geotransform, including rotation terms
    let det = gt[1] * gt[5] - gt[2] * gt[4];
    if det == 0.0 {
        return Err("Geotransform is not invertible".to_string());
    }
    Ok(xs
        .into_iter()
        .zip(ys)
        .map(|(x, y)| {
            let (dx, dy) = (x - gt[0], y - gt[3]);
            (
                (gt[5] * dx - gt[2] * dy) / det,
                (gt[1] * dy - gt[4] * dx) / det,
            )
        })
        .collect())
}

/// Map a lon/lat (EPSG:4326) point to integer pixel/line through the dataset's
/// geotransform, reprojecting into its native CRS first when needed.
fn geo_to_pixel(raster: &Raster, lng: f64, lat: f64) -> Result<(i32, i32), String> {
    let (x, y) = lonlat_to_pixels(raster, &[[lng, lat]])?[0];
    Ok((x.floor() as i32, y.floor() as i32))
}

/// Values of every band along a polyline
#[derive(Serialize)]
pub struct BandProfile {
    /// "m" along georeferenced lines, "px" for pixel coordinates
    pub unit: &'static str,
    pub total_distance: f64,
    pub distance: Vec<f64>,
    /// Full-resolution pixel of each sample
    pub x: Vec<i64>,
    pub y: Vec<i64>,
    /// `values[band][sample]`, null outside the raster or for nodata
    pub values: Vec<Vec<Option<f64>>>,
}

/// Profile of every band along a polyline, about one sample per pixel (at
/// most `analysis::MAX_PROFILE_SAMPLES`). `coords` are lon/lat, or pixel/line
/// positions when `pixel` is set.
#[tauri::command]
pub async fn get_band_profile(
    id: String,
    coords: Vec<[f64; 2]>,
    pixel: bool,
    state: State<'_, DatasetCache>,
) -> Result<BandProfile, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || {
        let mut guard = pool.checkout();
        let raster = &mut *guard;
        let vertices = if pixel {
            coords.iter().map(|c| (c[0], c[1])).collect()
        } else {
            lonlat_to_pixels(raster, &coords)?
        };
        let samples = analysis::sample_polyline(&vertices, analysis::MAX_PROFILE_SAMPLES)?;

        // Ground distance per segment, spread linearly along each segment
        let (unit, distance, total_distance) = if pixel {
            let distance: Vec<f64> = samples.iter().map(|s| s.along).collect();
            let total = distance.last().copied().unwrap_or(0.0);
            ("px", distance, total)
        } else {
            let segment_m: Vec<f64> = coords
                .windows(2)
                .map(|w| haversine_distance(w[0][0], w[0][1], w[1][0], w[1][1]))
                .collect();
            let start_m: Vec<f64> = segment_m
                .iter()
                .scan(0.0, |acc, d| {
                    let start = *acc;
                    *acc += d;
                    Some(start)
                })
                .collect();
            let distance = samples
                .iter()
                .map(|s| start_m[s.segment] + segment_m[s.segment] * s.fraction)
                .collect();
            ("m", distance, segment_m.iter().sum())
        };

        let pixels: Vec<(i64, i64)> = samples
            .iter()
            .map(|s| (s.x.floor() as i64, s.y.floor() as i64))
            .collect();
        let values = analysis::read_band_values(raster, &pixels)?;
        Ok(BandProfile {
            unit,
            total_distance,
            distance,
            x: pixels.iter().map(|p| p.0).collect(),
            y: pixels.iter().map(|p| p.1).collect(),
            values,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Per-band statistics over the pixel bounding box of `coords` (lon/lat, or
/// pixel/line positions when `pixel` is set). On rotated or RPC rasters the
/// box encloses the drawn shape rather than matching it.
#[tauri::command]
pub async fn get_region_statistics(
    id: String,
    coords: Vec<[f64; 2]>,
    pixel: bool,
    state: State<'_, DatasetCache>,
) -> Result<RegionStatistics, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || {
        let mut guard = pool.checkout();
        let raster = &mut *guard;
        let corners = if pixel {
            coords.iter().map(|c| (c[0], c[1])).collect()
        } else {
            lonlat_to_pixels(raster, &coords)?
        };
        if corners.len() < 2 {
            return Err("A region needs at least 2 corners".to_string());
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in corners {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        analysis::region_statistics(raster, x0, y0, x1, y1)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Query pixel values at a specific geographic coordinate
#[tauri::command]
pub async fn query_pixel_value(
    id: String,
    lng: f64,
    lat: f64,
    state: State<'_, DatasetCache>,
) -> Result<PixelValueResult, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || {
        let mut raster = pool.checkout();
        let (pixel_x, pixel_y) = geo_to_pixel(&raster, lng, lat)?;
        pixel_values(&mut raster, pixel_x, pixel_y)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Values of every band at one pixel; `is_valid` false outside the raster.
fn pixel_values(raster: &mut Raster, x: i32, y: i32) -> Result<PixelValueResult, String> {
    let (width, height) = (raster.width() as i32, raster.height() as i32);
    if x < 0 || x >= width || y < 0 || y >= height {
        return Ok(PixelValueResult {
            x,
            y,
            values: vec![],
            is_valid: false,
        });
    }
    let bands: Vec<usize> = (1..=raster.band_count()).collect();
    let samples = raster
        .read_f64(&bands, x as usize, y as usize, 1, 1)
        .map_err(|e| format!("Failed to read pixel value: {}", e))?;
    let values = bands
        .iter()
        .zip(samples)
        .map(|(&band, value)| PixelBandValue {
            band,
            value,
            is_nodata: raster
                .band_nodata(band)
                .is_some_and(|nd| (value - nd).abs() < 1e-10),
        })
        .collect();
    Ok(PixelValueResult {
        x,
        y,
        values,
        is_valid: true,
    })
}

/// Haversine distance in meters
fn haversine_distance(lng1: f64, lat1: f64, lng2: f64, lat2: f64) -> f64 {
    let r = 6371000.0; // Earth radius in meters
    let lat1_rad = lat1.to_radians();
    let lat2_rad = lat2.to_radians();
    let delta_lat = (lat2 - lat1).to_radians();
    let delta_lng = (lng2 - lng1).to_radians();

    let a = (delta_lat / 2.0).sin().powi(2)
        + lat1_rad.cos() * lat2_rad.cos() * (delta_lng / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());

    r * c
}

/// Query pixel values at pixel coordinates (for non-georeferenced images)
#[tauri::command]
pub async fn query_pixel_value_at_pixel(
    id: String,
    pixel_x: i32,
    pixel_y: i32,
    state: State<'_, DatasetCache>,
) -> Result<PixelValueResult, String> {
    let pool = state.get_pool(&id).ok_or("Dataset not found")?;
    tokio::task::spawn_blocking(move || pixel_values(&mut pool.checkout(), pixel_x, pixel_y))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tagged_raster(name: &str, tags: &[&str]) -> Raster {
        use crate::geo::georef::fixtures::{f64_dataset, write_and_open};
        let mut ds = f64_dataset(4, 4, vec![1.0; 16 * tags.len()], None);
        ds.band_metadata = tags
            .iter()
            .map(|t| terrio::BandMetadata {
                color_interp: Some(t.to_string()),
                ..Default::default()
            })
            .collect();
        write_and_open(name, &ds, None)
    }

    #[test]
    fn test_band_stats_keep_band_order_when_a_band_has_no_valid_pixel() {
        use crate::geo::georef::fixtures::{f64_dataset, write_and_open};
        // Band 2 is all nodata: its stats must not be dropped, else band 3's
        // stats land in slot 2 and the frontend stretches band 3 with band 4's.
        let planes = [
            vec![10.0; 16],
            vec![-9999.0; 16],
            vec![30.0; 16],
            vec![40.0; 16],
        ]
        .concat();
        let ds = f64_dataset(4, 4, planes, Some(-9999.0));
        let mut r = write_and_open("stats-order", &ds, None);
        let stats = compute_band_stats(&mut r);
        let bands: Vec<usize> = stats.iter().map(|s| s.band).collect();
        assert_eq!(bands, vec![1, 2, 3, 4]);
        assert_eq!((stats[0].min, stats[0].max), (10.0, 10.0));
        assert_eq!((stats[1].min, stats[1].max), (0.0, 1.0));
        assert_eq!((stats[2].min, stats[2].max), (30.0, 30.0));
        assert_eq!((stats[3].min, stats[3].max), (40.0, 40.0));
    }

    #[test]
    fn test_tagged_rgb_bands_follow_color_interpretation() {
        // Multispectral layout: untagged band first, then B, G, R
        let r = tagged_raster("tags-bgr", &["Undefined", "Blue", "Green", "Red"]);
        assert_eq!(tagged_rgb_bands(&r), Some([4, 3, 2]));
        let r = tagged_raster("tags-rgb", &["Red", "Green", "Blue"]);
        assert_eq!(tagged_rgb_bands(&r), Some([1, 2, 3]));
    }

    #[test]
    fn test_tagged_rgb_bands_none_unless_all_three_tagged() {
        let r = tagged_raster("tags-none", &["Undefined", "Undefined", "Undefined"]);
        assert_eq!(tagged_rgb_bands(&r), None);
        let r = tagged_raster("tags-gray", &["Gray", "Green", "Blue"]);
        assert_eq!(tagged_rgb_bands(&r), None);
    }

    #[test]
    fn test_histogram_bins_uniform_distribution() {
        let values: Vec<f64> = (0..100).map(|i| i as f64).collect();
        let (counts, bin_edges) = compute_histogram_bins(&values, 0.0, 99.0, 10, None);

        assert_eq!(counts.len(), 10);
        assert_eq!(bin_edges.len(), 11);

        // Each bin should have roughly 10 values
        let total: u64 = counts.iter().sum();
        assert_eq!(total, 100);

        // First bin edge should be min, last should be max
        assert!((bin_edges[0] - 0.0).abs() < 1e-10);
        assert!((bin_edges[10] - 99.0).abs() < 1e-10);
    }

    #[test]
    fn test_histogram_bins_all_same_value() {
        let values = vec![42.0; 100];
        let (counts, bin_edges) = compute_histogram_bins(&values, 42.0, 42.0, 10, None);

        // When range is 0, all values go in first bin
        assert_eq!(counts[0], 100);
        assert_eq!(counts[1..], [0; 9]);

        // Bin edges should all be the same value
        for edge in &bin_edges {
            assert!((edge - 42.0).abs() < 1e-10);
        }
    }

    #[test]
    fn test_histogram_bins_with_nodata() {
        let values = vec![1.0, 2.0, -9999.0, 3.0, -9999.0, 4.0, 5.0];
        let (counts, _) = compute_histogram_bins(&values, 1.0, 5.0, 5, Some(-9999.0));

        // Should only count 5 valid values (skip 2 nodata)
        let total: u64 = counts.iter().sum();
        assert_eq!(total, 5);
    }

    #[test]
    fn test_histogram_bins_values_outside_range() {
        let values = vec![-10.0, 0.0, 5.0, 10.0, 100.0];
        let (counts, _) = compute_histogram_bins(&values, 0.0, 10.0, 10, None);

        // Only values 0, 5, 10 are within range
        let total: u64 = counts.iter().sum();
        assert_eq!(total, 3);
    }

    #[test]
    fn test_histogram_bins_single_value() {
        let values = vec![5.0];
        let (counts, _bin_edges) = compute_histogram_bins(&values, 0.0, 10.0, 10, None);

        let total: u64 = counts.iter().sum();
        assert_eq!(total, 1);

        // 5.0 should be in the middle bin (bin 4 or 5 depending on rounding)
        let non_zero_bins: Vec<_> = counts.iter().enumerate().filter(|(_, &c)| c > 0).collect();
        assert_eq!(non_zero_bins.len(), 1);
    }

    #[test]
    fn test_histogram_bins_min_max_edge_values() {
        let values = vec![0.0, 10.0];
        let (counts, _) = compute_histogram_bins(&values, 0.0, 10.0, 10, None);

        // Min value should be in first bin
        assert!(counts[0] > 0);
        // Max value should be in last bin
        assert!(counts[9] > 0);

        let total: u64 = counts.iter().sum();
        assert_eq!(total, 2);
    }

    #[test]
    fn test_histogram_bin_edges_count() {
        let values = vec![0.0, 5.0, 10.0];
        let (counts, bin_edges) = compute_histogram_bins(&values, 0.0, 10.0, 256, None);

        // Should have bin_count bins and bin_count + 1 edges
        assert_eq!(counts.len(), 256);
        assert_eq!(bin_edges.len(), 257);
    }

    #[test]
    fn test_histogram_empty_values() {
        let values: Vec<f64> = vec![];
        let (counts, _) = compute_histogram_bins(&values, 0.0, 10.0, 10, None);

        let total: u64 = counts.iter().sum();
        assert_eq!(total, 0);
    }

    #[test]
    fn test_histogram_all_nodata() {
        let values = vec![-9999.0; 10];
        let (counts, _) = compute_histogram_bins(&values, 0.0, 10.0, 10, Some(-9999.0));

        let total: u64 = counts.iter().sum();
        assert_eq!(total, 0);
    }
}

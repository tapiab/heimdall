#![allow(clippy::too_many_arguments)]

use crate::geo::dataset_cache::Raster;
use crate::geo::georef::{self, GeorefMethod};
use crate::geo::overview;
use std::f64::consts::PI;
use std::sync::Arc;
use terrio::crs::{SpatialRef, Transformer};
use terrio::ops::warp::RegionWarp;
use terrio::ops::Resampling;
use terrio::{DataType, Window, WindowOptions};

/// Kernel used to resample tile samples, chosen per layer by the frontend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TileResampling {
    Nearest,
    Bilinear,
    Cubic,
    /// Lanczos windowed sinc, a = 3 (6×6 kernel): sharpest, with slight ringing.
    #[default]
    Lanczos,
}

impl From<TileResampling> for Resampling {
    fn from(kernel: TileResampling) -> Self {
        match kernel {
            TileResampling::Nearest => Resampling::Nearest,
            TileResampling::Bilinear => Resampling::Bilinear,
            TileResampling::Cubic => Resampling::Cubic,
            TileResampling::Lanczos => Resampling::Lanczos,
        }
    }
}

/// Largest shrink factor, after picking an overview, at which cubic and
/// Lanczos are used. The warp widens a kernel by the shrink factor, so
/// Lanczos3 reads (6k)² source pixels per output pixel: on a large raster
/// without overviews, zoomed-out tiles took seconds (12 s vs 1 s bilinear at
/// k ≈ 16). Beyond this, the detail they keep is below the tile resolution
/// anyway, and bilinear's widened kernel is enough to avoid aliasing.
const MAX_SHARP_KERNEL_SHRINK: f64 = 2.0;

impl TileResampling {
    /// The kernel to warp with when the source is shrunk by `shrink` (source
    /// pixels per output pixel, after overview selection).
    fn for_shrink(self, shrink: Option<f64>) -> Self {
        match self {
            Self::Cubic | Self::Lanczos if shrink.is_some_and(|k| k > MAX_SHARP_KERNEL_SHRINK) => {
                Self::Bilinear
            }
            kernel => kernel,
        }
    }
}

/// Source pixels per output pixel left after reading overview `level`
/// instead of full resolution.
fn residual_shrink(raster: &Raster, factor: Option<f64>, level: Option<usize>) -> Option<f64> {
    let factor = factor?;
    let level_factor = level
        .and_then(|l| raster.lazy.overviews().get(l).copied())
        .map_or(1.0, |(w, _)| raster.width() as f64 / w as f64);
    Some(factor / level_factor)
}

#[derive(Clone, Copy)]
pub struct TileRequest {
    pub x: i32,
    pub y: i32,
    pub z: u8,
    pub tile_size: usize,
    pub resampling: TileResampling,
}

/// Convert Web Mercator tile coordinates to EPSG:3857 bounds (meters)
fn tile_to_web_mercator_bounds(x: i32, y: i32, z: u8) -> [f64; 4] {
    let n = 2_f64.powi(z as i32);

    // Web Mercator extent
    let world_size = 20037508.342789244 * 2.0;
    let tile_size = world_size / n;

    let min_x = -20037508.342789244 + (x as f64) * tile_size;
    let max_x = min_x + tile_size;
    let max_y = 20037508.342789244 - (y as f64) * tile_size;
    let min_y = max_y - tile_size;

    [min_x, min_y, max_x, max_y]
}

/// Convert Web Mercator tile to geographic bounds (for intersection test)
fn tile_to_geo_bounds(x: i32, y: i32, z: u8) -> [f64; 4] {
    let n = 2_f64.powi(z as i32);

    let lon_min = (x as f64 / n) * 360.0 - 180.0;
    let lon_max = ((x + 1) as f64 / n) * 360.0 - 180.0;

    let lat_rad_max = ((1.0 - 2.0 * y as f64 / n) * PI).sinh().atan();
    let lat_rad_min = ((1.0 - 2.0 * (y + 1) as f64 / n) * PI).sinh().atan();

    let lat_min = lat_rad_min.to_degrees();
    let lat_max = lat_rad_max.to_degrees();

    [lon_min, lat_min, lon_max, lat_max]
}

/// Geotransform of a tile's 256×256 grid in EPSG:3857.
fn tile_geo_transform(request: &TileRequest) -> [f64; 6] {
    let b = tile_to_web_mercator_bounds(request.x, request.y, request.z);
    let size = request.tile_size as f64;
    [
        b[0],
        (b[2] - b[0]) / size,
        0.0,
        b[3],
        0.0,
        (b[1] - b[3]) / size,
    ]
}

fn epsg(code: u32) -> Result<SpatialRef, String> {
    SpatialRef::from_epsg(code).map_err(|e| format!("EPSG:{}: {}", code, e))
}

/// A raster's CRS, or WGS84 when it declares none (a bare geotransform is
/// taken as lon/lat degrees).
pub(crate) fn raster_crs(raster: &Raster) -> SpatialRef {
    let crs = raster.lazy.crs();
    if crs.is_unknown() {
        SpatialRef::from_epsg(4326).unwrap_or(crs)
    } else {
        crs
    }
}

fn bbox_of(points: &[(f64, f64)]) -> [f64; 4] {
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for &(x, y) in points {
        if x.is_finite() && y.is_finite() {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    }
    b
}

/// World coordinates of the four pixel corners of a geotransformed raster,
/// including shear terms, so rotated rasters cover all four actual corners.
pub(crate) fn native_corners(raster: &Raster) -> [(f64, f64); 4] {
    let gt = raster.lazy.geo_transform();
    let (w, h) = (raster.width() as f64, raster.height() as f64);
    [
        (gt[0], gt[3]),
        (gt[0] + w * gt[1], gt[3] + w * gt[4]),
        (gt[0] + h * gt[2], gt[3] + h * gt[5]),
        (gt[0] + w * gt[1] + h * gt[2], gt[3] + w * gt[4] + h * gt[5]),
    ]
}

/// Bounds of `points` (in `crs`) in EPSG:4326 lon/lat.
pub(crate) fn lonlat_bbox(crs: &SpatialRef, points: &[(f64, f64)]) -> Result<[f64; 4], String> {
    if crs.is_unknown() || crs.is_geographic() {
        return Ok(bbox_of(points));
    }
    let transform = Transformer::new(crs, &epsg(4326)?)
        .map_err(|e| format!("Failed to create transform: {}", e))?;
    let mut xy = points.to_vec();
    transform
        .transform_slice_or_nan(&mut xy)
        .map_err(|e| format!("Failed to transform: {}", e))?;
    Ok(bbox_of(&xy))
}

/// Get raster bounds in EPSG:4326.
fn get_dataset_geo_bounds(raster: &Raster) -> Result<[f64; 4], String> {
    if georef::georef_method(raster) == GeorefMethod::Rpc {
        return georef::rpc_geo_bounds(raster);
    }
    lonlat_bbox(&raster.lazy.crs(), &native_corners(raster))
}

/// Check if two bounding boxes intersect
fn bounds_intersect(a: [f64; 4], b: [f64; 4]) -> bool {
    !(a[2] < b[0] || a[0] > b[2] || a[3] < b[1] || a[1] > b[3])
}

/// Max error, in output pixels, for the approximate transformer used when
/// warping (gdalwarp's default): points are transformed exactly only along
/// scanline ends/midpoints and interpolated in between, instead of running the
/// full reprojection/RPC/DEM chain for every one of a tile's 65k pixels.
const WARP_MAX_ERROR: f64 = 0.125;

/// What a cached tile warp was built for. A handle keeps one warp per key and
/// re-targets it to each tile.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct WarpKey {
    level: Option<usize>,
    bands: Vec<i32>,
    /// RPC transformer the warp holds (it changes with the elevation settings).
    rpc: usize,
    max_error_bits: u64,
    resampling: TileResampling,
}

/// Warped samples of one tile: one plane per band, and whether each tile pixel
/// got a valid source pixel.
struct WarpedTile {
    planes: Vec<Vec<f64>>,
    written: Vec<bool>,
}

/// Warp `bands` (1-indexed) of `raster` into one Web Mercator tile in one pass.
fn warp_bands(
    raster: &mut Raster,
    request: &TileRequest,
    bands: &[i32],
) -> Result<Option<WarpedTile>, String> {
    warp_bands_with_error(raster, request, bands, WARP_MAX_ERROR)
}

/// `warp_bands` with an explicit approximation error (0 = exact transform).
/// Reads from the overview level matching the tile resolution, if any.
///
/// A source pixel is invalid only when every band equals its nodata (unified
/// nodata), so a single zero channel on dark imagery stays valid. A band
/// without nodata takes 0 as padding, unless the raster has a mask, which then
/// decides. Invalid pixels are left out of the resampling kernel, so edges get
/// no dark fringe.
fn warp_bands_with_error(
    raster: &mut Raster,
    request: &TileRequest,
    bands: &[i32],
    max_error: f64,
) -> Result<Option<WarpedTile>, String> {
    let method = georef::georef_method(raster);
    let factor = tile_downsample_factor(raster, request);
    let level = factor.and_then(|factor| overview::pick_overview_level(raster, factor));
    let resampling = request
        .resampling
        .for_shrink(residual_shrink(raster, factor, level));
    let rpc = match method {
        GeorefMethod::Rpc => Some(georef::rpc_transformer(raster)?),
        GeorefMethod::GeoTransform => None,
        GeorefMethod::None => return Err("Raster is not georeferenced".to_string()),
    };
    let declared: Vec<Option<f64>> = bands
        .iter()
        .map(|&b| raster.band_nodata(b as usize))
        .collect();
    let use_mask = declared.iter().all(Option::is_none) && raster.lazy.has_mask();
    let src_nodata: Vec<Option<f64>> = if use_mask {
        declared
    } else {
        declared.iter().map(|nd| Some(nd.unwrap_or(0.0))).collect()
    };

    let key = WarpKey {
        level,
        bands: bands.to_vec(),
        rpc: rpc.as_ref().map_or(0, |t| Arc::as_ptr(t) as usize),
        max_error_bits: max_error.to_bits(),
        resampling,
    };
    let tile_gt = tile_geo_transform(request);
    if !raster.warps.contains_key(&key) {
        let (w, h) = (raster.width(), raster.height());
        let src_size = match level {
            Some(l) => raster.lazy.overviews()[l],
            None => (w, h),
        };
        let web_mercator = epsg(3857)?;
        let warp = match rpc {
            Some(transformer) => RegionWarp::with_rpc(
                src_size,
                transformer,
                &epsg(4326)?,
                &web_mercator,
                tile_gt,
                resampling.into(),
                max_error,
                DataType::F64,
                src_nodata,
                None,
            )
            .map(|warp| {
                warp.with_src_scale((w as f64 / src_size.0 as f64, h as f64 / src_size.1 as f64))
            }),
            None => {
                let src_gt = raster
                    .lazy
                    .level_geo_transform(level)
                    .map_err(|e| format!("Overview geotransform: {}", e))?;
                RegionWarp::new(
                    src_size,
                    src_gt,
                    &raster_crs(raster),
                    &web_mercator,
                    tile_gt,
                    resampling.into(),
                    max_error,
                    DataType::F64,
                    src_nodata,
                    None,
                )
            }
        }
        .map_err(|e| format!("Failed to create warp: {}", e))?;
        raster.warps.insert(key.clone(), warp);
    }

    let warp = raster.warps.get_mut(&key).expect("inserted above");
    warp.set_dst_gt(tile_gt);
    let size = request.tile_size;
    let region = (0, 0, size, size);
    let Some(window) = warp.source_window(region).filter(|w| w.2 > 0 && w.3 > 0) else {
        return Ok(None);
    };
    let (sx, sy, sw, sh) = window;
    let source = raster
        .lazy
        .read_window(
            Window::new(sx, sy, sw, sh),
            &WindowOptions {
                bands: bands.iter().map(|&b| b as usize).collect(),
                overview: level,
            },
        )
        .map_err(|e| format!("Failed to read source window: {}", e))?;
    let mask: Option<Vec<bool>> = if use_mask {
        raster
            .lazy
            .read_mask(Window::new(sx, sy, sw, sh), level)
            .map_err(|e| format!("Failed to read mask: {}", e))?
            .map(|m| m.iter().map(|&v| v != 0).collect())
    } else {
        None
    };
    let (data, written) = warp
        .warp(
            region,
            window,
            &source.raster.data,
            mask.as_deref(),
            f64::NAN,
            false,
        )
        .map_err(|e| format!("Warp failed: {}", e))?;
    let samples = data.to_f64_vec();
    let pixels = size * size;
    let planes = samples.chunks(pixels).map(<[f64]>::to_vec).collect();
    Ok(Some(WarpedTile { planes, written }))
}

/// How many full-resolution source pixels fall on one tile pixel, estimated
/// from the footprint's lon/lat bbox. Takes the finer axis, and a rotated or
/// skewed footprint's bbox only overstates the extent, so the estimate errs
/// toward finer overviews (sharper, never blurrier than needed).
fn tile_downsample_factor(raster: &Raster, request: &TileRequest) -> Option<f64> {
    let geo = get_dataset_geo_bounds(raster).ok()?;
    let (w, h) = (raster.width(), raster.height());
    let tile = tile_to_web_mercator_bounds(request.x, request.y, request.z);
    let tile_px_m = (tile[2] - tile[0]) / request.tile_size as f64;

    let lon_to_m = |lon: f64| 6378137.0 * lon.to_radians();
    let lat_to_m = |lat: f64| {
        let lat = lat.clamp(-85.0511, 85.0511).to_radians();
        6378137.0 * (PI / 4.0 + lat / 2.0).tan().ln()
    };
    let extent_x = lon_to_m(geo[2]) - lon_to_m(geo[0]);
    let extent_y = lat_to_m(geo[3]) - lat_to_m(geo[1]);
    if extent_x <= 0.0 || extent_y <= 0.0 {
        return None;
    }

    let fx = tile_px_m * w as f64 / extent_x;
    let fy = tile_px_m * h as f64 / extent_y;
    Some(fx.min(fy))
}

/// Resolve effective nodata values for an RGB composite.
///
/// Many 8-bit RGB orthos declare nodata=0 on every band as a marker for the
/// outside-extent padding, but water/dark imagery pixels are *also* exactly 0
/// (and individual channels are very often 0 on darker pixels). Honoring those
/// nodata values produces speckle/holes on water. Heuristic: if all three
/// bands are tagged Red/Green/Blue and every declared nodata equals 0, drop
/// the per-band mask. Pixels that are 0 on all three bands are still masked by
/// the warp (unified nodata), so padding stays transparent.
struct RgbNodata {
    r: Option<f64>,
    g: Option<f64>,
    b: Option<f64>,
    /// When true, mask nothing but pixels outside the footprint.
    suppress_mask: bool,
}

fn resolve_rgb_nodata(raster: &Raster, red: i32, green: i32, blue: i32) -> RgbNodata {
    let nodata = |b: i32| raster.band_nodata(b as usize);
    let tagged = |b: i32, name: &str| raster.color_interp(b as usize) == Some(name);
    let (r, g, b) = (nodata(red), nodata(green), nodata(blue));

    let interps_match = tagged(red, "Red") && tagged(green, "Green") && tagged(blue, "Blue");
    let all_zero_nodata = r == Some(0.0) && g == Some(0.0) && b == Some(0.0);
    if interps_match && all_zero_nodata {
        RgbNodata {
            r: None,
            g: None,
            b: None,
            suppress_mask: true,
        }
    } else {
        RgbNodata {
            r,
            g,
            b,
            suppress_mask: false,
        }
    }
}

/// Whether a sample should be treated as nodata.
///
/// If the band declares a nodata value, only that exact value (with epsilon)
/// masks the pixel. If no nodata is declared, fall back to treating 0.0 as
/// nodata so outside-extent padding stays transparent for legacy rasters.
/// Non-finite samples always count as nodata.
fn is_nodata(val: f64, nodata: Option<f64>) -> bool {
    if !val.is_finite() {
        return true;
    }
    match nodata {
        Some(nd) => (val - nd).abs() < 1e-10,
        None => val == 0.0,
    }
}

/// Nodata handling for the bands of one raw tile.
///
/// Three bands from one raster are an RGB composite and go through
/// `resolve_rgb_nodata`; any other request uses each band's own nodata.
/// `suppress_mask` means no per-band masking: only pixels outside the source
/// footprint are masked.
struct RawNodata {
    per_band: Vec<Option<f64>>,
    suppress_mask: bool,
}

fn raw_nodata(raster: &Raster, bands: &[i32]) -> RawNodata {
    if let [r, g, b] = *bands {
        let nd = resolve_rgb_nodata(raster, r, g, b);
        return RawNodata {
            per_band: vec![nd.r, nd.g, nd.b],
            suppress_mask: nd.suppress_mask,
        };
    }
    RawNodata {
        per_band: bands
            .iter()
            .map(|&b| raster.band_nodata(b as usize))
            .collect(),
        suppress_mask: false,
    }
}

fn masked_sample(val: f64, nodata: Option<f64>, suppress_mask: bool) -> f32 {
    if suppress_mask || !is_nodata(val, nodata) {
        val as f32
    } else {
        f32::NAN
    }
}

/// Raw samples of `bands` warped into one Web Mercator tile: band-sequential
/// `f32`, `tile_size²` per band, `NaN` where the pixel is nodata or outside the
/// raster. `None` when the tile misses the raster entirely. Stretch and
/// colormap are applied by the frontend.
pub fn extract_raw_tile(
    raster: &mut Raster,
    request: &TileRequest,
    bands: &[i32],
) -> Result<Option<Vec<f32>>, String> {
    let tile_geo_bounds = tile_to_geo_bounds(request.x, request.y, request.z);
    let ds_geo_bounds = get_dataset_geo_bounds(raster)?;
    if !bounds_intersect(tile_geo_bounds, ds_geo_bounds) {
        return Ok(None);
    }

    let nd = raw_nodata(raster, bands);
    let Some(tile) = warp_bands(raster, request, bands)? else {
        return Ok(None);
    };

    // The warp's coverage tells padding from imagery, which band nodata=0
    // can't on RGB orthos (water is also 0).
    let pixels = request.tile_size * request.tile_size;
    let mut out = Vec::with_capacity(pixels * bands.len());
    for (band_data, &nodata) in tile.planes.iter().zip(&nd.per_band) {
        for (&val, &inside) in band_data.iter().zip(&tile.written) {
            out.push(if inside {
                masked_sample(val, nodata, nd.suppress_mask)
            } else {
                f32::NAN
            });
        }
    }
    Ok(Some(out))
}

/// Where a tile of a non-georeferenced image reads from and draws to.
struct PixelWindow {
    src_x: isize,
    src_y: isize,
    src_width: usize,
    src_height: usize,
    dst_x: usize,
    dst_y: usize,
    dst_width: usize,
    dst_height: usize,
}

/// Source window and destination rectangle of a tile over a non-georeferenced
/// image, in the frontend's synthetic coordinates (0.01° per pixel, centered
/// on 0,0). A tile partly off the image fills only its matching part.
fn pixel_tile_window(raster: &Raster, request: &TileRequest) -> Option<PixelWindow> {
    let (img_width, img_height) = (raster.width(), raster.height());
    let tile_size = request.tile_size;

    let scale = 0.01;
    let half_width = (img_width as f64 * scale) / 2.0;
    let half_height = (img_height as f64 * scale) / 2.0;
    let clamped_half_height = half_height.min(85.0);

    let tile_geo_bounds = tile_to_geo_bounds(request.x, request.y, request.z);
    let img_geo_bounds = [
        -half_width,
        -clamped_half_height,
        half_width,
        clamped_half_height,
    ];
    if !bounds_intersect(tile_geo_bounds, img_geo_bounds) {
        return None;
    }

    // geo_x = -half_width + pixel_x * scale
    // geo_y = clamped_half_height - pixel_y * pixel_scale_y
    let pixel_scale_y = if half_height > 85.0 {
        (clamped_half_height * 2.0) / img_height as f64
    } else {
        scale
    };

    // Full tile extent in source pixels (unclamped)
    let tile_src_x_start = (tile_geo_bounds[0] + half_width) / scale;
    let tile_src_y_start = (clamped_half_height - tile_geo_bounds[3]) / pixel_scale_y;
    let tile_src_x_end = (tile_geo_bounds[2] + half_width) / scale;
    let tile_src_y_end = (clamped_half_height - tile_geo_bounds[1]) / pixel_scale_y;

    // Intersection with the image
    let src_x_f = tile_src_x_start.max(0.0);
    let src_y_f = tile_src_y_start.max(0.0);
    let src_x_end_f = tile_src_x_end.min(img_width as f64);
    let src_y_end_f = tile_src_y_end.min(img_height as f64);

    let src_x = src_x_f.floor() as isize;
    let src_y = src_y_f.floor() as isize;
    let src_width = (src_x_end_f.ceil() as isize - src_x).max(0) as usize;
    let src_height = (src_y_end_f.ceil() as isize - src_y).max(0) as usize;

    if src_width == 0
        || src_height == 0
        || src_x >= img_width as isize
        || src_y >= img_height as isize
    {
        return None;
    }

    // Destination rectangle in tile pixels
    let tile_pixel_width = tile_src_x_end - tile_src_x_start;
    let tile_pixel_height = tile_src_y_end - tile_src_y_start;
    let to_dst_x =
        |sx: f64| ((sx - tile_src_x_start) / tile_pixel_width * tile_size as f64).round();
    let to_dst_y =
        |sy: f64| ((sy - tile_src_y_start) / tile_pixel_height * tile_size as f64).round();
    let dst_x = (to_dst_x(src_x_f) as usize).min(tile_size - 1);
    let dst_y = (to_dst_y(src_y_f) as usize).min(tile_size - 1);
    let dst_x_end = to_dst_x(src_x_end_f) as usize;
    let dst_y_end = to_dst_y(src_y_end_f) as usize;

    Some(PixelWindow {
        src_x,
        src_y,
        src_width,
        src_height,
        dst_x,
        dst_y,
        dst_width: dst_x_end
            .saturating_sub(dst_x)
            .max(1)
            .min(tile_size - dst_x),
        dst_height: dst_y_end
            .saturating_sub(dst_y)
            .max(1)
            .min(tile_size - dst_y),
    })
}

/// `extract_raw_tile` for non-georeferenced images: same layout, read through
/// the synthetic pixel coordinates instead of a warp.
pub fn extract_raw_pixel_tile(
    raster: &mut Raster,
    request: &TileRequest,
    bands: &[i32],
) -> Result<Option<Vec<f32>>, String> {
    let Some(win) = pixel_tile_window(raster, request) else {
        return Ok(None);
    };
    let nd = raw_nodata(raster, bands);
    let tile_size = request.tile_size;
    let pixels = tile_size * tile_size;
    let mut out = vec![f32::NAN; pixels * bands.len()];

    let band_indexes: Vec<usize> = bands.iter().map(|&b| b as usize).collect();
    let factor = (win.src_width as f64 / win.dst_width.max(1) as f64)
        .max(win.src_height as f64 / win.dst_height.max(1) as f64);
    let level = overview::pick_overview_level(raster, factor);
    let resampling = request
        .resampling
        .for_shrink(residual_shrink(raster, Some(factor), level));
    let data = raster
        .read_resampled_f64(
            &band_indexes,
            (
                win.src_x as f64,
                win.src_y as f64,
                win.src_width as f64,
                win.src_height as f64,
            ),
            (win.dst_width, win.dst_height),
            resampling.into(),
        )
        .map_err(|e| format!("Failed to read bands {:?}: {}", bands, e))?;
    let plane_len = win.dst_width * win.dst_height;
    for (k, &nodata) in nd.per_band.iter().enumerate() {
        let src = &data[k * plane_len..(k + 1) * plane_len];
        let plane = &mut out[k * pixels..(k + 1) * pixels];
        for dy in 0..win.dst_height {
            let row = (win.dst_y + dy) * tile_size + win.dst_x;
            for dx in 0..win.dst_width {
                plane[row + dx] =
                    masked_sample(src[dy * win.dst_width + dx], nodata, nd.suppress_mask);
            }
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::georef::fixtures::{f64_dataset, synthetic_rpc, write_and_open};
    use terrio::{LazyRaster, RasterDataset};

    // ==================== Color Interpretation Tests ====================

    #[test]
    fn test_rgb_nodata_with_spectral_band_tags() {
        // Band 1 is Coastal, not Red: the nodata=0 suppression heuristic must not apply.
        let mut ds = f64_dataset(4, 4, vec![1.0; 48], Some(0.0));
        ds.band_metadata = ["Coastal", "Green", "Blue"]
            .iter()
            .map(|c| terrio::BandMetadata {
                color_interp: Some(c.to_string()),
                ..Default::default()
            })
            .collect();
        let r = in_memory(ds);
        assert_eq!(r.color_interp(1), Some("Coastal"));
        assert!(!resolve_rgb_nodata(&r, 1, 2, 3).suppress_mask);
    }

    // ==================== Coordinate Conversion Tests ====================

    #[test]
    fn test_tile_to_geo_bounds_zoom_0() {
        // At zoom 0, there's one tile covering the whole world
        let bounds = tile_to_geo_bounds(0, 0, 0);
        assert!(
            (bounds[0] - (-180.0)).abs() < 0.001,
            "min_lon should be -180"
        );
        assert!((bounds[2] - 180.0).abs() < 0.001, "max_lon should be 180");
        // Latitude is limited by Web Mercator projection (~85.05°)
        assert!(
            bounds[1] > -90.0 && bounds[1] < -80.0,
            "min_lat should be around -85"
        );
        assert!(
            bounds[3] > 80.0 && bounds[3] < 90.0,
            "max_lat should be around 85"
        );
    }

    #[test]
    fn test_tile_to_geo_bounds_zoom_1() {
        // At zoom 1, tile (0,0) should be NW quadrant
        let bounds = tile_to_geo_bounds(0, 0, 1);
        assert!(
            (bounds[0] - (-180.0)).abs() < 0.001,
            "min_lon should be -180"
        );
        assert!((bounds[2] - 0.0).abs() < 0.001, "max_lon should be 0");
        assert!(bounds[3] > 80.0, "max_lat should be > 80 (northern tile)");
    }

    #[test]
    fn test_tile_to_web_mercator_bounds_zoom_0() {
        let bounds = tile_to_web_mercator_bounds(0, 0, 0);
        // Full extent in Web Mercator
        let expected_extent = 20037508.342789244;
        assert!((bounds[0] - (-expected_extent)).abs() < 1.0);
        assert!((bounds[2] - expected_extent).abs() < 1.0);
        assert!((bounds[1] - (-expected_extent)).abs() < 1.0);
        assert!((bounds[3] - expected_extent).abs() < 1.0);
    }

    #[test]
    fn test_tile_to_web_mercator_bounds_symmetry() {
        // At zoom 1, tiles (0,0) and (1,1) should be symmetric about origin
        let nw = tile_to_web_mercator_bounds(0, 0, 1);
        let se = tile_to_web_mercator_bounds(1, 1, 1);

        assert!((nw[0] + se[2]).abs() < 1.0, "bounds should be symmetric");
        assert!((nw[3] + se[1]).abs() < 1.0, "bounds should be symmetric");
    }

    // ==================== Bounds Intersection Tests ====================

    #[test]
    fn test_bounds_intersect_overlapping() {
        let a = [0.0, 0.0, 10.0, 10.0];
        let b = [5.0, 5.0, 15.0, 15.0];
        assert!(
            bounds_intersect(a, b),
            "overlapping bounds should intersect"
        );
    }

    #[test]
    fn test_bounds_intersect_contained() {
        let a = [0.0, 0.0, 20.0, 20.0];
        let b = [5.0, 5.0, 15.0, 15.0];
        assert!(bounds_intersect(a, b), "contained bounds should intersect");
    }

    #[test]
    fn test_bounds_intersect_touching() {
        let a = [0.0, 0.0, 10.0, 10.0];
        let b = [10.0, 0.0, 20.0, 10.0];
        // Edge-touching bounds DO intersect in this implementation (non-strict inequality)
        assert!(
            bounds_intersect(a, b),
            "edge-touching bounds should intersect"
        );
    }

    #[test]
    fn test_bounds_intersect_disjoint() {
        let a = [0.0, 0.0, 10.0, 10.0];
        let b = [20.0, 20.0, 30.0, 30.0];
        assert!(
            !bounds_intersect(a, b),
            "disjoint bounds should not intersect"
        );
    }

    #[test]
    fn test_bounds_intersect_horizontal_gap() {
        let a = [-180.0, -10.0, -170.0, 10.0];
        let b = [170.0, -10.0, 180.0, 10.0];
        assert!(
            !bounds_intersect(a, b),
            "bounds with horizontal gap should not intersect"
        );
    }

    // ==================== TileRequest Tests ====================

    #[test]
    fn test_tile_request_copy() {
        let req = TileRequest {
            x: 10,
            y: 20,
            z: 5,
            tile_size: 256,
            resampling: TileResampling::Bilinear,
        };
        let copy = req;
        assert_eq!(copy.x, 10);
        assert_eq!(copy.y, 20);
        assert_eq!(copy.z, 5);
    }

    // ==================== Fixtures ====================

    fn in_memory(ds: RasterDataset) -> Raster {
        Raster::from_lazy(LazyRaster::from(ds), "mem", None)
    }

    /// Band 1 = column index + 1, so a warped value reads as the source x
    /// position it was sampled from.
    fn column_index(w: usize, h: usize) -> Vec<f64> {
        (0..w * h).map(|i| (i % w) as f64 + 1.0).collect()
    }

    /// UTM 32N, 1000x1000 @ 100 m around lon 10 / lat 45, one band per plane.
    fn utm_dataset(planes: Vec<f64>, nodata: Option<f64>) -> RasterDataset {
        let mut ds = f64_dataset(1000, 1000, planes, nodata);
        ds.set_geo_transform([528800.0, 100.0, 0.0, 5033600.0, 0.0, -100.0]);
        ds.raster.crs = SpatialRef::from_epsg(32632).unwrap().to_crs_info();
        ds
    }

    /// The synthetic RPC raster with a column-index band, written to a file.
    fn rpc_column_raster(name: &str) -> Raster {
        let ds = f64_dataset(100, 100, column_index(100, 100), None);
        write_and_open(name, &ds, Some(&synthetic_rpc()))
    }

    /// z=10 tile containing lon 10, lat 45 (inside the synthetic RPC footprint).
    fn rpc_tile_request() -> TileRequest {
        tile_at(10.0, 45.0, 10)
    }

    fn tile_at(lon: f64, lat: f64, z: u8) -> TileRequest {
        let n = 2_f64.powi(z as i32);
        let lat_r = lat.to_radians();
        TileRequest {
            x: ((lon + 180.0) / 360.0 * n).floor() as i32,
            y: ((1.0 - (lat_r.tan() + 1.0 / lat_r.cos()).ln() / PI) / 2.0 * n).floor() as i32,
            z,
            tile_size: 256,
            resampling: TileResampling::Bilinear,
        }
    }

    // ==================== Approximate Warp Tests ====================

    /// Largest difference between the approximate and the exact warp.
    fn max_approx_error(r: &mut Raster, req: &TileRequest) -> f64 {
        let approx = warp_bands(r, req, &[1]).unwrap().unwrap();
        let exact = warp_bands_with_error(r, req, &[1], 0.0).unwrap().unwrap();
        approx.planes[0]
            .iter()
            .zip(&exact.planes[0])
            .filter(|(a, e)| a.is_finite() && e.is_finite())
            .map(|(a, e)| (a - e).abs())
            .fold(0.0, f64::max)
    }

    #[test]
    fn test_approx_warp_matches_exact_utm() {
        let mut r = in_memory(utm_dataset(column_index(1000, 1000), None));
        let err = max_approx_error(&mut r, &rpc_tile_request());
        assert!(err < 0.2, "approx warp off by {} source px", err);
    }

    #[test]
    fn test_approx_warp_matches_exact_rpc() {
        let mut r = rpc_column_raster("rpc-approx");
        georef::set_rpc_elevation(
            r.path(),
            georef::RpcElevation {
                height: Some(800.0),
                ..Default::default()
            },
        );
        let err = max_approx_error(&mut r, &rpc_tile_request());
        georef::set_rpc_elevation(r.path(), Default::default());
        assert!(err < 0.2, "approx warp off by {} source px", err);
    }

    // ==================== Overview Tests ====================

    /// The RPC column-index raster with 2x/4x overviews in a `.ovr` sidecar.
    fn rpc_raster_with_overviews(name: &str) -> Raster {
        let path = rpc_column_raster(name).path().to_string();
        let _ = std::fs::remove_file(format!("{}.ovr", path));
        let options = terrio::ops::overview::OverviewOptions {
            levels: vec![2, 4],
            resampling: Resampling::Average,
            external: true,
            ..Default::default()
        };
        terrio::ops::overview::add_overviews(&path, &options).unwrap();
        Raster::open(&path).unwrap()
    }

    #[test]
    fn test_pick_overview_level() {
        let r = rpc_raster_with_overviews("ovr-pick");
        assert_eq!(overview::pick_overview_level(&r, 0.5), None);
        assert_eq!(overview::pick_overview_level(&r, 1.9), None);
        assert_eq!(overview::pick_overview_level(&r, 2.0), Some(0));
        assert_eq!(overview::pick_overview_level(&r, 3.9), Some(0));
        assert_eq!(overview::pick_overview_level(&r, 4.0), Some(1));
        assert_eq!(overview::pick_overview_level(&r, 100.0), Some(1));
    }

    #[test]
    fn test_rpc_overview_warp_matches_full_resolution() {
        let mut r = rpc_raster_with_overviews("ovr-rpc-warp");
        // z4 tile: ~6 source px per tile px on the finer (y) axis, so the 4x overview is used.
        let req = tile_at(10.0, 45.0, 4);
        let factor = tile_downsample_factor(&r, &req).unwrap();
        assert_eq!(overview::pick_overview_level(&r, factor), Some(1));

        let ovr = warp_bands(&mut r, &req, &[1]).unwrap().unwrap();
        // The same raster without overviews
        let mut full_res = rpc_column_raster("ovr-rpc-full");
        assert!(full_res.lazy.overviews().is_empty());
        let full = warp_bands(&mut full_res, &req, &[1]).unwrap().unwrap();

        let diffs: Vec<f64> = full.planes[0]
            .iter()
            .zip(&ovr.planes[0])
            .filter(|(a, b)| a.is_finite() && b.is_finite())
            .map(|(a, b)| (a - b).abs())
            .collect();
        assert!(diffs.len() > 100, "tile should overlap the footprint");
        // Values are source column indices: a misplaced overview (e.g. RPC not
        // rescaled) would be off by tens of columns, averaging by ~1-2.
        let mean = diffs.iter().sum::<f64>() / diffs.len() as f64;
        assert!(mean < 2.5, "overview tile off by {} source columns", mean);
    }

    // ==================== RPC Tests ====================

    #[test]
    fn test_rpc_dataset_geo_bounds() {
        let r = crate::geo::georef::fixtures::synthetic_rpc_raster("tile-rpc-bounds");
        let b = get_dataset_geo_bounds(&r).unwrap();
        assert!((b[0] - 9.495).abs() < 1e-3 && (b[3] - 45.505).abs() < 1e-3);
    }

    #[test]
    fn test_rpc_warp_fills_tile() {
        let mut r = crate::geo::georef::fixtures::synthetic_rpc_raster("tile-rpc-fill");
        let tile = warp_bands(&mut r, &rpc_tile_request(), &[1])
            .unwrap()
            .unwrap();
        assert!(
            tile.written.iter().all(|&w| w),
            "tile fully inside footprint"
        );
        assert!(tile.planes[0].iter().all(|&v| (v - 7.0).abs() < 1e-6));
    }

    // ==================== Raw Tile Tests ====================

    #[test]
    fn test_raw_tile_inside_footprint() {
        let mut r = crate::geo::georef::fixtures::synthetic_rpc_raster("tile-raw-inside");
        let samples = extract_raw_tile(&mut r, &rpc_tile_request(), &[1])
            .unwrap()
            .expect("tile overlaps the raster");
        assert_eq!(samples.len(), 256 * 256);
        assert!(samples.iter().all(|&v| (v - 7.0).abs() < 1e-6));
    }

    #[test]
    fn test_raw_tile_outside_raster_is_none() {
        let mut r = crate::geo::georef::fixtures::synthetic_rpc_raster("tile-raw-outside");
        let req = TileRequest {
            x: 0,
            y: 0,
            ..rpc_tile_request()
        };
        assert!(extract_raw_tile(&mut r, &req, &[1]).unwrap().is_none());
    }

    /// UTM raster whose columns < 500 are 0 padding on every band, the rest is
    /// `values` (one per band).
    fn half_padded_utm(values: &[f64], nodata: Option<f64>) -> RasterDataset {
        let planes = values
            .iter()
            .flat_map(|&v| (0..1000 * 1000).map(move |i| if i % 1000 < 500 { 0.0 } else { v }))
            .collect();
        utm_dataset(planes, nodata)
    }

    /// Zoom-12 tile holding the raster centre, where the padding edge (column 500) runs.
    fn padding_edge_tile() -> TileRequest {
        let to_lonlat = Transformer::new(
            &SpatialRef::from_epsg(32632).unwrap(),
            &SpatialRef::from_epsg(4326).unwrap(),
        )
        .unwrap();
        let (lon, lat) = to_lonlat.transform(578800.0, 4983600.0).unwrap();
        tile_at(lon, lat, 12)
    }

    #[test]
    fn test_raw_tile_padding_is_transparent_without_dark_fringe() {
        // No declared nodata: 0 is padding, and bilinear must not blend it into the edge.
        let mut r = in_memory(half_padded_utm(&[100.0], None));
        let samples = extract_raw_tile(&mut r, &padding_edge_tile(), &[1])
            .unwrap()
            .expect("tile overlaps the raster");
        assert!(samples.iter().any(|v| v.is_nan()), "padding should be NaN");
        assert!(samples.contains(&100.0), "data should remain");
        assert!(
            samples.iter().all(|&v| v.is_nan() || v == 100.0),
            "edge pixels blended with padding"
        );
    }

    #[test]
    fn test_lanczos_tile_keeps_flat_data_and_transparent_padding() {
        // Lanczos3 (the default) must also leave padding out of its 6x6 kernel.
        let mut r = in_memory(half_padded_utm(&[100.0], None));
        let request = TileRequest {
            resampling: TileResampling::default(),
            ..padding_edge_tile()
        };
        assert_eq!(request.resampling, TileResampling::Lanczos);
        let samples = extract_raw_tile(&mut r, &request, &[1])
            .unwrap()
            .expect("tile overlaps the raster");
        assert!(samples.iter().any(|v| v.is_nan()), "padding should be NaN");
        assert!(samples.iter().any(|v| !v.is_nan()), "data should remain");
        assert!(
            samples
                .iter()
                .all(|&v| v.is_nan() || (v - 100.0).abs() < 1e-3),
            "edge pixels blended with padding"
        );
    }

    #[test]
    fn test_resampling_kernels_differ_and_keep_separate_warps() {
        // A column ramp: each kernel gives its own values and is cached under
        // its own warp.
        let mut r = in_memory(utm_dataset(column_index(1000, 1000), None));
        let base = padding_edge_tile();
        let tile = |r: &mut Raster, resampling| {
            extract_raw_tile(r, &TileRequest { resampling, ..base }, &[1])
                .unwrap()
                .expect("tile overlaps the raster")
        };
        let nearest = tile(&mut r, TileResampling::Nearest);
        let lanczos = tile(&mut r, TileResampling::Lanczos);
        assert_eq!(r.warps.len(), 2);
        assert!(nearest
            .iter()
            .filter(|v| !v.is_nan())
            .all(|v| v.fract() == 0.0));
        assert!(
            lanczos.iter().any(|v| !v.is_nan() && v.fract() != 0.0),
            "Lanczos interpolates between columns"
        );
    }

    #[test]
    fn test_sharp_kernels_fall_back_to_bilinear_when_shrinking() {
        use TileResampling::*;
        assert_eq!(Lanczos.for_shrink(None), Lanczos);
        assert_eq!(Lanczos.for_shrink(Some(0.5)), Lanczos);
        assert_eq!(Lanczos.for_shrink(Some(2.0)), Lanczos);
        assert_eq!(Lanczos.for_shrink(Some(16.0)), Bilinear);
        assert_eq!(Cubic.for_shrink(Some(3.0)), Bilinear);
        assert_eq!(Nearest.for_shrink(Some(16.0)), Nearest);
    }

    #[test]
    fn test_zoomed_out_lanczos_tile_uses_bilinear_warp() {
        // 1000 px at 100 m seen at z8 (~600 m/px): shrink ~6 with no overview.
        let mut r = in_memory(utm_dataset(column_index(1000, 1000), None));
        let to_lonlat = Transformer::new(
            &SpatialRef::from_epsg(32632).unwrap(),
            &SpatialRef::from_epsg(4326).unwrap(),
        )
        .unwrap();
        let (lon, lat) = to_lonlat.transform(578800.0, 4983600.0).unwrap();
        let request = TileRequest {
            resampling: TileResampling::Lanczos,
            ..tile_at(lon, lat, 8)
        };
        extract_raw_tile(&mut r, &request, &[1]).unwrap();
        let kernels: Vec<_> = r.warps.keys().map(|k| k.resampling).collect();
        assert_eq!(kernels, vec![TileResampling::Bilinear]);
    }

    #[test]
    fn test_tile_resampling_deserializes_lowercase() {
        let k: TileResampling = serde_json::from_str("\"lanczos\"").unwrap();
        assert_eq!(k, TileResampling::Lanczos);
        let k: TileResampling = serde_json::from_str("\"cubic\"").unwrap();
        assert_eq!(Resampling::from(k), Resampling::Cubic);
    }

    #[test]
    fn test_raw_rgb_tile_masks_all_zero_pixels_only() {
        // RGB ortho with nodata=0 on every band: the heuristic keeps single zero
        // channels (dark water), but pixels that are 0 on all bands are padding.
        let mut ds = half_padded_utm(&[0.0, 50.0, 80.0], Some(0.0));
        ds.band_metadata = ["Red", "Green", "Blue"]
            .iter()
            .map(|c| terrio::BandMetadata {
                color_interp: Some(c.to_string()),
                ..Default::default()
            })
            .collect();
        let mut r = in_memory(ds);
        let samples = extract_raw_tile(&mut r, &padding_edge_tile(), &[1, 2, 3])
            .unwrap()
            .expect("tile overlaps the raster");
        let px = 256 * 256;
        let (red, green, blue) = (&samples[..px], &samples[px..2 * px], &samples[2 * px..]);
        for i in 0..px {
            if green[i].is_nan() {
                assert!(
                    red[i].is_nan() && blue[i].is_nan(),
                    "partially masked pixel {}",
                    i
                );
            } else {
                assert_eq!(
                    (red[i], green[i], blue[i]),
                    (0.0, 50.0, 80.0),
                    "pixel {}",
                    i
                );
            }
        }
        assert!(green.iter().any(|v| v.is_nan()), "padding should be NaN");
        assert!(green.iter().any(|v| !v.is_nan()), "data should remain");
    }

    /// Non-georeferenced 200x100 image: band 1 = column index + 1, band 2 = 5,
    /// with nodata 5 declared on band 2.
    fn pixel_raster() -> Raster {
        let mut planes = column_index(200, 100);
        planes.extend(vec![5.0; 200 * 100]);
        let mut ds = f64_dataset(200, 100, planes, None);
        ds.band_nodata = vec![None, Some(5.0)];
        in_memory(ds)
    }

    #[test]
    fn test_raw_pixel_tile_places_image_and_masks_nodata() {
        let mut r = pixel_raster();
        // z=0 covers the world; the 2°x1° image fills a few pixels at its center.
        let req = TileRequest {
            x: 0,
            y: 0,
            z: 0,
            tile_size: 256,
            resampling: TileResampling::Bilinear,
        };
        let samples = extract_raw_pixel_tile(&mut r, &req, &[1, 2])
            .unwrap()
            .expect("tile overlaps the image");
        assert_eq!(samples.len(), 2 * 256 * 256);
        let (band1, band2) = samples.split_at(256 * 256);
        let valid = band1.iter().filter(|v| !v.is_nan()).count();
        assert!(
            valid > 0 && valid < 256 * 256,
            "image fills part of the tile"
        );
        assert!(band1
            .iter()
            .all(|&v| v.is_nan() || (1.0..=200.0).contains(&v)));
        assert!(band2.iter().all(|v| v.is_nan()), "band 2 is all nodata");
    }

    #[test]
    fn test_raw_pixel_tile_outside_image_is_none() {
        let mut r = pixel_raster();
        // z=4 tile at the antimeridian, far from the image at 0,0.
        let req = TileRequest {
            x: 0,
            y: 0,
            z: 4,
            tile_size: 256,
            resampling: TileResampling::Bilinear,
        };
        assert!(extract_raw_pixel_tile(&mut r, &req, &[1])
            .unwrap()
            .is_none());
    }

    /// Pixel-space timings per kernel: `HEIMDALL_SMOKE_FILE=... cargo test --release
    /// smoke_pixel_kernels -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn smoke_pixel_kernels() {
        let path = std::env::var("HEIMDALL_SMOKE_FILE").expect("HEIMDALL_SMOKE_FILE");
        let mut r = Raster::open(&path).unwrap();
        let bands: Vec<i32> = (1..=r.band_count().min(3) as i32).collect();
        for resampling in [
            TileResampling::Nearest,
            TileResampling::Bilinear,
            TileResampling::Cubic,
            TileResampling::Lanczos,
        ] {
            for z in [2u8, 4, 6, 8, 10] {
                let req = TileRequest {
                    resampling,
                    ..tile_at(0.001, 0.001, z)
                };
                let t = std::time::Instant::now();
                let tile = extract_raw_pixel_tile(&mut r, &req, &bands).unwrap();
                println!(
                    "pixel {:?} z{}: {:?} some={}",
                    resampling,
                    z,
                    t.elapsed(),
                    tile.is_some()
                );
            }
        }
    }

    /// Smoke test on a real file: `HEIMDALL_SMOKE_FILE=/path/x.tif cargo test --release
    /// smoke_real_file -- --ignored --nocapture`. Renders tiles around the centre at
    /// several zooms and prints timings and coverage.
    #[test]
    #[ignore]
    fn smoke_real_file() {
        let path = std::env::var("HEIMDALL_SMOKE_FILE").expect("HEIMDALL_SMOKE_FILE");
        let start = std::time::Instant::now();
        let mut r = Raster::open(&path).unwrap();
        println!(
            "open: {:?} {}x{}x{}",
            start.elapsed(),
            r.width(),
            r.height(),
            r.band_count()
        );
        let b = get_dataset_geo_bounds(&r).unwrap();
        println!("bounds: {:?} method={:?}", b, georef::georef_method(&r));
        let (lon, lat) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
        let bands: Vec<i32> = (1..=r.band_count().min(3) as i32).collect();
        for resampling in [
            TileResampling::Nearest,
            TileResampling::Bilinear,
            TileResampling::Cubic,
            TileResampling::Lanczos,
        ] {
            for z in [8u8, 11, 13, 15, 17] {
                let req = TileRequest {
                    resampling,
                    ..tile_at(lon, lat, z)
                };
                let t = std::time::Instant::now();
                let tile = extract_raw_tile(&mut r, &req, &bands).unwrap();
                let first = t.elapsed();
                let next = TileRequest {
                    resampling,
                    ..tile_at(lon + 0.0001, lat, z)
                };
                let t = std::time::Instant::now();
                let _ = extract_raw_tile(&mut r, &next, &bands).unwrap();
                let again = t.elapsed();
                let nan = tile
                    .as_ref()
                    .map_or(0, |s| s.iter().filter(|v| v.is_nan()).count());
                let len = tile.as_ref().map_or(0, Vec::len);
                println!(
                    "{:?} z{}: first {:?}, cached {:?}, NaN {}/{}",
                    resampling, z, first, again, nan, len
                );
            }
        }
    }
}

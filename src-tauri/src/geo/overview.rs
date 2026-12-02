//! Overview (pyramid) selection for tile warps, and building `.ovr` sidecars.
//!
//! A zoomed-out tile otherwise decodes every full-resolution block it covers
//! (seconds per tile on large scenes), so tiles warp from the overview level
//! that matches their resolution.

use crate::geo::dataset_cache::Raster;
use terrio::ops::overview::{add_overviews_with_progress, OverviewOptions};
use terrio::ops::Resampling;

/// Coarsest overview whose resolution is still at least as fine as the
/// output, given how many full-resolution source pixels map onto one output
/// pixel. `None` means read full resolution. Levels index `overviews()`,
/// largest first.
pub fn pick_overview_level(raster: &Raster, src_px_per_dst_px: f64) -> Option<usize> {
    if !src_px_per_dst_px.is_finite() || src_px_per_dst_px <= 1.0 {
        return None;
    }
    let full_width = raster.width() as f64;
    let mut best: Option<(usize, f64)> = None;
    for (level, (w, _)) in raster.lazy.overviews().into_iter().enumerate() {
        let factor = full_width / w as f64;
        // Small tolerance: overview sizes round, so a 2x level may be 2.0005x.
        if factor <= src_px_per_dst_px * 1.01 && best.is_none_or(|(_, f)| factor > f) {
            best = Some((level, factor));
        }
    }
    best.map(|(level, _)| level)
}

/// Longest side above which a raster without overviews gets a suggestion to
/// build them: beyond this, zoomed-out tiles decode noticeably many blocks.
const SUGGEST_OVERVIEWS_MIN_SIZE: usize = 2048;

/// Whether `path` is remote or virtual, so it can't take a sidecar.
fn is_remote(path: &str) -> bool {
    path.starts_with("/vsi") || path.contains("://")
}

/// Whether to offer building overviews: a large local raster with none.
pub fn should_suggest_overviews(raster: &Raster, path: &str) -> bool {
    let longest = raster.width().max(raster.height());
    raster.lazy.overviews().is_empty() && longest > SUGGEST_OVERVIEWS_MIN_SIZE && !is_remote(path)
}

/// Power-of-two decimation factors down to the last level whose longest side
/// is still above one tile (256 px), like `gdaladdo` without explicit levels.
pub fn overview_factors(width: usize, height: usize) -> Vec<usize> {
    let longest = width.max(height);
    let mut factors = Vec::new();
    let mut f = 2usize;
    while longest / f > 256 {
        factors.push(f);
        f *= 2;
    }
    if factors.is_empty() && longest > 256 {
        factors.push(2);
    }
    factors
}

/// Build external (`.ovr`) overviews for the raster at `path`, leaving the
/// file itself untouched. `on_progress` receives 0.0..=1.0.
pub fn build_external_overviews(
    path: &str,
    mut on_progress: impl FnMut(f64),
) -> Result<(), String> {
    let raster =
        terrio::open_raster_lazy(path).map_err(|e| format!("Failed to open raster: {}", e))?;
    let factors = overview_factors(raster.width(), raster.height());
    drop(raster);
    if factors.is_empty() {
        return Ok(());
    }
    let options = OverviewOptions {
        levels: factors,
        resampling: Resampling::Average,
        external: true,
        compression: Some("LZW".to_string()),
        ..Default::default()
    };
    add_overviews_with_progress(path, &options, &mut |p| {
        on_progress(p);
        true
    })
    .map_err(|e| format!("Failed to build overviews: {}", e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::georef::fixtures::{f64_dataset, temp_path};

    fn gtiff(name: &str, w: usize, h: usize) -> String {
        let path = temp_path(name);
        let ds = f64_dataset(w, h, vec![9.0; w * h], None);
        terrio::write_raster_dataset(&ds, &path, &Default::default()).unwrap();
        path
    }

    #[test]
    fn test_overview_factors() {
        assert_eq!(overview_factors(9520, 19359), vec![2, 4, 8, 16, 32, 64]);
        assert_eq!(overview_factors(1024, 512), vec![2]);
        assert_eq!(overview_factors(300, 300), vec![2]);
        assert!(overview_factors(256, 100).is_empty());
    }

    #[test]
    fn test_should_suggest_overviews() {
        let path = gtiff("suggest", 3000, 100);
        let r = Raster::open(&path).unwrap();
        // Big enough, no overviews: suggested for a local path only.
        assert!(should_suggest_overviews(&r, &path));
        assert!(!should_suggest_overviews(
            &r,
            "/vsicurl/https://x/suggest.tif"
        ));
        assert!(!should_suggest_overviews(&r, "https://x/suggest.tif"));

        let small = gtiff("suggest-small", 2048, 2048);
        let r = Raster::open(&small).unwrap();
        assert!(!should_suggest_overviews(&r, &small));
    }

    #[test]
    fn test_build_external_overviews() {
        let path = gtiff("build-ovr", 3000, 1500);
        let _ = std::fs::remove_file(format!("{}.ovr", path));

        let mut progress = Vec::new();
        build_external_overviews(&path, |p| progress.push(p)).unwrap();
        assert!(progress.last().is_some_and(|&p| (p - 1.0).abs() < 1e-9));
        assert!(progress.windows(2).all(|w| w[1] >= w[0]));

        // Sidecar written; a fresh open sees the levels.
        let ovr = format!("{}.ovr", path);
        assert!(std::path::Path::new(&ovr).exists(), "no sidecar at {}", ovr);
        let r = Raster::open(&path).unwrap();
        assert_eq!(r.lazy.overviews().len(), 3);
        assert!(!should_suggest_overviews(&r, &path));
        assert_eq!(pick_overview_level(&r, 8.0), Some(2));
        let _ = std::fs::remove_file(ovr);
    }
}

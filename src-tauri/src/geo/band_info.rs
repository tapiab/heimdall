//! What each band of a raster holds: its label, wavelength and, for a VRT
//! stacking several files (one per sensor), which file it comes from.
//!
//! A VRT built with `gdalbuildvrt -separate` keeps only generic descriptions
//! ("<file> band 2"); the wavelengths are on the source files' bands, so they
//! are read from there.

use crate::geo::dataset_cache::Raster;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use terrio::ops::vrt::VrtDataset;
use terrio::LazyRaster;

/// Label and spectral position of one band.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BandInfo {
    /// 1-indexed band
    pub band: usize,
    pub description: Option<String>,
    /// Center wavelength in nanometres
    pub wavelength_nm: Option<f64>,
    /// STAC `eo:bands` common name (`red`, `nir`, `swir16`...)
    pub common_name: Option<String>,
    /// Index of the band's source group, for a multi-source VRT
    pub source: Option<usize>,
}

/// The bands of a VRT read from one source file (or one set of files).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceGroup {
    /// File name without extension and without the prefix shared by every group
    pub name: String,
    /// Source file path (the first one when the bands mosaic several files)
    pub path: String,
    /// 1-indexed VRT bands
    pub bands: Vec<usize>,
    /// Area covered by the group's sources, in the VRT's CRS
    pub native_bounds: [f64; 4],
    /// `native_bounds` in EPSG:4326 (filled in by the caller)
    pub bounds: [f64; 4],
    /// Source pixel size in the VRT's CRS units (the GSD for a projected CRS)
    pub pixel_size: f64,
    /// True colour bands of the group (1-indexed VRT bands), when they can be told apart
    pub rgb_bands: Option<[usize; 3]>,
}

/// Band labels, and source groups when the raster is a VRT of two or more files.
pub fn describe_bands(raster: &Raster) -> (Vec<BandInfo>, Vec<SourceGroup>) {
    let mut infos: Vec<BandInfo> = (1..=raster.band_count())
        .map(|band| band_info(&raster.lazy, band))
        .collect();
    let groups = if is_local_vrt(raster.path()) {
        vrt_source_groups(raster, &mut infos).unwrap_or_else(|e| {
            tracing::debug!("VRT sources of {}: {}", raster.path(), e);
            Vec::new()
        })
    } else {
        Vec::new()
    };
    (infos, groups)
}

fn is_local_vrt(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".vrt") && Path::new(path).is_file()
}

/// Description, wavelength and common name of a 1-indexed band.
fn band_info(lazy: &LazyRaster, band: usize) -> BandInfo {
    let meta = lazy.band_metadata().get(band - 1);
    let item = |key: &str| -> Option<String> {
        meta?
            .items
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let description = meta
        .and_then(|m| m.description.clone())
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());

    let central_um = lazy
        .band_metadata_item(band, "CENTRAL_WAVELENGTH_UM", "IMAGERY")
        .or_else(|| item("CENTRAL_WAVELENGTH_UM"))
        .and_then(|v| v.parse::<f64>().ok())
        .map(|um| um * 1000.0);
    let wavelength = item("wavelength")
        .and_then(|v| v.parse::<f64>().ok())
        .map(|value| {
            to_nm(
                value,
                item("wavelength_unit").or_else(|| item("wavelength_units")),
            )
        });
    let wavelength_nm = central_um
        .or(wavelength)
        .or_else(|| description.as_deref().and_then(wavelength_in_text))
        .filter(|nm| nm.is_finite() && *nm > 0.0);

    BandInfo {
        band,
        description,
        wavelength_nm,
        common_name: item("common_name").map(|n| n.to_ascii_lowercase()),
        source: None,
    }
}

/// A wavelength in nanometres from a value and its unit name. Without a unit,
/// small values are taken as micrometres (ENVI files often omit it).
fn to_nm(value: f64, unit: Option<String>) -> f64 {
    match unit.map(|u| u.to_ascii_lowercase()) {
        Some(u) if u.starts_with("nm") || u.starts_with("nanomet") => value,
        Some(u) if u.starts_with("um") || u.starts_with("µm") || u.starts_with("micro") => {
            value * 1000.0
        }
        Some(u) if u.starts_with("mm") || u.starts_with("millimet") => value * 1e6,
        _ if value < 30.0 => value * 1000.0,
        _ => value,
    }
}

/// A wavelength written in a description, such as "B0 @ 625nm" or "1.6 µm".
fn wavelength_in_text(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    for (unit, scale) in [("nm", 1.0), ("µm", 1000.0), ("um", 1000.0)] {
        let Some(end) = lower.find(unit) else {
            continue;
        };
        let number: String = lower[..end]
            .trim_end()
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if let Ok(value) = number.parse::<f64>() {
            return Some(value * scale);
        }
    }
    None
}

/// Group the VRT's bands by the file(s) they read, when there are two groups
/// or more; fill in each band's source, and its wavelength and label from the
/// source band when the VRT doesn't have them.
fn vrt_source_groups(raster: &Raster, infos: &mut [BandInfo]) -> Result<Vec<SourceGroup>, String> {
    let vrt_path = Path::new(raster.path());
    let vrt = VrtDataset::open(raster.path()).map_err(|e| e.to_string())?;
    if vrt.bands.len() != infos.len() {
        return Err("band count differs from the opened raster".into());
    }
    let dir = vrt_path.parent().unwrap_or(Path::new("."));
    let resolve = |filename: &str, relative: bool| -> PathBuf {
        if relative {
            dir.join(filename)
        } else {
            PathBuf::from(filename)
        }
    };

    // Group key: the sorted set of files a band reads
    let mut keys: Vec<Vec<PathBuf>> = Vec::new();
    let mut band_group: Vec<Option<usize>> = Vec::with_capacity(vrt.bands.len());
    for band in &vrt.bands {
        let mut files: Vec<PathBuf> = band
            .sources
            .iter()
            .map(|s| resolve(&s.filename, s.relative_to_vrt))
            .collect();
        files.sort();
        files.dedup();
        if files.is_empty() {
            band_group.push(None);
            continue;
        }
        let index = keys.iter().position(|k| *k == files).unwrap_or_else(|| {
            keys.push(files);
            keys.len() - 1
        });
        band_group.push(Some(index));
    }
    if keys.len() < 2 {
        return Ok(Vec::new());
    }

    // Source band metadata, for bands of a single file
    let mut opened: HashMap<PathBuf, Option<LazyRaster>> = HashMap::new();
    for (i, band) in vrt.bands.iter().enumerate() {
        infos[i].source = band_group[i];
        let [source] = band.sources.as_slice() else {
            continue;
        };
        let file = resolve(&source.filename, source.relative_to_vrt);
        let lazy = opened
            .entry(file.clone())
            .or_insert_with(|| terrio::open_raster_lazy(&file.to_string_lossy()).ok());
        let Some(lazy) = lazy else { continue };
        if source.band == 0 || source.band > lazy.band_count() {
            continue;
        }
        let from_source = band_info(lazy, source.band);
        let stem = file_stem(&file);
        let info = &mut infos[i];
        // Generic "<file> band N" descriptions (gdalbuildvrt -separate) say less than the source's
        let generic = info
            .description
            .as_deref()
            .is_none_or(|d| d.starts_with(&stem) || d.to_ascii_lowercase().starts_with("band "));
        if generic && from_source.description.is_some() {
            info.description = from_source.description;
        }
        info.wavelength_nm = info.wavelength_nm.or(from_source.wavelength_nm);
        info.common_name = info.common_name.take().or(from_source.common_name);
    }

    let gt = raster.lazy.geo_transform();
    let stems: Vec<String> = keys.iter().map(|files| file_stem(&files[0])).collect();
    let prefix = common_prefix(&stems);
    let groups = keys
        .iter()
        .enumerate()
        .map(|(g, files)| {
            let bands: Vec<usize> = (0..vrt.bands.len())
                .filter(|&i| band_group[i] == Some(g))
                .map(|i| i + 1)
                .collect();
            let sources = bands.iter().flat_map(|&b| vrt.bands[b - 1].sources.iter());
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            let mut scale = None;
            for s in sources {
                let [dx, dy, dw, dh] = s.dst_rect;
                x0 = x0.min(dx.max(0.0));
                y0 = y0.min(dy.max(0.0));
                x1 = x1.max((dx + dw).min(vrt.width as f64));
                y1 = y1.max((dy + dh).min(vrt.height as f64));
                if scale.is_none() && s.src_rect[2] > 0.0 {
                    scale = Some(dw / s.src_rect[2]);
                }
            }
            let corner = |px: f64, py: f64| {
                (
                    gt[0] + px * gt[1] + py * gt[2],
                    gt[3] + px * gt[4] + py * gt[5],
                )
            };
            let (ax, ay) = corner(x0, y0);
            let (bx, by) = corner(x1, y1);
            let name = stems[g].strip_prefix(prefix.as_str()).unwrap_or(&stems[g]);
            let name = if name.is_empty() {
                stems[g].clone()
            } else {
                name.to_string()
            };
            SourceGroup {
                name: if files.len() > 1 {
                    format!("{} (+{} files)", name, files.len() - 1)
                } else {
                    name
                },
                path: files[0].to_string_lossy().into_owned(),
                rgb_bands: pick_rgb(infos, &bands),
                bands,
                native_bounds: [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)],
                bounds: [0.0; 4],
                pixel_size: gt[1].abs() * scale.unwrap_or(1.0),
            }
        })
        .collect();
    Ok(groups)
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Prefix shared by every name, cut back to a separator so names stay readable.
fn common_prefix(names: &[String]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let mut len = first.len();
    for name in &names[1..] {
        len = len.min(
            first
                .bytes()
                .zip(name.bytes())
                .take_while(|(a, b)| a == b)
                .count(),
        );
    }
    let prefix = &first[..len];
    match prefix.rfind(['_', '-', '.', ' ']) {
        Some(end) => prefix[..=end].to_string(),
        None => String::new(),
    }
}

/// Red, green and blue bands among `bands` (1-indexed), by common name or
/// failing that by wavelength. `None` unless all three are found and distinct.
pub fn pick_rgb(infos: &[BandInfo], bands: &[usize]) -> Option<[usize; 3]> {
    // Visible range around each target, nm
    const TARGETS: [(&str, f64, f64, f64); 3] = [
        ("red", 650.0, 600.0, 700.0),
        ("green", 555.0, 510.0, 600.0),
        ("blue", 475.0, 430.0, 510.0),
    ];
    let candidates: Vec<&BandInfo> = bands.iter().filter_map(|&b| infos.get(b - 1)).collect();
    let distance = |info: &BandInfo, target: f64| {
        info.wavelength_nm
            .map_or(f64::MAX / 2.0, |w| (w - target).abs())
    };
    let mut picked = [0usize; 3];
    for (slot, (name, target, low, high)) in TARGETS.iter().enumerate() {
        let by_name = candidates
            .iter()
            .filter(|i| i.common_name.as_deref() == Some(*name))
            .min_by(|a, b| distance(a, *target).total_cmp(&distance(b, *target)));
        let by_wavelength = || {
            candidates
                .iter()
                .filter(|i| i.wavelength_nm.is_some_and(|w| (*low..=*high).contains(&w)))
                .min_by(|a, b| distance(a, *target).total_cmp(&distance(b, *target)))
        };
        picked[slot] = by_name.or_else(by_wavelength)?.band;
    }
    let [r, g, b] = picked;
    (r != g && g != b && r != b).then_some(picked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(band: usize, nm: Option<f64>, name: Option<&str>) -> BandInfo {
        BandInfo {
            band,
            wavelength_nm: nm,
            common_name: name.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn wavelength_units() {
        assert_eq!(to_nm(625.0, Some("nm".into())), 625.0);
        assert_eq!(to_nm(0.625, Some("Micrometers".into())), 625.0);
        assert_eq!(to_nm(1.6, None), 1600.0);
        assert_eq!(to_nm(842.0, None), 842.0);
        assert_eq!(wavelength_in_text("B0 @ 625nm"), Some(625.0));
        assert_eq!(wavelength_in_text("swir 1.6 um"), Some(1600.0));
        assert_eq!(wavelength_in_text("Band 1"), None);
    }

    #[test]
    fn rgb_by_common_name_in_any_order() {
        // seeing230: red, blue, green, nir
        let infos = vec![
            info(1, Some(625.0), Some("red")),
            info(2, Some(490.5), Some("blue")),
            info(3, Some(560.5), Some("green")),
            info(4, Some(842.0), Some("nir")),
        ];
        assert_eq!(pick_rgb(&infos, &[1, 2, 3, 4]), Some([1, 3, 2]));
    }

    #[test]
    fn rgb_by_nearest_wavelength() {
        let infos: Vec<BandInfo> = (0..32)
            .map(|i| info(i + 1, Some(442.0 + 15.0 * i as f64), None))
            .collect();
        let [r, g, b] = pick_rgb(&infos, &(1..=32).collect::<Vec<_>>()).unwrap();
        assert!((infos[r - 1].wavelength_nm.unwrap() - 650.0).abs() <= 7.5);
        assert!((infos[g - 1].wavelength_nm.unwrap() - 555.0).abs() <= 7.5);
        assert!((infos[b - 1].wavelength_nm.unwrap() - 475.0).abs() <= 7.5);
    }

    #[test]
    fn no_rgb_without_visible_bands() {
        let infos = vec![info(1, Some(1607.0), None), info(2, Some(11000.0), None)];
        assert_eq!(pick_rgb(&infos, &[1, 2]), None);
        assert_eq!(pick_rgb(&[info(1, None, None)], &[1]), None);
    }

    #[test]
    fn prefix_cut_at_separator() {
        let names = ["alxa_yam-20-seeing230_35974", "alxa_yam-20-hs100_454"].map(String::from);
        assert_eq!(common_prefix(&names), "alxa_yam-20-");
        let names = ["abc", "abd"].map(String::from);
        assert_eq!(common_prefix(&names), "");
    }

    /// Two single-band GeoTIFFs at different resolutions stacked in a VRT:
    /// bands grouped per file, with the files' wavelengths and footprints.
    #[test]
    fn vrt_groups_by_source_file() {
        use crate::geo::georef::fixtures::f64_dataset;
        let dir = std::env::temp_dir().join(format!("heimdall-vrt-groups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, w: usize, px: f64, wavelength: &str| {
            let mut ds = f64_dataset(w, w, vec![1.0; w * w], Some(0.0));
            ds.set_geo_transform([1000.0, px, 0.0, 2000.0, 0.0, -px]);
            ds.band_metadata = vec![terrio::BandMetadata {
                description: Some(format!("B0 @ {wavelength}nm")),
                items: vec![
                    ("wavelength".into(), wavelength.into()),
                    ("wavelength_unit".into(), "nm".into()),
                ],
                ..Default::default()
            }];
            terrio::write_raster_dataset(
                &ds,
                dir.join(name).to_str().unwrap(),
                &Default::default(),
            )
            .unwrap();
        };
        write("site-vnir_1.tif", 20, 1.0, "650");
        write("site-swir_2.tif", 4, 5.0, "1600");
        let vrt = r#"<VRTDataset rasterXSize="20" rasterYSize="20">
  <GeoTransform>1000, 1, 0, 2000, 0, -1</GeoTransform>
  <VRTRasterBand dataType="UInt16" band="1">
    <Description>site-vnir_1 band 1</Description>
    <SimpleSource><SourceFilename relativeToVRT="1">site-vnir_1.tif</SourceFilename><SourceBand>1</SourceBand>
      <SrcRect xOff="0" yOff="0" xSize="10" ySize="10"/><DstRect xOff="0" yOff="0" xSize="10" ySize="10"/></SimpleSource>
  </VRTRasterBand>
  <VRTRasterBand dataType="UInt16" band="2">
    <SimpleSource><SourceFilename relativeToVRT="1">site-swir_2.tif</SourceFilename><SourceBand>1</SourceBand>
      <SrcRect xOff="0" yOff="0" xSize="4" ySize="4"/><DstRect xOff="0" yOff="0" xSize="20" ySize="20"/></SimpleSource>
  </VRTRasterBand>
</VRTDataset>"#;
        let vrt_path = dir.join("stack.vrt");
        std::fs::write(&vrt_path, vrt).unwrap();

        let raster = Raster::open(vrt_path.to_str().unwrap()).unwrap();
        let (infos, groups) = describe_bands(&raster);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "vnir_1");
        assert_eq!(groups[0].bands, vec![1]);
        assert_eq!(groups[0].native_bounds, [1000.0, 1990.0, 1010.0, 2000.0]);
        assert_eq!(groups[0].pixel_size, 1.0);
        assert_eq!(groups[1].name, "swir_2");
        assert_eq!(groups[1].pixel_size, 5.0);
        assert_eq!(infos[0].source, Some(0));
        assert_eq!(infos[0].description.as_deref(), Some("B0 @ 650nm"));
        assert_eq!(infos[0].wavelength_nm, Some(650.0));
        assert_eq!(infos[1].wavelength_nm, Some(1600.0));
        assert_eq!(infos[1].source, Some(1));
    }

    /// `HEIMDALL_SMOKE_VRT=/path/stack.vrt cargo test smoke_band_info -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn smoke_band_info() {
        let path = std::env::var("HEIMDALL_SMOKE_VRT").expect("HEIMDALL_SMOKE_VRT");
        let raster = Raster::open(&path).unwrap();
        let start = std::time::Instant::now();
        let (infos, groups) = describe_bands(&raster);
        println!("described in {:?}", start.elapsed());
        for i in &infos {
            println!("{:?}", i);
        }
        for g in &groups {
            println!(
                "{} bands {:?} px {} rgb {:?} {:?}",
                g.name, g.bands, g.pixel_size, g.rgb_bands, g.native_bounds
            );
        }
    }
}

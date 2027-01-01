# Changelog

All notable changes to Heimdall will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Lanczos3, cubic and bilinear resampling per raster layer, with Lanczos3 as the default (Nearest keeps square pixels)
- Multi-sensor VRT stacks: a VRT stacking several files (e.g. `gdalbuildvrt -separate`) opens grayscale instead of as a meaningless RGB, and is split into one layer per source file: its bands only, its footprint, true colour when its wavelengths allow it, a heat colormap for thermal bands. The stack stays (hidden) as the shared dataset, so band math and cross-layer RGB can mix sensors. "One Layer per Sensor" re-splits a stack; projects save sensor layers
- Band labels from the file in every band selector ("3 · B2 @ 560nm (green)"), grouped by sensor for a stack. Wavelengths come from `CENTRAL_WAVELENGTH_UM` (IMAGERY domain), ENVI-style `wavelength`/`wavelength_unit` items or the description; a VRT's generic band descriptions are replaced by its source files'
- True colour by wavelength (or STAC common name) when a file doesn't tag its bands Red/Green/Blue
- Per-band display memory: switching bands restores each band's stretch, preset and colormap
- Spectrum by wavelength in region statistics: bands placed at their wavelength (log axis when the range spans VNIR to thermal), one coloured line per sensor of a stack, "Scale per sensor" to compare shapes across sensors of different units; wavelength and sensor columns in the table and CSV
- SECURITY.md with vulnerability reporting policy
- NOTICE file for third-party attributions (Apache 2.0 compliance)
- GitHub issue templates (bug reports, feature requests)
- GitHub pull request template with contribution checklist
- Structured logging with `tracing` crate

### Changed

- **GDAL removed.** Raster, vector and CRS support now comes from [terrio](https://github.com/opengeos/terrio), compiled into the app: no GDAL or PROJ to install, bundle or keep in sync with the Rust bindings
- Dropped formats terrio does not read: NITF, ECW, MrSID, GIF, BMP, HDF4 and USGS DEM. Added WebP and EHdr `.flt`
- Polynomial 2/3 and TPS georeferencing now resample with terrio's GDAL-compatible GCP warp; output grids can differ slightly from earlier versions
- Removed the Pixel Grid basemap: non-georeferenced images now show on a plain background (basemap None), and the previous basemap comes back when they are closed
- terrio comes from its 0.15.0 release on crates.io instead of a git commit
- Pinned GDAL dependency to specific commit for reproducible builds
- Improved documentation for unsafe Send/Sync implementations
- Replaced debug print statements with proper tracing macros

### Fixed

- Cross-layer RGB read band math and sensor layers from a dataset that doesn't exist, and always took band 1 and its statistics: each channel now takes the band its layer shows
- Band statistics stay aligned with their bands when one band has no valid pixel (e.g. a VRT sensor band that is all nodata): later bands no longer take the previous band's min/max, which made band switches look like they did nothing

### Security

- Enabled Content Security Policy (CSP) in Tauri configuration
- Added security contact and vulnerability reporting process

## [0.2.0] - 2025

### Added

- STAC (SpatioTemporal Asset Catalog) API browser
- Connect to STAC APIs (Earth Search, Planetary Computer, custom)
- Search imagery by collection, date range, cloud cover, and bounding box
- Load Cloud Optimized GeoTIFFs (COGs) directly from STAC assets
- Draw bounding box for spatial search filtering
- Display search result footprints on map

### Changed

- Improved linting and test infrastructure

## [0.1.0] - 2025

### Added

- Initial release
- Map visualization with MapLibre GL
- Layer management (raster and vector)
- Measurement tools
- Inspect tool for feature attributes
- Export functionality
- Elevation profile tool
- Annotation support
- Project save/load

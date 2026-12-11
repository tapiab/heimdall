# Changelog

All notable changes to Heimdall will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Lanczos3, cubic and bilinear resampling per raster layer, with Lanczos3 as the default (Nearest keeps square pixels)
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
- Pinned GDAL dependency to specific commit for reproducible builds
- Improved documentation for unsafe Send/Sync implementations
- Replaced debug print statements with proper tracing macros

### Fixed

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

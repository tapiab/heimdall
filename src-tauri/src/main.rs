// Prevents additional console window on Windows in release
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod geo;

use commands::app::{get_version, read_config, write_config};
use commands::georef::{apply_georeference, calculate_transformation};
use commands::raster::{
    build_overviews, close_dataset, get_band_profile, get_histogram, get_image_statistics,
    get_raster_stats, get_raw_tile, get_region_statistics, open_raster, query_pixel_value,
    query_pixel_value_at_pixel, reload_raster, set_rpc_elevation, use_online_dem,
};
use commands::stac::{
    browse_static_collection, connect_stac_api, fetch_stac_resource, fetch_stac_thumbnail,
    get_static_catalog_children, list_stac_collections, open_stac_asset, search_stac_items,
};
use commands::vector::open_vector;
use geo::dataset_cache::DatasetCache;

/// Configure terrio's remote reads and block cache. Must run before any raster
/// is opened: the cache size is read once.
fn init_terrio() {
    let defaults = [
        // Decoded block cache, in MB (also read by terrio as GDAL_CACHEMAX).
        ("TERRIO_CACHEMAX", "512"),
        (
            "TERRIO_HTTP_USERAGENT",
            concat!("Heimdall/", env!("CARGO_PKG_VERSION")),
        ),
        ("TERRIO_HTTP_CONNECTTIMEOUT", "60"),
        ("TERRIO_HTTP_TIMEOUT", "120"),
        // 512 KB range requests instead of 16 KB: far fewer round trips on COGs.
        ("CPL_VSIL_CURL_CHUNK_SIZE", "524288"),
        ("CPL_VSIL_CURL_CACHE_SIZE", "200000000"),
        // Signed asset URLs (S3, Planetary Computer) redirect to other hosts.
        ("TERRIO_HTTP_FOLLOW_CROSS_ORIGIN", "YES"),
    ];
    for (key, value) in defaults {
        if std::env::var_os(key).is_none() {
            std::env::set_var(key, value);
        }
    }
    println!("[terrio] Initialized for remote access");
}

fn main() {
    // Fix EGL_BAD_PARAMETER error on Arch Linux and other distros with newer Mesa
    // This must be set before WebKitGTK initializes
    #[cfg(target_os = "linux")]
    {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    // Before any raster is opened
    init_terrio();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_fs::init())
        .manage(DatasetCache::new(10))
        .invoke_handler(tauri::generate_handler![
            get_version,
            read_config,
            write_config,
            open_raster,
            reload_raster,
            get_raw_tile,
            set_rpc_elevation,
            build_overviews,
            use_online_dem,
            get_raster_stats,
            get_histogram,
            get_image_statistics,
            close_dataset,
            open_vector,
            query_pixel_value,
            query_pixel_value_at_pixel,
            get_band_profile,
            get_region_statistics,
            // STAC commands
            connect_stac_api,
            list_stac_collections,
            search_stac_items,
            open_stac_asset,
            // Static STAC catalog commands
            get_static_catalog_children,
            fetch_stac_resource,
            fetch_stac_thumbnail,
            browse_static_collection,
            // Georeferencing commands
            calculate_transformation,
            apply_georeference
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

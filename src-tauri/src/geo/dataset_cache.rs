//! Open rasters, pooled per layer.
//!
//! A layer's file is opened as up to `POOL_SIZE` terrio `LazyRaster` handles so
//! that many tiles of one layer render concurrently: each handle reads with
//! `&mut self`, so a handle serves one tile at a time. Handles past the first
//! open on demand, so a remote raster costs one header fetch until it is busy.

use crate::geo::georef::RpcModel;
use lru::LruCache;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard};
use terrio::ops::rpc::Rpc;
use terrio::LazyRaster;

/// State shared by every handle of one opened file.
pub struct RasterShared {
    /// RPC model read from the file at open, if any.
    pub rpc: Option<Rpc>,
    /// RPC transformer for the current elevation settings, built on first use.
    pub rpc_model: Mutex<Option<RpcModel>>,
}

/// One open handle on a raster file.
pub struct Raster {
    pub lazy: LazyRaster,
    path: String,
    shared: Arc<RasterShared>,
    /// Tile warps kept between tiles, keyed by the tile extractor.
    pub(crate) warps: HashMap<crate::geo::tile_extractor::WarpKey, terrio::ops::warp::RegionWarp>,
}

impl Raster {
    /// Open `path` (local file, or a remote URL terrio understands).
    pub fn open(path: &str) -> Result<Self, String> {
        let lazy = terrio::open_raster_lazy(path).map_err(|e| e.to_string())?;
        let rpc = lazy.rpc().ok().flatten();
        Ok(Self::with_shared(
            lazy,
            path,
            Arc::new(RasterShared {
                rpc,
                rpc_model: Mutex::new(None),
            }),
        ))
    }

    fn with_shared(lazy: LazyRaster, path: &str, shared: Arc<RasterShared>) -> Self {
        Self {
            lazy,
            path: path.to_string(),
            shared,
            warps: HashMap::new(),
        }
    }

    /// Another handle on `path`, sharing `shared` with the handles already open.
    fn open_shared(path: &str, shared: &Arc<RasterShared>) -> Result<Self, String> {
        let lazy = terrio::open_raster_lazy(path).map_err(|e| e.to_string())?;
        Ok(Self::with_shared(lazy, path, Arc::clone(shared)))
    }

    /// Wrap an already opened raster (tests, in-memory data).
    #[cfg(test)]
    pub fn from_lazy(lazy: LazyRaster, path: &str, rpc: Option<Rpc>) -> Self {
        Self::with_shared(
            lazy,
            path,
            Arc::new(RasterShared {
                rpc,
                rpc_model: Mutex::new(None),
            }),
        )
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn shared(&self) -> &RasterShared {
        &self.shared
    }

    pub fn width(&self) -> usize {
        self.lazy.width()
    }

    pub fn height(&self) -> usize {
        self.lazy.height()
    }

    pub fn band_count(&self) -> usize {
        self.lazy.band_count()
    }

    /// Nodata value of a 1-indexed band.
    pub fn band_nodata(&self, band: usize) -> Option<f64> {
        self.lazy.band_nodata(band)
    }

    /// Color interpretation name of a 1-indexed band ("Red", "Gray", ...).
    pub fn color_interp(&self, band: usize) -> Option<&str> {
        self.lazy
            .band_metadata()
            .get(band.checked_sub(1)?)?
            .color_interp
            .as_deref()
    }

    /// Samples of `bands` (1-indexed) in a full-resolution window, band-major.
    pub fn read_f64(
        &mut self,
        bands: &[usize],
        x: usize,
        y: usize,
        width: usize,
        height: usize,
    ) -> Result<Vec<f64>, String> {
        let ds = self
            .lazy
            .read_window(
                terrio::Window::new(x, y, width, height),
                &terrio::WindowOptions {
                    bands: bands.to_vec(),
                    overview: None,
                },
            )
            .map_err(|e| e.to_string())?;
        Ok(ds.raster.data.to_f64_vec())
    }

    /// Samples of `bands` in the full-resolution window `(x, y, width, height)`
    /// resampled to `size` with `resampling`, band-major. Reads a matching overview when there is
    /// one, like GDAL's `RasterIO` with a smaller buffer.
    pub fn read_resampled_f64(
        &mut self,
        bands: &[usize],
        window: (f64, f64, f64, f64),
        size: (usize, usize),
        resampling: terrio::ops::Resampling,
    ) -> Result<Vec<f64>, String> {
        let ds = self
            .lazy
            .read_resampled(&terrio::ResampledReadOptions {
                bands: bands.to_vec(),
                window: Some(window),
                size,
                resampling,
                overview: terrio::ops::overview::OverviewSelection::Auto,
            })
            .map_err(|e| e.to_string())?;
        Ok(ds.raster.data.to_f64_vec())
    }
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<Raster>();
};

/// Number of handles per layer: this many tiles of one layer render at once.
const POOL_SIZE: usize = 8;

/// A borrowed handle, released when dropped.
pub struct Checkout<'a>(MutexGuard<'a, Option<Raster>>);

impl Deref for Checkout<'_> {
    type Target = Raster;
    fn deref(&self) -> &Raster {
        self.0.as_ref().expect("checked-out slot is open")
    }
}

impl DerefMut for Checkout<'_> {
    fn deref_mut(&mut self) -> &mut Raster {
        self.0.as_mut().expect("checked-out slot is open")
    }
}

/// The handles of one registered layer.
pub struct DatasetPool {
    path: String,
    shared: Arc<RasterShared>,
    slots: Vec<Mutex<Option<Raster>>>,
}

impl DatasetPool {
    fn new(raster: Raster) -> Self {
        let path = raster.path().to_string();
        let shared = Arc::clone(&raster.shared);
        let mut slots = Vec::with_capacity(POOL_SIZE);
        slots.push(Mutex::new(Some(raster)));
        slots.extend((1..POOL_SIZE).map(|_| Mutex::new(None)));
        Self {
            path,
            shared,
            slots,
        }
    }

    /// Borrow a handle: an idle open one, else a new one in a free slot, else
    /// wait for the first.
    pub fn checkout(&self) -> Checkout<'_> {
        let mut free = None;
        for slot in &self.slots {
            if let Ok(guard) = slot.try_lock() {
                if guard.is_some() {
                    return Checkout(guard);
                }
                free.get_or_insert(guard);
            }
        }
        if let Some(mut guard) = free {
            match Raster::open_shared(&self.path, &self.shared) {
                Ok(raster) => {
                    *guard = Some(raster);
                    return Checkout(guard);
                }
                Err(e) => eprintln!("[DatasetCache] reopen failed: {}", e),
            }
        }
        Checkout(self.slots[0].lock().unwrap())
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

pub struct DatasetCache {
    inner: Mutex<LruCache<String, Arc<DatasetPool>>>,
}

impl DatasetCache {
    pub fn new(capacity: usize) -> Self {
        let cap = NonZeroUsize::new(capacity).unwrap_or(NonZeroUsize::new(10).unwrap());
        Self {
            inner: Mutex::new(LruCache::new(cap)),
        }
    }

    pub fn add(&self, id: String, raster: Raster) {
        let pool = Arc::new(DatasetPool::new(raster));
        self.inner.lock().unwrap().put(id, pool);
    }

    pub fn get_path(&self, id: &str) -> Option<String> {
        let mut cache = self.inner.lock().unwrap();
        cache.get(id).map(|p| p.path().to_string())
    }

    /// Returns a shared pool handle. Call `.checkout()` to borrow a raster.
    pub fn get_pool(&self, id: &str) -> Option<Arc<DatasetPool>> {
        let mut cache = self.inner.lock().unwrap();
        cache.get(id).map(Arc::clone)
    }

    /// Replace a dataset's handles with freshly opened ones, e.g. so they pick
    /// up a newly built `.ovr`. Tiles in flight keep their old pool alive.
    pub fn reopen(&self, id: &str) -> Result<(), String> {
        let path = self.get_path(id).ok_or("Dataset not found")?;
        let raster = Raster::open(&path).map_err(|e| format!("reopen: {}", e))?;
        self.add(id.to_string(), raster);
        Ok(())
    }

    /// Remove a dataset, returning its path.
    pub fn remove(&self, id: &str) -> Option<String> {
        let mut cache = self.inner.lock().unwrap();
        cache.pop(id).map(|p| p.path().to_string())
    }

    /// Whether any cached dataset was opened from `path`.
    pub fn has_path(&self, path: &str) -> bool {
        let cache = self.inner.lock().unwrap();
        cache.iter().any(|(_, p)| p.path() == path)
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::georef::fixtures::temp_path;

    /// A 2x1 lossless RGB WebP. terrio reads WebP only with its `webp` feature.
    const WEBP: &[u8] = &[
        0x52, 0x49, 0x46, 0x46, 0x1e, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x4c, 0x11, 0x00, 0x00, 0x00, 0x2f, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x10, 0xf3, 0xbf, 0xff,
        0xf3, 0x1f, 0x0e, 0x32, 0xa2, 0xff, 0x01, 0x00,
    ];

    #[test]
    fn opens_webp() {
        let path = temp_path("tiny").replace(".tif", ".webp");
        std::fs::write(&path, WEBP).unwrap();
        let raster = Raster::open(&path).expect("open WebP");
        assert_eq!((raster.width(), raster.height()), (2, 1));
        std::fs::remove_file(&path).ok();
    }
}

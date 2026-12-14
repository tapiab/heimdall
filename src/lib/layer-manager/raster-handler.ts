/**
 * Raster layer handling - loading, stretch, band selection
 * @module layer-manager/raster-handler
 */

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { showToast, showError, showLoading, hideLoading, confirmDialog } from '../notifications';
import { setupTileProtocol } from './tile-protocol';
import { invalidateRawTiles } from './raw-tiles';
import { invalidateImageStatistics } from './image-stats';
import type { ColormapName } from './colormaps';
import { logger } from '../logger';
import {
  DEFAULT_STRETCH_PRESET,
  getBandHistogram,
  invalidateBandHistograms,
  presetLimits,
  presetNeedsHistogram,
  greyWorldStretch,
  histogramMean,
} from './stretch-presets';
import { compileBandMath, sampleBandMathStretch } from './band-math';
import { addDerivedLayer } from './composition-handler';
import { defaultSensorDisplay, layerBands } from './bands';
import {
  DEFAULT_RESAMPLING,
  toResamplingKernel,
  type BandInfo,
  type BandMathSettings,
  type LayerManagerInterface,
  type RasterLayer,
  type BandStats,
  type DisplayMode,
  type RasterAdjust,
  type RgbBands,
  type RpcElevation,
  type SourceGroup,
  type StretchPreset,
} from './types';

const log = logger.child('LayerManager:Raster');

/** Metadata returned from backend when opening a raster */
interface RasterMetadata {
  id: string;
  path: string;
  width: number;
  height: number;
  bands: number;
  bounds: [number, number, number, number];
  native_bounds?: [number, number, number, number];
  projection?: string;
  pixel_size?: [number, number];
  nodata?: number | null;
  band_stats: BandStats[];
  is_georeferenced: boolean;
  georef_method?: 'geotransform' | 'rpc' | 'none';
  rpc_default_height?: number | null;
  suggest_overviews?: boolean;
  /** 1-indexed true colour bands: tagged Red/Green/Blue, else by wavelength */
  rgb_bands?: [number, number, number] | null;
  band_info?: BandInfo[];
  /** A VRT's bands grouped by source file, when it stacks 2+ files */
  sources?: SourceGroup[];
}

/**
 * Display mode of a newly opened raster: RGB for true colour bands, and for
 * 3+ untagged bands of one file (most likely RGB). A stack of several sensors
 * has no single RGB: grayscale.
 */
export function defaultDisplayMode(metadata: {
  bands: number;
  rgb_bands?: [number, number, number] | null;
  sources?: SourceGroup[];
}): DisplayMode {
  if (metadata.rgb_bands) return 'rgb';
  if ((metadata.sources?.length ?? 0) >= 2) return 'grayscale';
  return metadata.bands >= 3 ? 'rgb' : 'grayscale';
}

/** RGB bands for a new layer: the color-tagged ones, else the first three. */
export function defaultRgbBands(tagged?: [number, number, number] | null): RgbBands {
  const [r, g, b] = tagged ?? [1, 2, 3];
  return { r, g, b };
}

/** Paths whose overview prompt was declined this session (don't nag on reopen). */
const declinedOverviewPaths = new Set<string>();
/** Paths with an overview prompt on screen or queued (one prompt per file). */
const pendingOverviewPaths = new Set<string>();

/**
 * Margin added around an RPC footprint for the map source bounds. Picking a
 * DEM or height shifts the footprint; tiles outside source bounds are never
 * requested, so leave room rather than rebuilding the source.
 */
const RPC_BOUNDS_MARGIN = 0.1;

function padBounds(
  bounds: [number, number, number, number],
  ratio: number
): [number, number, number, number] {
  const dx = (bounds[2] - bounds[0]) * ratio;
  const dy = (bounds[3] - bounds[1]) * ratio;
  return [
    Math.max(bounds[0] - dx, -180),
    Math.max(bounds[1] - dy, -85.0511),
    Math.min(bounds[2] + dx, 180),
    Math.min(bounds[3] + dy, 85.0511),
  ];
}

/** Options for opening a raster file */
export interface AddRasterOptions {
  /**
   * For a VRT stacking several sensors: hide the stack and add one layer per
   * sensor (default true; projects restore their own sensor layers).
   */
  splitSources?: boolean;
}

/**
 * Add a raster layer from a file path
 * @param manager - The LayerManager instance
 * @param filePath - Path to the raster file
 * @returns Layer metadata
 */
export async function addRasterLayer(
  manager: LayerManagerInterface,
  filePath: string,
  options: AddRasterOptions = {}
): Promise<RasterMetadata> {
  const fileName = filePath.split('/').pop()?.split('\\').pop() || 'Unknown';
  showLoading(`Loading ${fileName}...`);
  try {
    // Open the raster in the backend
    const metadata = await invoke<RasterMetadata>('open_raster', { path: filePath });
    log.debug('Opened raster', { id: metadata.id, fileName, bands: metadata.bands });
    log.debug('Band stats', { band_stats: metadata.band_stats });

    // Get stats for first band (default)
    const defaultBandStats = metadata.band_stats[0] || { min: 0, max: 255 };
    const rgbBands = defaultRgbBands(metadata.rgb_bands);

    // Store layer info with stretch parameters
    const layerData: RasterLayer = {
      ...metadata,
      visible: true,
      opacity: 1.0,
      type: 'raster',
      // Display mode: 'grayscale', 'rgb', or 'crossLayerRgb'
      displayMode: defaultDisplayMode(metadata),
      // Min/max until the default preset's histogram arrives
      stretchPreset: 'minmax',
      // Grayscale settings
      band: 1,
      stretch: {
        min: defaultBandStats.min,
        max: defaultBandStats.max,
        gamma: 1.0,
      },
      // RGB settings
      rgbBands,
      rgbStretch: {
        r: {
          min: metadata.band_stats[rgbBands.r - 1]?.min || 0,
          max: metadata.band_stats[rgbBands.r - 1]?.max || 255,
          gamma: 1.0,
        },
        g: {
          min: metadata.band_stats[rgbBands.g - 1]?.min || 0,
          max: metadata.band_stats[rgbBands.g - 1]?.max || 255,
          gamma: 1.0,
        },
        b: {
          min: metadata.band_stats[rgbBands.b - 1]?.min || 0,
          max: metadata.band_stats[rgbBands.b - 1]?.max || 255,
          gamma: 1.0,
        },
      },
    };

    // Handle non-georeferenced images
    if (!metadata.is_georeferenced) {
      // Auto-disable basemap for non-georeferenced images
      manager.mapManager.setBasemap('none');
      const basemapSelect = document.getElementById('basemap-select') as HTMLSelectElement | null;
      if (basemapSelect) basemapSelect.value = 'none';
    } else {
      // For geo-referenced images, exit pixel coordinate mode if we were in it
      if (manager.mapManager.isPixelCoordMode()) {
        manager.mapManager.setPixelCoordMode(false, null);
      }
    }

    manager.layers.set(metadata.id, layerData);

    // Add to layer order (on top)
    manager.layerOrder.push(metadata.id);

    // Create a unique protocol for this layer's current settings
    const protocolName = `raster-${metadata.id}`;
    setupTileProtocol(manager, protocolName, metadata.id, layerData);

    // Add to map
    const sourceId = `raster-source-${metadata.id}`;
    const layerId = `raster-layer-${metadata.id}`;

    // For non-georeferenced images, use pseudo-geographic bounds
    let mapBounds = metadata.bounds;
    if (metadata.georef_method === 'rpc') {
      mapBounds = padBounds(metadata.bounds, RPC_BOUNDS_MARGIN);
    } else if (!metadata.is_georeferenced) {
      // Scale image to fit within valid lat/lon bounds
      const scale = 0.01;
      const halfWidth = (metadata.width * scale) / 2;
      const halfHeight = (metadata.height * scale) / 2;
      const clampedHalfHeight = Math.min(halfHeight, 85);
      mapBounds = [-halfWidth, -clampedHalfHeight, halfWidth, clampedHalfHeight];
      // Store the scale for coordinate display
      layerData.pixelScale = scale;
      layerData.pixelOffset = { x: halfWidth, y: clampedHalfHeight };
      // Update layer bounds to use map coordinates
      layerData.bounds = mapBounds;
      // Set pixel coordinate mode with scale info
      manager.mapManager.setPixelCoordMode(true, {
        width: metadata.width,
        height: metadata.height,
        scale,
        offsetX: halfWidth,
        offsetY: clampedHalfHeight,
      });
    }

    manager.mapManager.addSource(sourceId, {
      type: 'raster',
      tiles: [`${protocolName}://{z}/{x}/{y}`],
      tileSize: 256,
      bounds: mapBounds,
      minzoom: 0,
      maxzoom: 22,
    });

    manager.mapManager.addLayer({
      id: layerId,
      type: 'raster',
      source: sourceId,
      paint: {
        'raster-opacity': 1,
      },
    });

    // Select this layer for controls
    manager.selectedLayerId = metadata.id;

    // Update UI
    manager.updateLayerPanel();
    manager.updateDynamicControls();

    // Fit to layer bounds
    if (!metadata.is_georeferenced) {
      manager.mapManager.fitBounds([
        [mapBounds[0], mapBounds[1]],
        [mapBounds[2], mapBounds[3]],
      ]);
    } else {
      manager.mapManager.fitBounds([
        [metadata.bounds[0], metadata.bounds[1]],
        [metadata.bounds[2], metadata.bounds[3]],
      ]);
    }

    const sensors = metadata.sources?.length ?? 0;
    if (sensors >= 2 && options.splitSources !== false) {
      splitBySensor(manager, metadata.id);
      showToast(`Loaded ${fileName}: ${sensors} sensors`, 'success', 2500);
    } else {
      showToast(`Loaded ${fileName}`, 'success', 2000);
    }
    // Not awaited: tiles render with min/max meanwhile, then redraw from cache
    void applyStretchPreset(manager, metadata.id, DEFAULT_STRETCH_PRESET);
    if (metadata.georef_method === 'rpc') {
      void applyDefaultRpcElevation(manager, metadata.id);
    }
    if (metadata.suggest_overviews) {
      // Not awaited: the layer is usable meanwhile, and callers restoring
      // several layers shouldn't block on the prompt.
      void offerOverviews(manager, metadata.id);
    }
    return metadata;
  } catch (error) {
    log.error('Failed to add raster layer', { error: String(error) });
    showError('Failed to load raster', error instanceof Error ? error : String(error));
    throw error;
  } finally {
    hideLoading();
  }
}

/**
 * Add a layer showing one sensor of a multi-sensor stack: its bands only,
 * over its own footprint, reading the stack's dataset (no copy). It lives as
 * long as the stack layer.
 * @returns The new layer ID, or null if the stack has no such sensor
 */
export function createSensorLayer(
  manager: LayerManagerInterface,
  stackId: string,
  sensorIndex: number
): string | null {
  const stack = manager.layers.get(stackId) as RasterLayer | undefined;
  const source = stack?.type === 'raster' ? stack.sources?.[sensorIndex] : undefined;
  if (!stack || !source || stack.sourceLayerId) return null;

  const id = `sensor-${sensorIndex}-${Date.now()}`;
  const display = defaultSensorDisplay(stack, source);
  const stats = (band: number) => stack.band_stats[band - 1] ?? { min: 0, max: 255 };
  const stretchOf = (band: number) => ({ min: stats(band).min, max: stats(band).max, gamma: 1 });
  const layer: RasterLayer = {
    ...stack,
    id,
    displayName: source.name,
    sourceLayerId: stackId,
    isSensorLayer: true,
    sensorIndex,
    bandSubset: [...source.bands],
    bounds: source.bounds,
    visible: true,
    opacity: 1,
    displayMode: display.displayMode,
    band: display.band,
    colormap: display.colormap,
    stretch: stretchOf(display.band),
    stretchPreset: 'minmax',
    equalize: false,
    bandMath: null,
    bandDisplay: {},
    rgbBands: display.rgbBands,
    rgbStretch: {
      r: stretchOf(display.rgbBands.r),
      g: stretchOf(display.rgbBands.g),
      b: stretchOf(display.rgbBands.b),
    },
    adjust: stack.adjust ? { ...stack.adjust } : undefined,
    // Overviews are built on the stack's files
    suggest_overviews: false,
  };
  setupTileProtocol(manager, `raster-${id}`, id, layer);
  addDerivedLayer(manager, layer);
  void applyStretchPreset(manager, id, DEFAULT_STRETCH_PRESET);
  return id;
}

/**
 * Show a multi-sensor stack as one layer per sensor: the stack is hidden and
 * each sensor gets a layer, finest resolution on top.
 * @returns IDs of the sensor layers
 */
export function splitBySensor(manager: LayerManagerInterface, stackId: string): string[] {
  const stack = manager.layers.get(stackId) as RasterLayer | undefined;
  const sources = stack?.type === 'raster' ? (stack.sources ?? []) : [];
  if (!stack || sources.length < 2) return [];
  if (stack.visible) {
    stack.visible = false;
    manager.mapManager.setLayerVisibility(`raster-layer-${stackId}`, false);
  }
  const coarseFirst = sources
    .map((source, index) => ({ source, index }))
    .sort((a, b) => b.source.pixel_size - a.source.pixel_size);
  return coarseFirst
    .map(({ index }) => createSensorLayer(manager, stackId, index))
    .filter((id): id is string => id !== null);
}

/**
 * Set layer stretch parameters
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 * @param min - Min value
 * @param max - Max value
 * @param gamma - Gamma value
 */
export function setLayerStretch(
  manager: LayerManagerInterface,
  id: string,
  min: number,
  max: number,
  gamma: number
): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer) return;

  layer.stretch = { min, max, gamma };
  layer.stretchPreset = 'custom';
  manager.refreshLayerTiles(id);
}

/** Dataset holding a layer's pixels (a same-layer composition reads its source) */
function datasetOf(layer: RasterLayer): string {
  return layer.sourceLayerId ?? layer.id;
}

/**
 * Set stretch limits from a preset (percentiles, min/max or bit depth), for
 * the grayscale band, the RGB channels, or both. Percentile presets fetch the
 * band histograms first. Returns false when the preset doesn't apply (e.g.
 * unknown bit depth); the stretch is then left unchanged.
 */
export async function applyStretchPreset(
  manager: LayerManagerInterface,
  id: string,
  preset: StretchPreset,
  scope: 'all' | 'grayscale' | 'rgb' = 'all'
): Promise<boolean> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.type !== 'raster' || preset === 'custom') return false;
  if (layer.isCrossLayerComposition || layer.displayMode === 'crossLayerRgb') return false;

  const datasetId = datasetOf(layer);
  // Composition layers keep band_stats per channel, not per source band
  const statsFor = (band: number, channel: number): BandStats | undefined =>
    layer.isComposition ? layer.band_stats[channel] : layer.band_stats[band - 1];
  const limitsFor = async (band: number, channel: number) => {
    const histogram = presetNeedsHistogram(preset)
      ? await getBandHistogram(datasetId, band)
      : undefined;
    return presetLimits(preset, statsFor(band, channel), histogram);
  };

  try {
    // Band math has its own stretch (sampled from the expression)
    const doGray = scope !== 'rgb' && !layer.isComposition && !layer.bandMath;
    const doRgb = scope !== 'grayscale' && layerBands(layer).length >= 3;
    const grayBand = layer.band;
    const rgbBands = { ...layer.rgbBands };
    const [gray, r, g, b] = await Promise.all([
      doGray ? limitsFor(grayBand, 0) : null,
      doRgb ? limitsFor(rgbBands.r, 0) : null,
      doRgb ? limitsFor(rgbBands.g, 1) : null,
      doRgb ? limitsFor(rgbBands.b, 2) : null,
    ]);
    if ((doGray && !gray) || (doRgb && (!r || !g || !b))) return false;

    // Bands may have changed while histograms loaded; skip what's now stale.
    if (gray && layer.band === grayBand) {
      layer.stretch = { ...gray, gamma: layer.stretch.gamma };
    }
    const sameRgb =
      layer.rgbBands.r === rgbBands.r &&
      layer.rgbBands.g === rgbBands.g &&
      layer.rgbBands.b === rgbBands.b;
    if (r && g && b && sameRgb) {
      layer.rgbStretch = {
        r: { ...r, gamma: layer.rgbStretch.r.gamma },
        g: { ...g, gamma: layer.rgbStretch.g.gamma },
        b: { ...b, gamma: layer.rgbStretch.b.gamma },
      };
    }
    layer.stretchPreset = preset;
    manager.refreshLayerTiles(id);
    manager.updateDynamicControls();
    return true;
  } catch (error) {
    log.warn('Stretch preset not applied', { id, preset, error: String(error) });
    return false;
  }
}

/**
 * Show a band math expression in grayscale (null returns to the plain band).
 * The stretch is set to the expression's 2–98 % range over a low-resolution
 * overview. Throws with a readable message on an invalid expression.
 */
export async function setLayerBandMath(
  manager: LayerManagerInterface,
  id: string,
  settings: Omit<BandMathSettings, 'range'> | null
): Promise<void> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.type !== 'raster' || layer.isComposition) return;

  if (!settings) {
    if (!layer.bandMath) return;
    layer.bandMath = null;
    const preset = layer.stretchPreset;
    const applied = await applyStretchPreset(
      manager,
      id,
      preset && preset !== 'custom' ? preset : DEFAULT_STRETCH_PRESET,
      'grayscale'
    );
    if (!applied) {
      manager.refreshLayerTiles(id);
      manager.updateDynamicControls();
    }
    return;
  }

  const compiled = compileBandMath(settings.expression, layer.bands);
  const stretch = await sampleBandMathStretch(
    { datasetId: datasetOf(layer), pixel: !layer.is_georeferenced },
    layer.bounds,
    compiled
  );
  if (!stretch) throw new Error('The expression has no valid value over this layer');
  layer.bandMath = { ...settings, range: stretch.range };
  layer.equalize = false;
  layer.stretch = { min: stretch.min, max: stretch.max, gamma: layer.stretch.gamma };
  manager.refreshLayerTiles(id);
  manager.updateDynamicControls();
}

/**
 * Grey-world white balance of the RGB channels: white points move so the
 * channel means (from the band histograms) display at the same level. Black
 * points and gamma are kept. Returns false when it can't apply.
 */
export async function applyWhiteBalance(
  manager: LayerManagerInterface,
  id: string
): Promise<boolean> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.type !== 'raster' || layer.bands < 3) return false;
  if (layer.isCrossLayerComposition || layer.displayMode === 'crossLayerRgb') return false;

  const datasetId = datasetOf(layer);
  const bands = { ...layer.rgbBands };
  try {
    const histograms = await Promise.all(
      [bands.r, bands.g, bands.b].map(band => getBandHistogram(datasetId, band))
    );
    const means = histograms.map(histogramMean);
    if (means.some(m => m == null)) return false;
    const { r, g, b } = layer.rgbStretch;
    const balanced = greyWorldStretch([r, g, b], means as [number, number, number]);
    const stale =
      layer.rgbBands.r !== bands.r || layer.rgbBands.g !== bands.g || layer.rgbBands.b !== bands.b;
    if (!balanced || stale) return false;
    layer.rgbStretch = { r: balanced[0], g: balanced[1], b: balanced[2] };
    layer.stretchPreset = 'custom';
    manager.refreshLayerTiles(id);
    manager.updateDynamicControls();
    return true;
  } catch (error) {
    log.warn('White balance not applied', { id, error: String(error) });
    return false;
  }
}

/**
 * Turn histogram equalization on or off for grayscale display. Fetches the
 * band histogram first, which equalization is computed from.
 */
export async function setLayerEqualize(
  manager: LayerManagerInterface,
  id: string,
  enabled: boolean
): Promise<void> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.type !== 'raster') return;
  if (enabled) {
    try {
      await getBandHistogram(datasetOf(layer), layer.band);
    } catch (error) {
      showError('Failed to load histogram', error as Error);
      return;
    }
  }
  layer.equalize = enabled;
  manager.refreshLayerTiles(id);
}

export const DEFAULT_ADJUST: RasterAdjust = {
  brightness: 0,
  contrast: 0,
  saturation: 0,
  resampling: DEFAULT_RESAMPLING,
};

/**
 * Apply brightness, contrast and saturation to a map layer. MapLibre samples
 * the tiles with nearest only when the backend kernel is nearest, so pixels
 * stay square when zoomed past the tile resolution.
 */
function applyRasterPaint(manager: LayerManagerInterface, id: string, adjust: RasterAdjust): void {
  const { map } = manager.mapManager;
  const layerId = `raster-layer-${id}`;
  if (!map.getLayer(layerId)) return;
  // Brightness shifts the output range: up raises the floor, down lowers the ceiling
  map.setPaintProperty(layerId, 'raster-brightness-min', Math.max(0, adjust.brightness));
  map.setPaintProperty(layerId, 'raster-brightness-max', 1 + Math.min(0, adjust.brightness));
  map.setPaintProperty(layerId, 'raster-contrast', adjust.contrast);
  map.setPaintProperty(layerId, 'raster-saturation', adjust.saturation);
  map.setPaintProperty(
    layerId,
    'raster-resampling',
    adjust.resampling === 'nearest' ? 'nearest' : 'linear'
  );
}

/**
 * Change brightness, contrast, saturation or resampling. MapLibre applies the
 * first three on the GPU without re-rendering; a new resampling kernel
 * reloads the tiles, which the backend warps with that kernel.
 */
export function setLayerAdjust(
  manager: LayerManagerInterface,
  id: string,
  patch: Partial<RasterAdjust>
): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.type !== 'raster') return;
  const previous = toResamplingKernel(layer.adjust?.resampling);
  const adjust = { ...DEFAULT_ADJUST, ...layer.adjust, ...patch };
  adjust.resampling = toResamplingKernel(adjust.resampling);
  layer.adjust = adjust;
  applyRasterPaint(manager, id, adjust);
  if (adjust.resampling !== previous) manager.refreshLayerTiles(id);
}

/**
 * Set the colormap used for grayscale display
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 * @param colormap - Colormap name
 */
export function setLayerColormap(
  manager: LayerManagerInterface,
  id: string,
  colormap: ColormapName
): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.type !== 'raster') return;

  layer.colormap = colormap;
  manager.refreshLayerTiles(id);
}

/**
 * Ask whether to build overviews for a large raster that has none, unless
 * already declined for this file this session.
 */
export async function offerOverviews(manager: LayerManagerInterface, id: string): Promise<void> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer?.suggest_overviews) return;
  const { path } = layer;
  if (declinedOverviewPaths.has(path) || pendingOverviewPaths.has(path)) return;

  const fileName = path.split('/').pop()?.split('\\').pop() || path;
  pendingOverviewPaths.add(path);
  let accepted: boolean;
  try {
    accepted = await confirmDialog(
      `${fileName} has no overviews, so it will be slow when zoomed out.\n\n` +
        'Build them now? This writes a .ovr file next to the image and leaves the image itself unchanged.',
      { title: 'Build Overviews', okLabel: 'Build Overviews', cancelLabel: 'Not Now' }
    );
  } finally {
    pendingOverviewPaths.delete(path);
  }
  if (!accepted) {
    declinedOverviewPaths.add(path);
    return;
  }
  // The layer may have been removed, or its overviews built, while queued
  const current = manager.layers.get(id) as RasterLayer | undefined;
  if (current?.suggest_overviews) await buildOverviews(manager, id);
}

/**
 * Build external overviews (.ovr) for a raster layer, showing progress, then
 * redraw it and anything composed from it.
 */
export async function buildOverviews(manager: LayerManagerInterface, id: string): Promise<void> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer) return;

  const loadingText = document.getElementById('loading-indicator')?.querySelector('span');
  let unlisten: UnlistenFn | null = null;
  showLoading('Building overviews... 0%');
  try {
    unlisten = await listen<{ id: string; progress: number }>('overview-progress', event => {
      if (event.payload.id === id && loadingText) {
        loadingText.textContent = `Building overviews... ${Math.round(event.payload.progress * 100)}%`;
      }
    });
    await invoke('build_overviews', { id });
    layer.suggest_overviews = false;
    // Zoomed-out tiles and sampled histograms now read the overviews
    invalidateRawTiles(id);
    invalidateBandHistograms(id);
    refreshDependentTiles(manager, id);
    manager.updateDynamicControls();
    showToast('Overviews built', 'success', 2000);
  } catch (error) {
    showError('Failed to build overviews', error as Error);
  } finally {
    unlisten?.();
    hideLoading();
  }
}

/**
 * Re-read a raster layer's file from disk (e.g. after it was rewritten by
 * another tool) and redraw it and everything built on its dataset. Display
 * settings are kept; percentile/min-max stretches are recomputed from the new
 * data. A change of size or georeferencing needs the file to be reopened.
 */
export async function reloadRasterLayer(manager: LayerManagerInterface, id: string): Promise<void> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.type !== 'raster' || layer.sourceLayerId || layer.isCrossLayerComposition) {
    return;
  }
  const fileName = layer.path.split('/').pop()?.split('\\').pop() || 'layer';
  showLoading(`Reloading ${fileName}...`);
  try {
    const metadata = await invoke<RasterMetadata>('reload_raster', { id });
    const placementChanged =
      metadata.georef_method !== layer.georef_method ||
      (!metadata.is_georeferenced &&
        (metadata.width !== layer.width || metadata.height !== layer.height));

    // Keep the synthetic map bounds of non-georeferenced images
    const bounds = metadata.is_georeferenced ? metadata.bounds : layer.bounds;
    const boundsChanged = bounds.some((v, i) => v !== layer.bounds[i]);
    Object.assign(layer, {
      width: metadata.width,
      height: metadata.height,
      bands: metadata.bands,
      bounds,
      native_bounds: metadata.native_bounds,
      projection: metadata.projection,
      pixel_size: metadata.pixel_size,
      nodata: metadata.nodata,
      band_stats: metadata.band_stats,
      rpc_default_height: metadata.rpc_default_height,
      suggest_overviews: metadata.suggest_overviews,
    });
    clampBandsToCount(layer, metadata.bands);

    invalidateRawTiles(id);
    invalidateBandHistograms(id);
    invalidateImageStatistics(id);
    if (layer.stretchPreset && layer.stretchPreset !== 'custom') {
      await applyStretchPreset(manager, id, layer.stretchPreset);
    }
    if (boundsChanged) {
      const mapBounds =
        layer.georef_method === 'rpc' ? padBounds(bounds, RPC_BOUNDS_MARGIN) : bounds;
      for (const [otherId, other] of manager.layers) {
        if (other.type !== 'raster') continue;
        if (otherId === id || other.sourceLayerId === id) {
          other.bounds = bounds;
          rebuildRasterSource(manager, otherId, mapBounds);
        }
      }
    }
    refreshDependentTiles(manager, id);
    manager.updateLayerPanel();
    manager.updateDynamicControls();

    if (placementChanged) {
      showToast('Georeferencing or size changed: remove and reopen the file', 'info', 5000);
    } else {
      showToast(`Reloaded ${fileName}`, 'success', 2000);
    }
  } catch (error) {
    showError('Failed to reload raster', error as Error);
  } finally {
    hideLoading();
  }
}

/** Point band selections that no longer exist (fewer bands on reload) at band 1. */
function clampBandsToCount(layer: RasterLayer, bands: number): void {
  const clamp = (b: number): number => (b >= 1 && b <= bands ? b : 1);
  layer.band = clamp(layer.band);
  layer.rgbBands = {
    r: clamp(layer.rgbBands.r),
    g: clamp(layer.rgbBands.g),
    b: clamp(layer.rgbBands.b),
  };
  if (layer.displayMode === 'rgb' && bands < 3) layer.displayMode = 'grayscale';
}

/** Reload tiles of a layer and of compositions built on its dataset. */
function refreshDependentTiles(manager: LayerManagerInterface, id: string): void {
  for (const [otherId, other] of manager.layers) {
    if (other.type !== 'raster') continue;
    const rgb = other.crossLayerRgb;
    const dependsOnLayer =
      otherId === id ||
      other.sourceLayerId === id ||
      (rgb && [rgb.rLayerId, rgb.gLayerId, rgb.bLayerId].includes(id));
    if (dependsOnLayer) manager.refreshLayerTiles(otherId);
  }
}

/**
 * Recreate a raster layer's map source with new bounds, keeping its tile URL,
 * stacking position, opacity and visibility. MapLibre can't change a source's
 * bounds in place, and tiles outside them are never requested; recreating also
 * drops every cached tile, so the whole view redraws from the backend.
 */
function rebuildRasterSource(
  manager: LayerManagerInterface,
  id: string,
  bounds: [number, number, number, number]
): void {
  const { map } = manager.mapManager;
  const sourceId = `raster-source-${id}`;
  const layerId = `raster-layer-${id}`;
  const source = map.getSource(sourceId) as maplibregl.RasterTileSource | undefined;
  if (!source || !map.getLayer(layerId)) return;

  const tileUrl = (source.tiles?.[0] ?? `raster-${id}://{z}/{x}/{y}`).split('?')[0];
  const layers = map.getStyle().layers ?? [];
  const beforeId = layers[layers.findIndex(l => l.id === layerId) + 1]?.id;
  const opacity = map.getPaintProperty(layerId, 'raster-opacity') as number | undefined;
  const visibility = map.getLayoutProperty(layerId, 'visibility') as 'visible' | 'none' | undefined;

  map.removeLayer(layerId);
  map.removeSource(sourceId);
  map.addSource(sourceId, {
    type: 'raster',
    tiles: [`${tileUrl}?v=${Date.now()}`],
    tileSize: 256,
    bounds,
    minzoom: 0,
    maxzoom: 22,
  });
  map.addLayer(
    {
      id: layerId,
      type: 'raster',
      source: sourceId,
      paint: { 'raster-opacity': opacity ?? 1 },
      layout: { visibility: visibility ?? 'visible' },
    },
    beforeId
  );
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (layer?.adjust) applyRasterPaint(manager, id, layer.adjust);
}

/**
 * Redraw an RPC layer and the compositions built on it after its terrain
 * changed: new footprint (with margin for further terrain changes), fresh tiles.
 */
function redrawReprojectedLayer(
  manager: LayerManagerInterface,
  id: string,
  bounds: [number, number, number, number]
): void {
  const mapBounds = padBounds(bounds, RPC_BOUNDS_MARGIN);
  invalidateRawTiles(id);
  for (const [otherId, other] of manager.layers) {
    if (other.type !== 'raster') continue;
    if (otherId === id || other.sourceLayerId === id) {
      other.bounds = bounds;
      // The layer's protocol reads settings at request time; re-register so
      // anything captured at setup is current, then rebuild the source.
      if (otherId === id) setupTileProtocol(manager, `raster-${id}`, id, other);
      rebuildRasterSource(manager, otherId, mapBounds);
    } else if (other.crossLayerRgb) {
      const rgb = other.crossLayerRgb;
      if ([rgb.rLayerId, rgb.gLayerId, rgb.bLayerId].includes(id)) {
        manager.refreshLayerTiles(otherId);
      }
    }
  }
  manager.mapManager.map.triggerRepaint();
}

/** Online DEM applied by the backend */
interface OnlineDemResult {
  dem_path: string;
  dem_height_offset: number | null;
  bounds: [number, number, number, number];
}

/**
 * Set the terrain used to project an RPC layer and redraw it (and any
 * composition built on it, since they share the backend dataset).
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 * @param elevation - Elevation source and constant height (null = model default)
 * @returns Whether the elevation was applied
 */
export async function setRpcElevation(
  manager: LayerManagerInterface,
  id: string,
  elevation: RpcElevation,
  options: { notifyErrors?: boolean } = {}
): Promise<boolean> {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer || layer.georef_method !== 'rpc') return false;

  const messages: Record<RpcElevation['source'], string> = {
    online: 'Fetching Copernicus DEM...',
    file: 'Projecting with DEM...',
    none: 'Updating projection...',
  };
  showLoading(messages[elevation.source]);
  try {
    let applied: RpcElevation;
    let bounds: [number, number, number, number];
    if (elevation.source === 'online') {
      const result = await invoke<OnlineDemResult>('use_online_dem', {
        id,
        height: elevation.height,
      });
      applied = {
        source: 'online',
        demPath: result.dem_path,
        height: elevation.height,
        demHeightOffset: result.dem_height_offset,
      };
      ({ bounds } = result);
      if (result.dem_height_offset === null) {
        showToast(
          'Geoid correction unavailable: terrain heights may be off by tens of meters',
          'info',
          5000
        );
      }
    } else {
      applied = {
        source: elevation.source,
        demPath: elevation.source === 'file' ? elevation.demPath : null,
        height: elevation.height,
        demHeightOffset: null,
      };
      bounds = await invoke<[number, number, number, number]>('set_rpc_elevation', {
        id,
        demPath: applied.demPath,
        height: applied.height,
        demHeightOffset: null,
      });
    }
    layer.rpcElevation = applied;
    log.debug('RPC elevation set', { id, ...applied, bounds });

    redrawReprojectedLayer(manager, id, bounds);
    manager.updateDynamicControls();
    const labels: Record<RpcElevation['source'], string> = {
      online: 'Copernicus DEM',
      file: 'local DEM',
      none: 'constant height',
    };
    showToast(`Re-projected with ${labels[applied.source]}`, 'success', 2000);
    return true;
  } catch (error) {
    if (options.notifyErrors !== false) {
      showError('Failed to set elevation', error as Error);
    }
    log.warn('RPC elevation not applied', { id, error: String(error) });
    return false;
  } finally {
    hideLoading();
  }
}

/**
 * Default terrain for a newly opened RPC layer: the online Copernicus DEM,
 * falling back to the model's constant height when it can't be reached.
 */
export async function applyDefaultRpcElevation(
  manager: LayerManagerInterface,
  id: string
): Promise<void> {
  const ok = await setRpcElevation(
    manager,
    id,
    { source: 'online', demPath: null, height: null },
    { notifyErrors: false }
  );
  if (!ok) {
    showToast('Online DEM unavailable: projecting at constant height', 'info', 5000);
  }
}

/**
 * Set layer band
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 * @param band - Band number
 */
export function setLayerBand(manager: LayerManagerInterface, id: string, band: number): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer) return;

  if (band === layer.band) return;
  // Remember this band's display; a band shown before gets its own back
  const memory = (layer.bandDisplay ??= {});
  memory[layer.band] = {
    stretch: { ...layer.stretch },
    stretchPreset: layer.stretchPreset,
    colormap: layer.colormap,
  };
  layer.band = band;
  const saved = memory[band];
  if (saved) {
    layer.stretch = { ...saved.stretch };
    layer.stretchPreset = saved.stretchPreset;
    layer.colormap = saved.colormap;
  } else {
    // Min/max right away, then the layer's preset once its histogram is in.
    // A custom stretch was set for the previous band: the default preset.
    const bandStats = layer.band_stats[band - 1];
    if (bandStats) {
      layer.stretch = { min: bandStats.min, max: bandStats.max, gamma: layer.stretch.gamma };
    }
    const previous = layer.stretchPreset ?? 'minmax';
    const preset = previous === 'custom' ? DEFAULT_STRETCH_PRESET : previous;
    if (preset !== 'minmax' && preset !== 'custom') {
      void applyStretchPreset(manager, id, preset, 'grayscale');
    } else {
      layer.stretchPreset = 'minmax';
    }
  }
  if (layer.equalize) {
    void getBandHistogram(datasetOf(layer), band).then(() => manager.refreshLayerTiles(id));
  }
  manager.refreshLayerTiles(id);
  manager.updateDynamicControls();
}

/**
 * Set layer display mode
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 * @param mode - Display mode ('grayscale', 'rgb', 'crossLayerRgb')
 */
export function setLayerDisplayMode(
  manager: LayerManagerInterface,
  id: string,
  mode: DisplayMode
): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer) return;

  layer.displayMode = mode;
  manager.refreshLayerTiles(id);
  manager.updateDynamicControls();
}

/**
 * Set RGB bands for a layer
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 * @param r - Red band
 * @param g - Green band
 * @param b - Blue band
 */
export function setRgbBands(
  manager: LayerManagerInterface,
  id: string,
  r: number,
  g: number,
  b: number
): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer) return;

  layer.rgbBands = { r, g, b };

  // Update stretch values for new bands
  const rStats = layer.band_stats[r - 1];
  const gStats = layer.band_stats[g - 1];
  const bStats = layer.band_stats[b - 1];

  if (rStats) layer.rgbStretch.r = { min: rStats.min, max: rStats.max, gamma: 1.0 };
  if (gStats) layer.rgbStretch.g = { min: gStats.min, max: gStats.max, gamma: 1.0 };
  if (bStats) layer.rgbStretch.b = { min: bStats.min, max: bStats.max, gamma: 1.0 };
  const preset = layer.stretchPreset ?? 'minmax';
  if (preset !== 'minmax' && preset !== 'custom') {
    void applyStretchPreset(manager, id, preset, 'rgb');
  }

  manager.refreshLayerTiles(id);
  manager.updateDynamicControls();
}

/**
 * Set RGB stretch for a specific channel
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 * @param channel - Channel ('r', 'g', 'b')
 * @param min - Min value
 * @param max - Max value
 * @param gamma - Gamma value
 */
export function setRgbStretch(
  manager: LayerManagerInterface,
  id: string,
  channel: 'r' | 'g' | 'b',
  min: number,
  max: number,
  gamma: number
): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer) return;

  layer.rgbStretch[channel] = { min, max, gamma };
  layer.stretchPreset = 'custom';
  manager.refreshLayerTiles(id);
}

/**
 * Refresh layer tiles (force reload)
 * @param manager - The LayerManager instance
 * @param id - Layer ID
 */
export function refreshLayerTiles(manager: LayerManagerInterface, id: string): void {
  const layer = manager.layers.get(id) as RasterLayer | undefined;
  if (!layer) return;

  // Handle composition layers separately
  if (layer.isComposition) {
    manager.refreshCompositionTiles(id);
    return;
  }

  const sourceId = `raster-source-${id}`;
  const protocolName = `raster-${id}`;

  // Update the protocol with new settings
  setupTileProtocol(manager, protocolName, id, layer);

  // Force map to reload tiles - update tiles URL with cache buster
  const source = manager.mapManager.map.getSource(sourceId) as
    | maplibregl.RasterTileSource
    | undefined;
  if (source) {
    const cacheBuster = Date.now();
    source.setTiles([`${protocolName}://{z}/{x}/{y}?v=${cacheBuster}`]);
  }
}

import type maplibregl from 'maplibre-gl';

/**
 * Shared types, constants, and state for LayerManager
 * @module layer-manager/types
 */

import type { Map as MapLibreMap } from 'maplibre-gl';
import type { ColormapName } from './colormaps';

// ==================== Shared State ====================

/** Track registered MapLibre protocols globally */
export const registeredProtocols = new Set<string>();

// ==================== Vector Styling ====================

/** Vector layer style configuration */
export interface VectorStyle {
  fillColor: string;
  fillOpacity: number;
  strokeColor: string;
  strokeWidth: number;
  pointRadius: number;
  colorByField?: string | null;
  /** Per-field allowed-value filters. Absent field = show all. */
  featureFilters?: { [fieldName: string]: Array<string | number> };
}

/** Default vector style */
export const DEFAULT_VECTOR_STYLE: VectorStyle = {
  fillColor: '#ff0000',
  fillOpacity: 0.5,
  strokeColor: '#ff0000',
  strokeWidth: 3,
  pointRadius: 8,
};

/** Categorical colors for vector styling */
export const CATEGORICAL_COLORS: readonly string[] = [
  '#e41a1c',
  '#377eb8',
  '#4daf4a',
  '#984ea3',
  '#ff7f00',
  '#ffff33',
  '#a65628',
  '#f781bf',
  '#999999',
  '#66c2a5',
] as const;

// ==================== Band Statistics ====================

/** Statistics for a single raster band */
export interface BandStats {
  min: number;
  max: number;
  mean?: number;
  std_dev?: number;
  /** Bits used by unsigned integer samples (e.g. 14 in a 16-bit container) */
  significant_bits?: number | null;
}

// ==================== Band Descriptions ====================

/** Label and spectral position of one band (from the file, or a VRT's source file) */
export interface BandInfo {
  band: number;
  description?: string | null;
  /** Center wavelength, nm */
  wavelength_nm?: number | null;
  /** STAC common name: red, nir, swir16... */
  common_name?: string | null;
  /** Index into the layer's `sources` */
  source?: number | null;
}

/** Bands of a VRT read from one source file: one sensor of a multi-sensor stack */
export interface SourceGroup {
  name: string;
  path: string;
  /** 1-indexed bands of the stack */
  bands: number[];
  native_bounds: [number, number, number, number];
  /** Footprint in EPSG:4326 */
  bounds: [number, number, number, number];
  /** Source pixel size in the stack's CRS units */
  pixel_size: number;
  /** True colour bands, when the group's wavelengths give them */
  rgb_bands?: [number, number, number] | null;
}

// ==================== Stretch Settings ====================

/**
 * How stretch limits were chosen: band min/max, a percentile cut, the full
 * range of the bit depth, or edited by hand.
 */
export type StretchPreset = 'minmax' | 'p1' | 'p2' | 'bits' | 'custom';

/** Kernel the backend resamples tile samples with (Lanczos = Lanczos3) */
export type ResamplingKernel = 'nearest' | 'bilinear' | 'cubic' | 'lanczos';

export const DEFAULT_RESAMPLING: ResamplingKernel = 'lanczos';

/**
 * A saved or selected resampling value as a kernel. Projects saved before
 * kernels existed store 'linear', which maps to the default.
 */
export function toResamplingKernel(value: unknown): ResamplingKernel {
  return value === 'nearest' || value === 'bilinear' || value === 'cubic' || value === 'lanczos'
    ? value
    : DEFAULT_RESAMPLING;
}

/**
 * Display adjustments. Brightness, contrast and saturation are applied by
 * MapLibre on the GPU; resampling picks the backend warp kernel.
 */
export interface RasterAdjust {
  /** -1..1, 0 = unchanged */
  brightness: number;
  /** -1..1, 0 = unchanged */
  contrast: number;
  /** -1..1, 0 = unchanged */
  saturation: number;
  resampling: ResamplingKernel;
}

/** Grayscale display of a band math expression instead of one band */
export interface BandMathSettings {
  expression: string;
  /** Template the expression came from, for the UI */
  template: 'nd' | 'ratio' | 'diff' | 'custom';
  a: number;
  b: number;
  /** Min and max of the expression over the sampled overview (slider range) */
  range: [number, number];
}

/** Stretch parameters for grayscale display */
export interface StretchSettings {
  min: number;
  max: number;
  gamma: number;
}

/** RGB stretch settings for each channel */
export interface RgbStretchSettings {
  r: StretchSettings;
  g: StretchSettings;
  b: StretchSettings;
}

/** Grayscale display a band had when another band was picked */
export interface BandDisplay {
  stretch: StretchSettings;
  stretchPreset?: StretchPreset;
  colormap?: ColormapName;
}

/** RGB band assignments */
export interface RgbBands {
  r: number;
  g: number;
  b: number;
}

// ==================== Cross-Layer RGB ====================

/** Configuration for cross-layer RGB composition */
/** Where RPC projection takes terrain heights from */
export type RpcElevationSource = 'online' | 'file' | 'none';

/**
 * Terrain for RPC projection: the online Copernicus DEM, a local DEM file, or
 * only a constant height. `height` is the constant (or the fill outside the
 * DEM); null means the RPC model's mean height.
 */
export interface RpcElevation {
  source: RpcElevationSource;
  demPath: string | null;
  height: number | null;
  /** Added to DEM heights (geoid undulation for the online DEM) */
  demHeightOffset?: number | null;
}

export interface CrossLayerRgbConfig {
  rLayerId: string;
  rBand: number;
  gLayerId: string;
  gBand: number;
  bLayerId: string;
  bBand: number;
}

// ==================== Layer Types ====================

/** Display mode for raster layers */
export type DisplayMode = 'grayscale' | 'rgb' | 'crossLayerRgb';

/** Base layer properties shared by all layer types */
interface BaseLayer {
  id: string;
  path: string;
  visible: boolean;
  opacity: number;
  bounds: [number, number, number, number];
  displayName?: string;
}

/** Raster layer data */
export interface RasterLayer extends BaseLayer {
  type: 'raster';
  width: number;
  height: number;
  bands: number;
  band_stats: BandStats[];
  is_georeferenced: boolean;
  displayMode: DisplayMode;
  /** Current band for grayscale display (1-indexed) */
  band: number;
  /** Grayscale stretch settings */
  stretch: StretchSettings;
  /** Colormap for grayscale display (default gray) */
  colormap?: ColormapName;
  /** How the current stretch (grayscale and RGB) was chosen */
  stretchPreset?: StretchPreset;
  /** Histogram equalization within the stretch limits (grayscale) */
  equalize?: boolean;
  /** Grayscale shows this expression instead of `band` */
  bandMath?: BandMathSettings | null;
  /** Brightness, contrast, saturation and resampling */
  adjust?: RasterAdjust;
  /** RGB band assignments */
  rgbBands: RgbBands;
  /** RGB stretch settings */
  rgbStretch: RgbStretchSettings;
  /** Whether this is a composition layer */
  isComposition?: boolean;
  /** Whether this is a cross-layer composition */
  isCrossLayerComposition?: boolean;
  /** Layer made by "Create Layer" in band math: always shows `bandMath` */
  isBandMathLayer?: boolean;
  /** Source layer ID for same-layer compositions and band math layers */
  sourceLayerId?: string;
  /** Cross-layer RGB configuration */
  crossLayerRgb?: CrossLayerRgbConfig;
  /** How pixels are placed on the map */
  georef_method?: 'geotransform' | 'rpc' | 'none';
  /** RPC model's mean height (m), the default projection height */
  rpc_default_height?: number | null;
  /** Terrain used to project an RPC layer */
  rpcElevation?: RpcElevation;
  /** Label and wavelength of each band, in band order */
  band_info?: BandInfo[];
  /** A VRT's bands grouped by source file (sensor), when it stacks 2+ files */
  sources?: SourceGroup[];
  /** Layer showing one sensor of a stack: reads `sourceLayerId`'s dataset */
  isSensorLayer?: boolean;
  /** Index of the sensor in the stack's `sources` */
  sensorIndex?: number;
  /** Bands the layer offers (a sensor's bands); all bands when absent */
  bandSubset?: number[];
  /** Grayscale display of bands shown before, restored when picked again */
  bandDisplay?: Record<number, BandDisplay>;
  /** Large local raster without overviews: offer to build them */
  suggest_overviews?: boolean;
  /** Pixel scale for non-georeferenced images */
  pixelScale?: number;
  /** Pixel offset for non-georeferenced images */
  pixelOffset?: { x: number; y: number };
}

/** Vector layer field metadata */
export interface VectorField {
  name: string;
  type: string;
}

/** Vector layer data */
export interface VectorLayer extends BaseLayer {
  type: 'vector';
  feature_count: number;
  geometry_type: string;
  fields: VectorField[];
  geojson: GeoJSON.FeatureCollection;
  style: VectorStyle;
}

/** Union type for all layer types */
export type Layer = RasterLayer | VectorLayer;

// ==================== Manager Interfaces ====================

/** Pixel extent for non-georeferenced images */
export interface PixelExtent {
  width: number;
  height: number;
  scale: number;
  offsetX: number;
  offsetY: number;
}

/** MapManager interface for layer operations */
export interface MapManagerInterface {
  map: MapLibreMap;
  addSource: (id: string, source: maplibregl.SourceSpecification) => void;
  addLayer: (layer: maplibregl.LayerSpecification) => void;
  fitBounds: (bounds: maplibregl.LngLatBoundsLike, options?: maplibregl.FitBoundsOptions) => void;
  setBasemap: (type: string) => void;
  isPixelCoordMode: () => boolean;
  setPixelCoordMode: (enabled: boolean, extent: PixelExtent | null) => void;
  pixelExtent: PixelExtent | null;
  setLayerVisibility: (layerId: string, visible: boolean) => void;
}

/** Options for LayerManager configuration */
export interface LayerManagerOptions {
  /** ID of the layer list container element. Default: 'layer-list' */
  layerListId?: string;
  /** ID of the dynamic controls container element. Default: 'dynamic-controls' */
  dynamicControlsId?: string;
  /** ID of the fit bounds button. Default: 'fit-bounds' */
  fitBoundsButtonId?: string;
  /** Enable feature popups on click. Default: true */
  enablePopups?: boolean;
  /** Enable status bar pixel value updates. Default: true */
  enableStatusBarUpdates?: boolean;
}

/** LayerManager interface for use by handlers */
export interface LayerManagerInterface {
  mapManager: MapManagerInterface;
  layers: Map<string, Layer>;
  layerOrder: string[];
  selectedLayerId: string | null;
  popup: maplibregl.Popup | null;
  currentHistogram?: HistogramData | null;
  options: LayerManagerOptions;
  updateLayerPanel: () => void;
  updateDynamicControls: () => void;
  refreshLayerTiles: (id: string) => void;
  refreshCompositionTiles: (id: string) => void;
}

// ==================== Histogram ====================

/** Histogram data from backend */
export interface HistogramData {
  counts: number[];
  bin_edges: number[];
  min: number;
  max: number;
  /** Percentiles of the sampled band (absent when every sample is nodata) */
  percentiles?: { p1: number; p2: number; p98: number; p99: number } | null;
}

// ==================== Import maplibregl types ====================

import type maplibregl from 'maplibre-gl';

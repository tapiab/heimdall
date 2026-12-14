/**
 * Band labels and sensor groups of a raster layer
 * @module layer-manager/bands
 */

import type { ColormapName } from './colormaps';
import type { BandInfo, DisplayMode, RasterLayer, RgbBands, SourceGroup } from './types';

/** Bands a layer offers, 1-indexed: a sensor layer's own, else all of them */
export function layerBands(layer: Pick<RasterLayer, 'bands' | 'bandSubset'>): number[] {
  if (layer.bandSubset?.length) return layer.bandSubset;
  return Array.from({ length: layer.bands }, (_, i) => i + 1);
}

export function bandInfo(
  layer: Pick<RasterLayer, 'band_info'>,
  band: number
): BandInfo | undefined {
  return layer.band_info?.[band - 1];
}

/** "625 nm", "1.61 µm", "11 µm" */
export function formatWavelength(nm: number): string {
  if (nm < 1000) return `${Math.round(nm)} nm`;
  const um = nm / 1000;
  return `${um >= 10 ? um.toFixed(0) : um.toFixed(2).replace(/0$/, '')} µm`;
}

/**
 * Band name for selectors: "3 · B2 @ 560nm (green)", "3 · 560 nm", or
 * "Band 3" when the file says nothing about it.
 */
export function bandLabel(layer: Pick<RasterLayer, 'band_info'>, band: number): string {
  const info = bandInfo(layer, band);
  const description = info?.description?.trim();
  const wavelength = info?.wavelength_nm;
  const name = info?.common_name;
  let text = description || (wavelength ? formatWavelength(wavelength) : '');
  if (description && wavelength && !/\d\s*(nm|µm|um)\b/i.test(description)) {
    text += ` · ${formatWavelength(wavelength)}`;
  }
  if (name && !text.toLowerCase().includes(name)) text += text ? ` (${name})` : name;
  return text ? `${band} · ${text}` : `Band ${band}`;
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/**
 * `<option>`s for `bands` (default: the layer's own), grouped by sensor when
 * they come from several sources of a stack.
 */
export function bandOptionsHtml(
  layer: Pick<RasterLayer, 'band_info' | 'sources' | 'bands' | 'bandSubset'>,
  selected: number,
  bands: number[] = layerBands(layer)
): string {
  const option = (band: number) =>
    `<option value="${band}" ${band === selected ? 'selected' : ''}>${escapeHtml(bandLabel(layer, band))}</option>`;
  const sources = layer.sources ?? [];
  const groupOf = (band: number) => bandInfo(layer, band)?.source ?? null;
  const groups = new Set(bands.map(groupOf));
  if (sources.length < 2 || groups.size < 2) return bands.map(option).join('');

  let html = '';
  let current: number | null | undefined;
  for (const band of bands) {
    const group = groupOf(band);
    if (group !== current) {
      if (current !== undefined) html += '</optgroup>';
      const source = group != null ? sources[group] : undefined;
      html += `<optgroup label="${escapeHtml(source ? sensorTitle(source) : 'Other')}">`;
      current = group;
    }
    html += option(band);
  }
  return `${html}</optgroup>`;
}

/** "hs100_454 · 5 m" */
export function sensorTitle(source: SourceGroup): string {
  const size = source.pixel_size;
  if (!(size > 0)) return source.name;
  const gsd = size >= 10 ? size.toFixed(0) : String(Number(size.toPrecision(2)));
  return `${source.name} · ${gsd} m`;
}

/** Thermal infrared starts around 3 µm: show it with a heat colormap */
const THERMAL_NM = 3000;

/** How a sensor layer first shows its bands */
export interface SensorDisplay {
  displayMode: DisplayMode;
  band: number;
  rgbBands: RgbBands;
  colormap: ColormapName;
}

/**
 * True colour when the sensor's wavelengths give red, green and blue; else
 * its first band in grayscale, with a heat colormap for thermal bands.
 */
export function defaultSensorDisplay(
  layer: Pick<RasterLayer, 'band_info'>,
  source: SourceGroup
): SensorDisplay {
  const [first] = source.bands;
  const [r, g, b] = source.rgb_bands ?? [first, first, first];
  const wavelength = bandInfo(layer, first)?.wavelength_nm ?? 0;
  return {
    displayMode: source.rgb_bands ? 'rgb' : 'grayscale',
    band: first,
    rgbBands: { r, g, b },
    colormap: wavelength >= THERMAL_NM ? 'inferno' : 'gray',
  };
}

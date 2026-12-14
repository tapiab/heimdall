/**
 * Spectra by wavelength: band order, axis scale, ticks and per-sensor
 * series for the region statistics chart.
 * @module spectrum
 */

import type { ChartSeries } from './analysis-common';
import type { BandInfo } from './layer-manager/types';

/** Bands with a known wavelength, in wavelength order */
export interface SpectralAxis {
  bands: number[];
  /** nm, ascending */
  wavelengths: number[];
  /** Sensor (source group) of each band, null outside a stack */
  sensors: Array<number | null>;
  /** Log scale: the range spans several octaves (VNIR to thermal) */
  log: boolean;
}

/** Wavelength ratio above which the axis is logarithmic */
const LOG_RATIO = 4;

/**
 * Axis for `bands` (1-indexed) by wavelength; null unless at least two of
 * them have one.
 */
export function spectralAxis(info: BandInfo[] | undefined, bands: number[]): SpectralAxis | null {
  const known = bands
    .map(band => ({ band, info: info?.[band - 1] }))
    .filter(
      (b): b is { band: number; info: BandInfo & { wavelength_nm: number } } =>
        (b.info?.wavelength_nm ?? 0) > 0
    )
    .sort((a, b) => a.info.wavelength_nm - b.info.wavelength_nm || a.band - b.band);
  if (known.length < 2) return null;
  const wavelengths = known.map(b => b.info.wavelength_nm);
  return {
    bands: known.map(b => b.band),
    wavelengths,
    sensors: known.map(b => b.info.source ?? null),
    log: wavelengths[wavelengths.length - 1] / wavelengths[0] > LOG_RATIO,
  };
}

/** Round wavelengths (nm) to label between `min` and `max` */
export function wavelengthTicks(min: number, max: number, log: boolean): number[] {
  if (!(max > min)) return [];
  if (log) {
    const candidates = [500, 700, 1000, 1500, 2000, 3000, 5000, 8000, 10000, 15000];
    return candidates.filter(v => v > min && v < max);
  }
  const rough = (max - min) / 5;
  const magnitude = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 5, 10].map(m => m * magnitude).find(s => s >= rough) ?? rough;
  const ticks: number[] = [];
  for (let v = Math.ceil(min / step) * step; v < max; v += step) ticks.push(v);
  return ticks;
}

/** Sensors along the axis, in stack order */
export function sensorsOf(axis: SpectralAxis): Array<number | null> {
  return [...new Set(axis.sensors)].sort((a, b) => (a ?? -1) - (b ?? -1));
}

/** One colour per sensor */
export const SENSOR_COLORS = ['#f0883e', '#58a6ff', '#3fb950', '#d2a8ff', '#ff7b72', '#e3b341'];

export function sensorColor(sensor: number | null): string {
  return SENSOR_COLORS[(sensor ?? 0) % SENSOR_COLORS.length];
}

/** Translucent version of a #rrggbb colour */
function translucent(hex: string, alpha: number): string {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${alpha})`;
}

/** Statistics of one band, as the chart needs them */
export interface BandSample {
  mean: number | null;
  sigma: number | null;
}

/**
 * Mean (and mean ± σ when `spread`) per sensor along the axis, each sensor's
 * line joining its own bands only. With `scale`, a sensor's values are
 * divided by its largest mean so sensors of different units compare by shape.
 */
export function sensorSeries(
  axis: SpectralAxis,
  sample: (band: number) => BandSample | undefined,
  options: { spread: boolean; scale: boolean }
): ChartSeries[] {
  const sensors = sensorsOf(axis);
  const series: ChartSeries[] = [];
  for (const sensor of sensors) {
    const mine = (i: number) => axis.sensors[i] === sensor;
    let factor = 1;
    if (options.scale) {
      const peak = Math.max(
        0,
        ...axis.bands.filter((_, i) => mine(i)).map(b => Math.abs(sample(b)?.mean ?? 0))
      );
      factor = peak > 0 ? 1 / peak : 1;
    }
    const value = (i: number, sign: number): number | null => {
      if (!mine(i)) return null;
      const s = sample(axis.bands[i]);
      if (s?.mean == null) return null;
      if (sign === 0) return s.mean * factor;
      return s.sigma == null ? null : (s.mean + sign * s.sigma) * factor;
    };
    const color = sensorColor(sensor);
    if (options.spread) {
      for (const sign of [1, -1]) {
        series.push({
          color: translucent(color, 0.35),
          values: axis.bands.map((_, i) => value(i, sign)),
          connectGaps: true,
        });
      }
    }
    series.push({ color, values: axis.bands.map((_, i) => value(i, 0)), connectGaps: true });
  }
  return series;
}

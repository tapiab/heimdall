/**
 * Spectra by wavelength: axis, ticks, per-sensor series, chart placement and
 * region statistics CSV with wavelengths and sensors.
 */

import { describe, it, expect, vi } from 'vitest';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ save: vi.fn() }));
vi.mock('@tauri-apps/plugin-fs', () => ({ writeTextFile: vi.fn() }));
vi.mock('../notifications', () => ({ showToast: vi.fn(), showError: vi.fn() }));

import { sensorSeries, spectralAxis, wavelengthTicks } from '../spectrum';
import { drawLineChart } from '../analysis-common';
import { regionStatsCsv } from '../region-stats-tool';
import type { BandInfo, SourceGroup } from '../layer-manager/types';

// A stack: VNIR red/blue/green, hyperspectral 480/650 nm, thermal, one band without wavelength
const info: BandInfo[] = [
  { band: 1, wavelength_nm: 625, source: 0 },
  { band: 2, wavelength_nm: 490, source: 0 },
  { band: 3, wavelength_nm: 560, source: 0 },
  { band: 4, wavelength_nm: 480, source: 1 },
  { band: 5, wavelength_nm: 650, source: 1 },
  { band: 6, wavelength_nm: 11000, source: 2 },
  { band: 7, source: 2 },
];

describe('spectral axis', () => {
  it('orders bands by wavelength, with their sensors', () => {
    const axis = spectralAxis(info, [1, 2, 3, 4, 5, 6, 7])!;
    expect(axis.bands).toEqual([4, 2, 3, 1, 5, 6]);
    expect(axis.wavelengths).toEqual([480, 490, 560, 625, 650, 11000]);
    expect(axis.sensors).toEqual([1, 0, 0, 0, 1, 2]);
    expect(axis.log).toBe(true);
  });

  it('is linear within the visible range, and absent without wavelengths', () => {
    expect(spectralAxis(info, [1, 2, 3])!.log).toBe(false);
    expect(spectralAxis(info, [1, 7])).toBeNull();
    expect(spectralAxis(undefined, [1, 2])).toBeNull();
  });

  it('ticks round wavelengths inside the range', () => {
    expect(wavelengthTicks(442, 11000, true)).toEqual([
      500, 700, 1000, 1500, 2000, 3000, 5000, 8000, 10000,
    ]);
    expect(wavelengthTicks(442, 850, false)).toEqual([500, 600, 700, 800]);
    expect(wavelengthTicks(500, 500, false)).toEqual([]);
  });
});

describe('sensor series', () => {
  const axis = spectralAxis(info, [1, 2, 3, 4, 5, 6])!;
  const sample = (band: number) => ({ mean: band * 10, sigma: 1 });

  it('draws each sensor through its own bands only', () => {
    const series = sensorSeries(axis, sample, { spread: false, scale: false });
    expect(series).toHaveLength(3);
    expect(series[0].values).toEqual([null, 20, 30, 10, null, null]);
    expect(series[1].values).toEqual([40, null, null, null, 50, null]);
    expect(series.every(s => s.connectGaps)).toBe(true);
  });

  it('adds mean ± σ and scales each sensor to its peak', () => {
    const series = sensorSeries(axis, sample, { spread: true, scale: true });
    expect(series).toHaveLength(9);
    // Sensor 0: upper, lower, mean; peak mean 30
    expect(series[2].values).toEqual([null, 20 / 30, 1, 10 / 30, null, null]);
    expect(series[0].values[2]).toBeCloseTo(31 / 30);
  });
});

describe('value x axis', () => {
  it('places samples at their wavelength on a log axis', () => {
    const canvas = document.createElement('canvas');
    Object.defineProperty(canvas, 'clientWidth', { value: 268 });
    Object.defineProperty(canvas, 'clientHeight', { value: 100 });
    const layout = drawLineChart(canvas, [{ color: '#fff', values: [1, 2, 3] }], {
      x: [500, 1000, 2000],
      xScale: 'log',
    });
    // 56 px left padding, 200 px plot: 1000 nm halfway on a log axis
    expect(layout.xOf(0)).toBe(56);
    expect(layout.xOf(1)).toBeCloseTo(156);
    expect(layout.xOf(2)).toBe(256);
    expect(layout.indexAt(140)).toBe(1);
    expect(layout.indexAt(250)).toBe(2);
  });
});

describe('region statistics CSV', () => {
  it('adds wavelength and sensor columns for a stack', () => {
    const band = (n: number) => ({
      band: n,
      count: 1,
      nodata_count: 0,
      min: 1,
      max: 1,
      mean: 1,
      median: 1,
      sigma: 0,
      p2: 1,
      p98: 1,
      snr: null,
    });
    const sources = [{ name: 'vnir' }, { name: 'hs' }, { name: 'lotis' }] as SourceGroup[];
    const csv = regionStatsCsv(
      { x: 0, y: 0, width: 1, height: 1, step: 1, bands: [band(1), band(7)] },
      { info, sources }
    ).split('\n');
    expect(csv[0]).toBe(
      'band,wavelength_nm,sensor,mean,median,sigma,snr,min,max,p2,p98,valid,nodata'
    );
    expect(csv[1]).toBe('1,625,vnir,1,1,0,,1,1,1,1,1,0');
    expect(csv[2]).toBe('7,,lotis,1,1,0,,1,1,1,1,1,0');
  });
});

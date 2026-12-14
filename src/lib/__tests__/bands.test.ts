/**
 * Band labels, sensor grouping and default display of multi-sensor stacks
 */

import { describe, it, expect } from 'vitest';
import {
  bandLabel,
  bandOptionsHtml,
  defaultSensorDisplay,
  formatWavelength,
  layerBands,
  sensorTitle,
} from '../layer-manager/bands';
import { defaultDisplayMode } from '../layer-manager/raster-handler';
import type { BandInfo, SourceGroup } from '../layer-manager/types';

const source = (name: string, bands: number[], extra: Partial<SourceGroup> = {}): SourceGroup => ({
  name,
  path: `/data/${name}.tif`,
  bands,
  native_bounds: [0, 0, 1, 1],
  bounds: [0, 0, 1, 1],
  pixel_size: 5,
  ...extra,
});

const band_info: BandInfo[] = [
  { band: 1, description: 'B0 @ 625nm', wavelength_nm: 625, common_name: 'red', source: 0 },
  { band: 2, description: 'Pan', wavelength_nm: 600, source: 0 },
  { band: 3, wavelength_nm: 11000, source: 1 },
  { band: 4, description: '', source: 1 },
];

describe('band labels', () => {
  it('formats wavelengths in nm below 1 µm', () => {
    expect(formatWavelength(625)).toBe('625 nm');
    expect(formatWavelength(1606.72)).toBe('1.61 µm');
    expect(formatWavelength(11000)).toBe('11 µm');
  });

  it('labels bands from description, wavelength and common name', () => {
    const layer = { band_info };
    expect(bandLabel(layer, 1)).toBe('1 · B0 @ 625nm (red)');
    expect(bandLabel(layer, 2)).toBe('2 · Pan · 600 nm');
    expect(bandLabel(layer, 3)).toBe('3 · 11 µm');
    expect(bandLabel(layer, 4)).toBe('Band 4');
    expect(bandLabel({}, 7)).toBe('Band 7');
  });

  it("offers a sensor layer's own bands only", () => {
    expect(layerBands({ bands: 4 })).toEqual([1, 2, 3, 4]);
    expect(layerBands({ bands: 4, bandSubset: [3, 4] })).toEqual([3, 4]);
  });

  it('groups options by sensor when they span several', () => {
    const sources = [
      source('vnir', [1, 2], { pixel_size: 1 }),
      source('lotis', [3, 4], { pixel_size: 85 }),
    ];
    const layer = { band_info, sources, bands: 4 };
    const html = bandOptionsHtml(layer, 3);
    expect(html.match(/<optgroup/g)).toHaveLength(2);
    expect(html).toContain('<optgroup label="vnir · 1 m">');
    expect(html).toContain('<option value="3" selected>3 · 11 µm</option>');
    // One sensor's bands: no groups
    expect(bandOptionsHtml({ ...layer, bandSubset: [3, 4] }, 3)).not.toContain('optgroup');
  });

  it('titles a sensor with its ground sample distance', () => {
    expect(sensorTitle(source('hs100', [1], { pixel_size: 5 }))).toBe('hs100 · 5 m');
    expect(sensorTitle(source('lotis', [1], { pixel_size: 85.2 }))).toBe('lotis · 85 m');
    expect(sensorTitle(source('x', [1], { pixel_size: 0.5 }))).toBe('x · 0.5 m');
  });
});

describe('default display', () => {
  it('opens a multi-sensor stack in grayscale', () => {
    const sources = [source('a', [1, 2, 3]), source('b', [4])];
    expect(defaultDisplayMode({ bands: 4, sources })).toBe('grayscale');
    expect(defaultDisplayMode({ bands: 4, sources, rgb_bands: [1, 2, 3] })).toBe('rgb');
    expect(defaultDisplayMode({ bands: 3 })).toBe('rgb');
    expect(defaultDisplayMode({ bands: 2 })).toBe('grayscale');
  });

  it('shows a sensor in true colour, or its first band with a heat map if thermal', () => {
    const layer = { band_info };
    const vnir = defaultSensorDisplay(layer, source('vnir', [1, 2], { rgb_bands: [1, 2, 2] }));
    expect(vnir.displayMode).toBe('rgb');
    expect(vnir.rgbBands).toEqual({ r: 1, g: 2, b: 2 });
    const thermal = defaultSensorDisplay(layer, source('lotis', [3, 4]));
    expect(thermal).toMatchObject({ displayMode: 'grayscale', band: 3, colormap: 'inferno' });
    const plain = defaultSensorDisplay(layer, source('x', [4]));
    expect(plain.colormap).toBe('gray');
  });
});

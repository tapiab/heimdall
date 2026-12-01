/**
 * Basemap handling when entering and leaving pixel coordinate mode
 * (non-georeferenced images), exercised on the real MapManager methods.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';

vi.mock('maplibre-gl', () => ({ default: {} }));

import { MapManager } from '../map-manager';

type Basemap = 'osm' | 'satellite' | 'none';

function createManager(basemap: Basemap) {
  const manager = Object.create(MapManager.prototype) as MapManager & {
    currentBasemap: Basemap;
    basemapVisible: boolean;
    pixelCoordMode: boolean;
    terrainEnabled: boolean;
    options: Record<string, unknown>;
    disableTerrain: () => void;
  };
  manager.pixelCoordMode = false;
  manager.terrainEnabled = false;
  manager.options = {};
  manager.disableTerrain = vi.fn();
  manager.setBasemap = vi.fn((type: Basemap) => {
    manager.currentBasemap = type;
    manager.basemapVisible = type !== 'none';
  });
  manager.setBasemap(basemap);
  return manager;
}

describe('MapManager pixel coordinate mode basemap', () => {
  let select: HTMLSelectElement;

  beforeEach(() => {
    document.body.innerHTML = `<select id="basemap-select">
      <option value="osm">OSM</option>
      <option value="satellite">Satellite</option>
      <option value="none">None</option>
    </select>`;
    select = document.getElementById('basemap-select') as HTMLSelectElement;
  });

  it('hides the basemap in pixel mode and restores it afterwards', () => {
    const manager = createManager('satellite');
    manager.setPixelCoordMode(true, { width: 10, height: 10, scale: 0.01, offsetX: 0, offsetY: 0 });
    expect(manager.getBasemap()).toBe('none');
    expect(select.value).toBe('none');

    manager.setPixelCoordMode(false);
    expect(manager.getBasemap()).toBe('satellite');
    expect(select.value).toBe('satellite');
  });

  it('keeps the basemap off on exit when it was off on entry', () => {
    const manager = createManager('none');
    manager.setPixelCoordMode(true);
    manager.setPixelCoordMode(false);
    expect(manager.getBasemap()).toBe('none');
  });

  it('remembers the basemap from before the first pixel-mode layer', () => {
    const manager = createManager('osm');
    manager.setPixelCoordMode(true);
    manager.setPixelCoordMode(true);
    manager.setPixelCoordMode(false);
    expect(manager.getBasemap()).toBe('osm');
  });

  it('does not touch the basemap when leaving a mode it was not in', () => {
    const manager = createManager('osm');
    manager.setPixelCoordMode(false);
    expect(manager.setBasemap).toHaveBeenCalledTimes(1);
  });
});

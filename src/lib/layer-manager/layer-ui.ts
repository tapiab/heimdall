/**
 * Layer UI - Layer panel, dynamic controls, and drag/drop reordering
 * @module layer-manager/layer-ui
 */

import { open } from '@tauri-apps/plugin-dialog';
import {
  toResamplingKernel,
  type BandMathSettings,
  type LayerManagerInterface,
  type RasterLayer,
  type VectorLayer,
  type CrossLayerRgbConfig,
  type LayerManagerOptions,
  type RpcElevation,
  type RasterAdjust,
  type StretchPreset,
  type BandStats,
  type ResamplingKernel,
} from './types';
import { computeFilterableFields, type FilterableField } from './vector-handler';
import {
  COLORMAPS,
  COLORMAP_LABELS,
  colormapGradient,
  isColormapName,
  type ColormapName,
} from './colormaps';
import { STRETCH_PRESET_LABELS, bitRange, DEFAULT_STRETCH_PRESET } from './stretch-presets';
import { BAND_MATH_TEMPLATES, type BandMathTemplate } from './band-math';
import { DEFAULT_ADJUST } from './raster-handler';
import { bandLabel, bandOptionsHtml, layerBands, sensorTitle } from './bands';
import { showToast } from '../notifications';

/** Resampling kernels offered per raster layer, with their labels */
const RESAMPLING_OPTIONS: ReadonlyArray<[ResamplingKernel, string]> = [
  ['lanczos', 'Lanczos3 (sharp)'],
  ['cubic', 'Cubic'],
  ['bilinear', 'Bilinear'],
  ['nearest', 'Nearest (pixels)'],
];

/** Extended LayerManager interface with UI-specific properties */
interface LayerManagerWithUI extends LayerManagerInterface {
  options: Required<LayerManagerOptions>;
  draggedItem: HTMLElement | null;
  selectLayer: (id: string) => void;
  toggleLayerVisibility: (id: string) => void;
  removeLayer: (id: string) => void;
  renameLayer: (id: string, newName: string) => void;
  setLayerOpacity: (id: string, opacity: number) => void;
  setLayerDisplayMode: (id: string, mode: string) => void;
  setLayerBand: (id: string, band: number) => void;
  setLayerStretch: (id: string, min: number, max: number, gamma: number) => void;
  setLayerColormap: (id: string, colormap: ColormapName) => void;
  applyStretchPreset: (id: string, preset: StretchPreset) => Promise<boolean>;
  applyWhiteBalance: (id: string) => Promise<boolean>;
  setLayerBandMath: (id: string, settings: Omit<BandMathSettings, 'range'> | null) => Promise<void>;
  createBandMathLayer: (
    sourceLayerId: string,
    settings: Omit<BandMathSettings, 'range'>
  ) => Promise<string>;
  setLayerEqualize: (id: string, enabled: boolean) => Promise<void>;
  setLayerAdjust: (id: string, patch: Partial<RasterAdjust>) => void;
  showImageStatistics: (layerId: string, band: number) => Promise<void>;
  setRpcElevation: (id: string, elevation: RpcElevation) => Promise<boolean>;
  buildOverviews: (id: string) => Promise<void>;
  reloadLayer: (id: string) => Promise<void>;
  setRgbBands: (id: string, r: number, g: number, b: number) => void;
  setRgbStretch: (
    id: string,
    channel: 'r' | 'g' | 'b',
    min: number,
    max: number,
    gamma: number
  ) => void;
  setVectorStyle: (id: string, property: string, value: string | number) => void;
  setColorByField: (id: string, fieldName: string | null) => void;
  setVectorFeatureFilter: (
    id: string,
    fieldName: string,
    allowedValues: Array<string | number> | null
  ) => void;
  showAttributeTable: (layerId: string) => void;
  showHistogram: (layerId: string, band: number) => void;
  createRgbCompositionLayer: (sourceLayerId: string) => Promise<string | null>;
  createCrossLayerRgbCompositionLayer: (sourceLayerId: string) => Promise<string | null>;
  reorderLayers: (fromIndex: number, toIndex: number) => void;
  splitBySensor: (id: string) => string[];
}

/** Extended raster layer with UI state */
interface RasterLayerWithUI extends RasterLayer {
  showRgbStretch?: boolean;
}

/** Per-layer transient UI state: which filter field groups are expanded */
const expandedFilterFields = new Map<string, Set<string>>();
function getExpandedFields(layerId: string): Set<string> {
  let s = expandedFilterFields.get(layerId);
  if (!s) {
    s = new Set();
    expandedFilterFields.set(layerId, s);
  }
  return s;
}

/**
 * Update the layer panel UI with current layers.
 * Renders each layer as a draggable item with visibility toggle, opacity slider, and remove button.
 * @param manager - The LayerManager instance
 */
export function updateLayerPanel(manager: LayerManagerWithUI): void {
  const layerList = document.getElementById(manager.options.layerListId);
  if (!layerList) return;

  // Ensure the container allows drops (only add once)
  if (!layerList.dataset.dropInitialized) {
    layerList.dataset.dropInitialized = 'true';
    layerList.addEventListener('dragover', e => {
      e.preventDefault();
      e.stopPropagation();
    });
    layerList.addEventListener('drop', e => {
      e.preventDefault();
      e.stopPropagation();
    });
  }

  layerList.innerHTML = '';

  const displayOrder = [...manager.layerOrder].reverse();

  displayOrder.forEach((id, displayIndex) => {
    const layer = manager.layers.get(id);
    if (!layer) return;

    const item = document.createElement('div');
    item.className = `layer-item${id === manager.selectedLayerId ? ' selected' : ''}`;
    item.draggable = true;
    item.dataset.layerId = id;
    item.dataset.index = String(manager.layerOrder.length - 1 - displayIndex);

    item.addEventListener('click', e => {
      const target = e.target as HTMLElement;
      if (target.tagName !== 'INPUT' && target.tagName !== 'BUTTON') {
        manager.selectLayer(id);
      }
    });
    item.addEventListener('dragstart', e => handleDragStart(manager, e, item));
    item.addEventListener('dragover', e => handleDragOver(manager, e, item));
    item.addEventListener('drop', e => handleDrop(manager, e, item));
    item.addEventListener('dragend', () => handleDragEnd(manager));

    const headerRow = document.createElement('div');
    headerRow.className = 'layer-header';

    const checkbox = document.createElement('input');
    checkbox.type = 'checkbox';
    checkbox.checked = layer.visible;
    checkbox.addEventListener('change', () => manager.toggleLayerVisibility(id));

    const name = document.createElement('span');
    name.className = 'layer-name';
    const fileName = layer.path.split('/').pop()?.split('\\').pop() || 'Unknown';
    const displayName = layer.displayName || fileName;
    name.textContent = displayName;
    // Store full name as data attribute for CSS hover popup
    name.dataset.fullName = displayName;

    if (layer.type === 'vector') {
      const vectorLayer = layer as VectorLayer;
      name.title = `${displayName}\n\n${layer.path}\n${vectorLayer.feature_count} features, ${vectorLayer.geometry_type}\nDouble-click to rename`;
    } else if ((layer as RasterLayer).isComposition) {
      const rasterLayer = layer as RasterLayer;
      name.title = `${displayName}\n\nRGB Composition\nR: Band ${rasterLayer.rgbBands.r}, G: Band ${rasterLayer.rgbBands.g}, B: Band ${rasterLayer.rgbBands.b}\n${rasterLayer.width}x${rasterLayer.height}\nDouble-click to rename`;
      name.style.fontStyle = 'italic';
    } else if ((layer as RasterLayer).isSensorLayer) {
      const rasterLayer = layer as RasterLayer;
      const source = rasterLayer.sources?.[rasterLayer.sensorIndex ?? -1];
      const bands = layerBands(rasterLayer);
      name.title = `${displayName}\n\n${source ? sensorTitle(source) : 'Sensor'}, ${bands.length} band(s): ${bands[0]}–${bands[bands.length - 1]} of the stack\n${source?.path ?? layer.path}\nDouble-click to rename`;
    } else if ((layer as RasterLayer).isBandMathLayer) {
      const rasterLayer = layer as RasterLayer;
      name.title = `${displayName}\n\nBand math: ${rasterLayer.bandMath?.expression ?? ''}\n${layer.path}\nDouble-click to rename`;
      name.style.fontStyle = 'italic';
    } else {
      const rasterLayer = layer as RasterLayer;
      name.title = `${displayName}\n\n${layer.path}\n${rasterLayer.width}x${rasterLayer.height}, ${rasterLayer.bands} band(s)\nDouble-click to rename`;
    }

    // Double-click to rename
    name.addEventListener('dblclick', e => {
      e.stopPropagation();
      startRenameLayer(manager, id, name, displayName);
    });

    // Move up button (toward front/top visually = higher index in layerOrder)
    const actualIndex = manager.layerOrder.length - 1 - displayIndex;
    const moveUpBtn = document.createElement('button');
    moveUpBtn.className = 'layer-move-btn';
    moveUpBtn.textContent = '▲';
    moveUpBtn.title = 'Move layer up (to front)';
    moveUpBtn.disabled = displayIndex === 0; // Already at top
    moveUpBtn.addEventListener('click', e => {
      e.stopPropagation();
      if (actualIndex < manager.layerOrder.length - 1) {
        manager.reorderLayers(actualIndex, actualIndex + 1);
      }
    });

    // Move down button (toward back/bottom visually = lower index in layerOrder)
    const moveDownBtn = document.createElement('button');
    moveDownBtn.className = 'layer-move-btn';
    moveDownBtn.textContent = '▼';
    moveDownBtn.title = 'Move layer down (to back)';
    moveDownBtn.disabled = displayIndex === manager.layerOrder.length - 1; // Already at bottom
    moveDownBtn.addEventListener('click', e => {
      e.stopPropagation();
      if (actualIndex > 0) {
        manager.reorderLayers(actualIndex, actualIndex - 1);
      }
    });

    const removeBtn = document.createElement('button');
    removeBtn.className = 'layer-remove';
    removeBtn.textContent = '\u00d7';
    removeBtn.title = 'Remove layer';
    removeBtn.addEventListener('click', e => {
      e.stopPropagation();
      manager.removeLayer(id);
    });

    headerRow.appendChild(checkbox);
    headerRow.appendChild(name);
    headerRow.appendChild(moveUpBtn);
    headerRow.appendChild(moveDownBtn);
    const raster = layer as RasterLayer;
    if (
      layer.type === 'raster' &&
      !raster.sourceLayerId &&
      !raster.isComposition &&
      !raster.isCrossLayerComposition
    ) {
      const reloadBtn = document.createElement('button');
      reloadBtn.className = 'layer-reload';
      reloadBtn.textContent = '\u21bb';
      reloadBtn.title = 'Reload from disk';
      reloadBtn.addEventListener('click', e => {
        e.stopPropagation();
        void manager.reloadLayer(id);
      });
      headerRow.appendChild(reloadBtn);
    }
    headerRow.appendChild(removeBtn);

    const opacityRow = document.createElement('div');
    opacityRow.className = 'layer-opacity';

    const opacityLabel = document.createElement('span');
    opacityLabel.className = 'opacity-label';
    opacityLabel.textContent = 'Opacity';

    const opacitySlider = document.createElement('input');
    opacitySlider.type = 'range';
    opacitySlider.min = '0';
    opacitySlider.max = '100';
    opacitySlider.value = String(Math.round(layer.opacity * 100));
    opacitySlider.draggable = false;
    // Prevent drag from starting when using slider
    opacitySlider.addEventListener('mousedown', e => e.stopPropagation());
    opacitySlider.addEventListener('touchstart', e => e.stopPropagation());
    opacitySlider.addEventListener('input', e => {
      const target = e.target as HTMLInputElement;
      manager.setLayerOpacity(id, parseInt(target.value, 10) / 100);
    });

    opacityRow.appendChild(opacityLabel);
    opacityRow.appendChild(opacitySlider);

    item.appendChild(headerRow);
    item.appendChild(opacityRow);

    // Vector layer filter UI
    if (layer.type === 'vector') {
      renderVectorFilterUI(manager, item, layer as VectorLayer);
    }

    // Add band selector for multi-band rasters
    if (layer.type === 'raster') {
      const rasterLayer = layer as RasterLayer;
      const panelBands = layerBands(rasterLayer);
      if (panelBands.length > 1 && !rasterLayer.isComposition && !rasterLayer.bandMath) {
        const bandRow = document.createElement('div');
        bandRow.className = 'layer-band-selector';

        const bandTitle = document.createElement('span');
        bandTitle.className = 'band-label';
        bandTitle.textContent = 'Band';

        const bandSelect = document.createElement('select');
        bandSelect.className = 'band-select';

        // Add grayscale band options
        for (const i of panelBands) {
          const option = document.createElement('option');
          option.value = `band-${i}`;
          option.textContent = bandLabel(rasterLayer, i);
          if (rasterLayer.displayMode === 'grayscale' && rasterLayer.band === i) {
            option.selected = true;
          }
          bandSelect.appendChild(option);
        }

        // Add RGB option if 3+ bands
        if (panelBands.length >= 3) {
          const rgbOption = document.createElement('option');
          rgbOption.value = 'rgb';
          rgbOption.textContent = 'RGB';
          if (rasterLayer.displayMode === 'rgb') {
            rgbOption.selected = true;
          }
          bandSelect.appendChild(rgbOption);
        }

        bandSelect.addEventListener('change', e => {
          e.stopPropagation();
          const target = e.target as HTMLSelectElement;
          const { value } = target;
          if (value === 'rgb') {
            manager.setLayerDisplayMode(id, 'rgb');
          } else {
            const bandNum = parseInt(value.replace('band-', ''), 10);
            manager.setLayerDisplayMode(id, 'grayscale');
            manager.setLayerBand(id, bandNum);
          }
        });

        bandRow.appendChild(bandTitle);
        bandRow.appendChild(bandSelect);
        item.appendChild(bandRow);
      }

      // Add quick actions row for raster layers
      const actionsRow = document.createElement('div');
      actionsRow.className = 'layer-actions';

      // Auto Stretch button
      const autoStretchBtn = document.createElement('button');
      autoStretchBtn.className = 'layer-action-btn';
      autoStretchBtn.innerHTML = '<span class="action-icon">⚡</span> Auto';
      autoStretchBtn.title = 'Auto stretch to min/max values';
      autoStretchBtn.addEventListener('click', e => {
        e.stopPropagation();
        const bandStats = rasterLayer.band_stats[rasterLayer.band - 1];
        if (bandStats) {
          manager.setLayerStretch(id, bandStats.min, bandStats.max, 1.0);
        }
      });

      // Histogram button (toggle)
      const histogramBtn = document.createElement('button');
      histogramBtn.className = 'layer-action-btn';
      histogramBtn.innerHTML = '<span class="action-icon">📊</span> Hist';
      histogramBtn.title = 'Toggle histogram for this layer';
      histogramBtn.addEventListener('click', e => {
        e.stopPropagation();
        const histPanel = document.getElementById('histogram-panel');
        if (histPanel && histPanel.classList.contains('visible')) {
          histPanel.classList.remove('visible');
        } else {
          manager.showHistogram(id, rasterLayer.band);
        }
      });

      // Display button (opens floating display panel)
      const displayBtn = document.createElement('button');
      displayBtn.className = 'layer-action-btn';
      displayBtn.innerHTML = '<span class="action-icon">🎨</span> Display';
      displayBtn.title = 'Open display settings for this layer';
      displayBtn.addEventListener('click', e => {
        e.stopPropagation();
        const displayPanel = document.getElementById('display-panel');
        if (displayPanel) {
          const isVisible = displayPanel.classList.contains('visible');
          const currentSelected = manager.selectedLayerId;

          if (isVisible && currentSelected === id) {
            // Toggle off if same layer
            displayPanel.classList.remove('visible');
          } else {
            // Select this layer and show panel
            manager.selectLayer(id);
            displayPanel.classList.add('visible');
          }
        }
      });

      actionsRow.appendChild(autoStretchBtn);
      actionsRow.appendChild(histogramBtn);
      actionsRow.appendChild(displayBtn);
      item.appendChild(actionsRow);
    }

    layerList.appendChild(item);
  });

  const fitBoundsBtn = document.getElementById(
    manager.options.fitBoundsButtonId
  ) as HTMLButtonElement | null;
  if (fitBoundsBtn) {
    fitBoundsBtn.disabled = manager.layers.size === 0;
  }
}

/**
 * Start inline rename editing for a layer
 */
function startRenameLayer(
  manager: LayerManagerWithUI,
  id: string,
  nameElement: HTMLElement,
  currentName: string
): void {
  const input = document.createElement('input');
  input.type = 'text';
  input.className = 'layer-name-input';
  input.value = currentName;

  const commitRename = (): void => {
    const newName = input.value.trim();
    if (newName && newName !== currentName) {
      manager.renameLayer(id, newName);
    } else {
      manager.updateLayerPanel(); // Restore original
    }
  };

  input.addEventListener('blur', commitRename);
  input.addEventListener('keydown', e => {
    if (e.key === 'Enter') {
      e.preventDefault();
      commitRename();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      manager.updateLayerPanel(); // Cancel
    }
  });

  nameElement.replaceWith(input);
  input.focus();
  input.select();
}

/**
 * Render inline filter UI for a vector layer.
 * One collapsible group per categorical field, with checkboxes + counts and All/None buttons.
 */
function renderVectorFilterUI(
  manager: LayerManagerWithUI,
  item: HTMLElement,
  layer: VectorLayer
): void {
  const fields: FilterableField[] = computeFilterableFields(layer);
  if (fields.length === 0) return;

  const container = document.createElement('div');
  container.className = 'layer-filter';

  const expandedSet = getExpandedFields(layer.id);
  const currentFilters = layer.style.featureFilters || {};

  for (const field of fields) {
    const group = document.createElement('div');
    group.className = 'filter-field';

    const header = document.createElement('div');
    header.className = 'filter-field-header';

    const caret = document.createElement('span');
    caret.className = 'filter-caret';
    const isExpanded = expandedSet.has(field.name);
    caret.textContent = isExpanded ? '▼' : '▶';

    const fieldLabel = document.createElement('span');
    fieldLabel.className = 'filter-field-name';
    fieldLabel.textContent = field.displayName;
    fieldLabel.title = field.name;

    const summary = document.createElement('span');
    summary.className = 'filter-field-summary';
    const allowed = currentFilters[field.name];
    if (!allowed) {
      summary.textContent = `all (${field.values.length})`;
    } else {
      summary.textContent = `${allowed.length}/${field.values.length}`;
    }

    header.appendChild(caret);
    header.appendChild(fieldLabel);
    header.appendChild(summary);
    header.addEventListener('click', e => {
      e.stopPropagation();
      if (expandedSet.has(field.name)) {
        expandedSet.delete(field.name);
      } else {
        expandedSet.add(field.name);
      }
      manager.updateLayerPanel();
    });
    group.appendChild(header);

    if (isExpanded) {
      const body = document.createElement('div');
      body.className = 'filter-field-body';

      const list = document.createElement('div');
      list.className = 'filter-value-list';

      const allValues = field.values.map(v => v.value);
      const isAllowed = (v: string | number): boolean => {
        if (!allowed) return true;
        return allowed.includes(v);
      };

      for (const entry of field.values) {
        const row = document.createElement('label');
        row.className = 'filter-value-row';
        const cb = document.createElement('input');
        cb.type = 'checkbox';
        cb.checked = isAllowed(entry.value);
        cb.addEventListener('mousedown', ev => ev.stopPropagation());
        cb.addEventListener('change', () => {
          const current = layer.style.featureFilters?.[field.name];
          const present = current ? [...current] : [...allValues];
          if (cb.checked) {
            if (!present.includes(entry.value)) present.push(entry.value);
          } else {
            const idx = present.indexOf(entry.value);
            if (idx >= 0) present.splice(idx, 1);
          }
          // If everything is selected, clear the filter
          const next =
            present.length === allValues.length && allValues.every(v => present.includes(v))
              ? null
              : present;
          manager.setVectorFeatureFilter(layer.id, field.name, next);
          manager.updateLayerPanel();
        });

        const valSpan = document.createElement('span');
        valSpan.className = 'filter-value-name';
        valSpan.textContent = String(entry.value);

        const countSpan = document.createElement('span');
        countSpan.className = 'filter-value-count';
        countSpan.textContent = `(${entry.count})`;

        row.appendChild(cb);
        row.appendChild(valSpan);
        row.appendChild(countSpan);
        list.appendChild(row);
      }

      body.appendChild(list);

      const actions = document.createElement('div');
      actions.className = 'filter-actions';

      const allBtn = document.createElement('button');
      allBtn.className = 'filter-action-btn';
      allBtn.textContent = 'All';
      allBtn.addEventListener('click', e => {
        e.stopPropagation();
        manager.setVectorFeatureFilter(layer.id, field.name, null);
        manager.updateLayerPanel();
      });

      const noneBtn = document.createElement('button');
      noneBtn.className = 'filter-action-btn';
      noneBtn.textContent = 'None';
      noneBtn.addEventListener('click', e => {
        e.stopPropagation();
        manager.setVectorFeatureFilter(layer.id, field.name, []);
        manager.updateLayerPanel();
      });

      actions.appendChild(allBtn);
      actions.appendChild(noneBtn);
      body.appendChild(actions);

      group.appendChild(body);
    }

    container.appendChild(group);
  }

  item.appendChild(container);
}

/**
 * Update dynamic controls panel based on selected layer.
 * Shows vector styling controls or raster band/stretch controls.
 * @param manager - The LayerManager instance
 */
export function updateDynamicControls(manager: LayerManagerWithUI): void {
  const controlsPanel = document.getElementById(manager.options.dynamicControlsId);
  if (!controlsPanel) return;

  const layer = manager.selectedLayerId ? manager.layers.get(manager.selectedLayerId) : null;

  if (!layer) {
    controlsPanel.innerHTML = '<div class="no-layer-selected">Select a layer to adjust</div>';
    return;
  }

  // Vector layer controls
  if (layer.type === 'vector') {
    renderVectorControls(manager, controlsPanel, layer as VectorLayer);
    return;
  }

  // Raster layer controls
  renderRasterControls(manager, controlsPanel, layer as RasterLayerWithUI);
}

/**
 * Render vector layer style controls
 */
function renderVectorControls(
  manager: LayerManagerWithUI,
  controlsPanel: HTMLElement,
  layer: VectorLayer
): void {
  const fields = layer.fields || [];
  const fieldOptions = fields
    .map(
      f =>
        `<option value="${f.name}" ${layer.style.colorByField === f.name ? 'selected' : ''}>${f.name}</option>`
    )
    .join('');

  controlsPanel.innerHTML = `
    <div class="control-section">
      <label>Layer Type</label>
      <span style="color: #888; font-size: 12px;">Vector (${layer.geometry_type})</span>
    </div>
    <div class="control-section">
      <label>Features</label>
      <span style="color: #888; font-size: 12px;">${layer.feature_count} features</span>
    </div>
    <button id="show-attributes" class="control-btn">Open Attribute Table</button>
    <div class="control-section" style="margin-top: 12px;">
      <label>Color By Field</label>
      <select id="color-by-field">
        <option value="">-- Solid Color --</option>
        ${fieldOptions}
      </select>
    </div>
    <div class="control-section">
      <label>Fill Color</label>
      <input type="color" id="vector-fill-color" value="${layer.style.fillColor}">
    </div>
    <div class="control-section">
      <label>Fill Opacity <span class="value-display">${(layer.style.fillOpacity * 100).toFixed(0)}%</span></label>
      <input type="range" id="vector-fill-opacity" min="0" max="100" value="${layer.style.fillOpacity * 100}">
    </div>
    <div class="control-section">
      <label>Stroke Color</label>
      <input type="color" id="vector-stroke-color" value="${layer.style.strokeColor}">
    </div>
    <div class="control-section">
      <label>Stroke Width <span class="value-display">${layer.style.strokeWidth}px</span></label>
      <input type="range" id="vector-stroke-width" min="0.5" max="10" value="${layer.style.strokeWidth}" step="0.5">
    </div>
    <div class="control-section">
      <label>Point Radius <span class="value-display">${layer.style.pointRadius}px</span></label>
      <input type="range" id="vector-point-radius" min="1" max="20" value="${layer.style.pointRadius}">
    </div>
  `;

  // Attach event listeners
  attachVectorEventListeners(manager, layer);
}

/**
 * Attach vector control event listeners
 */
function attachVectorEventListeners(manager: LayerManagerWithUI, layer: VectorLayer): void {
  const fillColorInput = document.getElementById('vector-fill-color') as HTMLInputElement | null;
  const fillOpacityInput = document.getElementById(
    'vector-fill-opacity'
  ) as HTMLInputElement | null;
  const strokeColorInput = document.getElementById(
    'vector-stroke-color'
  ) as HTMLInputElement | null;
  const strokeWidthInput = document.getElementById(
    'vector-stroke-width'
  ) as HTMLInputElement | null;
  const pointRadiusInput = document.getElementById(
    'vector-point-radius'
  ) as HTMLInputElement | null;
  const showAttributesBtn = document.getElementById('show-attributes');
  const colorByFieldSelect = document.getElementById('color-by-field') as HTMLSelectElement | null;

  if (showAttributesBtn) {
    showAttributesBtn.addEventListener('click', () => {
      if (manager.selectedLayerId) {
        manager.showAttributeTable(manager.selectedLayerId);
      }
    });
  }
  if (colorByFieldSelect) {
    colorByFieldSelect.addEventListener('change', e => {
      const target = e.target as HTMLSelectElement;
      if (manager.selectedLayerId) {
        manager.setColorByField(manager.selectedLayerId, target.value || null);
      }
    });
  }
  if (fillColorInput) {
    fillColorInput.addEventListener('change', e => {
      const target = e.target as HTMLInputElement;
      if (manager.selectedLayerId) {
        manager.setVectorStyle(manager.selectedLayerId, 'fillColor', target.value);
        layer.style.colorByField = null;
        if (colorByFieldSelect) colorByFieldSelect.value = '';
      }
    });
  }
  if (fillOpacityInput) {
    fillOpacityInput.addEventListener('input', e => {
      const target = e.target as HTMLInputElement;
      const opacity = parseInt(target.value, 10) / 100;
      const label = target.previousElementSibling as HTMLElement;
      const valueDisplay = label?.querySelector('.value-display');
      if (valueDisplay) valueDisplay.textContent = `${target.value}%`;
      if (manager.selectedLayerId) {
        manager.setVectorStyle(manager.selectedLayerId, 'fillOpacity', opacity);
      }
    });
  }
  if (strokeColorInput) {
    strokeColorInput.addEventListener('change', e => {
      const target = e.target as HTMLInputElement;
      if (manager.selectedLayerId) {
        manager.setVectorStyle(manager.selectedLayerId, 'strokeColor', target.value);
      }
    });
  }
  if (strokeWidthInput) {
    strokeWidthInput.addEventListener('input', e => {
      const target = e.target as HTMLInputElement;
      const width = parseFloat(target.value);
      const label = target.previousElementSibling as HTMLElement;
      const valueDisplay = label?.querySelector('.value-display');
      if (valueDisplay) valueDisplay.textContent = `${width}px`;
      if (manager.selectedLayerId) {
        manager.setVectorStyle(manager.selectedLayerId, 'strokeWidth', width);
      }
    });
  }
  if (pointRadiusInput) {
    pointRadiusInput.addEventListener('input', e => {
      const target = e.target as HTMLInputElement;
      const radius = parseInt(target.value, 10);
      const label = target.previousElementSibling as HTMLElement;
      const valueDisplay = label?.querySelector('.value-display');
      if (valueDisplay) valueDisplay.textContent = `${radius}px`;
      if (manager.selectedLayerId) {
        manager.setVectorStyle(manager.selectedLayerId, 'pointRadius', radius);
      }
    });
  }
}

/**
 * Render raster layer controls
 */
function renderRasterControls(
  manager: LayerManagerWithUI,
  controlsPanel: HTMLElement,
  layer: RasterLayerWithUI
): void {
  const bandOptions = bandOptionsHtml(layer, layer.band);

  // Cross-layer RGB takes one band from each of three layers
  const channelLayers = Array.from(manager.layers.values()).filter(
    l => l.type === 'raster' && !(l as RasterLayer).isComposition
  );
  const canCrossLayerRgb = channelLayers.length >= 3;

  const modeOptions = `
    <option value="grayscale" ${layer.displayMode === 'grayscale' ? 'selected' : ''}>Grayscale</option>
    ${layerBands(layer).length >= 3 && !layer.isBandMathLayer ? `<option value="rgb" ${layer.displayMode === 'rgb' ? 'selected' : ''}>RGB Composite</option>` : ''}
    ${canCrossLayerRgb && !layer.isBandMathLayer ? `<option value="crossLayerRgb" ${layer.displayMode === 'crossLayerRgb' ? 'selected' : ''}>Cross-Layer RGB</option>` : ''}
  `;

  let controlsHtml = `
    <div class="control-section">
      <label>Display Mode</label>
      <select id="display-mode">${modeOptions}</select>
    </div>
  `;

  // Above the (long) stretch controls so these are visible without scrolling.
  controlsHtml += renderSensorControls(manager, layer);
  if (layer.suggest_overviews) {
    controlsHtml += `
    <div class="control-section">
      <label>Overviews</label>
      <div class="value-display">None: slow when zoomed out</div>
      <button id="build-overviews" class="control-btn">Build Overviews</button>
    </div>
  `;
  }
  if (layer.georef_method === 'rpc') {
    controlsHtml += renderRpcElevationControls(layer);
  }

  if (layer.displayMode === 'grayscale') {
    controlsHtml += renderGrayscaleControls(layer, bandOptions);
  } else if (layer.displayMode === 'crossLayerRgb') {
    controlsHtml += renderCrossLayerRgbControls(manager, layer);
  } else {
    controlsHtml += renderRgbControls(layer);
  }
  controlsHtml += renderDisplayAdjustControls(layer);

  controlsPanel.innerHTML = controlsHtml;
  attachDisplayAdjustListeners(manager);

  // Attach event listeners
  attachRasterEventListeners(manager, layer);
  document.getElementById('build-overviews')?.addEventListener('click', () => {
    void manager.buildOverviews(layer.id);
  });
  document.getElementById('split-sensors')?.addEventListener('click', () => {
    manager.splitBySensor(layer.id);
  });
  if (layer.georef_method === 'rpc') {
    attachRpcElevationListeners(manager, layer);
  }
}

/**
 * A multi-sensor stack lists its sensors and can add one layer per sensor; a
 * sensor layer says which sensor it shows.
 */
function renderSensorControls(manager: LayerManagerWithUI, layer: RasterLayer): string {
  if (layer.isSensorLayer) {
    const source = layer.sources?.[layer.sensorIndex ?? -1];
    if (!source) return '';
    const stack = layer.sourceLayerId ? manager.layers.get(layer.sourceLayerId) : undefined;
    const stackName = stack?.displayName || layer.path.split(/[/\\]/).pop() || '';
    return `
    <div class="control-section">
      <label>Sensor</label>
      <div class="value-display" title="${escapeHtml(source.path)}">${escapeHtml(sensorTitle(source))} · ${source.bands.length} band(s) of ${escapeHtml(stackName)}</div>
    </div>
  `;
  }
  const sources = layer.sources ?? [];
  if (sources.length < 2 || layer.sourceLayerId || layer.isComposition) return '';
  const shown = new Set(
    [...manager.layers.values()]
      .filter(
        l => (l as RasterLayer).isSensorLayer && (l as RasterLayer).sourceLayerId === layer.id
      )
      .map(l => (l as RasterLayer).sensorIndex)
  );
  const list = sources
    .map(
      (s, i) =>
        `<li>${escapeHtml(sensorTitle(s))} · bands ${s.bands[0]}${s.bands.length > 1 ? `–${s.bands[s.bands.length - 1]}` : ''}${shown.has(i) ? ' ✓' : ''}</li>`
    )
    .join('');
  return `
    <div class="control-section">
      <label>Sensors (${sources.length})</label>
      <ul class="sensor-list">${list}</ul>
      <button id="split-sensors" class="control-btn" title="Add one layer per sensor, each over its own footprint">One Layer per Sensor</button>
    </div>
  `;
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/** Elevation of a layer that hasn't had one applied yet: the model's height. */
const MODEL_HEIGHT: RpcElevation = { source: 'none', demPath: null, height: null };

/**
 * Render RPC terrain controls: elevation source (online DEM, local DEM file,
 * constant height) and the constant/fallback height
 */
function renderRpcElevationControls(layer: RasterLayer): string {
  const elevation = layer.rpcElevation ?? MODEL_HEIGHT;
  const demName = elevation.demPath?.split('/').pop()?.split('\\').pop();
  const defaultHeight = layer.rpc_default_height ?? 0;
  const option = (value: RpcElevation['source'], label: string) =>
    `<option value="${value}" ${elevation.source === value ? 'selected' : ''}>${label}</option>`;

  let detail = '';
  if (elevation.source === 'online') {
    detail =
      elevation.demHeightOffset != null
        ? `Copernicus GLO-30 · geoid N = ${elevation.demHeightOffset.toFixed(1)} m`
        : 'Copernicus GLO-30 · no geoid correction';
  } else if (elevation.source === 'file' && demName) {
    detail = `DEM: ${escapeHtml(demName)}`;
  }

  return `
    <div class="control-section">
      <label for="rpc-source">RPC Elevation</label>
      <select id="rpc-source">
        ${option('online', 'Copernicus 30 m (online)')}
        ${option('file', 'Local DEM file...')}
        ${option('none', 'Constant height')}
      </select>
      ${detail ? `<div class="value-display" id="rpc-dem-name" title="${escapeHtml(elevation.demPath ?? '')}">${detail}</div>` : ''}
      ${elevation.source === 'file' ? '<button id="rpc-dem-choose" class="control-btn">Change DEM...</button>' : ''}
    </div>
    <div class="control-section">
      <label for="rpc-height">${elevation.source === 'none' ? 'Height (m)' : 'Height outside DEM (m)'}</label>
      <input type="number" id="rpc-height" step="1" placeholder="${defaultHeight} (model default)"
        value="${elevation.height ?? ''}">
    </div>
  `;
}

/** Ask for a local DEM file; null if cancelled. */
async function pickDemFile(): Promise<string | null> {
  const selected = await open({
    multiple: false,
    title: 'Select DEM',
    filters: [
      {
        name: 'Elevation rasters',
        extensions: ['tif', 'tiff', 'vrt', 'dt0', 'dt1', 'dt2', 'hgt', 'img'],
      },
      { name: 'All files', extensions: ['*'] },
    ],
  });
  return typeof selected === 'string' ? selected : null;
}

/**
 * Attach RPC terrain control listeners
 */
function attachRpcElevationListeners(manager: LayerManagerWithUI, layer: RasterLayer): void {
  const current = (): RpcElevation => layer.rpcElevation ?? MODEL_HEIGHT;

  const sourceSelect = document.getElementById('rpc-source') as HTMLSelectElement | null;
  sourceSelect?.addEventListener('change', async () => {
    const source = sourceSelect.value as RpcElevation['source'];
    if (source === 'file') {
      const demPath = await pickDemFile();
      if (!demPath) {
        sourceSelect.value = current().source; // cancelled: keep what's applied
        return;
      }
      await manager.setRpcElevation(layer.id, { ...current(), source, demPath });
    } else {
      await manager.setRpcElevation(layer.id, { ...current(), source });
    }
  });

  document.getElementById('rpc-dem-choose')?.addEventListener('click', async () => {
    const demPath = await pickDemFile();
    if (demPath) {
      await manager.setRpcElevation(layer.id, { ...current(), source: 'file', demPath });
    }
  });

  const heightInput = document.getElementById('rpc-height') as HTMLInputElement | null;
  heightInput?.addEventListener('change', () => {
    const raw = heightInput.value.trim();
    const height = raw === '' ? null : Number(raw);
    if (height !== null && !Number.isFinite(height)) return;
    void manager.setRpcElevation(layer.id, { ...current(), height });
  });
}

/**
 * Render grayscale stretch controls
 */
/** Slider step and display digits suited to a value span */
function sliderPrecision(span: number): { step: number; digits: number } {
  if (!(span > 0) || span >= 1000) return { step: 0.1, digits: 1 };
  const step = 10 ** Math.floor(Math.log10(span / 1000));
  return { step, digits: Math.max(1, Math.min(6, -Math.floor(Math.log10(step)))) };
}

/** Band math selector: off, a template over bands A and B, or a custom expression */
function renderBandMathControls(layer: RasterLayer): string {
  if (layer.bands < 2 || layer.isComposition) return '';
  const math = layer.bandMath;
  const template = math?.template ?? 'off';
  const a = math?.a ?? Math.min(layer.bands, 2);
  const b = math?.b ?? 1;
  // Any band of the dataset: band math can mix a stack's sensors
  const allBands = Array.from({ length: layer.bands }, (_, i) => i + 1);
  const bandSelect = (id: string, value: number) =>
    `<select id="${id}">${bandOptionsHtml(layer, value, allBands)}</select>`;
  const templates = (Object.keys(BAND_MATH_TEMPLATES) as BandMathTemplate[])
    .map(
      t =>
        `<option value="${t}" ${t === template ? 'selected' : ''}>${BAND_MATH_TEMPLATES[t].label}</option>`
    )
    .join('');
  return `
    <div class="control-section band-math-section">
      <label>Band Math</label>
      <select id="band-math-template">
        ${layer.isBandMathLayer ? '' : `<option value="off" ${template === 'off' ? 'selected' : ''}>Off (single band)</option>`}
        ${templates}
        <option value="custom" ${template === 'custom' ? 'selected' : ''}>Custom expression</option>
      </select>
      <div id="band-math-ab" class="band-math-ab" ${template === 'off' || template === 'custom' ? 'hidden' : ''}>
        <label>A ${bandSelect('band-math-a', a)}</label>
        <label>B ${bandSelect('band-math-b', b)}</label>
      </div>
      <input type="text" id="band-math-expr" class="band-math-expr" spellcheck="false"
        placeholder="(b4 - b3) / (b4 + b3)" value="${escapeHtml(math?.expression ?? '')}"
        ${template === 'off' ? 'hidden' : ''} ${template !== 'custom' ? 'readonly' : ''}>
      <div class="band-math-help" ${template === 'custom' ? '' : 'hidden'}>b1…b${layer.bands}, + − × ÷ ^, abs sqrt log log10 exp min max</div>
      <div class="band-math-actions" ${template === 'off' ? 'hidden' : ''}>
        <button id="band-math-apply" class="control-btn">Apply</button>
        ${layer.isBandMathLayer ? '' : '<button id="band-math-new-layer" class="control-btn" title="Add the expression as a new layer, keeping this one as it is">Create Layer</button>'}
      </div>
    </div>
  `;
}

function renderGrayscaleControls(layer: RasterLayer, bandOptions: string): string {
  const math = layer.bandMath;
  const bandStats = layer.band_stats[layer.band - 1] || { min: 0, max: 255 };
  const [dataMin, dataMax] = math ? math.range : [bandStats.min, bandStats.max];
  // Presets (percentiles, bit range) can fall outside the band's min/max
  const sliderMin = Math.min(dataMin, layer.stretch.min);
  const sliderMax = Math.max(dataMax, layer.stretch.max);
  const { step, digits } = sliderPrecision(sliderMax - sliderMin);
  const colormap = layer.colormap ?? 'gray';
  const colormapOptions = COLORMAPS.map(
    name =>
      `<option value="${name}" ${name === colormap ? 'selected' : ''}>${COLORMAP_LABELS[name]}</option>`
  ).join('');
  return `
    ${
      math
        ? ''
        : `<div class="control-section">
      <label>Band</label>
      <select id="band-select">${bandOptions}</select>
    </div>`
    }
    ${renderBandMathControls(layer)}
    <div class="control-section">
      <label>Colormap</label>
      <select id="colormap-select">${colormapOptions}</select>
      <div id="colormap-preview" class="colormap-preview" style="background: ${colormapGradient(colormap)}"></div>
    </div>
    ${
      math
        ? ''
        : `${renderStretchPresetControl('stretch-preset', layer, [layer.band_stats[layer.band - 1]])}
    <div class="control-section">
      <label class="stretch-toggle-label">
        <input type="checkbox" id="stretch-equalize" ${layer.equalize ? 'checked' : ''}>
        Histogram equalization
      </label>
    </div>`
    }
    <div class="control-section">
      <label>Min <span class="value-display">${layer.stretch.min.toFixed(digits)}</span></label>
      <input type="range" id="stretch-min" min="${sliderMin}" max="${sliderMax}" value="${layer.stretch.min}" step="${step}" data-digits="${digits}">
    </div>
    <div class="control-section">
      <label>Max <span class="value-display">${layer.stretch.max.toFixed(digits)}</span></label>
      <input type="range" id="stretch-max" min="${sliderMin}" max="${sliderMax}" value="${layer.stretch.max}" step="${step}" data-digits="${digits}">
    </div>
    <div class="control-section">
      <label>Gamma <span class="value-display">${layer.stretch.gamma.toFixed(2)}</span></label>
      <input type="range" id="stretch-gamma" min="0.1" max="3.0" value="${layer.stretch.gamma}" step="0.05">
    </div>
    <button id="auto-stretch" class="control-btn">Auto Stretch</button>
    ${math ? '' : '<button id="show-histogram" class="control-btn">Show Histogram</button>'}
    <button id="show-image-stats" class="control-btn" title="Per-column and per-line statistics (reads the full band)">Image Statistics</button>
  `;
}

/**
 * Stretch preset selector. "Full bit range" appears only when every band's
 * bit depth is known; "Custom" only once limits were edited by hand.
 */
function renderStretchPresetControl(
  id: string,
  layer: RasterLayer,
  stats: Array<BandStats | undefined>
): string {
  const current = layer.stretchPreset ?? 'minmax';
  const presets: StretchPreset[] = ['p2', 'p1', 'minmax'];
  if (stats.every(s => bitRange(s))) presets.push('bits');
  if (current === 'custom') presets.push('custom');
  const options = presets
    .map(
      p =>
        `<option value="${p}" ${p === current ? 'selected' : ''}>${STRETCH_PRESET_LABELS[p]}</option>`
    )
    .join('');
  return `
    <div class="control-section">
      <label>Stretch</label>
      <select id="${id}">${options}</select>
    </div>
  `;
}

/** Brightness, contrast, saturation and interpolation (applied on the GPU) */
function renderDisplayAdjustControls(layer: RasterLayer): string {
  const adjust = { ...DEFAULT_ADJUST, ...layer.adjust };
  const resampling = toResamplingKernel(adjust.resampling);
  const slider = (key: 'brightness' | 'contrast' | 'saturation', label: string): string => `
    <div class="control-section">
      <label>${label} <span class="value-display">${adjust[key].toFixed(2)}</span></label>
      <input type="range" id="adjust-${key}" min="-1" max="1" step="0.05" value="${adjust[key]}">
    </div>`;
  return `
    <div class="control-section">
      <label>Resampling</label>
      <select id="adjust-resampling">
        ${RESAMPLING_OPTIONS.map(
          ([value, label]) =>
            `<option value="${value}" ${resampling === value ? 'selected' : ''}>${label}</option>`
        ).join('')}
      </select>
    </div>
    ${slider('brightness', 'Brightness')}
    ${slider('contrast', 'Contrast')}
    ${slider('saturation', 'Saturation')}
  `;
}

/** Apply a stretch preset from a selector, warning when it doesn't apply */
async function applyPresetFromUi(
  manager: LayerManagerWithUI,
  preset: StretchPreset
): Promise<void> {
  const id = manager.selectedLayerId;
  if (!id) return;
  const applied = await manager.applyStretchPreset(id, preset);
  if (!applied) {
    showToast(`${STRETCH_PRESET_LABELS[preset]} is not available for this layer`, 'info', 3000);
    manager.updateDynamicControls();
  }
}

/**
 * Attach display adjustment listeners. Sliders apply while dragging: MapLibre
 * changes them on the GPU without reloading tiles.
 */
function attachDisplayAdjustListeners(manager: LayerManagerWithUI): void {
  for (const key of ['brightness', 'contrast', 'saturation'] as const) {
    const input = document.getElementById(`adjust-${key}`) as HTMLInputElement | null;
    input?.addEventListener('input', () => {
      const value = parseFloat(input.value);
      const display = input.previousElementSibling?.querySelector('.value-display');
      if (display) display.textContent = value.toFixed(2);
      if (manager.selectedLayerId) {
        manager.setLayerAdjust(manager.selectedLayerId, { [key]: value });
      }
    });
  }
  const resampling = document.getElementById('adjust-resampling') as HTMLSelectElement | null;
  resampling?.addEventListener('change', () => {
    if (manager.selectedLayerId) {
      manager.setLayerAdjust(manager.selectedLayerId, {
        resampling: toResamplingKernel(resampling.value),
      });
    }
  });
}

/**
 * Render cross-layer RGB controls
 */
function renderCrossLayerRgbControls(manager: LayerManagerWithUI, layer: RasterLayer): string {
  const layerOptions = (selectedId: string | undefined): string => {
    let opts = '<option value="">-- Select Layer --</option>';
    for (const [id, l] of manager.layers) {
      if (l.type !== 'raster' || (l as RasterLayer).isComposition) continue;
      const raster = l as RasterLayer;
      const name = l.displayName || l.path.split('/').pop()?.split('\\').pop() || 'Unknown';
      // Each channel takes the band its layer shows
      const band = layerBands(raster).length > 1 ? ` · ${bandLabel(raster, raster.band)}` : '';
      opts += `<option value="${id}" ${selectedId === id ? 'selected' : ''}>${escapeHtml(name + band)}</option>`;
    }
    return opts;
  };

  // Initialize crossLayerRgb settings if not present
  const crossConfig: CrossLayerRgbConfig = layer.crossLayerRgb || {
    rLayerId: '',
    rBand: 1,
    gLayerId: '',
    gBand: 1,
    bLayerId: '',
    bBand: 1,
  };

  const hasAllLayers = crossConfig.rLayerId && crossConfig.gLayerId && crossConfig.bLayerId;

  return `
    <div class="control-section">
      <p style="font-size: 11px; color: #888; margin-bottom: 8px;">Select layers for each RGB channel:</p>
      <div class="rgb-channel-group">
        <div class="rgb-row">
          <span class="rgb-label r">R</span>
          <select id="cross-r-layer">${layerOptions(crossConfig.rLayerId)}</select>
        </div>
      </div>
      <div class="rgb-channel-group">
        <div class="rgb-row">
          <span class="rgb-label g">G</span>
          <select id="cross-g-layer">${layerOptions(crossConfig.gLayerId)}</select>
        </div>
      </div>
      <div class="rgb-channel-group">
        <div class="rgb-row">
          <span class="rgb-label b">B</span>
          <select id="cross-b-layer">${layerOptions(crossConfig.bLayerId)}</select>
        </div>
      </div>
    </div>
    <button id="apply-cross-rgb" class="control-btn">Apply Cross-Layer RGB</button>
    ${!layer.isComposition && hasAllLayers ? '<button id="create-cross-rgb-layer" class="control-btn" style="margin-top: 8px;">Create Cross-Layer RGB Layer</button>' : ''}
  `;
}

/**
 * Render RGB band and stretch controls
 */
function renderRgbControls(layer: RasterLayerWithUI): string {
  const rgbBandOptions = (selected: number): string => bandOptionsHtml(layer, selected);

  const rStats = layer.band_stats[layer.rgbBands.r - 1] || { min: 0, max: 255 };
  const gStats = layer.band_stats[layer.rgbBands.g - 1] || { min: 0, max: 255 };
  const bStats = layer.band_stats[layer.rgbBands.b - 1] || { min: 0, max: 255 };
  const showStretch = layer.showRgbStretch || false;

  return `
    ${renderStretchPresetControl('rgb-stretch-preset', layer, [rStats, gStats, bStats])}
    <div class="control-section rgb-bands">
      <div class="rgb-channel-group">
        <div class="rgb-row">
          <span class="rgb-label r">R</span>
          <select id="rgb-r">${rgbBandOptions(layer.rgbBands.r)}</select>
        </div>
        <div class="rgb-stretch-controls ${showStretch ? '' : 'hidden'}">
          <div class="mini-control">
            <span class="mini-label">Min</span>
            <input type="range" id="rgb-r-min" min="${rStats.min}" max="${rStats.max}" value="${layer.rgbStretch.r.min}" step="0.1">
            <span class="mini-value">${layer.rgbStretch.r.min.toFixed(0)}</span>
          </div>
          <div class="mini-control">
            <span class="mini-label">Max</span>
            <input type="range" id="rgb-r-max" min="${rStats.min}" max="${rStats.max}" value="${layer.rgbStretch.r.max}" step="0.1">
            <span class="mini-value">${layer.rgbStretch.r.max.toFixed(0)}</span>
          </div>
        </div>
      </div>
      <div class="rgb-channel-group">
        <div class="rgb-row">
          <span class="rgb-label g">G</span>
          <select id="rgb-g">${rgbBandOptions(layer.rgbBands.g)}</select>
        </div>
        <div class="rgb-stretch-controls ${showStretch ? '' : 'hidden'}">
          <div class="mini-control">
            <span class="mini-label">Min</span>
            <input type="range" id="rgb-g-min" min="${gStats.min}" max="${gStats.max}" value="${layer.rgbStretch.g.min}" step="0.1">
            <span class="mini-value">${layer.rgbStretch.g.min.toFixed(0)}</span>
          </div>
          <div class="mini-control">
            <span class="mini-label">Max</span>
            <input type="range" id="rgb-g-max" min="${gStats.min}" max="${gStats.max}" value="${layer.rgbStretch.g.max}" step="0.1">
            <span class="mini-value">${layer.rgbStretch.g.max.toFixed(0)}</span>
          </div>
        </div>
      </div>
      <div class="rgb-channel-group">
        <div class="rgb-row">
          <span class="rgb-label b">B</span>
          <select id="rgb-b">${rgbBandOptions(layer.rgbBands.b)}</select>
        </div>
        <div class="rgb-stretch-controls ${showStretch ? '' : 'hidden'}">
          <div class="mini-control">
            <span class="mini-label">Min</span>
            <input type="range" id="rgb-b-min" min="${bStats.min}" max="${bStats.max}" value="${layer.rgbStretch.b.min}" step="0.1">
            <span class="mini-value">${layer.rgbStretch.b.min.toFixed(0)}</span>
          </div>
          <div class="mini-control">
            <span class="mini-label">Max</span>
            <input type="range" id="rgb-b-max" min="${bStats.min}" max="${bStats.max}" value="${layer.rgbStretch.b.max}" step="0.1">
            <span class="mini-value">${layer.rgbStretch.b.max.toFixed(0)}</span>
          </div>
        </div>
      </div>
    </div>
    <div class="stretch-toggle-row">
      <label class="stretch-toggle-label">
        <input type="checkbox" id="show-rgb-stretch" ${showStretch ? 'checked' : ''}>
        Show Stretch Controls
      </label>
    </div>
    <button id="auto-stretch-rgb" class="control-btn">Auto Stretch All</button>
    <button id="white-balance-rgb" class="control-btn" title="Grey world: equalize channel means by moving each white point">White Balance</button>
    <button id="show-image-stats" class="control-btn" title="Per-column and per-line statistics (reads the full band)">Image Statistics</button>
    ${!layer.isComposition ? '<button id="create-rgb-layer" class="control-btn" style="margin-top: 8px;">Create RGB Layer</button>' : ''}
  `;
}

/**
 * Attach raster control event listeners
 */
function attachRasterEventListeners(manager: LayerManagerWithUI, layer: RasterLayerWithUI): void {
  const displayModeSelect = document.getElementById('display-mode') as HTMLSelectElement | null;
  if (displayModeSelect) {
    displayModeSelect.addEventListener('change', e => {
      const target = e.target as HTMLSelectElement;
      if (manager.selectedLayerId) {
        manager.setLayerDisplayMode(manager.selectedLayerId, target.value);
      }
    });
  }

  if (layer.displayMode === 'grayscale') {
    attachGrayscaleListeners(manager, layer);
  } else if (layer.displayMode === 'crossLayerRgb') {
    attachCrossLayerRgbListeners(manager, layer);
  } else {
    attachRgbListeners(manager, layer);
  }
}

/**
 * Attach grayscale control listeners
 */
/** Wire the band math selector; Apply compiles, samples the range and redraws */
function attachBandMathListeners(manager: LayerManagerWithUI): void {
  const templateSelect = document.getElementById('band-math-template') as HTMLSelectElement | null;
  if (!templateSelect) return;
  const ab = document.getElementById('band-math-ab');
  const aSelect = document.getElementById('band-math-a') as HTMLSelectElement | null;
  const bSelect = document.getElementById('band-math-b') as HTMLSelectElement | null;
  const exprInput = document.getElementById('band-math-expr') as HTMLInputElement | null;
  const help = document.querySelector('.band-math-help') as HTMLElement | null;
  const applyBtn = document.getElementById('band-math-apply') as HTMLButtonElement | null;
  const newLayerBtn = document.getElementById('band-math-new-layer') as HTMLButtonElement | null;
  const actions = document.querySelector('.band-math-actions') as HTMLElement | null;
  if (!aSelect || !bSelect || !exprInput || !applyBtn) return;

  const template = () => templateSelect.value as BandMathTemplate | 'custom' | 'off';
  const syncExpression = () => {
    const t = template();
    if (t !== 'off' && t !== 'custom') {
      exprInput.value = BAND_MATH_TEMPLATES[t].build(Number(aSelect.value), Number(bSelect.value));
    }
  };
  const apply = async () => {
    const id = manager.selectedLayerId;
    const t = template();
    if (!id) return;
    if (t === 'off') {
      await manager.setLayerBandMath(id, null);
      return;
    }
    applyBtn.disabled = true;
    try {
      await manager.setLayerBandMath(id, {
        expression: exprInput.value.trim(),
        template: t,
        a: Number(aSelect.value),
        b: Number(bSelect.value),
      });
    } catch (error) {
      showToast(error instanceof Error ? error.message : String(error), 'error', 4000);
    } finally {
      applyBtn.disabled = false;
    }
  };

  templateSelect.addEventListener('change', () => {
    const t = template();
    if (ab) ab.hidden = t === 'off' || t === 'custom';
    exprInput.hidden = t === 'off';
    exprInput.readOnly = t !== 'custom';
    if (help) help.hidden = t !== 'custom';
    if (actions) actions.hidden = t === 'off';
    syncExpression();
    if (t === 'off') void apply();
    else if (t !== 'custom') void apply();
    else exprInput.focus();
  });
  for (const select of [aSelect, bSelect]) {
    select.addEventListener('change', () => {
      syncExpression();
      void apply();
    });
  }
  applyBtn.addEventListener('click', () => void apply());
  newLayerBtn?.addEventListener('click', async () => {
    const id = manager.selectedLayerId;
    const t = template();
    if (!id || t === 'off') return;
    newLayerBtn.disabled = true;
    try {
      await manager.createBandMathLayer(id, {
        expression: exprInput.value.trim(),
        template: t,
        a: Number(aSelect.value),
        b: Number(bSelect.value),
      });
    } catch (error) {
      showToast(error instanceof Error ? error.message : String(error), 'error', 4000);
    } finally {
      newLayerBtn.disabled = false;
    }
  });
  exprInput.addEventListener('keydown', e => {
    if (e.key === 'Enter') void apply();
  });
}

function attachGrayscaleListeners(manager: LayerManagerWithUI, layer: RasterLayer): void {
  attachBandMathListeners(manager);
  const bandSelect = document.getElementById('band-select') as HTMLSelectElement | null;
  if (bandSelect) {
    bandSelect.addEventListener('change', e => {
      const target = e.target as HTMLSelectElement;
      if (manager.selectedLayerId) {
        manager.setLayerBand(manager.selectedLayerId, parseInt(target.value, 10));
      }
    });
  }

  const colormapSelect = document.getElementById('colormap-select') as HTMLSelectElement | null;
  colormapSelect?.addEventListener('change', () => {
    const name = colormapSelect.value;
    if (!manager.selectedLayerId || !isColormapName(name)) return;
    const preview = document.getElementById('colormap-preview');
    if (preview) preview.style.background = colormapGradient(name);
    manager.setLayerColormap(manager.selectedLayerId, name);
  });

  const presetSelect = document.getElementById('stretch-preset') as HTMLSelectElement | null;
  presetSelect?.addEventListener('change', () => {
    void applyPresetFromUi(manager, presetSelect.value as StretchPreset);
  });

  const equalizeBox = document.getElementById('stretch-equalize') as HTMLInputElement | null;
  equalizeBox?.addEventListener('change', () => {
    if (manager.selectedLayerId) {
      void manager.setLayerEqualize(manager.selectedLayerId, equalizeBox.checked);
    }
  });

  document.getElementById('show-image-stats')?.addEventListener('click', () => {
    if (manager.selectedLayerId) {
      void manager.showImageStatistics(manager.selectedLayerId, layer.band);
    }
  });

  const minSlider = document.getElementById('stretch-min') as HTMLInputElement | null;
  const maxSlider = document.getElementById('stretch-max') as HTMLInputElement | null;
  const gammaSlider = document.getElementById('stretch-gamma') as HTMLInputElement | null;

  if (minSlider) {
    minSlider.addEventListener('input', e => {
      const target = e.target as HTMLInputElement;
      const label = target.previousElementSibling as HTMLElement;
      const valueDisplay = label?.querySelector('.value-display');
      if (valueDisplay) {
        valueDisplay.textContent = parseFloat(target.value).toFixed(
          Number(target.dataset.digits ?? 1)
        );
      }
    });
    minSlider.addEventListener('change', e => {
      const target = e.target as HTMLInputElement;
      if (manager.selectedLayerId) {
        manager.setLayerStretch(
          manager.selectedLayerId,
          parseFloat(target.value),
          layer.stretch.max,
          layer.stretch.gamma
        );
      }
    });
  }

  if (maxSlider) {
    maxSlider.addEventListener('input', e => {
      const target = e.target as HTMLInputElement;
      const label = target.previousElementSibling as HTMLElement;
      const valueDisplay = label?.querySelector('.value-display');
      if (valueDisplay) {
        valueDisplay.textContent = parseFloat(target.value).toFixed(
          Number(target.dataset.digits ?? 1)
        );
      }
    });
    maxSlider.addEventListener('change', e => {
      const target = e.target as HTMLInputElement;
      if (manager.selectedLayerId) {
        manager.setLayerStretch(
          manager.selectedLayerId,
          layer.stretch.min,
          parseFloat(target.value),
          layer.stretch.gamma
        );
      }
    });
  }

  if (gammaSlider) {
    gammaSlider.addEventListener('input', e => {
      const target = e.target as HTMLInputElement;
      const label = target.previousElementSibling as HTMLElement;
      const valueDisplay = label?.querySelector('.value-display');
      if (valueDisplay) valueDisplay.textContent = parseFloat(target.value).toFixed(2);
    });
    gammaSlider.addEventListener('change', e => {
      const target = e.target as HTMLInputElement;
      if (manager.selectedLayerId) {
        manager.setLayerStretch(
          manager.selectedLayerId,
          layer.stretch.min,
          layer.stretch.max,
          parseFloat(target.value)
        );
      }
    });
  }

  const autoStretchBtn = document.getElementById('auto-stretch');
  if (autoStretchBtn) {
    // Re-apply the selected preset (the default one after manual edits); band
    // math re-samples the expression's range
    autoStretchBtn.addEventListener('click', () => {
      const id = manager.selectedLayerId;
      if (id && layer.bandMath) {
        const { range: _range, ...settings } = layer.bandMath;
        manager.setLayerBandMath(id, settings).catch((error: unknown) => {
          showToast(error instanceof Error ? error.message : String(error), 'error', 4000);
        });
        return;
      }
      const preset = layer.stretchPreset;
      void applyPresetFromUi(
        manager,
        preset && preset !== 'custom' ? preset : DEFAULT_STRETCH_PRESET
      );
    });
  }

  const showHistogramBtn = document.getElementById('show-histogram');
  if (showHistogramBtn) {
    showHistogramBtn.addEventListener('click', () => {
      if (manager.selectedLayerId) {
        manager.showHistogram(manager.selectedLayerId, layer.band);
      }
    });
  }
}

/**
 * Attach cross-layer RGB control listeners
 */
function attachCrossLayerRgbListeners(manager: LayerManagerWithUI, layer: RasterLayer): void {
  const applyBtn = document.getElementById('apply-cross-rgb');
  if (applyBtn) {
    applyBtn.addEventListener('click', () => {
      const rSelect = document.getElementById('cross-r-layer') as HTMLSelectElement | null;
      const gSelect = document.getElementById('cross-g-layer') as HTMLSelectElement | null;
      const bSelect = document.getElementById('cross-b-layer') as HTMLSelectElement | null;

      const rLayerId = rSelect?.value;
      const gLayerId = gSelect?.value;
      const bLayerId = bSelect?.value;

      if (rLayerId && gLayerId && bLayerId) {
        // Each channel takes the band its layer shows (a sensor layer's current band)
        const bandOf = (id: string) =>
          (manager.layers.get(id) as RasterLayer | undefined)?.band ?? 1;
        layer.crossLayerRgb = {
          rLayerId,
          rBand: bandOf(rLayerId),
          gLayerId,
          gBand: bandOf(gLayerId),
          bLayerId,
          bBand: bandOf(bLayerId),
        };
        if (manager.selectedLayerId) {
          manager.refreshLayerTiles(manager.selectedLayerId);
          manager.updateDynamicControls();
        }
      } else {
        alert('Please select a layer for each RGB channel');
      }
    });
  }

  const createCrossRgbLayerBtn = document.getElementById('create-cross-rgb-layer');
  if (createCrossRgbLayerBtn) {
    createCrossRgbLayerBtn.addEventListener('click', () => {
      if (manager.selectedLayerId) {
        manager.createCrossLayerRgbCompositionLayer(manager.selectedLayerId);
      }
    });
  }
}

/**
 * Attach RGB control listeners
 */
function attachRgbListeners(manager: LayerManagerWithUI, layer: RasterLayerWithUI): void {
  const rgbR = document.getElementById('rgb-r') as HTMLSelectElement | null;
  const rgbG = document.getElementById('rgb-g') as HTMLSelectElement | null;
  const rgbB = document.getElementById('rgb-b') as HTMLSelectElement | null;

  if (rgbR && rgbG && rgbB) {
    const updateRgbBands = (): void => {
      if (manager.selectedLayerId) {
        manager.setRgbBands(
          manager.selectedLayerId,
          parseInt(rgbR.value, 10),
          parseInt(rgbG.value, 10),
          parseInt(rgbB.value, 10)
        );
      }
    };
    rgbR.addEventListener('change', updateRgbBands);
    rgbG.addEventListener('change', updateRgbBands);
    rgbB.addEventListener('change', updateRgbBands);
  }

  // Per-channel stretch sliders
  const channels: Array<'r' | 'g' | 'b'> = ['r', 'g', 'b'];
  channels.forEach(ch => {
    const minSlider = document.getElementById(`rgb-${ch}-min`) as HTMLInputElement | null;
    const maxSlider = document.getElementById(`rgb-${ch}-max`) as HTMLInputElement | null;

    if (minSlider) {
      minSlider.addEventListener('input', e => {
        const target = e.target as HTMLInputElement;
        const valueSpan = target.nextElementSibling;
        if (valueSpan) valueSpan.textContent = parseFloat(target.value).toFixed(0);
      });
      minSlider.addEventListener('change', e => {
        const target = e.target as HTMLInputElement;
        if (manager.selectedLayerId) {
          manager.setRgbStretch(
            manager.selectedLayerId,
            ch,
            parseFloat(target.value),
            layer.rgbStretch[ch].max,
            layer.rgbStretch[ch].gamma
          );
        }
      });
    }

    if (maxSlider) {
      maxSlider.addEventListener('input', e => {
        const target = e.target as HTMLInputElement;
        const valueSpan = target.nextElementSibling;
        if (valueSpan) valueSpan.textContent = parseFloat(target.value).toFixed(0);
      });
      maxSlider.addEventListener('change', e => {
        const target = e.target as HTMLInputElement;
        if (manager.selectedLayerId) {
          manager.setRgbStretch(
            manager.selectedLayerId,
            ch,
            layer.rgbStretch[ch].min,
            parseFloat(target.value),
            layer.rgbStretch[ch].gamma
          );
        }
      });
    }
  });

  const autoStretchRgbBtn = document.getElementById('auto-stretch-rgb');
  if (autoStretchRgbBtn) {
    autoStretchRgbBtn.addEventListener('click', () => {
      const preset = layer.stretchPreset;
      void applyPresetFromUi(
        manager,
        preset && preset !== 'custom' ? preset : DEFAULT_STRETCH_PRESET
      );
    });
  }

  document.getElementById('white-balance-rgb')?.addEventListener('click', () => {
    const id = manager.selectedLayerId;
    if (!id) return;
    void manager.applyWhiteBalance(id).then(applied => {
      if (!applied) {
        showToast('White balance needs channel means above their black points', 'info', 3000);
      }
    });
  });

  const rgbPresetSelect = document.getElementById('rgb-stretch-preset') as HTMLSelectElement | null;
  rgbPresetSelect?.addEventListener('change', () => {
    void applyPresetFromUi(manager, rgbPresetSelect.value as StretchPreset);
  });

  const rgbStatsBtn = document.getElementById('show-image-stats');
  if (rgbStatsBtn) {
    rgbStatsBtn.addEventListener('click', () => {
      if (manager.selectedLayerId) {
        void manager.showImageStatistics(manager.selectedLayerId, layer.rgbBands.r);
      }
    });
  }

  const showStretchCheckbox = document.getElementById(
    'show-rgb-stretch'
  ) as HTMLInputElement | null;
  if (showStretchCheckbox) {
    showStretchCheckbox.addEventListener('change', e => {
      const target = e.target as HTMLInputElement;
      layer.showRgbStretch = target.checked;
      const stretchControls = document.querySelectorAll('.rgb-stretch-controls');
      stretchControls.forEach(ctrl => {
        ctrl.classList.toggle('hidden', !target.checked);
      });
    });
  }

  const createRgbLayerBtn = document.getElementById('create-rgb-layer');
  if (createRgbLayerBtn) {
    createRgbLayerBtn.addEventListener('click', () => {
      if (manager.selectedLayerId) {
        manager.createRgbCompositionLayer(manager.selectedLayerId);
      }
    });
  }
}

// ==================== Drag and Drop Handlers ====================

/**
 * Handle drag start for layer reordering
 */
function handleDragStart(manager: LayerManagerWithUI, e: DragEvent, item: HTMLElement): void {
  // Prevent drag when starting from interactive elements
  const target = e.target as HTMLElement;
  if (
    target.tagName === 'INPUT' ||
    target.tagName === 'SELECT' ||
    target.tagName === 'BUTTON' ||
    target.closest('input, select, button')
  ) {
    e.preventDefault();
    return;
  }

  e.stopPropagation();
  manager.draggedItem = item;
  item.classList.add('dragging');
  if (e.dataTransfer) {
    e.dataTransfer.effectAllowed = 'move';
    // Required for drop to work in WebKit browsers (including Tauri)
    e.dataTransfer.setData('text/plain', item.dataset.layerId || '');
  }
}

/**
 * Handle drag over for layer reordering
 */
function handleDragOver(manager: LayerManagerWithUI, e: DragEvent, item: HTMLElement): void {
  e.preventDefault();
  e.stopPropagation();
  if (e.dataTransfer) {
    e.dataTransfer.dropEffect = 'move';
  }

  if (item !== manager.draggedItem) {
    const rect = item.getBoundingClientRect();
    const midY = rect.top + rect.height / 2;
    if (e.clientY < midY) {
      item.classList.add('drag-over-top');
      item.classList.remove('drag-over-bottom');
    } else {
      item.classList.add('drag-over-bottom');
      item.classList.remove('drag-over-top');
    }
  }
}

/**
 * Handle drop for layer reordering
 */
function handleDrop(manager: LayerManagerWithUI, e: DragEvent, item: HTMLElement): void {
  e.preventDefault();
  e.stopPropagation();
  if (!manager.draggedItem || item === manager.draggedItem) return;

  const fromIndex = parseInt(manager.draggedItem.dataset.index || '0', 10);
  let toIndex = parseInt(item.dataset.index || '0', 10);

  const rect = item.getBoundingClientRect();
  const midY = rect.top + rect.height / 2;
  if (e.clientY > midY && toIndex > fromIndex) {
    // No adjustment needed
  } else if (e.clientY < midY && toIndex < fromIndex) {
    // No adjustment needed
  } else if (e.clientY > midY) {
    toIndex = Math.max(0, toIndex - 1);
  } else {
    toIndex = Math.min(manager.layerOrder.length - 1, toIndex + 1);
  }

  manager.reorderLayers(fromIndex, toIndex);
  item.classList.remove('drag-over-top', 'drag-over-bottom');
}

/**
 * Handle drag end for layer reordering
 */
function handleDragEnd(manager: LayerManagerWithUI): void {
  if (manager.draggedItem) {
    manager.draggedItem.classList.remove('dragging');
    manager.draggedItem = null;
  }
  document.querySelectorAll('.layer-item').forEach(item => {
    item.classList.remove('drag-over-top', 'drag-over-bottom');
  });
}

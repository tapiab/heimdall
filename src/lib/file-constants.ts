/** Supported vector file extensions */
export const VECTOR_EXTENSIONS = [
  'shp',
  'geojson',
  'json',
  'gpkg',
  'kml',
  'kmz',
  'gml',
  'gpx',
  'fgb',
  'tab',
  'mif',
];

/** Raster file extensions terrio reads */
export const RASTER_EXTENSIONS = [
  'tif',
  'tiff',
  'geotiff',
  'img',
  'vrt',
  'dt0',
  'dt1',
  'dt2',
  'hgt',
  'ers',
  'jp2',
  'j2k',
  'png',
  'jpg',
  'jpeg',
  'webp',
  'hdr',
  'bil',
  'flt',
  'bsq',
  'bip',
  'grd',
  'asc',
  'nc',
  'h5',
];

/** All supported geospatial file extensions */
export const ALL_EXTENSIONS = [...RASTER_EXTENSIONS, ...VECTOR_EXTENSIONS];

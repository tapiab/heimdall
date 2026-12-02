use crate::geo::tile_extractor::lonlat_bbox;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use terrio::crs::SpatialRef;
use terrio::{GeoJsonOptions, VectorWriteOptions};

#[derive(Clone, Serialize, Deserialize)]
pub struct VectorMetadata {
    pub id: String,
    pub path: String,
    pub name: String,
    pub feature_count: usize,
    pub geometry_type: String,
    pub bounds: [f64; 4], // [minx, miny, maxx, maxy] in EPSG:4326
    pub fields: Vec<FieldInfo>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FieldInfo {
    pub name: String,
    pub field_type: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct VectorLayerData {
    pub metadata: VectorMetadata,
    pub geojson: Value,
}

/// Open a vector file and return its first layer as GeoJSON (EPSG:4326).
#[tauri::command]
pub async fn open_vector(path: String) -> Result<VectorLayerData, String> {
    tokio::task::spawn_blocking(move || read_vector(path))
        .await
        .map_err(|e| e.to_string())?
}

fn read_vector(path: String) -> Result<VectorLayerData, String> {
    let dataset = terrio::open_vector(&path, &Default::default())
        .map_err(|e| format!("Failed to open vector: {}", e))?;
    let layer = dataset
        .layers
        .into_iter()
        .next()
        .ok_or("Failed to get layer: the file has no layers")?;

    let fields = layer
        .schema
        .fields()
        .iter()
        .map(|f| FieldInfo {
            name: f.name.clone(),
            field_type: format!("{:?}", f.field_type),
        })
        .collect();

    let bounds = match terrio::vector::layer_extent(&layer) {
        Some((min_x, min_y, max_x, max_y)) => {
            let corners = [
                (min_x, min_y),
                (max_x, min_y),
                (min_x, max_y),
                (max_x, max_y),
            ];
            lonlat_bbox(&SpatialRef::from_layer(&layer), &corners)?
        }
        None => [0.0; 4],
    };

    // RFC 7946 GeoJSON is in WGS84 lon/lat, so the writer reprojects the layer.
    let options = VectorWriteOptions {
        geojson: GeoJsonOptions {
            rfc7946: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let bytes =
        terrio::memory::write_vector_bytes(std::slice::from_ref(&layer), "layer.geojson", &options)
            .map_err(|e| format!("Failed to convert to GeoJSON: {}", e))?;
    let geojson: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid GeoJSON: {}", e))?;

    let metadata = VectorMetadata {
        id: uuid::Uuid::new_v4().to_string(),
        path,
        name: layer.name.clone(),
        feature_count: layer.features.len(),
        geometry_type: terrio::vector::geometry_type_name(&layer),
        bounds,
        fields,
    };
    Ok(VectorLayerData { metadata, geojson })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_geojson_roundtrip_in_wgs84() {
        let dir = std::env::temp_dir().join("heimdall-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("points-{}.geojson", std::process::id()));
        std::fs::write(
            &path,
            r#"{"type":"FeatureCollection","features":[
              {"type":"Feature","properties":{"name":"a","n":1},"geometry":{"type":"Point","coordinates":[10,45]}},
              {"type":"Feature","properties":{"name":"b","n":2},"geometry":{"type":"Point","coordinates":[11,46]}}]}"#,
        )
        .unwrap();
        let data = read_vector(path.to_string_lossy().into_owned()).unwrap();
        assert_eq!(data.metadata.feature_count, 2);
        assert_eq!(data.metadata.bounds, [10.0, 45.0, 11.0, 46.0]);
        assert!(data.metadata.fields.iter().any(|f| f.name == "name"));
        let features = data.geojson["features"].as_array().unwrap();
        assert_eq!(features.len(), 2);
        assert_eq!(features[1]["properties"]["name"], "b");
        assert_eq!(features[0]["geometry"]["coordinates"][0], 10.0);
    }
}

//! Georeferencing commands for manual GCP-based image georeferencing
//!
//! Supports polynomial transformations (1st, 2nd, 3rd order) and thin plate spline (TPS).

#![allow(clippy::too_many_arguments)]

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use terrio::crs::SpatialRef;
use terrio::ops::gcp::GcpMethod;
use terrio::ops::warp::{warp_to_path, WarpOptions};
use terrio::ops::Resampling;
use terrio::{Gcp, RasterWriteOptions};

/// Ground Control Point data from frontend
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GCPData {
    pub pixel_x: f64,
    pub pixel_y: f64,
    pub geo_x: f64,
    pub geo_y: f64,
}

/// Result of transformation calculation
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransformResult {
    pub success: bool,
    pub rms_error: Option<f64>,
    pub residuals: Option<Vec<f64>>,
    pub forward_transform: Option<Vec<f64>>, // Coefficients for pixel -> geo
    pub error: Option<String>,
}

/// Result of applying georeferencing
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GeoreferenceResult {
    pub success: bool,
    pub output_path: Option<String>,
    pub error: Option<String>,
}

/// Progress event payload
#[derive(Clone, Debug, Serialize)]
pub struct GeoreferenceProgress {
    pub stage: String,
    pub progress: f32, // 0.0 to 1.0
    pub message: String,
}

/// Helper to emit progress events
fn emit_progress(app: &AppHandle, stage: &str, progress: f32, message: &str) {
    let _ = app.emit(
        "georef-progress",
        GeoreferenceProgress {
            stage: stage.to_string(),
            progress,
            message: message.to_string(),
        },
    );
}

/// Minimum GCPs required for each transformation type
fn min_gcps_for_transform(transform_type: &str) -> usize {
    match transform_type {
        "polynomial1" => 3,
        "polynomial2" => 6,
        "polynomial3" => 10,
        "tps" => 3,
        _ => 3,
    }
}

/// Solve affine transformation (polynomial order 1) using least squares
/// Returns coefficients [a0, a1, a2, b0, b1, b2] where:
///   geo_x = a0 + a1*pixel_x + a2*pixel_y
///   geo_y = b0 + b1*pixel_x + b2*pixel_y
fn solve_affine(gcps: &[GCPData]) -> Result<Vec<f64>, String> {
    let n = gcps.len();
    if n < 3 {
        return Err("Minimum 3 GCPs required for affine transformation".to_string());
    }

    // Build design matrix A and observation vectors
    // A = [1, x1, y1]
    //     [1, x2, y2]
    //     ...
    // We solve: A * coeffs = observations using normal equations
    // (A^T * A) * coeffs = A^T * observations

    // For 3 GCPs, we have exact solution. For more, least squares.
    let mut ata = [[0.0f64; 3]; 3]; // A^T * A
    let mut atb_x = [0.0f64; 3]; // A^T * geo_x
    let mut atb_y = [0.0f64; 3]; // A^T * geo_y

    for gcp in gcps {
        let row = [1.0, gcp.pixel_x, gcp.pixel_y];

        // A^T * A
        for i in 0..3 {
            for j in 0..3 {
                ata[i][j] += row[i] * row[j];
            }
        }

        // A^T * b
        for i in 0..3 {
            atb_x[i] += row[i] * gcp.geo_x;
            atb_y[i] += row[i] * gcp.geo_y;
        }
    }

    // Solve using Gaussian elimination (3x3 system)
    let coeffs_x = solve_3x3(&ata, &atb_x)?;
    let coeffs_y = solve_3x3(&ata, &atb_y)?;

    Ok(vec![
        coeffs_x[0],
        coeffs_x[1],
        coeffs_x[2],
        coeffs_y[0],
        coeffs_y[1],
        coeffs_y[2],
    ])
}

/// Solve 3x3 linear system using Gaussian elimination with partial pivoting
fn solve_3x3(a: &[[f64; 3]; 3], b: &[f64; 3]) -> Result<[f64; 3], String> {
    let mut aug = [[0.0f64; 4]; 3];

    // Create augmented matrix
    for i in 0..3 {
        for j in 0..3 {
            aug[i][j] = a[i][j];
        }
        aug[i][3] = b[i];
    }

    // Forward elimination with partial pivoting
    for col in 0..3 {
        // Find pivot
        let mut max_row = col;
        for row in (col + 1)..3 {
            if aug[row][col].abs() > aug[max_row][col].abs() {
                max_row = row;
            }
        }

        // Swap rows
        if max_row != col {
            aug.swap(col, max_row);
        }

        // Check for singular matrix
        if aug[col][col].abs() < 1e-12 {
            return Err("Singular matrix - GCPs may be collinear".to_string());
        }

        // Eliminate
        for row in (col + 1)..3 {
            let factor = aug[row][col] / aug[col][col];
            #[allow(clippy::needless_range_loop)]
            for j in col..4 {
                aug[row][j] -= factor * aug[col][j];
            }
        }
    }

    // Back substitution
    let mut result = [0.0f64; 3];
    for i in (0..3).rev() {
        result[i] = aug[i][3];
        for j in (i + 1)..3 {
            result[i] -= aug[i][j] * result[j];
        }
        result[i] /= aug[i][i];
    }

    Ok(result)
}

/// Solve polynomial order 2 transformation
/// geo_x = a0 + a1*x + a2*y + a3*x^2 + a4*x*y + a5*y^2
/// geo_y = b0 + b1*x + b2*y + b3*x^2 + b4*x*y + b5*y^2
/// Requires 6+ GCPs
fn solve_polynomial2(gcps: &[GCPData]) -> Result<Vec<f64>, String> {
    let n = gcps.len();
    if n < 6 {
        return Err("Minimum 6 GCPs required for 2nd order polynomial".to_string());
    }

    // 6 coefficients per equation
    let num_coeffs = 6;
    let mut ata = vec![vec![0.0f64; num_coeffs]; num_coeffs];
    let mut atb_x = vec![0.0f64; num_coeffs];
    let mut atb_y = vec![0.0f64; num_coeffs];

    for gcp in gcps {
        let x = gcp.pixel_x;
        let y = gcp.pixel_y;
        let row = [1.0, x, y, x * x, x * y, y * y];

        for i in 0..num_coeffs {
            for j in 0..num_coeffs {
                ata[i][j] += row[i] * row[j];
            }
            atb_x[i] += row[i] * gcp.geo_x;
            atb_y[i] += row[i] * gcp.geo_y;
        }
    }

    let coeffs_x = solve_nxn(&ata, &atb_x)?;
    let coeffs_y = solve_nxn(&ata, &atb_y)?;

    let mut result = coeffs_x;
    result.extend(coeffs_y);
    Ok(result)
}

/// Solve polynomial order 3 transformation
/// Requires 10+ GCPs (10 coefficients per equation)
fn solve_polynomial3(gcps: &[GCPData]) -> Result<Vec<f64>, String> {
    let n = gcps.len();
    if n < 10 {
        return Err("Minimum 10 GCPs required for 3rd order polynomial".to_string());
    }

    // 10 coefficients: 1, x, y, x^2, xy, y^2, x^3, x^2y, xy^2, y^3
    let num_coeffs = 10;
    let mut ata = vec![vec![0.0f64; num_coeffs]; num_coeffs];
    let mut atb_x = vec![0.0f64; num_coeffs];
    let mut atb_y = vec![0.0f64; num_coeffs];

    for gcp in gcps {
        let x = gcp.pixel_x;
        let y = gcp.pixel_y;
        let row = [
            1.0,
            x,
            y,
            x * x,
            x * y,
            y * y,
            x * x * x,
            x * x * y,
            x * y * y,
            y * y * y,
        ];

        for i in 0..num_coeffs {
            for j in 0..num_coeffs {
                ata[i][j] += row[i] * row[j];
            }
            atb_x[i] += row[i] * gcp.geo_x;
            atb_y[i] += row[i] * gcp.geo_y;
        }
    }

    let coeffs_x = solve_nxn(&ata, &atb_x)?;
    let coeffs_y = solve_nxn(&ata, &atb_y)?;

    let mut result = coeffs_x;
    result.extend(coeffs_y);
    Ok(result)
}

/// Solve NxN linear system using Gaussian elimination with partial pivoting
fn solve_nxn(a: &[Vec<f64>], b: &[f64]) -> Result<Vec<f64>, String> {
    let n = a.len();

    // Create augmented matrix
    let mut aug: Vec<Vec<f64>> = a
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let mut new_row = row.clone();
            new_row.push(b[i]);
            new_row
        })
        .collect();

    // Forward elimination with partial pivoting
    for col in 0..n {
        // Find pivot
        let mut max_row = col;
        for row in (col + 1)..n {
            if aug[row][col].abs() > aug[max_row][col].abs() {
                max_row = row;
            }
        }

        // Swap rows
        if max_row != col {
            aug.swap(col, max_row);
        }

        // Check for singular matrix
        if aug[col][col].abs() < 1e-12 {
            return Err("Singular matrix - GCPs may have poor distribution".to_string());
        }

        // Eliminate
        for row in (col + 1)..n {
            let factor = aug[row][col] / aug[col][col];
            #[allow(clippy::needless_range_loop)]
            for j in col..=n {
                aug[row][j] -= factor * aug[col][j];
            }
        }
    }

    // Back substitution
    let mut result = vec![0.0f64; n];
    for i in (0..n).rev() {
        result[i] = aug[i][n];
        for j in (i + 1)..n {
            result[i] -= aug[i][j] * result[j];
        }
        result[i] /= aug[i][i];
    }

    Ok(result)
}

/// Apply polynomial transformation to get predicted geo coordinates
fn apply_polynomial(coeffs: &[f64], pixel_x: f64, pixel_y: f64, order: u8) -> (f64, f64) {
    match order {
        1 => {
            // Affine: a0 + a1*x + a2*y
            let geo_x = coeffs[0] + coeffs[1] * pixel_x + coeffs[2] * pixel_y;
            let geo_y = coeffs[3] + coeffs[4] * pixel_x + coeffs[5] * pixel_y;
            (geo_x, geo_y)
        }
        2 => {
            // 2nd order polynomial
            let x = pixel_x;
            let y = pixel_y;
            let geo_x = coeffs[0]
                + coeffs[1] * x
                + coeffs[2] * y
                + coeffs[3] * x * x
                + coeffs[4] * x * y
                + coeffs[5] * y * y;
            let geo_y = coeffs[6]
                + coeffs[7] * x
                + coeffs[8] * y
                + coeffs[9] * x * x
                + coeffs[10] * x * y
                + coeffs[11] * y * y;
            (geo_x, geo_y)
        }
        3 => {
            // 3rd order polynomial
            let x = pixel_x;
            let y = pixel_y;
            let geo_x = coeffs[0]
                + coeffs[1] * x
                + coeffs[2] * y
                + coeffs[3] * x * x
                + coeffs[4] * x * y
                + coeffs[5] * y * y
                + coeffs[6] * x * x * x
                + coeffs[7] * x * x * y
                + coeffs[8] * x * y * y
                + coeffs[9] * y * y * y;
            let geo_y = coeffs[10]
                + coeffs[11] * x
                + coeffs[12] * y
                + coeffs[13] * x * x
                + coeffs[14] * x * y
                + coeffs[15] * y * y
                + coeffs[16] * x * x * x
                + coeffs[17] * x * x * y
                + coeffs[18] * x * y * y
                + coeffs[19] * y * y * y;
            (geo_x, geo_y)
        }
        _ => (0.0, 0.0),
    }
}

/// Calculate RMS error and per-GCP residuals
fn calculate_residuals(gcps: &[GCPData], coeffs: &[f64], order: u8) -> (f64, Vec<f64>) {
    let mut residuals = Vec::with_capacity(gcps.len());
    let mut sum_sq = 0.0;

    for gcp in gcps {
        let (pred_x, pred_y) = apply_polynomial(coeffs, gcp.pixel_x, gcp.pixel_y, order);
        let dx = pred_x - gcp.geo_x;
        let dy = pred_y - gcp.geo_y;
        let residual = (dx * dx + dy * dy).sqrt();
        residuals.push(residual);
        sum_sq += dx * dx + dy * dy;
    }

    let rms = (sum_sq / gcps.len() as f64).sqrt();
    (rms, residuals)
}

/// Thin Plate Spline transformation
/// Uses radial basis function: r^2 * ln(r)
struct ThinPlateSpline {
    gcps: Vec<GCPData>,
    weights_x: Vec<f64>,
    weights_y: Vec<f64>,
    affine_x: [f64; 3], // [a0, a1, a2] for x
    affine_y: [f64; 3], // [a0, a1, a2] for y
}

impl ThinPlateSpline {
    fn new(gcps: &[GCPData]) -> Result<Self, String> {
        let n = gcps.len();
        if n < 3 {
            return Err("Minimum 3 GCPs required for TPS".to_string());
        }

        // Build the TPS system matrix
        // [K  P] [w]   [v]
        // [P' 0] [a] = [0]
        //
        // K is n x n matrix of radial basis values
        // P is n x 3 matrix [1, x, y]
        // w is weights vector (n)
        // a is affine coefficients (3)
        // v is target values (n)

        let size = n + 3;
        let mut matrix = vec![vec![0.0f64; size]; size];

        // Fill K (radial basis)
        for i in 0..n {
            for j in 0..n {
                if i == j {
                    matrix[i][j] = 0.0;
                } else {
                    let r = Self::distance(&gcps[i], &gcps[j]);
                    matrix[i][j] = Self::basis(r);
                }
            }
        }

        // Fill P and P'
        for i in 0..n {
            matrix[i][n] = 1.0;
            matrix[i][n + 1] = gcps[i].pixel_x;
            matrix[i][n + 2] = gcps[i].pixel_y;
            matrix[n][i] = 1.0;
            matrix[n + 1][i] = gcps[i].pixel_x;
            matrix[n + 2][i] = gcps[i].pixel_y;
        }

        // Solve for X coordinates
        let mut b_x = vec![0.0f64; size];
        for i in 0..n {
            b_x[i] = gcps[i].geo_x;
        }
        let solution_x = solve_nxn(&matrix, &b_x)?;

        // Solve for Y coordinates
        let mut b_y = vec![0.0f64; size];
        for i in 0..n {
            b_y[i] = gcps[i].geo_y;
        }
        let solution_y = solve_nxn(&matrix, &b_y)?;

        Ok(ThinPlateSpline {
            gcps: gcps.to_vec(),
            weights_x: solution_x[..n].to_vec(),
            weights_y: solution_y[..n].to_vec(),
            affine_x: [solution_x[n], solution_x[n + 1], solution_x[n + 2]],
            affine_y: [solution_y[n], solution_y[n + 1], solution_y[n + 2]],
        })
    }

    fn distance(a: &GCPData, b: &GCPData) -> f64 {
        let dx = a.pixel_x - b.pixel_x;
        let dy = a.pixel_y - b.pixel_y;
        (dx * dx + dy * dy).sqrt()
    }

    fn basis(r: f64) -> f64 {
        if r < 1e-10 {
            0.0
        } else {
            r * r * r.ln()
        }
    }

    fn transform(&self, pixel_x: f64, pixel_y: f64) -> (f64, f64) {
        let mut geo_x = self.affine_x[0] + self.affine_x[1] * pixel_x + self.affine_x[2] * pixel_y;
        let mut geo_y = self.affine_y[0] + self.affine_y[1] * pixel_x + self.affine_y[2] * pixel_y;

        for (i, gcp) in self.gcps.iter().enumerate() {
            let dx = pixel_x - gcp.pixel_x;
            let dy = pixel_y - gcp.pixel_y;
            let r = (dx * dx + dy * dy).sqrt();
            let u = Self::basis(r);
            geo_x += self.weights_x[i] * u;
            geo_y += self.weights_y[i] * u;
        }

        (geo_x, geo_y)
    }

    fn calculate_residuals(&self, gcps: &[GCPData]) -> (f64, Vec<f64>) {
        let mut residuals = Vec::with_capacity(gcps.len());
        let mut sum_sq = 0.0;

        for gcp in gcps {
            let (pred_x, pred_y) = self.transform(gcp.pixel_x, gcp.pixel_y);
            let dx = pred_x - gcp.geo_x;
            let dy = pred_y - gcp.geo_y;
            let residual = (dx * dx + dy * dy).sqrt();
            residuals.push(residual);
            sum_sq += dx * dx + dy * dy;
        }

        let rms = (sum_sq / gcps.len() as f64).sqrt();
        (rms, residuals)
    }
}

/// Calculate transformation and RMS error from GCPs
#[tauri::command]
pub async fn calculate_transformation(
    gcps: Vec<GCPData>,
    transform_type: String,
) -> Result<TransformResult, String> {
    let min_gcps = min_gcps_for_transform(&transform_type);
    if gcps.len() < min_gcps {
        return Ok(TransformResult {
            success: false,
            rms_error: None,
            residuals: None,
            forward_transform: None,
            error: Some(format!(
                "Need at least {} GCPs for {} transformation, have {}",
                min_gcps,
                transform_type,
                gcps.len()
            )),
        });
    }

    match transform_type.as_str() {
        "polynomial1" => {
            let coeffs = solve_affine(&gcps)?;
            let (rms, residuals) = calculate_residuals(&gcps, &coeffs, 1);
            Ok(TransformResult {
                success: true,
                rms_error: Some(rms),
                residuals: Some(residuals),
                forward_transform: Some(coeffs),
                error: None,
            })
        }
        "polynomial2" => {
            let coeffs = solve_polynomial2(&gcps)?;
            let (rms, residuals) = calculate_residuals(&gcps, &coeffs, 2);
            Ok(TransformResult {
                success: true,
                rms_error: Some(rms),
                residuals: Some(residuals),
                forward_transform: Some(coeffs),
                error: None,
            })
        }
        "polynomial3" => {
            let coeffs = solve_polynomial3(&gcps)?;
            let (rms, residuals) = calculate_residuals(&gcps, &coeffs, 3);
            Ok(TransformResult {
                success: true,
                rms_error: Some(rms),
                residuals: Some(residuals),
                forward_transform: Some(coeffs),
                error: None,
            })
        }
        "tps" => {
            let tps = ThinPlateSpline::new(&gcps)?;
            let (rms, residuals) = tps.calculate_residuals(&gcps);
            // For TPS we don't return coefficients since they're complex
            Ok(TransformResult {
                success: true,
                rms_error: Some(rms),
                residuals: Some(residuals),
                forward_transform: None,
                error: None,
            })
        }
        _ => Err(format!("Unknown transformation type: {}", transform_type)),
    }
}

/// Apply georeferencing to create a new GeoTIFF
#[tauri::command]
pub async fn apply_georeference(
    app: AppHandle,
    input_path: String,
    output_path: String,
    gcps: Vec<GCPData>,
    transform_type: String,
    target_crs: String,
) -> Result<GeoreferenceResult, String> {
    let min_gcps = min_gcps_for_transform(&transform_type);
    if gcps.len() < min_gcps {
        return Ok(GeoreferenceResult {
            success: false,
            output_path: None,
            error: Some(format!(
                "Need at least {} GCPs for {} transformation",
                min_gcps, transform_type
            )),
        });
    }

    tokio::task::spawn_blocking(move || {
        let crs = create_spatial_ref(&target_crs)?;
        match transform_type.as_str() {
            // Affine: the image is unchanged, only a geotransform is attached.
            "polynomial1" => {
                apply_affine_georeference(&app, &input_path, &output_path, &gcps, &crs)
            }
            // Higher order transforms resample the image.
            "polynomial2" | "polynomial3" | "tps" => apply_warped_georeference(
                &app,
                &input_path,
                &output_path,
                &gcps,
                &transform_type,
                &crs,
            ),
            _ => Err(format!("Unknown transformation type: {}", transform_type)),
        }?;
        verify_output(&app, &output_path)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Create CRS from string (EPSG:xxxx or WKT)
fn create_spatial_ref(target_crs: &str) -> Result<SpatialRef, String> {
    let crs = if let Some(code) = target_crs.strip_prefix("EPSG:") {
        let epsg: u32 = code
            .parse()
            .map_err(|_| format!("Invalid EPSG code: {}", target_crs))?;
        SpatialRef::from_epsg(epsg).map_err(|e| format!("Failed to create SRS: {}", e))?
    } else {
        SpatialRef::from_wkt(target_crs)
    };
    if crs.is_unknown() {
        return Err(format!("Failed to parse CRS: {}", target_crs));
    }
    Ok(crs)
}

/// GeoTIFF options for georeferenced output: LZW, tiled, BigTIFF when large.
fn output_options() -> RasterWriteOptions {
    RasterWriteOptions {
        compression: Some("LZW".to_string()),
        tile_size: Some(256),
        creation_options: vec![("TILED".to_string(), "YES".to_string())],
        ..Default::default()
    }
}

/// Apply affine georeferencing: copy the pixels with the fitted geotransform.
fn apply_affine_georeference(
    app: &AppHandle,
    input_path: &str,
    output_path: &str,
    gcps: &[GCPData],
    crs: &SpatialRef,
) -> Result<(), String> {
    emit_progress(app, "compute", 0.15, "Computing affine transformation...");
    // geo_x = a0 + a1*px + a2*py, geo_y = b0 + b1*px + b2*py is the
    // geotransform [a0, a1, a2, b0, b1, b2].
    let coeffs = solve_affine(gcps)?;
    let geotransform = [
        coeffs[0], coeffs[1], coeffs[2], coeffs[3], coeffs[4], coeffs[5],
    ];

    emit_progress(app, "copy", 0.3, "Reading raster data...");
    let mut ds = terrio::open_raster(input_path)
        .map_err(|e| format!("Failed to open source image: {}", e))?;
    ds.set_geo_transform(geotransform);
    ds.raster.crs = crs.to_crs_info();

    emit_progress(app, "finalize", 0.6, "Writing to disk...");
    terrio::write_raster_dataset(&ds, output_path, &output_options())
        .map_err(|e| format!("Failed to write output file: {}", e))
}

/// Apply warped georeferencing for polynomial2, polynomial3, and TPS: resample
/// the image through the GCP transformer into a north-up grid.
fn apply_warped_georeference(
    app: &AppHandle,
    input_path: &str,
    output_path: &str,
    gcps: &[GCPData],
    transform_type: &str,
    crs: &SpatialRef,
) -> Result<(), String> {
    let (method, order) = match transform_type {
        "polynomial2" => (GcpMethod::Polynomial, 2),
        "polynomial3" => (GcpMethod::Polynomial, 3),
        "tps" => (GcpMethod::Tps, 0),
        _ => return Err("Invalid transform type for warping".to_string()),
    };
    emit_progress(app, "warp", 0.2, "Warping raster data...");

    let progress_app = app.clone();
    let options = WarpOptions {
        src_srs: Some(crs.clone()),
        dst_srs: Some(crs.clone()),
        gcps: gcps
            .iter()
            .enumerate()
            .map(|(i, g)| Gcp {
                id: (i + 1).to_string(),
                pixel: g.pixel_x,
                line: g.pixel_y,
                x: g.geo_x,
                y: g.geo_y,
                ..Default::default()
            })
            .collect(),
        gcp_method: method,
        order,
        resampling: Resampling::Bilinear,
        progress: Some(
            (move |done: f64| {
                let progress = 0.2 + done as f32 * 0.7;
                emit_progress(
                    &progress_app,
                    "warp",
                    progress,
                    &format!("Warping ({:.0}%)...", done * 100.0),
                );
                true
            })
            .into(),
        ),
        ..Default::default()
    };
    warp_to_path(
        &[input_path.to_string()],
        &options,
        output_path,
        &output_options(),
    )
    .map_err(|e| format!("Failed to warp image: {}", e))
}

/// Check the written file opens with pixels, and report the result.
fn verify_output(app: &AppHandle, output_path: &str) -> Result<GeoreferenceResult, String> {
    emit_progress(app, "verify", 0.95, "Verifying output...");
    match terrio::open_raster_lazy(output_path) {
        Ok(r) if r.width() > 0 && r.height() > 0 => {
            emit_progress(app, "complete", 1.0, "Complete!");
            Ok(GeoreferenceResult {
                success: true,
                output_path: Some(output_path.to_string()),
                error: None,
            })
        }
        Ok(_) => Ok(GeoreferenceResult {
            success: false,
            output_path: None,
            error: Some("Output file was created but has no data".to_string()),
        }),
        Err(e) => Ok(GeoreferenceResult {
            success: false,
            output_path: None,
            error: Some(format!("File created but cannot be opened: {}", e)),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_gcps() -> Vec<GCPData> {
        // Simple affine transformation test GCPs
        // Maps pixel coordinates to geographic coordinates
        vec![
            GCPData {
                pixel_x: 0.0,
                pixel_y: 0.0,
                geo_x: -122.5,
                geo_y: 37.8,
            },
            GCPData {
                pixel_x: 100.0,
                pixel_y: 0.0,
                geo_x: -122.4,
                geo_y: 37.8,
            },
            GCPData {
                pixel_x: 0.0,
                pixel_y: 100.0,
                geo_x: -122.5,
                geo_y: 37.7,
            },
            GCPData {
                pixel_x: 100.0,
                pixel_y: 100.0,
                geo_x: -122.4,
                geo_y: 37.7,
            },
        ]
    }

    #[test]
    fn test_min_gcps_for_transform() {
        assert_eq!(min_gcps_for_transform("polynomial1"), 3);
        assert_eq!(min_gcps_for_transform("polynomial2"), 6);
        assert_eq!(min_gcps_for_transform("polynomial3"), 10);
        assert_eq!(min_gcps_for_transform("tps"), 3);
        assert_eq!(min_gcps_for_transform("unknown"), 3);
    }

    #[test]
    fn test_solve_affine_basic() {
        let gcps = create_test_gcps();
        let coeffs = solve_affine(&gcps).expect("Should solve affine");

        // Should have 6 coefficients
        assert_eq!(coeffs.len(), 6);

        // Test forward transformation at GCP points
        for gcp in &gcps {
            let (pred_x, pred_y) = apply_polynomial(&coeffs, gcp.pixel_x, gcp.pixel_y, 1);
            assert!(
                (pred_x - gcp.geo_x).abs() < 1e-6,
                "X prediction off: {} vs {}",
                pred_x,
                gcp.geo_x
            );
            assert!(
                (pred_y - gcp.geo_y).abs() < 1e-6,
                "Y prediction off: {} vs {}",
                pred_y,
                gcp.geo_y
            );
        }
    }

    #[test]
    fn test_solve_affine_minimum_gcps() {
        let gcps = vec![
            GCPData {
                pixel_x: 0.0,
                pixel_y: 0.0,
                geo_x: 0.0,
                geo_y: 0.0,
            },
            GCPData {
                pixel_x: 100.0,
                pixel_y: 0.0,
                geo_x: 1.0,
                geo_y: 0.0,
            },
            GCPData {
                pixel_x: 0.0,
                pixel_y: 100.0,
                geo_x: 0.0,
                geo_y: 1.0,
            },
        ];

        let coeffs = solve_affine(&gcps).expect("Should solve with 3 GCPs");
        assert_eq!(coeffs.len(), 6);
    }

    #[test]
    fn test_solve_affine_insufficient_gcps() {
        let gcps = vec![
            GCPData {
                pixel_x: 0.0,
                pixel_y: 0.0,
                geo_x: 0.0,
                geo_y: 0.0,
            },
            GCPData {
                pixel_x: 100.0,
                pixel_y: 0.0,
                geo_x: 1.0,
                geo_y: 0.0,
            },
        ];

        let result = solve_affine(&gcps);
        assert!(result.is_err());
    }

    #[test]
    fn test_calculate_residuals() {
        let gcps = create_test_gcps();
        let coeffs = solve_affine(&gcps).expect("Should solve affine");

        let (rms, residuals) = calculate_residuals(&gcps, &coeffs, 1);

        // With exact fit, RMS should be very small
        assert!(
            rms < 1e-10,
            "RMS should be near zero for exact fit: {}",
            rms
        );
        assert_eq!(residuals.len(), gcps.len());

        for r in residuals {
            assert!(r < 1e-10, "Residual should be near zero: {}", r);
        }
    }

    #[test]
    fn test_apply_polynomial_order1() {
        // Simple scale transform: geo = pixel * 0.01
        let coeffs = vec![0.0, 0.01, 0.0, 0.0, 0.0, -0.01];

        let (x, y) = apply_polynomial(&coeffs, 100.0, 100.0, 1);
        assert!((x - 1.0).abs() < 1e-10);
        assert!((y - (-1.0)).abs() < 1e-10);
    }

    #[test]
    fn test_solve_3x3_identity() {
        let a = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let b = [1.0, 2.0, 3.0];

        let result = solve_3x3(&a, &b).expect("Should solve");
        assert!((result[0] - 1.0).abs() < 1e-10);
        assert!((result[1] - 2.0).abs() < 1e-10);
        assert!((result[2] - 3.0).abs() < 1e-10);
    }

    #[test]
    fn test_solve_3x3_singular() {
        let a = [[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [1.0, 1.0, 1.0]];
        let b = [1.0, 2.0, 3.0];

        let result = solve_3x3(&a, &b);
        assert!(result.is_err());
    }

    #[test]
    fn test_tps_basic() {
        let gcps = create_test_gcps();
        let tps = ThinPlateSpline::new(&gcps).expect("Should create TPS");

        // TPS should exactly interpolate at GCP points
        for gcp in &gcps {
            let (pred_x, pred_y) = tps.transform(gcp.pixel_x, gcp.pixel_y);
            assert!(
                (pred_x - gcp.geo_x).abs() < 1e-6,
                "TPS X off: {} vs {}",
                pred_x,
                gcp.geo_x
            );
            assert!(
                (pred_y - gcp.geo_y).abs() < 1e-6,
                "TPS Y off: {} vs {}",
                pred_y,
                gcp.geo_y
            );
        }
    }

    #[test]
    fn test_tps_residuals() {
        let gcps = create_test_gcps();
        let tps = ThinPlateSpline::new(&gcps).expect("Should create TPS");

        let (rms, residuals) = tps.calculate_residuals(&gcps);

        // TPS exactly interpolates, so RMS should be near zero
        assert!(rms < 1e-6, "TPS RMS should be near zero: {}", rms);
        for r in residuals {
            assert!(r < 1e-6, "TPS residual should be near zero: {}", r);
        }
    }

    #[test]
    fn test_create_spatial_ref_epsg() {
        let srs = create_spatial_ref("EPSG:4326").expect("Should create WGS84");
        assert!(srs.is_geographic());
    }

    #[test]
    fn test_create_spatial_ref_invalid() {
        let result = create_spatial_ref("EPSG:invalid");
        assert!(result.is_err());
    }

    #[test]
    fn test_gcp_data_serialization() {
        let gcp = GCPData {
            pixel_x: 100.0,
            pixel_y: 200.0,
            geo_x: -122.5,
            geo_y: 37.8,
        };

        let json = serde_json::to_string(&gcp).expect("Should serialize");
        let parsed: GCPData = serde_json::from_str(&json).expect("Should deserialize");

        assert!((parsed.pixel_x - gcp.pixel_x).abs() < 1e-10);
        assert!((parsed.pixel_y - gcp.pixel_y).abs() < 1e-10);
        assert!((parsed.geo_x - gcp.geo_x).abs() < 1e-10);
        assert!((parsed.geo_y - gcp.geo_y).abs() < 1e-10);
    }

    #[test]
    fn test_transform_result_serialization() {
        let result = TransformResult {
            success: true,
            rms_error: Some(0.001),
            residuals: Some(vec![0.0005, 0.0008, 0.0012]),
            forward_transform: Some(vec![0.0, 0.01, 0.0, 0.0, 0.0, -0.01]),
            error: None,
        };

        let json = serde_json::to_string(&result).expect("Should serialize");
        let parsed: TransformResult = serde_json::from_str(&json).expect("Should deserialize");

        assert!(parsed.success);
        assert!(parsed.rms_error.is_some());
        assert_eq!(parsed.residuals.unwrap().len(), 3);
    }

    #[test]
    fn test_polynomial2_minimum_gcps() {
        // polynomial2 requires 6 GCPs with good spatial distribution
        // The GCPs must span enough variation for x^2, xy, y^2 terms
        // Need at least 3 distinct x AND 3 distinct y values to avoid singular matrix
        let gcps = vec![
            GCPData {
                pixel_x: 0.0,
                pixel_y: 0.0,
                geo_x: 0.0,
                geo_y: 0.0,
            },
            GCPData {
                pixel_x: 100.0,
                pixel_y: 0.0,
                geo_x: 1.0,
                geo_y: 0.0,
            },
            GCPData {
                pixel_x: 0.0,
                pixel_y: 100.0,
                geo_x: 0.0,
                geo_y: 1.0,
            },
            GCPData {
                pixel_x: 100.0,
                pixel_y: 100.0,
                geo_x: 1.0,
                geo_y: 1.0,
            },
            GCPData {
                pixel_x: 50.0,
                pixel_y: 50.0,
                geo_x: 0.5,
                geo_y: 0.5,
            },
            GCPData {
                pixel_x: 100.0,
                pixel_y: 50.0,
                geo_x: 1.0,
                geo_y: 0.5,
            },
        ];

        let coeffs = solve_polynomial2(&gcps);
        assert!(
            coeffs.is_ok(),
            "solve_polynomial2 failed: {:?}",
            coeffs.err()
        );
        assert_eq!(coeffs.unwrap().len(), 12); // 6 for X + 6 for Y
    }

    #[test]
    fn test_polynomial2_insufficient_gcps() {
        let gcps: Vec<GCPData> = (0..5)
            .map(|i| GCPData {
                pixel_x: i as f64 * 10.0,
                pixel_y: i as f64 * 10.0,
                geo_x: i as f64 * 0.1,
                geo_y: i as f64 * 0.1,
            })
            .collect();

        let result = solve_polynomial2(&gcps);
        assert!(result.is_err());
    }

    #[test]
    fn test_bilinear_interpolation_concept() {
        // Test the bilinear interpolation math used in warping
        // p00=1, p10=2, p01=3, p11=4 at corners
        // At center (0.5, 0.5): expected = 1*0.25 + 2*0.25 + 3*0.25 + 4*0.25 = 2.5
        let p00 = 1.0f64;
        let p10 = 2.0;
        let p01 = 3.0;
        let p11 = 4.0;
        let dx = 0.5;
        let dy = 0.5;

        let value = p00 * (1.0 - dx) * (1.0 - dy)
            + p10 * dx * (1.0 - dy)
            + p01 * (1.0 - dx) * dy
            + p11 * dx * dy;

        assert!((value - 2.5).abs() < 1e-10);
    }
}

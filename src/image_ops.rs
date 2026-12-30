use crate::utils::is_os_junk;
use anyhow::{anyhow, Context, Result};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, info};
use walkdir::WalkDir;

pub const SUPPORTED_IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "tiff", "tif", "mng", "bmp", "avif",
];

pub fn list_images(dir: &Path) -> Vec<PathBuf> {
    let ext_set: HashSet<&str> = SUPPORTED_IMAGE_EXTENSIONS.iter().copied().collect();
    let mut out = Vec::new();
    for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() || is_os_junk(entry.path()) {
            continue;
        }
        if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
            if ext_set.contains(ext.to_ascii_lowercase().as_str()) {
                out.push(entry.into_path());
            }
        }
    }
    out.sort_by(|a, b| natord::compare(&a.to_string_lossy(), &b.to_string_lossy()));
    out
}

/// Validate a single image with ImageMagick `identify -regard-warnings`.
pub fn validate_image(image_path: &Path) -> Result<()> {
    let output = Command::new("identify")
        .arg("-regard-warnings")
        .arg(image_path)
        .output()
        .context("Failed to execute ImageMagick `identify`")?;
    if !output.status.success() {
        return Err(anyhow!(
            "Invalid image `{}`: {}",
            image_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

pub fn validate_image_dir(dir: &Path) -> Result<()> {
    let images = list_images(dir);
    let mut invalid = Vec::new();
    for img in &images {
        if let Err(e) = validate_image(img) {
            debug!("Image validation failed: {e}");
            invalid.push(img.display().to_string());
        }
    }
    if !invalid.is_empty() {
        return Err(anyhow!(
            "{}/{} invalid images found in `{}`: {:?}",
            invalid.len(),
            images.len(),
            dir.display(),
            invalid
        ));
    }
    Ok(())
}

/// Convert `.avif` images to `.webp` (matching `convertToWebp` in `lib/image.js`) and remove source `.avif`.
pub fn convert_avif_to_webp(dir: &Path) -> Result<usize> {
    let images = list_images(dir);
    let mut converted = 0usize;
    for img in images {
        let is_avif = img
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("avif"))
            .unwrap_or(false);
        if !is_avif {
            continue;
        }
        let target_size = fs::metadata(&img)?.len();
        let output_path = img.with_extension("webp");
        let status = Command::new("convert")
            .arg(&img)
            .arg("-define")
            .arg(format!("webp:target-size={target_size}"))
            .arg(&output_path)
            .output()
            .context("Failed to execute ImageMagick `convert` for AVIF->WebP")?;
        if !status.status.success() {
            return Err(anyhow!(
                "AVIF->WebP conversion failed for `{}`: {}",
                img.display(),
                String::from_utf8_lossy(&status.stderr).trim()
            ));
        }
        fs::remove_file(&img)?;
        converted += 1;
    }
    if converted > 0 {
        info!("Converted {converted} AVIF images to WebP in `{}`", dir.display());
    }
    Ok(converted)
}

/// Blur/censor a cover image into PNG format (matching `createBlurredImage` in `lib/image.js`).
pub fn censor_cover_image(image_path: &Path, output_png: &Path) -> Result<()> {
    let output = Command::new("convert")
        .arg(image_path)
        .arg("-blur")
        .arg("200x200")
        .arg("+noise")
        .arg("Poisson")
        .arg("+noise")
        .arg("Gaussian")
        .arg("-blur")
        .arg("20x20")
        .arg(output_png)
        .output()
        .context("Failed to execute ImageMagick `convert` for cover censoring")?;
    if !output.status.success() {
        return Err(anyhow!(
            "Cover censoring failed for `{}`: {}",
            image_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

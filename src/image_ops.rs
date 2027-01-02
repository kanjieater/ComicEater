use crate::archive::move_file;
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

fn safe_image_ext(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            e.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
        })
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "img".to_string())
}

fn create_safe_im_dir() -> Result<tempfile::TempDir> {
    // Isolate ImageMagick paths in a clean ASCII temp directory so wildcards (`*`, `?`, `[...]`),
    // `printf` specifiers (`%d`), `@` indirection, or `:` prefixes in archive/page names are never interpreted.
    tempfile::Builder::new()
        .prefix("comiceater-im-")
        .tempdir()
        .context("Failed to create temporary directory for ImageMagick")
}

fn stage_im_input(source: &Path, dir: &Path, stem: &str) -> Result<PathBuf> {
    let staged = dir.join(format!("{stem}.{}", safe_image_ext(source)));
    if fs::hard_link(source, &staged).is_err() {
        fs::copy(source, &staged).with_context(|| {
            format!(
                "Failed to stage image `{}` for ImageMagick",
                source.display()
            )
        })?;
    }
    Ok(staged)
}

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
    let tmp = create_safe_im_dir()?;
    let safe_in = stage_im_input(image_path, tmp.path(), "input")?;
    let output = Command::new("identify")
        .arg("-regard-warnings")
        .arg(&safe_in)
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
        anyhow::ensure!(
            !output_path.try_exists()?,
            "WebP page already exists: {}",
            output_path.display()
        );
        let tmp = create_safe_im_dir()?;
        let safe_in = stage_im_input(&img, tmp.path(), "input")?;
        let safe_out = tmp.path().join("output.webp");
        let status = Command::new("convert")
            .arg(&safe_in)
            .arg("-auto-orient")
            .arg("-define")
            .arg(format!("webp:target-size={target_size}"))
            .arg(&safe_out)
            .output()
            .context("Failed to execute ImageMagick `convert` for AVIF->WebP")?;
        if !status.status.success() {
            return Err(anyhow!(
                "AVIF->WebP conversion failed for `{}`: {}",
                img.display(),
                String::from_utf8_lossy(&status.stderr).trim()
            ));
        }
        validate_image(&safe_out)?;
        move_file(&safe_out, &output_path, false)?;
        fs::remove_file(&img)?;
        converted += 1;
    }
    if converted > 0 {
        info!(
            "Converted {converted} AVIF images to WebP in `{}`",
            dir.display()
        );
    }
    Ok(converted)
}

/// Blur/censor a cover image into PNG format (matching `createBlurredImage` in `lib/image.js`).
pub fn censor_cover_image(image_path: &Path, output_png: &Path) -> Result<()> {
    let tmp = create_safe_im_dir()?;
    let safe_in = stage_im_input(image_path, tmp.path(), "input")?;
    let safe_out = tmp.path().join("output.png");
    let output = Command::new("convert")
        .arg(&safe_in)
        .arg("-auto-orient")
        .arg("-blur")
        .arg("200x200")
        .arg("+noise")
        .arg("Poisson")
        .arg("+noise")
        .arg("Gaussian")
        .args([
            "+noise",
            "Multiplicative",
            "+noise",
            "Impulse",
            "+noise",
            "Laplacian",
        ])
        .arg("-blur")
        .arg("20x20")
        .arg(&safe_out)
        .output()
        .context("Failed to execute ImageMagick `convert` for cover censoring")?;
    if !output.status.success() {
        return Err(anyhow!(
            "Cover censoring failed for `{}`: {}",
            image_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    move_file(&safe_out, output_png, true)?;
    Ok(())
}

/// The upstream directory mode writes PNG files by stem. Use separate input and
/// output directories so even existing PNGs survive a partial or failed run.
fn upscale_neural(dir: &Path, program: &std::ffi::OsStr) -> Result<()> {
    let src = create_safe_im_dir()?;
    let dst = create_safe_im_dir()?;
    let mut plan = Vec::new();
    let mut targets = HashSet::new();
    for (index, page) in list_images(dir).into_iter().enumerate() {
        let target = page.with_extension("png");
        anyhow::ensure!(
            targets.insert(target.clone()) && (target == page || !target.try_exists()?),
            "Upscaled page already exists: {}",
            target.display()
        );
        let name = index.to_string();
        let ext = safe_image_ext(&page).to_ascii_lowercase();
        let needs_orient = if matches!(ext.as_str(), "jpg" | "jpeg" | "webp") {
            let tmp = create_safe_im_dir()?;
            let input = stage_im_input(&page, tmp.path(), "input")?;
            Command::new("identify")
                .args(["-format", "%[EXIF:Orientation]\n"])
                .arg(&input)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout);
                    s.lines().next().map(|l| l.trim().to_string())
                })
                .is_some_and(|orient| !orient.is_empty() && orient != "1" && orient != "0")
        } else {
            false
        };
        if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") && !needs_orient {
            stage_im_input(&page, src.path(), &name)?;
        } else {
            let tmp = create_safe_im_dir()?;
            let input = stage_im_input(&page, tmp.path(), "input")?;
            let output = Command::new("convert")
                .arg(input)
                .arg("-auto-orient")
                .arg(src.path().join(format!("{name}.png")))
                .output()
                .context("Failed to execute ImageMagick `convert` for waifu2x staging")?;
            anyhow::ensure!(
                output.status.success(),
                "Cannot prepare page `{}` for waifu2x: {}",
                page.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        plan.push((page, target, dst.path().join(format!("{name}.png"))));
    }
    if plan.is_empty() {
        return Ok(());
    }
    let result = Command::new(program)
        .arg("-i")
        .arg(src.path())
        .arg("-o")
        .arg(dst.path())
        .args(["-n", "2", "-s", "2"])
        .output()
        .context("Cannot start waifu2x")?;
    anyhow::ensure!(
        result.status.success(),
        "waifu2x failed ({}): {}",
        result.status,
        String::from_utf8_lossy(&result.stderr)
    );
    for (_, _, output) in &plan {
        validate_image(output).context("Missing or invalid waifu2x output")?;
    }
    for (original, target, output) in plan {
        move_file(&output, &target, original == target)?;
        if target != original {
            fs::remove_file(original)?;
        }
    }
    Ok(())
}

/// Apply optional transforms in the same order as the original pipeline.
/// Leave unmodified pages byte-for-byte intact, including their EXIF orientation.
pub fn enhance_images(dir: &Path, cfg: &crate::config::SeriesFolderConfig) -> Result<()> {
    if cfg.upscale {
        if let Some(program) = std::env::var_os("CE_WAIFU2X") {
            transform_images(dir, cfg.trim_white_space, false, false)?;
            upscale_neural(dir, &program)?;
            return transform_images(dir, false, false, cfg.split_pages);
        }
    }
    transform_images(dir, cfg.trim_white_space, cfg.upscale, cfg.split_pages)
}

fn transform_images(dir: &Path, trim: bool, upscale: bool, split: bool) -> Result<()> {
    if !trim && !upscale && !split {
        return Ok(());
    }
    let mut pages = Vec::new();
    for path in list_images(dir) {
        let tmp = create_safe_im_dir()?;
        let ext = safe_image_ext(&path);
        let safe_in = stage_im_input(&path, tmp.path(), "input")?;
        let safe_out = tmp.path().join(format!("output.{ext}"));
        let mut measure_target = safe_in.clone();

        if upscale || trim {
            let mut command = Command::new("convert");
            command.arg(&safe_in).arg("-auto-orient");
            if trim {
                command.args(["-fuzz", "30%", "-trim", "+repage"]);
            }
            if upscale {
                command.args(["-filter", "Lanczos", "-resize", "200%"]);
            }
            let output = command.arg(&safe_out).output()?;
            anyhow::ensure!(
                output.status.success(),
                "Image transformation failed for {}: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            validate_image(&safe_out)?;
            measure_target = safe_out.clone();
        }
        if split {
            let output = Command::new("convert")
                .arg(&measure_target)
                .args(["-auto-orient", "-format", "%w %h\n", "info:"])
                .output()?;
            anyhow::ensure!(output.status.success(), "Cannot measure {}", path.display());
            let size = std::str::from_utf8(&output.stdout)?;
            let first_line = size.lines().next().unwrap_or("").trim();
            let (w, h) = first_line
                .split_once(' ')
                .context("Missing page dimensions")?;
            pages.push((path.clone(), w.parse::<u32>()?, h.parse::<u32>()?));
        }
        if upscale || trim {
            move_file(&safe_out, &path, true)?;
        }
    }
    if pages.is_empty() {
        return Ok(());
    }
    let avg_width = pages.iter().map(|p| p.1 as f64).sum::<f64>() / pages.len() as f64;
    let avg_height = pages.iter().map(|p| p.2 as f64).sum::<f64>() / pages.len() as f64;
    for (path, w, h) in pages {
        if w <= h
            || (w as f64 - avg_width).abs() >= avg_width * 0.30
            || (h as f64 - avg_height).abs() >= avg_height * 0.30
        {
            continue;
        }
        let tmp = create_safe_im_dir()?;
        let ext = safe_image_ext(&path);
        let safe_in = stage_im_input(&path, tmp.path(), "input")?;
        let file = crate::utils::get_path_data(&path.to_string_lossy());
        let mut staged_parts = Vec::with_capacity(2);
        // Read right to left and retain the extra pixel on odd-width spreads.
        for (suffix, width, x) in [("a", w - w / 2, w / 2), ("b", w / 2, 0)] {
            let target = path.with_file_name(crate::utils::clamp_filename_bytes(
                &file.file_name,
                &format!("-{suffix}{}", file.ext),
            ));
            anyhow::ensure!(
                !target.try_exists()?,
                "Split page already exists: {}",
                target.display()
            );
            let safe_part = tmp.path().join(format!("part-{suffix}.{ext}"));
            let result = Command::new("convert")
                .arg(&safe_in)
                .args([
                    "-auto-orient",
                    "-crop",
                    &format!("{width}x{h}+{x}+0"),
                    "+repage",
                ])
                .arg(&safe_part)
                .output()?;
            anyhow::ensure!(
                result.status.success(),
                "Failed to split {}",
                path.display()
            );
            validate_image(&safe_part)?;
            staged_parts.push((safe_part, target));
        }
        for (safe_part, target) in staged_parts {
            move_file(&safe_part, &target, false)?;
        }
        fs::remove_file(path)?;
    }
    Ok(())
}

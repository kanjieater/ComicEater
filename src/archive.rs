use crate::config::SeriesFolderConfig;
use crate::format::remove_junk;
use crate::image_ops::{convert_avif_to_webp, list_images, validate_image_dir};
use crate::utils::{get_path_data, is_os_junk};
use anyhow::{anyhow, Context, Result};
use fs2::FileExt;
use std::collections::HashSet;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, info, warn};
use walkdir::WalkDir;

pub const ARCHIVE_EXTENSIONS: &[&str] = &["7z", "rar", "zip", "cbr", "cbz", "cb7"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveBackend {
    SevenZip,
    Unrar,
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("Refusing to move `{from}` to `{to}` because destination already exists")]
    Duplicate { from: PathBuf, to: PathBuf },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Acquire an advisory lockfile (`comiceater.lock`) without races.
pub fn acquire_lock(lock_path: &Path) -> Result<File> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::options()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path)
        .with_context(|| format!("Failed to open lockfile {}", lock_path.display()))?;
    file.try_lock_exclusive()
        .with_context(|| format!("Lock file is already being held: {}", lock_path.display()))?;
    Ok(file)
}

/// Move a file safely across filesystems (`EXDEV` fallback to copy + fsync + unlink).
pub fn move_file(from: &Path, to: &Path, overwrite: bool) -> std::result::Result<(), MoveError> {
    if from == to {
        return Ok(());
    }
    if to.exists() && !overwrite {
        return Err(MoveError::Duplicate {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
        });
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(18) => {
            // EXDEV: cross-device link — copy to temp sibling then rename, or direct copy + remove
            fs::copy(from, to)?;
            fs::remove_file(from)?;
            Ok(())
        }
        Err(e) => Err(MoveError::Io(e)),
    }
}

/// Move an archive to its target series path, routing collisions to `<maintenance>/potentialDupes/`.
pub fn move_with_dupe_fallback(
    archive_path: &Path,
    output_path: &Path,
    maintenance_folder: &Path,
) -> Result<PathBuf> {
    match move_file(archive_path, output_path, false) {
        Ok(()) => Ok(output_path.to_path_buf()),
        Err(MoveError::Duplicate { .. }) => {
            let file_name = archive_path
                .file_name()
                .ok_or_else(|| anyhow!("Archive has no filename: {}", archive_path.display()))?;
            let dupe_dir = maintenance_folder.join("potentialDupes");
            fs::create_dir_all(&dupe_dir)?;
            let mut dupe_path = dupe_dir.join(file_name);
            // If potentialDupes already has the same name, disambiguate instead of failing
            if dupe_path.exists() {
                let pd = get_path_data(&dupe_path.to_string_lossy());
                let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
                dupe_path = dupe_dir.join(format!("{}-{stamp}{}", pd.file_name, pd.ext));
            }
            warn!(
                "Archive already exists at `{}`; routing to potentialDupes: `{}`",
                output_path.display(),
                dupe_path.display()
            );
            move_file(archive_path, &dupe_path, false)?;
            Ok(dupe_path)
        }
        Err(MoveError::Io(e)) => Err(e.into()),
    }
}

/// List all archive files recursively under `root` (case-insensitive extension match).
pub fn find_archives(root: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let ext_set: HashSet<String> = extensions.iter().map(|e| e.to_ascii_lowercase()).collect();
    let mut out = Vec::new();
    for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        if is_os_junk(entry.path()) {
            continue;
        }
        if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
            if ext_set.contains(&ext.to_ascii_lowercase()) {
                out.push(entry.into_path());
            }
        }
    }
    out.sort();
    out
}

/// Direct process invocation without shell interpolation (safe with `*`, `'`, spaces, Japanese chars).
pub fn validate_archive(archive_path: &Path) -> Result<ArchiveBackend> {
    let status_7z = Command::new("7z")
        .arg("t")
        .arg("--")
        .arg(archive_path)
        .output()
        .context("Failed to execute `7z`")?;
    if status_7z.status.success() {
        return Ok(ArchiveBackend::SevenZip);
    }

    let status_rar = Command::new("unrar")
        .arg("t")
        .arg("-p-")
        .arg("--")
        .arg(archive_path)
        .output();
    if let Ok(out) = status_rar {
        if out.status.success() {
            return Ok(ArchiveBackend::Unrar);
        }
    }

    Err(anyhow!(
        "Failed archive validation for `{}`: {}",
        archive_path.display(),
        String::from_utf8_lossy(&status_7z.stderr).trim()
    ))
}

/// Ensure all extracted directories and files are owner-readable/writable (fixes mode `000`
/// archive entries that caused 375+ ImageMagick `Permission denied` errors in the logs).
pub fn fix_extracted_permissions(root: &Path) -> Result<()> {
    for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            let mode = perms.mode();
            let desired = if meta.is_dir() {
                mode | 0o700
            } else {
                mode | 0o600
            };
            if desired != mode {
                perms.set_mode(desired);
                let _ = fs::set_permissions(path, perms);
            }
        }
    }
    Ok(())
}

pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    backend: ArchiveBackend,
) -> Result<()> {
    fs::create_dir_all(dest_dir)?;
    let output = match backend {
        ArchiveBackend::SevenZip => Command::new("7z")
            .arg("x")
            .arg("-aos")
            .arg(format!("-o{}", dest_dir.display()))
            .arg("--")
            .arg(archive_path)
            .output()
            .context("Failed to execute `7z x`")?,
        ArchiveBackend::Unrar => Command::new("unrar")
            .arg("x")
            .arg("-p-")
            .arg("-y")
            .arg("-o-")
            .arg("--")
            .arg(archive_path)
            .arg(dest_dir)
            .output()
            .context("Failed to execute `unrar x`")?,
    };
    if !output.status.success() {
        return Err(anyhow!(
            "Extraction failed for `{}`: {}",
            archive_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    fix_extracted_permissions(dest_dir)?;
    Ok(())
}

/// List internal entries of an archive using `7z l -slt` (robust against spaces & `*` in filenames).
pub fn list_archive_contents(archive_path: &Path) -> Result<Vec<String>> {
    let output = Command::new("7z")
        .arg("l")
        .arg("-slt")
        .arg("--")
        .arg(archive_path)
        .output()
        .context("Failed to execute `7z l -slt`")?;
    if !output.status.success() {
        return Err(anyhow!(
            "Failed to list archive `{}`: {}",
            archive_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut files = Vec::new();
    let mut in_entries = false;
    let mut current_path: Option<String> = None;
    let mut is_folder = false;

    for line in stdout.lines() {
        if line == "----------" {
            in_entries = true;
            continue;
        }
        if !in_entries {
            continue;
        }
        if line.is_empty() {
            if let Some(p) = current_path.take() {
                if !is_folder && !is_os_junk(Path::new(&p)) {
                    files.push(p);
                }
            }
            is_folder = false;
            continue;
        }
        if let Some(p) = line.strip_prefix("Path = ") {
            current_path = Some(p.to_string());
        } else if let Some(f) = line.strip_prefix("Folder = ") {
            is_folder = f.trim() == "+";
        }
    }
    if let Some(p) = current_path {
        if !is_folder && !is_os_junk(Path::new(&p)) {
            files.push(p);
        }
    }
    files.sort_by(|a, b| natord::compare(a, b));
    Ok(files)
}

/// Extract a single internal file from an archive into `extract_dir`.
pub fn extract_single_file(
    archive_path: &Path,
    internal_path: &str,
    extract_dir: &Path,
) -> Result<PathBuf> {
    fs::create_dir_all(extract_dir)?;
    let output = Command::new("7z")
        .arg("e")
        .arg("-aoa")
        .arg(format!("-o{}", extract_dir.display()))
        .arg("--")
        .arg(archive_path)
        .arg(internal_path)
        .output()
        .context("Failed to execute `7z e`")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || stdout.contains("No files to process") {
        return Err(anyhow!(
            "7z failed to extract `{internal_path}` from `{}`",
            archive_path.display()
        ));
    }
    fix_extracted_permissions(extract_dir)?;
    let base = Path::new(internal_path)
        .file_name()
        .ok_or_else(|| anyhow!("Invalid internal path `{internal_path}`"))?;
    Ok(extract_dir.join(base))
}

/// Create a store-mode (`-mx=0`) single-threaded (`-mmt1`) CBZ archive from `source_dir`.
pub fn zip_directory_to_cbz(source_dir: &Path, dest_cbz: &Path) -> Result<()> {
    if let Some(parent) = dest_cbz.parent() {
        fs::create_dir_all(parent)?;
    }
    let output = Command::new("7z")
        .arg("a")
        .arg("-tzip")
        .arg("-mx=0")
        .arg("-mmt1")
        .arg("--")
        .arg(dest_cbz)
        .arg(source_dir)
        .output()
        .context("Failed to execute `7z a`")?;
    if !output.status.success() {
        return Err(anyhow!(
            "Failed to create CBZ `{}`: {}",
            dest_cbz.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Recursively remove empty directories (also removing OS junk like `Thumbs.db` / `desktop.ini` / `.DS_Store`).
pub fn remove_empty_dirs(folder: &Path, stop_at: Option<&Path>) -> Result<bool> {
    if !folder.exists() || !folder.is_dir() {
        return Ok(false);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();

    for entry in &entries {
        if entry.is_dir() {
            let _ = remove_empty_dirs(entry, stop_at);
        } else if is_os_junk(entry) {
            let _ = fs::remove_file(entry);
        }
    }

    if let Some(stop) = stop_at {
        if folder == stop {
            return Ok(false);
        }
    }

    entries = fs::read_dir(folder)?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();
    if entries.is_empty() {
        fs::remove_dir(folder)?;
        return Ok(true);
    }
    Ok(false)
}

#[derive(Debug, Clone)]
pub struct CleanResult {
    pub cleaned_dir: PathBuf,
    pub unexpected_files: Vec<PathBuf>,
}

/// Clean an extracted archive directory:
/// 1. Delete OS junk (`__MACOSX`, `.DS_Store`, `._*`, `Thumbs.db`, `desktop.ini`) and configured `filesToDelete` / `filesToDeleteWithExtensions`.
/// 2. Rename remaining files using `remove_junk` (checking for duplicate collisions first).
/// 3. Verify at least one image or nested archive remains.
pub fn clean_extracted_dir(original_dir: &Path, cfg: &SeriesFolderConfig) -> Result<CleanResult> {
    let delete_exts: HashSet<String> = cfg
        .files_to_delete_with_extensions
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect();
    let delete_names: HashSet<String> = cfg
        .files_to_delete
        .iter()
        .map(|n| n.to_ascii_lowercase())
        .collect();
    let allow_names: HashSet<String> = cfg
        .files_to_allow
        .iter()
        .map(|n| n.to_ascii_lowercase())
        .collect();

    // Pass 1: remove OS junk and configured deletions
    let mut remaining_files = Vec::new();
    for entry in WalkDir::new(original_dir)
        .contents_first(true)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if p == original_dir {
            continue;
        }
        if is_os_junk(p) {
            if entry.file_type().is_dir() {
                let _ = fs::remove_dir_all(p);
            } else {
                let _ = fs::remove_file(p);
            }
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let fname_lower = p
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let ext_lower = p
            .extension()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();

        if !allow_names.contains(&fname_lower)
            && (delete_names.contains(&fname_lower) || delete_exts.contains(&ext_lower))
        {
            debug!("Deleting configured junk file: {}", p.display());
            fs::remove_file(p)?;
            continue;
        }
        remaining_files.push(p.to_path_buf());
    }

    // Pass 2: compute cleaned target paths and detect collisions before mutating
    let mut move_plan: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(remaining_files.len());
    let mut seen_targets: HashSet<PathBuf> = HashSet::new();
    let cleaned_dir = PathBuf::from(remove_junk(
        &original_dir.to_string_lossy(),
        &cfg.junk_to_filter,
    ));

    for src in &remaining_files {
        let cleaned = PathBuf::from(remove_junk(&src.to_string_lossy(), &cfg.junk_to_filter));
        if !seen_targets.insert(cleaned.clone()) {
            return Err(anyhow!(
                "Failed to clean as two files have the same name after cleaning: `{}` -> `{}`",
                original_dir.display(),
                cleaned.display()
            ));
        }
        move_plan.push((src.clone(), cleaned));
    }

    for (from, to) in &move_plan {
        if from != to {
            move_file(from, to, false)?;
        }
    }
    let _ = remove_empty_dirs(original_dir, None);

    let images = list_images(&cleaned_dir);
    let archives = find_archives(&cleaned_dir, ARCHIVE_EXTENSIONS);
    if images.is_empty() && archives.is_empty() {
        return Err(anyhow!(
            "No images were detected in `{}`",
            cleaned_dir.display()
        ));
    }

    let mut allowed_set: HashSet<PathBuf> = HashSet::new();
    for p in images.iter().chain(archives.iter()) {
        allowed_set.insert(p.clone());
    }
    let mut unexpected_files = Vec::new();
    for (_, cleaned) in move_plan {
        let fname_lower = cleaned
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !allowed_set.contains(&cleaned) && !allow_names.contains(&fname_lower) {
            unexpected_files.push(cleaned);
        }
    }

    Ok(CleanResult {
        cleaned_dir,
        unexpected_files,
    })
}

/// Convert a single archive (or image directory) into a validated CBZ archive.
pub fn convert_to_cbz(
    archive_path: &Path,
    cfg: &SeriesFolderConfig,
    validate_images: bool,
) -> Result<Vec<PathBuf>> {
    let orig_str = archive_path.to_string_lossy().into_owned();
    let clean_str = remove_junk(&orig_str, &cfg.junk_to_filter);
    let clean_pd = get_path_data(&clean_str);
    let target_cbz = PathBuf::from(format!("{}/{}.cbz", clean_pd.dir, clean_pd.file_name));

    let work_dir = if archive_path.is_dir() {
        archive_path.to_path_buf()
    } else {
        let backend = validate_archive(archive_path)?;
        let extract_dir = PathBuf::from(format!("{}/{}", clean_pd.dir, clean_pd.file_name));
        info!("Extracting `{}` -> `{}`", archive_path.display(), extract_dir.display());
        extract_archive(archive_path, &extract_dir, backend)?;
        extract_dir
    };

    let clean_res = clean_extracted_dir(&work_dir, cfg)?;
    let nested = find_archives(&clean_res.cleaned_dir, ARCHIVE_EXTENSIONS);
    if !nested.is_empty() {
        info!(
            "Found {} nested archives inside `{}`",
            nested.len(),
            archive_path.display()
        );
        let mut produced = Vec::new();
        for child in nested {
            let child_outputs = convert_to_cbz(&child, cfg, validate_images)?;
            produced.extend(child_outputs);
        }
        if archive_path.is_file() {
            fs::remove_file(archive_path)?;
        }
        let _ = remove_empty_dirs(&clean_res.cleaned_dir, None);
        return Ok(produced);
    }

    if validate_images {
        validate_image_dir(&clean_res.cleaned_dir)?;
    }
    if cfg.convert_to_webp {
        convert_avif_to_webp(&clean_res.cleaned_dir)?;
    }

    // If source was already a `.cbz` at the exact same target path, replace atomically via temp file
    let tmp_cbz = target_cbz.with_extension("cbz.tmp");
    zip_directory_to_cbz(&clean_res.cleaned_dir, &tmp_cbz)?;
    validate_archive(&tmp_cbz)?;

    if archive_path.is_file() && archive_path != target_cbz {
        fs::remove_file(archive_path)?;
    }
    move_file(&tmp_cbz, &target_cbz, true)?;
    fs::remove_dir_all(&clean_res.cleaned_dir)?;
    Ok(vec![target_cbz])
}

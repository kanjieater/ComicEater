use crate::config::SeriesFolderConfig;
use crate::format::remove_junk;
use crate::image_ops::{convert_avif_to_webp, list_images, validate_image_dir};
use crate::series_finder::get_file_metadata;
use crate::utils::{clamp_filename_bytes, get_path_data, is_os_junk};
use anyhow::{anyhow, Context, Result};
use fs2::FileExt;
use rustix::fs::{renameat_with, RenameFlags, CWD};
use rustix::io::Errno;
use std::collections::HashSet;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, warn};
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
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .with_context(|| format!("Failed to open lockfile {}", lock_path.display()))?;
    file.try_lock_exclusive()
        .with_context(|| format!("Lock file is already being held: {}", lock_path.display()))?;
    Ok(file)
}

fn is_renameat_unsupported(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    matches!(
        err.raw_os_error().map(Errno::from_raw_os_error),
        Some(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP)
    )
}

/// Prefix relative paths with `./` so `7z` never interprets a leading `@` as a listfile.
fn seven_zip_path(path: &Path) -> PathBuf {
    if path.is_relative() && path.to_string_lossy().starts_with('@') {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}

/// Move a file safely across filesystems (`EXDEV` fallback to copy + fsync + unlink),
/// and fall back gracefully on filesystems (SMB/exFAT/FUSE) that lack `renameat2` flags.
pub fn move_file(from: &Path, to: &Path, overwrite: bool) -> std::result::Result<(), MoveError> {
    if from == to {
        return Ok(());
    }
    let parent = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let publish = |source: &Path| {
        if overwrite {
            fs::rename(source, to)
        } else {
            match renameat_with(CWD, source, CWD, to, RenameFlags::NOREPLACE)
                .map_err(std::io::Error::from)
            {
                Err(e) if is_renameat_unsupported(&e) => {
                    if source.is_file() {
                        match fs::hard_link(source, to) {
                            Ok(()) => fs::remove_file(source),
                            Err(he) if he.kind() == std::io::ErrorKind::AlreadyExists => Err(he),
                            Err(he) if he.kind() == std::io::ErrorKind::CrossesDevices => Err(he),
                            Err(_) => {
                                if to.try_exists()? {
                                    Err(std::io::Error::new(
                                        std::io::ErrorKind::AlreadyExists,
                                        "destination exists",
                                    ))
                                } else {
                                    fs::rename(source, to)
                                }
                            }
                        }
                    } else if to.try_exists()? {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            "destination exists",
                        ))
                    } else {
                        fs::rename(source, to)
                    }
                }
                other => other,
            }
        }
    };
    let result = match publish(from) {
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices && from.is_file() => {
            let staging = tempfile::NamedTempFile::new_in(parent)?;
            fs::copy(from, staging.path())?;
            staging.as_file().sync_all()?;
            publish(staging.path()).and_then(|()| fs::remove_file(from))
        }
        result => result,
    };
    match result {
        Err(e) if !overwrite && e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(MoveError::Duplicate {
                from: from.into(),
                to: to.into(),
            })
        }
        other => other.map_err(MoveError::Io),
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
            if dupe_path.try_exists()? {
                let pd = get_path_data(&dupe_path.to_string_lossy());
                for index in 2.. {
                    dupe_path = dupe_dir.join(clamp_filename_bytes(
                        &pd.file_name,
                        &format!("-{index}{}", pd.ext),
                    ));
                    if !dupe_path.try_exists()? {
                        break;
                    }
                }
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
    let sz_path = seven_zip_path(archive_path);
    let status_7z = Command::new("7z")
        .arg("t")
        .arg("-p")
        .arg("-spd")
        .arg("--")
        .arg(&sz_path)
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
    // Repair each directory before descending into it, including mode-000 directories.
    fn repair(path: &Path) -> Result<()> {
        let meta = fs::symlink_metadata(path)?;
        anyhow::ensure!(
            meta.is_file() || meta.is_dir(),
            "Unsupported archive entry: {}",
            path.display()
        );
        let mode = meta.permissions().mode() & 0o777;
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(mode | if meta.is_dir() { 0o700 } else { 0o600 }),
        )?;
        if meta.is_dir() {
            for child in fs::read_dir(path)? {
                repair(&child?.path())?;
            }
        }
        Ok(())
    }
    repair(root)
}

#[derive(Debug)]
struct RawArchiveEntry {
    path: String,
    is_dir: bool,
    is_link: bool,
}

fn list_raw_entries_7z(archive_path: &Path) -> Result<Vec<RawArchiveEntry>> {
    let sz_path = seven_zip_path(archive_path);
    let output = Command::new("7z")
        .arg("l")
        .arg("-p")
        .arg("-slt")
        .arg("-spd")
        .arg("--")
        .arg(&sz_path)
        .output()
        .context("Failed to execute `7z l -slt`")?;
    anyhow::ensure!(
        output.status.success(),
        "Failed to list archive `{}`: {}",
        archive_path.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    let mut in_entries = false;
    let mut current_path: Option<String> = None;
    let mut is_dir = false;
    let mut is_link = false;

    for line in stdout.lines() {
        if line == "----------" {
            in_entries = true;
            continue;
        }
        if !in_entries {
            continue;
        }
        if line.is_empty() {
            if let Some(path) = current_path.take() {
                entries.push(RawArchiveEntry {
                    path,
                    is_dir,
                    is_link,
                });
            }
            is_dir = false;
            is_link = false;
            continue;
        }
        if let Some(p) = line.strip_prefix("Path = ") {
            current_path = Some(p.to_string());
        } else if let Some(f) = line.strip_prefix("Folder = ") {
            is_dir = f.trim() == "+";
        } else if let Some(a) = line.strip_prefix("Attributes = ") {
            // Unix symlink mode is a 10-char string starting with 'l' (e.g. `lrwxrwxrwx`)
            if a.split_whitespace()
                .any(|tok| tok.len() == 10 && tok.starts_with('l'))
            {
                is_link = true;
            }
        } else if let Some(s) = line.strip_prefix("Symbolic Link = ") {
            if !s.trim().is_empty() {
                is_link = true;
            }
        }
    }
    if let Some(path) = current_path {
        entries.push(RawArchiveEntry {
            path,
            is_dir,
            is_link,
        });
    }
    Ok(entries)
}

fn list_raw_entries_unrar(archive_path: &Path) -> Result<Vec<RawArchiveEntry>> {
    let rar_out = Command::new("unrar")
        .arg("lt")
        .arg("-p-")
        .arg("--")
        .arg(archive_path)
        .output()
        .context("Failed to execute `unrar lt`")?;
    if !rar_out.status.success() {
        return Err(anyhow!(
            "unrar failed to list archive `{}`: {}",
            archive_path.display(),
            String::from_utf8_lossy(&rar_out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&rar_out.stdout);
    let mut entries = Vec::new();
    let mut current_name: Option<String> = None;
    let mut is_dir = false;
    let mut is_link = false;
    let flush = |entries: &mut Vec<RawArchiveEntry>,
                 current_name: &mut Option<String>,
                 is_dir: &mut bool,
                 is_link: &mut bool| {
        if let Some(path) = current_name.take() {
            entries.push(RawArchiveEntry {
                path,
                is_dir: *is_dir,
                is_link: *is_link,
            });
        }
        *is_dir = false;
        *is_link = false;
    };
    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            flush(&mut entries, &mut current_name, &mut is_dir, &mut is_link);
            continue;
        }
        let trimmed_start = line.trim_start();
        if let Some(name) = trimmed_start.strip_prefix("Name: ") {
            flush(&mut entries, &mut current_name, &mut is_dir, &mut is_link);
            current_name = Some(name.to_string());
        } else if let Some(kind) = trimmed_start.strip_prefix("Type: ") {
            let k = kind.trim();
            if k.eq_ignore_ascii_case("Directory") {
                is_dir = true;
            } else if !k.eq_ignore_ascii_case("File") {
                // Reject SymLink, HardLink, or any other non-file/non-directory entry
                is_link = true;
            }
        }
    }
    flush(&mut entries, &mut current_name, &mut is_dir, &mut is_link);
    Ok(entries)
}

fn validate_raw_entries(entries: &[RawArchiveEntry]) -> Result<()> {
    let mut file_paths = HashSet::new();
    for entry in entries {
        anyhow::ensure!(
            !entry.is_link,
            "Unsupported symlink/special archive entry: {}",
            entry.path
        );
        let normalized = entry.path.replace('\\', "/");
        let path = PathBuf::from(&normalized);
        anyhow::ensure!(
            !path.is_absolute()
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "Unsafe archive entry: {}",
            entry.path
        );
        if !entry.is_dir {
            anyhow::ensure!(
                file_paths.insert(path),
                "Duplicate archive entry: {}",
                entry.path
            );
        }
    }
    Ok(())
}

pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    backend: ArchiveBackend,
) -> Result<()> {
    let staged = crate::rar_names::stage_legacy_names(archive_path)?;
    let archive_path = staged.as_ref().map_or(archive_path, |f| f.path());
    fs::create_dir_all(dest_dir)?;
    let raw_entries = match backend {
        ArchiveBackend::SevenZip => list_raw_entries_7z(archive_path)?,
        ArchiveBackend::Unrar => list_raw_entries_unrar(archive_path)?,
    };
    validate_raw_entries(&raw_entries)?;
    let output = match backend {
        ArchiveBackend::SevenZip => Command::new("7z")
            .arg("x")
            .arg("-p")
            .arg("-aos")
            .arg("-spd")
            .current_dir(dest_dir)
            .arg("--")
            .arg(archive_path.canonicalize()?)
            .output()
            .context("Failed to execute `7z x`")?,
        ArchiveBackend::Unrar => Command::new("unrar")
            .arg("x")
            .arg("-p-")
            .arg("-y")
            .arg("-o-")
            .arg("-ol-")
            .arg("--")
            .arg(archive_path)
            .arg(format!("{}/", dest_dir.display()))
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

/// List internal entries of a RAR/CBR archive using `unrar lt -p-`.
pub fn list_archive_contents_unrar(archive_path: &Path) -> Result<Vec<String>> {
    let staged = crate::rar_names::stage_legacy_names(archive_path)?;
    let archive_path = staged.as_ref().map_or(archive_path, |f| f.path());
    let entries = list_raw_entries_unrar(archive_path)?;
    let mut files: Vec<String> = entries
        .into_iter()
        .filter(|e| !e.is_dir && !e.is_link && !is_os_junk(Path::new(&e.path)))
        .map(|e| e.path)
        .collect();
    files.sort_by(|a, b| natord::compare(a, b));
    Ok(files)
}

/// List internal entries of an archive using `7z l -slt` with `unrar lt` fallback for RAR/CBR.
pub fn list_archive_contents(archive_path: &Path) -> Result<Vec<String>> {
    let staged = crate::rar_names::stage_legacy_names(archive_path)?;
    let archive_path = staged.as_ref().map_or(archive_path, |f| f.path());
    if let Ok(entries) = list_raw_entries_7z(archive_path) {
        let mut files: Vec<String> = entries
            .into_iter()
            .filter(|e| !e.is_dir && !is_os_junk(Path::new(&e.path)))
            .map(|e| e.path)
            .collect();
        files.sort_by(|a, b| natord::compare(a, b));
        return Ok(files);
    }

    if let Ok(files) = list_archive_contents_unrar(archive_path) {
        return Ok(files);
    }

    Err(anyhow!(
        "Failed to list archive `{}`",
        archive_path.display()
    ))
}

/// Extract a single internal file from a RAR/CBR archive into `extract_dir` using `unrar e`.
pub fn extract_single_file_unrar(
    archive_path: &Path,
    internal_path: &str,
    extract_dir: &Path,
) -> Result<PathBuf> {
    let staged = crate::rar_names::stage_legacy_names(archive_path)?;
    let archive_path = staged.as_ref().map_or(archive_path, |f| f.path());
    fs::create_dir_all(extract_dir)?;
    let canonical = archive_path.canonicalize()?;
    let rar_out = Command::new("unrar")
        .arg("e")
        .arg("-p-")
        .arg("-y")
        .arg("-o+")
        .arg("-idq")
        .current_dir(extract_dir)
        .arg("--")
        .arg(&canonical)
        .arg(internal_path)
        .output()
        .context("Failed to execute `unrar e`")?;
    if !rar_out.status.success() {
        return Err(anyhow!(
            "unrar failed to extract `{internal_path}` from `{}`: {}",
            archive_path.display(),
            String::from_utf8_lossy(&rar_out.stderr).trim()
        ));
    }
    fix_extracted_permissions(extract_dir)?;
    let base = Path::new(internal_path)
        .file_name()
        .ok_or_else(|| anyhow!("Invalid internal path `{internal_path}`"))?;
    let extracted = extract_dir.join(base);
    anyhow::ensure!(
        extracted.is_file(),
        "Missing extracted file: {internal_path}"
    );
    Ok(extracted)
}

/// Extract a single internal file from an archive into `extract_dir` (`7z e` with `unrar e` fallback).
pub fn extract_single_file(
    archive_path: &Path,
    internal_path: &str,
    extract_dir: &Path,
) -> Result<PathBuf> {
    let staged = crate::rar_names::stage_legacy_names(archive_path)?;
    let archive_path = staged.as_ref().map_or(archive_path, |f| f.path());
    fs::create_dir_all(extract_dir)?;
    let canonical = archive_path.canonicalize()?;
    let output = Command::new("7z")
        .arg("e")
        .arg("-p")
        .arg("-aoa")
        .current_dir(extract_dir)
        .arg("-spd")
        .arg("--")
        .arg(&canonical)
        .arg(internal_path)
        .output()
        .context("Failed to execute `7z e`")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let ok_7z = output.status.success() && !stdout.contains("No files to process");
    if !ok_7z {
        return extract_single_file_unrar(archive_path, internal_path, extract_dir);
    }
    fix_extracted_permissions(extract_dir)?;
    let base = Path::new(internal_path)
        .file_name()
        .ok_or_else(|| anyhow!("Invalid internal path `{internal_path}`"))?;
    let extracted = extract_dir.join(base);
    anyhow::ensure!(
        extracted.is_file(),
        "Missing extracted file: {internal_path}"
    );
    Ok(extracted)
}

/// Create a store-mode (`-mx=0`) single-threaded (`-mmt1`) CBZ archive from `source_dir`.
pub fn zip_directory_to_cbz(source_dir: &Path, dest_cbz: &Path) -> Result<()> {
    if let Some(parent) = dest_cbz.parent() {
        fs::create_dir_all(parent)?;
    }
    let sz_dest = seven_zip_path(dest_cbz);
    let sz_src = seven_zip_path(source_dir);
    let output = Command::new("7z")
        .arg("a")
        .arg("-tzip")
        .arg("-mx=0")
        .arg("-mmt1")
        .arg("-spd")
        .arg("--")
        .arg(&sz_dest)
        .arg(&sz_src)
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
    if folder.is_symlink() || !folder.is_dir() {
        return Ok(false);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();

    for entry in &entries {
        if entry.is_symlink() {
            continue;
        } else if entry.is_dir() {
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
    for entry in WalkDir::new(original_dir).contents_first(true) {
        let entry = entry?;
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
    let cleaned_dir = original_dir.to_path_buf();

    for src in &remaining_files {
        let relative = src.strip_prefix(original_dir)?;
        let name = remove_junk(&relative.to_string_lossy(), &cfg.junk_to_filter);
        anyhow::ensure!(
            !Path::new(&name).is_absolute() && !name.split('/').any(|c| c == ".."),
            "Invalid cleaned path"
        );
        let cleaned = original_dir.join(name);
        if !seen_targets.insert(cleaned.clone()) {
            return Err(anyhow!(
                "Failed to clean as two files have the same name after cleaning: `{}` -> `{}`",
                original_dir.display(),
                cleaned.display()
            ));
        }
        move_plan.push((src.clone(), cleaned));
    }

    // Two-phase staging avoids spurious Duplicate errors on non-colliding rename chains
    // (e.g. `aabb.jpg -> ab.jpg` and `ab.jpg -> empty.jpg`).
    let pending: Vec<&(PathBuf, PathBuf)> =
        move_plan.iter().filter(|(from, to)| from != to).collect();
    if !pending.is_empty() {
        let stage_parent = original_dir.parent().unwrap_or(original_dir);
        let stage = tempfile::Builder::new()
            .prefix(".comiceater-clean-")
            .tempdir_in(stage_parent)?;
        let mut staged_moves = Vec::with_capacity(pending.len());
        for (idx, (from, to)) in pending.iter().enumerate() {
            let mid = stage.path().join(idx.to_string());
            move_file(from, &mid, false)?;
            staged_moves.push((mid, to));
        }
        for (mid, to) in staged_moves {
            move_file(&mid, to, false)?;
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

fn collect_loose_image_dirs(
    dir: &Path,
    potential_dupes: &Path,
    archives: &[PathBuf],
    out: &mut Vec<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let child = entry.path();
        let file_type = entry.file_type()?;
        if !file_type.is_dir() || is_os_junk(&child) || child == potential_dupes {
            continue;
        }
        if archives.iter().any(|p| p.starts_with(&child)) {
            collect_loose_image_dirs(&child, potential_dupes, archives, out)?;
        } else if !list_images(&child).is_empty() {
            out.push(child);
        }
    }
    Ok(())
}

/// Select loose image folders once, without also selecting their embedded archives.
pub fn find_inputs(root: &Path, direct_target: bool) -> Result<Vec<PathBuf>> {
    let potential_dupes = root.join("potentialDupes");
    let mut archives = find_archives(root, ARCHIVE_EXTENSIONS);
    archives.retain(|p| !p.starts_with(&potential_dupes));
    let mut inputs = archives.clone();
    if root.is_dir() {
        if direct_target
            && archives.is_empty()
            && list_images(root).iter().any(|p| p.parent() == Some(root))
        {
            return Ok(vec![root.to_owned()]);
        }
        collect_loose_image_dirs(root, &potential_dupes, &archives, &mut inputs)?;
    }
    inputs.retain(|p| !p.starts_with(&potential_dupes));
    inputs.sort();
    Ok(inputs)
}

fn input_state(root: &Path) -> Result<Vec<(PathBuf, u64, std::time::SystemTime)>> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root).sort_by_file_name() {
        let entry = entry?;
        let meta = entry.metadata()?;
        files.push((entry.into_path(), meta.len(), meta.modified()?));
    }
    Ok(files)
}

fn copy_folder(source: &Path, dest: &Path) -> Result<()> {
    for entry in WalkDir::new(source) {
        let entry = entry?;
        let target = dest.join(entry.path().strip_prefix(source)?);
        if entry.file_type().is_dir() {
            fs::create_dir_all(target)?;
        } else {
            anyhow::ensure!(
                entry.file_type().is_file(),
                "Unsupported folder entry: {}",
                entry.path().display()
            );
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

// Only split a range if every page belongs to a recognized volume and the range is complete.
fn volume_dirs(root: &Path, cfg: &SeriesFolderConfig, loose: bool) -> Result<Vec<PathBuf>> {
    let parse = |path: &Path| {
        get_file_metadata(
            &path.file_name().unwrap_or_default().to_string_lossy(),
            &cfg.file_patterns,
            &cfg.split_authors_by,
            &cfg.sub_chapter_keywords,
        )
    };
    let parent = parse(root);
    if parent.issue_span().is_some() {
        return Ok(vec![]);
    }
    if parent.volume_range.is_none() && (!loose || parent.volume_number.is_some()) {
        return Ok(vec![]);
    }
    let mut numbers = HashSet::new();
    let mut dirs = Vec::new();
    for entry in WalkDir::new(root).min_depth(1) {
        let entry = entry?;
        if !entry.file_type().is_dir() || dirs.iter().any(|d: &PathBuf| entry.path().starts_with(d))
        {
            continue;
        }
        let meta = parse(entry.path());
        if let Some(n) = meta.volume_number {
            if meta.volume_range.is_none() && !list_images(entry.path()).is_empty() {
                numbers.insert(n);
                dirs.push(entry.into_path());
            }
        }
    }
    if let Some(range) = parent.volume_range {
        let min = range[0].volume_number;
        let max = range.last().unwrap().volume_number;
        if numbers.len() as u64 != u64::from(max - min) + 1
            || !numbers.iter().all(|n| (min..=max).contains(n))
        {
            return Ok(vec![]);
        }
    }
    if dirs.is_empty()
        || list_images(root)
            .iter()
            .any(|img| !dirs.iter().any(|d| img.starts_with(d)))
    {
        return Ok(vec![]);
    }
    dirs.sort();
    Ok(dirs)
}

/// Work on a disposable copy. Publish the complete output before removing the original.
pub fn convert_to_cbz(
    archive_path: &Path,
    cfg: &SeriesFolderConfig,
    validate_images: bool,
) -> Result<Vec<PathBuf>> {
    convert_inner(archive_path, cfg, validate_images, 0)
}

fn convert_inner(
    source: &Path,
    cfg: &SeriesFolderConfig,
    validate: bool,
    depth: usize,
) -> Result<Vec<PathBuf>> {
    anyhow::ensure!(depth < 24, "Archive nesting limit exceeded");
    anyhow::ensure!(!source.is_symlink(), "Cannot convert a symbolic link");
    let parent = source.parent().context("Missing input parent")?;
    let loose = source.is_dir();
    let name = if loose {
        source.file_name()
    } else {
        source.file_stem()
    }
    .context("Missing input name")?;
    let cleaned = remove_junk(
        &format!("{}.cbz", name.to_string_lossy()),
        &cfg.junk_to_filter,
    );
    let stem = get_path_data(&cleaned).file_name;
    anyhow::ensure!(
        !stem.is_empty() && stem != "." && stem != "..",
        "Invalid input name"
    );
    let tmp = tempfile::Builder::new()
        .prefix(".comiceater-")
        .tempdir_in(parent)?;
    let work = tmp.path().join(clamp_filename_bytes(&stem, ""));
    let original_state = input_state(source)?;
    if loose {
        copy_folder(source, &work)?;
    } else {
        extract_archive(source, &work, validate_archive(source)?)?;
    }
    clean_extracted_dir(&work, cfg)?;
    let nested = find_archives(&work, ARCHIVE_EXTENSIONS);
    let mut outputs = Vec::new();
    if !nested.is_empty() {
        for child in nested {
            outputs.extend(convert_inner(&child, cfg, validate, depth + 1)?);
        }
    } else {
        if validate {
            validate_image_dir(&work)?;
        }
        crate::image_ops::enhance_images(&work, cfg)?;
        if cfg.convert_to_webp {
            convert_avif_to_webp(&work)?;
        }
        if validate
            && (cfg.convert_to_webp || cfg.trim_white_space || cfg.split_pages || cfg.upscale)
        {
            validate_image_dir(&work)?;
        }
        for dir in volume_dirs(&work, cfg, loose)? {
            let name = dir.file_name().unwrap().to_string_lossy();
            let target = dir.with_file_name(clamp_filename_bytes(&name, ".cbz"));
            anyhow::ensure!(!target.try_exists()?, "Volume destination exists");
            zip_directory_to_cbz(&dir, &target)?;
            validate_archive(&target)?;
            fs::remove_dir_all(dir)?;
            outputs.push(target);
        }
    }
    if outputs.is_empty() {
        let target = parent.join(clamp_filename_bytes(&stem, ".cbz"));
        let output = tempfile::tempdir_in(tmp.path())?;
        let staged = output.path().join("result.cbz");
        // A previous conversion already wrapped the pages in the named folder.
        let wrapper = work.join(work.file_name().unwrap());
        let contents = if wrapper.is_dir() && fs::read_dir(&work)?.count() == 1 {
            &wrapper
        } else {
            &work
        };
        zip_directory_to_cbz(contents, &staged)?;
        validate_archive(&staged)?;
        anyhow::ensure!(
            input_state(source)? == original_state,
            "Input changed during conversion"
        );
        move_file(&staged, &target, source == target)?;
        outputs.push(target);
    } else {
        let target = parent.join(work.file_name().unwrap());
        for path in &mut outputs {
            *path = target.join(path.strip_prefix(&work)?);
        }
        anyhow::ensure!(
            input_state(source)? == original_state,
            "Input changed during conversion"
        );
        // For a loose pack the published directory may have the same name as the input.
        if target == source {
            // Prefer atomic exchange; fall back to two-step backup rename on filesystems
            // (SMB/exFAT/FUSE) that lack `RENAME_EXCHANGE`.
            match renameat_with(CWD, &work, CWD, source, RenameFlags::EXCHANGE)
                .map_err(std::io::Error::from)
            {
                Ok(()) => return Ok(outputs),
                Err(e) if is_renameat_unsupported(&e) => {
                    let backup = tmp.path().join("original-backup");
                    fs::rename(source, &backup)?;
                    if let Err(err) = fs::rename(&work, source) {
                        let _ = fs::rename(&backup, source);
                        return Err(err.into());
                    }
                    return Ok(outputs);
                }
                Err(e) => return Err(e.into()),
            }
        }
        move_file(&work, &target, false)?;
    }
    if loose {
        fs::remove_dir_all(source)?;
    } else if !outputs.iter().any(|out| out == source) {
        fs::remove_file(source)?;
    }
    Ok(outputs)
}

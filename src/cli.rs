use crate::archive::{
    acquire_lock, convert_to_cbz, find_archives, find_inputs, move_file, remove_empty_dirs,
    ARCHIVE_EXTENSIONS,
};
use crate::config::{CliOverrides, ResolvedConfig};
use crate::covers::CoverClient;
use crate::komga::KomgaClient;
use crate::series::{
    enrich_with_anilist, identify_archive, move_identified_archives, unify_series,
};
use crate::utils::get_clean_path;
use anyhow::Result;
use clap::{ArgAction, Parser};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tokio::time::sleep;
use tracing::{error, info, warn};
use walkdir::WalkDir;

#[derive(Debug, Parser)]
#[command(
    name = "ComicEater",
    about = "Rust port of ComicEater — manga & magazine archive normalizer and organizer"
)]
pub struct Cli {
    /// Optional target path (used with --convertToCBZ or --showArchives)
    pub target_path: Option<String>,

    /// Path to ComicEater.yml
    #[arg(long = "configFile", alias = "config-file")]
    pub config_file: Option<String>,

    #[arg(long = "maintainCollection", alias = "maintain-collection")]
    pub maintain_collection: bool,

    #[arg(long = "convertToCBZ", alias = "convert-to-cbz")]
    pub convert_to_cbz: bool,

    #[arg(long = "convertToSeries", alias = "convert-to-series")]
    pub convert_to_series: bool,

    #[arg(long = "suggestNaming", alias = "suggest-naming")]
    pub suggest_naming: bool,

    #[arg(long = "showArchives", alias = "show-archives")]
    pub show_archives: bool,

    #[arg(long = "setMetaData", alias = "set-meta-data")]
    pub set_meta_data: bool,

    #[arg(long = "getCovers", alias = "get-covers")]
    pub get_covers: bool,

    #[arg(long = "komga")]
    pub komga: bool,

    #[arg(long = "validateConfig", alias = "validate-config")]
    pub validate_config: bool,

    #[arg(long = "offline")]
    pub offline: bool,

    #[arg(long = "downloadCover", alias = "download-cover")]
    pub download_cover: Option<Option<String>>,

    #[arg(long = "coverQuery", alias = "cover-query")]
    pub cover_query: Option<String>,

    #[arg(long = "noCoverValidate", alias = "no-cover-validate")]
    pub no_cover_validate: bool,

    #[arg(long = "upscale")]
    pub upscale: bool,

    #[arg(long = "trimWhiteSpace", alias = "trim-white-space")]
    pub trim_white_space: bool,

    #[arg(long = "splitPages", alias = "split-pages")]
    pub split_pages: bool,

    #[arg(short = 'v', long = "verbose", action = ArgAction::Count)]
    pub verbose: u8,

    #[arg(
        long = "baseUrl",
        alias = "base-url",
        env = "CE_BASE_URL",
        hide_env_values = true
    )]
    pub base_url: Option<String>,

    #[arg(long = "username", env = "CE_USERNAME", hide_env_values = true)]
    pub username: Option<String>,

    #[arg(long = "password", env = "CE_PASSWORD", hide_env_values = true)]
    pub password: Option<String>,
}

impl Cli {
    pub fn overrides(&self) -> CliOverrides {
        let (should_download_cover, cover_path) = match &self.download_cover {
            None => (None, None),
            Some(None) => (Some(true), None),
            Some(Some(p)) => (Some(true), Some(get_clean_path(p))),
        };
        CliOverrides {
            offline: if self.offline { Some(true) } else { None },
            should_download_cover,
            cover_path,
            cover_query: self.cover_query.clone(),
            no_cover_validate: self.no_cover_validate,
            upscale: self.upscale,
            trim_white_space: self.trim_white_space,
            split_pages: self.split_pages,
            komga_base_url: self.base_url.clone(),
            komga_username: self.username.clone(),
            komga_password: self.password.clone(),
        }
    }
}

pub async fn run(cli: Cli) -> Result<()> {
    if cli.show_archives {
        let target = cli
            .target_path
            .as_deref()
            .map(get_clean_path)
            .unwrap_or_else(|| ".".to_string());
        let archives = find_archives(Path::new(&target), ARCHIVE_EXTENSIONS);
        let strings: Vec<String> = archives
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let json = serde_json::to_string_pretty(&strings)?;
        std::fs::write("showArchives.json", &json)?;
        println!("{json}");
        return Ok(());
    }

    let config_file = cli
        .config_file
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("--configFile is required for this command"))?;
    let config = ResolvedConfig::load(config_file, &cli.overrides())?;

    let pattern_errors = config.validate_patterns();
    if !pattern_errors.is_empty() {
        for err in &pattern_errors {
            error!("Invalid pattern in config: {err}");
        }
        anyhow::bail!(
            "Config validation failed with {} errors",
            pattern_errors.len()
        );
    }
    if cli.validate_config {
        info!(
            "Config `{}` is valid ({} seriesFolders, {} queueFolders)",
            config.config_file,
            config.series_folders.len(),
            config.queue_folders.len()
        );
        return Ok(());
    }

    if cli.suggest_naming {
        for qcfg in &config.queue_folders {
            let qpath = Path::new(&qcfg.queue_path);
            if !qpath.exists() {
                warn!("Queue path does not exist: {}", qpath.display());
                continue;
            }
            let archives = find_inputs(qpath, false)?;
            let mut identified = Vec::new();
            for a in archives {
                match identify_archive(&a, qcfg, &qcfg.queue_path) {
                    Ok(id) => identified.push(id),
                    Err(e) => error!("Failed to identify `{}`: {e}", a.display()),
                }
            }
            enrich_with_anilist(&mut identified, qcfg).await?;
            for item in &identified {
                info!(
                    "Suggest rename: `{}` -> `{}`",
                    item.archive_path.display(),
                    item.output_file_path.display()
                );
            }
        }
        return Ok(());
    }

    if cli.komga {
        let komga_cfg = config
            .komga
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No `defaults.komga` section in config"))?;
        let client = KomgaClient::from_config(komga_cfg)?;
        let roots: Vec<String> = config
            .series_folders
            .iter()
            .map(|s| s.series_root.clone())
            .collect();
        let scanned = client.scan_matching_libraries(&roots).await?;
        info!("Triggered scan on {scanned} Komga libraries");
        return Ok(());
    }

    if cli.set_meta_data {
        let mut failures = 0;
        let targets: Vec<_> = if let Some(target) = cli.target_path.as_deref() {
            vec![(get_clean_path(target), &config.series_folders[0])]
        } else {
            config
                .queue_folders
                .iter()
                .map(|q| (q.queue_path.clone(), &q.series))
                .collect()
        };
        for (root, series) in targets {
            let base = Path::new(&root);
            anyhow::ensure!(base.exists(), "Metadata target does not exist: {root}");
            let parent = if base.is_file() {
                base.parent().unwrap_or(Path::new("."))
            } else {
                base
            };
            for path in find_archives(base, ARCHIVE_EXTENSIONS) {
                if let Err(e) =
                    crate::meta::write_metadata(&path, series, &parent.to_string_lossy())
                {
                    error!("Metadata update failed for {}: {e:#}", path.display());
                    failures += 1;
                }
            }
        }
        anyhow::ensure!(failures == 0, "{failures} metadata update(s) failed");
        return Ok(());
    }

    if cli.get_covers
        || (cli.download_cover.is_some()
            && !cli.maintain_collection
            && !cli.convert_to_series
            && !cli.convert_to_cbz)
    {
        let target = config
            .cover_path
            .as_deref()
            .or(cli.target_path.as_deref())
            .ok_or_else(|| {
                anyhow::anyhow!("Specify a file or directory with --downloadCover PATH")
            })?;
        let target = PathBuf::from(get_clean_path(target));
        anyhow::ensure!(target.exists(), "Cover target does not exist");
        let cfg = &config.series_folders[0];
        if cfg.offline {
            info!("Skipping cover search in offline mode");
            return Ok(());
        }
        let root = if target.is_file() {
            target.parent().unwrap_or(Path::new("."))
        } else {
            &target
        };
        let mut client = CoverClient::new()?;
        let mut failures = 0;
        for path in find_archives(&target, ARCHIVE_EXTENSIONS) {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let cleaned =
                crate::format::remove_junk(&relative.to_string_lossy(), &cfg.junk_to_filter);
            let meta = crate::series_finder::get_local_metadata(&cleaned, "./", cfg)?;
            match client.download(&path, &cleaned, &meta, cfg).await {
                Ok(true) => info!("Downloaded cover for {}", path.display()),
                Ok(false) => (),
                Err(e) => {
                    error!("Cover download failed for {}: {e:#}", path.display());
                    failures += 1;
                }
            }
        }
        anyhow::ensure!(failures == 0, "{failures} cover download(s) failed");
        return Ok(());
    }

    if cli.convert_to_cbz {
        let target = cli
            .target_path
            .as_deref()
            .map(get_clean_path)
            .ok_or_else(|| anyhow::anyhow!("--convertToCBZ requires a target path"))?;
        let sf = &config.series_folders[0];
        let archives = find_inputs(Path::new(&target), true)?;
        anyhow::ensure!(!archives.is_empty(), "No archives or image folders found");
        let mut failures = 0;
        for a in archives {
            match convert_to_cbz(&a, sf, true) {
                Ok(out) => info!("Converted `{}` -> {:?}", a.display(), out),
                Err(e) => {
                    error!("Failed to convert `{}`: {e:#}", a.display());
                    failures += 1;
                }
            }
        }
        anyhow::ensure!(failures == 0, "{failures} conversion(s) failed");
        return Ok(());
    }

    if cli.maintain_collection || cli.convert_to_series {
        let lock_path = Path::new(&config.config_file)
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("comiceater.lock");
        let mut attempts = 0;
        let _lock = loop {
            match acquire_lock(&lock_path) {
                Ok(lock) => break lock,
                Err(e)
                    if attempts < 4
                        && e.downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) =>
                {
                    attempts += 1;
                    warn!("Waiting for maintenance lock (retry {attempts}/4)");
                    sleep(Duration::from_secs(60)).await;
                }
                Err(e) => return Err(e),
            }
        };
        let mut failures = 0;

        let mut cover_client = None;
        let mut touched_series_roots = Vec::new();
        for qcfg in &config.queue_folders {
            let qpath = Path::new(&qcfg.queue_path);
            if !qpath.exists() {
                warn!("Queue path does not exist: {}", qpath.display());
                continue;
            }
            let mpath = PathBuf::from(&qcfg.maintenance_folder);
            let archives = match stage_queue(
                qpath,
                &mpath,
                &lock_path,
                Path::new(&config.config_file),
            )
            .await
            {
                Ok(inputs) => inputs,
                Err(e) => {
                    error!("Queue staging failed for {}: {e:#}", qpath.display());
                    failures += 1;
                    continue;
                }
            };
            let mut cbz_paths: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
            if cli.maintain_collection {
                for a in archives {
                    match convert_to_cbz(&a, &qcfg.series, true) {
                        Ok(outs) => {
                            let pack_root = (outs.len() > 1).then(|| a.clone());
                            for out in outs {
                                cbz_paths.push((out, pack_root.clone()));
                            }
                        }
                        Err(e) => {
                            error!("CBZ conversion failed for `{}`: {e:#}", a.display());
                            failures += 1;
                        }
                    }
                }
            } else {
                cbz_paths = archives.into_iter().map(|a| (a, None)).collect();
            }

            let mut identified = Vec::new();
            let mut naming = qcfg.clone();
            if !cli.maintain_collection {
                naming.series.trim_white_space = false;
                naming.series.upscale = false;
                naming.series.split_pages = false;
            }
            for (cbz, pack_root) in cbz_paths {
                match identify_archive(&cbz, &naming, &qcfg.maintenance_folder) {
                    Ok(mut id) => {
                        id.pack_root = pack_root;
                        identified.push(id);
                    }
                    Err(e) => {
                        error!("Series identification failed for `{}`: {e}", cbz.display());
                        failures += 1;
                    }
                }
            }
            unify_series(&mut identified, &naming);
            enrich_with_anilist(&mut identified, &naming).await?;
            let results = move_identified_archives(&identified, &mpath);
            for (item, result) in identified.iter().zip(results) {
                let destination = match result {
                    Ok(path) => path,
                    Err(e) => {
                        error!("Move to series folder failed: {e}");
                        failures += 1;
                        continue;
                    }
                };
                if qcfg.series.should_download_cover
                    && !qcfg.series.offline
                    && destination == item.output_file_path
                {
                    let client = match &mut cover_client {
                        Some(c) => c,
                        None => cover_client.insert(CoverClient::new()?),
                    };
                    match client
                        .download(
                            &destination,
                            &item.cleaned_archive_path,
                            &item.metadata,
                            &qcfg.series,
                        )
                        .await
                    {
                        Ok(true) => info!("Downloaded cover for {}", destination.display()),
                        Ok(false) => (),
                        Err(e) => {
                            warn!("Cover download failed for {}: {e:#}", destination.display())
                        }
                    }
                }
            }
            touched_series_roots.push(qcfg.series.series_root.clone());
            let _ = remove_empty_dirs(&mpath, Some(qpath));
        }

        if cli.maintain_collection && !cli.offline {
            if let Some(ref komga_cfg) = config.komga {
                if let Ok(client) = KomgaClient::from_config(komga_cfg) {
                    match tempfile::Builder::new()
                        .prefix("comiceater-covers-")
                        .tempdir()
                    {
                        Ok(tmp_root) => {
                            if let Err(e) = client.handle_tagged_covers(tmp_root.path()).await {
                                warn!("Komga tagged cover handling failed: {e}");
                            }
                        }
                        Err(e) => warn!("Failed to create temp dir for Komga covers: {e}"),
                    }
                    if let Err(e) = client.scan_matching_libraries(&touched_series_roots).await {
                        warn!("Komga library scan failed: {e}");
                    }
                }
            }
        }
        anyhow::ensure!(
            failures == 0,
            "{failures} operation(s) failed. Check queue and maintenance folders"
        );
        return Ok(());
    }
    anyhow::bail!("No command selected. See --help")
}

fn snapshot(queue: &Path, lock: &Path, config: &Path) -> Result<Vec<(PathBuf, u64, SystemTime)>> {
    let mut files = Vec::new();
    for entry in WalkDir::new(queue)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| !e.path().starts_with(queue.join("potentialDupes")))
    {
        let entry = entry?;
        if entry.file_type().is_file() && entry.path() != lock && entry.path() != config {
            let meta = entry.metadata()?;
            files.push((entry.into_path(), meta.len(), meta.modified()?));
        }
    }
    Ok(files)
}

async fn stage_queue(
    queue: &Path,
    dest: &Path,
    lock: &Path,
    config: &Path,
) -> Result<Vec<PathBuf>> {
    anyhow::ensure!(
        dest == queue || !dest.starts_with(queue),
        "Maintenance folder must be outside queue"
    );
    let mut files = snapshot(queue, lock, config)?;
    let mut delay = 1;
    while !files.is_empty() {
        sleep(Duration::from_secs(delay)).await;
        let next = snapshot(queue, lock, config)?;
        if files == next {
            break;
        }
        files = next;
        delay = (delay * 2).min(8);
    }
    if files.is_empty() {
        return Ok(vec![]);
    }
    if dest == queue {
        return find_inputs(queue, false);
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir(dest)?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (from, _, _) in files {
        let to = dest.join(from.strip_prefix(queue)?);
        if let Err(error) = move_file(&from, &to, false) {
            for (source, target) in moved.into_iter().rev() {
                if let Err(e) = move_file(&target, &source, false) {
                    error!("Queue rollback failed for {}: {e}", target.display());
                }
            }
            return Err(error.into());
        }
        moved.push((from, to));
    }
    let _ = remove_empty_dirs(queue, Some(queue));
    find_inputs(dest, false)
}

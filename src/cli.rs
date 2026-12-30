use crate::archive::{
    acquire_lock, convert_to_cbz, find_archives, move_file, remove_empty_dirs, ARCHIVE_EXTENSIONS,
};
use crate::config::{CliOverrides, ResolvedConfig};
use crate::komga::KomgaClient;
use crate::series::{enrich_with_anilist, identify_archive, move_identified_archives};
use crate::utils::get_clean_path;
use anyhow::Result;
use clap::{ArgAction, Parser};
use std::path::{Path, PathBuf};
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

    #[arg(long = "baseUrl", env = "CE_BASE_URL")]
    pub base_url: Option<String>,

    #[arg(long = "username", env = "CE_USERNAME")]
    pub username: Option<String>,

    #[arg(long = "password", env = "CE_PASSWORD")]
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
        println!("{}", serde_json::to_string_pretty(&strings)?);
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
        if cli.validate_config {
            anyhow::bail!("Config validation failed with {} errors", pattern_errors.len());
        }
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
            let archives = find_archives(qpath, ARCHIVE_EXTENSIONS);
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

    if cli.convert_to_cbz {
        let target = cli
            .target_path
            .as_deref()
            .map(get_clean_path)
            .ok_or_else(|| anyhow::anyhow!("--convertToCBZ requires a target path"))?;
        let sf = &config.series_folders[0];
        let archives = find_archives(Path::new(&target), ARCHIVE_EXTENSIONS);
        for a in archives {
            match convert_to_cbz(&a, sf, true) {
                Ok(out) => info!("Converted `{}` -> {:?}", a.display(), out),
                Err(e) => error!("Failed to convert `{}`: {e}", a.display()),
            }
        }
        return Ok(());
    }

    if cli.maintain_collection || cli.convert_to_series {
        let lock_path = Path::new(&config.config_file)
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("comiceater.lock");
        let _lock = acquire_lock(&lock_path)?;

        let mut touched_series_roots = Vec::new();
        for qcfg in &config.queue_folders {
            let qpath = Path::new(&qcfg.queue_path);
            if !qpath.exists() {
                warn!("Queue path does not exist: {}", qpath.display());
                continue;
            }
            let mpath = PathBuf::from(&qcfg.maintenance_folder);
            // Move queue files into maintenance folder
            for entry in WalkDir::new(qpath).into_iter().filter_map(|e| e.ok()) {
                if !entry.file_type().is_file() {
                    continue;
                }
                let rel = entry.path().strip_prefix(qpath)?;
                let dest = mpath.join(rel);
                move_file(entry.path(), &dest, false)?;
            }
            let _ = remove_empty_dirs(qpath, Some(qpath));

            let archives = find_archives(&mpath, ARCHIVE_EXTENSIONS);
            let mut cbz_paths = Vec::new();
            if cli.maintain_collection {
                for a in archives {
                    match convert_to_cbz(&a, &qcfg.series, true) {
                        Ok(outs) => cbz_paths.extend(outs),
                        Err(e) => error!("CBZ conversion failed for `{}`: {e}", a.display()),
                    }
                }
            } else {
                cbz_paths = archives;
            }

            let mut identified = Vec::new();
            for cbz in cbz_paths {
                match identify_archive(&cbz, qcfg, &qcfg.maintenance_folder) {
                    Ok(id) => identified.push(id),
                    Err(e) => error!("Series identification failed for `{}`: {e}", cbz.display()),
                }
            }
            enrich_with_anilist(&mut identified, qcfg).await?;
            let results = move_identified_archives(&identified, &mpath);
            for res in results {
                if let Err(e) = res {
                    error!("Move to series folder failed: {e}");
                }
            }
            touched_series_roots.push(qcfg.series.series_root.clone());
            let _ = remove_empty_dirs(&mpath, None);
        }

        if cli.maintain_collection {
            if let Some(ref komga_cfg) = config.komga {
                if let Ok(client) = KomgaClient::from_config(komga_cfg) {
                    let tmp_root = std::env::temp_dir().join("comiceater-covers");
                    if let Err(e) = client.handle_tagged_covers(&tmp_root).await {
                        warn!("Komga tagged cover handling failed: {e}");
                    }
                    if let Err(e) = client.scan_matching_libraries(&touched_series_roots).await {
                        warn!("Komga library scan failed: {e}");
                    }
                }
            }
        }
        return Ok(());
    }

    error!("No command run (specify --maintainCollection, --suggestNaming, --convertToSeries, --convertToCBZ, --komga, --showArchives, or --validateConfig)");
    Ok(())
}

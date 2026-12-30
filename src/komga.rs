use crate::archive::{
    extract_single_file, find_archives, list_archive_contents, ARCHIVE_EXTENSIONS,
};
use crate::config::KomgaConfig;
use crate::image_ops::{censor_cover_image, SUPPORTED_IMAGE_EXTENSIONS};
use crate::utils::get_clean_path;
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{info, warn};

#[derive(Debug, Clone, Deserialize)]
pub struct KomgaLibrary {
    pub id: String,
    pub name: String,
    pub root: String,
}

#[derive(Debug, Clone, Deserialize)]
struct PagedResponse<T> {
    #[serde(default)]
    content: Vec<T>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KomgaTaggedItem {
    pub url: String,
    #[serde(default)]
    pub metadata: KomgaMetadata,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KomgaMetadata {
    #[serde(default)]
    pub tags: Vec<String>,
}

pub struct KomgaClient {
    http: Client,
    base_url: String,
    username: String,
    password: String,
    censor_tags: Vec<String>,
}

impl KomgaClient {
    pub fn from_config(cfg: &KomgaConfig) -> Result<Self> {
        let base_url = cfg
            .base_url
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Komga baseUrl (CE_BASE_URL) is not configured"))?;
        let username = cfg.username.clone().unwrap_or_default();
        let password = cfg.password.clone().unwrap_or_default();
        let http = Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs.max(5)))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            username,
            password,
            censor_tags: cfg.censor_tag.clone(),
        })
    }

    pub async fn get_libraries(&self) -> Result<Vec<KomgaLibrary>> {
        let url = format!("{}/api/v1/libraries", self.base_url);
        let resp = self
            .http
            .get(&url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
            .with_context(|| format!("Komga GET {url} failed"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("Komga GET {url} returned HTTP {}", resp.status()));
        }
        let libs: Vec<KomgaLibrary> = resp
            .json()
            .await
            .context("Failed to parse Komga libraries JSON array")?;
        Ok(libs)
    }

    pub async fn scan_library(&self, lib: &KomgaLibrary) -> Result<()> {
        let url = format!("{}/api/v1/libraries/{}/scan", self.base_url, lib.id);
        info!("Triggering Komga scan for `{}` ({})", lib.name, lib.id);
        let resp = self
            .http
            .post(&url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
            .with_context(|| format!("Komga POST {url} failed"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "Komga scan `{}` returned HTTP {}",
                lib.name,
                resp.status()
            ));
        }
        Ok(())
    }

    pub async fn scan_matching_libraries(&self, series_roots: &[String]) -> Result<usize> {
        let libs = self.get_libraries().await?;
        let mut to_scan: Vec<&KomgaLibrary> = libs
            .iter()
            .filter(|lib| {
                let norm = get_clean_path(&lib.root);
                series_roots.iter().any(|sr| sr.contains(&norm))
            })
            .collect();
        if to_scan.is_empty() {
            to_scan = libs.iter().collect();
        }
        let mut scanned = 0;
        for lib in to_scan {
            self.scan_library(lib).await?;
            scanned += 1;
        }
        Ok(scanned)
    }

    pub async fn handle_tagged_covers(&self, tmp_root: &Path) -> Result<usize> {
        let Some(censor_tag) = self.censor_tags.first() else {
            return Ok(0);
        };
        let series_url = format!("{}/api/v1/series", self.base_url);
        let books_url = format!("{}/api/v1/books", self.base_url);
        let query = [
            ("search", format!("tag:{censor_tag}")),
            ("size", "1000".to_string()),
        ];

        let series_resp: PagedResponse<KomgaTaggedItem> = self
            .http
            .get(&series_url)
            .basic_auth(&self.username, Some(&self.password))
            .query(&query)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let books_resp: PagedResponse<KomgaTaggedItem> = self
            .http
            .get(&books_url)
            .basic_auth(&self.username, Some(&self.password))
            .query(&query)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let mut processed = 0usize;
        for item in series_resp
            .content
            .into_iter()
            .chain(books_resp.content.into_iter())
        {
            if !item
                .metadata
                .tags
                .iter()
                .any(|tag| tag == censor_tag || tag.starts_with(&format!("{censor_tag}-")))
            {
                continue;
            }
            let offset = parse_cover_offset(&item.metadata.tags, censor_tag);
            let clean = PathBuf::from(get_clean_path(&item.url));
            let archives = if clean.is_file() {
                vec![clean]
            } else if clean.is_dir() {
                find_archives(&clean, ARCHIVE_EXTENSIONS)
            } else {
                continue;
            };
            for archive in archives {
                let sidecar = archive.with_extension("png");
                if SUPPORTED_IMAGE_EXTENSIONS
                    .iter()
                    .any(|ext| archive.with_extension(ext).exists())
                {
                    continue;
                }
                match extract_and_censor_cover(&archive, offset, tmp_root, &sidecar) {
                    Ok(()) => processed += 1,
                    Err(e) => warn!("Failed to censor cover for `{}`: {e}", archive.display()),
                }
            }
        }
        Ok(processed)
    }
}

pub fn parse_cover_offset(tags: &[String], censor_tag: &str) -> usize {
    for tag in tags {
        if tag.contains(censor_tag) {
            if let Some((_, rhs)) = tag.split_once('-') {
                if let Ok(n) = rhs.parse::<usize>() {
                    return n;
                }
            }
            return 0;
        }
    }
    0
}

pub fn extract_and_censor_cover(
    archive: &Path,
    offset: usize,
    tmp_root: &Path,
    dest_png: &Path,
) -> Result<()> {
    let entries = list_archive_contents(archive)?;
    let supported: Vec<&String> = entries
        .iter()
        .filter(|e| {
            Path::new(e)
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| {
                    SUPPORTED_IMAGE_EXTENSIONS
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(ext))
                })
                .unwrap_or(false)
        })
        .collect();
    let idx = offset.saturating_sub(1);
    let chosen = supported
        .get(idx)
        .ok_or_else(|| anyhow!("No supported cover image in `{}`", archive.display()))?;

    std::fs::create_dir_all(tmp_root)?;
    let tmp_dir = tempfile::tempdir_in(tmp_root)?;
    let extracted = extract_single_file(archive, chosen, tmp_dir.path())?;
    let output = tmp_dir.path().join("rendered");
    std::fs::create_dir(&output)?;
    // ImageMagick also expands wildcard characters in input paths.
    let page = output
        .join("page")
        .with_extension(extracted.extension().unwrap_or_default());
    std::fs::rename(&extracted, &page)?;
    let staged = output.join("sidecar.png");
    if offset == 0 {
        censor_cover_image(&page, &staged)?;
    } else {
        let status = std::process::Command::new("convert")
            .arg(&page)
            .arg("-auto-orient")
            .arg(&staged)
            .output()?;
        anyhow::ensure!(
            status.status.success(),
            "Failed to convert cover {chosen} to PNG: {}",
            String::from_utf8_lossy(&status.stderr)
        );
    }
    crate::image_ops::validate_image(&staged)?;
    crate::archive::move_file(&staged, dest_png, false)?;
    Ok(())
}

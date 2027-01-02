use crate::archive::{
    extract_single_file, find_archives, list_archive_contents, ARCHIVE_EXTENSIONS,
};
use crate::config::KomgaConfig;
use crate::image_ops::{censor_cover_image, SUPPORTED_IMAGE_EXTENSIONS};
use crate::utils::get_clean_path;
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{info, warn};

pub const DEFAULT_LIST_PAGE_SIZE: usize = 1000;
const MAX_LIST_PAGES: u32 = 10_000;

#[derive(Debug, Clone, Deserialize)]
pub struct KomgaLibrary {
    pub id: String,
    pub name: String,
    pub root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct KomgaListSearchRequest {
    full_text_search: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PagedResponse<T> {
    #[serde(default = "Vec::new")]
    content: Vec<T>,
    #[serde(default)]
    last: Option<bool>,
    #[serde(default)]
    total_pages: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct KomgaTaggedItem {
    #[serde(default)]
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub metadata: KomgaMetadata,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct KomgaMetadata {
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KomgaTaggedContent {
    pub series: Vec<KomgaTaggedItem>,
    pub books: Vec<KomgaTaggedItem>,
}

pub struct KomgaClient {
    http: Client,
    base_url: String,
    username: String,
    password: String,
    censor_tags: Vec<String>,
    page_size: usize,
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
            page_size: DEFAULT_LIST_PAGE_SIZE,
        })
    }

    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size.max(1);
        self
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
        let normalized_roots: Vec<String> =
            series_roots.iter().map(|sr| get_clean_path(sr)).collect();
        let mut to_scan: Vec<&KomgaLibrary> = libs
            .iter()
            .filter(|lib| {
                let norm = get_clean_path(&lib.root);
                normalized_roots.iter().any(|sr| sr.contains(&norm))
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

    async fn post_list_all<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        full_text_search: &str,
    ) -> Result<Vec<T>> {
        let url = format!("{}{}", self.base_url, endpoint);
        let payload = KomgaListSearchRequest {
            full_text_search: full_text_search.to_string(),
        };
        let mut items = Vec::new();
        let mut page: u32 = 0;

        loop {
            let resp = self
                .http
                .post(&url)
                .basic_auth(&self.username, Some(&self.password))
                .query(&[
                    ("page", page.to_string()),
                    ("size", self.page_size.to_string()),
                ])
                .json(&payload)
                .send()
                .await
                .with_context(|| format!("Komga POST {url} (page {page}) failed"))?;

            if !resp.status().is_success() {
                return Err(anyhow!(
                    "Komga POST {url} (page {page}) returned HTTP {}",
                    resp.status()
                ));
            }

            let page_resp: PagedResponse<T> = resp.json().await.with_context(|| {
                format!("Failed to parse Komga response from {url} (page {page})")
            })?;

            let page_empty = page_resp.content.is_empty();
            items.extend(page_resp.content);

            let has_more = match page_resp.last {
                Some(true) => false,
                Some(false) => {
                    !page_empty && page_resp.total_pages.is_none_or(|total| page + 1 < total)
                }
                None => !page_empty && page_resp.total_pages.is_some_and(|total| page + 1 < total),
            };

            if !has_more {
                break;
            }
            page = page
                .checked_add(1)
                .ok_or_else(|| anyhow!("Komga pagination overflow on {url}"))?;
            if page >= MAX_LIST_PAGES {
                return Err(anyhow!(
                    "Komga pagination exceeded safety limit ({MAX_LIST_PAGES} pages) on {url}"
                ));
            }
        }

        Ok(items)
    }

    pub async fn get_by_tag(&self, tag: &str) -> Result<KomgaTaggedContent> {
        let query = format!("tag:{tag}");
        let series = self.post_list_all("/api/v1/series/list", &query).await?;
        let books = self.post_list_all("/api/v1/books/list", &query).await?;
        Ok(KomgaTaggedContent { series, books })
    }

    pub async fn handle_tagged_covers(&self, tmp_root: &Path) -> Result<usize> {
        let Some(censor_tag) = self.censor_tags.iter().find(|t| !t.trim().is_empty()) else {
            return Ok(0);
        };
        let tagged = self.get_by_tag(censor_tag).await?;

        let mut processed = 0usize;
        // Process book-level tags before series-level tags so per-book overrides (e.g. `censor-2`)
        // take precedence over broader series-level tags (e.g. `censor`).
        for item in tagged.books.into_iter().chain(tagged.series.into_iter()) {
            let Some(offset) = match_censor_tag(&item.metadata.tags, censor_tag) else {
                continue;
            };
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
                if has_existing_sidecar(&archive) {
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

fn has_existing_sidecar(archive: &Path) -> bool {
    let parent = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    for entry in entries.flatten() {
        let other = entry.path();
        if other.file_stem() == archive.file_stem()
            && other
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| {
                    SUPPORTED_IMAGE_EXTENSIONS
                        .iter()
                        .any(|e| e.eq_ignore_ascii_case(ext))
                })
            && entry.file_type().is_ok_and(|ft| ft.is_file())
        {
            return true;
        }
    }
    false
}

pub fn match_censor_tag(tags: &[String], censor_tag: &str) -> Option<usize> {
    if censor_tag.is_empty() {
        return None;
    }
    let mut exact_match = false;
    for tag in tags {
        if tag == censor_tag {
            exact_match = true;
        } else if let Some(rhs) = tag
            .strip_prefix(censor_tag)
            .and_then(|rest| rest.strip_prefix('-'))
        {
            if let Ok(offset) = rhs.parse::<usize>() {
                return Some(offset);
            }
        }
    }
    exact_match.then_some(0)
}

pub fn parse_cover_offset(tags: &[String], censor_tag: &str) -> usize {
    match_censor_tag(tags, censor_tag).unwrap_or(0)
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

//! Download a missing sidecar from the Japanese BOOK☆WALKER catalogue.
//! Keep searches sequential and restrict every request to the catalogue or its image CDN.
use crate::config::SeriesFolderConfig;
use crate::format::{
    apply_template, build_file_template_vars, convert_from_half_full_width, format_volume_range,
};
use crate::image_ops::{validate_image, SUPPORTED_IMAGE_EXTENSIONS};
use crate::series_finder::ContentMetaData;
use anyhow::{ensure, Context, Result};
use reqwest::{Client, Url};
use scraper::{Html, Selector};
use std::{
    fs, future::Future, io::Write, os::unix::fs::PermissionsExt, path::Path, time::Duration,
};
use tokio::time::{sleep_until, Instant};

pub struct CoverClient {
    client: Client,
    next_search: Instant,
}

impl CoverClient {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .user_agent(concat!("ComicEater/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::none())
                .https_only(true)
                .build()?,
            next_search: Instant::now(),
        })
    }

    pub async fn download(
        &mut self,
        path: &Path,
        cleaned: &str,
        meta: &ContentMetaData,
        cfg: &SeriesFolderConfig,
    ) -> Result<bool> {
        let client = &self.client;
        download_with(
            path,
            cleaned,
            meta,
            cfg,
            &mut self.next_search,
            |url| async move {
                let mut response = client
                    .get(url)
                    .send()
                    .await
                    .map_err(reqwest::Error::without_url)?;
                ensure!(
                    response.status().is_success(),
                    "Cover provider returned {}",
                    response.status()
                );
                let mut bytes = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(reqwest::Error::without_url)?
                {
                    ensure!(
                        bytes.len() + chunk.len() <= 8 * 1024 * 1024,
                        "Cover response too large"
                    );
                    bytes.extend_from_slice(&chunk);
                }
                Ok(bytes)
            },
        )
        .await
    }
}

fn has_cover(path: &Path) -> Result<bool> {
    for entry in fs::read_dir(parent_dir(path))? {
        let entry = entry?;
        let other = entry.path();
        if other.file_stem() == path.file_stem()
            && other
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| {
                    SUPPORTED_IMAGE_EXTENSIONS
                        .iter()
                        .any(|e| e.eq_ignore_ascii_case(ext))
                })
            && entry.file_type()?.is_file()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn query(cleaned: &str, meta: &ContentMetaData, cfg: &SeriesFolderConfig) -> String {
    let vars = build_file_template_vars(
        meta,
        &cfg.series_root,
        cleaned,
        cfg.volume_number_zero_padding,
        cfg.issue_number_zero_padding,
        &cfg.join_authors_by,
    );
    let title = cfg
        .title_naming_conventions
        .iter()
        .find_map(|p| apply_template(p, &vars))
        .unwrap_or_else(|| vars["fileName"].clone());
    let target = cfg
        .cover_query
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .filter(|word| !word.starts_with("site:"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut terms = vec![];
    if target.is_empty() {
        terms.push(meta.series_name.clone().unwrap_or_else(|| title.clone()));
        terms.extend(meta.authors.iter().cloned());
    } else {
        terms.push(target);
    }
    if let Some(range) = meta.issue_span() {
        terms.push(meta.publish_year.unwrap().to_string());
        terms.push(format_volume_range(range, None));
    } else if let Some(n) = meta.volume_number.or(meta.issue_number) {
        terms.push(n.to_string());
    } else if !terms.contains(&title) {
        terms.push(title);
    }
    terms.join(" ")
}

fn matches_title(title: &str, meta: &ContentMetaData) -> bool {
    let normalize = |s: &str| {
        convert_from_half_full_width(s)
            .to_lowercase()
            .split_whitespace()
            .collect::<String>()
    };
    let title = normalize(title);
    let series = normalize(meta.series_name.as_deref().unwrap_or(""));
    if series.is_empty() || !title.contains(&series) {
        return false;
    }
    let rest = title
        .replacen(&series, "", 1)
        .replace(['・', '〜', '～', '~', '–', '—'], "-");
    let number = if let Some(range) = meta.issue_span() {
        if !rest.contains(&meta.publish_year.unwrap().to_string()) {
            return false;
        }
        format_volume_range(range, None)
    } else if let Some(n) = meta.volume_number.or(meta.issue_number) {
        n.to_string()
    } else {
        return true;
    };
    let boundary = |c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '|');
    rest.match_indices(&number).any(|(i, _)| {
        !rest[..i].ends_with(boundary) && !rest[i + number.len()..].starts_with(boundary)
    })
}

fn trusted(url: &str, hosts: &[&str]) -> Option<Url> {
    let url = Url::parse(url).ok()?;
    (url.scheme() == "https"
        && hosts.contains(&url.host_str()?)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn select_book(html: &str, meta: &ContentMetaData, unchecked: bool) -> Option<Url> {
    let page = Html::parse_document(html);
    let links =
        Selector::parse("a[data-ga-category='list_main'][data-action-label='cover']").unwrap();
    let images = Selector::parse("img[alt]").unwrap();
    let choice = page.select(&links).find_map(|link| {
        let title = link.select(&images).next()?.attr("alt")?;
        if !unchecked && !matches_title(title, meta) {
            return None;
        }
        trusted(link.attr("href")?, &["bookwalker.jp"]).filter(|url| url.path().starts_with("/de"))
    });
    choice
}

fn cover_url(html: &str) -> Option<Url> {
    let page = Html::parse_document(html);
    let selector = Selector::parse("meta[property='og:image']").unwrap();
    let image = page.select(&selector).next()?.attr("content")?;
    trusted(image, &["c.bookwalker.jp", "rimg.bookwalker.jp"])
}

fn save_image(path: &Path, data: &[u8]) -> Result<bool> {
    let ext = if data.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        anyhow::bail!("Invalid cover image format")
    };
    let mut temp = tempfile::Builder::new()
        .suffix(&format!(".{ext}"))
        .tempfile_in(parent_dir(path))?;
    temp.write_all(data)?;
    temp.flush()?;
    validate_image(temp.path())?;
    if has_cover(path)? {
        return Ok(false);
    }
    // A sidecar must remain readable by the same library readers as the book.
    let read_bits = fs::metadata(path)?.permissions().mode() & 0o044;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600 | read_bits))?;
    temp.persist_noclobber(path.with_extension(ext))?;
    Ok(true)
}

async fn download_with<F, Fut>(
    path: &Path,
    cleaned: &str,
    meta: &ContentMetaData,
    cfg: &SeriesFolderConfig,
    next: &mut Instant,
    mut get: F,
) -> Result<bool>
where
    F: FnMut(Url) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
{
    if cfg.offline || has_cover(path)? {
        return Ok(false);
    }
    let mut url = Url::parse("https://bookwalker.jp/search/")?;
    // np=1 lists individual books instead of grouping the entire series.
    url.query_pairs_mut()
        .append_pair("word", &query(cleaned, meta, cfg))
        .append_pair("np", "1");
    sleep_until(*next).await;
    *next = Instant::now() + Duration::from_secs(2);
    let results = String::from_utf8(get(url).await?)?;
    let Some(book) = select_book(&results, meta, cfg.no_cover_validate) else {
        tracing::info!("No matching cover for {}", path.display());
        return Ok(false);
    };
    let detail = String::from_utf8(get(book).await?)?;
    let image = cover_url(&detail).context("No trusted cover URL in book detail")?;
    save_image(path, &get(image).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;
    use std::{future::ready, process::Command};

    const RESULTS: &str = r#"
      <a href="https://bookwalker.jp/de-unrelated/" data-ga-category="related" data-action-label="cover"><img alt="見本 2"></a>
      <a href="https://bookwalker.jp/de-other/" data-ga-category="list_main" data-action-label="cover"><img alt="見本 12"></a>
      <a href="https://bookwalker.jp/de-right/" data-ga-category="list_main" data-action-label="cover"><img alt="見本（２）"></a>
    "#;

    fn config() -> SeriesFolderConfig {
        ResolvedConfig::from_yaml_str(
            "seriesFolders: [{seriesRoot: books}]",
            "config.yml",
            &Default::default(),
        )
        .unwrap()
        .series_folders
        .remove(0)
    }

    fn metadata() -> ContentMetaData {
        ContentMetaData {
            series_name: Some("見本".into()),
            authors: vec!["著者".into()],
            volume_number: Some(2),
            ..Default::default()
        }
    }

    #[test]
    fn exact_volume_skips_similar_numbers_and_recommendations() {
        let mut meta = metadata();
        for title in ["見本12", "見本20", "見本2.5", "見本1-2", "別冊 2"] {
            assert!(!matches_title(title, &meta), "{title}");
        }
        assert_eq!(
            select_book(RESULTS, &meta, false).unwrap().path(),
            "/de-right/"
        );
        assert_eq!(
            select_book(RESULTS, &meta, true).unwrap().path(),
            "/de-other/"
        );
        meta.series_name = Some("見本2".into());
        assert!(!matches_title("見本２ (3)", &meta));
    }

    #[test]
    fn double_issue_requires_both_slots_and_the_year() {
        let mut meta = metadata();
        meta.publish_year = Some(2020);
        meta.volume_range = crate::series_finder::sanitize_volumes("21-22").unwrap().2;
        assert!(matches_title("見本 ２０２０年２１・２２合併号", &meta));
        assert!(!matches_title("見本 ２０２１年２１・２２合併号", &meta));
        assert!(!matches_title("見本 2020年21号", &meta));
        assert!(!matches_title("見本 2020年22号", &meta));
    }

    #[test]
    fn search_and_image_urls_stay_on_the_provider() {
        for url in [
            "https://c.bookwalker.jp.example.invalid/cover",
            "http://c.bookwalker.jp/cover",
            "https://bookwalker.jp@invalid.example/cover",
            "file:///outside",
        ] {
            assert!(cover_url(&format!(r#"<meta property="og:image" content="{url}">"#)).is_none());
        }
        assert!(select_book(
            &RESULTS.replace("bookwalker.jp", "example.invalid"),
            &metadata(),
            true
        )
        .is_none());
    }

    #[tokio::test]
    async fn cover_search_uses_query_and_preserves_existing_images() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("例 [1].cbz");
        fs::write(&path, b"archive").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let mut cfg = config();
        let meta = metadata();
        assert_eq!(query("input.cbz", &meta, &cfg), "見本 著者 2");
        cfg.cover_query = Some("site:example.invalid 見本 & Example".into());
        let png = Command::new("convert")
            .args(["-size", "8x12", "xc:blue", "png:-"])
            .output()
            .unwrap()
            .stdout;
        let mut next = Instant::now();
        let mut calls = vec![];
        let saved = download_with(&path, "input.cbz", &meta, &cfg, &mut next, |url| {
            calls.push(url.clone());
            ready(Ok(match url.path() {
                "/search/" => RESULTS.as_bytes().to_vec(),
                "/de-right/" => {
                    br#"<meta property="og:image" content="https://c.bookwalker.jp/demo.jpg">"#
                        .to_vec()
                }
                "/demo.jpg" => png.clone(),
                _ => panic!("Unexpected request"),
            }))
        })
        .await
        .unwrap();
        assert!(saved);
        assert_eq!(
            fs::metadata(path.with_extension("png"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].query_pairs().next().unwrap().1, "見本 & Example 2");
        assert_eq!(fs::read(path.with_extension("png")).unwrap(), png);
        for offline in [false, true] {
            if offline {
                fs::remove_file(path.with_extension("png")).unwrap();
            }
            cfg.offline = offline;
            let got = download_with(&path, "input.cbz", &meta, &cfg, &mut next, |_| {
                ready(Err(anyhow::anyhow!("unexpected network use")))
            })
            .await
            .unwrap();
            assert!(!got);
        }
    }

    #[test]
    fn bad_image_leaves_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Example.cbz");
        assert!(save_image(&path, b"html").is_err());
        assert!(save_image(&path, b"\xff\xd8\xffbroken").is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

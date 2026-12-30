use crate::series_finder::validate_pattern;
use crate::utils::{get_clean_path, get_local_date};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    pub fn as_vec(&self) -> Vec<String> {
        match self {
            StringOrVec::One(s) => vec![s.clone()],
            StringOrVec::Many(v) => v.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KomgaConfig {
    pub base_url: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    #[serde(default)]
    pub censor_tag: Vec<String>,
    #[serde(default = "default_komga_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_komga_timeout_secs() -> u64 {
    15
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentMetaDefaults {
    #[serde(rename = "languageISO")]
    pub language_iso: Option<String>,
    pub manga: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultSeriesFolderSettings {
    #[serde(default)]
    pub title_naming_conventions: Vec<String>,
    #[serde(default)]
    pub output_naming_conventions: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultsConfig {
    #[serde(default)]
    pub series_folders: DefaultSeriesFolderSettings,
    #[serde(default)]
    pub content_meta_data: ContentMetaDefaults,
    #[serde(default)]
    pub files_to_allow: Vec<String>,
    #[serde(default)]
    pub files_to_delete: Option<Vec<String>>,
    #[serde(default)]
    pub files_to_delete_with_extensions: Vec<String>,
    #[serde(default)]
    pub junk_to_filter: Vec<String>,
    pub volume_number_zero_padding: Option<usize>,
    pub issue_number_zero_padding: Option<usize>,
    #[serde(default)]
    pub split_authors_by: Vec<String>,
    pub join_authors_by: Option<String>,
    pub convert_to_webp: Option<bool>,
    #[serde(default)]
    pub sub_chapter_keywords: HashMap<String, Vec<String>>,
    pub komga: Option<KomgaConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSeriesFolderConfig {
    pub series_root: String,
    #[serde(default)]
    pub queue_folders: Vec<String>,
    pub maintenance_folder: Option<String>,
    #[serde(default)]
    pub folder_patterns: Vec<String>,
    #[serde(default)]
    pub file_patterns: Vec<String>,
    #[serde(default)]
    pub title_naming_conventions: Vec<String>,
    #[serde(default)]
    pub output_naming_conventions: Vec<String>,
    #[serde(default)]
    pub split_authors_by: Vec<String>,
    pub join_authors_by: Option<String>,
    pub should_download_cover: Option<bool>,
    pub offline: Option<bool>,
    pub convert_to_webp: Option<bool>,
    pub volume_number_zero_padding: Option<usize>,
    pub issue_number_zero_padding: Option<usize>,
    #[serde(default)]
    pub series_mapping: HashMap<String, StringOrVec>,
    #[serde(default)]
    pub junk_to_filter: Vec<String>,
    #[serde(default)]
    pub files_to_allow: Vec<String>,
    #[serde(default)]
    pub files_to_delete: Vec<String>,
    #[serde(default)]
    pub files_to_delete_with_extensions: Vec<String>,
    #[serde(default)]
    pub sub_chapter_keywords: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawConfigFile {
    #[serde(default)]
    pub series_folders: Vec<RawSeriesFolderConfig>,
    #[serde(default)]
    pub defaults: DefaultsConfig,
}

#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    pub offline: Option<bool>,
    pub should_download_cover: Option<bool>,
    pub cover_path: Option<String>,
    pub cover_query: Option<String>,
    pub no_cover_validate: bool,
    pub upscale: bool,
    pub trim_white_space: bool,
    pub split_pages: bool,
    pub komga_base_url: Option<String>,
    pub komga_username: Option<String>,
    pub komga_password: Option<String>,
}

/// Resolved per-series-folder configuration after merging `defaults` and CLI overrides.
#[derive(Debug, Clone)]
pub struct SeriesFolderConfig {
    pub series_root: String,
    pub queue_folders: Vec<String>,
    pub maintenance_root: String,
    pub folder_patterns: Vec<String>,
    pub file_patterns: Vec<String>,
    pub title_naming_conventions: Vec<String>,
    pub output_naming_conventions: Vec<String>,
    pub split_authors_by: Vec<String>,
    pub join_authors_by: String,
    pub should_download_cover: bool,
    pub offline: bool,
    pub convert_to_webp: bool,
    pub volume_number_zero_padding: usize,
    pub issue_number_zero_padding: usize,
    pub series_mapping: HashMap<String, Vec<String>>,
    pub junk_to_filter: Vec<String>,
    pub files_to_allow: Vec<String>,
    pub files_to_delete: Vec<String>,
    pub files_to_delete_with_extensions: Vec<String>,
    pub sub_chapter_keywords: HashMap<u32, Vec<String>>,
    pub language_iso: String,
    pub manga: String,
    pub upscale: bool,
    pub trim_white_space: bool,
    pub split_pages: bool,
    pub cover_query: Option<String>,
    pub no_cover_validate: bool,
}

#[derive(Debug, Clone)]
pub struct QueueFolderConfig {
    pub queue_path: String,
    pub maintenance_folder: String,
    pub series: SeriesFolderConfig,
}

#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub config_file: String,
    pub series_folders: Vec<SeriesFolderConfig>,
    pub queue_folders: Vec<QueueFolderConfig>,
    pub komga: Option<KomgaConfig>,
    pub cover_path: Option<String>,
}

fn concat_unique(mut base: Vec<String>, extra: Vec<String>) -> Vec<String> {
    for item in extra {
        if !base.contains(&item) {
            base.push(item);
        }
    }
    base
}

impl ResolvedConfig {
    pub fn load(config_file: &str, overrides: &CliOverrides) -> Result<Self> {
        let clean_path = get_clean_path(config_file);
        let content = fs::read_to_string(Path::new(&clean_path))
            .with_context(|| format!("Failed to read config file: {clean_path}"))?;
        Self::from_yaml_str(&content, &clean_path, overrides)
    }

    pub fn from_yaml_str(
        yaml: &str,
        config_file: &str,
        overrides: &CliOverrides,
    ) -> Result<Self> {
        let raw: RawConfigFile =
            serde_yaml::from_str(yaml).context("Failed to parse ComicEater YAML config")?;
        if raw.series_folders.is_empty() {
            anyhow::bail!("Config must define at least one entry in `seriesFolders`");
        }

        let defaults = &raw.defaults;
        let run_stamp = get_local_date(true);
        let mut series_folders = Vec::with_capacity(raw.series_folders.len());
        let mut queue_folders = Vec::new();

        for raw_sf in raw.series_folders {
            let mut series_root = get_clean_path(&raw_sf.series_root);
            if !series_root.ends_with('/') {
                series_root.push('/');
            }
            let maintenance_root = raw_sf
                .maintenance_folder
                .as_deref()
                .map(get_clean_path)
                .unwrap_or_default();

            let q_paths: Vec<String> = raw_sf
                .queue_folders
                .iter()
                .map(|q| {
                    let mut p = get_clean_path(q);
                    if !p.ends_with('/') {
                        p.push('/');
                    }
                    p
                })
                .collect();

            let title_naming_conventions = concat_unique(
                raw_sf.title_naming_conventions,
                defaults.series_folders.title_naming_conventions.clone(),
            );
            let output_naming_conventions = concat_unique(
                raw_sf.output_naming_conventions,
                defaults.series_folders.output_naming_conventions.clone(),
            );
            let split_authors_by = concat_unique(
                raw_sf.split_authors_by,
                defaults.split_authors_by.clone(),
            );
            let junk_to_filter =
                concat_unique(raw_sf.junk_to_filter, defaults.junk_to_filter.clone());
            let files_to_allow =
                concat_unique(raw_sf.files_to_allow, defaults.files_to_allow.clone());
            let files_to_delete = concat_unique(
                raw_sf.files_to_delete,
                defaults.files_to_delete.clone().unwrap_or_default(),
            );
            let files_to_delete_with_extensions = concat_unique(
                raw_sf.files_to_delete_with_extensions,
                defaults.files_to_delete_with_extensions.clone(),
            );

            let mut sub_chapter_keywords: HashMap<u32, Vec<String>> = HashMap::new();
            for (k, v) in &defaults.sub_chapter_keywords {
                if let Ok(num) = k.parse::<u32>() {
                    sub_chapter_keywords.insert(num, v.clone());
                }
            }
            for (k, v) in &raw_sf.sub_chapter_keywords {
                if let Ok(num) = k.parse::<u32>() {
                    sub_chapter_keywords.insert(num, v.clone());
                }
            }

            let series_mapping: HashMap<String, Vec<String>> = raw_sf
                .series_mapping
                .into_iter()
                .map(|(k, v)| (k, v.as_vec()))
                .collect();

            let sf = SeriesFolderConfig {
                series_root,
                queue_folders: q_paths.clone(),
                maintenance_root: maintenance_root.clone(),
                folder_patterns: raw_sf.folder_patterns,
                file_patterns: raw_sf.file_patterns,
                title_naming_conventions,
                output_naming_conventions,
                split_authors_by,
                join_authors_by: raw_sf
                    .join_authors_by
                    .or_else(|| defaults.join_authors_by.clone())
                    .unwrap_or_else(|| "・".to_string()),
                should_download_cover: overrides
                    .should_download_cover
                    .or(raw_sf.should_download_cover)
                    .unwrap_or(false),
                offline: overrides.offline.or(raw_sf.offline).unwrap_or(false),
                convert_to_webp: raw_sf
                    .convert_to_webp
                    .or(defaults.convert_to_webp)
                    .unwrap_or(false),
                volume_number_zero_padding: raw_sf
                    .volume_number_zero_padding
                    .or(defaults.volume_number_zero_padding)
                    .unwrap_or(2),
                issue_number_zero_padding: raw_sf
                    .issue_number_zero_padding
                    .or(defaults.issue_number_zero_padding)
                    .unwrap_or(2),
                series_mapping,
                junk_to_filter,
                files_to_allow,
                files_to_delete,
                files_to_delete_with_extensions,
                sub_chapter_keywords,
                language_iso: defaults
                    .content_meta_data
                    .language_iso
                    .clone()
                    .unwrap_or_else(|| "ja".to_string()),
                manga: defaults
                    .content_meta_data
                    .manga
                    .clone()
                    .unwrap_or_else(|| "YesAndRightToLeft".to_string()),
                upscale: overrides.upscale,
                trim_white_space: overrides.trim_white_space,
                split_pages: overrides.split_pages,
                cover_query: overrides.cover_query.clone(),
                no_cover_validate: overrides.no_cover_validate,
            };

            for q in q_paths {
                let m_folder = if maintenance_root.is_empty() {
                    q.clone()
                } else {
                    format!("{}/{run_stamp}/", maintenance_root.trim_end_matches('/'))
                };
                queue_folders.push(QueueFolderConfig {
                    queue_path: q,
                    maintenance_folder: m_folder,
                    series: sf.clone(),
                });
            }

            series_folders.push(sf);
        }

        let komga = defaults.komga.clone().map(|mut k| {
            if let Some(ref url) = overrides.komga_base_url {
                k.base_url = Some(url.clone());
            }
            if let Some(ref user) = overrides.komga_username {
                k.username = Some(user.clone());
            }
            if let Some(ref pass) = overrides.komga_password {
                k.password = Some(pass.clone());
            }
            k
        });

        let resolved = Self {
            config_file: config_file.to_string(),
            series_folders,
            queue_folders,
            komga,
            cover_path: overrides.cover_path.clone(),
        };
        Ok(resolved)
    }

    /// Validate all regex & template patterns up front, returning every invalid pattern with context.
    pub fn validate_patterns(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for (idx, sf) in self.series_folders.iter().enumerate() {
            for pat in &sf.folder_patterns {
                if let Err(e) = validate_pattern(pat) {
                    errors.push(format!("seriesFolders[{idx}].folderPatterns `{pat}`: {e}"));
                }
            }
            for pat in &sf.file_patterns {
                if let Err(e) = validate_pattern(pat) {
                    errors.push(format!("seriesFolders[{idx}].filePatterns `{pat}`: {e}"));
                }
            }
        }
        errors
    }
}

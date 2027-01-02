use crate::series_finder::ContentMetaData;
use crate::utils::get_local_date;
use chrono::Utc;
use serde::{Deserialize, Serialize};

pub const CUSTOM_META_FILE_NAME: &str = "ComicEater.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub action: String,
    pub date: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComicEaterMetaFile {
    #[serde(flatten)]
    pub content: ContentMetaData,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

impl ComicEaterMetaFile {
    pub fn record_action(&mut self, action: impl Into<String>) {
        self.history.push(HistoryEntry {
            action: action.into(),
            date: get_local_date(true),
            timestamp: Utc::now().timestamp_millis(),
        });
    }
}

/// Update ZIP-based comics on a copy. Preserve unknown legacy JSON fields and
/// history entries without serializing runtime configuration or credentials.
pub fn write_metadata(
    path: &std::path::Path,
    cfg: &crate::config::SeriesFolderConfig,
    root: &str,
) -> anyhow::Result<()> {
    use crate::archive::{extract_single_file, list_archive_contents, validate_archive};
    use crate::format::{apply_template, build_file_template_vars, remove_junk};
    use crate::series_finder::get_local_metadata;
    use anyhow::{ensure, Context};
    use serde_json::{Map, Value};
    use std::{fs, process::Command};
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    ensure!(
        matches!(ext.as_str(), "cbz" | "zip"),
        "Metadata requires a CBZ or ZIP archive"
    );
    validate_archive(path)?;
    let tmp = tempfile::tempdir_in(path.parent().context("Missing archive parent")?)?;
    let staged = tmp.path().join("update.zip");
    fs::copy(path, &staged)?;
    let staged = staged.canonicalize()?;
    let mut data = Map::new();
    if list_archive_contents(path)?
        .iter()
        .any(|n| n == CUSTOM_META_FILE_NAME)
    {
        let existing = extract_single_file(path, CUSTOM_META_FILE_NAME, tmp.path())?;
        let bytes = fs::read(existing)?;
        match serde_json::from_slice(&bytes) {
            Ok(Value::Object(map)) => data = map,
            _ => tracing::warn!(
                "Replacing malformed embedded metadata for {}",
                path.display()
            ),
        }
    }
    let relative = path.strip_prefix(root).unwrap_or(path);
    let cleaned = remove_junk(&relative.to_string_lossy(), &cfg.junk_to_filter);
    let local = get_local_metadata(&cleaned, "./", cfg)?;
    let mut change = ComicEaterMetaFile::default();
    change.record_action("Set Meta Data");
    let mut history = match data.remove("history") {
        Some(Value::Array(entries)) => entries,
        _ => vec![],
    };
    history.push(serde_json::to_value(&change.history[0])?);
    data.insert("history".into(), Value::Array(history));
    data.remove("volumeRange");
    if let Value::Object(fields) = serde_json::to_value(&local)? {
        data.extend(fields);
    }
    let merged = serde_json::from_value(Value::Object(data.clone())).unwrap_or(local);
    let vars = build_file_template_vars(
        &merged,
        &cfg.series_root,
        &cleaned,
        cfg.volume_number_zero_padding,
        cfg.issue_number_zero_padding,
        &cfg.join_authors_by,
    );
    let title = cfg
        .title_naming_conventions
        .iter()
        .find_map(|t| apply_template(t, &vars))
        .or_else(|| vars.get("fileName").cloned());
    let xml = crate::comic_info::render_comic_info_xml(&merged, title.as_deref())?;
    fs::write(tmp.path().join("ComicInfo.xml"), xml)?;
    fs::write(
        tmp.path().join(CUSTOM_META_FILE_NAME),
        serde_json::to_vec_pretty(&data)?,
    )?;
    let status = Command::new("7z")
        .current_dir(tmp.path())
        .args(["a", "-tzip", "-mx=0", "-spd", "--"])
        .arg(&staged)
        .args([CUSTOM_META_FILE_NAME, "ComicInfo.xml"])
        .output()?;
    ensure!(
        status.status.success(),
        "Metadata write failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    validate_archive(&staged)?;
    fs::rename(staged, path)?;
    Ok(())
}

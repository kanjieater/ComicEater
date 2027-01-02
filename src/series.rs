use crate::anilist::AnilistClient;
use crate::archive::move_with_dupe_fallback;
use crate::config::QueueFolderConfig;
use crate::format::{build_file_template_vars, get_output_file_path, remove_junk};
use crate::series_finder::{get_local_metadata, ContentMetaData};
use crate::utils::prefer_native;
use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

#[derive(Debug, Clone)]
pub struct IdentifiedArchive {
    pub archive_path: PathBuf,
    pub cleaned_archive_path: String,
    pub metadata: ContentMetaData,
    pub output_file_path: PathBuf,
}

fn enhancements(cfg: &QueueFolderConfig) -> Vec<&'static str> {
    [
        (cfg.series.trim_white_space, "trimWhiteSpace"),
        (cfg.series.upscale, "upscale"),
        (cfg.series.split_pages, "splitPages"),
    ]
    .into_iter()
    .filter_map(|(enabled, name)| enabled.then_some(name))
    .collect()
}

pub fn identify_archive(
    archive_path: &Path,
    qcfg: &QueueFolderConfig,
    root_for_relative: &str,
) -> Result<IdentifiedArchive> {
    let relative = archive_path
        .strip_prefix(root_for_relative)
        .unwrap_or(archive_path);
    let cleaned_relative = remove_junk(&relative.to_string_lossy(), &qcfg.series.junk_to_filter);
    let cleaned = Path::new(root_for_relative)
        .join(cleaned_relative.trim_start_matches("./"))
        .to_string_lossy()
        .into_owned();
    let metadata = get_local_metadata(&cleaned, root_for_relative, &qcfg.series)?;
    let vars = build_file_template_vars(
        &metadata,
        &qcfg.series.series_root,
        &cleaned,
        qcfg.series.volume_number_zero_padding,
        qcfg.series.issue_number_zero_padding,
        &qcfg.series.join_authors_by,
    );
    let output_str = get_output_file_path(
        &qcfg.series.output_naming_conventions,
        &vars,
        &cleaned,
        &enhancements(qcfg),
    )?;
    Ok(IdentifiedArchive {
        archive_path: archive_path.to_path_buf(),
        cleaned_archive_path: cleaned,
        metadata,
        output_file_path: PathBuf::from(output_str),
    })
}

/// Mirror `getUnityMap`/`unifySeriesResults` in legacy `lib/series.js`:
/// when multiple archives share a split-pack / subfolder under `root_for_relative`,
/// unify their `series_name` via `prefer_native` (unless explicitly overridden by `seriesMapping`)
/// and recompute output paths so all volumes of a pack land in the same series folder.
pub fn unify_series(
    items: &mut [IdentifiedArchive],
    qcfg: &QueueFolderConfig,
    root_for_relative: &str,
) {
    let root = Path::new(root_for_relative);
    let mut group_names: HashMap<PathBuf, String> = HashMap::new();
    let mut group_counts: HashMap<PathBuf, usize> = HashMap::new();

    for item in items.iter() {
        let Ok(rel) = item.archive_path.strip_prefix(root) else {
            continue;
        };
        let Some(parent) = rel.parent().filter(|p| !p.as_os_str().is_empty()) else {
            continue;
        };
        let top = parent.to_path_buf();
        *group_counts.entry(top.clone()).or_insert(0) += 1;
        if item.metadata.series_name_override == Some(true) {
            continue;
        }
        let Some(candidate) = item
            .metadata
            .series_name
            .as_deref()
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        group_names
            .entry(top)
            .and_modify(|existing| {
                if let Some(chosen) = prefer_native(
                    Some(existing.as_str()),
                    Some(candidate),
                    &qcfg.series.language_iso,
                ) {
                    *existing = chosen;
                }
            })
            .or_insert_with(|| candidate.to_string());
    }

    for item in items.iter_mut() {
        if item.metadata.series_name_override == Some(true) {
            continue;
        }
        let Ok(rel) = item.archive_path.strip_prefix(root) else {
            continue;
        };
        let Some(parent) = rel.parent().filter(|p| !p.as_os_str().is_empty()) else {
            continue;
        };
        if group_counts.get(parent).copied().unwrap_or(0) < 2 {
            continue;
        }
        let Some(unified) = group_names.get(parent) else {
            continue;
        };
        if item.metadata.series_name.as_deref() == Some(unified.as_str()) {
            continue;
        }
        item.metadata.series_name = Some(unified.clone());
        let vars = build_file_template_vars(
            &item.metadata,
            &qcfg.series.series_root,
            &item.cleaned_archive_path,
            qcfg.series.volume_number_zero_padding,
            qcfg.series.issue_number_zero_padding,
            &qcfg.series.join_authors_by,
        );
        if let Ok(new_out) = get_output_file_path(
            &qcfg.series.output_naming_conventions,
            &vars,
            &item.cleaned_archive_path,
            &enhancements(qcfg),
        ) {
            item.output_file_path = PathBuf::from(new_out);
        }
    }
}

pub async fn enrich_with_anilist(
    items: &mut [IdentifiedArchive],
    qcfg: &QueueFolderConfig,
) -> Result<()> {
    if qcfg.series.offline {
        info!(
            "Offline mode active for `{}`; skipping AniList lookups",
            qcfg.series.series_root
        );
        return Ok(());
    }
    let client = AnilistClient::new()?;
    let mut cache: HashMap<String, ContentMetaData> = HashMap::new();

    for item in items.iter_mut() {
        let Some(query) = item.metadata.series_name.clone() else {
            continue;
        };
        if item.metadata.series_name_override == Some(true) {
            continue;
        }
        let remote = if let Some(cached) = cache.get(&query) {
            cached.clone()
        } else {
            match client.lookup_manga(&query, &qcfg.series.language_iso).await {
                Ok(data) => {
                    cache.insert(query.clone(), data.clone());
                    data
                }
                Err(e) => {
                    warn!("AniList lookup failed for `{query}`: {e}");
                    continue;
                }
            }
        };
        item.metadata.merge_from(&remote);
        let vars = build_file_template_vars(
            &item.metadata,
            &qcfg.series.series_root,
            &item.cleaned_archive_path,
            qcfg.series.volume_number_zero_padding,
            qcfg.series.issue_number_zero_padding,
            &qcfg.series.join_authors_by,
        );
        if let Ok(new_out) = get_output_file_path(
            &qcfg.series.output_naming_conventions,
            &vars,
            &item.cleaned_archive_path,
            &enhancements(qcfg),
        ) {
            item.output_file_path = PathBuf::from(new_out);
        }
    }
    Ok(())
}

pub fn move_identified_archives(
    items: &[IdentifiedArchive],
    maintenance_folder: &Path,
) -> Vec<Result<PathBuf>> {
    items
        .iter()
        .map(|item| {
            info!(
                "Moving `{}` -> `{}`",
                item.archive_path.display(),
                item.output_file_path.display()
            );
            move_with_dupe_fallback(
                &item.archive_path,
                &item.output_file_path,
                maintenance_folder,
            )
        })
        .collect()
}

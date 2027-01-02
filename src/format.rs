use crate::series_finder::{ContentMetaData, VolumeEntry};
use crate::utils::{
    clamp_filename_bytes, get_path_data, normalize_nfc, replace_all_insensitive, zero_pad,
};
use anyhow::{anyhow, Result};
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

pub fn join_by(items: &[String], delim: &str) -> String {
    items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(delim)
}

pub fn remove_html(value: &str) -> String {
    static HTML_RE: OnceLock<Regex> = OnceLock::new();
    let re = HTML_RE.get_or_init(|| Regex::new(r"<[^>]*>?").unwrap());
    re.replace_all(value, "").into_owned()
}

pub fn format_volume_range(range: &[VolumeEntry], zero_pad_width: Option<usize>) -> String {
    range
        .iter()
        .map(|v| {
            let num = match zero_pad_width {
                Some(w) => zero_pad(v.volume_number, w),
                None => v.volume_number.to_string(),
            };
            match &v.volume_variant {
                Some(var) => format!("{num}{var}"),
                None => num,
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Convert full-width ASCII (`\u{FF01}`..=`\u{FF5E}`) and NFKC equivalents, then NFC-normalize
/// so macOS NFD combining dakuten/handakuten match cleanly.
pub fn convert_from_half_full_width(input: &str) -> String {
    let nfkc: String = input.nfkc().collect();
    let mapped: String = nfkc
        .chars()
        .map(|ch| {
            let code = ch as u32;
            if (0xFF01..=0xFF5E).contains(&code) {
                char::from_u32(code - 0xFEE0).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect();
    normalize_nfc(&mapped)
}

pub fn convert_spaces(input: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let re = WS_RE.get_or_init(|| Regex::new(r"\s").unwrap());
    re.replace_all(input, " ").into_owned()
}

/// Mirrors `cleanFilePath` in `lib/format.js`:
/// - leading `_` -> `00000` (cover sort preservation)
/// - `/_` -> `/00000`
/// - other `_` -> space
pub fn clean_file_path(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    let chars: Vec<char> = input.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if i == 0 || chars[i - 1] == '/' {
                out.push_str("00000");
            } else {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn clean_file_name(normalized_input: &str) -> String {
    let had_trailing_slash = normalized_input.ends_with('/') && normalized_input.len() > 1;
    let if_empty = "empty";
    let pd = get_path_data(normalized_input);
    let d = pd.dir.trim();
    let d = if d.is_empty() { if_empty } else { d };
    let mut f = pd
        .file_name
        .trim()
        .trim_start_matches('.')
        .trim()
        .to_string();
    if f.is_empty() {
        f = if_empty.to_string();
    }
    let clean_d = d
        .split('/')
        .map(|sub| sub.trim())
        .collect::<Vec<_>>()
        .join("/");
    let mut result = if clean_d == "/" {
        format!("/{f}{}", pd.ext)
    } else {
        format!("{clean_d}/{f}{}", pd.ext)
    };
    if had_trailing_slash && !result.ends_with('/') {
        result.push('/');
    }
    result
}

/// Strip configured junk substrings, normalize spaces & full/half-width & NFC, and clean path segments.
pub fn remove_junk(input: &str, junk_to_filter: &[String]) -> String {
    let was_absolute = input.starts_with('/');
    let had_trailing_slash = input.ends_with('/') && input.len() > 1;
    let mut cleaned = input.to_string();
    let filter_underscore = junk_to_filter.iter().any(|j| j == "_");
    let filter_double_space = junk_to_filter.iter().any(|j| j == "  ");

    if filter_underscore {
        cleaned = clean_file_path(&cleaned);
    }
    // Collapse input spaces first. A literal double-space rule later in
    // the list can also remove a gap left by an earlier tag.
    if filter_double_space {
        static MULTI_SPACE: OnceLock<Regex> = OnceLock::new();
        let re = MULTI_SPACE.get_or_init(|| Regex::new(r" +").unwrap());
        cleaned = re.replace_all(&cleaned, " ").into_owned();
    }
    if cleaned.contains('／') {
        cleaned = replace_all_insensitive(&cleaned, "／", "・");
    }
    for text in junk_to_filter {
        if text == "_" {
            continue;
        }
        cleaned = replace_all_insensitive(&cleaned, text, "");
    }
    cleaned = convert_spaces(&cleaned);
    cleaned = convert_from_half_full_width(&cleaned);
    // Collapse empty segments left when an entire directory name was stripped as junk,
    // without ever turning a relative path into an absolute path.
    let segments: Vec<&str> = cleaned
        .split('/')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let mut rebuilt = if was_absolute {
        format!("/{}", segments.join("/"))
    } else {
        segments.join("/")
    };
    if had_trailing_slash && !rebuilt.is_empty() && !rebuilt.ends_with('/') {
        rebuilt.push('/');
    }
    clean_file_name(&rebuilt)
}

pub fn apply_template(template: &str, data: &HashMap<String, String>) -> Option<String> {
    static TPL_RE: OnceLock<Regex> = OnceLock::new();
    let re = TPL_RE.get_or_init(|| Regex::new(r"\{\{(.*?)\}\}").unwrap());
    let mut output = String::new();
    let mut end = 0;
    for cap in re.captures_iter(template) {
        let token = cap.get(0)?;
        output.push_str(&template[end..token.start()]);
        output.push_str(data.get(&cap[1])?);
        end = token.end();
    }
    output.push_str(&template[end..]);
    Some(output)
}

/// Build template key-value map for output path formatting.
pub fn build_file_template_vars(
    meta: &ContentMetaData,
    series_root: &str,
    cleaned_archive_path: &str,
    volume_zero_pad: usize,
    issue_zero_pad: usize,
    join_authors_by: &str,
) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    let pd = get_path_data(cleaned_archive_path);
    vars.insert("seriesRoot".to_string(), series_root.to_string());
    vars.insert("fileName".to_string(), pd.file_name);

    if let Some(ref s) = meta.series_name {
        vars.insert("seriesName".to_string(), s.clone());
    }
    if let Some(v) = meta.volume_number {
        vars.insert("volumeNumber".to_string(), zero_pad(v, volume_zero_pad));
    }
    if let Some(ref vv) = meta.volume_variant {
        vars.insert("volumeVariant".to_string(), vv.clone());
    }
    if let Some(ref vr) = meta.volume_range {
        vars.insert(
            "volumeRange".to_string(),
            format_volume_range(vr, Some(volume_zero_pad)),
        );
    }
    if let Some(sc) = meta.sub_chapter {
        vars.insert("subChapter".to_string(), sc.to_string());
    }
    if let Some(issue) = meta.issue_number {
        vars.insert("issueNumber".to_string(), zero_pad(issue, issue_zero_pad));
    }
    if let Some(tv) = meta.total_volumes {
        vars.insert("totalVolumes".to_string(), tv.to_string());
    }
    if let Some(py) = meta.publish_year {
        vars.insert("publishYear".to_string(), py.to_string());
    }
    if !meta.authors.is_empty() {
        vars.insert(
            "authors".to_string(),
            join_by(&meta.authors, join_authors_by),
        );
    }
    if let Some(ref p) = meta.publisher {
        vars.insert("publisher".to_string(), p.clone());
    }
    for (key, value) in [
        ("publishMonth", meta.publish_month),
        ("publishDay", meta.publish_day),
    ] {
        if let Some(number) = value {
            vars.insert(key.into(), number.to_string());
        }
    }
    for (key, value) in &mut vars {
        if key != "seriesRoot" {
            *value = value.replace(['/', '\\'], "・");
        }
    }
    vars
}

pub fn get_output_file_path(
    output_naming_conventions: &[String],
    vars: &HashMap<String, String>,
    cleaned_archive_path: &str,
    enhancements: &[&str],
) -> Result<String> {
    let pd = get_path_data(cleaned_archive_path);
    let mut matched = None;
    for convention in output_naming_conventions {
        if let Some(rendered) = apply_template(convention, vars) {
            matched = Some(rendered);
            break;
        }
    }
    let base = matched.ok_or_else(|| {
        anyhow!("A matching output naming convention wasn't found for: \"{cleaned_archive_path}\"")
    })?;
    let enh = if enhancements.is_empty() {
        String::new()
    } else {
        format!("-{}", enhancements.join("-"))
    };
    let raw_full = format!("{base}{enh}{}", pd.ext);
    anyhow::ensure!(
        !raw_full.split('/').any(|part| part == ".."),
        "Parent directory in output path"
    );
    let out_pd = get_path_data(&raw_full);
    let safe_name = clamp_filename_bytes(&out_pd.file_name, &out_pd.ext);
    if out_pd.dir == "." {
        Ok(safe_name)
    } else if out_pd.dir == "/" {
        Ok(format!("/{safe_name}"))
    } else {
        let dir = out_pd
            .dir
            .split('/')
            .map(|name| clamp_filename_bytes(name, ""))
            .collect::<Vec<_>>()
            .join("/");
        Ok(format!("{}/{safe_name}", dir.trim_end_matches('/')))
    }
}

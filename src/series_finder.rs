use crate::config::SeriesFolderConfig;
use crate::format::apply_template;
use crate::utils::{prefer_native, RuleCache};
use anyhow::{anyhow, Result};
use fancy_regex::Regex as FancyRegex;
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

pub const REGEX_HEADER: &str = "regex:";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VolumeEntry {
    pub volume_number: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_variant: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ContentMetaData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_name_override: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_number: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_variant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_range: Option<Vec<VolumeEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_chapter: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_number: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_volumes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_year: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_month: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_day: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writer: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inker: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub penciller: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(rename = "languageISO", skip_serializing_if = "Option::is_none")]
    pub language_iso: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manga: Option<String>,
}

impl ContentMetaData {
    /// Two adjacent issue slots following a publication year form one double issue.
    pub fn issue_span(&self) -> Option<&[VolumeEntry]> {
        self.publish_year?;
        self.volume_range
            .as_deref()
            .filter(|entries| matches!(entries, [a, b] if a.volume_number.checked_add(1) == Some(b.volume_number)))
    }

    pub fn is_empty(&self) -> bool {
        self.series_name.is_none()
            && self.volume_number.is_none()
            && self.sub_chapter.is_none()
            && self.issue_number.is_none()
            && self.total_volumes.is_none()
            && self.publish_year.is_none()
            && self.authors.is_empty()
            && self.publisher.is_none()
    }

    pub fn merge_from(&mut self, other: &ContentMetaData) {
        if other.series_name.is_some() {
            self.series_name = other.series_name.clone();
        }
        if other.series_name_override.is_some() {
            self.series_name_override = other.series_name_override;
        }
        if other.volume_number.is_some() {
            self.volume_number = other.volume_number;
        }
        if other.volume_variant.is_some() {
            self.volume_variant = other.volume_variant.clone();
        }
        if other.volume_range.is_some() {
            self.volume_range = other.volume_range.clone();
        }
        if other.sub_chapter.is_some() {
            self.sub_chapter = other.sub_chapter;
        }
        if other.issue_number.is_some() {
            self.issue_number = other.issue_number;
        }
        if other.total_volumes.is_some() {
            self.total_volumes = other.total_volumes;
        }
        if other.publish_year.is_some() {
            self.publish_year = other.publish_year;
        }
        if other.publish_month.is_some() {
            self.publish_month = other.publish_month;
        }
        if other.publish_day.is_some() {
            self.publish_day = other.publish_day;
        }
        if !other.authors.is_empty() {
            self.authors = other.authors.clone();
        }
        if !other.writer.is_empty() {
            self.writer = other.writer.clone();
        }
        if !other.inker.is_empty() {
            self.inker = other.inker.clone();
        }
        if !other.penciller.is_empty() {
            self.penciller = other.penciller.clone();
        }
        if !other.genres.is_empty() {
            self.genres = other.genres.clone();
        }
        if other.description.is_some() {
            self.description = other.description.clone();
        }
        if other.status.is_some() {
            self.status = other.status.clone();
        }
        if other.publisher.is_some() {
            self.publisher = other.publisher.clone();
        }
        if other.language_iso.is_some() {
            self.language_iso = other.language_iso.clone();
        }
        if other.manga.is_some() {
            self.manga = other.manga.clone();
        }
    }
}

pub fn sanitize_authors(authors: &str, split_authors_by: &[String]) -> Vec<String> {
    let delims: String = split_authors_by.concat();
    if delims.is_empty() {
        return vec![authors.to_string()];
    }
    thread_local! { static AUTHOR_SPLITS: RuleCache<Regex> = RuleCache::default(); }
    let Some(re) = AUTHOR_SPLITS.with(|cache| {
        cache.get(&delims, |d| {
            let escaped = regex::escape(d);
            Regex::new(&format!("(?i)[{escaped}]")).ok()
        })
    }) else {
        return vec![authors.to_string()];
    };
    // Keep the original fields for metadata and mapping. Only trim when formatting.
    re.split(authors).map(str::to_owned).collect()
}

/// Parse volume string (e.g. `v01w-02s`, `01w`, `01-13`, `13c`, `v04b (1)`).
pub fn sanitize_volumes(volume: &str) -> Result<(u32, Option<String>, Option<Vec<VolumeEntry>>)> {
    sanitize_volumes_with_context(volume, false)
}

fn sanitize_volumes_with_context(
    volume: &str,
    has_publish_year: bool,
) -> Result<(u32, Option<String>, Option<Vec<VolumeEntry>>)> {
    // A dated issue uses both numbers in the legacy range naming template.
    // Only accept the date as the whole capture, never from a release note.
    static DATED_ISSUE: OnceLock<Regex> = OnceLock::new();
    let dated_issue = DATED_ISSUE
        .get_or_init(|| Regex::new(r"^[0-9]{1,2}月[0-9]{1,2}日(?:増刊|合併)?号?$").unwrap())
        .is_match(volume.trim());
    static VOL_RE: OnceLock<FancyRegex> = OnceLock::new();
    let re =
        VOL_RE.get_or_init(|| FancyRegex::new(r"[0-9]+(?:[A-Za-z_](?![A-Za-z0-9_]))?").unwrap());

    let mut entries: Vec<VolumeEntry> = Vec::new();
    let mut end = 0;
    for m in re.find_iter(volume) {
        let m = m?;
        let raw_gap = &volume[end..m.start()];
        let gap = raw_gap.trim();
        let token = m.as_str();
        let last = token.chars().last().unwrap();
        let (num, variant) = if last.is_ascii_alphabetic() || last == '_' {
            (
                token[..token.len() - 1].parse::<u32>()?,
                Some(last.to_string()),
            )
        } else {
            (token.parse::<u32>()?, None)
        };
        if end > 0 && !dated_issue {
            let explicit_sep = matches!(
                gap,
                "・" | "-" | "–" | "—" | "~" | "〜" | "～" | "ー" | "to"
            ) || (gap == "+"
                && entries.last().is_some_and(|prev| prev.volume_number < 1000)
                && num < 1000);
            // Magazines commonly use underscore/space between issue numbers (e.g. `2023-06_07` -> `06 07`).
            // Only accept whitespace separation for short issue tokens without trailing units or author text.
            let trailing = volume[m.end()..].trim();
            let digit_len = token.chars().take_while(|c| c.is_ascii_digit()).count();
            let trailing_is_tag = trailing.is_empty()
                || matches!(
                    trailing.to_ascii_lowercase().as_str(),
                    "fix" | "hq" | "complete" | "dc" | "incomplete" | "complete dc"
                );
            let magazine_space_sep = has_publish_year
                && !raw_gap.is_empty()
                && gap.is_empty()
                && digit_len <= 2
                && num <= 53
                && !volume[m.end()..].starts_with(|c: char| c.is_ascii_alphabetic())
                && trailing_is_tag;
            if !explicit_sep && !magazine_space_sep {
                break;
            }
        }
        // Legacy templates can capture arbitrary prefixes, including the title
        // in a magazine name with no separator before the issue number.
        end = m.end();
        entries.push(VolumeEntry {
            volume_number: num,
            volume_variant: variant,
        });
    }
    if entries.is_empty() {
        return Err(anyhow!("No volume number found in `{volume}`"));
    }
    entries.sort_by_key(|e| e.volume_number);
    let first = entries[0].clone();
    let range = if entries.len() > 1 && entries.iter().any(|e| e != &entries[0]) {
        Some(entries)
    } else {
        None
    };
    Ok((first.volume_number, first.volume_variant, range))
}

fn sanitize_number(text: &str) -> Result<u32> {
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    let re = NUM_RE.get_or_init(|| Regex::new(r"\d+").unwrap());
    let m = re
        .find(text)
        .ok_or_else(|| anyhow!("No digits found in `{text}`"))?;
    Ok(m.as_str().parse::<u32>()?)
}

fn sanitize_text(text: &str) -> String {
    text.trim().replace('_', " ").trim().to_string()
}

pub fn get_sub_chapter_from_keywords(
    keywords_map: &HashMap<u32, Vec<String>>,
    archive_path: &str,
) -> Option<u32> {
    let mut keys: Vec<u32> = keywords_map.keys().copied().collect();
    keys.sort_unstable();
    for sub in keys {
        if let Some(words) = keywords_map.get(&sub) {
            if words.iter().any(|w| archive_path.contains(w.as_str())) {
                return Some(sub);
            }
        }
    }
    None
}

pub fn map_glob_to_regex_str(s: &str) -> String {
    let mut r = s.replace("/**/*", "/(?:.*)");
    r = r.replace("**/*", "(?:.*)/");
    r = r.replace("/**/", "/(?:.*)/");
    r = r.replace("/*", "/(?:.*)");
    r = r.replace("*/", "(?:.*)/");
    format!("^{r}$")
}

type TemplateKeys = (Vec<(String, String)>, Vec<String>);
pub fn extract_template_keys(pattern: &str) -> Result<TemplateKeys> {
    static TPL_RE: OnceLock<Regex> = OnceLock::new();
    static GROUP_RE: OnceLock<Regex> = OnceLock::new();
    let matches: Vec<(String, String)> = if pattern.starts_with(REGEX_HEADER) {
        let re = GROUP_RE.get_or_init(|| Regex::new(r"\(\?<([A-Za-z_][A-Za-z_0-9]*)>").unwrap());
        re.captures_iter(pattern)
            .map(|c| (c[0].to_string(), c[1].to_string()))
            .collect()
    } else {
        let re = TPL_RE.get_or_init(|| Regex::new(r"\{\{(.+?)\}\}").unwrap());
        re.captures_iter(pattern)
            .map(|c| (c[0].to_string(), c[1].to_string()))
            .collect()
    };

    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for (_, k) in &matches {
        anyhow::ensure!(seen.insert(k.clone()), "Duplicate capture group: {k}");
        unique.push(k.clone());
    }
    if unique.is_empty() {
        return Err(anyhow!("No template keys were found in `{pattern}`"));
    }
    Ok((matches, unique))
}

pub fn compile_pattern(pattern: &str) -> Result<(FancyRegex, Vec<String>)> {
    let (all_matches, unique_keys) = extract_template_keys(pattern)?;
    if let Some(raw_re) = pattern.strip_prefix(REGEX_HEADER) {
        let compiled =
            FancyRegex::new(raw_re).map_err(|e| anyhow!("Invalid custom regex `{raw_re}`: {e}"))?;
        return Ok((compiled, unique_keys));
    }

    // Escape special regex chars matching JS escapeChars(patternTemplate, [')', '(', '[', ']', ',', '.'])
    let mut escaped = pattern.to_string();
    for ch in [')', '(', '[', ']', ',', '.'] {
        escaped = escaped.replace(ch, &format!("\\{ch}"));
    }

    let mut reg_str = escaped;
    for (full_match, key) in &all_matches {
        let bridge_re = Regex::new(&format!(
            r"(?P<offset>.*?)\{{\{{{}\}}\}}(?P<bridge>.*?)\{{\{{",
            regex::escape(key)
        ))
        .unwrap();
        let capture_style = if key == "publishYear"
            && (pattern.contains("{{publishYear}}-{{volumeNumber}}")
                || pattern.contains("{{publishYear}}年{{volumeNumber}}"))
        {
            // A greedy year would consume the first issue of a double issue or an
            // embedded parenthesized release date (e.g. `2025年38号(2025年8月20日発売号)`).
            "(?:[0-9]{4}|[^/]*)".to_string()
        } else if let Some(cap) = bridge_re.captures(&reg_str) {
            let bridge = &cap["bridge"];
            if bridge.contains(' ') {
                // Undo pre-escaping before escaping character-class metacharacters
                // (`\`, `[`, `]`, `-`, `^`) so `[...]`, `-`, and leading `^` stay literal.
                let raw_bridge = bridge
                    .replace("\\)", ")")
                    .replace("\\(", "(")
                    .replace("\\[", "[")
                    .replace("\\]", "]")
                    .replace("\\,", ",")
                    .replace("\\.", ".");
                let mut safe_bridge = String::with_capacity(raw_bridge.len());
                for c in raw_bridge.chars() {
                    if matches!(c, '\\' | '[' | ']' | '-' | '^') {
                        safe_bridge.push('\\');
                    }
                    safe_bridge.push(c);
                }
                format!("(?:[{safe_bridge}]|[^/]?)+")
            } else {
                "(?:[^/]?)+".to_string()
            }
        } else {
            "(?:[^/]?)+".to_string()
        };
        let named = format!("(?<{key}>{capture_style})");
        reg_str = reg_str.replacen(full_match, &named, 1);
    }

    let final_re_str = map_glob_to_regex_str(&reg_str);
    let compiled = FancyRegex::new(&final_re_str)
        .map_err(|e| anyhow!("Invalid compiled template regex `{final_re_str}`: {e}"))?;
    Ok((compiled, unique_keys))
}

pub fn validate_pattern(pattern: &str) -> Result<()> {
    let _ = compile_pattern(pattern)?;
    Ok(())
}

// A catch-all volume template can receive the entire issue (with or without a
// title prefix or trailing release tag) when only a fallback template matches.
// Never match a parenthesized or bracketed release date like `(2019年10月12日発売)`.
fn year_and_issue(value: &str) -> Option<(u32, &str)> {
    static YEAR_ISSUE: OnceLock<Regex> = OnceLock::new();
    let issue = YEAR_ISSUE.get_or_init(|| {
        Regex::new(
            r"(?:^|[^0-9(\[（【])([12][0-9]{3})年([0-9]{1,3}(?:月(?:[0-9]{1,2}日(?:増刊)?)?|[・\-–—~〜～ー][0-9]{1,3}(?:合併)?)?(?:合併|増刊)?号)",
        )
        .unwrap()
    });
    let parts = issue.captures(value.trim())?;
    Some((parts[1].parse().ok()?, parts.get(2)?.as_str()))
}

// Recover when a lazy regex split a title at an interior parenthesized number
// (e.g. `Title(30代)Continuation(11)` or `Title(26)Sub 1`), folding the prefix
// back into `seriesName` and returning the real terminal volume token.
fn recover_mid_title_paren(value: &str) -> Option<(&str, &str)> {
    static MID_TITLE_PAREN: OnceLock<Regex> = OnceLock::new();
    let re = MID_TITLE_PAREN.get_or_init(|| {
        Regex::new(
            r"^([0-9]+[^()]*\)[^\s].*?)(?:\s*\(([0-9]+(?:\.[0-9]+)?[A-Za-z_]?)\)|\s+([0-9]+(?:\.[0-9]+)?[A-Za-z_]?))\s*$",
        )
        .unwrap()
    });
    let caps = re.captures(value)?;
    let continuation = caps.get(1)?.as_str().trim_end();
    let real_vol = caps.get(2).or_else(|| caps.get(3))?.as_str();
    Some((continuation, real_vol))
}

fn sanitize_groups(
    groups: &HashMap<String, String>,
    split_authors_by: &[String],
    vol_preceded_by_open_paren: bool,
) -> Result<ContentMetaData> {
    static TRAILING_SINGLE_VOL: OnceLock<Regex> = OnceLock::new();
    let trailing_single = TRAILING_SINGLE_VOL
        .get_or_init(|| Regex::new(r"-\s*第([0-9]+)(?:\.([0-9]+))?巻\s*$").unwrap());
    static DECIMAL_VOL: OnceLock<Regex> = OnceLock::new();
    let decimal_vol =
        DECIMAL_VOL.get_or_init(|| Regex::new(r"^([0-9]+)\.([0-9]+)(?:\)|$|\s|巻|話)").unwrap());

    let mut meta = ContentMetaData::default();
    let mut recovered_title_tail: Option<String> = None;
    let has_publish_year = groups.contains_key("publishYear");
    let has_explicit_sub_chapter = groups.contains_key("subChapter");
    for (key, value) in groups {
        match key.as_str() {
            "seriesName" => {
                let s = sanitize_text(value);
                if !s.is_empty() {
                    meta.series_name = Some(s);
                }
            }
            "authors" => {
                let list = sanitize_authors(value, split_authors_by);
                if !list.is_empty() {
                    meta.writer = list.clone();
                    meta.authors = list;
                }
            }
            "volumeNumber" => {
                // Check for a trailing single-volume override appended to a pack range
                // (e.g. `v01-02 - 第01巻` or `vol 01-10] 第04巻 - 第04巻`).
                let mut effective = value.as_str();
                if vol_preceded_by_open_paren && groups.contains_key("seriesName") {
                    if let Some((tail, real_vol)) = recover_mid_title_paren(effective) {
                        recovered_title_tail = Some(tail.to_string());
                        effective = real_vol;
                    }
                }

                if let Some(caps) = trailing_single.captures(effective) {
                    meta.volume_number = Some(caps[1].parse()?);
                    if !has_explicit_sub_chapter {
                        if let Some(sub) = caps.get(2) {
                            meta.sub_chapter = Some(sub.as_str().parse()?);
                        }
                    }
                } else if let Some(caps) = decimal_vol.captures(effective.trim()) {
                    meta.volume_number = Some(caps[1].parse()?);
                    if !has_explicit_sub_chapter {
                        meta.sub_chapter = Some(caps[2].parse()?);
                    }
                } else {
                    let volume = if has_publish_year {
                        effective
                    } else if let Some((year, issue)) = year_and_issue(effective) {
                        meta.publish_year = Some(year);
                        issue
                    } else {
                        effective
                    };
                    let (num, variant, range) = sanitize_volumes_with_context(
                        volume,
                        has_publish_year || meta.publish_year.is_some(),
                    )?;
                    meta.volume_number = Some(num);
                    meta.volume_variant = variant;
                    meta.volume_range = range;
                }
            }
            "subChapter" => {
                meta.sub_chapter = Some(sanitize_number(value)?);
            }
            "issueNumber" => {
                meta.issue_number = Some(sanitize_number(value)?);
            }
            "totalVolumes" => {
                meta.total_volumes = Some(sanitize_number(value)?);
            }
            "publishYear" => {
                meta.publish_year = Some(sanitize_number(value)?);
            }
            "publishMonth" => meta.publish_month = Some(sanitize_number(value)?),
            "publishDay" => meta.publish_day = Some(sanitize_number(value)?),
            "publisher" => {
                let s = sanitize_text(value);
                if !s.is_empty() {
                    meta.publisher = Some(s);
                }
            }
            // junk / notes are intentionally ignored during metadata sanitization
            _ => {}
        }
    }
    if let (Some(tail), Some(series)) = (recovered_title_tail, meta.series_name.as_mut()) {
        series.push('(');
        series.push_str(&sanitize_text(&tail));
    }
    Ok(meta)
}

pub fn get_file_metadata(
    archive_path: &str,
    patterns: &[String],
    split_authors_by: &[String],
    sub_chapter_keywords: &HashMap<u32, Vec<String>>,
) -> ContentMetaData {
    let mut content_meta = ContentMetaData::default();
    for pat in patterns {
        thread_local! { static PATTERNS: RuleCache<(FancyRegex, Vec<String>)> = RuleCache::default(); }
        let Some(compiled) = PATTERNS.with(|cache| cache.get(pat, |p| compile_pattern(p).ok()))
        else {
            continue;
        };
        let (re, unique_keys) = compiled.as_ref();
        let Ok(Some(caps)) = re.captures(archive_path) else {
            continue;
        };
        let mut groups = HashMap::new();
        let mut all_present = true;
        for key in unique_keys {
            if let Some(m) = caps.name(key) {
                groups.insert(key.clone(), m.as_str().to_string());
            } else {
                all_present = false;
                break;
            }
        }
        if !all_present {
            continue;
        }
        let vol_preceded_by_open_paren = caps
            .name("volumeNumber")
            .is_some_and(|m| m.start() > 0 && archive_path.as_bytes()[m.start() - 1] == b'(');
        if let Ok(sanitized) =
            sanitize_groups(&groups, split_authors_by, vol_preceded_by_open_paren)
        {
            if !sanitized.is_empty() {
                content_meta = sanitized;
                break;
            }
        }
    }

    // A broad date/author template can absorb a terminal "(2)" or "!2"
    // into the title. Only split explicit suffixes, never digits inside a title.
    if !content_meta.authors.is_empty() && content_meta.volume_number.is_none() {
        static SUFFIX: OnceLock<Regex> = OnceLock::new();
        let suffix = SUFFIX
            .get_or_init(|| Regex::new(r"^(?:(.+?)\s*\(([0-9]+)\)|(.+[!?])([0-9]+))$").unwrap());
        if let Some(caps) = content_meta
            .series_name
            .as_deref()
            .and_then(|name| suffix.captures(name))
        {
            let (title, number) = if caps.get(1).is_some() {
                (&caps[1], &caps[2])
            } else {
                (&caps[3], &caps[4])
            };
            if let Ok(n) = number.parse() {
                content_meta.volume_number = Some(n);
                content_meta.series_name = Some(title.trim().to_owned());
            }
        }
    }
    // Some patterns capture chapter suffixes in notes or the volume itself.
    // Skip when a magazine pattern captured publishYear without a volumeNumber.
    static CHAPTER: OnceLock<Regex> = OnceLock::new();
    let chapter = CHAPTER.get_or_init(|| {
        Regex::new(r"第([0-9]+)(?:[.]([0-9]+)[話回巻]|[話回]-?([0-9]+)|[話回])").unwrap()
    });
    if content_meta.publish_year.is_none() || content_meta.volume_number.is_some() {
        if let Some(caps) = chapter.captures(archive_path.split('/').next().unwrap_or_default()) {
            if let Ok(n) = caps[1].parse::<u32>() {
                if content_meta.volume_number.is_none_or(|v| v == n) {
                    content_meta.volume_number = Some(n);
                    if let Some(sub) = caps.get(2).or_else(|| caps.get(3)) {
                        content_meta.sub_chapter = sub.as_str().parse().ok();
                    }
                }
            }
        }
    }
    if let Some(sub) = get_sub_chapter_from_keywords(sub_chapter_keywords, archive_path) {
        content_meta.sub_chapter = Some(sub);
    }

    content_meta
}

pub fn get_folder_metadata(
    archive_dir_fragment: &str,
    folder_patterns: &[String],
    split_authors_by: &[String],
    sub_chapter_keywords: &HashMap<u32, Vec<String>>,
) -> Result<ContentMetaData> {
    for pat in folder_patterns {
        if pat.starts_with(REGEX_HEADER) {
            continue;
        }
        if !pat.ends_with('/') && !pat.ends_with('*') {
            return Err(anyhow!(
                "Folder Pattern must end in a / or a *. This pattern does not: {pat}"
            ));
        }
        if pat.starts_with('/') {
            return Err(anyhow!(
                "Folder Pattern must not start with / as it begins from the queueFolder. This pattern does: {pat}"
            ));
        }
    }
    Ok(get_file_metadata(
        archive_dir_fragment,
        folder_patterns,
        split_authors_by,
        sub_chapter_keywords,
    ))
}

pub fn map_series(
    file_name: &str,
    file_meta: &ContentMetaData,
    folder_meta: &ContentMetaData,
    mapping: &IndexMap<String, Vec<String>>,
) -> Option<String> {
    if mapping.is_empty() {
        return None;
    }
    // Object spread in the legacy matcher lets a file field shadow the
    // corresponding folder field. Aliases can match any remaining field.
    let mut vars = HashMap::from([("fileName".to_string(), file_name.to_string())]);
    for meta in [folder_meta, file_meta] {
        if let serde_json::Value::Object(fields) = serde_json::to_value(meta).ok()? {
            for (key, value) in fields {
                let text = match value {
                    serde_json::Value::String(s) => s,
                    serde_json::Value::Array(items) => items
                        .iter()
                        .map(|item| item.as_str().unwrap_or("[object Object]"))
                        .collect::<Vec<_>>()
                        .join(","),
                    other => other.to_string(),
                };
                vars.insert(key, text);
            }
        }
    }

    let values: Vec<_> = vars.values().map(|v| v.to_lowercase()).collect();
    // The first matching rule wins, including a rule that keeps the current name.
    let (desired, _) = mapping.iter().find(|(_, aliases)| {
        aliases.iter().any(|alias| {
            let alias = alias.to_lowercase();
            !alias.is_empty() && values.iter().any(|v| v.contains(&alias))
        })
    })?;
    let name = apply_template(desired, &vars).unwrap_or_else(|| desired.clone());
    (!name.is_empty() && Some(&name) != vars.get("seriesName")).then_some(name)
}

pub fn get_local_metadata(
    cleaned_archive_path: &str,
    root_path: &str,
    cfg: &SeriesFolderConfig,
) -> Result<ContentMetaData> {
    let pd = crate::utils::get_path_data(cleaned_archive_path);
    let dir_with_slash = format!("{}/", pd.dir.trim_end_matches('/'));
    let relative_folder = dir_with_slash
        .strip_prefix(root_path)
        .unwrap_or(&dir_with_slash);
    let relative_folder = relative_folder.trim_start_matches('/');

    let folder_meta = if !relative_folder.is_empty() {
        get_folder_metadata(
            relative_folder,
            &cfg.folder_patterns,
            &cfg.split_authors_by,
            &cfg.sub_chapter_keywords,
        )?
    } else {
        ContentMetaData::default()
    };

    let file_meta = get_file_metadata(
        &pd.file_name,
        &cfg.file_patterns,
        &cfg.split_authors_by,
        &cfg.sub_chapter_keywords,
    );

    let mut combined = ContentMetaData {
        language_iso: Some(cfg.language_iso.clone()),
        manga: Some(cfg.manga.clone()),
        ..Default::default()
    };
    combined.merge_from(&folder_meta);
    combined.merge_from(&file_meta);

    if combined.series_name.is_some() {
        combined.series_name = prefer_native(
            folder_meta.series_name.as_deref(),
            file_meta.series_name.as_deref(),
            &cfg.language_iso,
        );
    }
    if file_meta.volume_range.is_none() {
        combined.volume_range = None;
    }
    if let Some(mapped) = map_series(&pd.file_name, &file_meta, &folder_meta, &cfg.series_mapping) {
        combined.series_name = Some(mapped);
        combined.series_name_override = Some(true);
    }
    Ok(combined)
}

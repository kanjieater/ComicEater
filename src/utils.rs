use chrono::Local;
use regex::Regex;
use std::sync::OnceLock;
use std::{cell::RefCell, collections::HashMap, path::Path, rc::Rc};
use unicode_normalization::UnicodeNormalization;

pub const MAX_FILENAME_BYTES: usize = 255;

/// Normalize backslashes, WSL drive letters,
/// and collapse accidental duplicate slashes `//`.
pub fn get_clean_path(arg_path: &str) -> String {
    if arg_path.is_empty() {
        return String::new();
    }
    let mut normal = arg_path.replace('\\', "/");
    let bytes = normal.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = normal[2..].trim_start_matches('/');
        normal = if rest.is_empty() {
            format!("/mnt/{drive}")
        } else {
            format!("/mnt/{drive}/{rest}")
        };
    }
    // Collapse repeated slashes (fixes ENOENT / ENOTEMPTY from `//` in maintenance paths)
    let trailing_slash = normal.ends_with('/') && normal.len() > 1;
    let leading_slash = normal.starts_with('/');
    let parts: Vec<&str> = normal.split('/').filter(|s| !s.is_empty()).collect();
    let mut out = if leading_slash {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    };
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathData {
    pub dir: String,
    pub file_name: String,
    pub ext: String,
}

/// Mirrors Node's `path.dirname`, `path.basename(p, ext)`, `path.extname`.
pub fn get_path_data(archive_path: &str) -> PathData {
    let trimmed = archive_path.trim_end_matches('/');
    let path = Path::new(trimmed);
    let base = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Node's path.extname: dotfile like `.DS_Store` has NO extension
    let (file_name, ext) = if let Some(dot_idx) = base.rfind('.') {
        if dot_idx == 0 {
            (base.clone(), String::new())
        } else {
            (base[..dot_idx].to_string(), base[dot_idx..].to_string())
        }
    } else {
        (base.clone(), String::new())
    };

    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_string_lossy().into_owned(),
        _ => ".".to_string(),
    };

    PathData {
        dir,
        file_name,
        ext,
    }
}

pub fn zero_pad(num: u32, places: usize) -> String {
    if places == 0 {
        return num.to_string();
    }
    format!("{:0width$}", num, width = places)
}

/// Bound the per-thread working set when processing many different configs.
/// Only configuration expressions are keys, never archive names or page data.
pub(crate) struct RuleCache<T>(RefCell<HashMap<String, Rc<T>>>);
impl<T> Default for RuleCache<T> {
    fn default() -> Self {
        Self(RefCell::new(HashMap::new()))
    }
}
impl<T> RuleCache<T> {
    pub(crate) fn get(&self, key: &str, compile: impl FnOnce(&str) -> Option<T>) -> Option<Rc<T>> {
        let mut entries = self.0.borrow_mut();
        if let Some(entry) = entries.get(key) {
            return Some(entry.clone());
        }
        let entry = Rc::new(compile(key)?);
        if entries.len() >= 256 {
            entries.clear();
        }
        entries.insert(key.into(), entry.clone());
        Some(entry)
    }
}

pub fn replace_all_insensitive(original: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return original.to_string();
    }
    thread_local! { static LITERALS: RuleCache<Regex> = RuleCache::default(); }
    let re = LITERALS
        .with(|cache| {
            cache.get(needle, |text| {
                Regex::new(&format!("(?i){}", regex::escape(text))).ok()
            })
        })
        .expect("escaped literal regex is always valid");
    re.replace_all(original, replacement).into_owned()
}

pub fn is_japanese(s: &str) -> bool {
    static JP_RE: OnceLock<Regex> = OnceLock::new();
    let re = JP_RE.get_or_init(|| {
        Regex::new(r"[\u{4E00}-\u{9FFF}\u{3040}-\u{309F}ー\u{30A0}-\u{30FF}]+").unwrap()
    });
    re.is_match(s)
}

pub fn prefer_native(
    preferred: Option<&str>,
    second: Option<&str>,
    language: &str,
) -> Option<String> {
    match (preferred, second) {
        (None, None) => None,
        (None, Some(s)) => Some(s.to_string()),
        (Some(p), None) => Some(p.to_string()),
        (Some(p), Some(s)) => {
            let p_jp = is_japanese(p);
            let s_jp = is_japanese(s);
            if language == "ja" {
                if !p_jp && s_jp {
                    Some(s.to_string())
                } else {
                    Some(p.to_string())
                }
            } else if p_jp && !s_jp {
                Some(s.to_string())
            } else {
                Some(p.to_string())
            }
        }
    }
}

pub fn get_local_date(include_time: bool) -> String {
    let now = Local::now();
    if include_time {
        now.format("%m-%d-%Y-%H:%M:%S").to_string()
    } else {
        now.format("%m-%d-%Y").to_string()
    }
}

/// Detect macOS / Windows OS junk files that should be stripped rather than renamed.
pub fn is_os_junk(path: &Path) -> bool {
    for component in path.components() {
        let s = component.as_os_str().to_string_lossy();
        let lower = s.to_ascii_lowercase();
        if lower == "__macosx"
            || lower == ".ds_store"
            || lower == "thumbs.db"
            || lower == "desktop.ini"
            || s.starts_with("._")
        {
            return true;
        }
    }
    false
}

/// Guard against Linux 255-byte `ENAMETOOLONG` on filenames (e.g., anthologies with 20+ authors).
/// Truncates the stem on a valid UTF-8 char boundary while preserving the extension.
pub fn clamp_filename_bytes(file_name: &str, ext: &str) -> String {
    let full = format!("{file_name}{ext}");
    if full.len() <= MAX_FILENAME_BYTES {
        return full;
    }
    let ext_bytes = ext.len();
    let ellipsis = "…";
    let budget = MAX_FILENAME_BYTES
        .saturating_sub(ext_bytes)
        .saturating_sub(ellipsis.len());
    let mut end = 0;
    for (idx, ch) in file_name.char_indices() {
        if idx + ch.len_utf8() > budget {
            break;
        }
        end = idx + ch.len_utf8();
    }
    format!("{}{ellipsis}{ext}", file_name[..end].trim_end())
}

/// Normalize a path string to Unicode NFC (fixes macOS NFD dakuten/handakuten in filenames).
pub fn normalize_nfc(input: &str) -> String {
    input.nfc().collect()
}

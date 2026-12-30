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

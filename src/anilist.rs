use crate::series_finder::ContentMetaData;
use crate::utils::{normalize_nfc, prefer_native};
use anyhow::{anyhow, Result};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tokio::time::sleep;
use tracing::{info, warn};

const ANILIST_ENDPOINT: &str = "https://graphql.anilist.co";

const GET_DATA_QUERY: &str = r#"
query ($search: String) {
  Media (search: $search, type: MANGA, isAdult: false) {
    id
    title {
      romaji
      english
      native
    }
    genres
    description
    startDate {
      year
      month
      day
    }
    status
    staff {
      edges {
        id
        role
        node {
          name {
            full
            native
          }
        }
      }
    }
  }
}
"#;

#[derive(Debug, Deserialize)]
struct GraphQlResponse {
    data: Option<MediaWrapper>,
}

#[derive(Debug, Deserialize)]
struct MediaWrapper {
    #[serde(rename = "Media")]
    media: Option<AnilistMedia>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnilistMedia {
    title: Option<AnilistTitle>,
    genres: Option<Vec<String>>,
    description: Option<String>,
    start_date: Option<AnilistDate>,
    status: Option<String>,
    staff: Option<AnilistStaff>,
}

#[derive(Debug, Deserialize)]
struct AnilistTitle {
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnilistDate {
    year: Option<u32>,
    month: Option<u32>,
    day: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct AnilistStaff {
    edges: Option<Vec<AnilistStaffEdge>>,
}

#[derive(Debug, Deserialize)]
struct AnilistStaffEdge {
    role: Option<String>,
    node: Option<AnilistStaffNode>,
}

#[derive(Debug, Deserialize)]
struct AnilistStaffNode {
    name: Option<AnilistStaffName>,
}

#[derive(Debug, Deserialize)]
struct AnilistStaffName {
    full: Option<String>,
    native: Option<String>,
}

pub struct AnilistClient {
    http: Client,
    rate_limit_delay: Duration,
}

impl AnilistClient {
    pub fn new() -> Result<Self> {
        let http = Client::builder().timeout(Duration::from_secs(15)).build()?;
        Ok(Self {
            http,
            rate_limit_delay: Duration::from_millis(2500),
        })
    }

    pub async fn lookup_manga(&self, search: &str, language_iso: &str) -> Result<ContentMetaData> {
        let normalized = normalize_nfc(search);
        info!("Calling AniList for `{normalized}`");
        sleep(self.rate_limit_delay).await;

        let body = json!({
            "query": GET_DATA_QUERY,
            "variables": { "search": normalized }
        });

        let mut resp = self.http.post(ANILIST_ENDPOINT).json(&body).send().await?;
        if resp.status().as_u16() == 429 {
            warn!("AniList rate-limited (429); backing off 60s before retry");
            sleep(Duration::from_secs(60)).await;
            resp = self.http.post(ANILIST_ENDPOINT).json(&body).send().await?;
        }
        if !resp.status().is_success() {
            return Err(anyhow!("AniList returned HTTP {}", resp.status()));
        }

        let parsed: GraphQlResponse = resp.json().await?;
        let out = parsed.into_metadata(language_iso);
        info!(
            "AniList matched `{normalized}` -> `{}`",
            out.series_name.as_deref().unwrap_or("<none>")
        );
        Ok(out)
    }
}

fn nonempty(text: Option<&str>) -> Option<&str> {
    text.filter(|s| !s.is_empty())
}

impl GraphQlResponse {
    fn into_metadata(self, language_iso: &str) -> ContentMetaData {
        let Some(media) = self.data.and_then(|d| d.media) else {
            return ContentMetaData::default();
        };

        let mut out = ContentMetaData::default();
        if let Some(t) = media.title {
            let latin = nonempty(t.english.as_deref()).or(nonempty(t.romaji.as_deref()));
            if let Some(mut chosen) =
                prefer_native(nonempty(t.native.as_deref()), latin, language_iso)
            {
                if chosen.contains('/') {
                    chosen = chosen.replace('/', "・");
                }
                out.series_name = Some(chosen);
            }
        }
        if let Some(genres) = media.genres {
            out.genres = genres;
        }
        out.description = media.description;
        if let Some(sd) = media.start_date {
            out.publish_year = sd.year;
            out.publish_month = sd.month;
            out.publish_day = sd.day;
        }
        if let Some(status) = media.status {
            out.status = match status.as_str() {
                "FINISHED" => Some("ended".to_string()),
                "RELEASING" => Some("ongoing".to_string()),
                "CANCELLED" => Some("abandoned".to_string()),
                "HIATUS" => Some("hiatus".to_string()),
                _ => None,
            };
        }
        if let Some(edges) = media.staff.and_then(|s| s.edges) {
            for edge in edges {
                let Some(role) = edge.role else { continue };
                let Some(name_obj) = edge.node.and_then(|n| n.name) else {
                    continue;
                };
                let Some(chosen_name) = prefer_native(
                    nonempty(name_obj.native.as_deref()),
                    nonempty(name_obj.full.as_deref()),
                    language_iso,
                ) else {
                    continue;
                };
                match role.as_str() {
                    "Story" => {
                        out.writer.push(chosen_name.clone());
                        out.authors.push(chosen_name);
                    }
                    "Art" => {
                        out.inker.push(chosen_name.clone());
                        out.penciller.push(chosen_name.clone());
                        out.authors.push(chosen_name);
                    }
                    "Story & Art" => {
                        out.writer.push(chosen_name.clone());
                        out.inker.push(chosen_name.clone());
                        out.penciller.push(chosen_name.clone());
                        out.authors.push(chosen_name);
                    }
                    _ => {}
                }
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_match_legacy_metadata_in_both_languages() {
        // Synthetic responses passed through the legacy formatter with HTTP mocked.
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../tests/fixtures/anilist.json")).unwrap();
        for case in cases {
            let response: GraphQlResponse =
                serde_json::from_value(json!({"data":{"Media":case["media"]}})).unwrap();
            let result = response.into_metadata(case["language"].as_str().unwrap());
            assert_eq!(serde_json::to_value(result).unwrap(), case["expected"]);
        }
    }
}

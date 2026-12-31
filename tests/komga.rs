use comiceater::config::KomgaConfig;
use comiceater::komga::{match_censor_tag, parse_cover_offset, KomgaClient};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Write};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Debug, Clone)]
struct MockResponse {
    status: u16,
    body: String,
}

impl MockResponse {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            body: value.to_string(),
        }
    }
}

async fn spawn_mock_komga<F>(handler: F) -> (String, Arc<Mutex<Vec<RecordedRequest>>>)
where
    F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = Arc::clone(&recorded);
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let recorded = Arc::clone(&recorded_clone);
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    let n = match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };

                let header_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = header_str.split("\r\n");
                let request_line = lines.next().unwrap_or_default();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let target = parts.next().unwrap_or_default();
                let (path, query_str) = match target.split_once('?') {
                    Some((p, q)) => (p.to_string(), q),
                    None => (target.to_string(), ""),
                };
                let mut query = HashMap::new();
                for pair in query_str.split('&').filter(|s| !s.is_empty()) {
                    if let Some((k, v)) = pair.split_once('=') {
                        query.insert(k.to_string(), v.to_string());
                    }
                }
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let content_len: usize = headers
                    .get("content-length")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                while buf.len() - header_end < content_len {
                    let n = match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body = String::from_utf8_lossy(
                    &buf[header_end..header_end + content_len.min(buf.len() - header_end)],
                )
                .into_owned();

                let req = RecordedRequest {
                    method,
                    path,
                    query,
                    headers,
                    body,
                };
                let resp = handler(&req);
                recorded.lock().unwrap().push(req);

                let reason = match resp.status {
                    200 => "OK",
                    202 => "Accepted",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let wire = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.status,
                    reason,
                    resp.body.len(),
                    resp.body
                );
                let _ = stream.write_all(wire.as_bytes()).await;
            });
        }
    });

    (format!("http://{addr}"), recorded)
}

fn test_client(base_url: String) -> KomgaClient {
    KomgaClient::from_config(&KomgaConfig {
        base_url: Some(base_url),
        username: Some("admin@example.com".into()),
        password: Some("secret".into()),
        censor_tag: vec!["censor".into()],
        timeout_secs: 5,
    })
    .unwrap()
}

fn sample_image(color: &str) -> Vec<u8> {
    let result = Command::new("convert")
        .args(["-size", "24x32", &format!("xc:{color}"), "png:-"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn make_cbz(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[tokio::test]
async fn get_by_tag_uses_komga_v2_post_list_endpoints_with_payload_auth_and_query() {
    let (base_url, requests) = spawn_mock_komga(|req| match (req.method.as_str(), req.path.as_str())
    {
        ("POST", "/api/v1/series/list") => MockResponse::json(
            200,
            json!({
                "content": [
                    { "id": "s1", "url": "/data/manga/SeriesA", "metadata": { "tags": ["censor"] } }
                ],
                "last": true,
                "totalPages": 1
            }),
        ),
        ("POST", "/api/v1/books/list") => MockResponse::json(
            200,
            json!({
                "content": [
                    { "id": "b1", "url": "/data/manga/SeriesB/vol1.cbz", "metadata": { "tags": ["censor-2"] } }
                ],
                "last": true,
                "totalPages": 1
            }),
        ),
        _ => MockResponse::json(404, json!({ "error": "unexpected route" })),
    })
    .await;

    let client = test_client(base_url);
    let result = client.get_by_tag("censor").await.unwrap();

    assert_eq!(result.series.len(), 1);
    assert_eq!(result.series[0].id, "s1");
    assert_eq!(result.series[0].url, "/data/manga/SeriesA");
    assert_eq!(result.books.len(), 1);
    assert_eq!(result.books[0].id, "b1");
    assert_eq!(result.books[0].url, "/data/manga/SeriesB/vol1.cbz");

    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);

    // Must never call deprecated GET /api/v1/series or GET /api/v1/books
    assert!(recorded.iter().all(|r| r.method == "POST"));
    assert_eq!(recorded[0].path, "/api/v1/series/list");
    assert_eq!(recorded[1].path, "/api/v1/books/list");

    for req in &recorded {
        assert_eq!(req.query.get("page").map(String::as_str), Some("0"));
        assert_eq!(req.query.get("size").map(String::as_str), Some("1000"));
        // Basic auth for "admin@example.com:secret"
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Basic YWRtaW5AZXhhbXBsZS5jb206c2VjcmV0")
        );
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body, json!({ "fullTextSearch": "tag:censor" }));
    }
}

#[tokio::test]
async fn get_by_tag_paginates_across_multiple_pages_and_stops_cleanly() {
    let (base_url, requests) = spawn_mock_komga(|req| {
        let page = req.query.get("page").map(String::as_str).unwrap_or("0");
        match (req.method.as_str(), req.path.as_str(), page) {
            // Paginated via `last` + `totalPages`
            ("POST", "/api/v1/series/list", "0") => MockResponse::json(
                200,
                json!({
                    "content": [
                        { "id": "s1", "url": "/data/Series1", "metadata": { "tags": ["censor"] } },
                        { "id": "s2", "url": "/data/Series2", "metadata": { "tags": ["censor"] } }
                    ],
                    "last": false,
                    "totalPages": 2
                }),
            ),
            ("POST", "/api/v1/series/list", "1") => MockResponse::json(
                200,
                json!({
                    "content": [
                        { "id": "s3", "url": "/data/Series3", "metadata": { "tags": ["censor-2"] } }
                    ],
                    "last": true,
                    "totalPages": 2
                }),
            ),
            // Paginated via `totalPages` alone (no `last` field)
            ("POST", "/api/v1/books/list", "0") => MockResponse::json(
                200,
                json!({
                    "content": [
                        { "id": "b1", "url": "/data/Book1.cbz", "metadata": { "tags": ["censor"] } },
                        { "id": "b2", "url": "/data/Book2.cbz", "metadata": { "tags": ["censor"] } }
                    ],
                    "totalPages": 2
                }),
            ),
            ("POST", "/api/v1/books/list", "1") => MockResponse::json(
                200,
                json!({
                    "content": [
                        { "id": "b3", "url": "/data/Book3.cbz", "metadata": { "tags": ["censor-3"] } }
                    ],
                    "totalPages": 2
                }),
            ),
            _ => MockResponse::json(500, json!({ "error": "unexpected page" })),
        }
    })
    .await;

    let client = test_client(base_url).with_page_size(2);
    let result = client.get_by_tag("censor").await.unwrap();

    let series_ids: Vec<&str> = result.series.iter().map(|s| s.id.as_str()).collect();
    let book_ids: Vec<&str> = result.books.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(series_ids, vec!["s1", "s2", "s3"]);
    assert_eq!(book_ids, vec!["b1", "b2", "b3"]);

    let recorded = requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[0].path, "/api/v1/series/list");
    assert_eq!(recorded[0].query.get("page").map(String::as_str), Some("0"));
    assert_eq!(recorded[0].query.get("size").map(String::as_str), Some("2"));
    assert_eq!(recorded[1].path, "/api/v1/series/list");
    assert_eq!(recorded[1].query.get("page").map(String::as_str), Some("1"));
    assert_eq!(recorded[2].path, "/api/v1/books/list");
    assert_eq!(recorded[2].query.get("page").map(String::as_str), Some("0"));
    assert_eq!(recorded[3].path, "/api/v1/books/list");
    assert_eq!(recorded[3].query.get("page").map(String::as_str), Some("1"));
}

#[tokio::test]
async fn get_by_tag_handles_minimal_unpaginated_payload_and_empty_pages() {
    let (base_url, requests) =
        spawn_mock_komga(|req| match (req.method.as_str(), req.path.as_str()) {
            // Minimal payload with neither `last` nor `totalPages`
            ("POST", "/api/v1/series/list") => MockResponse::json(
                200,
                json!({
                    "content": [
                        { "id": "s1", "url": "/data/SeriesA", "metadata": { "tags": ["censor"] } }
                    ]
                }),
            ),
            // Empty content with `last: false` must terminate instead of looping
            ("POST", "/api/v1/books/list") => MockResponse::json(
                200,
                json!({
                    "content": [],
                    "last": false,
                    "totalPages": 5
                }),
            ),
            _ => MockResponse::json(404, json!({})),
        })
        .await;

    let client = test_client(base_url);
    let result = client.get_by_tag("censor").await.unwrap();
    assert_eq!(result.series.len(), 1);
    assert!(result.books.is_empty());
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn get_by_tag_propagates_http_errors() {
    let (base_url, _) =
        spawn_mock_komga(|_| MockResponse::json(500, json!({ "error": "internal server error" })))
            .await;

    let client = test_client(base_url);
    let err = client.get_by_tag("censor").await.unwrap_err();
    assert!(err.to_string().contains("500"), "unexpected error: {err}");
}

#[tokio::test]
async fn handle_tagged_covers_filters_tags_and_processes_series_and_books() {
    let tmp = tempdir().unwrap();
    let series_a = tmp.path().join("SeriesA");
    let series_ignored = tmp.path().join("SeriesIgnored");
    let series_b = tmp.path().join("SeriesB");
    fs::create_dir_all(&series_a).unwrap();
    fs::create_dir_all(&series_ignored).unwrap();
    fs::create_dir_all(&series_b).unwrap();

    let red = sample_image("red");
    let blue = sample_image("blue");
    let cbz_bytes = make_cbz(&[("001.png", &red), ("002.png", &blue)]);

    let vol_a = series_a.join("vol1.cbz");
    let vol_ignored = series_ignored.join("vol1.cbz");
    let vol_b = series_b.join("vol1.cbz");
    fs::write(&vol_a, &cbz_bytes).unwrap();
    fs::write(&vol_ignored, &cbz_bytes).unwrap();
    fs::write(&vol_b, &cbz_bytes).unwrap();

    let series_a_str = series_a.to_string_lossy().into_owned();
    let series_ignored_str = series_ignored.to_string_lossy().into_owned();
    let vol_b_str = vol_b.to_string_lossy().into_owned();

    let (base_url, requests) = spawn_mock_komga(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/v1/series/list") => MockResponse::json(
            200,
            json!({
                "content": [
                    { "id": "s1", "url": series_a_str, "metadata": { "tags": ["censor"] } },
                    { "id": "s2", "url": series_ignored_str, "metadata": { "tags": ["uncensored", "censor-art"] } }
                ],
                "last": true,
                "totalPages": 1
            }),
        ),
        ("POST", "/api/v1/books/list") => MockResponse::json(
            200,
            json!({
                "content": [
                    { "id": "b1", "url": vol_b_str, "metadata": { "tags": ["uncensored", "censor-2"] } }
                ],
                "last": true,
                "totalPages": 1
            }),
        ),
        _ => MockResponse::json(404, json!({})),
    })
    .await;

    let client = test_client(base_url);
    let tmp_covers = tmp.path().join("tmp-covers");
    let processed = client.handle_tagged_covers(&tmp_covers).await.unwrap();

    assert_eq!(processed, 2);
    assert!(vol_a.with_extension("png").is_file());
    assert!(!vol_ignored.with_extension("png").exists());
    assert!(vol_b.with_extension("png").is_file());
    assert!(fs::read(vol_a.with_extension("png"))
        .unwrap()
        .starts_with(b"\x89PNG"));
    assert!(fs::read(vol_b.with_extension("png"))
        .unwrap()
        .starts_with(b"\x89PNG"));

    // Running again skips books that already have a PNG sidecar
    let second_run = client.handle_tagged_covers(&tmp_covers).await.unwrap();
    assert_eq!(second_run, 0);

    let recorded = requests.lock().unwrap().clone();
    assert!(recorded.iter().all(|r| r.method == "POST"
        && (r.path == "/api/v1/series/list" || r.path == "/api/v1/books/list")));
}

#[tokio::test]
async fn scan_matching_libraries_uses_non_deprecated_library_endpoints() {
    let (base_url, requests) =
        spawn_mock_komga(|req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/v1/libraries") => MockResponse::json(
                200,
                json!([
                    { "id": "lib1", "name": "Manga", "root": "/data/manga" },
                    { "id": "lib2", "name": "Magazines", "root": "/data/magazines" }
                ]),
            ),
            ("POST", "/api/v1/libraries/lib1/scan") | ("POST", "/api/v1/libraries/lib2/scan") => {
                MockResponse::json(202, json!({}))
            }
            _ => MockResponse::json(404, json!({})),
        })
        .await;

    let client = test_client(base_url);
    let scanned = client
        .scan_matching_libraries(&["/data/manga/SeriesA".to_string()])
        .await
        .unwrap();
    assert_eq!(scanned, 1);

    // Fallback: when no library root matches, scan all libraries
    let scanned_all = client
        .scan_matching_libraries(&["/data/unmatched".to_string()])
        .await
        .unwrap();
    assert_eq!(scanned_all, 2);

    let recorded = requests.lock().unwrap().clone();
    let paths: Vec<(&str, &str)> = recorded
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(
        paths,
        vec![
            ("GET", "/api/v1/libraries"),
            ("POST", "/api/v1/libraries/lib1/scan"),
            ("GET", "/api/v1/libraries"),
            ("POST", "/api/v1/libraries/lib1/scan"),
            ("POST", "/api/v1/libraries/lib2/scan"),
        ]
    );
}

#[test]
fn match_censor_tag_and_offset_ignore_false_positives() {
    assert_eq!(match_censor_tag(&["cover".into()], "cover"), Some(0));
    assert_eq!(match_censor_tag(&["cover-2".into()], "cover"), Some(2));
    assert_eq!(
        match_censor_tag(&["uncovered".into(), "cover-3".into()], "cover"),
        Some(3)
    );
    assert_eq!(
        match_censor_tag(&["cover-art".into(), "cover-4".into()], "cover"),
        Some(4)
    );
    assert_eq!(
        match_censor_tag(&["cover".into(), "cover-5".into()], "cover"),
        Some(5)
    );
    assert_eq!(match_censor_tag(&["uncovered".into()], "cover"), None);
    assert_eq!(match_censor_tag(&["cover-art".into()], "cover"), None);
    assert_eq!(match_censor_tag(&["cover".into()], ""), None);
    assert_eq!(
        parse_cover_offset(&["uncovered".into(), "cover-2".into()], "cover"),
        2
    );
}

#[tokio::test]
async fn book_level_tag_offset_takes_precedence_over_series_level_tag() {
    let tmp = tempdir().unwrap();
    let series_dir = tmp.path().join("SeriesOverride");
    fs::create_dir_all(&series_dir).unwrap();

    // Distinct dimensions so we can distinguish page 1 (24x32) vs page 2 (40x16)
    let page1 = sample_image("red");
    let page2 = Command::new("convert")
        .args(["-size", "40x16", "xc:blue", "png:-"])
        .output()
        .unwrap()
        .stdout;
    let cbz = make_cbz(&[("001.png", &page1), ("002.png", &page2)]);
    let vol1 = series_dir.join("vol1.cbz");
    let vol2 = series_dir.join("vol2.cbz");
    fs::write(&vol1, &cbz).unwrap();
    fs::write(&vol2, &cbz).unwrap();

    let series_dir_str = series_dir.to_string_lossy().into_owned();
    let vol2_str = vol2.to_string_lossy().into_owned();

    let (base_url, _) =
        spawn_mock_komga(move |req| match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/api/v1/series/list") => MockResponse::json(
                200,
                json!({
                    "content": [
                        { "id": "s1", "url": series_dir_str, "metadata": { "tags": ["censor"] } }
                    ],
                    "last": true
                }),
            ),
            ("POST", "/api/v1/books/list") => MockResponse::json(
                200,
                json!({
                    "content": [
                        { "id": "b2", "url": vol2_str, "metadata": { "tags": ["censor-2"] } }
                    ],
                    "last": true
                }),
            ),
            _ => MockResponse::json(404, json!({})),
        })
        .await;

    let client = test_client(base_url);
    let processed = client
        .handle_tagged_covers(&tmp.path().join("tmp-covers"))
        .await
        .unwrap();
    assert_eq!(processed, 2);

    let dim = |path: &std::path::Path| {
        let out = Command::new("identify")
            .args(["-format", "%wx%h"])
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    // vol1 inherits series `censor` (offset 0 -> page 1, 24x32)
    assert_eq!(dim(&vol1.with_extension("png")), "24x32");
    // vol2 overrides with book `censor-2` (offset 2 -> page 2, 40x16)
    assert_eq!(dim(&vol2.with_extension("png")), "40x16");
}

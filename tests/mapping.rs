use comiceater::config::ResolvedConfig;
use comiceater::series_finder::{map_series, ContentMetaData};

#[test]
fn mapping_uses_first_match_in_yaml_including_inherited_rules() {
    let config = ResolvedConfig::from_yaml_str(
        r#"
seriesFolders:
- seriesRoot: books
  seriesMapping:
    'Z週刊': ['見本誌', 'Weekly Demo']
    'A月刊': ['見本誌', 'Monthly Demo']
    'Z短': 'Star'
    'A長': ['Star Weekly']
    'Already': 'same'
    'Later': 'same'
    '作者 {{publishYear}}': '著者'
defaults:
  seriesFolders:
    seriesMapping:
      'A共通': '見本誌'
      'B共通': 'annual'
  seriesMapping:
    'A既定': 'annual'
"#,
        "config.yml",
        &Default::default(),
    )
    .unwrap();
    let rules = &config.series_folders[0].series_mapping;
    let empty = ContentMetaData::default();
    for (input, expected) in [
        ("見本誌", "Z週刊"),
        ("weekly demo", "Z週刊"),
        ("Monthly Demo", "A月刊"),
        ("STAR WEEKLY", "Z短"),
        ("annual", "B共通"),
    ] {
        assert_eq!(
            map_series(input, &empty, &empty, rules).as_deref(),
            Some(expected)
        );
    }

    let file = ContentMetaData {
        series_name: Some("Already".into()),
        authors: vec!["著者".into()],
        ..Default::default()
    };
    let folder = ContentMetaData {
        series_name: Some("見本誌".into()),
        publish_year: Some(2026),
        ..Default::default()
    };
    // A matching identity rule must stop the search. Shadowed folder titles
    // must not participate in either matching or template substitution.
    assert_eq!(map_series("same", &file, &folder, rules), None);
    assert_eq!(
        map_series("book", &file, &folder, rules).as_deref(),
        Some("作者 2026")
    );
}

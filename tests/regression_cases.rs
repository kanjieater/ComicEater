use comiceater::archive::{
    acquire_lock, clean_extracted_dir, fix_extracted_permissions, move_with_dupe_fallback,
    remove_empty_dirs,
};
use comiceater::comic_info::render_comic_info_xml;
use comiceater::config::{CliOverrides, ResolvedConfig};
use comiceater::format::{
    build_file_template_vars, convert_from_half_full_width, get_output_file_path, remove_junk,
};
use comiceater::komga::parse_cover_offset;
use comiceater::series::identify_archive;
use comiceater::series_finder::{
    compile_pattern, get_file_metadata, get_folder_metadata, map_glob_to_regex_str, map_series,
    sanitize_volumes, ContentMetaData, VolumeEntry,
};
use comiceater::utils::{clamp_filename_bytes, get_clean_path, is_os_junk, MAX_FILENAME_BYTES};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;

const SAMPLE_CONFIG_YAML: &str = include_str!("fixtures/ComicEater.sample.yml");

fn load_sample_config() -> ResolvedConfig {
    ResolvedConfig::from_yaml_str(
        SAMPLE_CONFIG_YAML,
        "/collection/ComicEater.yml",
        &CliOverrides::default(),
    )
    .expect("sample ComicEater.yml must parse cleanly")
}

// ============================================================================
// 1. Config parsing & pattern validation
// ============================================================================

#[test]
fn sample_config_parses_and_validates_all_patterns() {
    let cfg = load_sample_config();
    assert_eq!(cfg.series_folders.len(), 2);
    assert_eq!(cfg.series_folders[0].series_root, "/collection/シリーズ/");
    assert_eq!(cfg.series_folders[1].series_root, "/collection/雑誌/");
    assert!(cfg.series_folders[0].convert_to_webp);
    assert_eq!(cfg.series_folders[0].volume_number_zero_padding, 2);
    assert!(cfg.series_folders[1].offline);
    assert!(!cfg.series_folders[0].offline);

    let errs = cfg.validate_patterns();
    assert!(
        errs.is_empty(),
        "expected zero invalid patterns, got: {errs:?}"
    );
}

#[test]
fn windows_wsl_path_normalization_and_double_slash_cleanup() {
    assert_eq!(
        get_clean_path(&format!(r"{}:\Comics\ComicEater.yml", 'A')),
        format!("/mnt/{}/Comics/ComicEater.yml", 'a')
    );
    assert_eq!(
        get_clean_path("/queue//series maintenance//01-01-2026//file.cbz"),
        "/queue/series maintenance/01-01-2026/file.cbz"
    );
}

// ============================================================================
// 2. Upstream Jest parity tests (format.test.js & seriesFinder.test.js)
// ============================================================================

#[test]
fn upstream_format_output_file_path_parity() {
    let conventions = vec![
        "{{seriesRoot}}{{seriesName}}/[{{authors}}] {{seriesName}} - 第{{volumeNumber}}巻"
            .to_string(),
        "{{seriesRoot}}{{seriesName}}/{{seriesName}} - 第{{volumeNumber}}巻".to_string(),
    ];
    let meta = ContentMetaData {
        series_name: Some("SampleA".to_string()),
        volume_number: Some(1),
        authors: vec!["AuthorA".to_string()],
        ..Default::default()
    };
    let vars =
        build_file_template_vars(&meta, "/collection/series/", "SampleA v01.cbz", 2, 2, "・");
    let out = get_output_file_path(&conventions, &vars, "SampleA v01.cbz", &[]).unwrap();
    assert_eq!(
        out,
        "/collection/series/SampleA/[AuthorA] SampleA - 第01巻.cbz"
    );

    // Without authors, falls back to second convention
    let meta2 = ContentMetaData {
        series_name: Some("見本の空".to_string()),
        volume_number: Some(2),
        ..Default::default()
    };
    let vars2 = build_file_template_vars(&meta2, "/collection/series/", "見本の空.cbz", 0, 0, "・");
    let out2 = get_output_file_path(&conventions, &vars2, "見本の空.cbz", &[]).unwrap();
    assert_eq!(out2, "/collection/series/見本の空/見本の空 - 第2巻.cbz");
}

#[test]
fn upstream_series_finder_volume_variants_and_ranges() {
    let meta = get_file_metadata(
        "SampleB v01w-02s",
        &["{{seriesName}} {{volumeNumber}}".to_string()],
        &[],
        &HashMap::new(),
    );
    assert_eq!(meta.series_name.as_deref(), Some("SampleB"));
    assert_eq!(meta.volume_number, Some(1));
    assert_eq!(meta.volume_variant.as_deref(), Some("w"));
    assert_eq!(
        meta.volume_range,
        Some(vec![
            VolumeEntry {
                volume_number: 1,
                volume_variant: Some("w".to_string()),
            },
            VolumeEntry {
                volume_number: 2,
                volume_variant: Some("s".to_string()),
            },
        ])
    );

    let meta2 = get_file_metadata(
        "Sample Sample 01w",
        &["{{seriesName}} {{volumeNumber}}".to_string()],
        &[],
        &HashMap::new(),
    );
    assert_eq!(meta2.series_name.as_deref(), Some("Sample Sample"));
    assert_eq!(meta2.volume_number, Some(1));
    assert_eq!(meta2.volume_variant.as_deref(), Some("w"));
}

#[test]
fn upstream_glob_and_multi_author_splitting() {
    assert_eq!(
        map_glob_to_regex_str("/**/[a]/**/*"),
        r"^/(?:.*)/[a]/(?:.*)$"
    );
    let splits = vec!["×".into(), "・".into(), "ｘ".into(), "x".into()];
    let patterns = vec![
        "[{{authors}}]{{seriesName}} - 第{{volumeNumber}}巻/**/*".to_string(),
        "[{{authors}}]{{seriesName}}全{{totalVolumes}}/**/*".to_string(),
    ];
    let m1 = get_folder_metadata(
        "[著者甲×著者B] 見本の森 全01巻/",
        &patterns,
        &splits,
        &HashMap::new(),
    )
    .unwrap();
    assert_eq!(m1.series_name.as_deref(), Some("見本の森"));
    assert_eq!(m1.authors, vec!["著者甲", "著者B"]);
    assert_eq!(m1.total_volumes, Some(1));

    let m2 = get_folder_metadata(
        "[著者乙x著者丙] 見本の本 - 第1巻/",
        &patterns,
        &splits,
        &HashMap::new(),
    )
    .unwrap();
    assert_eq!(m2.series_name.as_deref(), Some("見本の本"));
    assert_eq!(m2.authors, vec!["著者乙", "著者丙"]);
    assert_eq!(m2.volume_number, Some(1));
}

#[test]
fn upstream_custom_regex_and_repeated_chars() {
    let re =
        "regex:^(?<seriesName>.+?)(?<publishYear>\\d\\d\\d\\d+?)年(?<volumeNumber>\\d+?)月号(?:.*)"
            .to_string();
    let m = get_file_metadata("月刊見本誌2024年01月号", &[re], &[], &HashMap::new());
    assert_eq!(m.series_name.as_deref(), Some("月刊見本誌"));
    assert_eq!(m.publish_year, Some(2024));
    assert_eq!(m.volume_number, Some(1));
}

// ============================================================================
// 3. Synthetic Parsing & Edge-Case Regression Suite
// ============================================================================

#[test]
fn series_regex_and_special_titles() {
    let cfg = load_sample_config();
    let qcfg = &cfg.queue_folders[0];
    let root = "/queue/series/";

    // Double space before (1) + junk date prefix
    let c1 = identify_archive(
        Path::new("/queue/series/[20000101][著者甲] 見本印  (1) [文庫乙].zip"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c1.metadata.series_name.as_deref(), Some("見本印"));
    assert_eq!(c1.metadata.volume_number, Some(1));
    assert_eq!(
        c1.output_file_path.to_string_lossy(),
        "/collection/シリーズ/見本印/見本印 - 第01巻.zip"
    );

    // Oneshot (no volume number), multiple space-separated authors
    let c3 = identify_archive(
        Path::new("/queue/series/[20000101][著者甲 著者乙 著者丙] 見本 著者甲短編集 [文庫甲].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(
        c3.metadata.series_name.as_deref(),
        Some("見本 著者甲短編集")
    );
    assert_eq!(c3.metadata.volume_number, None);

    // Parenthetical subtitle + double space + volume 2
    let c4 = identify_archive(
        Path::new("/queue/series/[20000101][著者甲 著者乙 著者丙] 見本の物語です。(仮の副題です)  2 [Sample-Press].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c4.metadata.volume_number, Some(2));
    assert!(c4
        .metadata
        .series_name
        .as_deref()
        .unwrap()
        .starts_with("見本の物語"));

    // Apostrophe in publisher tag + [AVIF][DL版] + 4巻
    let c6 = identify_archive(
        Path::new("/queue/series/[20000101][一般コミック][共著者甲 共著者乙 共著者丙] 見本の島から海へ 4巻 [Example's文庫][AVIF][DL版].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c6.metadata.volume_number, Some(4));
    assert_eq!(c6.metadata.series_name.as_deref(), Some("見本の島から海へ"));

    // Japanese brackets 【】 inside title + (1)
    let c8 = identify_archive(
        Path::new("/queue/series/[20000101][A組 著者乙] 例題【見本】の本(1) [文庫丙].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c8.metadata.volume_number, Some(1));
    assert_eq!(c8.metadata.series_name.as_deref(), Some("例題【見本】の本"));

    // `・` in author & title + [UPSCALED]
    let c9 = identify_archive(
        Path::new(
            "/queue/series/[20000101][A・著者] 例題・見本の空 1 [Sample-Press][UPSCALED].cbz",
        ),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c9.metadata.volume_number, Some(1));
    assert_eq!(c9.metadata.series_name.as_deref(), Some("例題・見本の空"));

    // Mixed Japanese + ASCII hyphenated author
    let c10 = identify_archive(
        Path::new("/queue/series/[20000101][著者甲 TEST-B] テスト甲(5) [例文庫].zip"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c10.metadata.series_name.as_deref(), Some("テスト甲"));
    assert_eq!(c10.metadata.volume_number, Some(5));
}

#[test]
fn unicode_nfd_os_junk_and_enametoolong() {
    let cfg = load_sample_config();
    let junk = &cfg.series_folders[0].junk_to_filter;

    // NFD `く`+U+3099 (`みぐさ`) -> NFC `みぐさ`, plus `カラー版` stripped
    let nfd_voiced = "/queue/series/[著者甲] みく\u{3099}さ～見本～ カラー版 第18巻.zip";
    let cleaned_voiced = remove_junk(nfd_voiced, junk);
    assert!(
        cleaned_voiced.contains("みぐさ"),
        "Expected NFC `みぐさ`, got: {cleaned_voiced}"
    );
    assert!(!cleaned_voiced.contains("カラー版"));

    // NFD `サンプル` + OS junk detection
    let nfd_sample = "/queue/series/サンフ\u{309A}ル/01.jpg";
    let cleaned_sample = remove_junk(nfd_sample, junk);
    assert!(cleaned_sample.contains("サンプル"));
    assert!(is_os_junk(Path::new("サンプル/.DS_Store")));
    assert!(is_os_junk(Path::new("サンプル乙/__MACOSX/03/._Thumbs.db")));
    assert!(is_os_junk(Path::new("folder/Thumbs.db")));
    assert!(is_os_junk(Path::new("folder/desktop.ini")));
    assert!(!is_os_junk(Path::new("folder/0001.jpg")));

    // ENAMETOOLONG guard for 25-author anthology
    let long_authors = (0..25)
        .map(|i| format!("著者名{i:02}"))
        .collect::<Vec<_>>()
        .join("・");
    let huge_stem = format!("[{long_authors}] 見本作品集―創刊20年史 - 第01巻");
    assert!(huge_stem.len() > MAX_FILENAME_BYTES);
    let clamped = clamp_filename_bytes(&huge_stem, ".cbz");
    assert!(clamped.len() <= MAX_FILENAME_BYTES);
    assert!(clamped.ends_with(".cbz"));

    // Full-width Latin `ＳＡＭＰＬＥ！` -> `SAMPLE!`
    assert_eq!(
        convert_from_half_full_width("劇場版「ＳＡＭＰＬＥ！」"),
        "劇場版「SAMPLE!」"
    );
}

#[test]
fn volume_ranges_variants_and_subchapters() {
    let cfg = load_sample_config();
    let qcfg = &cfg.queue_folders[0];
    let root = "/queue/series/";

    // Double space + vol 01-13 range
    let c19 = identify_archive(
        Path::new("/queue/series/ExampleBook  vol 01-13.cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c19.metadata.series_name.as_deref(), Some("ExampleBook"));
    assert_eq!(c19.metadata.volume_number, Some(1));
    assert!(c19.metadata.volume_range.is_some());
    assert_eq!(
        c19.output_file_path.to_string_lossy(),
        "/collection/シリーズ/ExampleBook/ExampleBook - 第01-13巻.cbz"
    );

    // Volume variants (`04b`, `v11-13e`)
    let (v, var, _) = sanitize_volumes("04b").unwrap();
    assert_eq!(v, 4);
    assert_eq!(var.as_deref(), Some("b"));

    let (v2, _, range2) = sanitize_volumes("v11-13e").unwrap();
    assert_eq!(v2, 11);
    assert_eq!(range2.unwrap()[1].volume_variant.as_deref(), Some("e"));

    // subChapterKeywords (`前編` -> 1, `後編` -> 2)
    let c24a = identify_archive(
        Path::new("/queue/series/見本の章/第26話　見本（前編）.cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c24a.metadata.sub_chapter, Some(1));
    assert_eq!(c24a.metadata.volume_number, Some(26));

    let c24b = identify_archive(
        Path::new("/queue/series/見本の章/第26話　見本（後編）.cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c24b.metadata.sub_chapter, Some(2));

    // Decimal subChapter (`04.3話`)
    let c25 = identify_archive(
        Path::new("/queue/series/[著者丁] 見本の夏 04.3話.cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c25.metadata.volume_number, Some(4));
    assert_eq!(c25.metadata.sub_chapter, Some(3));
}

#[test]
fn magazines_trailing_space_and_fullwidth_slash() {
    let cfg = load_sample_config();
    let mag_qcfg = &cfg.queue_folders[1];
    let mag_root = "/queue/magazines/";

    // Magazine series mapping (`demo!サンプル誌` beats `サンプル誌`)
    let mapped_demo = map_series(
        "demo!サンプル誌 2025年2号",
        &ContentMetaData::default(),
        &ContentMetaData::default(),
        &mag_qcfg.series.series_mapping,
    );
    assert_eq!(mapped_demo.as_deref(), Some("demo! サンプル誌"));

    let c31 = identify_archive(
        Path::new("/queue/magazines/demo！サンプル誌  2025年2号 [2025年1月7日発売].cbz"),
        mag_qcfg,
        mag_root,
    )
    .unwrap();
    assert_eq!(
        c31.metadata.series_name.as_deref(),
        Some("demo! サンプル誌")
    );
    assert_eq!(c31.metadata.publish_year, Some(2025));
    assert_eq!(c31.metadata.volume_number, Some(2));
    assert_eq!(
        c31.output_file_path.to_string_lossy(),
        "/collection/雑誌/demo! サンプル誌 - 2025/demo! サンプル誌 - 2025年02号.cbz"
    );

    // Trailing space in directory name (`見本の春 カラー版 02 /...`)
    let junk = &cfg.series_folders[0].junk_to_filter;
    let c34 = remove_junk(
        "/sample/見本の春 カラー版 02 /見本の春 カラー版 2 - p000 [SampleTag].jpg",
        junk,
    );
    // The ordered double-space filter removes the gap left by カラー版.
    assert_eq!(c34, "/sample/見本の春02/見本の春2 - p000.jpg");

    // Full-width slash `／` -> `・` (`Example／est`)
    let c35 = remove_junk("/queue/series/Example／est v01.cbz", junk);
    assert!(c35.contains("Example・est"));
}

// ============================================================================
// 4. Filesystem, Archive, Dupe, Permission, Lock, Komga & ComicInfo Tests
// ============================================================================

#[test]
fn fs_clean_extracted_dir_strips_os_junk_and_detects_collisions() {
    let cfg = load_sample_config();
    let sf = &cfg.series_folders[0];
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("sample_vol");
    fs::create_dir_all(work.join("__MACOSX/03")).unwrap();
    fs::write(work.join("__MACOSX/03/._Thumbs.db"), b"junk").unwrap();
    fs::write(work.join(".DS_Store"), b"junk").unwrap();
    fs::write(work.join("Thumbs.db"), b"junk").unwrap();
    fs::write(work.join("desktop.ini"), b"junk").unwrap();
    fs::write(work.join("site.url"), b"[InternetShortcut]").unwrap();
    fs::write(work.join("_cover.jpg"), b"fakeimg").unwrap();
    fs::write(work.join("001 [SampleTag].jpg"), b"fakeimg").unwrap();

    let res = clean_extracted_dir(&work, sf).unwrap();
    assert!(!res.cleaned_dir.join(".DS_Store").exists());
    assert!(!res.cleaned_dir.join("Thumbs.db").exists());
    assert!(!res.cleaned_dir.join("site.url").exists());
    assert!(!res.cleaned_dir.join("__MACOSX").exists());
    assert!(res.cleaned_dir.join("00000cover.jpg").exists());
    assert!(res.cleaned_dir.join("001.jpg").exists());
    assert!(res.unexpected_files.is_empty());

    // Collision test: two files that clean to the exact same name must fail safely
    let tmp2 = TempDir::new().unwrap();
    let work2 = tmp2.path().join("dupe_test");
    fs::create_dir_all(&work2).unwrap();
    fs::write(work2.join("001 [SampleTag].jpg"), b"a").unwrap();
    fs::write(work2.join("001 [DL版].jpg"), b"b").unwrap();
    let err = clean_extracted_dir(&work2, sf).unwrap_err();
    assert!(err.to_string().contains("two files have the same name"));
}

#[test]
fn fs_potential_dupes_and_permissions_and_lockfile() {
    let tmp = TempDir::new().unwrap();
    let series_dir = tmp.path().join("series");
    let maint_dir = tmp.path().join("maintenance");
    fs::create_dir_all(&series_dir).unwrap();
    fs::create_dir_all(&maint_dir).unwrap();

    // Existing file in series folder triggers potentialDupes routing
    let existing = series_dir.join("TEST-A - 第53巻.cbz");
    fs::write(&existing, b"original").unwrap();
    let incoming = maint_dir.join("第53話 見本.cbz");
    fs::write(&incoming, b"new").unwrap();

    let moved = move_with_dupe_fallback(&incoming, &existing, &maint_dir).unwrap();
    assert!(moved.starts_with(maint_dir.join("potentialDupes")));
    assert!(moved.exists());
    assert!(!incoming.exists());

    // Mode 000 extracted file gets repaired to u+rw (fixes ImageMagick EACCES)
    let locked_img = tmp.path().join("001 cover.jpg");
    fs::write(&locked_img, b"img").unwrap();
    fs::set_permissions(&locked_img, fs::Permissions::from_mode(0o000)).unwrap();
    fix_extracted_permissions(tmp.path()).unwrap();
    let mode = fs::metadata(&locked_img).unwrap().permissions().mode();
    assert_eq!(mode & 0o600, 0o600);

    // Exclusive lock prevents overlapping runs
    let lock_path = tmp.path().join("comiceater.lock");
    let _guard = acquire_lock(&lock_path).unwrap();
    assert!(acquire_lock(&lock_path).is_err());

    // Empty dir cleanup removes folder containing only Thumbs.db
    let empty_with_thumbs = tmp.path().join("only_thumbs");
    fs::create_dir_all(&empty_with_thumbs).unwrap();
    fs::write(empty_with_thumbs.join("Thumbs.db"), b"x").unwrap();
    assert!(remove_empty_dirs(&empty_with_thumbs, None).unwrap());
    assert!(!empty_with_thumbs.exists());
}

#[test]
fn komga_cover_offset_and_comic_info_xml_rendering() {
    assert_eq!(parse_cover_offset(&["cover".to_string()], "cover"), 0);
    assert_eq!(parse_cover_offset(&["cover-3".to_string()], "cover"), 3);

    let meta = ContentMetaData {
        series_name: Some("サンプル本".to_string()),
        volume_number: Some(4),
        sub_chapter: Some(3),
        writer: vec!["著者甲".to_string()],
        description: Some("<p>Action <b>manga</b></p>".to_string()),
        genres: vec!["Action".to_string(), "Fantasy".to_string()],
        language_iso: Some("ja".to_string()),
        manga: Some("YesAndRightToLeft".to_string()),
        ..Default::default()
    };
    let xml = render_comic_info_xml(&meta, Some("サンプル本 - 第04.3話")).unwrap();
    assert!(xml.contains("<Series>サンプル本</Series>"));
    assert!(xml.contains("<Number>4.3</Number>"));
    assert!(xml.contains("<Summary>Action manga</Summary>"));
    assert!(xml.contains("<Genre>Action, Fantasy</Genre>"));
    assert!(xml.contains("<Manga>YesAndRightToLeft</Manga>"));
}

#[test]
fn invalid_regex_patterns_fail_cleanly() {
    assert!(compile_pattern("regex:^[(?<junk>a)(?<junk>b)").is_err());
    assert!(compile_pattern("no_template_keys_here").is_err());
}

#[test]
fn junk_stripped_leading_folder_stays_relative_and_dot_stem_falls_back() {
    let cfg = load_sample_config();
    let sf = &cfg.series_folders[0];
    let qcfg = &cfg.queue_folders[0];

    // Stripping a top-level junk folder must not turn a relative path into an absolute path
    let cleaned_rel = remove_junk("[Raw]/001.png", &sf.junk_to_filter);
    assert!(!Path::new(&cleaned_rel).is_absolute(), "got: {cleaned_rel}");
    assert_eq!(cleaned_rel, "./001.png");

    // clean_extracted_dir handles archives whose top-level folder is stripped as junk
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("raw_book");
    fs::create_dir_all(work.join("[Raw]")).unwrap();
    fs::write(work.join("[Raw]/001.png"), b"fakeimg").unwrap();
    let res = clean_extracted_dir(&work, sf).unwrap();
    assert!(res.cleaned_dir.join("001.png").is_file());

    // identify_archive keeps queue root when a top-level subfolder is stripped as junk
    let identified = identify_archive(
        Path::new("/queue/series/[Raw]/SampleBook v01.cbz"),
        qcfg,
        "/queue/series/",
    )
    .unwrap();
    assert_eq!(
        identified.metadata.series_name.as_deref(),
        Some("SampleBook")
    );
    assert_eq!(identified.metadata.volume_number, Some(1));
    assert_eq!(
        identified.output_file_path.to_string_lossy(),
        "/collection/シリーズ/SampleBook/SampleBook - 第01巻.cbz"
    );

    // Leading-dot stem like `..jpg` falls back to `empty.jpg` instead of `.jpg`
    assert_eq!(comiceater::format::clean_file_name("..jpg"), "./empty.jpg");
}

#[test]
fn every_pattern_has_an_isolated_legacy_example() {
    // Synthetic inputs with expected fields recorded from the JS matcher.
    // Empty objects are intentional: adjacent greedy groups can leave the
    // numeric capture empty, in which case matching continues.
    let cfg = load_sample_config();
    let rows: Vec<(usize, String, usize, String, serde_json::Value)> =
        serde_json::from_str(include_str!("fixtures/pattern-cases.json")).unwrap();
    let mut seen = std::collections::HashSet::new();
    for (folder, kind, index, input, expected) in rows {
        let c = &cfg.series_folders[folder];
        let patterns = match kind.as_str() {
            "filePatterns" => &c.file_patterns,
            "folderPatterns" => &c.folder_patterns,
            _ => panic!("Unknown pattern type {kind}"),
        };
        assert!(seen.insert((folder, kind, index)));
        let pattern = &patterns[index];
        let got = get_file_metadata(
            &input,
            std::slice::from_ref(pattern),
            &c.split_authors_by,
            &c.sub_chapter_keywords,
        );
        let mut value = serde_json::to_value(got).unwrap();
        // The Rust metadata writer also accepts publisher captures.
        if pattern.contains("{{publisher}}") {
            assert_eq!(value["publisher"], "出版");
            value.as_object_mut().unwrap().remove("publisher");
        }
        assert_eq!(value, expected, "{pattern} on {input}");
    }
    let count: usize = cfg
        .series_folders
        .iter()
        .map(|c| c.file_patterns.len() + c.folder_patterns.len())
        .sum();
    assert_eq!(seen.len(), count);
}

#[test]
fn malformed_series_token_is_literal_and_falls_through() {
    let broken = "【{{authors}}】{seriesName}} v{{volumeNumber}}".to_owned();
    let fallback = "{{seriesName}}".to_owned();
    let m = get_file_metadata("【甲】見本 v03", &[broken, fallback], &[], &HashMap::new());
    assert_eq!(m.series_name.as_deref(), Some("【甲】見本 v03"));
    assert_eq!(m.volume_number, None);
}

#[test]
fn ordered_cleanup_includes_overlapping_and_case_insensitive_rules() {
    let cfg = load_sample_config();
    let rules = &cfg.series_folders[0].junk_to_filter;
    assert_eq!(rules.len(), 49);
    for tag in rules {
        let middle = match tag.as_str() {
            "_" | "  " => " ",
            "site04.invalid-net-" => "net-",
            "site04.invalid-net" => "net",
            _ => "",
        };
        let input = format!("/in/甲{tag}乙.jpg");
        assert_eq!(
            remove_junk(&input, rules),
            format!("/in/甲{middle}乙.jpg"),
            "{tag}"
        );
    }
    assert_eq!(
        remove_junk("/in/DEMO03.INVALID-甲.jpg", rules),
        "/in/甲.jpg"
    );
}

#[test]
fn japanese_double_issue_uses_both_numbers_without_the_release_date() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    let input = Path::new(&q.queue_path).join("見本誌 2025年4・1号(2024年12月).zip");
    let m = identify_archive(&input, q, &q.queue_path).unwrap();
    assert!(m.output_file_path.ends_with("見本誌 - 2025年01-04号.zip"));
}

#[test]
fn earlier_pattern_forms_still_capture_the_same_fields() {
    let rows: Vec<(String, String, serde_json::Value)> =
        serde_json::from_str(include_str!("fixtures/legacy-patterns.json")).unwrap();
    for (pattern, input, expected) in rows {
        let got = get_file_metadata(&input, std::slice::from_ref(&pattern), &[], &HashMap::new());
        assert_eq!(
            serde_json::to_value(got).unwrap(),
            expected,
            "{pattern} on {input}"
        );
    }
}

#[test]
fn magazine_issue_without_separator_keeps_its_number() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    let path = Path::new(&q.queue_path).join("見本誌 - 2025/見本誌07号.cbz");
    let item = identify_archive(&path, q, &q.queue_path).unwrap();
    assert_eq!(item.metadata.volume_number, Some(7));
    assert!(item.output_file_path.ends_with("見本誌 - 2025年07号.cbz"));
}

#[test]
fn dated_issues_keep_the_day_without_collecting_release_notes() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    for (date, expected) in [
        ("06月12日号", "06-12"),
        ("06月19日号", "06-19"),
        // The legacy range formatter orders the numbers numerically.
        ("06月3日号", "03-06"),
        ("06月号", "06"),
        ("06号(2025年5月23日)", "06"),
    ] {
        let input = Path::new(&q.queue_path).join(format!("見本誌 2025年{date}.zip"));
        let item = identify_archive(&input, q, &q.queue_path).unwrap();
        let name = format!("見本誌 - 2025年{expected}号.zip");
        assert!(item.output_file_path.ends_with(name), "{date}");
    }
    for token in [
        "06巻 [120 MB]",
        "06 (2)",
        "06 [2025年5月23日]",
        "06話 第3回",
    ] {
        assert_eq!(sanitize_volumes(token).unwrap(), (6, None, None), "{token}");
    }
}

#[test]
fn magazine_folder_supplies_title_without_turning_the_year_into_an_issue() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    for (stem, expected) in [
        ("2020年10号", "10"),
        ("2020年11号", "11"),
        ("2020年12月号", "12"),
        ("2020年21・22合併号", "21-22"),
        ("2020年06月19日号", "06-19"),
    ] {
        let input = Path::new(&q.queue_path).join(format!("見本誌 - 2020/{stem}.cbz"));
        let item = identify_archive(&input, q, &q.queue_path).unwrap();
        assert_eq!(item.metadata.publish_year, Some(2020));
        assert!(
            item.output_file_path
                .ends_with(format!("見本誌 - 2020年{expected}号.cbz")),
            "{stem}"
        );
    }
}

#[test]
fn decimal_volume_suffix_does_not_collapse_onto_the_whole_volume() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[0];
    let input = Path::new(&q.queue_path).join("[甲] 見本 第03.5巻.cbz");
    let item = identify_archive(&input, q, &q.queue_path).unwrap();
    assert_eq!(item.metadata.volume_number, Some(3));
    assert_eq!(item.metadata.sub_chapter, Some(5));
    assert!(item.metadata.volume_range.is_none());
}

#[test]
fn magazine_without_space_before_year_separates_year_and_issue() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    for (rel, expected) in [
        (
            "サンプル誌2024年01号 site01.invalid.cbz",
            "サンプル誌 - 2024/サンプル誌 - 2024年01号.cbz",
        ),
        (
            "サンプル誌2024年13号.cbz",
            "サンプル誌 - 2024/サンプル誌 - 2024年13号.cbz",
        ),
        (
            "サンプル誌 - 2024/サンプル誌2024年27号.cbz",
            "サンプル誌 - 2024/サンプル誌 - 2024年27号.cbz",
        ),
    ] {
        let input = Path::new(&q.queue_path).join(rel);
        let item = identify_archive(&input, q, &q.queue_path).unwrap();
        assert!(
            item.output_file_path.ends_with(expected),
            "{rel} -> {}",
            item.output_file_path.display()
        );
    }
}

#[test]
fn magazine_release_date_in_parens_does_not_overwrite_issue() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    for (name, expected) in [
        (
            "見本誌 2025年38号(2025年8月20日発売号) [雑誌].cbz",
            "見本誌 - 2025/見本誌 - 2025年38号.cbz",
        ),
        (
            "見本誌 2027年4・5合併号(2026年12月23日発売号) [雑誌].cbz",
            "見本誌 - 2027/見本誌 - 2027年04-05号.cbz",
        ),
        (
            "見本誌 2024年02月01日増刊号.cbz",
            "見本誌 - 2024/見本誌 - 2024年01-02号.cbz",
        ),
    ] {
        let input = Path::new(&q.queue_path).join(name);
        let item = identify_archive(&input, q, &q.queue_path).unwrap();
        assert!(
            item.output_file_path.ends_with(expected),
            "{name} -> {}",
            item.output_file_path.display()
        );
    }
}

#[test]
fn magazine_space_and_plus_separated_double_issues_stay_ranges() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    for (name, expected) in [
        (
            "Example_Mag_2023-06_07.rar",
            "Example Mag - 2023年06-07号.rar",
        ),
        (
            "Example Mag 2022-03 06b.zip",
            "Example Mag - 2022年03-06b号.zip",
        ),
        (
            "Example_Mag_2022-07w+08w.zip",
            "Example Mag - 2022年07w-08w号.zip",
        ),
        (
            "Example_Mag_2022-09w+10w_fix.cbz",
            "Example Mag - 2022年09w-10w号.cbz",
        ),
        // Units, author story indices, and identical date pairs do not become bogus ranges.
        (
            "Example Mag 2015-25 105MB.cbz",
            "Example Mag - 2015年25号.cbz",
        ),
        (
            "Example Mag 1982-08 007 Author.cbz",
            "Example Mag - 1982年08号.cbz",
        ),
        ("Example_Mag_2019-04-04.rar", "Example Mag - 2019年04号.rar"),
    ] {
        let input = Path::new(&q.queue_path).join(name);
        let item = identify_archive(&input, q, &q.queue_path).unwrap();
        assert!(
            item.output_file_path.ends_with(expected),
            "{name} -> {}",
            item.output_file_path.display()
        );
    }
}

#[test]
fn mid_title_parenthesized_number_recovers_full_title_and_volume() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[0];
    for (name, expected) in [
        (
            "[20231120][甲 乙] 物語(30代)の生活(11) [出版].cbz",
            "物語(30代)の生活/物語(30代)の生活 - 第11巻.cbz",
        ),
        (
            "[20240318][甲 乙] 物語(30代)の生活(12) [出版].cbz",
            "物語(30代)の生活/物語(30代)の生活 - 第12巻.cbz",
        ),
        (
            "[20231023][甲] 暮らし(26)日記 1 [出版].cbz",
            "暮らし(26)日記/暮らし(26)日記 - 第01巻.cbz",
        ),
        // Real parenthesized volume followed by a spaced subtitle stays split at the volume.
        (
            "[20231207][甲] 題名 (8) ~サブタイトル99~ [出版].cbz",
            "題名/題名 - 第08巻.cbz",
        ),
        // Decimal volume inside parentheses preserves the fractional part.
        (
            "[20080306][一般コミック][甲] 作品（１．５） [出版].zip",
            "作品/作品 - 第01.5話.zip",
        ),
    ] {
        let input = Path::new(&q.queue_path).join(name);
        let item = identify_archive(&input, q, &q.queue_path).unwrap();
        assert!(
            item.output_file_path.ends_with(expected),
            "{name} -> {}",
            item.output_file_path.display()
        );
    }
}

#[test]
fn trailing_single_volume_overrides_pack_range_prefix() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[0];
    for (rel, expected) in [
        (
            "作品/[甲] 作品 v01-02e - 第01巻.cbz",
            "作品/作品 - 第01巻.cbz",
        ),
        (
            "作品/[甲] 作品 v01-02e - 第02巻.cbz",
            "作品/作品 - 第02巻.cbz",
        ),
        ("[甲] 作品 v01-02e.rar", "作品/作品 - 第01-02e巻.rar"),
        ("作品/作品 - 第19-19巻.cbz", "作品/作品 - 第19巻.cbz"),
    ] {
        let input = Path::new(&q.queue_path).join(rel);
        let item = identify_archive(&input, q, &q.queue_path).unwrap();
        assert!(
            item.output_file_path.ends_with(expected),
            "{rel} -> {}",
            item.output_file_path.display()
        );
    }
}

#[test]
fn chapter_fallback_does_not_corrupt_magazine_year_only_match() {
    let cfg = load_sample_config();
    let q = &cfg.queue_folders[1];
    let input = Path::new(&q.queue_path).join("[サンプル誌] [甲] 番外編 - 第70.2話.cbz");
    let item = identify_archive(&input, q, &q.queue_path).unwrap();
    assert_eq!(item.metadata.volume_number, None);
    assert!(
        item.output_file_path
            .ends_with("サンプル誌/[サンプル誌] [甲] 番外編 - 第70.2話.cbz"),
        "{}",
        item.output_file_path.display()
    );
}

#[test]
fn compile_pattern_escapes_character_class_metacharacters_in_spaced_bridges() {
    for (pat, sample, expected_series) in [
        ("{{authors}} [{{seriesName}}]", "甲 [作品名]", "作品名"),
        ("{{seriesName}} 第- {{volumeNumber}}", "作品 第- 03", "作品"),
        ("{{seriesName}} ] {{volumeNumber}}", "作品 ] 02", "作品"),
    ] {
        let m = get_file_metadata(sample, &[pat.to_string()], &[], &HashMap::new());
        assert_eq!(m.series_name.as_deref(), Some(expected_series), "{pat}");
    }
    // Escaped bridge character classes still respect `/` directory boundaries.
    let (re, _) =
        comiceater::series_finder::compile_pattern("{{seriesName}} 第- {{volumeNumber}}").unwrap();
    assert!(!re.is_match("dir/作品 第- 03").unwrap());
}

#[test]
fn mid_title_paren_recovery_requires_an_actual_open_paren() {
    let pat = "{{seriesName}} - {{volumeNumber}}".to_string();
    let m = get_file_metadata("Title - 30%)Sub 2", &[pat], &[], &HashMap::new());
    assert_eq!(m.series_name.as_deref(), Some("Title"));
    assert_eq!(m.volume_number, Some(30));
}

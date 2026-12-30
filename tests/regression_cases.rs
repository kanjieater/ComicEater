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
    assert!(errs.is_empty(), "expected zero invalid patterns, got: {errs:?}");
}

#[test]
fn windows_wsl_path_normalization_and_double_slash_cleanup() {
    assert_eq!(
        get_clean_path(r"C:\Comics\ComicEater.yml"),
        "/mnt/c/Comics/ComicEater.yml"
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
        series_name: Some("Kararesu".to_string()),
        volume_number: Some(1),
        authors: vec!["KENT".to_string()],
        ..Default::default()
    };
    let vars = build_file_template_vars(&meta, "/collection/series/", "Kararesu v01.cbz", 2, 2, "・");
    let out = get_output_file_path(&conventions, &vars, "Kararesu v01.cbz", &[]).unwrap();
    assert_eq!(
        out,
        "/collection/series/Kararesu/[KENT] Kararesu - 第01巻.cbz"
    );

    // Without authors, falls back to second convention
    let meta2 = ContentMetaData {
        series_name: Some("極東事変".to_string()),
        volume_number: Some(2),
        ..Default::default()
    };
    let vars2 = build_file_template_vars(&meta2, "/collection/series/", "極東事変.cbz", 0, 0, "・");
    let out2 = get_output_file_path(&conventions, &vars2, "極東事変.cbz", &[]).unwrap();
    assert_eq!(out2, "/collection/series/極東事変/極東事変 - 第2巻.cbz");
}

#[test]
fn upstream_series_finder_volume_variants_and_ranges() {
    let meta = get_file_metadata(
        "Yokoshimakensanwa v01w-02s",
        &["{{seriesName}} {{volumeNumber}}".to_string()],
        &[],
        &HashMap::new(),
    );
    assert_eq!(meta.series_name.as_deref(), Some("Yokoshimakensanwa"));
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
        "Bentler Bentler 01w",
        &["{{seriesName}} {{volumeNumber}}".to_string()],
        &[],
        &HashMap::new(),
    );
    assert_eq!(meta2.series_name.as_deref(), Some("Bentler Bentler"));
    assert_eq!(meta2.volume_number, Some(1));
    assert_eq!(meta2.volume_variant.as_deref(), Some("w"));
}

#[test]
fn upstream_glob_and_multi_author_splitting() {
    assert_eq!(map_glob_to_regex_str("/**/[a]/**/*"), r"^/(?:.*)/[a]/(?:.*)$");
    let splits = vec!["×".into(), "・".into(), "ｘ".into(), "x".into()];
    let patterns = vec![
        "[{{authors}}]{{seriesName}} - 第{{volumeNumber}}巻/**/*".to_string(),
        "[{{authors}}]{{seriesName}}全{{totalVolumes}}/**/*".to_string(),
    ];
    let m1 = get_folder_metadata(
        "[星野之宣×著者B] 未来の二つの顔 全01巻/",
        &patterns,
        &splits,
        &HashMap::new(),
    )
    .unwrap();
    assert_eq!(m1.series_name.as_deref(), Some("未来の二つの顔"));
    assert_eq!(m1.authors, vec!["星野之宣", "著者B"]);
    assert_eq!(m1.total_volumes, Some(1));

    let m2 = get_folder_metadata(
        "[古屋兎丸x太宰治] 人間失格 - 第1巻/",
        &patterns,
        &splits,
        &HashMap::new(),
    )
    .unwrap();
    assert_eq!(m2.series_name.as_deref(), Some("人間失格"));
    assert_eq!(m2.authors, vec!["古屋兎丸", "太宰治"]);
    assert_eq!(m2.volume_number, Some(1));
}

#[test]
fn upstream_custom_regex_and_repeated_chars() {
    let re = "regex:^(?<seriesName>.+?)(?<publishYear>\\d\\d\\d\\d+?)年(?<volumeNumber>\\d+?)月号(?:.*)".to_string();
    let m = get_file_metadata("月刊少年チャンピオン2024年01月号", &[re], &[], &HashMap::new());
    assert_eq!(m.series_name.as_deref(), Some("月刊少年チャンピオン"));
    assert_eq!(m.publish_year, Some(2024));
    assert_eq!(m.volume_number, Some(1));
}

// ============================================================================
// 3. Real-World Parsing & Edge-Case Regression Suite
// ============================================================================

#[test]
fn series_regex_and_special_titles() {
    let cfg = load_sample_config();
    let qcfg = &cfg.queue_folders[0];
    let root = "/queue/series/";

    // Double space before (1) + junk date prefix
    let c1 = identify_archive(
        Path::new("/queue/series/[20180730][浦沢直樹] 夢印  (1) [ビッグコミックス].zip"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c1.metadata.series_name.as_deref(), Some("夢印"));
    assert_eq!(c1.metadata.volume_number, Some(1));
    assert_eq!(
        c1.output_file_path.to_string_lossy(),
        "/collection/シリーズ/夢印/夢印 - 第01巻.zip"
    );

    // Oneshot (no volume number), multiple space-separated authors
    let c3 = identify_archive(
        Path::new("/queue/series/[20190426][浦沢直樹 長崎尚志 遠藤賢司] くしゃみ 浦沢直樹短編集 [ビッグコミックススペシャル].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(
        c3.metadata.series_name.as_deref(),
        Some("くしゃみ 浦沢直樹短編集")
    );
    assert_eq!(c3.metadata.volume_number, None);

    // Parenthetical subtitle + double space + volume 2
    let c4 = identify_archive(
        Path::new("/queue/series/[20240131][提灯あんこ 雨川透子 小田すずか] 悪虐聖女ですが、愛する旦那さまのお役に立ちたいです。(とはいえ、嫌われているのですが)  2 [ZERO-SUMコミックス].cbz"),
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
        .starts_with("悪虐聖女ですが"));

    // Apostrophe in publisher tag + [AVIF][DL版] + 4巻
    let c6 = identify_archive(
        Path::new("/queue/series/[20221214][一般コミック][ジュピタースタジオ カルトマ 夕薙] 北海道の現役ハンターが異世界に放り込まれてみた 4巻 [マッグガーデンコミックスBeat'sシリーズ][AVIF][DL版].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c6.metadata.volume_number, Some(4));
    assert_eq!(
        c6.metadata.series_name.as_deref(),
        Some("北海道の現役ハンターが異世界に放り込まれてみた")
    );

    // Japanese brackets 【】 inside title + (1)
    let c8 = identify_archive(
        Path::new("/queue/series/[20211109][LA軍 中島零] ダメスキル【自動機能】が覚醒しました(1) [マガジンポケットコミックス].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c8.metadata.volume_number, Some(1));
    assert_eq!(
        c8.metadata.series_name.as_deref(),
        Some("ダメスキル【自動機能】が覚醒しました")
    );

    // `・` in author & title + [UPSCALED]
    let c9 = identify_archive(
        Path::new("/queue/series/[20220425][D・キッサン] 神作家・紫式部のありえない日々 1 [ZERO-SUMコミックス][UPSCALED].cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c9.metadata.volume_number, Some(1));
    assert_eq!(
        c9.metadata.series_name.as_deref(),
        Some("神作家・紫式部のありえない日々")
    );

    // Mixed Japanese + ASCII hyphenated author
    let c10 = identify_archive(
        Path::new("/queue/series/[20181122][真刈信二 DOUBLE-S] イサック(5) [アフタヌーンコミックス].zip"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c10.metadata.series_name.as_deref(), Some("イサック"));
    assert_eq!(c10.metadata.volume_number, Some(5));
}

#[test]
fn unicode_nfd_os_junk_and_enametoolong() {
    let cfg = load_sample_config();
    let junk = &cfg.series_folders[0].junk_to_filter;

    // NFD `く`+U+3099 (`かぐや`) -> NFC `かぐや`, plus `カラー版` stripped
    let nfd_kaguya = "/queue/series/[赤坂アカ] かく\u{3099}や様は告らせたい～天才たちの恋愛頭脳戦～ カラー版 第18巻.zip";
    let cleaned_kaguya = remove_junk(nfd_kaguya, junk);
    assert!(
        cleaned_kaguya.contains("かぐや様は告らせたい"),
        "Expected NFC `かぐや`, got: {cleaned_kaguya}"
    );
    assert!(!cleaned_kaguya.contains("カラー版"));

    // NFD `おやすみプンプン` + OS junk detection
    let nfd_punpun = "/queue/series/おやすみフ\u{309A}ンフ\u{309A}ン/01.jpg";
    let cleaned_punpun = remove_junk(nfd_punpun, junk);
    assert!(cleaned_punpun.contains("おやすみプンプン"));
    assert!(is_os_junk(Path::new("おやすみプンプン/.DS_Store")));
    assert!(is_os_junk(Path::new("サンクチュアリ/__MACOSX/03/._Thumbs.db")));
    assert!(is_os_junk(Path::new("folder/Thumbs.db")));
    assert!(is_os_junk(Path::new("folder/desktop.ini")));
    assert!(!is_os_junk(Path::new("folder/0001.jpg")));

    // ENAMETOOLONG guard for 25-author anthology
    let long_authors = (0..25).map(|i| format!("著者名{i:02}")).collect::<Vec<_>>().join("・");
    let huge_stem = format!("[{long_authors}] 木造モルタルの王国―ガロ20年史 - 第01巻");
    assert!(huge_stem.len() > MAX_FILENAME_BYTES);
    let clamped = clamp_filename_bytes(&huge_stem, ".cbz");
    assert!(clamped.len() <= MAX_FILENAME_BYTES);
    assert!(clamped.ends_with(".cbz"));

    // Full-width Latin `ＢＬＡＭＥ！` -> `BLAME!`
    assert_eq!(
        convert_from_half_full_width("劇場版「ＢＬＡＭＥ！」"),
        "劇場版「BLAME!」"
    );
}

#[test]
fn volume_ranges_variants_and_subchapters() {
    let cfg = load_sample_config();
    let qcfg = &cfg.queue_folders[0];
    let root = "/queue/series/";

    // Double space + vol 01-13 range
    let c19 = identify_archive(
        Path::new("/queue/series/Plunderer  vol 01-13.cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c19.metadata.series_name.as_deref(), Some("Plunderer"));
    assert_eq!(c19.metadata.volume_number, Some(1));
    assert!(c19.metadata.volume_range.is_some());
    assert_eq!(
        c19.output_file_path.to_string_lossy(),
        "/collection/シリーズ/Plunderer/Plunderer - 第01-13巻.cbz"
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
        Path::new("/queue/series/ビジャの女王/第26話　敗退（前編）.cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c24a.metadata.sub_chapter, Some(1));
    assert_eq!(c24a.metadata.volume_number, Some(26));

    let c24b = identify_archive(
        Path::new("/queue/series/ビジャの女王/第26話　敗退（後編）.cbz"),
        qcfg,
        root,
    )
    .unwrap();
    assert_eq!(c24b.metadata.sub_chapter, Some(2));

    // Decimal subChapter (`04.3話`)
    let c25 = identify_archive(
        Path::new("/queue/series/[モクモクれん] 光が死んだ夏 04.3話.cbz"),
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

    // Magazine series mapping (`good!アフタヌーン` beats `アフタヌーン`)
    let mapped_good = map_series(
        "good!アフタヌーン 2025年2号",
        &ContentMetaData::default(),
        &ContentMetaData::default(),
        &mag_qcfg.series.series_mapping,
    );
    assert_eq!(mapped_good.as_deref(), Some("good! アフタヌーン"));

    let c31 = identify_archive(
        Path::new("/queue/magazines/good！アフタヌーン  2025年2号 [2025年1月7日発売].cbz"),
        mag_qcfg,
        mag_root,
    )
    .unwrap();
    assert_eq!(
        c31.metadata.series_name.as_deref(),
        Some("good! アフタヌーン")
    );
    assert_eq!(c31.metadata.publish_year, Some(2025));
    assert_eq!(c31.metadata.volume_number, Some(2));
    assert_eq!(
        c31.output_file_path.to_string_lossy(),
        "/collection/雑誌/good! アフタヌーン - 2025/good! アフタヌーン - 2025年02号.cbz"
    );

    // Trailing space in directory name (`食戟のソーマ カラー版 02 /...`)
    let junk = &cfg.series_folders[0].junk_to_filter;
    let c34 = remove_junk(
        "/tmp/食戟のソーマ カラー版 02 /食戟のソーマ カラー版 2 - p000 [aKraa].jpg",
        junk,
    );
    assert_eq!(c34, "/tmp/食戟のソーマ 02/食戟のソーマ 2 - p000.jpg");

    // Full-width slash `／` -> `・` (`Levius／est`)
    let c35 = remove_junk("/queue/series/Levius／est v01.cbz", junk);
    assert!(c35.contains("Levius・est"));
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
    fs::write(work.join("001 [aKraa].jpg"), b"fakeimg").unwrap();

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
    fs::write(work2.join("001 [aKraa].jpg"), b"a").unwrap();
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
    let existing = series_dir.join("LILI-MEN - 第53巻.cbz");
    fs::write(&existing, b"original").unwrap();
    let incoming = maint_dir.join("第53話 臨戦.cbz");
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
        series_name: Some("プランダラ".to_string()),
        volume_number: Some(4),
        sub_chapter: Some(3),
        writer: vec!["水無月すう".to_string()],
        description: Some("<p>Action <b>manga</b></p>".to_string()),
        genres: vec!["Action".to_string(), "Fantasy".to_string()],
        language_iso: Some("ja".to_string()),
        manga: Some("YesAndRightToLeft".to_string()),
        ..Default::default()
    };
    let xml = render_comic_info_xml(&meta, Some("プランダラ - 第04.3話")).unwrap();
    assert!(xml.contains("<Series>プランダラ</Series>"));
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

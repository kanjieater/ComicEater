use comiceater::archive::{
    convert_to_cbz, extract_single_file_unrar, find_inputs, list_archive_contents,
    list_archive_contents_unrar, move_with_dupe_fallback, remove_empty_dirs,
};
use comiceater::config::{CliOverrides, ResolvedConfig, SeriesFolderConfig};
use comiceater::komga::extract_and_censor_cover;
use comiceater::series::identify_archive;
use comiceater::series_finder::{sanitize_volumes, validate_pattern};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

fn config() -> SeriesFolderConfig {
    ResolvedConfig::from_yaml_str(
        "seriesFolders:\n- seriesRoot: books\n  filePatterns: ['{{seriesName}} v{{volumeNumber}}', '{{volumeNumber}}']\n  junkToFilter: ['_', '[tag]', '  ']\n  filesToDeleteWithExtensions: [url, xml]\n  filesToAllow: [ComicInfo.xml]",
        "config.yml",
        &CliOverrides::default(),
    ).unwrap().series_folders.remove(0)
}

fn image(format: &str) -> Vec<u8> {
    let result = Command::new("convert")
        .args(["-size", "21x10", "gradient:blue-red", format])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    for (name, bytes) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn contents(path: &Path, name: &str) -> Vec<u8> {
    let mut zip = ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut data = vec![];
    zip.by_name(name).unwrap().read_to_end(&mut data).unwrap();
    data
}

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_comiceater"))
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args(["--configFile", "config.yml", "--offline", "-vv"])
        .args(args)
        .output()
        .unwrap()
}

const YAML: &str = r#"seriesFolders:
- seriesRoot: books
  queueFolders: [input_queue]
  maintenanceFolder: staging_area
  filePatterns: ['{{seriesName}} v{{volumeNumber}}']
  folderPatterns: ['{{seriesName}}/**/*']
  outputNamingConventions: ['{{seriesRoot}}{{seriesName}}/{{volumeNumber}}', '{{seriesRoot}}{{fileName}}']
  titleNamingConventions: ['{{seriesName}} / {{volumeNumber}}']
defaults:
  junkToFilter: ['_']
"#;

#[test]
fn archive_roundtrip_preserves_parent_and_unrelated_sibling() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("test_queue");
    fs::create_dir_all(dir.join("Sample's* Book")).unwrap();
    fs::write(dir.join("Sample's* Book/untouched"), b"other").unwrap();
    let input = dir.join("Sample's*  Book [tag].ZIP");
    let page = image("png:-");
    fs::write(
        &input,
        zip(&[
            ("_cover.png", &page),
            ("junk.url", b"url"),
            ("ComicInfo.xml", b"allowed"),
            ("__MACOSX/._1.png", b"junk"),
        ]),
    )
    .unwrap();
    let out = convert_to_cbz(&input, &config(), true).unwrap();
    assert_eq!(out, [dir.join("Sample's* Book.cbz")]);
    assert_eq!(contents(&out[0], "Sample's* Book/00000cover.png"), page);
    assert_eq!(
        contents(&out[0], "Sample's* Book/ComicInfo.xml"),
        b"allowed"
    );
    assert_eq!(list_archive_contents(&out[0]).unwrap().len(), 2);
    assert_eq!(
        fs::read(dir.join("Sample's* Book/untouched")).unwrap(),
        b"other"
    );
    assert!(!input.exists());
}

#[test]
fn conversion_rejects_existing_output_and_never_updates_stale_temp_archives() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Book.zip");
    let bytes = zip(&[("1.png", &image("png:-"))]);
    fs::write(&source, &bytes).unwrap();
    let dest = source.with_extension("cbz");
    let stale = source.with_extension("cbz.tmp");
    fs::write(&dest, b"original").unwrap();
    fs::write(&stale, b"stale").unwrap();
    assert!(convert_to_cbz(&source, &config(), true).is_err());
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert_eq!(fs::read(dest).unwrap(), b"original");
    assert_eq!(fs::read(stale).unwrap(), b"stale");
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 3);
}

#[test]
fn invalid_or_empty_inputs_survive_and_staging_is_removed() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Book.cbz");
    for bytes in [
        b"invalid".to_vec(),
        zip(&[("notice.txt", b"notice")]),
        zip(&[("1.jpg", b"corrupt")]),
        zip(&[
            ("1.zip", b"bad"),
            ("2.zip", &zip(&[("page.png", &image("png:-"))])),
        ]),
    ] {
        fs::write(&source, &bytes).unwrap();
        assert!(convert_to_cbz(&source, &config(), true).is_err());
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}

#[test]
fn loose_folder_failure_preserves_original_names_and_files() {
    let tmp = tempdir().unwrap();
    let book = tmp.path().join("Sample v04.2");
    fs::create_dir(&book).unwrap();
    fs::write(book.join("1 [tag].png"), b"bad").unwrap();
    fs::write(book.join("notice.url"), b"info").unwrap();
    assert!(convert_to_cbz(&book, &config(), true).is_err());
    assert_eq!(fs::read(book.join("notice.url")).unwrap(), b"info");
    fs::write(book.join("1 [tag].png"), image("png:-")).unwrap();
    let files = convert_to_cbz(&book, &config(), true).unwrap();
    assert_eq!(files, [tmp.path().join("Sample v04.2.cbz")]);
}

#[test]
fn nested_archives_and_loose_extras_survive_together() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Pack.zip");
    let child = zip(&[("page.png", &image("png:-"))]);
    fs::write(
        &source,
        zip(&[
            ("One.zip", &child),
            ("Two.cbz", &child),
            ("notes.txt", b"notes"),
        ]),
    )
    .unwrap();
    let out = convert_to_cbz(&source, &config(), true).unwrap();
    assert_eq!(
        out,
        [
            tmp.path().join("Pack/One.cbz"),
            tmp.path().join("Pack/Two.cbz")
        ]
    );
    assert_eq!(
        fs::read(tmp.path().join("Pack/notes.txt")).unwrap(),
        b"notes"
    );
    assert!(out.iter().all(|path| path.is_file()));
}

#[test]
fn volume_ranges_require_complete_page_coverage() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Sample v01-02.zip");
    let page = image("png:-");
    fs::write(&source, zip(&[("01/1.png", &page), ("02/1.png", &page)])).unwrap();
    let out = convert_to_cbz(&source, &config(), true).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(contents(&out[0], "01/1.png"), page);
    let incomplete = tmp.path().join("Sample v03-05.zip");
    fs::write(
        &incomplete,
        zip(&[("03/1.png", &page), ("05/1.png", &page)]),
    )
    .unwrap();
    let out = convert_to_cbz(&incomplete, &config(), true).unwrap();
    assert_eq!(out, [incomplete.with_extension("cbz")]);
    assert_eq!(list_archive_contents(&out[0]).unwrap().len(), 2);
}

#[test]
fn real_seven_zip_and_cb7_are_converted() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("page.jpg"), image("jpg:-")).unwrap();
    for ext in ["7z", "cb7"] {
        let name = format!("Book.{ext}");
        assert!(Command::new("7z")
            .current_dir(tmp.path())
            .args(["a", "-t7z", &name, "page.jpg"])
            .output()
            .unwrap()
            .status
            .success());
        let out = convert_to_cbz(&tmp.path().join(name), &config(), true).unwrap();
        assert_eq!(list_archive_contents(&out[0]).unwrap(), ["Book/page.jpg"]);
        fs::remove_file(&out[0]).unwrap();
    }
}

// Construct a single stored RAR 4 entry without a proprietary compressor or external fixture.
fn rar(page: &[u8]) -> Vec<u8> {
    rar4(page, b"page.png", false)
}

fn rar4(page: &[u8], name: &[u8], unicode: bool) -> Vec<u8> {
    fn header(bytes: &mut Vec<u8>, payload: &[u8]) {
        bytes.extend((crc32fast::hash(payload) as u16).to_le_bytes());
        bytes.extend(payload);
    }
    let mut bytes = b"Rar!\x1a\x07\x00".to_vec();
    header(&mut bytes, &[0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0]);
    let mut entry = vec![
        0x74,
        0,
        if unicode { 0x82 } else { 0x80 },
        32 + name.len() as u8,
        0,
    ];
    entry.extend((page.len() as u32).to_le_bytes().repeat(2));
    entry.push(3);
    entry.extend(crc32fast::hash(page).to_le_bytes());
    entry.extend([0, 0, 0x21, 0x50, 20, 0x30, name.len() as u8, 0]);
    entry.extend(0o100644_u32.to_le_bytes());
    entry.extend(name);
    header(&mut bytes, &entry);
    bytes.extend(page);
    header(&mut bytes, &[0x7b, 0, 0x40, 7, 0]);
    bytes
}

#[test]
fn rar_and_cbr_extract_real_stored_pages() {
    let tmp = tempdir().unwrap();
    let page = image("png:-");
    for ext in ["rar", "cbr"] {
        let path = tmp.path().join(format!("Book.{ext}"));
        fs::write(&path, rar(&page)).unwrap();
        let out = convert_to_cbz(&path, &config(), true).unwrap();
        assert_eq!(contents(&out[0], "Book/page.png"), page);
        fs::remove_file(&out[0]).unwrap();
    }
}

#[test]
fn avif_conversion_rejects_webp_collisions() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Book.zip");
    let page = image("avif:-");
    let mut cfg = config();
    cfg.convert_to_webp = true;
    fs::write(
        &source,
        zip(&[("p.AVIF", &page), ("p.webp", &image("webp:-"))]),
    )
    .unwrap();
    assert!(convert_to_cbz(&source, &cfg, true).is_err());
    fs::write(&source, zip(&[("p.AVIF", &page)])).unwrap();
    let out = convert_to_cbz(&source, &cfg, true).unwrap();
    assert_eq!(list_archive_contents(&out[0]).unwrap(), ["Book/p.webp"]);
    assert_eq!(&contents(&out[0], "Book/p.webp")[8..12], b"WEBP");
}

#[test]
fn image_transforms_preserve_odd_width_and_apply_exif_rotation() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("Book.cbz");
    let mut cfg = config();
    cfg.split_pages = true;
    fs::write(&path, zip(&[("spread.png", &image("png:-"))])).unwrap();
    convert_to_cbz(&path, &cfg, true).unwrap();
    let width = |name| u32::from_be_bytes(contents(&path, name)[16..20].try_into().unwrap());
    assert_eq!(width("Book/spread-a.png"), 11);
    assert_eq!(width("Book/spread-b.png"), 10);
    let mut rotated = image("jpg:-");
    let app1=b"\xff\xe1\x00\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    rotated.splice(2..2, app1.iter().copied());
    fs::write(&path, zip(&[("p.jpg", &rotated)])).unwrap();
    cfg.upscale = true;
    convert_to_cbz(&path, &cfg, true).unwrap();
    fs::write(tmp.path().join("p.jpg"), contents(&path, "Book/p.jpg")).unwrap();
    let size = Command::new("identify")
        .args(["-format", "%wx%h"])
        .arg(tmp.path().join("p.jpg"))
        .output()
        .unwrap();
    assert_eq!(size.stdout, b"20x42");
}

#[test]
fn cover_uses_literal_internal_names_and_encodes_actual_png() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Sample*.cbz");
    fs::write(
        &source,
        zip(&[("01*.jpg", &image("jpg:-")), ("011.jpg", b"bad")]),
    )
    .unwrap();
    let out = source.with_extension("png");
    let scratch = tmp.path().join("covers");
    extract_and_censor_cover(&source, 1, &scratch, &out).unwrap();
    assert!(fs::read(&out).unwrap().starts_with(b"\x89PNG"));
    assert!(extract_and_censor_cover(&source, 1, &scratch, &out).is_err());
    let blurred = tmp.path().join("blurred.png");
    extract_and_censor_cover(&source, 0, &scratch, &blurred).unwrap();
    assert!(fs::read(blurred).unwrap().starts_with(b"\x89PNG"));
    assert_eq!(fs::read_dir(scratch).unwrap().count(), 0);
}

#[test]
fn queue_handles_bad_archive_and_duplicate_while_processing_folder() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("config.yml"), YAML).unwrap();
    fs::create_dir_all(dir.join("input_queue/Sample v03")).unwrap();
    fs::create_dir_all(dir.join("books/Sample")).unwrap();
    fs::write(dir.join("books/Sample/02.cbz"), b"old").unwrap();
    let page = image("png:-");
    fs::write(dir.join("input_queue/Sample v03/page.png"), &page).unwrap();
    fs::write(
        dir.join("input_queue/Sample v02.zip"),
        zip(&[("1.png", &page)]),
    )
    .unwrap();
    fs::write(dir.join("input_queue/Sample v01.zip"), b"corrupt").unwrap();
    let preview = cli(dir, &["--suggestNaming"]);
    assert!(preview.status.success());
    assert!(String::from_utf8_lossy(&preview.stdout).contains("Sample v03"));
    assert!(!dir.join("staging_area").exists());
    let result = cli(dir, &["--maintainCollection"]);
    assert!(!result.status.success());
    assert_eq!(fs::read(dir.join("books/Sample/02.cbz")).unwrap(), b"old");
    assert!(dir.join("books/Sample/03.cbz").exists(), "{result:?}");
    let stage = fs::read_dir(dir.join("staging_area"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(stage.join("potentialDupes/Sample v02.cbz").is_file());
    assert!(stage.join("Sample v01.zip").is_file());
    assert!(dir.join("input_queue").is_dir());
}

#[test]
fn metadata_preserves_history_and_unknown_fields_and_replaces_bad_json() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("config.yml"), YAML).unwrap();
    let file = dir.join("Sample v02.cbz");
    let page = image("png:-");
    for (previous, count) in [
        (r#"{"extra":true,"history":[{"custom":1}]}"#, 2),
        ("bad", 1),
    ] {
        fs::write(
            &file,
            zip(&[("1.png", &page), ("ComicEater.json", previous.as_bytes())]),
        )
        .unwrap();
        let result = cli(dir, &["--setMetaData", "Sample v02.cbz"]);
        assert!(result.status.success(), "{result:?}");
        let data: serde_json::Value =
            serde_json::from_slice(&contents(&file, "ComicEater.json")).unwrap();
        assert_eq!(data["history"].as_array().unwrap().len(), count);
        if count == 2 {
            assert_eq!(data["extra"], true);
        }
        assert!(String::from_utf8(contents(&file, "ComicInfo.xml"))
            .unwrap()
            .contains("<Title>Sample / 02</Title>"));
        assert_eq!(contents(&file, "1.png"), page);
    }
}

#[test]
fn duplicate_names_are_unique_and_cleanup_does_not_follow_links() {
    let tmp = tempdir().unwrap();
    let output = tmp.path().join("series.cbz");
    let queue = tmp.path().join("queue");
    fs::create_dir(&queue).unwrap();
    fs::write(&output, b"old").unwrap();
    let source = queue.join("in.cbz");
    for i in 0..4 {
        fs::write(&source, [i]).unwrap();
        let new = move_with_dupe_fallback(&source, &output, &queue).unwrap();
        assert_eq!(fs::read(new).unwrap(), [i]);
    }
    assert!(find_inputs(&queue, false).unwrap().is_empty());
    let other = tmp.path().join("outside");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("Thumbs.db"), b"keep").unwrap();
    std::os::unix::fs::symlink(&other, queue.join("link")).unwrap();
    remove_empty_dirs(&queue, None).unwrap();
    assert!(other.join("Thumbs.db").exists());
}

#[test]
fn legacy_settings_merge_and_optional_komga_override() {
    let cfg = ResolvedConfig::from_yaml_str(
        r#"seriesFolders:
- seriesRoot: books
  filePatterns: ['{{volumeNumber}}']
  queueFolders: [one, two]
  maintenanceFolder: holding
defaults:
  seriesFolders:
    filePatterns: ['{{seriesName}}']
    offline: true
    splitPages: true
  subChapterKeywords: {'1': ['first']}
  contentMetaData: {languageISO: en}
"#,
        "sample.yml",
        &CliOverrides {
            komga_base_url: Some("https://example.invalid".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_ne!(
        cfg.queue_folders[0].maintenance_folder,
        cfg.queue_folders[1].maintenance_folder
    );
    let sf = &cfg.series_folders[0];
    assert_eq!(sf.file_patterns, ["{{volumeNumber}}", "{{seriesName}}"]);
    assert!(sf.offline && sf.split_pages);
    assert_eq!(sf.language_iso, "en");
    assert_eq!(sf.sub_chapter_keywords[&1], ["first"]);
    assert_eq!(cfg.komga.unwrap().timeout_secs, 15);
}

#[test]
fn copy_markers_chapter_suffixes_and_double_issues_are_distinct() {
    assert_eq!(
        sanitize_volumes("v04b (1)").unwrap(),
        (4, Some("b".into()), None)
    );
    assert_eq!(
        sanitize_volumes("13c号 [2000年3月]").unwrap(),
        (13, Some("c".into()), None)
    );
    assert_eq!(sanitize_volumes("21-22").unwrap().2.unwrap().len(), 2);
    assert!(validate_pattern("regex:^(?<junk>a)(?<junk>b)$").is_err());
    let cfg = ResolvedConfig::from_yaml_str(
        include_str!("fixtures/ComicEater.sample.yml"),
        "config.yml",
        &Default::default(),
    )
    .unwrap();
    let q = &cfg.queue_folders[0];
    for (name, vol, sub) in [
        ("第23話-2", 23, 2),
        ("[第31話2]", 31, 2),
        ("第04.3話", 4, 3),
        ("第26回　例（前編）", 26, 1),
    ] {
        let path = Path::new(&q.queue_path)
            .join("見本")
            .join(format!("{name}.cbz"));
        let id = identify_archive(&path, q, &q.queue_path).unwrap();
        assert_eq!(
            (id.metadata.volume_number, id.metadata.sub_chapter),
            (Some(vol), Some(sub)),
            "{name}"
        );
        assert!(id.metadata.volume_range.is_none());
    }
}

#[test]
fn reconverting_cbz_does_not_add_another_wrapper() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Book.cbz");
    fs::write(&source, zip(&[("1.png", &image("png:-"))])).unwrap();
    for _ in 0..2 {
        convert_to_cbz(&source, &config(), true).unwrap();
        assert_eq!(list_archive_contents(&source).unwrap(), ["Book/1.png"]);
    }
}

#[test]
fn trim_keeps_only_the_nonwhite_rectangle() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Page.zip");
    let page = Command::new("convert")
        .args([
            "-size",
            "30x20",
            "xc:white",
            "-fill",
            "black",
            "-draw",
            "rectangle 5,5 24,14",
            "png:-",
        ])
        .output()
        .unwrap()
        .stdout;
    fs::write(&source, zip(&[("page.png", &page)])).unwrap();
    let mut cfg = config();
    cfg.trim_white_space = true;
    let out = convert_to_cbz(&source, &cfg, true).unwrap();
    assert_eq!(
        &contents(&out[0], "Page/page.png")[16..24],
        &[0, 0, 0, 20, 0, 0, 0, 10]
    );
}

#[test]
fn cli_lists_archives_and_rejects_invalid_patterns_before_staging() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("input_queue")).unwrap();
    fs::write(dir.join("input_queue/A.ZIP"), b"input").unwrap();
    fs::write(
        dir.join("config.yml"),
        YAML.replace("{{seriesName}}/**/*", "/{{seriesName}}/"),
    )
    .unwrap();
    let result = cli(dir, &["--showArchives", "input_queue"]);
    assert!(result.status.success());
    let paths: Vec<String> =
        serde_json::from_slice(&fs::read(dir.join("showArchives.json")).unwrap()).unwrap();
    assert_eq!(paths, ["input_queue/A.ZIP"]);
    assert!(!cli(dir, &["--maintainCollection"]).status.success());
    assert!(dir.join("input_queue/A.ZIP").is_file());
    assert!(!dir.join("staging_area").exists());
}

#[test]
fn folder_parsing_preserves_queue_name_and_title_digits() {
    let cfg = ResolvedConfig::from_yaml_str(YAML, "config.yml", &Default::default()).unwrap();
    let q = &cfg.queue_folders[0];
    let id = identify_archive(
        Path::new("input_queue/Test_1a2b/Test 1a2b v04b (1).cbz"),
        q,
        &q.queue_path,
    )
    .unwrap();
    assert_eq!(id.metadata.series_name.as_deref(), Some("Test 1a2b"));
    assert_eq!(id.metadata.volume_number, Some(4));
    assert!(id.metadata.volume_range.is_none());
    assert_eq!(id.output_file_path, Path::new("books/Test 1a2b/04.cbz"));
}

#[test]
fn title_digits_and_issue_ranges_follow_the_configured_templates() {
    let cfg = ResolvedConfig::from_yaml_str(
        include_str!("fixtures/ComicEater.sample.yml"),
        "config.yml",
        &Default::default(),
    )
    .unwrap();
    let q = &cfg.queue_folders[0];
    for (name, title, volume) in [
        ("見本1と1の例(2)", "見本1と1の例", 2),
        ("見本!3", "見本!", 3),
    ] {
        let path = Path::new(&q.queue_path).join(format!("[20000101][甲×乙] {name} [見本社].zip"));
        let id = identify_archive(&path, q, &q.queue_path).unwrap();
        assert_eq!(id.metadata.series_name.as_deref(), Some(title));
        assert_eq!(id.metadata.volume_number, Some(volume));
        assert!(id.metadata.volume_range.is_none());
        assert_eq!(id.metadata.authors, ["甲", "乙"]);
    }
    let mag = &cfg.queue_folders[1];
    let path = Path::new(&mag.queue_path).join("Demo Monthly 2020-21-22.cbz");
    let id = identify_archive(&path, mag, &mag.queue_path).unwrap();
    assert!(
        id.output_file_path
            .ends_with("demo! サンプル誌 - 2020年21-22号.cbz"),
        "{id:?}"
    );
}

#[test]
fn loose_pack_publishes_all_volumes_in_place() {
    let tmp = tempdir().unwrap();
    let book = tmp.path().join("Sample v01-02");
    for number in ["01", "02"] {
        let volume = book.join(number);
        fs::create_dir_all(&volume).unwrap();
        fs::write(volume.join("1.png"), image("png:-")).unwrap();
    }
    let out = convert_to_cbz(&book, &config(), true).unwrap();
    assert_eq!(out, [book.join("01.cbz"), book.join("02.cbz")]);
    assert!(out.iter().all(|path| path.is_file()));
}

#[test]
fn convert_to_series_preserves_archive_bytes_and_queue_root() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("config.yml"),
        YAML.replace("  maintenanceFolder: staging_area", ""),
    )
    .unwrap();
    fs::create_dir(dir.join("input_queue")).unwrap();
    let bytes = zip(&[("1.jpg", &image("jpg:-"))]);
    fs::write(dir.join("input_queue/Example v04.cbz"), &bytes).unwrap();
    let output = cli(dir, &["--convertToSeries"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(dir.join("books/Example/04.cbz")).unwrap(), bytes);
    assert!(dir.join("input_queue").is_dir());
}

#[test]
fn cli_help_does_not_print_private_environment_values() {
    let output = Command::new(env!("CARGO_BIN_EXE_comiceater"))
        .env_clear()
        .env("CE_PASSWORD", "synthetic-marker")
        .env("CE_USERNAME", "synthetic-marker")
        .env("CE_BASE_URL", "synthetic-marker")
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic-marker"));
}

#[test]
fn duplicate_archive_entries_cannot_be_silently_skipped() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("Duplicate.zip");
    let page = image("png:-");
    let mut bytes = zip(&[("a.png", &page), ("b.png", &page)]);
    // Rename the second entry in the local header and central directory.
    for i in 0..=bytes.len() - 5 {
        if &bytes[i..i + 5] == b"b.png" {
            bytes[i] = b'a';
        }
    }
    fs::write(&source, &bytes).unwrap();
    let error = convert_to_cbz(&source, &config(), true).unwrap_err();
    assert!(
        error.to_string().contains("Duplicate archive entry"),
        "{error}"
    );
    assert_eq!(fs::read(source).unwrap(), bytes);
}

#[test]
fn encrypted_archive_is_rejected_without_prompting_or_removing_the_input() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("Encrypted.7z");
    fs::write(tmp.path().join("page.png"), image("png:-")).unwrap();
    let result = Command::new("7z")
        .current_dir(tmp.path())
        .args([
            "a",
            "-t7z",
            "-mhe=on",
            &format!("-p{}", tmp.path().file_name().unwrap().to_string_lossy()),
            "Encrypted.7z",
            "page.png",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(convert_to_cbz(&path, &config(), true).is_err());
    assert!(path.is_file());
}

#[test]
fn imagemagick_handles_wildcard_and_percent_specifiers_in_paths() {
    let tmp = tempdir().unwrap();

    // 1. Wildcard filenames (`01*.png` alongside `011.png`) with --trimWhiteSpace
    let wildcard_zip = tmp.path().join("Wildcard.zip");
    let page = image("png:-");
    fs::write(
        &wildcard_zip,
        zip(&[("01*.png", &page), ("011.png", &page)]),
    )
    .unwrap();
    let mut trim_cfg = config();
    trim_cfg.trim_white_space = true;
    let out = convert_to_cbz(&wildcard_zip, &trim_cfg, true).unwrap();
    assert_eq!(
        list_archive_contents(&out[0]).unwrap(),
        ["Wildcard/01*.png", "Wildcard/011.png"]
    );

    // 2. printf-style `%d` in archive name with AVIF -> WebP and --splitPages
    let percent_zip = tmp.path().join("Book 100%d.zip");
    let avif_page = image("avif:-");
    fs::write(&percent_zip, zip(&[("01%d.avif", &avif_page)])).unwrap();
    let mut webp_cfg = config();
    webp_cfg.convert_to_webp = true;
    webp_cfg.split_pages = true;
    let out = convert_to_cbz(&percent_zip, &webp_cfg, true).unwrap();
    assert_eq!(out, [tmp.path().join("Book 100%d.cbz")]);
    assert_eq!(
        list_archive_contents(&out[0]).unwrap(),
        ["Book 100%d/01%d-a.webp", "Book 100%d/01%d-b.webp"]
    );
}

#[test]
fn find_inputs_discovers_sibling_loose_folders_next_to_archives() {
    let tmp = tempdir().unwrap();
    let queue = tmp.path().join("queue");
    let series = queue.join("SeriesA");
    let loose_vol = series.join("Vol02");
    fs::create_dir_all(&loose_vol).unwrap();
    let page = image("png:-");
    fs::write(series.join("Vol01.cbz"), zip(&[("1.png", &page)])).unwrap();
    fs::write(loose_vol.join("1.png"), &page).unwrap();

    let found = find_inputs(&queue, false).unwrap();
    assert_eq!(found, vec![series.join("Vol01.cbz"), loose_vol]);
}

#[test]
fn cover_extraction_supports_rar_cbr_and_auto_orients_blurred_covers() {
    let tmp = tempdir().unwrap();

    // 1. RAR/CBR listing & single-file extraction via both generic and direct unrar fallback paths
    let cbr = tmp.path().join("Book.cbr");
    let page = image("png:-");
    fs::write(&cbr, rar(&page)).unwrap();
    assert_eq!(list_archive_contents(&cbr).unwrap(), ["page.png"]);
    assert_eq!(list_archive_contents_unrar(&cbr).unwrap(), ["page.png"]);
    let unrar_out = tmp.path().join("unrar_single");
    let extracted = extract_single_file_unrar(&cbr, "page.png", &unrar_out).unwrap();
    assert_eq!(fs::read(extracted).unwrap(), page);
    let scratch = tmp.path().join("scratch");
    let cbr_cover = cbr.with_extension("png");
    extract_and_censor_cover(&cbr, 0, &scratch, &cbr_cover).unwrap();
    assert!(fs::read(&cbr_cover).unwrap().starts_with(b"\x89PNG"));

    // 2. EXIF-rotated cover (21x10 with orientation 6 -> 10x21 after auto-orient) blurred with offset 0
    let mut rotated = image("jpg:-");
    let app1 =
        b"\xff\xe1\x00\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    rotated.splice(2..2, app1.iter().copied());
    let cbz = tmp.path().join("Rotated.cbz");
    fs::write(&cbz, zip(&[("001.jpg", &rotated)])).unwrap();
    let rot_cover = cbz.with_extension("png");
    extract_and_censor_cover(&cbz, 0, &scratch, &rot_cover).unwrap();
    let size = Command::new("identify")
        .args(["-format", "%wx%h"])
        .arg(&rot_cover)
        .output()
        .unwrap();
    assert_eq!(size.stdout, b"10x21");
}

fn rar5_stored(name: &str, page: &[u8]) -> Vec<u8> {
    fn vint(mut n: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        while n >= 128 {
            bytes.push((n as u8 & 127) | 128);
            n >>= 7;
        }
        bytes.push(n as u8);
        bytes
    }
    fn block(archive: &mut Vec<u8>, header: &[u8]) {
        let mut data = vint(header.len());
        data.extend(header);
        archive.extend(crc32fast::hash(&data).to_le_bytes());
        archive.extend(data);
    }
    let mut bytes = b"Rar!\x1a\x07\x01\x00".to_vec();
    block(&mut bytes, &[1, 0, 0]);
    let mut header = vec![2, 2];
    header.extend(vint(page.len()));
    header.push(4); // data CRC present
    header.extend(vint(page.len()));
    header.extend(vint(0o100644));
    header.extend(crc32fast::hash(page).to_le_bytes());
    header.extend([0, 1]); // stored, Unix
    header.extend(vint(name.len()));
    header.extend(name.as_bytes());
    block(&mut bytes, &header);
    bytes.extend(page);
    block(&mut bytes, &[5, 0, 0]);
    bytes
}

#[test]
fn japanese_outer_and_inner_names_survive_conversion() {
    let page = image("png:-");
    let name = "表紙.png";
    // RAR 4 stores the OEM name, a NUL and a compressed Unicode name.
    // 0xaa selects four literal UTF-16 units and 0xa0 two more.
    let mut dual = b"\x95\x5c\x8e\x86.png\0\0".to_vec();
    for (i, unit) in name.encode_utf16().enumerate() {
        match i {
            0 => dual.push(0xaa),
            4 => dual.push(0xa0),
            _ => {}
        }
        dual.extend(unit.to_le_bytes());
    }
    for (ext, bytes) in [
        ("rar", rar4(&page, name.as_bytes(), false)),
        ("cbr", rar4(&page, b"\x95\x5c\x8e\x86.png", false)),
        ("cbr", rar4(&page, &dual, true)),
        ("rar", rar5_stored(name, &page)),
        ("cbr", rar5_stored(name, &page)),
        ("zip", zip(&[(name, &page)])),
        ("cbz", zip(&[(name, &page)])),
        ("7z", Vec::new()),
        ("cb7", Vec::new()),
    ] {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("見本 第１巻.{ext}"));
        if bytes.is_empty() {
            fs::write(dir.path().join(name), &page).unwrap();
            assert!(Command::new("7z")
                .current_dir(dir.path())
                .args(["a", "-t7z"])
                .arg(&path)
                .arg(name)
                .output()
                .unwrap()
                .status
                .success());
        } else {
            fs::write(&path, bytes).unwrap();
        }
        if matches!(ext, "rar" | "cbr") {
            assert_eq!(list_archive_contents_unrar(&path).unwrap(), [name]);
            let file = extract_single_file_unrar(&path, name, &dir.path().join("single")).unwrap();
            assert_eq!(fs::read(file).unwrap(), page);
        }
        assert_eq!(list_archive_contents(&path).unwrap(), [name]);
        let out = convert_to_cbz(&path, &config(), true).unwrap();
        assert_eq!(out, [dir.path().join("見本 第1巻.cbz")]);
        assert_eq!(contents(&out[0], "見本 第1巻/表紙.png"), page);
    }
}

#[test]
fn malformed_legacy_headers_preserve_the_source() {
    let tmp = tempdir().unwrap();
    let page = image("png:-");
    let archive = rar4(&page, b"\x95\x5c\x8e\x86.png", false);
    let path = tmp.path().join("試験.cbr");
    // Short file header, bad header CRC, and truncated packed data.
    for (index, value) in [(25, 18), (20, archive[20] ^ 1), (27, 0xff)] {
        let mut bad = archive.clone();
        bad[index] = value;
        fs::write(&path, &bad).unwrap();
        assert!(list_archive_contents(&path).is_err());
        assert!(convert_to_cbz(&path, &config(), true).is_err());
        assert_eq!(fs::read(&path).unwrap(), bad);
        assert!(!path.with_extension("cbz").exists());
    }
}

#[test]
fn double_issue_is_one_archive_even_with_a_directory_for_each_slot() {
    let cfg = ResolvedConfig::from_yaml_str(
        include_str!("fixtures/ComicEater.sample.yml"),
        "config.yml",
        &CliOverrides::default(),
    )
    .unwrap();
    let q = &cfg.queue_folders[1];
    let tmp = tempdir().unwrap();
    let page = image("png:-");
    for name in ["見本誌 2020-21-22", "見本誌 2020年21・22合併号"] {
        let source = tmp.path().join(format!("{name}.zip"));
        fs::write(&source, zip(&[("21/1.png", &page), ("22/2.png", &page)])).unwrap();
        let out = convert_to_cbz(&source, &q.series, true).unwrap();
        assert_eq!(out, [source.with_extension("cbz")]);
        assert_eq!(list_archive_contents(&out[0]).unwrap().len(), 2);
        let item = identify_archive(&out[0], q, tmp.path().to_str().unwrap()).unwrap();
        assert!(item
            .output_file_path
            .ends_with("見本誌 - 2020年21-22号.cbz"));
        let xml = comiceater::comic_info::render_comic_info_xml(&item.metadata, None).unwrap();
        assert!(xml.contains("<Number>21-22</Number>"));
    }
    let source = tmp.path().join("見本誌 2020-21-23.zip");
    fs::write(
        &source,
        zip(&[
            ("21/1.png", &page),
            ("22/2.png", &page),
            ("23/3.png", &page),
        ]),
    )
    .unwrap();
    assert_eq!(convert_to_cbz(&source, &q.series, true).unwrap().len(), 3);
}

#[test]
fn cover_flags_respect_offline_mode_for_explicit_and_automatic_downloads() {
    let dir = tempdir().unwrap();
    let queue = dir.path().join("input_queue");
    fs::create_dir(&queue).unwrap();
    fs::write(dir.path().join("config.yml"), YAML).unwrap();
    fs::write(queue.join("Demo v01.cbz"), b"unchanged").unwrap();
    for args in [
        vec![
            "--getCovers",
            "--downloadCover",
            "input_queue",
            "--coverQuery",
            "Example",
            "--noCoverValidate",
        ],
        vec!["--convertToSeries", "--downloadCover"],
    ] {
        let r = cli(dir.path(), &args);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    }
    assert_eq!(
        fs::read(dir.path().join("books/Demo/01.cbz")).unwrap(),
        b"unchanged"
    );
    assert!(comiceater::image_ops::list_images(dir.path()).is_empty());
}

#[test]
fn neural_upscale_uses_separate_staging_and_requires_all_pages() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let tool = dir.path().join("mock upscaler");
    let source = dir.path().join("Book.zip");
    let input = zip(&[("01.jpg", &image("jpg:-")), ("02.png", &image("png:-"))]);
    fs::write(&source, &input).unwrap();
    fs::write(dir.path().join("config.yml"), YAML).unwrap();
    let run = |body: &str| {
        fs::write(&tool, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        Command::new(env!("CARGO_BIN_EXE_comiceater"))
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("CE_WAIFU2X", &tool)
            .args([
                "--configFile",
                "config.yml",
                "--offline",
                "--upscale",
                "--convertToCBZ",
                "Book.zip",
            ])
            .output()
            .unwrap()
    };
    for script in ["exit 1", r#"convert "$2/0.jpg" "$4/0.png""#] {
        assert!(!run(script).status.success());
        assert_eq!(fs::read(&source).unwrap(), input);
        assert!(!source.with_extension("cbz").exists());
    }
    let result = run(r#"
        test "$1 $3 $5 $6 $7 $8" = "-i -o -n 2 -s 2"
        test "$2" != "$4"
        for file in "$2"/*; do
          name=$(basename "$file")
          convert "$file" -resize 200% "$4/${name%.*}.png"
        done
    "#);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let out = source.with_extension("cbz");
    assert_eq!(
        list_archive_contents(&out).unwrap(),
        ["Book/01.png", "Book/02.png"]
    );
    for name in ["Book/01.png", "Book/02.png"] {
        let png = contents(&out, name);
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 42);
    }
}

#[test]
fn unify_series_prefers_native_title_across_split_pack_siblings() {
    let cfg = ResolvedConfig::from_yaml_str(
        include_str!("fixtures/ComicEater.sample.yml"),
        "config.yml",
        &CliOverrides::default(),
    )
    .unwrap();
    let q = &cfg.queue_folders[0];
    let root = Path::new(&q.queue_path);
    let pack = root.join("ExamplePack.zip");
    let mut split_1 = identify_archive(
        &root.join("ExamplePack/ExamplePack v01.cbz"),
        q,
        &q.queue_path,
    )
    .unwrap();
    split_1.pack_root = Some(pack.clone());
    let mut split_2 =
        identify_archive(&root.join("ExamplePack/見本 第02巻.cbz"), q, &q.queue_path).unwrap();
    split_2.pack_root = Some(pack);
    // Unrelated books sharing a queue subfolder (including junk-stripped `[Raw]/`)
    // have `pack_root: None` and must never be unified into one series.
    let raw_a = identify_archive(&root.join("[Raw]/作品A v01.cbz"), q, &q.queue_path).unwrap();
    let raw_b = identify_archive(&root.join("[Raw]/作品B v01.cbz"), q, &q.queue_path).unwrap();
    let mut items = vec![split_1, split_2, raw_a, raw_b];

    assert!(items[0]
        .output_file_path
        .ends_with("ExamplePack/ExamplePack - 第01巻.cbz"));
    assert!(items[1]
        .output_file_path
        .ends_with("見本/見本 - 第02巻.cbz"));

    comiceater::series::unify_series(&mut items, q);

    assert!(items[0]
        .output_file_path
        .ends_with("見本/見本 - 第01巻.cbz"));
    assert!(items[1]
        .output_file_path
        .ends_with("見本/見本 - 第02巻.cbz"));
    assert!(items[2]
        .output_file_path
        .ends_with("作品A/作品A - 第01巻.cbz"));
    assert!(items[3]
        .output_file_path
        .ends_with("作品B/作品B - 第01巻.cbz"));
}

#[test]
fn clean_extracted_dir_handles_non_colliding_rename_chains() {
    let dir = tempdir().unwrap();
    let work = dir.path().join("book");
    fs::create_dir(&work).unwrap();
    let png = image("png:-");
    // With `junkToFilter: ["ab"]`, `aabb1.png` -> `ab1.png` and `ab1.png` -> `1.png`.
    fs::write(work.join("aabb1.png"), &png).unwrap();
    fs::write(work.join("ab1.png"), &png).unwrap();
    let mut cfg = config();
    cfg.junk_to_filter = vec!["ab".into()];
    comiceater::archive::clean_extracted_dir(&work, &cfg).unwrap();
    assert!(work.join("ab1.png").is_file());
    assert!(work.join("1.png").is_file());
}

#[test]
fn extract_archive_rejects_os_junk_path_traversal() {
    let dir = tempdir().unwrap();
    let bad_zip = dir.path().join("traversal.zip");
    fs::write(
        &bad_zip,
        zip(&[("../.DS_Store", b"x"), ("01.png", &image("png:-"))]),
    )
    .unwrap();
    let dest = dir.path().join("out");
    let err = comiceater::archive::extract_archive(
        &bad_zip,
        &dest,
        comiceater::archive::ArchiveBackend::SevenZip,
    )
    .unwrap_err();
    assert!(err.to_string().contains("Unsafe archive entry"), "{err}");
}

#[test]
fn metadata_writer_falls_back_to_filename_title_when_title_conventions_empty() {
    let dir = tempdir().unwrap();
    let cbz = dir.path().join("見本 v04.cbz");
    fs::write(&cbz, zip(&[("01.png", &image("png:-"))])).unwrap();
    let cfg = ResolvedConfig::from_yaml_str(
        r#"
seriesFolders:
  - seriesRoot: books
    filePatterns: ['{{seriesName}} v{{volumeNumber}}']
    outputNamingConventions: ['{{seriesRoot}}{{seriesName}}/{{fileName}}']
"#,
        "config.yml",
        &CliOverrides::default(),
    )
    .unwrap();
    comiceater::meta::write_metadata(&cbz, &cfg.series_folders[0], dir.path().to_str().unwrap())
        .unwrap();
    let xml = String::from_utf8(contents(&cbz, "ComicInfo.xml")).unwrap();
    assert!(xml.contains("<Title>見本 v04</Title>"), "{xml}");
    assert!(xml.contains("<Series>見本</Series>"), "{xml}");
    assert!(xml.contains("<Number>4</Number>"), "{xml}");
}

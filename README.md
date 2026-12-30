# ComicEater for Linux

ComicEater is a one-shot Rust CLI for organizing comic archives. It accepts ZIP, CBZ, RAR, CBR, 7z, CB7, and folders of pages. Schedule repeated runs externally. The container runs as UID and GID 1000 and includes 7-Zip, UnRAR, and ImageMagick.

## Try it on a copy

Use an empty working directory with copies of a few books. A successful maintenance run moves files and replaces converted inputs. The queue, library, and maintenance folders should be separate directories. The config directory must be writable for the maintenance lock.

Save this example as `sample/ComicEater.yml` and put a copy of `Example v02.zip` or an image folder named `Example v02` in `sample/inbox`.

```yaml
seriesFolders:
  - seriesRoot: /data/library
    queueFolders: [/data/inbox]
    maintenanceFolder: /data/maintenance
    folderPatterns: ['{{seriesName}}/**/*']
    filePatterns:
      - '{{seriesName}} v{{volumeNumber}}'
      - '{{volumeNumber}}'
      - '{{seriesName}}'
    titleNamingConventions:
      - '{{seriesName}} Vol. {{volumeNumber}}'
      - '{{fileName}}'
    outputNamingConventions:
      - '{{seriesRoot}}{{seriesName}}/{{seriesName}} v{{volumeRange}}'
      - '{{seriesRoot}}{{seriesName}}/{{seriesName}} v{{volumeNumber}}{{volumeVariant}}'
      - '{{seriesRoot}}{{seriesName}}/{{seriesName}} v{{volumeNumber}}'
      - '{{seriesRoot}}{{fileName}}/{{fileName}}'
defaults:
  volumeNumberZeroPadding: 2
  splitAuthorsBy: ['×', '・']
  joinAuthorsBy: '・'
  convertToWebp: true
  filesToAllow: [ComicInfo.xml, ComicEater.json]
  filesToDeleteWithExtensions: [url, ini]
  junkToFilter: ['_', '  ']
```

From the repository root, build the image and preview the configured names.

```sh
docker build -t comiceater:local .
docker run --rm --network none -v "$PWD/sample:/data" comiceater:local \
  --configFile /data/ComicEater.yml --validateConfig -vv
docker run --rm --network none -v "$PWD/sample:/data" comiceater:local \
  --configFile /data/ComicEater.yml --suggestNaming --offline -vv
```

Replace `--suggestNaming` with `--maintainCollection` to process the copies. The example produces `sample/library/Example/Example v02.cbz`. Preview shows the current extension because no conversion runs during a preview. A larger synthetic configuration lives in [the test fixtures](tests/fixtures/ComicEater.sample.yml).

## Commands

| Option | Behavior |
| --- | --- |
| `--maintainCollection` | Wait for stable queues, stage inputs, convert, identify, and organize. |
| `--convertToSeries` | Stage and organize existing files without recompressing pages. |
| `--suggestNaming -vv` | Show proposed names without moving files. Use `--offline` to skip AniList. |
| `--convertToCBZ PATH` | Convert a file, loose image folder, or directory of books in place with the first series configuration. |
| `--setMetaData [PATH]` | Update embedded ComicEater.json and ComicInfo.xml in ZIP or CBZ files. Defaults to configured queues. A supplied path uses the first series configuration. |
| `--showArchives PATH` | Print the archive paths as JSON and write showArchives.json in the current directory. |
| `--validateConfig -vv` | Check YAML, template patterns, and named regular expressions. |
| `--komga` | Request library scans using the configured Komga endpoint. |

Verbosity increases from errors to warnings, information, and debug output with `-v`, `-vv`, and `-vvv`. Camel-case flags also accept kebab-case aliases. Pass Komga settings through `CE_BASE_URL`, `CE_USERNAME`, and `CE_PASSWORD` or a local environment file. Avoid storing credentials in configuration examples. The standalone Komga command needs network access. Explicit `--offline` skips automatic Komga calls during maintenance.

## Naming and processing

- Lists are concatenated in order from each series entry, then `defaults.seriesFolders`, then `defaults`. Later scalar values take precedence. Explicit CLI settings override the file.
- Folder templates start relative to the queue and end with a slash or wildcard. File templates match the stem. The first usable pattern wins. Prefix a custom expression with `regex:` and use named captures such as `(?<seriesName>.+)`. Rust and JavaScript regular expressions have some syntax differences.
- Output templates are tried in order. Each referenced field must be available. Include a fallback based on `{{fileName}}`. The extension is appended automatically. For metadata updates, include patterns for the resulting library names too.
- Volumes, variants, complete ranges, issue numbers, subchapters, authors, publication dates, and publisher fields can be used in templates. A range is split only when every expected volume is present and every page belongs to a volume. Nested archives are processed in a temporary copy.
- `--trimWhiteSpace` trims borders. `--upscale` uses ImageMagick Lanczos scaling at 2×. The legacy Windows neural upscaler is absent. `--splitPages` splits landscape pages near the average dimensions, naming the right half first. Transforms observe EXIF orientation. `convertToWebp` applies to AVIF pages only.
- The CLI retries lock contention up to four times at one-minute intervals. A batch continues after individual conversion errors and exits unsuccessfully if any operation failed. Check the timestamped maintenance directory for retained inputs. Resolve conflicts in `potentialDupes` manually. Return corrected inputs to the queue for another run.
- Komga tagged covers support locally accessible paths and PNG sidecars. External cover search and its query flags are unavailable. Configured automatic downloads are skipped with a warning when online. Metadata updates are explicit and preserve existing JSON history without embedding runtime settings.

## Development

Use Rust 1.90 on Linux with `7z`, `unrar`, `convert`, and `identify` available. The tests generate synthetic fixtures, including stored RAR entries and AVIF pages. Run `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings`.

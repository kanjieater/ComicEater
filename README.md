# ComicEater
ComicEater organizes comic and magazine archives for Komga. The Rust CLI runs on Linux or in Docker.

<img src="https://i.imgur.com/wUoSO0C.png" width="150"/>

## Features
- Supports Rar, Rar5, Zip, 7z, CBZ, CBR, CB7
- Verify archives aren't corrupt using 7Zip
- Verify images aren't corrupt using ImageMagick
- Option to double page dimensions with waifu2x or ImageMagick
- Option to remove white space on margins
- Option to split double pages into individual pages
- Download metadata (from sources like AniList)
- Download missing book covers from BOOK☆WALKER Japan
- Create PNG sidecars from pages in Komga-tagged archives
- Converts all of your archives to the standard CBZ, comic book zip format
- Rename and group files according to downloaded metadata
- Split nested archives into individual archives
- Intelligently split archives based on volume count, eg a single archive named Example v1-3 could be split into 3 separate archives
- Convert a folder of images into an archive - intelligently splitting them according to their volume number
- Easy to understand pattern matching to standardize naming across your library
- Conversion of archives into individual folders so they can be recognized as a series in Komga
- Removes unwanted files such as distributor shortcuts
- Supports a Queue folder that can be used to automatically convert archives on a cron job
- Moves failed conversions to a maintenance folder so you can manually fix and rerun any failed jobs
<!-- - Records file history inside the archive as `ComicEater.json` to show what it was renamed from, split from, etc. and for future possibilities, like reverting changes -->

# Table of Contents

* [Support](#support)
* [Install](#install)
* [Commands](#commands)
* [Maintain Collection](#maintain-collection)
* [Convert to Series](#convert-to-series)
* [Suggest Naming](#suggest-naming)
* [Download Covers](#download-covers)
* [Enhancement Options](#enhancement-options)
* [Config](#config)

# Examples
## Upscale before and after

These screenshots show the original Windows workflow. The optional waifu2x build uses the same noise and scale settings. The standard image uses Lanczos interpolation.

<img src="https://i.imgur.com/xKXGaoD.jpg" width="200"> <img src="https://i.imgur.com/cIAFrjJ.png" width="400">

For a more accurate comparison view [here](https://imgsli.com/NzQ1Njk).

## White space trim:

<img src="https://i.imgur.com/hz3JYeC.jpg" width="400"> <img src="https://i.imgur.com/dQ8BXQD.jpg" width="400">

## Double page split and white space trim:

<img src="https://i.imgur.com/Lk0HvaC.jpg" width="400">

The split places the right page first. [Here](https://twitter.com/kanjieater/status/1299776511252353031)'s an inner book binding example I tweeted about.

<img src="https://i.imgur.com/SLGLBOR.jpg" width="200">&nbsp;<img src="https://i.imgur.com/BI3tY8h.jpg" width="200">

## Converts nested archives
Original archive
<img src="https://i.imgur.com/asRv5B8.png" width="200">

Split archive with covers from the legacy downloader

<img src="https://i.imgur.com/p9cYOza.png" width="800">

Archives read as series in Komga now with metadata from AniList:

<img src="https://i.imgur.com/890oOKx.png" width="800">

Archives read as series in Tachiyomi now with Komga:

<img src="https://i.imgur.com/lUEBDaM.jpg" width="400">


# Support

If you're into this sort of thing, you might be interested in my podcast or the games I stream:

<a href="https://www.youtube.com/channel/UCU1cAd9sJ4HeiBDsjnmifAQ"><img src="https://i.imgur.com/DLNKUcz.png" title="YouTube" width="50" /></a>
&nbsp;&nbsp;&nbsp;&nbsp;
<a href="https://twitter.com/kanjieater"><img src="https://i.imgur.com/KoLnQAl.png" title="twitter"  width="50" /></a>
&nbsp;&nbsp;&nbsp;&nbsp;
<a href="https://www.twitch.tv/kanjieater"><img src="https://i.imgur.com/sGLxgeo.png" title="twitch"  width="50" /></a>
&nbsp;&nbsp;&nbsp;&nbsp;

You can get support here: [Discord](https://discord.com/invite/agbwB4p)

If you find my tools useful please consider supporting via Patreon.

<a href="https://www.patreon.com/kanjieater" rel="nofollow"><img src="https://i.imgur.com/VCTLqLj.png"></a>

# Install

Build with `cargo build --release --locked` on Linux using Rust 1.90, or use the Docker commands below. A native install needs `7z`, `unrar`, and ImageMagick's `convert` and `identify` on PATH. The container includes these tools, uses C.UTF-8 and runs as UID and GID 1000.

### AVIF Support

Check that `convert -version` lists HEIC and WebP. Set `convertToWebp: true` to transcode AVIF pages during conversion. Other page formats retain their original bytes unless you request an enhancement.

### Customize your config file

Use paths visible inside the container. Keep a backup and run the preview on copies before processing a queue.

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

# Commands

| Option | Behavior |
| --- | --- |
| `--maintainCollection` | Wait for stable queues, stage inputs, convert, identify, and organize. |
| `--convertToSeries` | Stage and organize existing files without recompressing pages. |
| `--suggestNaming -vv` | Show proposed names without moving files. Use `--offline` to skip AniList. |
| `--convertToCBZ PATH` | Convert a file, loose image folder, or directory of books in place with the first series configuration. |
| `--setMetaData [PATH]` | Update embedded ComicEater.json and ComicInfo.xml in ZIP or CBZ files. Defaults to configured queues. A supplied path uses the first series configuration. |
| `--showArchives PATH` | Print the archive paths as JSON and write showArchives.json in the current directory. |
| `--validateConfig -vv` | Check YAML, template patterns, and named regular expressions. |
| `--getCovers --downloadCover PATH` | Search for missing covers for one archive or a directory, using the first series configuration. |
| `--komga` | Request library scans using the configured Komga endpoint. |

Verbosity increases from errors to warnings, information, and debug output with `-v`, `-vv`, and `-vvv`. Camel-case flags also accept kebab-case aliases. Pass Komga settings through `CE_BASE_URL`, `CE_USERNAME`, and `CE_PASSWORD` or a local environment file. Avoid storing credentials in configuration examples. The standalone Komga command needs network access. Explicit `--offline` skips automatic Komga calls during maintenance.

## CLI Logging

Use `-vv` for progress. A failed conversion causes a nonzero exit even when other books finish successfully.

# Maintain Collection

`comiceater -vv --configFile ./ComicEater.yml --maintainCollection --offline`

The command waits for stable inputs, stages the queue, converts archives and loose pages, then applies the configured naming rules. Online runs may query AniList and process Komga cover tags and library scans. The command leaves embedded metadata updates to `--setMetaData`.

## Convert to CBZ Flow

1. Validate the archive with 7-Zip or UnRAR and extract it into a temporary folder. For RAR 4 names without Unicode metadata, the Japanese fallback assumes CP932 when the name is invalid UTF-8.
2. Remove configured junk and reject collisions between cleaned names. Process nested archives recursively.
3. Check the pages with ImageMagick and apply any requested enhancements. Split a volume range only if all expected numbers are present and all pages belong to those volumes.
4. Write and test the CBZ before replacing the input. Repeated conversion avoids adding another identical top-level folder.

# Convert to Series

`comiceater -vv --configFile ./ComicEater.yml --convertToSeries --offline`

Stage and rename existing archives without re-encoding pages. The command infers metadata from the file and folder names, optionally looks up the series on AniList, then moves each archive to its configured destination.

# Suggest Naming

`comiceater -vv --configFile ./ComicEater.yml --suggestNaming --offline`

Preview the current input names without moving files. A preview cannot predict how extracted nested archives and volume folders will split.

# Download Covers

The Rust build supports local Komga cover sidecars. Configure `defaults.komga.censorTag` with a tag such as `cover`. An unnumbered tag blurs the first supported page. A tag such as `cover-2` selects the second page. Komga paths must be accessible to the process.

For automatic downloads, set `shouldDownloadCover: true` on the series folder. After a successful move, `--maintainCollection` and `--convertToSeries` search [BOOK☆WALKER Japan](https://bookwalker.jp/) for the individual book. Pass `--downloadCover` to enable this for a single run. Existing images with the same basename are left alone. A failed automatic download logs a warning and leaves the book in place.

To fetch missing covers for existing files, run the following command.

```sh
comiceater --configFile ./ComicEater.yml --getCovers --downloadCover ./books -vv
```

The search sends title, author and volume information to BOOK☆WALKER. Use `--offline` to prevent cover requests. The old Google Images search is no longer available. The new provider needs no browser or API key, and its selection and resolution depend on the catalog.

- `--coverQuery "Example"` replaces the default series and author search terms. The volume or unnumbered title still participates. The catalog ignores legacy Google `site:` filters.
- `--noCoverValidate` accepts the first book result without matching the series and number. Image validation and existing-file protection still apply.
- The same settings can be specified in YAML as `coverQuery` and `noCoverValidate`.

# Enhancement Options

## Upscale

The standard image uses ImageMagick’s Lanczos filter for `--upscale`. For neural upscaling on Linux x86-64, build the optional image with [waifu2x-ncnn-vulkan](https://github.com/nihui/waifu2x-ncnn-vulkan) and its models.

```sh
docker build --target waifu2x -t comiceater:waifu2x .
docker run --rm --network none -v "$PWD/sample:/data" comiceater:waifu2x \
  --configFile /data/ComicEater.yml --offline --upscale --convertToCBZ /data/queue
```

A native installation can set `CE_WAIFU2X` to the executable path. The neural workflow uses noise level 2 and scale 2, then validates each PNG before replacing the staged pages. It requires a working Vulkan driver. The optional image includes Mesa for software rendering, which can be slow. Keep enough free space for the PNG files.

## Trim White Space

`--trimWhiteSpace` trims borders with 30% color tolerance.

## Split Double Pages

`--splitPages` splits landscape pages close to the average page dimensions, right half first. Trimming and scaling run before splitting.

# Setting Metadata

`comiceater -vv --configFile ./ComicEater.yml --setMetaData ./books`

This updates ComicInfo.xml and ComicEater.json in ZIP and CBZ archives. The writer preserves existing JSON history and unknown fields and records a timestamped action. New history entries omit the runtime configuration. A supplied path uses the first series configuration.

# Config

## Descriptions

Each series folder has its own queue, library destination and ordered patterns. Lists concatenate in order from the folder, then `defaults.seriesFolders`, then `defaults`. Later scalar settings take precedence. CLI settings override the file. Each `seriesMapping` rule accepts one alias or a list. The first matching YAML rule wins even if a later alias is longer.

## Patterns
The pattern matching uses the double curly brace syntax `{{metaDataVariableName}}` as a way to indicate where metadata is at.
The pattern matching also uses [glob](https://en.wikipedia.org/wiki/Glob_(programming))-like syntax to allow for subfolder matching. (I never use more than one folder level deep though personally). So something like `{{seriesName}}/**/*` matches the top level folder name as the `seriesName`, and no sub-folders would be used in the metadata.
### Getting Metadata
The `folderPatterns` and `filePatterns` use custom pattern matching to know how to infer metadata from your file names and folders. They use an ordered list, and will take the top pattern it can match with all variables in the pattern.
So if you have a file named `[Bob] MyManga v01`, and file patterns of
- `"VerySpecificPattern[{{authors}}] {{seriesName}} {{volumeNumber}}"`
- `"[{{authors}}] {{seriesName}} v{{volumeNumber}}"`
- `"{{seriesName}}"`
It will automatically infer the author is Bob and the series name should be MyManga, and it contains the first volume. Since the top pattern would not match, it would ignore it (VerySpecificPattern wasn't found in the file name `[Bob] MyManga v01`). Since the `[]` of the `authors` pattern and the space before the `seriesName` and the `v` of the `volumeNumber` were present it matched the second pattern.

If instead the file had been named `Bob's standalone Manga`, it would match the third pattern, giving it a series name of `Bob's standalone Manga`. The author would not be inferred, and the volume number would also be unknown.

### Outputting
Based on the metadata picked up from the file & folder patterns, as well as the metadata gained from external sources like AniList, it will use the `outputNamingConventions` as a prioritized list of ways to name your files. It will not use a pattern unless ALL metadata variables were matched (besides `fileName`, which can be used as a default).

- `"{{seriesRoot}}{{seriesName}}/[{{authors}}] {{seriesName}} - 第{{volumeRange}}巻"`
- `"{{seriesRoot}}{{seriesName}}/[{{authors}}] {{seriesName}} - 第{{volumeNumber}}{{volumeVariant}}巻"`
- `"{{seriesRoot}}{{fileName}}/{{fileName}}"`

The first output pattern would match if `[Bob] MyManga v1-4` wasn't able to be automatically split, and therefore had a `volumeRange`.
The second pattern would be matched if a volume had a single letter after it, as is common in manga distribution:
`[Bob] MyManga v1e`, and would result in: `/YourSeriesRoot/MyManga/[Bob] MyManga - 第1e巻`.
The last case would be a fallback to keeping whatever the files original name was, in case the other metadata variables couldn't be found.

### Recognized Metadata variables

- `{{authors}}` splits on the characters in `splitAuthorsBy`. Use `joinAuthorsBy` to control the separator in output paths.
- `{{volumeNumber}}` supports variants such as `01b` and ranges such as `01-04e`. A year followed by two consecutive issue numbers, such as `2020-21-22`, denotes one publication. Use `{{volumeRange}}` in the naming template to keep both slots. The converter keeps the pages together, and ComicInfo.xml records `21-22` as the number.
- Other input fields include `seriesName`, `totalVolumes`, `subChapter`, `issueNumber`, `publishYear`, `publishMonth`, `publishDay` and `publisher`.
- Output templates can also reference `seriesRoot`, `fileName`, `volumeVariant` and `volumeRange`. Keep a fallback template using `fileName`.

## Clean up

`filesToDeleteWithExtensions` and `filesToDelete` select unwanted files. `filesToAllow` protects explicit exceptions. `junkToFilter` removes literal substrings in order, ignoring case. Underscores and double spaces have special handling. A leading underscore sorts a cover first.

## Metadata

```yaml
defaults:
  contentMetaData:
    languageISO: ja
    manga: YesAndRightToLeft
```

Setting the language to `ja` favors Japanese names over translations.

## Maintenance Folder

Set `maintenanceFolder` outside the queue. Failed conversions stay in the timestamped staging directory. Destination collisions go to `potentialDupes`. Inspect the retained inputs before returning them to a queue. The lock retries four times at one-minute intervals.

# Potential Future Features

- Detect missing volumes and issues
- Preview and undo naming changes interactively
- Record changes to file hashes

## Development

Run `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings`. Archive tests generate their own pages and archive headers.

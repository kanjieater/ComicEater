use crate::format::{join_by, remove_html};
use crate::series_finder::ContentMetaData;
use anyhow::Result;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::Writer;
use std::io::Cursor;

fn write_tag(writer: &mut Writer<Cursor<Vec<u8>>>, tag: &str, value: &str) -> Result<()> {
    writer.write_event(Event::Start(BytesStart::new(tag)))?;
    writer.write_event(Event::Text(BytesText::new(value)))?;
    writer.write_event(Event::End(BytesEnd::new(tag)))?;
    Ok(())
}

/// Render `ComicInfo.xml` matching `lib/comicInfo.js` field mapping.
pub fn render_comic_info_xml(meta: &ContentMetaData, title: Option<&str>) -> Result<String> {
    let mut writer = Writer::new_with_indent(Cursor::new(Vec::new()), b' ', 2);
    writer.write_event(Event::Decl(BytesDecl::new("1.0", Some("utf-8"), None)))?;
    writer.write_event(Event::Start(BytesStart::new("ComicInfo")))?;

    if let Some(t) = title {
        write_tag(&mut writer, "Title", t)?;
    }
    if let Some(ref s) = meta.series_name {
        write_tag(&mut writer, "Series", s)?;
    }
    if let Some(sub) = meta.sub_chapter {
        let base = meta.volume_number.unwrap_or(0);
        write_tag(&mut writer, "Number", &format!("{base}.{sub}"))?;
    } else if let Some(span) = meta.issue_span() {
        write_tag(
            &mut writer,
            "Number",
            &crate::format::format_volume_range(span, None),
        )?;
    } else if let Some(v) = meta.volume_number {
        write_tag(&mut writer, "Number", &v.to_string())?;
    } else if let Some(i) = meta.issue_number {
        write_tag(&mut writer, "Number", &i.to_string())?;
    }
    if let Some(tv) = meta.total_volumes {
        write_tag(&mut writer, "Count", &tv.to_string())?;
    }
    if let Some(ref d) = meta.description {
        let clean = remove_html(d);
        if !clean.is_empty() {
            write_tag(&mut writer, "Summary", &clean)?;
        }
    }
    if let Some(y) = meta.publish_year {
        write_tag(&mut writer, "Year", &y.to_string())?;
    }
    if let Some(m) = meta.publish_month {
        write_tag(&mut writer, "Month", &m.to_string())?;
    }
    if let Some(d) = meta.publish_day {
        write_tag(&mut writer, "Day", &d.to_string())?;
    }
    if !meta.writer.is_empty() {
        write_tag(&mut writer, "Writer", &join_by(&meta.writer, ", "))?;
    } else if !meta.authors.is_empty() {
        write_tag(&mut writer, "Writer", &join_by(&meta.authors, ", "))?;
    }
    if !meta.penciller.is_empty() {
        write_tag(&mut writer, "Penciller", &join_by(&meta.penciller, ", "))?;
    }
    if !meta.inker.is_empty() {
        write_tag(&mut writer, "Inker", &join_by(&meta.inker, ", "))?;
    }
    if let Some(ref p) = meta.publisher {
        write_tag(&mut writer, "Publisher", p)?;
    }
    if !meta.genres.is_empty() {
        write_tag(&mut writer, "Genre", &join_by(&meta.genres, ", "))?;
    }
    if let Some(ref lang) = meta.language_iso {
        write_tag(&mut writer, "LanguageISO", lang)?;
    }
    if let Some(ref m) = meta.manga {
        write_tag(&mut writer, "Manga", m)?;
    }

    writer.write_event(Event::End(BytesEnd::new("ComicInfo")))?;
    let bytes = writer.into_inner().into_inner();
    Ok(String::from_utf8(bytes)?)
}

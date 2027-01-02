//! Old Japanese RAR 4 releases may have only a CP932 name. Decoding after
//! extraction is too late: e.g. the second byte of 表 is a path separator.
//! Only stage an archive when such a name is present. The compressed data,
//! timestamps, and original file are left alone.
use anyhow::{ensure, Context, Result};
use encoding_rs::SHIFT_JIS;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::NamedTempFile;

fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn dword(bytes: &[u8], offset: usize) -> u64 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as u64
}

fn decode_name(header: &mut Vec<u8>, flags: u16) -> Result<bool> {
    let start = if flags & 0x100 != 0 { 40 } else { 32 };
    let end = start + usize::from(word(header, 26));
    let name = header
        .get(start..end)
        .context("Invalid RAR filename length")?;
    if flags & 0x200 != 0 || std::str::from_utf8(name).is_ok() {
        return Ok(false);
    }
    let decoded = SHIFT_JIS
        .decode_without_bom_handling_and_without_replacement(name)
        .context("RAR name is neither UTF-8 nor CP932")?;
    ensure!(!decoded.contains('\0'), "Invalid RAR name");
    ensure!(
        crc32fast::hash(&header[2..]) as u16 == word(header, 0),
        "Bad RAR file header CRC"
    );
    // RAR 4's Unicode flag with no NUL separator denotes a UTF-8 name.
    let bytes = decoded.as_bytes().to_vec();
    let size = u16::try_from(bytes.len())?;
    header.splice(start..end, bytes);
    let len = u16::try_from(header.len())?;
    header[3..5].copy_from_slice(&(flags | 0x200).to_le_bytes());
    header[5..7].copy_from_slice(&len.to_le_bytes());
    header[26..28].copy_from_slice(&size.to_le_bytes());
    let crc = crc32fast::hash(&header[2..]) as u16;
    header[..2].copy_from_slice(&crc.to_le_bytes());
    Ok(true)
}

pub fn stage_legacy_names(path: &Path) -> Result<Option<NamedTempFile>> {
    let mut input = File::open(path)?;
    let mut prefix = [0; 7];
    if input.read(&mut prefix)? != 7 || &prefix != b"Rar!\x1a\x07\0" {
        return Ok(None);
    }
    let mut copy = None;
    let mut copied = 0;
    let length = input.metadata()?.len();
    let mut offset = 7;
    while offset < length {
        input.seek(SeekFrom::Start(offset))?;
        input.read_exact(&mut prefix)?;
        let kind = prefix[2];
        let flags = word(&prefix, 3);
        if kind == 0x7b || (kind == 0x73 && flags & 0x80 != 0) {
            break; // end marker or encrypted headers
        }
        let len = usize::from(word(&prefix, 5));
        ensure!(len >= 7, "Invalid RAR block length");
        let mut header = prefix.to_vec();
        header.resize(len, 0);
        input.read_exact(&mut header[7..])?;
        let mut packed = 0;
        if flags & 0x8000 != 0 || kind == 0x74 {
            ensure!(len >= 11, "Short RAR block");
            packed = dword(&header, 7);
        }
        if kind == 0x74 {
            ensure!(len >= 32, "Short RAR file header");
            if flags & 0x100 != 0 {
                ensure!(len >= 40, "Short large RAR file header");
                packed |= dword(&header, 32) << 32;
            }
            if decode_name(&mut header, flags)? {
                if copy.is_none() {
                    copy = Some(NamedTempFile::new()?);
                }
                let out = copy.as_mut().unwrap();
                input.seek(SeekFrom::Start(copied))?;
                let size = offset - copied;
                ensure!(
                    io::copy(&mut (&mut input).take(size), out)? == size,
                    "Truncated RAR data"
                );
                out.write_all(&header)?;
                copied = offset + len as u64;
            }
        }
        offset = (offset + len as u64)
            .checked_add(packed)
            .context("Invalid RAR data size")?;
        ensure!(offset <= length, "Truncated RAR block");
    }
    if let Some(out) = copy.as_mut() {
        input.seek(SeekFrom::Start(copied))?;
        io::copy(&mut input, out)?;
    }
    Ok(copy)
}

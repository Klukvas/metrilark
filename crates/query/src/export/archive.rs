//! The export zip (docs/contracts/README.md «Состав архива экспорта»):
//! files in the root, stored without compression, names ASCII. The whole
//! archive is at most 1 GiB, so the classic format suffices and no entry
//! needs zip64; a larger one is refused before a byte is written.

use super::csv::CsvFile;
use chrono::{Datelike, NaiveDateTime, Timelike};
use std::io::Write;

/// The decrypted zip limit of `createExport` (`too_large` above it).
pub const MAX_ARCHIVE_BYTES: u64 = 1 << 30;

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_OF_CENTRAL: u32 = 0x0605_4b50;
/// 1.0: stored entries in folders-free archives.
const VERSION_NEEDED: u16 = 10;
/// 2.0, MS-DOS attributes.
const VERSION_MADE_BY: u16 = 20;
const METHOD_STORED: u16 = 0;
const LOCAL_FIXED: u64 = 30;
const CENTRAL_FIXED: u64 = 46;
const END_FIXED: u64 = 22;

#[derive(Debug)]
pub enum ArchiveError {
    /// The archive would exceed [`MAX_ARCHIVE_BYTES`]: `failed` with `too_large`.
    TooLarge {
        bytes: u64,
    },
    /// A name outside `[a-z0-9_]+.csv`, or a repeated one.
    Name(String),
    Write(std::io::Error),
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { bytes } => write!(f, "export archive of {bytes} bytes exceeds 1 GiB"),
            Self::Name(name) => write!(f, "export file name {name:?} is not allowed"),
            Self::Write(error) => write!(f, "export archive write failed: {error}"),
        }
    }
}

impl std::error::Error for ArchiveError {}

/// The size of the archive of `files`: what [`write_archive`] writes.
pub fn archive_size(files: &[CsvFile]) -> u64 {
    let entries: u64 = files
        .iter()
        .map(|file| {
            LOCAL_FIXED + CENTRAL_FIXED + 2 * file.name.len() as u64 + file.bytes.len() as u64
        })
        .sum();
    entries + END_FIXED
}

/// Writes `files` in their order; `modified` is the entries' DOS time.
/// Returns the number of bytes written.
pub fn write_archive(
    files: &[CsvFile],
    modified: NaiveDateTime,
    out: &mut impl Write,
) -> Result<u64, ArchiveError> {
    write_limited(files, modified, MAX_ARCHIVE_BYTES, out)
}

fn write_limited(
    files: &[CsvFile],
    modified: NaiveDateTime,
    limit: u64,
    out: &mut impl Write,
) -> Result<u64, ArchiveError> {
    check_names(files)?;
    let bytes = archive_size(files);
    if bytes > limit {
        return Err(ArchiveError::TooLarge { bytes });
    }
    let (time, date) = dos_time(modified);
    let mut offset: u32 = 0;
    let mut central = Vec::new();
    for file in files {
        let entry = Entry {
            name: file.name.as_bytes(),
            crc: crc32fast::hash(&file.bytes),
            size: narrow(file.bytes.len() as u64),
            time,
            date,
        };
        let mut local = Vec::with_capacity(LOCAL_FIXED as usize + entry.name.len());
        entry.local_header(&mut local);
        out.write_all(&local).map_err(ArchiveError::Write)?;
        out.write_all(&file.bytes).map_err(ArchiveError::Write)?;
        entry.central_header(offset, &mut central);
        offset += narrow(local.len() as u64) + entry.size;
    }
    let count = u16::try_from(files.len()).map_err(|_| ArchiveError::TooLarge { bytes })?;
    let mut end = Vec::with_capacity(END_FIXED as usize);
    put32(&mut end, END_OF_CENTRAL);
    put16(&mut end, 0);
    put16(&mut end, 0);
    put16(&mut end, count);
    put16(&mut end, count);
    put32(&mut end, narrow(central.len() as u64));
    put32(&mut end, offset);
    put16(&mut end, 0);
    out.write_all(&central).map_err(ArchiveError::Write)?;
    out.write_all(&end).map_err(ArchiveError::Write)?;
    Ok(bytes)
}

fn check_names(files: &[CsvFile]) -> Result<(), ArchiveError> {
    let mut seen = std::collections::BTreeSet::new();
    for file in files {
        if !file_name_ok(&file.name) || !seen.insert(file.name.as_str()) {
            return Err(ArchiveError::Name(file.name.clone()));
        }
    }
    Ok(())
}

/// `[a-z0-9_]+.csv`: no folders, no case, nothing a file system rewrites.
pub fn file_name_ok(name: &str) -> bool {
    name.strip_suffix(".csv").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    })
}

/// Sizes below [`MAX_ARCHIVE_BYTES`] fit 32 bits; checked before writing.
fn narrow(value: u64) -> u32 {
    u32::try_from(value).expect("archive size checked against 1 GiB")
}

struct Entry<'a> {
    name: &'a [u8],
    crc: u32,
    size: u32,
    time: u16,
    date: u16,
}

impl Entry<'_> {
    fn common(&self, out: &mut Vec<u8>) {
        put16(out, 0);
        put16(out, METHOD_STORED);
        put16(out, self.time);
        put16(out, self.date);
        put32(out, self.crc);
        put32(out, self.size);
        put32(out, self.size);
        put16(out, self.name.len() as u16);
        put16(out, 0);
    }

    fn local_header(&self, out: &mut Vec<u8>) {
        put32(out, LOCAL_HEADER);
        put16(out, VERSION_NEEDED);
        self.common(out);
        out.extend_from_slice(self.name);
    }

    fn central_header(&self, offset: u32, out: &mut Vec<u8>) {
        put32(out, CENTRAL_HEADER);
        put16(out, VERSION_MADE_BY);
        put16(out, VERSION_NEEDED);
        self.common(out);
        put16(out, 0); // comment length
        put16(out, 0); // disk number
        put16(out, 0); // internal attributes
        put32(out, 0); // external attributes
        put32(out, offset);
        out.extend_from_slice(self.name);
    }
}

/// MS-DOS time and date; before 1980 the format has no value, so it clamps.
fn dos_time(at: NaiveDateTime) -> (u16, u16) {
    let year = at.year().clamp(1980, 2107) as u16;
    let time = ((at.hour() as u16) << 11) | ((at.minute() as u16) << 5) | (at.second() as u16 / 2);
    let date = ((year - 1980) << 9) | ((at.month() as u16) << 5) | at.day() as u16;
    (time, date)
}

fn put16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn file(name: &str, text: &str) -> CsvFile {
        CsvFile {
            name: name.to_owned(),
            bytes: text.as_bytes().to_vec(),
        }
    }

    fn at() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 2)
            .unwrap()
            .and_hms_opt(10, 30, 8)
            .unwrap()
    }

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    /// Reads the archive back through its central directory, as an unzip
    /// tool does: names, offsets, sizes and CRC of every entry.
    fn entries(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
        let end = zip.len() - END_FIXED as usize;
        assert_eq!(u32_at(zip, end), END_OF_CENTRAL);
        let count = u16_at(zip, end + 10) as usize;
        let mut at = u32_at(zip, end + 16) as usize;
        let mut found = Vec::new();
        for _ in 0..count {
            assert_eq!(u32_at(zip, at), CENTRAL_HEADER);
            let crc = u32_at(zip, at + 16);
            let size = u32_at(zip, at + 20) as usize;
            let name_len = u16_at(zip, at + 28) as usize;
            let local = u32_at(zip, at + 42) as usize;
            let name = String::from_utf8(zip[at + 46..at + 46 + name_len].to_vec()).unwrap();
            assert_eq!(u32_at(zip, local), LOCAL_HEADER);
            let data_at = local + LOCAL_FIXED as usize + name_len;
            let data = zip[data_at..data_at + size].to_vec();
            assert_eq!(crc32fast::hash(&data), crc, "{name}");
            found.push((name, data));
            at += CENTRAL_FIXED as usize + name_len;
        }
        found
    }

    #[test]
    fn entries_read_back_in_order_with_their_crc() {
        let files = [file("meta.csv", "a\r\n"), file("data_gaps.csv", "b,c\r\n")];
        let mut zip = Vec::new();
        let written = write_archive(&files, at(), &mut zip).expect("archive");
        assert_eq!(written, zip.len() as u64);
        assert_eq!(written, archive_size(&files));
        let read = entries(&zip);
        assert_eq!(read.len(), 2);
        assert_eq!(read[0], ("meta.csv".to_owned(), b"a\r\n".to_vec()));
        assert_eq!(read[1], ("data_gaps.csv".to_owned(), b"b,c\r\n".to_vec()));
    }

    #[test]
    fn dos_time_of_the_entries() {
        // 10:30:08 → 10<<11 | 30<<5 | 4; 2026-12-02 → 46<<9 | 12<<5 | 2.
        assert_eq!(dos_time(at()), (21444, 23938));
    }

    #[test]
    fn names_outside_the_contract_are_refused() {
        for name in ["Meta.csv", "a/b.csv", ".csv", "meta.txt", "мета.csv"] {
            let refused = write_archive(&[file(name, "x")], at(), &mut Vec::new());
            assert!(matches!(refused, Err(ArchiveError::Name(_))), "{name}");
        }
        let twice = [file("meta.csv", "x"), file("meta.csv", "y")];
        assert!(matches!(
            write_archive(&twice, at(), &mut Vec::new()),
            Err(ArchiveError::Name(_))
        ));
    }

    #[test]
    fn over_the_limit_is_too_large_before_any_byte() {
        let files = [file("overview.csv", "0123456789")];
        let exact = archive_size(&files);
        let mut out = Vec::new();
        let refused = write_limited(&files, at(), exact - 1, &mut out);
        assert!(matches!(refused, Err(ArchiveError::TooLarge { bytes }) if bytes == exact));
        assert!(out.is_empty());
        assert!(write_limited(&files, at(), exact, &mut out).is_ok());
    }
}

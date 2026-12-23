//! Cells and files of an export CSV (docs/contracts/README.md «Состав архива
//! экспорта», ADR-0008 п. 7): UTF-8 with a BOM, `,` between fields, CRLF
//! after every record, the header written as text cells.

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde_json::Number;

/// The UTF-8 byte order mark every export file starts with.
pub const BOM: &[u8] = b"\xEF\xBB\xBF";
const RECORD_END: &str = "\r\n";

/// A first character a spreadsheet may read as a formula or a cell break
/// (threat model: CSV injection), the full-width forms included.
const TRIGGERS: [char; 11] = [
    '=', '+', '-', '@', '\t', '\r', '\n', '\u{FF1D}', '\u{FF0B}', '\u{FF0D}', '\u{FF20}',
];

/// One field of a record, typed as the README's column table types it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// Always quoted, with the `'` guard of `cells.json`.
    Text(String),
    /// The JSON number of the API answer, unquoted and untouched.
    Number(Number),
    Bool(bool),
    /// `YYYY-MM-DD`, a date of the export's timezone.
    Date(NaiveDate),
    /// RFC 3339 in UTC with `Z`.
    Instant(DateTime<Utc>),
    /// An empty field: null stays distinct from the empty text `""`.
    Null,
}

impl Cell {
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    pub(crate) fn encode(&self) -> String {
        match self {
            Self::Text(value) => text_cell(value),
            Self::Number(value) => value.to_string(),
            Self::Bool(value) => value.to_string(),
            Self::Date(value) => value.format("%Y-%m-%d").to_string(),
            Self::Instant(value) => instant_text(*value),
            Self::Null => String::new(),
        }
    }
}

/// RFC 3339 in UTC with `Z` and whole seconds unless the instant has more.
pub fn instant_text(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// A text cell: `'` before a trigger found after leading spaces (looked up
/// on the value as received), then CR and LF become spaces, then RFC 4180
/// quoting with `"` doubled.
pub fn text_cell(value: &str) -> String {
    let rest = value.trim_start_matches(' ');
    let guarded = rest.starts_with(TRIGGERS);
    let mut cell = String::with_capacity(value.len() + 3);
    cell.push('"');
    if guarded {
        cell.push('\'');
    }
    for ch in value.chars() {
        match ch {
            '\r' | '\n' => cell.push(' '),
            '"' => cell.push_str("\"\""),
            other => cell.push(other),
        }
    }
    cell.push('"');
    cell
}

/// One file of the archive: its zip name and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Writes one file record by record; the header goes first.
#[derive(Debug)]
pub struct CsvBuilder {
    name: String,
    text: String,
    columns: usize,
}

impl CsvBuilder {
    pub fn new(name: impl Into<String>, header: &[&str]) -> Self {
        let mut builder = Self {
            name: name.into(),
            text: String::new(),
            columns: header.len(),
        };
        let cells: Vec<Cell> = header.iter().map(|column| Cell::text(*column)).collect();
        builder.record(&cells);
        builder
    }

    /// One record; a record of another width than the header is a bug of
    /// the composer, not of the data.
    pub fn record(&mut self, cells: &[Cell]) {
        assert_eq!(
            cells.len(),
            self.columns,
            "{}: record width must match the header",
            self.name
        );
        let encoded: Vec<String> = cells.iter().map(Cell::encode).collect();
        self.text.push_str(&encoded.join(","));
        self.text.push_str(RECORD_END);
    }

    pub fn finish(self) -> CsvFile {
        let mut bytes = Vec::with_capacity(BOM.len() + self.text.len());
        bytes.extend_from_slice(BOM);
        bytes.extend_from_slice(self.text.as_bytes());
        CsvFile {
            name: self.name,
            bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn file_has_bom_header_and_crlf_after_the_last_record() {
        let mut file = CsvBuilder::new("x.csv", &["metric", "value", "estimate"]);
        file.record(&[
            Cell::text("=1"),
            Cell::Number((-3).into()),
            Cell::Bool(true),
        ]);
        file.record(&[Cell::text(""), Cell::Null, Cell::Bool(false)]);
        let file = file.finish();
        assert_eq!(file.name, "x.csv");
        let expected =
            "\u{FEFF}\"metric\",\"value\",\"estimate\"\r\n\"'=1\",-3,true\r\n\"\",,false\r\n";
        assert_eq!(String::from_utf8(file.bytes).expect("utf-8"), expected);
    }

    #[test]
    fn dates_and_instants_are_unquoted() {
        let at = Utc.with_ymd_and_hms(2026, 11, 11, 22, 0, 0).unwrap();
        assert_eq!(Cell::Instant(at).encode(), "2026-11-11T22:00:00Z");
        let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        assert_eq!(Cell::Date(day).encode(), "2026-11-11");
    }

    #[test]
    fn floats_keep_the_json_spelling() {
        let one = Number::from_f64(1.0).expect("finite");
        assert_eq!(Cell::Number(one).encode(), "1.0");
        let rate = Number::from_f64(-0.0525).expect("finite");
        assert_eq!(Cell::Number(rate).encode(), "-0.0525");
    }

    #[test]
    #[should_panic(expected = "record width")]
    fn a_short_record_is_refused() {
        CsvBuilder::new("x.csv", &["a", "b"]).record(&[Cell::Null]);
    }
}

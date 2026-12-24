//! A spreadsheet file as plain rows of cells: Excel (xlsx, xls, xlsb), ods, or
//! any kind of CSV.

use std::io::Cursor;

use calamine::{Data, DataType, Reader};
use chrono::NaiveDate;

use crate::service::invalid;

#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Empty,
    Text(String),
    Number(f64),
    Day(NaiveDate),
}

impl Cell {
    pub fn text(&self) -> String {
        match self {
            Cell::Empty => String::new(),
            Cell::Text(s) => s.clone(),
            Cell::Number(n) => n.to_string(),
            Cell::Day(d) => d.to_string(),
        }
    }
    pub fn is_empty(&self) -> bool {
        matches!(self, Cell::Empty)
    }
    fn of(s: &str) -> Self {
        let s = s.trim();
        if s.is_empty() {
            Cell::Empty
        } else {
            Cell::Text(s.to_string())
        }
    }
}

#[derive(Debug)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<Cell>>,
}

/// Goes by the content, not by the file's extension: banks like to call an
/// HTML or CSV file "export.xls".
pub fn read(bytes: &[u8]) -> anyhow::Result<Vec<Sheet>> {
    let sheets = if bytes.starts_with(b"PK") || bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        workbook(bytes)?
    } else {
        vec![csv(bytes)?]
    };
    let sheets: Vec<Sheet> = sheets
        .into_iter()
        .filter(|s| s.rows.iter().any(|r| r.iter().any(|c| !c.is_empty())))
        .collect();
    if sheets.is_empty() {
        return Err(invalid("the file is empty"));
    }
    Ok(sheets)
}

fn workbook(bytes: &[u8]) -> anyhow::Result<Vec<Sheet>> {
    let unreadable =
        |e: &dyn std::fmt::Display| invalid(format!("this Excel file cannot be read: {e}"));
    let mut book =
        calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).map_err(|e| unreadable(&e))?;
    let mut out = vec![];
    for name in book.sheet_names() {
        // chart sheets and the like have no cells
        let Ok(range) = book.worksheet_range(&name) else {
            continue;
        };
        let rows = range
            .rows()
            .map(|r| {
                r.iter()
                    .map(|c| match c {
                        Data::Int(i) => Cell::Number(*i as f64),
                        Data::Float(f) => Cell::Number(*f),
                        Data::String(s) => Cell::of(s),
                        Data::DateTime(_) | Data::DateTimeIso(_) => {
                            c.as_datetime().map_or(Cell::Empty, |d| Cell::Day(d.date()))
                        }
                        _ => Cell::Empty,
                    })
                    .collect()
            })
            .collect();
        out.push(Sheet { name, rows });
    }
    Ok(out)
}

fn csv(bytes: &[u8]) -> anyhow::Result<Sheet> {
    let text = decode(bytes)?;
    // Excel's own hint, as a first line of its own
    let (hint, text) = match text.strip_prefix("sep=") {
        Some(rest) => (
            rest.bytes().next(),
            rest.split_once('\n').map_or("", |(_, t)| t),
        ),
        None => (None, text.as_str()),
    };
    let head: String = text.lines().take(30).collect::<Vec<_>>().join("\n");
    let delimiter = hint.unwrap_or_else(|| {
        // the one that splits the most lines into the same number of columns
        let score = |d: u8| {
            let widths: Vec<usize> = parse(&head, d).iter().map(Vec::len).collect();
            let same = |w: usize| widths.iter().filter(|x| **x == w).count();
            widths
                .iter()
                .filter(|w| **w > 1)
                .map(|w| (same(*w), *w))
                .max()
                .unwrap_or((0, 0))
        };
        // on a tie the last one wins
        b"|,\t;"
            .iter()
            .copied()
            .max_by_key(|d| score(*d))
            .unwrap_or(b',')
    });
    Ok(Sheet {
        name: String::new(),
        rows: parse(text, delimiter)
            .iter()
            .map(|r| r.iter().map(|c| Cell::of(c)).collect())
            .collect(),
    })
}

fn parse(text: &str, delimiter: u8) -> Vec<Vec<String>> {
    csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes())
        .into_records()
        .filter_map(Result::ok)
        .map(|r| r.iter().map(str::to_string).collect())
        .collect()
}

/// UTF-8 (with or without a mark), UTF-16 (Excel's "Unicode text"), or else
/// Latin-1, which maps every byte to a character.
fn decode(bytes: &[u8]) -> anyhow::Result<String> {
    let utf16 = |b: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = b.as_chunks().0.iter().map(|c| unit(*c)).collect();
        String::from_utf16_lossy(&units)
    };
    let text = match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => bytes.iter().map(|b| *b as char).collect(),
        },
    };
    if text.contains('\0') || text.trim_start().starts_with("%PDF") {
        return Err(invalid(
            "this is not a spreadsheet: upload an Excel or CSV file",
        ));
    }
    if text
        .trim_start()
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("<html") || s.eq_ignore_ascii_case("<!doc"))
    {
        return Err(invalid(
            "this is a web page saved as a spreadsheet: open it in Excel and save it as .xlsx first",
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(bytes: &[u8]) -> Vec<Vec<String>> {
        read(bytes).unwrap()[0]
            .rows
            .iter()
            .map(|r| r.iter().map(Cell::text).collect())
            .collect()
    }

    #[test]
    fn csv_dialects() {
        let want = vec![vec!["Data", "Suma"], vec!["24.12.2026", "1.234,56"]];
        assert_eq!(rows(b"Data;Suma\n24.12.2026;1.234,56\n"), want);
        assert_eq!(rows(b"sep=;\r\nData;Suma\r\n24.12.2026;1.234,56\r\n"), want);
        assert_eq!(
            rows("\u{feff}Data,Suma\n24.12.2026,\"1.234,56\"\n".as_bytes()),
            want
        );
        let utf16: Vec<u8> = "\u{feff}Data\tSuma\n24.12.2026\t1.234,56\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(rows(&utf16), want);
        assert_eq!(rows(b"Name;X\nCaf\xe9;1\n")[1][0], "Café");
    }

    #[test]
    fn not_a_spreadsheet() {
        assert!(read(b"").is_err());
        assert!(read(b"%PDF-1.7 ...").is_err());
        assert!(read(b"PK\x03\x04garbage").is_err());
        assert!(read(b"<html><table></table></html>").is_err());
    }
}

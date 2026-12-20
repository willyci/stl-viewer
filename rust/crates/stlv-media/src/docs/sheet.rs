//! Spreadsheets (xls, xlsx, xlsm, xlsb, ods) read with calamine, as text cells.

use std::path::Path;

use calamine::{Data, Reader, open_workbook_auto};

/// Rows and columns kept per sheet (the rest is cut off with a note).
const MAX_ROWS: usize = 200_000;
const MAX_COLS: usize = 512;

pub struct Sheet {
    pub name: String,
    /// Row-major cell text, every row `cols` long.
    pub cells: Vec<Vec<String>>,
    pub cols: usize,
    /// 0-based sheet row / column of `cells[0][0]` (for the row numbers and letters).
    pub origin: (u32, u32),
    pub truncated: bool,
}

pub fn load(path: &Path) -> Result<Vec<Sheet>, String> {
    let mut wb = open_workbook_auto(path).map_err(|e| format!("cannot read the workbook: {e}"))?;
    let mut out = Vec::new();
    for name in wb.sheet_names() {
        let range = match wb.worksheet_range(&name) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("sheet {name}: {e}");
                continue;
            }
        };
        let origin = range.start().unwrap_or((0, 0));
        let (h, w) = range.get_size();
        let truncated = h > MAX_ROWS || w > MAX_COLS;
        let cols = w.min(MAX_COLS);
        let cells = range
            .rows()
            .take(MAX_ROWS)
            .map(|r| r.iter().take(cols).map(cell_text).collect())
            .collect();
        out.push(Sheet {
            name,
            cells,
            cols,
            origin,
            truncated,
        });
    }
    if out.is_empty() {
        return Err("the workbook has no readable sheets".into());
    }
    Ok(out)
}

fn cell_text(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => number(*f),
        Data::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
        Data::DateTime(dt) => {
            if dt.is_duration() {
                time_of_day(dt.as_f64())
            } else {
                excel_date(dt.as_f64())
            }
        }
        Data::Error(e) => format!("#{e:?}"),
    }
}

/// Like Excel's General format: integers without ".0", otherwise up to 10 significant
/// decimals.
fn number(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        return format!("{}", f as i64);
    }
    let s = format!("{f:.10}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Excel serial date (days since 1899-12-30) as "YYYY-MM-DD[ HH:MM[:SS]]".
fn excel_date(serial: f64) -> String {
    if !serial.is_finite() {
        return String::new();
    }
    let days = serial.floor() as i64;
    let frac = serial - days as f64;
    // Days from 1970-01-01, then the civil-from-days algorithm (H. Hinnant).
    let z = days - 25569 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    if serial < 1.0 {
        // A time without a date.
        return time_of_day(frac);
    }
    let date = format!("{y:04}-{m:02}-{d:02}");
    if frac.abs() < 1e-9 {
        date
    } else {
        format!("{date} {}", time_of_day(frac))
    }
}

fn time_of_day(frac: f64) -> String {
    let secs = (frac * 86_400.0).round() as i64;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if s == 0 {
        format!("{h:02}:{m:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

/// "A", "B", ... "Z", "AA" ... for a 0-based column.
pub fn column_name(mut c: u32) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(number(5.0), "5");
        assert_eq!(number(3.25), "3.25");
        assert_eq!(excel_date(45000.0), "2023-03-15");
        assert_eq!(excel_date(45000.5), "2023-03-15 12:00");
        assert_eq!(excel_date(0.25), "06:00");
        assert_eq!(column_name(0), "A");
        assert_eq!(column_name(25), "Z");
        assert_eq!(column_name(26), "AA");
        assert_eq!(column_name(701), "ZZ");
        assert_eq!(column_name(702), "AAA");
    }
}

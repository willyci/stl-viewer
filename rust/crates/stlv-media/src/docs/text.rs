//! Text files: decoded from UTF-8 / UTF-16 (BOM or detected), CP437 for .nfo / .diz art,
//! otherwise Windows-1252; split into lines for a line-numbered view.

use std::io::Read;
use std::path::Path;

/// Bytes read; bigger files show their beginning.
const MAX_BYTES: u64 = 32 << 20;
/// Characters shown per line (minified files have megabyte-long lines).
const MAX_LINE_CHARS: usize = 4000;
const TAB: &str = "    ";

pub struct TextDoc {
    pub lines: Vec<String>,
    pub encoding: &'static str,
    /// Only the first [`MAX_BYTES`] were read.
    pub truncated: bool,
    /// Length in characters of the longest shown line.
    pub widest: usize,
}

pub fn load(path: &Path) -> Result<TextDoc, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut bytes = Vec::new();
    file.take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let art = matches!(stlv_core::files::ext_lower(path).as_str(), "nfo" | "diz");
    let (text, encoding) = decode(&bytes, art);
    Ok(from_text(&text, encoding, total > MAX_BYTES))
}

pub(crate) fn from_text(text: &str, encoding: &'static str, truncated: bool) -> TextDoc {
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| {
            let l = l.strip_suffix('\r').unwrap_or(l);
            let mut s = if l.contains('\t') {
                l.replace('\t', TAB)
            } else {
                l.to_string()
            };
            if s.chars().count() > MAX_LINE_CHARS {
                s = s.chars().take(MAX_LINE_CHARS).collect::<String>() + "\u{2026}";
            }
            s
        })
        .collect();
    // A final newline does not start another line.
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    TextDoc {
        lines,
        encoding,
        truncated,
        widest,
    }
}

/// Text and the name of the encoding it was read as.
pub(crate) fn decode(bytes: &[u8], art: bool) -> (String, &'static str) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(rest).into_owned(), "UTF-8");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return (utf16(rest, true), "UTF-16 LE");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return (utf16(rest, false), "UTF-16 BE");
    }
    // UTF-16 without a byte order mark: mostly-zero odd (or even) bytes.
    let sample = &bytes[..bytes.len().min(4096)];
    if sample.len() >= 8 {
        let zeros = |start: usize| {
            sample
                .iter()
                .skip(start)
                .step_by(2)
                .filter(|&&b| b == 0)
                .count()
        };
        let half = sample.len() / 2;
        if zeros(1) * 10 > half * 7 && zeros(0) * 10 < half {
            return (utf16(bytes, true), "UTF-16 LE");
        }
        if zeros(0) * 10 > half * 7 && zeros(1) * 10 < half {
            return (utf16(bytes, false), "UTF-16 BE");
        }
    }
    if art {
        return (bytes.iter().map(|&b| cp437(b)).collect(), "CP437");
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), "UTF-8"),
        // A file cut at MAX_BYTES may end inside a character.
        Err(e) if e.error_len().is_none() && bytes.len() - e.valid_up_to() < 4 => (
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned(),
            "UTF-8",
        ),
        Err(_) => (bytes.iter().map(|&b| cp1252(b)).collect(), "Windows-1252"),
    }
}

fn utf16(bytes: &[u8], little: bool) -> String {
    let units = bytes.chunks_exact(2).map(|c| {
        if little {
            u16::from_le_bytes([c[0], c[1]])
        } else {
            u16::from_be_bytes([c[0], c[1]])
        }
    });
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

/// Windows-1252 (Latin-1 with typographic characters in 0x80..0x9F).
pub(crate) fn cp1252(b: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž',
        '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}',
        'ž', 'Ÿ',
    ];
    match b {
        0x80..=0x9F => HIGH[usize::from(b - 0x80)],
        _ => char::from(b),
    }
}

/// IBM PC code page 437 (the box-drawing characters of .nfo art).
fn cp437(b: u8) -> char {
    const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{A0}";
    if b < 0x80 {
        char::from(b)
    } else {
        HIGH.chars().nth(usize::from(b - 0x80)).unwrap_or('?')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(decode("héllo".as_bytes(), false), ("héllo".into(), "UTF-8"));
        assert_eq!(decode(&[0xEF, 0xBB, 0xBF, b'a'], false).0, "a");
        let le: Vec<u8> = "hi there"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode(&le, false), ("hi there".into(), "UTF-16 LE"));
        assert_eq!(
            decode(&[0x93, b'x', 0x94], false),
            ("“x”".into(), "Windows-1252")
        );
        assert_eq!(decode(&[0xDB, 0xB0, 0xC9], true), ("█░╔".into(), "CP437"));
    }

    #[test]
    fn lines_and_tabs() {
        let d = from_text("a\tb\r\nsecond\n", "UTF-8", false);
        assert_eq!(d.lines, ["a    b", "second"]);
        assert_eq!(d.widest, 6);
        assert_eq!(from_text("", "UTF-8", false).lines, [""]);
    }
}

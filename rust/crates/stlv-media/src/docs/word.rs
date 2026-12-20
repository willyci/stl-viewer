//! Word documents as text blocks: .docx (WordprocessingML), .odt (OpenDocument) and the
//! binary Word 97-2003 .doc (text pieces of the WordDocument stream).

use std::io::Read;
use std::path::Path;

use roxmltree::Node;

use super::Block;

/// Largest XML part read.
const MAX_XML: u64 = 256 << 20;

pub fn load(path: &Path) -> Result<Vec<Block>, String> {
    match stlv_core::files::ext_lower(path).as_str() {
        "docx" => docx(path),
        "odt" => odt(path),
        _ => doc(path),
    }
}

fn zip_part(path: &Path, name: &str) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("not a valid document: {e}"))?;
    let part = zip
        .by_name(name)
        .map_err(|_| format!("not a valid document (no {name})"))?;
    let mut xml = String::new();
    part.take(MAX_XML)
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    Ok(xml)
}

fn parse(xml: &str) -> Result<roxmltree::Document<'_>, String> {
    roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: u32::MAX,
            ..Default::default()
        },
    )
    .map_err(|e| format!("cannot read the document: {e}"))
}

fn is(n: Node, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name
}

fn attr<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name).map(|a| a.value())
}

// ---------------------------------------------------------------------------------------
// docx
// ---------------------------------------------------------------------------------------

fn docx(path: &Path) -> Result<Vec<Block>, String> {
    let xml = zip_part(path, "word/document.xml")?;
    let doc = parse(&xml)?;
    let body = doc
        .descendants()
        .find(|n| is(*n, "body"))
        .ok_or("the document has no body")?;
    let mut out = Vec::new();
    docx_children(body, &mut out);
    Ok(out)
}

fn docx_children(parent: Node, out: &mut Vec<Block>) {
    for n in parent.children() {
        if is(n, "p") {
            out.push(docx_paragraph(n));
        } else if is(n, "tbl") {
            let rows = n
                .children()
                .filter(|r| is(*r, "tr"))
                .map(|r| {
                    r.children()
                        .filter(|c| is(*c, "tc"))
                        .map(|c| {
                            c.children()
                                .filter(|p| is(*p, "p"))
                                .map(docx_text)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .collect()
                })
                .collect();
            out.push(Block::Table(rows));
        } else if is(n, "sdt") || is(n, "sdtContent") || is(n, "customXml") {
            docx_children(n, out);
        }
    }
}

fn docx_text(p: Node) -> String {
    let mut s = String::new();
    for n in p.descendants() {
        if is(n, "t") {
            s.push_str(n.text().unwrap_or(""));
        } else if is(n, "tab") && n.parent().is_some_and(|r| is(r, "r")) {
            s.push('\t');
        } else if is(n, "br") || is(n, "cr") {
            s.push('\n');
        }
        // Field codes (instrText) and deleted text (delText) have their own element names,
        // so they are left out.
    }
    s
}

fn docx_paragraph(p: Node) -> Block {
    let text = docx_text(p);
    let props = p.children().find(|c| is(*c, "pPr"));
    let style = props
        .and_then(|pr| pr.children().find(|c| is(*c, "pStyle")))
        .and_then(|s| attr(s, "val"))
        .unwrap_or("");
    let numbered = props.is_some_and(|pr| pr.children().any(|c| is(c, "numPr")));
    if let Some(level) = heading_level(style) {
        Block::Heading(level, text)
    } else if numbered || style.to_ascii_lowercase().starts_with("list") {
        Block::Bullet(text)
    } else {
        Block::Para(text)
    }
}

/// "Heading1", "heading 2", "Title" ... → level.
fn heading_level(style: &str) -> Option<u8> {
    let s = style.to_ascii_lowercase().replace(' ', "");
    if s == "title" {
        return Some(1);
    }
    if s == "subtitle" {
        return Some(2);
    }
    let n: u8 = s.strip_prefix("heading")?.parse().ok()?;
    Some(n.clamp(1, 6))
}

// ---------------------------------------------------------------------------------------
// odt
// ---------------------------------------------------------------------------------------

fn odt(path: &Path) -> Result<Vec<Block>, String> {
    let xml = zip_part(path, "content.xml")?;
    let doc = parse(&xml)?;
    let text = doc
        .descendants()
        .find(|n| is(*n, "text") && n.parent().is_some_and(|p| is(p, "body")))
        .ok_or("the document has no text")?;
    let mut out = Vec::new();
    odt_children(text, false, &mut out);
    Ok(out)
}

fn odt_children(parent: Node, in_list: bool, out: &mut Vec<Block>) {
    for n in parent.children() {
        if is(n, "h") {
            let level = attr(n, "outline-level")
                .and_then(|l| l.parse().ok())
                .unwrap_or(1u8);
            out.push(Block::Heading(level.clamp(1, 6), odt_text(n)));
        } else if is(n, "p") {
            let t = odt_text(n);
            out.push(if in_list {
                Block::Bullet(t)
            } else {
                Block::Para(t)
            });
        } else if is(n, "list") || is(n, "list-item") {
            odt_children(n, true, out);
        } else if is(n, "table") {
            let rows = n
                .descendants()
                .filter(|r| is(*r, "table-row"))
                .map(|r| {
                    r.children()
                        .filter(|c| is(*c, "table-cell"))
                        .map(|c| {
                            c.children()
                                .filter(|p| is(*p, "p") || is(*p, "h"))
                                .map(odt_text)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .collect()
                })
                .collect();
            out.push(Block::Table(rows));
        } else if is(n, "section") {
            odt_children(n, in_list, out);
        }
    }
}

fn odt_text(p: Node) -> String {
    let mut s = String::new();
    fn walk(n: Node, s: &mut String) {
        for c in n.children() {
            if c.is_text() {
                s.push_str(c.text().unwrap_or(""));
            } else if is(c, "tab") {
                s.push('\t');
            } else if is(c, "line-break") {
                s.push('\n');
            } else if is(c, "s") {
                let n: usize = attr(c, "c").and_then(|v| v.parse().ok()).unwrap_or(1);
                s.push_str(&" ".repeat(n.min(200)));
            } else if is(c, "note") || is(c, "annotation") {
                // Footnotes and comments are not part of the running text.
            } else if c.is_element() {
                walk(c, s);
            }
        }
    }
    walk(p, &mut s);
    s
}

// ---------------------------------------------------------------------------------------
// doc (Word 97-2003)
// ---------------------------------------------------------------------------------------

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn read_stream(cfb: &mut cfb::CompoundFile<std::fs::File>, name: &str) -> Result<Vec<u8>, String> {
    let mut s = cfb
        .open_stream(name)
        .map_err(|_| format!("not a Word document (no {name} stream)"))?;
    let mut v = Vec::new();
    s.read_to_end(&mut v).map_err(|e| e.to_string())?;
    Ok(v)
}

fn doc(path: &Path) -> Result<Vec<Block>, String> {
    let mut cfb = cfb::open(path).map_err(|e| format!("not a Word document: {e}"))?;
    let wd = read_stream(&mut cfb, "/WordDocument")?;
    let bad = || "unsupported Word file".to_string();
    if u16_at(&wd, 0) != Some(0xA5EC) {
        return Err("not a Word 97-2003 document".into());
    }
    let flags = u16_at(&wd, 0x0A).ok_or_else(bad)?;
    if flags & 0x0100 != 0 {
        return Err("the document is password protected".into());
    }
    let table = read_stream(
        &mut cfb,
        if flags & 0x0200 != 0 {
            "/1Table"
        } else {
            "/0Table"
        },
    )?;
    let ccp_text = u32_at(&wd, 0x4C).ok_or_else(bad)? as usize;
    let fc_clx = u32_at(&wd, 0x1A2).ok_or_else(bad)? as usize;
    let lcb_clx = u32_at(&wd, 0x1A6).ok_or_else(bad)? as usize;
    let clx = table.get(fc_clx..fc_clx + lcb_clx).ok_or_else(bad)?;
    let text = doc_text(&wd, clx, ccp_text).ok_or_else(bad)?;
    Ok(doc_blocks(&text))
}

/// The main document text from the piece table in `clx`.
fn doc_text(wd: &[u8], clx: &[u8], ccp_text: usize) -> Option<String> {
    let mut i = 0;
    // Skip Prc entries (formatting) to the Pcdt.
    while clx.get(i) == Some(&1) {
        let cb = u16_at(clx, i + 1)? as usize;
        i += 3 + cb;
    }
    if clx.get(i) != Some(&2) {
        return None;
    }
    let lcb = u32_at(clx, i + 1)? as usize;
    let plc = clx.get(i + 5..i + 5 + lcb)?;
    let n = (lcb.checked_sub(4)?) / 12;
    let mut out = String::new();
    let mut done = 0usize;
    for k in 0..n {
        let (cp0, cp1) = (
            u32_at(plc, k * 4)? as usize,
            u32_at(plc, (k + 1) * 4)? as usize,
        );
        let pcd = 4 * (n + 1) + k * 8;
        let fc = u32_at(plc, pcd + 2)?;
        let count = cp1.saturating_sub(cp0).min(ccp_text.saturating_sub(done));
        if fc & 0x4000_0000 != 0 {
            let off = ((fc & 0x3FFF_FFFF) / 2) as usize;
            out.extend(
                wd.get(off..off + count)?
                    .iter()
                    .map(|&b| super::text::cp1252(b)),
            );
        } else {
            let off = fc as usize;
            let units = wd
                .get(off..off + count * 2)?
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]));
            out.extend(char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')));
        }
        done += count;
        if done >= ccp_text {
            break;
        }
    }
    Some(out)
}

/// Paragraphs of Word's special characters: \r ends a paragraph, 0x07 a table cell,
/// 0x0B is a line break; fields (0x13 code 0x14 result 0x15) show their result.
fn doc_blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para = String::new();
    let mut field_code = 0usize;
    let mut row: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut cell_ended = false;
    for c in text.chars() {
        match c {
            '\u{13}' => field_code += 1,
            '\u{14}' => field_code = field_code.saturating_sub(1),
            '\u{15}' => {}
            _ if field_code > 0 => {}
            '\u{7}' => {
                // Cell end; two in a row end the table row.
                if cell_ended {
                    rows.push(std::mem::take(&mut row));
                    cell_ended = false;
                } else {
                    row.push(std::mem::take(&mut para));
                    cell_ended = true;
                }
                continue;
            }
            '\r' | '\u{C}' => {
                if !rows.is_empty() && row.is_empty() {
                    out.push(Block::Table(std::mem::take(&mut rows)));
                }
                out.push(Block::Para(std::mem::take(&mut para)));
            }
            '\u{B}' => para.push('\n'),
            '\u{1E}' => para.push('-'),
            '\u{1}' | '\u{8}' | '\u{1F}' | '\u{5}' => {}
            c => para.push(c),
        }
        cell_ended = false;
    }
    if !rows.is_empty() {
        out.push(Block::Table(rows));
    }
    if !para.is_empty() {
        out.push(Block::Para(para));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn docx_paragraphs_headings_lists_tables() {
        let xml = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Title here</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Hello </w:t></w:r><w:r><w:tab/><w:t>world</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>item</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:body></w:document>"#;
        let path = std::env::temp_dir().join(format!("stlv-{}.docx", std::process::id()));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(xml.as_bytes()).unwrap();
        zip.finish().unwrap();
        let blocks = load(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            blocks,
            vec![
                Block::Heading(1, "Title here".into()),
                Block::Para("Hello \tworld".into()),
                Block::Bullet("item".into()),
                Block::Table(vec![vec!["a".into(), "b".into()]]),
            ]
        );
    }

    #[test]
    fn doc_special_characters() {
        let t = "Intro\rA\u{7}B\u{7}\u{7}after\rsee \u{13}HYPERLINK x\u{14}link\u{15}.\r";
        assert_eq!(
            doc_blocks(t),
            vec![
                Block::Para("Intro".into()),
                Block::Table(vec![vec!["A".into(), "B".into()]]),
                Block::Para("after".into()),
                Block::Para("see link.".into()),
            ]
        );
    }
}

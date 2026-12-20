//! Read-only documents: text files (with encoding detection), Word (doc, docx, odt),
//! spreadsheets (xls, xlsx, xlsm, xlsb, ods) and PDF (rendered by Windows).

mod pdf;
mod sheet;
mod text;
mod word;

use std::path::Path;

use stlv_core::FileKind;

pub use pdf::{PdfFile, PdfPage};
pub use sheet::{Sheet, column_name};
pub use text::TextDoc;

/// One block of a word-processor document.
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    /// Heading level 1..=6 (Title is 1).
    Heading(u8, String),
    Para(String),
    Bullet(String),
    Table(Vec<Vec<String>>),
}

pub enum Document {
    Text(TextDoc),
    Rich(Vec<Block>),
    Sheets(Vec<Sheet>),
    Pdf(PdfFile),
}

/// Read `path` for display (call off the UI thread). `wake` is called when a PDF page
/// finishes rendering.
pub fn load_document(path: &Path, wake: impl Fn() + Send + 'static) -> Result<Document, String> {
    match FileKind::from_path(path) {
        FileKind::Text => text::load(path).map(Document::Text),
        // Web exports are often HTML / text saved as .xls or .doc: show them as text.
        FileKind::Word => word::load(path)
            .map(Document::Rich)
            .or_else(|e| as_text(path).ok_or(e)),
        FileKind::Sheet => sheet::load(path)
            .map(Document::Sheets)
            .or_else(|e| as_text(path).ok_or(e)),
        FileKind::Pdf => PdfFile::open(path, wake).map(Document::Pdf),
        _ => Err("not a document".into()),
    }
}

/// `path` as text when it looks like text (no NUL bytes near the start).
fn as_text(path: &Path) -> Option<Document> {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    let looks_textual = n > 0 && !head[..n].contains(&0);
    looks_textual
        .then(|| text::load(path).ok())
        .flatten()
        .map(Document::Text)
}

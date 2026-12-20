//! Read-only document viewer: text with line numbers, Word documents as formatted text,
//! spreadsheets as a grid with sheet tabs, and PDF pages rendered by Windows.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use egui::{
    Align2, Color32, FontFamily, FontId, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Ui, pos2, vec2,
};
use stlv_media::docs::{Block, Document, PdfFile, Sheet, TextDoc, column_name};

use crate::{text, theme};

const PAGE_BG: Color32 = Color32::WHITE;
const INK: Color32 = Color32::from_rgb(0x1E, 0x1E, 0x1E);
const GUTTER_BG: Color32 = Color32::from_rgb(0xF3, 0xF3, 0xF3);
const GUTTER_INK: Color32 = Color32::from_rgb(0x8A, 0x8A, 0x8A);
const GRID_LINE: Color32 = Color32::from_rgb(0xDA, 0xDC, 0xE0);
const HEADER_BG: Color32 = Color32::from_rgb(0xEE, 0xEF, 0xF1);
const PDF_BG: Color32 = Color32::from_rgb(0x52, 0x56, 0x59);
const ROW_H: f32 = 18.0;
const CELL_H: f32 = 22.0;
const PDF_GAP: f32 = 12.0;
/// Rendered PDF pages kept around the visible ones.
const PDF_KEEP: u32 = 4;

enum State {
    Empty,
    Loading(PathBuf, Receiver<Result<Document, String>>),
    Ready(Loaded),
    Failed(String),
}

struct Loaded {
    doc: Document,
    sheet: usize,
    /// Column widths per sheet (computed on first show).
    widths: HashMap<usize, Vec<f32>>,
    /// Horizontal scroll of the sheet grid in the last frame (the fixed header follows it).
    sheet_scroll_x: f32,
    pdf: PdfState,
}

#[derive(Default)]
struct PdfState {
    textures: HashMap<u32, (u32, TextureHandle)>,
    /// Pages requested at a width and not delivered yet.
    pending: HashSet<(u32, u32)>,
    zoom: f32,
    current: u32,
}

/// What a finished load reports for the status bar.
pub enum DocLoaded {
    Ok { status: String, contents: String },
    Err(String),
}

pub struct DocView {
    state: State,
    ctx: egui::Context,
}

impl DocView {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            state: State::Empty,
            ctx: ctx.clone(),
        }
    }

    pub fn load(&mut self, path: &Path) {
        let (tx, rx) = channel();
        let p = path.to_path_buf();
        let ctx = self.ctx.clone();
        let wake = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stlv-doc".into())
            .spawn(move || {
                let r = stlv_media::docs::load_document(&p, move || wake.request_repaint());
                let _ = tx.send(r);
                ctx.request_repaint();
            });
        self.state = match spawned {
            Ok(_) => State::Loading(path.to_path_buf(), rx),
            Err(e) => State::Failed(e.to_string()),
        };
    }

    pub fn clear(&mut self) {
        self.state = State::Empty;
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, State::Loading(..))
    }

    /// A finished load, once.
    pub fn poll(&mut self) -> Option<DocLoaded> {
        let State::Loading(path, rx) = &self.state else {
            return None;
        };
        let result = rx.try_recv().ok()?;
        let name = text::basename(path);
        Some(match result {
            Ok(doc) => {
                let (status, contents) = describe(&name, &doc);
                self.state = State::Ready(Loaded {
                    doc,
                    sheet: 0,
                    widths: HashMap::new(),
                    sheet_scroll_x: 0.0,
                    pdf: PdfState {
                        zoom: 1.0,
                        ..Default::default()
                    },
                });
                DocLoaded::Ok { status, contents }
            }
            Err(e) => {
                self.state = State::Failed(e.clone());
                DocLoaded::Err(format!("{name}: {e}"))
            }
        })
    }

    pub fn show(&mut self, ui: &mut Ui, rect: Rect) {
        match &mut self.state {
            State::Empty => {
                ui.painter().rect_filled(rect, 0.0, theme::PANEL_BG);
            }
            State::Loading(..) => {
                ui.painter().rect_filled(rect, 0.0, theme::PANEL_BG);
                crate::overlay::show(ui, rect, "Opening document\u{2026}");
            }
            State::Failed(e) => {
                ui.painter().rect_filled(rect, 0.0, theme::PANEL_BG);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    format!("Cannot show this document:\n{e}"),
                    crate::fonts::regular(13.0),
                    theme::TEXT,
                );
            }
            State::Ready(l) => {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                child.set_clip_rect(ui.clip_rect().intersect(rect));
                let ui = &mut child;
                match &l.doc {
                    Document::Text(t) => text_ui(ui, rect, t),
                    Document::Rich(blocks) => rich_ui(ui, rect, blocks),
                    Document::Sheets(sheets) => sheets_ui(
                        ui,
                        rect,
                        sheets,
                        &mut l.sheet,
                        &mut l.widths,
                        &mut l.sheet_scroll_x,
                    ),
                    Document::Pdf(pdf) => pdf_ui(ui, rect, pdf, &mut l.pdf),
                }
            }
        }
    }
}

/// Status-bar text and the sidebar's "Contents" value.
fn describe(name: &str, doc: &Document) -> (String, String) {
    let n = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let (what, contents) = match doc {
        Document::Text(t) => (
            format!("Text ({})", t.encoding),
            format!(
                "{}{}",
                n(t.lines.len(), "line", "lines"),
                if t.truncated { " (first 32 MB)" } else { "" }
            ),
        ),
        Document::Rich(b) => (
            "Document".to_string(),
            n(
                b.iter()
                    .filter(|b| !matches!(b, Block::Para(p) if p.trim().is_empty()))
                    .count(),
                "paragraph",
                "paragraphs",
            ),
        ),
        Document::Sheets(s) => ("Spreadsheet".to_string(), n(s.len(), "sheet", "sheets")),
        Document::Pdf(p) => ("PDF".to_string(), n(p.pages.len(), "page", "pages")),
    };
    (format!("{what}: {name}  \u{2014}  {contents}"), contents)
}

fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

// ---------------------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------------------

fn text_ui(ui: &mut Ui, rect: Rect, t: &TextDoc) {
    ui.painter().rect_filled(rect, 0.0, PAGE_BG);
    let font = mono(13.0);
    let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
    let digits = t.lines.len().to_string().len() as f32;
    let gutter = digits * char_w + 20.0;
    let content_w = gutter + 10.0 + t.widest as f32 * char_w + 24.0;
    egui::ScrollArea::both()
        .id_salt("doc_text")
        .auto_shrink(false)
        .show_rows(ui, ROW_H, t.lines.len(), |ui, rows| {
            let (r, _) = ui.allocate_exact_size(
                vec2(
                    content_w.max(ui.available_width()),
                    ROW_H * rows.len() as f32,
                ),
                Sense::hover(),
            );
            let p = ui.painter();
            p.rect_filled(
                Rect::from_min_max(r.min, pos2(r.left() + gutter, r.bottom())),
                0.0,
                GUTTER_BG,
            );
            p.vline(r.left() + gutter, r.y_range(), Stroke::new(1.0, GRID_LINE));
            for (i, line_no) in rows.enumerate() {
                let y = r.top() + i as f32 * ROW_H + ROW_H / 2.0;
                p.text(
                    pos2(r.left() + gutter - 8.0, y),
                    Align2::RIGHT_CENTER,
                    (line_no + 1).to_string(),
                    font.clone(),
                    GUTTER_INK,
                );
                let line = &t.lines[line_no];
                if !line.is_empty() {
                    p.text(
                        pos2(r.left() + gutter + 10.0, y),
                        Align2::LEFT_CENTER,
                        line,
                        font.clone(),
                        INK,
                    );
                }
            }
        });
}

// ---------------------------------------------------------------------------------------
// Word
// ---------------------------------------------------------------------------------------

fn rich_ui(ui: &mut Ui, rect: Rect, blocks: &[Block]) {
    ui.painter().rect_filled(rect, 0.0, theme::VIEWER_BG);
    egui::ScrollArea::vertical()
        .id_salt("doc_rich")
        .auto_shrink(false)
        .show(ui, |ui| {
            let page_w = (ui.available_width() - 32.0).clamp(200.0, 820.0);
            let margin = ((ui.available_width() - page_w) / 2.0).max(0.0);
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.add_space(margin);
                egui::Frame::new()
                    .fill(PAGE_BG)
                    .stroke(Stroke::new(1.0, GRID_LINE))
                    .inner_margin(egui::Margin::symmetric(40, 32))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(page_w - 80.0);
                            ui.visuals_mut().override_text_color = Some(INK);
                            ui.spacing_mut().item_spacing.y = 8.0;
                            for (i, b) in blocks.iter().enumerate() {
                                block_ui(ui, i, b);
                            }
                        });
                    });
            });
            ui.add_space(16.0);
        });
}

fn block_ui(ui: &mut Ui, i: usize, b: &Block) {
    match b {
        Block::Heading(level, t) => {
            let size = (24.0 - 2.0 * f32::from(*level)).max(14.0);
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(t).font(crate::fonts::bold(size))).wrap());
        }
        Block::Para(t) if t.trim().is_empty() => {
            ui.add_space(4.0);
        }
        Block::Para(t) => {
            let t = RichText::new(t.replace('\t', "    ")).font(crate::fonts::regular(14.0));
            ui.add(egui::Label::new(t).wrap());
        }
        Block::Bullet(t) => {
            ui.horizontal_top(|ui| {
                ui.add_space(12.0);
                ui.label(RichText::new("\u{2022}").font(crate::fonts::regular(14.0)));
                // Wrap within what is left of the page.
                ui.vertical(|ui| {
                    ui.set_max_width(ui.available_width());
                    let t = RichText::new(t).font(crate::fonts::regular(14.0));
                    ui.add(egui::Label::new(t).wrap());
                });
            });
        }
        Block::Table(rows) => {
            // Share the page width between the columns; cells wrap.
            let cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1) as f32;
            let spacing = 16.0;
            let col_w = ((ui.available_width() - 10.0 - spacing * (cols - 1.0)) / cols).max(40.0);
            egui::Frame::new()
                .stroke(Stroke::new(1.0, GRID_LINE))
                .inner_margin(4.0)
                .show(ui, |ui| {
                    egui::Grid::new(("doc_table", i))
                        .striped(true)
                        .spacing([spacing, 6.0])
                        .max_col_width(col_w)
                        .show(ui, |ui| {
                            for row in rows {
                                for cell in row {
                                    let t = RichText::new(cell).font(crate::fonts::regular(13.0));
                                    ui.add(egui::Label::new(t).wrap());
                                }
                                ui.end_row();
                            }
                        });
                });
        }
    }
}

// ---------------------------------------------------------------------------------------
// Spreadsheets
// ---------------------------------------------------------------------------------------

fn column_widths(ui: &Ui, s: &Sheet) -> Vec<f32> {
    let font = crate::fonts::regular(12.0);
    let char_w = ui.fonts_mut(|f| f.glyph_width(&font, 'n')).max(5.0);
    (0..s.cols)
        .map(|c| {
            let chars = s
                .cells
                .iter()
                .take(400)
                .map(|r| r[c].chars().count())
                .max()
                .unwrap_or(0);
            (chars as f32 * char_w + 14.0).clamp(56.0, 320.0)
        })
        .collect()
}

fn sheets_ui(
    ui: &mut Ui,
    rect: Rect,
    sheets: &[Sheet],
    current: &mut usize,
    widths: &mut HashMap<usize, Vec<f32>>,
    scroll_x: &mut f32,
) {
    ui.painter().rect_filled(rect, 0.0, PAGE_BG);
    let mut area = rect;
    // Sheet tabs along the bottom, like Excel.
    if sheets.len() > 1 {
        let tabs = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 30.0), rect.max);
        area.max.y = tabs.top();
        ui.painter().rect_filled(tabs, 0.0, HEADER_BG);
        let mut tab_ui =
            ui.new_child(egui::UiBuilder::new().max_rect(tabs.shrink2(vec2(6.0, 3.0))));
        egui::ScrollArea::horizontal()
            .id_salt("sheet_tabs")
            .show(&mut tab_ui, |ui| {
                ui.horizontal(|ui| {
                    for (i, s) in sheets.iter().enumerate() {
                        if ui.selectable_label(*current == i, &s.name).clicked() && *current != i {
                            *current = i;
                            *scroll_x = 0.0;
                        }
                    }
                });
            });
    }
    let Some(sheet) = sheets.get(*current) else {
        return;
    };
    let widths = widths
        .entry(*current)
        .or_insert_with(|| column_widths(ui, sheet));
    let font = crate::fonts::regular(12.0);
    let row_head = (sheet.origin.0 as usize + sheet.cells.len())
        .to_string()
        .len() as f32
        * 8.0
        + 18.0;
    let total_w = row_head + widths.iter().sum::<f32>();
    let header = Rect::from_min_size(area.min, vec2(area.width(), CELL_H));
    let body = Rect::from_min_max(pos2(area.left(), header.bottom()), area.max);

    let mut body_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(body)
            .id_salt(("sheet", *current)),
    );
    body_ui.set_clip_rect(ui.clip_rect().intersect(body));
    let out = egui::ScrollArea::both()
        .id_salt(("sheet_scroll", *current))
        .auto_shrink(false)
        .show_rows(&mut body_ui, CELL_H, sheet.cells.len(), |ui, rows| {
            let (r, _) = ui.allocate_exact_size(
                vec2(
                    total_w.max(ui.available_width()),
                    CELL_H * rows.len() as f32,
                ),
                Sense::hover(),
            );
            let clip = ui.clip_rect();
            let p = ui.painter();
            for (i, ri) in rows.enumerate() {
                let y = r.top() + i as f32 * CELL_H;
                let mut x = r.left() + row_head;
                for (c, w) in widths.iter().enumerate() {
                    let cell = Rect::from_min_size(pos2(x, y), vec2(*w, CELL_H));
                    x += w;
                    if cell.right() < clip.left() || cell.left() > clip.right() {
                        continue;
                    }
                    p.rect_stroke(
                        cell,
                        0.0,
                        Stroke::new(1.0, GRID_LINE),
                        egui::StrokeKind::Inside,
                    );
                    let t = &sheet.cells[ri][c];
                    if t.is_empty() {
                        continue;
                    }
                    let numeric = t.parse::<f64>().is_ok();
                    let (anchor, tx) = if numeric {
                        (Align2::RIGHT_CENTER, cell.right() - 5.0)
                    } else {
                        (Align2::LEFT_CENTER, cell.left() + 5.0)
                    };
                    p.with_clip_rect(cell.shrink(1.0).intersect(clip)).text(
                        pos2(tx, cell.center().y),
                        anchor,
                        t,
                        font.clone(),
                        INK,
                    );
                }
                // Row numbers stay at the left edge.
                let rh = Rect::from_min_size(pos2(clip.left(), y), vec2(row_head, CELL_H));
                p.rect_filled(rh, 0.0, HEADER_BG);
                p.rect_stroke(
                    rh,
                    0.0,
                    Stroke::new(1.0, GRID_LINE),
                    egui::StrokeKind::Inside,
                );
                p.text(
                    rh.center(),
                    Align2::CENTER_CENTER,
                    (sheet.origin.0 as usize + ri + 1).to_string(),
                    font.clone(),
                    GUTTER_INK,
                );
            }
        });
    *scroll_x = out.state.offset.x;

    // Column letters, scrolled with the grid.
    let p = ui
        .painter()
        .with_clip_rect(header.intersect(ui.clip_rect()));
    p.rect_filled(header, 0.0, HEADER_BG);
    let mut x = header.left() + row_head - *scroll_x;
    for (c, w) in widths.iter().enumerate() {
        let cell = Rect::from_min_size(pos2(x, header.top()), vec2(*w, CELL_H));
        x += w;
        if cell.right() < header.left() + row_head || cell.left() > header.right() {
            continue;
        }
        p.rect_stroke(
            cell,
            0.0,
            Stroke::new(1.0, GRID_LINE),
            egui::StrokeKind::Inside,
        );
        p.text(
            cell.center(),
            Align2::CENTER_CENTER,
            column_name(sheet.origin.1 + c as u32),
            font.clone(),
            GUTTER_INK,
        );
    }
    let corner = Rect::from_min_size(header.min, vec2(row_head, CELL_H));
    p.rect_filled(corner, 0.0, HEADER_BG);
    p.rect_stroke(
        corner,
        0.0,
        Stroke::new(1.0, GRID_LINE),
        egui::StrokeKind::Inside,
    );
    if sheet.truncated {
        p.text(
            pos2(header.right() - 8.0, header.center().y),
            Align2::RIGHT_CENTER,
            "first 200,000 rows / 512 columns",
            crate::fonts::regular(11.0),
            GUTTER_INK,
        );
    }
}

// ---------------------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------------------

fn pdf_ui(ui: &mut Ui, rect: Rect, pdf: &PdfFile, st: &mut PdfState) {
    ui.painter().rect_filled(rect, 0.0, PDF_BG);
    for page in pdf.poll() {
        st.pending.remove(&(page.index, page.width));
        match page.image {
            Ok(img) => {
                let size = [img.width() as usize, img.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                let tex = ui.ctx().load_texture(
                    format!("pdf_page_{}", page.index),
                    color,
                    TextureOptions::LINEAR,
                );
                st.textures.insert(page.index, (page.width, tex));
            }
            Err(e) => log::warn!("pdf page {}: {e}", page.index + 1),
        }
    }
    if pdf.pages.is_empty() {
        return;
    }
    // Ctrl + wheel zooms.
    let hovered = ui.rect_contains_pointer(rect);
    if hovered {
        let z = ui.input(|i| i.zoom_delta());
        if z != 1.0 {
            st.zoom = (st.zoom * z).clamp(0.25, 5.0);
        }
    }
    let ppp = ui.ctx().pixels_per_point();
    let widest = pdf.pages.iter().map(|p| p[0]).fold(1.0, f32::max);
    let fit = ((rect.width() - 2.0 * PDF_GAP - 14.0) / widest).max(0.05);
    let scale = fit * st.zoom;
    let sizes: Vec<egui::Vec2> = pdf.pages.iter().map(|p| vec2(p[0], p[1]) * scale).collect();
    let total_h: f32 = sizes.iter().map(|s| s.y + PDF_GAP).sum::<f32>() + PDF_GAP;
    let total_w = sizes.iter().map(|s| s.x).fold(0.0, f32::max) + 2.0 * PDF_GAP;
    let mut visible = (u32::MAX, 0u32);
    egui::ScrollArea::both()
        .id_salt("doc_pdf")
        .auto_shrink(false)
        .show_viewport(ui, |ui, viewport| {
            let (r, _) = ui.allocate_exact_size(
                vec2(total_w.max(ui.available_width()), total_h),
                Sense::hover(),
            );
            let mut y = r.top() + PDF_GAP;
            for (i, s) in sizes.iter().enumerate() {
                let i = i as u32;
                let page = Rect::from_min_size(pos2(r.center().x - s.x / 2.0, y), *s);
                y += s.y + PDF_GAP;
                let local = page.translate(-r.min.to_vec2());
                if local.bottom() < viewport.top() || local.top() > viewport.bottom() {
                    continue;
                }
                visible = (visible.0.min(i), visible.1.max(i));
                let p = ui.painter();
                p.rect_filled(
                    page.translate(vec2(2.0, 3.0)),
                    0.0,
                    Color32::from_black_alpha(60),
                );
                p.rect_filled(page, 0.0, PAGE_BG);
                let want = (s.x * ppp).round() as u32;
                let have = st.textures.get(&i).map(|(w, _)| *w);
                if let Some((_, tex)) = st.textures.get(&i) {
                    p.image(
                        tex.id(),
                        page,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                // Re-render when the size changed by more than ~15%.
                let stale =
                    have.is_none_or(|w| (w as f32 - want as f32).abs() > want as f32 * 0.15);
                if stale && !st.pending.iter().any(|(p, _)| *p == i) {
                    pdf.request(i, want);
                    st.pending.insert((i, want.clamp(16, 8192)));
                }
            }
        });
    if visible.0 != u32::MAX {
        st.current = visible.0;
        // Drop pages far from the view.
        let (lo, hi) = (visible.0.saturating_sub(PDF_KEEP), visible.1 + PDF_KEEP);
        st.textures.retain(|i, _| (lo..=hi).contains(i));
    }
    // "Page n / N" badge.
    let label = format!("Page {} / {}", st.current + 1, pdf.pages.len());
    let font = crate::fonts::regular(12.0);
    let g = ui.painter().layout_no_wrap(label, font, Color32::WHITE);
    let badge = Rect::from_min_size(
        pos2(rect.right() - g.size().x - 34.0, rect.top() + 10.0),
        g.size() + vec2(16.0, 8.0),
    );
    ui.painter()
        .rect_filled(badge, 4.0, Color32::from_black_alpha(150));
    ui.painter()
        .galley(badge.min + vec2(8.0, 4.0), g, Color32::WHITE);
}

//! Segoe UI (regular + bold) with Segoe UI Symbol / Segoe UI Emoji fallbacks for the icon
//! glyphs (⚡ ↑ ◀ ▶ 📐 🧱 🏺 🧵 🖼 🎬 🎥 📄 📁). Emoji render as monochrome outlines that take the
//! text color. Missing fonts fall back to egui's defaults.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily, FontId};

use stlv_media::BOLD_FAMILY;

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD_FAMILY.into()))
}

/// Qt `QFontMetrics::averageCharWidth` (rounded OS/2 `xAvgCharWidth`) of Segoe UI.
pub fn avg_char_width(font: &FontId) -> f32 {
    let units = if font.family == FontFamily::Proportional {
        1103.0
    } else {
        1208.0
    };
    (font.size * units / 2048.0).round()
}

pub fn fonts_dir() -> PathBuf {
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(windir).join("Fonts")
}

fn load(name: &str) -> Option<Arc<FontData>> {
    let path = fonts_dir().join(name);
    match std::fs::read(&path) {
        Ok(bytes) => Some(Arc::new(FontData::from_owned(bytes))),
        Err(e) => {
            log::warn!("font {} unavailable: {e}", path.display());
            None
        }
    }
}

/// A large font mapped into memory rather than read: only the pages for glyphs actually
/// drawn get loaded, so the big CJK fonts cost almost nothing until such text appears.
fn map(name: &str) -> Option<Arc<FontData>> {
    let path = fonts_dir().join(name);
    let file = std::fs::File::open(&path)
        .map_err(|e| log::warn!("font {} unavailable: {e}", path.display()))
        .ok()?;
    // SAFETY: Windows system fonts are not modified while in use (the font cache keeps
    // them open), so the mapping stays valid; it lives for the rest of the process.
    let mapped = unsafe { memmap2::Mmap::map(&file) }
        .map_err(|e| log::warn!("font {} not mapped: {e}", path.display()))
        .ok()?;
    let bytes: &'static [u8] = Box::leak(Box::new(mapped));
    Some(Arc::new(FontData::from_static(bytes)))
}

pub fn install(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let egui_defaults = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    let mut add = |key: &str, file: &str| -> Option<String> {
        let data = load(file)?;
        defs.font_data.insert(key.to_string(), data);
        Some(key.to_string())
    };
    let mut cjk = Vec::new();
    for (key, file) in [
        ("microsoft-yahei", "msyh.ttc"),
        ("malgun-gothic", "malgun.ttf"),
    ] {
        if let Some(data) = map(file) {
            cjk.push((key.to_string(), data));
        }
    }
    let mono_defaults = defs
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    // The document viewer's text font (box-drawing characters for .nfo art included).
    let mono = add("consolas", "consola.ttf");
    let regular = add("segoe-ui", "segoeui.ttf");
    let bold = add("segoe-ui-bold", "segoeuib.ttf");
    let fallbacks: Vec<String> = [
        add("segoe-ui-symbol", "seguisym.ttf"),
        add("segoe-ui-emoji", "seguiemj.ttf"),
    ]
    .into_iter()
    .flatten()
    // Chinese / Japanese and Korean text (file names, documents, subtitles).
    .chain(cjk.iter().map(|(k, _)| k.clone()))
    .collect();
    for (key, data) in cjk {
        defs.font_data.insert(key, data);
    }

    let family = |primary: Option<String>| -> Vec<String> {
        primary
            .into_iter()
            .chain(fallbacks.iter().cloned())
            .chain(egui_defaults.iter().cloned())
            .collect()
    };
    let bold_primary = bold.or_else(|| regular.clone());
    defs.families
        .insert(FontFamily::Proportional, family(regular));
    defs.families
        .insert(FontFamily::Name(BOLD_FAMILY.into()), family(bold_primary));
    let mono_family: Vec<String> = mono
        .into_iter()
        .chain(mono_defaults)
        .chain(fallbacks.iter().cloned())
        .collect();
    defs.families.insert(FontFamily::Monospace, mono_family);
    ctx.set_fonts(defs);
}

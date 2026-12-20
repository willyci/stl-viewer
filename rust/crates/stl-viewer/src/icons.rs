//! Emoji icons per file kind (app.py `ThumbnailCard._add_placeholder`) and their tints.

use egui::Color32;
use stlv_core::FileKind;

use crate::theme;

pub const BOLT: &str = "\u{26A1}";
pub const FOLDER: &str = "\u{1F4C1}";

/// Glyph, tint and caption of a thumbnail card placeholder.
pub fn placeholder(kind: FileKind) -> (&'static str, Color32, &'static str) {
    match kind {
        FileKind::Stl => ("\u{1F4D0}", theme::ICON_STL, "STL"),
        FileKind::ThreeMf => ("\u{1F9F1}", theme::ICON_3MF, "3MF"),
        FileKind::Obj => ("\u{1F3FA}", theme::ICON_OBJ, "OBJ"),
        FileKind::Gcode => ("\u{1F9F5}", theme::ICON_GCODE, "G-CODE"),
        FileKind::Ply => ("\u{1F3B2}", theme::ICON_OBJ, "PLY"),
        FileKind::Gltf => ("\u{1F9CA}", theme::ICON_3MF, "GLTF"),
        FileKind::Dae => ("\u{1F9E9}", theme::ICON_STL, "DAE"),
        FileKind::Fbx => ("\u{1F5FF}", theme::ICON_OBJ, "FBX"),
        FileKind::Dxf => ("\u{1F4CF}", theme::ICON_GCODE, "DXF"),
        FileKind::Image | FileKind::Svg => ("\u{1F5BC}", theme::ICON_IMAGE, ""),
        FileKind::Gif => ("\u{1F3AC}", theme::ICON_GIF, ""),
        FileKind::Video => ("\u{1F3A5}", theme::ICON_VIDEO, ""),
        FileKind::Text => ("\u{1F4C3}", theme::ICON_IMAGE, "TEXT"),
        FileKind::Word => ("\u{1F4DD}", theme::ICON_3MF, "DOC"),
        FileKind::Sheet => ("\u{1F4CA}", theme::ICON_GCODE, "SHEET"),
        FileKind::Pdf => ("\u{1F4D5}", theme::ICON_VIDEO, "PDF"),
        FileKind::Other => ("\u{1F4C4}", theme::ICON_IMAGE, ""),
    }
}

/// Glyph and tint of a file row in the tree (folders use the color [`FOLDER`] emoji).
pub fn tree_icon(kind: FileKind) -> (&'static str, Color32) {
    let (glyph, tint, _) = placeholder(kind);
    (glyph, tint)
}

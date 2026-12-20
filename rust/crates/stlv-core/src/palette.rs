//! Light, Windows-style theme colors as `0xRRGGBB` (the 3D viewport keeps its dark gradient).
//! GUI crates convert with e.g. `egui::Color32::from_rgb` via [`rgb`].

pub const fn rgb(hex: u32) -> [u8; 3] {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8]
}

// Accent
pub const ACCENT: u32 = 0x0067C0; // cyan: group titles, hover borders, progress chunks
pub const ACCENT_BUTTON: u32 = 0x0078D4; // "Model Color" button / checked checkbox
pub const ACCENT_PRESSED: u32 = 0x005A9E;
pub const LINK: u32 = 0x0066CC; // clickable path label

// Surfaces
pub const WINDOW_BG: u32 = 0xF0F0F0;
pub const SIDEBAR_BG: u32 = 0xF0F0F0; // sidebar, control deck, video controls
pub const PANEL_BG: u32 = 0xFFFFFF; // group boxes, tree, path edit, progress bar
pub const VIEWER_BG: u32 = 0xFFFFFF; // image viewer, thumbnail grid, status bar
pub const CARD_BG: u32 = 0xF7F7F7;
pub const CARD_HOVER_BG: u32 = 0xE5F1FB;
pub const THUMB_WELL_BG: u32 = 0xFFFFFF; // inner preview area of a thumbnail card
pub const BUTTON_BG: u32 = 0xFDFDFD;
pub const BUTTON_HOVER_BG: u32 = 0xE5F1FB;
pub const BUTTON_PRESSED_BG: u32 = 0xCCE4F7;
pub const TREE_HOVER_BG: u32 = 0xE5F3FF;
pub const TREE_SELECTED_BG: u32 = 0xCCE8FF;
pub const LOADING_CARD_BG: u32 = 0xFFFFFF;
pub const LOADING_TRACK: u32 = 0xE0E0E0;

// Borders
pub const BORDER: u32 = 0xC8C8C8; // group boxes, sidebar edge, cards, separators
pub const BORDER_SUBTLE: u32 = 0xD9D9D9; // tree, path edit
pub const BUTTON_BORDER: u32 = 0xADADAD;
pub const SPLITTER: u32 = 0xE3E3E3;
pub const SCROLL_TRACK: u32 = 0xF0F0F0;
pub const SCROLL_HANDLE: u32 = 0xC2C2C2;

// Text
pub const TEXT: u32 = 0x404040; // labels
pub const TEXT_STRONG: u32 = 0x000000; // header, metadata values
pub const TEXT_BRIGHT: u32 = 0x1A1A1A; // tree items, buttons, combo
pub const TEXT_CARD: u32 = 0x1A1A1A; // card names, loading text
pub const TEXT_MUTED: u32 = 0x6E6E6E; // path edit, time label, progress text

/// Loading overlay veil: white, 80% opaque.
pub const OVERLAY_RGBA: [u8; 4] = [255, 255, 255, 204];

// Placeholder icon tints for thumbnail cards.
pub const ICON_STL: u32 = 0x06B6D4;
pub const ICON_3MF: u32 = 0xEAB308;
pub const ICON_OBJ: u32 = 0xF97316;
pub const ICON_GCODE: u32 = 0x22C55E;
pub const ICON_IMAGE: u32 = 0x6E6E6E;
pub const ICON_GIF: u32 = 0xA855F7;
pub const ICON_VIDEO: u32 = 0xF43F5E;

// 3D viewport (linear 0..1 floats, as configured on the VTK renderer).
pub const VIEWPORT_BG_BOTTOM: [f32; 3] = [0.07, 0.08, 0.11];
pub const VIEWPORT_BG_TOP: [f32; 3] = [0.15, 0.17, 0.22];
pub const DEFAULT_MODEL_COLOR: [f32; 3] = [0.0, 0.94, 1.0];
pub const GRID_COLOR: [f32; 3] = [0.28, 0.33, 0.44];
pub const GRID_OPACITY: f32 = 0.35;
pub const AXIS_LABEL_X: [f32; 3] = [1.0, 0.35, 0.35];
pub const AXIS_LABEL_Y: [f32; 3] = [0.35, 1.0, 0.35];
pub const AXIS_LABEL_Z: [f32; 3] = [0.35, 0.75, 1.0];

//! Medical volumes (NIfTI, VTI, DICOM series) in the preview and the full view: loads the
//! volume on a background thread and shows it with [`VolumeView`], either as 2D slices
//! (with a slice slider) or rendered in 3D, switched by a "2D | 3D" toggle.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use egui::{Rect, Ui};
use stlv_render::{PreparedVolume, ViewPreset, VolumeMode, VolumeView};

enum State {
    Loading(Receiver<Result<PreparedVolume, String>>),
    Ready,
    Failed,
}

pub struct VolumePage {
    pub view: VolumeView,
    /// The file the key below was computed for.
    keyed: Option<PathBuf>,
    key: Option<String>,
    state: Option<State>,
}

/// What a finished load reports for the status bar.
pub enum Loaded {
    Ok(String),
    Err(String),
}

impl VolumePage {
    pub fn new(render_state: &egui_wgpu::RenderState) -> Self {
        Self {
            view: {
                let mut v = VolumeView::new(render_state);
                // Open on the familiar slice view.
                v.slice_mode = true;
                v
            },
            keyed: None,
            key: None,
            state: None,
        }
    }

    /// Whether `path` is shown as a volume (2D slices / 3D).
    pub fn wants(&self, path: &Path) -> bool {
        stlv_media::is_volume_format(path)
    }

    /// Make sure `path`'s volume is loaded or loading. Files of the same DICOM series
    /// share one volume.
    pub fn request(&mut self, path: &Path, ctx: &egui::Context) {
        if self
            .keyed
            .as_deref()
            .is_some_and(|k| crate::tree::same_path(k, path))
        {
            return;
        }
        self.keyed = Some(path.to_path_buf());
        let key = stlv_media::volume_key(path);
        if self.key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.key = Some(key);
        self.view.clear();
        let (tx, rx) = channel();
        let path = path.to_path_buf();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stlv-volume".into())
            .spawn(move || {
                let r = stlv_media::load_volume(&path).map(PreparedVolume::new);
                let _ = tx.send(r);
                ctx.request_repaint();
            });
        self.state = Some(match spawned {
            Ok(_) => State::Loading(rx),
            Err(e) => {
                log::warn!("volume thread: {e}");
                State::Failed
            }
        });
    }

    /// Forget the loaded volume (frees GPU memory).
    pub fn clear(&mut self) {
        self.view.clear();
        self.keyed = None;
        self.key = None;
        self.state = None;
    }

    /// A finished load, once.
    pub fn poll(&mut self) -> Option<Loaded> {
        let Some(State::Loading(rx)) = &self.state else {
            return None;
        };
        let result = rx.try_recv().ok()?;
        Some(match result {
            Ok(v) => {
                let status = describe(&v);
                self.view.set_volume(v);
                self.state = Some(State::Ready);
                Loaded::Ok(status)
            }
            Err(e) => {
                log::warn!("volume: {e}");
                self.state = Some(State::Failed);
                Loaded::Err(e)
            }
        })
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, Some(State::Loading(_)))
    }

    /// Loading failed: the full view shows the 2D image instead.
    pub fn failed(&self) -> bool {
        matches!(self.state, Some(State::Failed))
    }

    /// The volume view with the 2D | 3D toggle (top right), the slice slider in 2D, and in
    /// the full view the settings panel (top left).
    pub fn ui(&mut self, ui: &mut Ui, rect: Rect, full: bool) {
        let view = self.view.show(ui).rect;
        if self.is_loading() {
            crate::overlay::show(ui, rect, "Loading volume\u{2026}");
            return;
        }
        let Some(info) = self.view.info().cloned() else {
            return;
        };
        self.toggle(ui, view);
        if self.view.slice_mode {
            self.slice_slider(ui, view, info.slices());
        }
        // The preview pane has room for the 3D settings; the 2D window needs the full view.
        if full || !self.view.slice_mode {
            self.controls(ui, view, &info);
        }
    }

    fn toggle(&mut self, ui: &Ui, view: Rect) {
        egui::Area::new(egui::Id::new("volume_toggle"))
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(view.right_top() + egui::vec2(-10.0, 10.0))
            .order(egui::Order::Middle)
            .show(ui.ctx(), |ui| {
                panel_frame(ui).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for (label, slices, tip) in [
                            ("2D", true, "Browse the slices"),
                            ("3D", false, "Render the whole volume in 3D"),
                        ] {
                            if ui
                                .selectable_label(self.view.slice_mode == slices, label)
                                .on_hover_text(tip)
                                .clicked()
                            {
                                self.view.slice_mode = slices;
                            }
                        }
                    });
                });
            });
    }

    /// "Slice n / N" slider along the bottom of the 2D view.
    fn slice_slider(&mut self, ui: &Ui, view: Rect, slices: u32) {
        let width = (view.width() - 40.0).clamp(80.0, 520.0);
        egui::Area::new(egui::Id::new("volume_slices"))
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(view.center_bottom() - egui::vec2(0.0, 10.0))
            .order(egui::Order::Middle)
            .show(ui.ctx(), |ui| {
                panel_frame(ui).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let label = format!("Slice {:>3} / {slices}", self.view.slice + 1);
                        let text = ui.label(label);
                        let mut one_based = self.view.slice + 1;
                        ui.spacing_mut().slider_width =
                            (width - text.rect.width() - 16.0).max(40.0);
                        ui.add(
                            egui::Slider::new(&mut one_based, 1..=slices.max(1))
                                .show_value(false)
                                .step_by(1.0),
                        )
                        .on_hover_text("Drag, or scroll the mouse wheel over the image");
                        self.view.slice = one_based.saturating_sub(1);
                    });
                });
            });
    }

    fn controls(&mut self, ui: &mut Ui, view: Rect, info: &stlv_render::VolumeInfo) {
        let pos = view.min + egui::vec2(10.0, 10.0);
        egui::Area::new(egui::Id::new("volume_controls"))
            .fixed_pos(pos)
            .order(egui::Order::Middle)
            .constrain_to(view)
            .show(ui.ctx(), |ui| {
                panel_frame(ui).show(ui, |ui| {
                    ui.set_max_width(240.0);
                    egui::Grid::new("volume_grid")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            if self.view.slice_mode {
                                self.slice_controls(ui, info);
                            } else {
                                self.render_controls(ui, info);
                            }
                        });
                });
            });
    }

    /// 2D: the grey-level window.
    fn slice_controls(&mut self, ui: &mut Ui, info: &stlv_render::VolumeInfo) {
        let (r0, r1) = info.range;
        let unit = if info.hounsfield { " HU" } else { "" };
        let w = &mut self.view.slice_window;
        ui.label("Black:");
        ui.add(
            egui::Slider::new(&mut w.0, r0..=r1)
                .suffix(unit)
                .max_decimals(0),
        );
        ui.end_row();
        ui.label("White:");
        ui.add(
            egui::Slider::new(&mut w.1, r0..=r1)
                .suffix(unit)
                .max_decimals(0),
        );
        ui.end_row();
        if w.1 < w.0 {
            w.1 = w.0;
        }
    }

    /// 3D: render mode, preset, window, opacity, lighting and view direction.
    fn render_controls(&mut self, ui: &mut Ui, info: &stlv_render::VolumeInfo) {
        ui.label("Render:");
        egui::ComboBox::from_id_salt("volume_mode")
            .selected_text(self.view.mode.label())
            .show_ui(ui, |ui| {
                for m in VolumeMode::ALL {
                    ui.selectable_value(&mut self.view.mode, m, m.label());
                }
            });
        ui.end_row();

        ui.label("Preset:");
        let mut preset = self.view.preset;
        egui::ComboBox::from_id_salt("volume_preset")
            .selected_text(preset.label())
            .show_ui(ui, |ui| {
                for &p in info.presets() {
                    ui.selectable_value(&mut preset, p, p.label());
                }
            });
        if preset != self.view.preset {
            self.view.set_preset(preset);
        }
        ui.end_row();

        let (r0, r1) = info.range;
        let unit = if info.hounsfield { " HU" } else { "" };
        let low = if self.view.mode == VolumeMode::Surface {
            "Threshold:"
        } else {
            "Low:"
        };
        ui.label(low);
        ui.add(
            egui::Slider::new(&mut self.view.window.0, r0..=r1)
                .suffix(unit)
                .max_decimals(0),
        );
        ui.end_row();
        if self.view.mode != VolumeMode::Surface {
            ui.label("High:");
            ui.add(
                egui::Slider::new(&mut self.view.window.1, r0..=r1)
                    .suffix(unit)
                    .max_decimals(0),
            );
            ui.end_row();
        }
        if self.view.window.1 < self.view.window.0 {
            self.view.window.1 = self.view.window.0;
        }
        if self.view.mode == VolumeMode::Volume {
            ui.label("Opacity:");
            ui.add(egui::Slider::new(&mut self.view.opacity, 0.01..=1.0).logarithmic(true));
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut self.view.shading, "Lighting");
            ui.end_row();
        }
        ui.label("View:");
        ui.horizontal(|ui| {
            for (label, p) in [
                ("Front", ViewPreset::Front),
                ("Side", ViewPreset::Left),
                ("Top", ViewPreset::Top),
            ] {
                if ui.small_button(label).clicked() {
                    self.view.set_view(p);
                }
            }
        });
        ui.end_row();
    }
}

fn panel_frame(ui: &Ui) -> egui::Frame {
    egui::Frame::popup(ui.style())
        .fill(egui::Color32::from_rgba_unmultiplied(250, 250, 252, 235))
        .inner_margin(6.0)
}

/// Status-bar text for a loaded volume.
fn describe(v: &PreparedVolume) -> String {
    let [x, y, z] = v.source_dims;
    let [sx, sy, sz] = v.spacing;
    let mut s = format!(
        "Volume: {} \u{2014} {x}\u{00D7}{y}\u{00D7}{z} voxels",
        v.description
    );
    if v.dims.map(|d| d as usize) != v.source_dims {
        let [a, b, c] = v.dims;
        s.push_str(&format!(" (shown at {a}\u{00D7}{b}\u{00D7}{c})"));
    }
    s.push_str(&format!(", {sx:.2}\u{00D7}{sy:.2}\u{00D7}{sz:.2} mm"));
    s
}

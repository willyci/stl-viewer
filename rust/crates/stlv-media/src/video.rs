use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense, Shape,
    Slider, Stroke, TextureHandle, TextureOptions, UiBuilder, pos2, vec2,
};
use stlv_core::format::format_mmss;
use stlv_core::palette::{
    ACCENT, ACCENT_BUTTON, BORDER, BUTTON_BG, BUTTON_BORDER, BUTTON_HOVER_BG, BUTTON_PRESSED_BG,
    SIDEBAR_BG, TEXT_BRIGHT, TEXT_MUTED, TEXT_STRONG,
};

use crate::mf::{Cmd, Engine};
use crate::{Waker, color, texture_side_limit};

const BAR_HEIGHT: f32 = 50.0;
/// Seek-bar hover previews fit in this box (points).
const PREVIEW_MAX: (u32, u32) = (176, 120);

/// Frames for the seek-bar hover preview, made on a background thread.
struct Strip {
    rx: Receiver<(f64, f64, egui::ColorImage)>,
    /// `(seconds, texture)` in time order.
    frames: Vec<(f64, TextureHandle)>,
    /// Seconds between frames, once the first one arrives.
    every: Option<f64>,
    cancel: Arc<AtomicBool>,
}

impl Strip {
    fn spawn(path: &Path, waker: Waker) -> Self {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let path = path.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("stlv-video-strip".into())
            .spawn(move || {
                // Retina-sharp: twice the display size.
                let max = (PREVIEW_MAX.0 * 2, PREVIEW_MAX.1 * 2);
                let result = crate::video_thumb::video_strip(&path, max, &stop, |t, every, img| {
                    let size = [img.width() as usize, img.height() as usize];
                    let image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                    let sent = tx.send((t, every, image)).is_ok();
                    waker.wake();
                    sent
                });
                if let Err(e) = result {
                    log::debug!("no seek previews for {}: {e}", path.display());
                }
            });
        if let Err(e) = spawned {
            log::warn!("cannot start video preview thread: {e}");
        }
        Self {
            rx,
            frames: Vec::new(),
            every: None,
            cancel,
        }
    }

    fn pump(&mut self, ctx: &egui::Context) {
        while let Ok((t, every, image)) = self.rx.try_recv() {
            self.every = Some(every);
            let tex = ctx.load_texture(
                format!("stlv-video-strip-{t}"),
                image,
                TextureOptions::LINEAR,
            );
            self.frames.push((t, tex));
        }
    }

    /// The frame for `t` seconds: the last one at or before it.
    fn at(&self, t: f64) -> Option<&TextureHandle> {
        let i = self.frames.partition_point(|(ft, _)| *ft <= t + 1e-6);
        self.frames.get(i.checked_sub(1)?).map(|(_, tex)| tex)
    }
}

impl Drop for Strip {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Expected effect of commands the engine thread has not applied yet, so the API and the
/// buttons reflect a click immediately.
#[derive(Clone, Copy, Debug, Default)]
struct Pending {
    seq: u64,
    paused: Option<bool>,
    position: Option<f64>,
}

/// Playback state as the UI should see it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Snapshot {
    position: f64,
    duration: Option<f64>,
    paused: bool,
    ended: bool,
}

impl Snapshot {
    /// Nothing open: the button offers "Play", the time reads 00:00 / 00:00.
    const IDLE: Self = Self {
        position: 0.0,
        duration: None,
        paused: true,
        ended: false,
    };

    fn playing(&self) -> bool {
        !self.paused && !self.ended
    }

    /// Overlay `pending` unless the engine already applied its last command.
    fn with_pending(mut self, pending: &Pending, applied: u64) -> Self {
        if applied < pending.seq {
            if let Some(p) = pending.paused {
                self.paused = p;
                if !p {
                    self.ended = false;
                }
            }
            if let Some(t) = pending.position {
                self.position = t;
                self.ended = false;
            }
        }
        self
    }
}

/// Video playback with a play/pause icon, seek slider, time label, and a speaker icon
/// (mute) with a small volume slider.
///
/// Decoding and audio run in Windows Media Foundation on a dedicated thread; frames are
/// copied into an egui texture. Mute and volume persist across `open` calls.
pub struct VideoPlayer {
    engine: Option<Engine>,
    texture: Option<TextureHandle>,
    frames_shown: u64,
    muted: bool,
    /// Audio volume, 0 to 1.
    volume: f32,
    /// Slider value (ms) while the user drags it.
    drag_ms: Option<f64>,
    last_output: Option<[u32; 2]>,
    pending: Pending,
    waker: Waker,
    strip: Option<Strip>,
}

impl Default for VideoPlayer {
    fn default() -> Self {
        Self {
            engine: None,
            texture: None,
            frames_shown: 0,
            muted: false,
            volume: 1.0,
            drag_ms: None,
            last_output: None,
            pending: Pending::default(),
            waker: Waker::default(),
            strip: None,
        }
    }
}

impl VideoPlayer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open and immediately start playing `path`.
    pub fn open(&mut self, path: &Path) -> Result<(), String> {
        self.stop();
        let engine = Engine::open(path, self.muted, f64::from(self.volume), self.waker.clone())?;
        self.engine = Some(engine);
        self.strip = Some(Strip::spawn(path, self.waker.clone()));
        Ok(())
    }

    /// Stop playback and release the media.
    pub fn stop(&mut self) {
        if let Some(mut engine) = self.engine.take() {
            engine.shutdown();
        }
        self.texture = None;
        self.frames_shown = 0;
        self.drag_ms = None;
        self.last_output = None;
        self.pending = Pending::default();
        self.strip = None;
    }

    pub fn is_open(&self) -> bool {
        self.engine.is_some()
    }

    /// Resume (or restart from the beginning once ended).
    pub fn play(&mut self) {
        if let Some(seq) = self.send(Cmd::Play) {
            self.pending = Pending {
                seq,
                paused: Some(false),
                ..self.pending
            };
        }
    }

    pub fn pause(&mut self) {
        if let Some(seq) = self.send(Cmd::Pause) {
            self.pending = Pending {
                seq,
                paused: Some(true),
                ..self.pending
            };
        }
    }

    /// The Play/Pause button: pause when playing, otherwise play (from the start once ended).
    pub fn toggle_playback(&mut self) {
        if self.is_playing() {
            self.pause()
        } else {
            self.play()
        }
    }

    /// Playing (not paused and not at the end).
    pub fn is_playing(&self) -> bool {
        self.snapshot().is_some_and(|s| s.playing())
    }

    /// Reached the end of the media (the button then reads "Play").
    pub fn is_ended(&self) -> bool {
        self.snapshot().is_some_and(|s| s.ended)
    }

    /// Seek to `ms` (clamped by the engine to the media length).
    pub fn seek_ms(&mut self, ms: u64) {
        let t = ms as f64 / 1000.0;
        if let Some(seq) = self.send(Cmd::Seek(t)) {
            self.pending = Pending {
                seq,
                position: Some(t),
                ..self.pending
            };
        }
    }

    pub fn position_ms(&self) -> u64 {
        self.snapshot().map_or(0, |s| secs_to_ms(s.position))
    }

    /// Media length; `None` while unknown.
    pub fn duration_ms(&self) -> Option<u64> {
        self.snapshot().and_then(|s| s.duration.map(secs_to_ms))
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.send(Cmd::SetMuted(muted));
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// Set the audio volume (0 to 1); raising it above 0 also unmutes.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.send(Cmd::SetVolume(f64::from(self.volume)));
        if self.muted && self.volume > 0.0 {
            self.set_muted(false);
        }
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// Native video size (display aspect), once known.
    pub fn video_size(&self) -> Option<[u32; 2]> {
        self.engine.as_ref().and_then(|e| e.status().video_size)
    }

    /// Playback error reported after `open` returned.
    pub fn error(&self) -> Option<String> {
        self.engine.as_ref().and_then(|e| e.status().error.clone())
    }

    /// Frames uploaded to the screen since `open`.
    pub fn frames_shown(&self) -> u64 {
        self.frames_shown
    }

    fn send(&mut self, cmd: Cmd) -> Option<u64> {
        self.engine.as_mut().map(|e| e.send(cmd))
    }

    fn snapshot(&self) -> Option<Snapshot> {
        let s = self.engine.as_ref()?.status();
        let snap = Snapshot {
            position: s.position,
            duration: s.duration,
            paused: s.paused,
            ended: s.ended,
        };
        Some(snap.with_pending(&self.pending, s.applied))
    }

    /// Video surface (black, aspect-fit) above a 50 px control bar.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.waker.set(&ctx);
        let rect = ui.available_rect_before_wrap();
        ui.allocate_rect(rect, Sense::hover());
        let bar_h = BAR_HEIGHT.min(rect.height());
        let video_rect = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.max.y - bar_h));
        let bar_rect = Rect::from_min_max(pos2(rect.min.x, rect.max.y - bar_h), rect.max);

        // Take the newest frame without holding the status lock during the upload.
        let (frame, video_size, error) = match &self.engine {
            Some(e) => {
                let mut s = e.status();
                (s.frame.take(), s.video_size, s.error.clone())
            }
            None => (None, None, None),
        };
        let snap = self.snapshot().unwrap_or(Snapshot::IDLE);
        // Frames come at the requested display size; one transferred at native size before
        // the first request may exceed the GPU's texture limit and is skipped.
        let limit = texture_side_limit(&ctx, usize::MAX);
        if let Some(f) = frame.filter(|f| f.size[0] <= limit && f.size[1] <= limit) {
            let image = egui::ColorImage::new(f.size, f.pixels);
            match &mut self.texture {
                Some(t) => t.set(image, TextureOptions::LINEAR),
                None => {
                    self.texture =
                        Some(ctx.load_texture("stlv-video", image, TextureOptions::LINEAR))
                }
            }
            self.frames_shown += 1;
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(video_rect, 0.0, Color32::BLACK);
        if let Some([vw, vh]) = video_size {
            let fit = aspect_fit(video_rect, vw as f32 / vh as f32);
            let ppp = ctx.pixels_per_point();
            let side = |v: f32| ((v * ppp).round().max(1.0) as usize).min(limit) as u32;
            let out = [side(fit.width()), side(fit.height())];
            if self.last_output != Some(out) {
                self.last_output = Some(out);
                self.send(Cmd::OutputSize(out));
            }
            if let Some(t) = &self.texture {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(t.id(), fit, uv, Color32::WHITE);
            }
        }
        if let Some(err) = &error {
            painter.text(
                video_rect.center(),
                Align2::CENTER_CENTER,
                format!("Cannot play video.\n{err}"),
                FontId::proportional(13.0),
                color(TEXT_MUTED),
            );
        }

        if let Some(strip) = &mut self.strip {
            strip.pump(&ctx);
        }
        self.control_bar(ui, bar_rect, snap, video_rect);
    }

    fn control_bar(&mut self, ui: &mut egui::Ui, bar: Rect, snap: Snapshot, video: Rect) {
        let painter = ui.painter_at(bar);
        painter.rect_filled(bar, 0.0, color(SIDEBAR_BG));
        painter.hline(
            bar.x_range(),
            bar.top() + 0.5,
            Stroke::new(1.0, color(BORDER)),
        );
        let inner = Rect::from_min_max(bar.min + vec2(15.0, 5.0), bar.max - vec2(15.0, 5.0));
        if !inner.is_positive() {
            return;
        }
        let mut ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        style_controls(ui.style_mut());
        ui.spacing_mut().item_spacing.x = 15.0;
        let enabled = self.engine.is_some();
        let button_h = 30.0f32.min(inner.height());

        let playing = snap.playing();
        let play = ui
            .add_enabled(
                enabled,
                Button::new("").min_size(vec2(button_h + 8.0, button_h)),
            )
            .on_hover_text(if playing { "Pause" } else { "Play" });
        paint_play_icon(&ui, play.rect, playing, icon_color(&play, enabled));
        if play.clicked() {
            self.toggle_playback();
        }

        let dur_ms = snap.duration.map_or(0.0, |d| (d * 1000.0).floor());
        let pos_ms = (snap.position * 1000.0).clamp(0.0, dur_ms);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Volume: a small slider, then (to its left) the speaker icon that mutes.
            let silent = self.muted || self.volume <= 0.0;
            let mut vol = if self.muted { 0.0 } else { self.volume };
            ui.spacing_mut().slider_width = VOLUME_SLIDER_W;
            let vol_resp = ui
                .add_enabled(
                    enabled,
                    Slider::new(&mut vol, 0.0..=1.0)
                        .show_value(false)
                        .trailing_fill(true),
                )
                .on_hover_text(format!("Volume {:.0}%", vol * 100.0));
            if vol_resp.changed() {
                self.set_volume(vol);
            }
            if vol_resp.hovered() && enabled {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    self.set_volume(vol + scroll / 500.0);
                }
            }
            ui.add_space(-9.0);
            let speaker = ui
                .add_enabled(
                    enabled,
                    Button::new("").frame(false).min_size(vec2(26.0, button_h)),
                )
                .on_hover_text(if silent { "Unmute" } else { "Mute" });
            paint_speaker_icon(
                ui,
                speaker.rect,
                if silent { 0.0 } else { self.volume },
                icon_color(&speaker, enabled),
            );
            if speaker.clicked() {
                if self.muted {
                    self.set_muted(false);
                    if self.volume <= 0.0 {
                        self.set_volume(0.5);
                    }
                } else {
                    self.set_muted(true);
                }
            }
            let shown_pos = self.drag_ms.unwrap_or(pos_ms);
            let time = format!(
                "{} / {}",
                format_mmss(shown_pos as u64),
                format_mmss(dur_ms as u64)
            );
            ui.label(RichText::new(time).size(11.0).color(color(TEXT_MUTED)));

            ui.spacing_mut().slider_width = ui.available_width().max(20.0);
            let mut value = shown_pos;
            // An empty range would park the handle mid-rail; Qt shows it at 0.
            let slider = Slider::new(&mut value, 0.0..=dur_ms.max(1.0))
                .show_value(false)
                .trailing_fill(true);
            let resp = ui.add_enabled(enabled && dur_ms > 0.0, slider);
            if dur_ms > 0.0
                && let Some(p) = resp.hover_pos()
            {
                // egui's slider keeps the handle's radius free at both ends of the rail.
                let rail = resp.rect.x_range().shrink(resp.rect.height() / 2.5);
                let f = ((p.x - rail.min) / rail.span().max(1.0)).clamp(0.0, 1.0);
                let t = f64::from(f) * dur_ms / 1000.0;
                let x = rail.min + f * rail.span();
                self.paint_seek_preview(ui, t, x, bar, video);
            }
            if resp.dragged() || resp.drag_started() {
                if self.drag_ms != Some(value) {
                    self.drag_ms = Some(value);
                    self.seek_ms(value as u64);
                }
            } else {
                if resp.changed() {
                    self.seek_ms(value as u64); // click on the rail / keyboard
                }
                self.drag_ms = None;
            }
        });
    }
}

impl VideoPlayer {
    /// The frame near `t` seconds and the time, in a box above the seek bar at `x`.
    fn paint_seek_preview(&self, ui: &egui::Ui, t: f64, x: f32, bar: Rect, video: Rect) {
        let tex = self.strip.as_ref().and_then(|s| s.at(t));
        let label_h = 18.0;
        let pad = 3.0;
        let img = tex.map_or(egui::Vec2::ZERO, |tex| {
            let s = tex.size_vec2();
            let k = (PREVIEW_MAX.0 as f32 / s.x)
                .min(PREVIEW_MAX.1 as f32 / s.y)
                .min((video.height() - 2.0 * pad - label_h - 6.0).max(20.0) / s.y);
            s * k
        });
        let w = img.x.max(54.0) + 2.0 * pad;
        let h = img.y + label_h + 2.0 * pad;
        let left = (x - w / 2.0).clamp(
            video.left() + 2.0,
            (video.right() - w - 2.0).max(video.left()),
        );
        let frame = Rect::from_min_size(pos2(left, bar.top() - h - 4.0), vec2(w, h));
        let painter = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::new("stlv-video-seek-preview"),
        ));
        painter.rect(
            frame,
            CornerRadius::same(4),
            Color32::from_black_alpha(220),
            Stroke::new(1.0, Color32::from_white_alpha(60)),
            egui::StrokeKind::Inside,
        );
        if let Some(tex) = tex {
            let r = Rect::from_center_size(
                pos2(frame.center().x, frame.top() + pad + img.y / 2.0),
                img,
            );
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(tex.id(), r, uv, Color32::WHITE);
        }
        painter.text(
            pos2(frame.center().x, frame.bottom() - pad - label_h / 2.0),
            Align2::CENTER_CENTER,
            format_mmss((t * 1000.0) as u64),
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn secs_to_ms(s: f64) -> u64 {
    if s.is_finite() && s > 0.0 {
        (s * 1000.0) as u64
    } else {
        0
    }
}

/// Largest rect of the given aspect (w / h) centered in `area`.
fn aspect_fit(area: Rect, aspect: f32) -> Rect {
    if !(aspect.is_finite() && aspect > 0.0 && area.is_positive()) {
        return area;
    }
    let (w, h) = if area.width() / area.height() > aspect {
        (area.height() * aspect, area.height())
    } else {
        (area.width(), area.width() / aspect)
    };
    Rect::from_center_size(area.center(), vec2(w, h))
}

/// Width of the volume slider next to the speaker icon.
const VOLUME_SLIDER_W: f32 = 70.0;

fn icon_color(resp: &egui::Response, enabled: bool) -> Color32 {
    if !enabled {
        color(TEXT_MUTED)
    } else if resp.hovered() {
        color(TEXT_STRONG)
    } else {
        color(TEXT_BRIGHT)
    }
}

/// A play triangle, or two pause bars, centered in `rect`.
fn paint_play_icon(ui: &egui::Ui, rect: Rect, playing: bool, c: Color32) {
    let p = ui.painter();
    let s = (rect.height() * 0.42).min(13.0);
    let ctr = rect.center();
    if playing {
        let (w, gap) = (s * 0.32, s * 0.28);
        for dx in [-(gap / 2.0 + w), gap / 2.0] {
            let r = Rect::from_min_size(pos2(ctr.x + dx, ctr.y - s / 2.0), vec2(w, s));
            p.rect_filled(r, CornerRadius::same(1), c);
        }
    } else {
        // Optical centering: shift right a little.
        let x = ctr.x - s * 0.38;
        p.add(Shape::convex_polygon(
            vec![
                pos2(x, ctr.y - s / 2.0),
                pos2(x + s * 0.9, ctr.y),
                pos2(x, ctr.y + s / 2.0),
            ],
            c,
            Stroke::NONE,
        ));
    }
}

/// A speaker with 0-2 sound waves by volume, or a cross when silent.
fn paint_speaker_icon(ui: &egui::Ui, rect: Rect, volume: f32, c: Color32) {
    let p = ui.painter();
    let s = (rect.height() * 0.5).min(14.0);
    let ctr = rect.center();
    let left = ctr.x - s * 0.75;
    let (h, bh) = (s / 2.0, s * 0.22);
    p.add(Shape::convex_polygon(
        vec![
            pos2(left, ctr.y - bh),
            pos2(left + s * 0.3, ctr.y - bh),
            pos2(left + s * 0.7, ctr.y - h),
            pos2(left + s * 0.7, ctr.y + h),
            pos2(left + s * 0.3, ctr.y + bh),
            pos2(left, ctr.y + bh),
        ],
        c,
        Stroke::NONE,
    ));
    let stroke = Stroke::new(1.4, c);
    let wx = left + s * 0.85;
    if volume <= 0.0 {
        let (a, b) = (wx + s * 0.1, wx + s * 0.55);
        let d = s * 0.22;
        p.line_segment([pos2(a, ctr.y - d), pos2(b, ctr.y + d)], stroke);
        p.line_segment([pos2(a, ctr.y + d), pos2(b, ctr.y - d)], stroke);
        return;
    }
    let waves = if volume > 0.5 { 2 } else { 1 };
    for i in 0..waves {
        let r = s * (0.3 + 0.3 * i as f32);
        let pts: Vec<_> = (0..=10)
            .map(|k| {
                let a = (-50.0 + 10.0 * k as f32).to_radians();
                pos2(wx - s * 0.15 + r * a.cos(), ctr.y + r * a.sin())
            })
            .collect();
        p.add(Shape::line(pts, stroke));
    }
}

/// styles.py `QPushButton` look for the control bar, plus an accent slider.
fn style_controls(style: &mut egui::Style) {
    let v = &mut style.visuals;
    let radius = CornerRadius::same(6);
    let w = &mut v.widgets;
    w.inactive.weak_bg_fill = color(BUTTON_BG);
    w.inactive.bg_fill = color(BORDER);
    w.inactive.bg_stroke = Stroke::new(1.0, color(BUTTON_BORDER));
    w.inactive.fg_stroke = Stroke::new(1.0, color(TEXT_BRIGHT));
    w.hovered.weak_bg_fill = color(BUTTON_HOVER_BG);
    w.hovered.bg_fill = color(BUTTON_HOVER_BG);
    w.hovered.bg_stroke = Stroke::new(1.0, color(ACCENT));
    w.hovered.fg_stroke = Stroke::new(1.0, color(TEXT_STRONG));
    w.active.weak_bg_fill = color(BUTTON_PRESSED_BG);
    w.active.bg_fill = color(BUTTON_PRESSED_BG);
    w.active.bg_stroke = Stroke::new(1.0, color(ACCENT_BUTTON));
    w.active.fg_stroke = Stroke::new(1.0, color(TEXT_STRONG));
    w.noninteractive.fg_stroke = Stroke::new(1.0, color(TEXT_MUTED));
    for s in [&mut w.inactive, &mut w.hovered, &mut w.active] {
        s.corner_radius = radius;
        s.expansion = 0.0;
    }
    v.selection.bg_fill = color(ACCENT_BUTTON);
    v.selection.stroke = Stroke::new(1.0, color(ACCENT));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_fit_letterboxes() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 500.0));
        let r = aspect_fit(area, 16.0 / 9.0);
        assert!((r.width() - 888.888_9).abs() < 1e-3 && r.height() == 500.0);
        assert_eq!(r.center(), area.center());
        let r = aspect_fit(area, 4.0);
        assert_eq!((r.width(), r.height()), (1000.0, 250.0));
        assert_eq!(aspect_fit(area, f32::NAN), area);
    }

    #[test]
    fn pending_commands_override_until_applied() {
        let engine = Snapshot {
            position: 24.6,
            duration: Some(24.6),
            paused: true,
            ended: true,
        };
        let play = Pending {
            seq: 3,
            paused: Some(false),
            position: None,
        };
        let s = engine.with_pending(&play, 2);
        assert!(s.playing() && s.position == 24.6);
        // Applied: the engine's own state wins again.
        assert_eq!(engine.with_pending(&play, 3), engine);
        let seek = Pending {
            seq: 4,
            paused: Some(true),
            position: Some(3.0),
        };
        let s = engine.with_pending(&seek, 3);
        assert!(s.paused && !s.ended && s.position == 3.0);
    }

    #[test]
    fn idle_player_is_inert() {
        let mut p = VideoPlayer::new();
        assert!(!p.is_open() && !p.is_playing());
        p.play();
        p.seek_ms(1000);
        p.toggle_playback();
        p.set_muted(true);
        assert!(p.is_muted());
        assert_eq!(p.position_ms(), 0);
        assert_eq!(p.duration_ms(), None);
        p.stop();
        assert!(p.open(Path::new("Z:/definitely/missing.webm")).is_err());
        assert!(!p.is_open());
    }
}

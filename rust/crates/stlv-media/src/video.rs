use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, channel};

use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense, Shape,
    Slider, Stroke, TextureHandle, TextureOptions, UiBuilder, Vec2, pos2, vec2,
};
use stlv_core::format::format_mmss;
use stlv_core::palette::{
    ACCENT, ACCENT_BUTTON, BORDER, BUTTON_BG, BUTTON_BORDER, BUTTON_HOVER_BG, BUTTON_PRESSED_BG,
    SIDEBAR_BG, TEXT_BRIGHT, TEXT_MUTED, TEXT_STRONG,
};

use crate::audio_fx::Channels;
use crate::mf::{Cmd, Engine, SubTrack};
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
    /// Indicator shown briefly over the video after a click or wheel step, and when.
    flash: Option<(Flash, f64)>,
    /// Show small videos at their own size rather than enlarged to fit the window (videos
    /// larger than the window are always fitted).
    original_size: bool,
    /// Audio channel mode, shared with the engine's audio effect.
    channels: Arc<AtomicU8>,
    /// Show subtitles when a video has them (off after the user hides them).
    subtitles_on: bool,
}

/// What the on-video indicator shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Flash {
    /// Jumped back this many seconds.
    Back(f64),
    /// Jumped forward this many seconds.
    Forward(f64),
    Play,
    Pause,
    /// Volume, 0 to 1 (0 also when muted).
    Volume(f32),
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
            flash: None,
            original_size: false,
            channels: Arc::new(AtomicU8::new(Channels::Both.to_u8())),
            subtitles_on: true,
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
        let engine = Engine::open(
            path,
            self.muted,
            f64::from(self.volume),
            self.channels.clone(),
            self.subtitles_on,
            self.waker.clone(),
        )?;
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

    /// Play both channels, or the left or right channel on both speakers. Takes effect at
    /// once and carries over to the next video.
    pub fn set_channels(&mut self, channels: Channels) {
        self.channels.store(channels.to_u8(), Ordering::Relaxed);
    }

    pub fn channels(&self) -> Channels {
        Channels::from_u8(self.channels.load(Ordering::Relaxed))
    }

    /// Subtitle tracks of the open video (in the file, or `.srt` / `.vtt` files beside it).
    pub fn subtitle_tracks(&self) -> Vec<SubTrack> {
        self.engine
            .as_ref()
            .map(|e| e.status().sub_tracks.clone())
            .unwrap_or_default()
    }

    /// The subtitle track shown, if any.
    pub fn selected_subtitle(&self) -> Option<u32> {
        self.engine.as_ref().and_then(|e| e.status().sub_selected)
    }

    /// Show a subtitle track, or hide subtitles (`None`; also for the next videos).
    pub fn select_subtitle(&mut self, id: Option<u32>) {
        self.subtitles_on = id.is_some();
        self.send(Cmd::SelectSubtitle(id));
    }

    /// Subtitle text on screen now ("" when none).
    pub fn subtitle_text(&self) -> String {
        self.engine.as_ref().map_or_else(String::new, |e| {
            let s = e.status();
            let Some(track) = s.sub_selected else {
                return String::new();
            };
            s.cues
                .iter()
                .filter(|(_, t, _)| *t == track)
                .map(|(_, _, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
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
            let ppp = ctx.pixels_per_point();
            let fit = video_area(video_rect, [vw, vh], ppp, self.original_size);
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
            paint_subtitles(&painter, fit, video_rect, &self.subtitle_text());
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
        self.surface_input(ui, video_rect, snap);
        self.paint_flash(ui, video_rect);
        self.control_bar(ui, bar_rect, snap, video_rect);
    }

    fn control_bar(&mut self, ui: &mut egui::Ui, bar: Rect, snap: Snapshot, video: Rect) {
        let snap_video_size = self.video_size();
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
            // Fit / original size, at the far right. Only matters when the video is smaller
            // than the area: larger videos are always fitted.
            let smaller = snap_video_size.is_some_and(|[w, h]| {
                let ppp = ui.ctx().pixels_per_point();
                (w as f32 / ppp) < video.width() && (h as f32 / ppp) < video.height()
            });
            let size_btn = ui
                .add_enabled(
                    enabled && smaller,
                    Button::new("").frame(false).min_size(vec2(26.0, button_h)),
                )
                .on_hover_text(if !smaller {
                    "The video already fills the window"
                } else if self.original_size {
                    "Fit the video to the window"
                } else {
                    "Show the video at its original size"
                });
            paint_size_icon(
                ui,
                size_btn.rect,
                self.original_size,
                icon_color(&size_btn, enabled && smaller),
            );
            if size_btn.clicked() {
                self.original_size = !self.original_size;
            }
            ui.add_space(-6.0);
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
    /// Clicks on the video: left third back [`SKIP_SECS`], right third forward, middle
    /// play / pause. The mouse wheel over the video changes the volume.
    fn surface_input(&mut self, ui: &egui::Ui, video: Rect, snap: Snapshot) {
        if self.engine.is_none() || !video.is_positive() {
            return;
        }
        let resp = ui.interact(video, ui.id().with("stlv-video-surface"), Sense::click());
        resp.context_menu(|ui| self.video_menu(ui));
        let now = ui.input(|i| i.time);
        if resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let pos = self.drag_ms.unwrap_or(snap.position * 1000.0);
            let dur = snap.duration.map(|d| d * 1000.0);
            let back = |secs: f64| (pos - secs * 1000.0).max(0.0) as u64;
            // Stop just short of the end rather than seeking past it.
            let forward = |secs: f64| {
                let t = pos + secs * 1000.0;
                dur.map_or(t, |d| t.min((d - 250.0).max(0.0))) as u64
            };
            match click_zone(video, p.x) {
                Zone::LeftEdge => {
                    self.seek_ms(back(EDGE_SKIP_SECS));
                    self.flash = Some((Flash::Back(EDGE_SKIP_SECS), now));
                }
                Zone::Left => {
                    self.seek_ms(back(SKIP_SECS));
                    self.flash = Some((Flash::Back(SKIP_SECS), now));
                }
                Zone::Right => {
                    self.seek_ms(forward(SKIP_SECS));
                    self.flash = Some((Flash::Forward(SKIP_SECS), now));
                }
                Zone::RightEdge => {
                    self.seek_ms(forward(EDGE_SKIP_SECS));
                    self.flash = Some((Flash::Forward(EDGE_SKIP_SECS), now));
                }
                Zone::Middle => {
                    let to = if snap.playing() {
                        Flash::Pause
                    } else {
                        Flash::Play
                    };
                    self.toggle_playback();
                    self.flash = Some((to, now));
                }
            }
        }
        // Highlight the 30-second edge strip under the pointer.
        if let Some(p) = resp.hover_pos() {
            let strip = match click_zone(video, p.x) {
                Zone::LeftEdge => {
                    Some(Rect::from_min_size(video.min, vec2(EDGE_W, video.height())))
                }
                Zone::RightEdge => Some(Rect::from_min_max(
                    pos2(video.right() - EDGE_W, video.top()),
                    video.max,
                )),
                _ => None,
            };
            if let Some(strip) = strip {
                ui.painter_at(video)
                    .rect_filled(strip, 0.0, Color32::from_white_alpha(40));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                egui::Tooltip::always_open(
                    ui.ctx().clone(),
                    ui.layer_id(),
                    ui.id().with("stlv-video-edge-tip"),
                    egui::PopupAnchor::Pointer,
                )
                .show(|ui| {
                    ui.label(if strip.left() <= video.left() {
                        "Back 30 s"
                    } else {
                        "Forward 30 s"
                    })
                });
            }
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                let from = if self.muted { 0.0 } else { self.volume };
                self.set_volume(from + scroll / 500.0);
                let shown = if self.muted { 0.0 } else { self.volume };
                self.flash = Some((Flash::Volume(shown), now));
            }
        }
    }

    /// Right-click menu over the video: audio channels and subtitles.
    fn video_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(190.0);
        ui.menu_button("Audio", |ui| {
            ui.set_min_width(170.0);
            let current = self.channels();
            for (mode, label) in [
                (Channels::Both, "Stereo (both channels)"),
                (Channels::Left, "Left channel only"),
                (Channels::Right, "Right channel only"),
            ] {
                if ui.radio(current == mode, label).clicked() {
                    self.set_channels(mode);
                    ui.close();
                }
            }
        });
        ui.menu_button("Subtitles", |ui| {
            ui.set_min_width(170.0);
            let tracks = self.subtitle_tracks();
            let selected = self.selected_subtitle();
            if ui.radio(selected.is_none(), "Off").clicked() {
                self.select_subtitle(None);
                ui.close();
            }
            if tracks.is_empty() {
                ui.separator();
                ui.label(
                    RichText::new("No subtitles found.\nPut a .srt or .vtt file with the\nsame name beside the video.")
                        .size(11.0)
                        .color(color(TEXT_MUTED)),
                );
            }
            for t in tracks {
                if ui.radio(selected == Some(t.id), &t.label).clicked() {
                    self.select_subtitle(Some(t.id));
                    ui.close();
                }
            }
        });
    }

    /// The indicator from the last click or wheel step, fading out over [`FLASH_SECS`].
    fn paint_flash(&mut self, ui: &egui::Ui, video: Rect) {
        let Some((what, at)) = self.flash else {
            return;
        };
        let age = ui.input(|i| i.time) - at;
        if age >= FLASH_SECS {
            self.flash = None;
            return;
        }
        ui.ctx().request_repaint();
        let alpha = (1.0 - (age / FLASH_SECS).powi(3)) as f32;
        let fade = |c: Color32| c.gamma_multiply(alpha);
        let center = match what {
            Flash::Back(_) => pos2(video.left() + video.width() / 6.0, video.center().y),
            Flash::Forward(_) => pos2(video.right() - video.width() / 6.0, video.center().y),
            _ => video.center(),
        };
        let r = (video.height().min(video.width()) * 0.11).clamp(22.0, 44.0);
        let painter = ui.painter_at(video);
        painter.circle_filled(center, r, fade(Color32::from_black_alpha(150)));
        let white = fade(Color32::WHITE);
        let icon = Rect::from_center_size(center - vec2(0.0, r * 0.18), Vec2::splat(r * 1.1));
        let label_pos = center + vec2(0.0, r * 0.5);
        let label = |text: String| {
            painter.text(
                label_pos,
                Align2::CENTER_CENTER,
                text,
                FontId::proportional((r * 0.36).max(10.0)),
                white,
            );
        };
        match what {
            Flash::Back(secs) | Flash::Forward(secs) => {
                let dir = if matches!(what, Flash::Back(_)) {
                    -1.0
                } else {
                    1.0
                };
                // Two arrowheads pointing the way of the jump.
                let s = r * 0.32;
                for k in [-0.5f32, 0.5] {
                    let tip_x = icon.center().x + dir * (k + 0.5) * s * 0.95;
                    let base_x = tip_x - dir * s * 0.9;
                    painter.add(Shape::convex_polygon(
                        vec![
                            pos2(tip_x, icon.center().y),
                            pos2(base_x, icon.center().y - s * 0.6),
                            pos2(base_x, icon.center().y + s * 0.6),
                        ],
                        white,
                        Stroke::NONE,
                    ));
                }
                label(format!(
                    "{} {secs:.0} s",
                    if dir < 0.0 { "\u{2212}" } else { "+" }
                ));
            }
            Flash::Play | Flash::Pause => {
                let big = Rect::from_center_size(center, Vec2::splat(r * 1.6));
                paint_play_icon(ui, big, what == Flash::Pause, white);
            }
            Flash::Volume(v) => {
                paint_speaker_icon(ui, icon, v, white);
                label(format!("{:.0}%", v * 100.0));
            }
        }
    }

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

/// Seconds a click on the left or right of the video jumps.
const SKIP_SECS: f64 = 5.0;
/// How long the on-video indicator stays (seconds).
const FLASH_SECS: f64 = 0.7;

/// Seconds a click on the far left or right edge strip jumps.
const EDGE_SKIP_SECS: f64 = 30.0;
/// Width of those edge strips (points).
const EDGE_W: f32 = 10.0;

#[derive(Debug, PartialEq)]
enum Zone {
    LeftEdge,
    Left,
    Middle,
    Right,
    RightEdge,
}

/// Where a click at `x` falls: the thin edge strips, else a third of the video.
fn click_zone(video: Rect, x: f32) -> Zone {
    if x < video.left() + EDGE_W {
        return Zone::LeftEdge;
    }
    if x >= video.right() - EDGE_W {
        return Zone::RightEdge;
    }
    let f = (x - video.left()) / video.width().max(1.0);
    if f < 1.0 / 3.0 {
        Zone::Left
    } else if f > 2.0 / 3.0 {
        Zone::Right
    } else {
        Zone::Middle
    }
}

/// Subtitle lines centered near the bottom of the picture, white on a dark box.
fn paint_subtitles(painter: &egui::Painter, picture: Rect, area: Rect, text: &str) {
    if text.trim().is_empty() || !picture.is_positive() {
        return;
    }
    let size = (picture.height() * 0.055).clamp(13.0, 34.0);
    let mut job = egui::text::LayoutJob::simple(
        text.trim().to_string(),
        FontId::proportional(size),
        Color32::WHITE,
        (picture.width() * 0.9).max(60.0),
    );
    job.halign = Align::Center;
    let galley = painter.layout_job(job);
    let pad = vec2(size * 0.4, size * 0.15);
    // Bottom of the picture, but kept inside the visible area.
    let bottom = picture.bottom().min(area.bottom()) - picture.height() * 0.05;
    let top_left = pos2(picture.center().x, bottom - galley.size().y);
    let box_rect = Rect::from_min_size(
        pos2(top_left.x - galley.size().x / 2.0, top_left.y),
        galley.size(),
    )
    .expand2(pad);
    painter.rect_filled(
        box_rect,
        CornerRadius::same(4),
        Color32::from_black_alpha(170),
    );
    painter.galley(top_left, galley, Color32::WHITE);
}

/// Where the picture goes in `area`: fitted (keeping its shape), or at its own pixel size
/// when `original` and it is smaller than the area. Larger videos are always fitted.
fn video_area(area: Rect, [w, h]: [u32; 2], ppp: f32, original: bool) -> Rect {
    let own = vec2(w as f32, h as f32) / ppp.max(0.01);
    if original && own.x <= area.width() && own.y <= area.height() {
        // Whole device pixels, so the frame is not resampled.
        let min = (area.center() - own / 2.0) * ppp;
        let min = pos2(min.x.round(), min.y.round()) / ppp;
        Rect::from_min_size(min, own)
    } else {
        aspect_fit(area, w as f32 / h.max(1) as f32)
    }
}

/// The size toggle: four corners pointing out (fit to the window) when the video shows at
/// its own size, or "1:1" when it is fitted.
fn paint_size_icon(ui: &egui::Ui, rect: Rect, original: bool, c: Color32) {
    let p = ui.painter();
    if !original {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "1:1",
            FontId::proportional(11.5),
            c,
        );
        return;
    }
    let s = (rect.height() * 0.5).min(13.0);
    let r = Rect::from_center_size(rect.center(), Vec2::splat(s));
    let k = s * 0.38;
    let stroke = Stroke::new(1.6, c);
    for (corner, dx, dy) in [
        (r.left_top(), 1.0, 1.0),
        (r.right_top(), -1.0, 1.0),
        (r.left_bottom(), 1.0, -1.0),
        (r.right_bottom(), -1.0, -1.0),
    ] {
        p.line_segment([corner, corner + vec2(dx * k, 0.0)], stroke);
        p.line_segment([corner, corner + vec2(0.0, dy * k)], stroke);
    }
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
    fn click_zones_are_thirds() {
        let r = Rect::from_min_size(pos2(100.0, 0.0), vec2(300.0, 200.0));
        assert_eq!(click_zone(r, 100.0), Zone::LeftEdge);
        assert_eq!(click_zone(r, 109.0), Zone::LeftEdge);
        assert_eq!(click_zone(r, 110.0), Zone::Left);
        assert_eq!(click_zone(r, 199.0), Zone::Left);
        assert_eq!(click_zone(r, 250.0), Zone::Middle);
        assert_eq!(click_zone(r, 301.0), Zone::Right);
        assert_eq!(click_zone(r, 389.0), Zone::Right);
        assert_eq!(click_zone(r, 391.0), Zone::RightEdge);
    }

    #[test]
    fn original_size_only_when_smaller() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 500.0));
        // Small video: own size, centered, or fitted.
        let own = video_area(area, [320, 240], 1.0, true);
        assert_eq!(own.size(), vec2(320.0, 240.0));
        assert_eq!(own.center(), area.center());
        assert_eq!(video_area(area, [320, 240], 1.0, false).height(), 500.0);
        // At 200% scaling a 320-pixel video is 160 points wide.
        assert_eq!(
            video_area(area, [320, 240], 2.0, true).size(),
            vec2(160.0, 120.0)
        );
        // Too big for the area: always fitted.
        let big = video_area(area, [3840, 2160], 1.0, true);
        // 16:9 in a 2:1 area: as tall as the area, narrower than it.
        assert_eq!(big.height(), 500.0);
        assert!((big.width() - 888.89).abs() < 0.01);
    }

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

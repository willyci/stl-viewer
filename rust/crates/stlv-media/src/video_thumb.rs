//! One still frame of a video for its thumbnail: a synchronous Media Foundation Source
//! Reader seeks near the requested time and decodes a frame to RGB32 (the reader's own
//! video processor converts from whatever the decoder outputs). Rotation metadata (phone
//! videos) and non-square pixels are applied, so the frame looks like it plays.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use image::RgbaImage;
use image::imageops::{self, FilterType};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VT_I8;
use windows_core::{GUID, HSTRING, Interface};

/// 100-ns units per second (Media Foundation time).
const HNS: f64 = 10_000_000.0;
/// Frames decoded past the seek point (which lands on a key frame at or before the target)
/// before settling for the last one.
const MAX_READS: usize = 240;
/// Largest frame accepted (8K).
const MAX_SIDE: u32 = 8192;

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// The frame shown `at` into the video, or a third of the way into videos shorter than
/// that (their first frames are often black).
pub fn video_frame(path: &Path, at: Duration) -> Result<RgbaImage, String> {
    with_media_foundation(|| {
        let reader = FrameReader::open(path)?;
        let target = match reader.duration {
            Some(d) if d <= at.as_secs_f64() => d / 3.0,
            _ => at.as_secs_f64(),
        };
        reader.frame_at(target, true)
    })
}

/// Most seek-bar preview frames for one video (about 20 MB of small frames).
pub const MAX_STRIP_FRAMES: f64 = 200.0;

/// Seconds between seek-bar preview frames: 30, or a tenth of videos under 5 minutes (at
/// least 1 s), so short clips get previews too. Videos over 100 minutes space them
/// further apart so there are never more than [`MAX_STRIP_FRAMES`].
pub fn strip_interval(duration: f64) -> f64 {
    if duration >= 300.0 {
        (duration / MAX_STRIP_FRAMES).max(30.0)
    } else {
        (duration / 10.0).max(1.0)
    }
}

/// Seek-bar preview frames: one every [`strip_interval`] seconds from the start, each
/// shrunk to fit `max` and passed to `on_frame` with its time, until the end of the video,
/// `cancel` is set or `on_frame` returns `false`. Frames are the key frames at or before
/// each time (fast), not exact.
pub fn video_strip(
    path: &Path,
    max: (u32, u32),
    cancel: &AtomicBool,
    mut on_frame: impl FnMut(f64, f64, RgbaImage) -> bool,
) -> Result<(), String> {
    with_media_foundation(|| {
        let reader = FrameReader::open(path)?;
        let duration = reader.duration.ok_or("unknown video length")?;
        let every = strip_interval(duration);
        let mut t = 0.0;
        while t < duration && !cancel.load(Ordering::Relaxed) {
            let frame = reader.frame_at(t, false)?;
            let (w, h) = fit_size(frame.dimensions(), max);
            let small = imageops::thumbnail(&frame, w, h);
            if !on_frame(t, every, small) {
                break;
            }
            t += every;
        }
        Ok(())
    })
}

/// `size` scaled down (never up) to fit `max`, aspect kept.
fn fit_size((w, h): (u32, u32), (mw, mh): (u32, u32)) -> (u32, u32) {
    let s = f64::min(
        1.0,
        f64::min(f64::from(mw) / f64::from(w), f64::from(mh) / f64::from(h)),
    );
    (
        ((f64::from(w) * s).round() as u32).max(1),
        ((f64::from(h) * s).round() as u32).max(1),
    )
}

/// Run `f` with COM and Media Foundation started on this thread.
fn with_media_foundation<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    // SAFETY: per-thread COM init, balanced below when it succeeded. A thread already in a
    // different apartment (RPC_E_CHANGED_MODE) still works: the Source Reader is free-threaded.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED | COINIT_DISABLE_OLE1DDE) };
    // SAFETY: plain API call, balanced by MFShutdown (both are reference counted).
    let mf = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) };
    let result = match &mf {
        Ok(()) => f(),
        Err(e) => Err(format!("Media Foundation is not available: {e}")),
    };
    // SAFETY: every COM object made in `f` has been released by now.
    unsafe {
        if mf.is_ok() {
            let _ = MFShutdown();
        }
        if com.is_ok() {
            CoUninitialize();
        }
    }
    result
}

fn err(what: &'static str) -> impl Fn(windows_core::Error) -> String {
    move |e| format!("{what}: {}", e.message())
}

/// A Source Reader on the first video stream, decoding to RGB32.
struct FrameReader {
    reader: IMFSourceReader,
    rotation: u32,
    /// Seconds.
    duration: Option<f64>,
    path: String,
}

impl FrameReader {
    fn open(path: &Path) -> Result<Self, String> {
        // SAFETY: straightforward Media Foundation calls on objects owned here.
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1).map_err(err("attributes"))?;
            let attrs = attrs.ok_or("attributes")?;
            attrs
                .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                .map_err(err("attributes"))?;
            let url = HSTRING::from(path.as_os_str());
            let reader =
                MFCreateSourceReaderFromURL(&url, &attrs).map_err(err("cannot open video"))?;
            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(err("streams"))?;
            reader
                .SetStreamSelection(FIRST_VIDEO, true)
                .map_err(err("no video stream"))?;
            let rotation = reader
                .GetNativeMediaType(FIRST_VIDEO, 0)
                .and_then(|t| t.GetUINT32(&MF_MT_VIDEO_ROTATION))
                .unwrap_or(0);
            let wanted = MFCreateMediaType().map_err(err("media type"))?;
            wanted
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(err("media type"))?;
            wanted
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
                .map_err(err("media type"))?;
            reader
                .SetCurrentMediaType(FIRST_VIDEO, None, &wanted)
                .map_err(err("cannot decode video"))?;
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .map(|v| v.Anonymous.Anonymous.Anonymous.uhVal as f64 / HNS)
                .filter(|d| *d > 0.0);
            Ok(Self {
                reader,
                rotation,
                duration,
                path: path.display().to_string(),
            })
        }
    }

    /// The frame at `target` seconds; `exact` decodes on from the preceding key frame up to
    /// the target, otherwise the key frame itself is used.
    fn frame_at(&self, target: f64, exact: bool) -> Result<RgbaImage, String> {
        let reader = &self.reader;
        // SAFETY (whole function): Media Foundation calls on objects owned here; buffer
        // pointers are only read while the buffer is locked, within the locked length.
        unsafe {
            let target_hns = (target * HNS) as i64;
            let mut pos = PROPVARIANT::default();
            (*pos.Anonymous.Anonymous).vt = VT_I8;
            (*pos.Anonymous.Anonymous).Anonymous.hVal = target_hns.max(0);
            // Unseekable sources just continue (or start) from where they are.
            if let Err(e) = reader.SetCurrentPosition(&GUID::zeroed(), &pos) {
                log::debug!("video frame: seek failed for {}: {e}", self.path);
            }
            let mut frame: Option<IMFSample> = None;
            for _ in 0..MAX_READS {
                let mut flags = 0u32;
                let mut stamp = 0i64;
                let mut sample = None;
                reader
                    .ReadSample(
                        FIRST_VIDEO,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut stamp),
                        Some(&mut sample),
                    )
                    .map_err(err("cannot decode video"))?;
                if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    return Err("cannot decode video".into());
                }
                if let Some(s) = sample {
                    frame = Some(s);
                    // Within half a frame (at 60 fps) of the target.
                    if !exact || stamp + 80_000 >= target_hns {
                        break;
                    }
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
            }
            let sample = frame.ok_or("no video frame")?;
            let current = reader
                .GetCurrentMediaType(FIRST_VIDEO)
                .map_err(err("media type"))?;
            let packed = current
                .GetUINT64(&MF_MT_FRAME_SIZE)
                .map_err(err("frame size"))?;
            let (w, h) = ((packed >> 32) as u32, packed as u32);
            if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                return Err(format!("unsupported frame size {w}x{h}"));
            }
            let mut image = copy_frame(&sample, &current, w, h)?;

            // Crop to the display aperture (decoders pad 1080 to 1088 and the like).
            let mut area = MFVideoArea::default();
            let blob = std::slice::from_raw_parts_mut(
                (&mut area as *mut MFVideoArea).cast::<u8>(),
                size_of::<MFVideoArea>(),
            );
            if current
                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, blob, None)
                .is_ok()
            {
                let (x, y) = (
                    area.OffsetX.value.max(0) as u32,
                    area.OffsetY.value.max(0) as u32,
                );
                let (cw, ch) = (area.Area.cx.max(0) as u32, area.Area.cy.max(0) as u32);
                if cw > 0 && ch > 0 && x + cw <= w && y + ch <= h && (cw, ch) != (w, h) {
                    image = imageops::crop_imm(&image, x, y, cw, ch).to_image();
                }
            }
            // Non-square pixels (anamorphic video): stretch to the display width.
            if let Ok(par) = current.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) {
                let (num, den) = ((par >> 32) as u32, par as u32);
                if num > 0 && den > 0 && num != den {
                    let nw = (u64::from(image.width()) * u64::from(num) / u64::from(den))
                        .clamp(1, u64::from(MAX_SIDE)) as u32;
                    image = imageops::resize(&image, nw, image.height(), FilterType::Triangle);
                }
            }
            // MF_MT_VIDEO_ROTATION: how far the stored frame must turn (counter-clockwise
            // degrees, as the player applies it) to show upright.
            Ok(match self.rotation {
                90 => imageops::rotate270(&image),
                180 => imageops::rotate180(&image),
                270 => imageops::rotate90(&image),
                _ => image,
            })
        }
    }
}

/// The sample's BGRX pixels as an opaque RGBA image.
unsafe fn copy_frame(
    sample: &IMFSample,
    ty: &IMFMediaType,
    w: u32,
    h: u32,
) -> Result<RgbaImage, String> {
    let row_bytes = w as usize * 4;
    let mut out = RgbaImage::new(w, h);
    let mut copy_rows = |scan0: *const u8, pitch: isize, available: usize| -> Result<(), String> {
        // The last row the pitch reaches must lie inside the buffer.
        let needed = pitch.unsigned_abs() * (h as usize - 1) + row_bytes;
        if needed > available {
            return Err("video frame buffer too small".into());
        }
        for (y, dst) in out.chunks_exact_mut(row_bytes).enumerate() {
            // SAFETY: checked above that every row lies within the locked buffer.
            let src =
                unsafe { std::slice::from_raw_parts(scan0.offset(pitch * y as isize), row_bytes) };
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d.copy_from_slice(&[s[2], s[1], s[0], 255]);
            }
        }
        Ok(())
    };
    // SAFETY: buffers are locked while read and unlocked right after.
    let copied = unsafe {
        let buffer = sample.GetBufferByIndex(0).map_err(|e| e.message())?;
        let mut done = None;
        if let Ok(b2d) = buffer.cast::<IMF2DBuffer>() {
            let mut scan0 = std::ptr::null_mut();
            let mut pitch = 0i32;
            if b2d.Lock2D(&mut scan0, &mut pitch).is_ok() {
                // A 2D buffer holds every row; |pitch| * h bytes from the top-most in memory.
                let available = (pitch.unsigned_abs() as usize) * h as usize;
                done = Some(copy_rows(scan0, pitch as isize, available));
                let _ = b2d.Unlock2D();
            }
        }
        match done {
            Some(r) => r,
            None => {
                let buffer = sample
                    .ConvertToContiguousBuffer()
                    .map_err(|e| e.message())?;
                let mut data = std::ptr::null_mut();
                let mut len = 0u32;
                buffer
                    .Lock(&mut data, None, Some(&mut len))
                    .map_err(|e| e.message())?;
                // Negative default stride: bottom-up rows.
                let stride = ty
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|s| s as i32 as isize)
                    .unwrap_or(row_bytes as isize);
                let r = if stride < 0 {
                    let first = data.add(stride.unsigned_abs() * (h as usize - 1));
                    copy_rows(first, stride, len as usize)
                } else {
                    copy_rows(data, stride, len as usize)
                };
                let _ = buffer.Unlock();
                r
            }
        }
    };
    copied.map(|()| out)
}

#[cfg(test)]
mod strip_tests {
    use super::*;

    #[test]
    fn strip_interval_caps_frame_count() {
        assert_eq!(strip_interval(11.0), 1.1);
        assert_eq!(strip_interval(600.0), 30.0);
        assert_eq!(strip_interval(2.0 * 3600.0), 36.0);
        assert_eq!(strip_interval(10.0 * 3600.0), 180.0);
        for d in [1.0, 299.0, 300.0, 6000.0, 7200.0, 36_000.0, 360_000.0] {
            assert!((d / strip_interval(d)).ceil() <= MAX_STRIP_FRAMES, "{d}");
        }
    }
}

//! PDF pages rasterized on the CPU by hayro (pure Rust) on a worker thread that owns the
//! document.
//!
//! (Windows' own `Windows.Data.Pdf` renderer was tried first: after using it, the process
//! hung in the graphics driver on exit, spinning a CPU core and impossible to kill.)

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use image::RgbaImage;

/// Largest PDF read (bytes).
const MAX_BYTES: u64 = 512 << 20;
/// Largest rendered side in pixels (hayro's limit is `u16`).
const MAX_SIDE: f32 = 8000.0;

/// A rendered page.
pub struct PdfPage {
    pub index: u32,
    /// Requested width in pixels.
    pub width: u32,
    pub image: Result<RgbaImage, String>,
}

pub struct PdfFile {
    /// Page sizes in points (1/72 inch), in order, rotation applied.
    pub pages: Vec<[f32; 2]>,
    /// `None` once dropped (tells the worker to stop).
    requests: Option<Sender<(u32, u32)>>,
    /// `None` once dropped (the worker's next send fails and it stops).
    rendered: Option<Receiver<PdfPage>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for PdfFile {
    /// Stop the worker and wait for it (at most one page render).
    fn drop(&mut self) {
        self.requests = None;
        self.rendered = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl PdfFile {
    /// Open `path` (blocks until the page sizes are known). `wake` runs after each page.
    pub fn open(path: &Path, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if size > MAX_BYTES {
            return Err("the PDF is too large (over 512 MB)".into());
        }
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        let (req_tx, req_rx) = channel::<(u32, u32)>();
        let (out_tx, out_rx) = channel::<PdfPage>();
        let (info_tx, info_rx) = channel::<Result<Vec<[f32; 2]>, String>>();
        let worker = std::thread::Builder::new()
            .name("stlv-pdf".into())
            .spawn(move || {
                let pdf = match Pdf::new(data) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = info_tx.send(Err(load_error(e)));
                        return;
                    }
                };
                let pages = pdf.pages();
                let sizes = pages
                    .iter()
                    .map(|p| {
                        let (w, h) = p.render_dimensions();
                        [w.max(1.0), h.max(1.0)]
                    })
                    .collect::<Vec<_>>();
                if info_tx.send(Ok(sizes)).is_err() {
                    return;
                }
                let cache = RenderCache::new();
                let settings = InterpreterSettings::default();
                // Serve requests until the viewer drops the file.
                while let Ok(first) = req_rx.recv() {
                    // Newest request per page first; older duplicates are skipped.
                    let mut queue = vec![first];
                    queue.extend(req_rx.try_iter());
                    let mut seen = std::collections::HashSet::new();
                    for (index, width) in queue.into_iter().rev() {
                        if !seen.insert(index) {
                            continue;
                        }
                        let Some(page) = pages.get(index as usize) else {
                            continue;
                        };
                        let (pw, ph) = page.render_dimensions();
                        let scale = (width as f32 / pw.max(1.0))
                            .min(MAX_SIDE / pw.max(1.0))
                            .min(MAX_SIDE / ph.max(1.0))
                            .max(0.01);
                        // A broken page must not take the viewer down.
                        let image = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let pix = hayro::render(
                                page,
                                &cache,
                                &settings,
                                &RenderSettings::default(),
                                &PixmapSettings {
                                    x_scale: scale,
                                    y_scale: scale,
                                    bg_color: WHITE,
                                },
                            );
                            // Opaque white background: premultiplied equals straight.
                            RgbaImage::from_raw(
                                u32::from(pix.width()),
                                u32::from(pix.height()),
                                pix.data_as_u8_slice().to_vec(),
                            )
                        }))
                        .map_err(|_| "the page could not be rendered".to_string())
                        .and_then(|i| i.ok_or_else(|| "empty page".to_string()));
                        let done = PdfPage {
                            index,
                            width,
                            image,
                        };
                        if out_tx.send(done).is_err() {
                            return;
                        }
                        wake();
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let pages = match info_rx.recv() {
            Ok(r) => r?,
            Err(_) => return Err("the PDF reader stopped".into()),
        };
        Ok(Self {
            pages,
            requests: Some(req_tx),
            rendered: Some(out_rx),
            worker: Some(worker),
        })
    }

    /// Ask for page `index` (0-based) rendered `width` pixels wide.
    pub fn request(&self, index: u32, width: u32) {
        if let Some(r) = &self.requests {
            let _ = r.send((index, width.clamp(16, 8000)));
        }
    }

    /// Pages rendered since the last call.
    pub fn poll(&self) -> Vec<PdfPage> {
        self.rendered
            .as_ref()
            .map(|r| r.try_iter().collect())
            .unwrap_or_default()
    }
}

fn load_error(e: LoadPdfError) -> String {
    match e {
        LoadPdfError::Decryption(_) => "the PDF is password protected".into(),
        LoadPdfError::Invalid => "the file is not a valid PDF".into(),
    }
}

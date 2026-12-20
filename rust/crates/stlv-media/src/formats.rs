//! Image formats the `image` crate does not read without C code:
//!
//! - **HEIC / HEIF / AVIF** through Windows Imaging Component, which uses the codecs of the
//!   Microsoft Store "HEIF Image Extensions" and "AV1 Video Extension".
//! - **DICOM** (`.dcm`) through the pure-Rust dicom-rs crates: native, JPEG, RLE, deflate and
//!   JPEG 2000 (openjp2) pixel data, the file's window / level (min-max otherwise), MONOCHROME1
//!   shown inverted like a viewer does, and the middle frame of multi-frame files.
//! - **NIfTI** (`.nii`, `.nii.gz`) and **VTI** volumes: their middle slice ([`crate::volume`]).

use std::path::Path;

use image::{DynamicImage, RgbaImage};

/// Formats routed here instead of the `image` crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    /// HEIC / HEIF / AVIF, decoded by WIC.
    Wic,
    Dicom,
    Nifti,
    Vti,
}

impl Special {
    pub fn of(path: &Path) -> Option<Self> {
        match stlv_core::files::ext_lower(path).as_str() {
            "heic" | "heif" | "hif" | "avif" => Some(Self::Wic),
            "dcm" | "dicom" => Some(Self::Dicom),
            "nii" | "nii.gz" => Some(Self::Nifti),
            "vti" => Some(Self::Vti),
            _ => None,
        }
    }
}

/// Gzip-compressed (`.nii.gz`).
pub(crate) fn is_gz(path: &Path) -> bool {
    stlv_core::files::ext_lower(path) == "nii.gz"
}

/// Pixel size without decoding the pixels; `None` for formats the `image` crate reads.
pub fn special_dimensions(path: &Path) -> Option<Result<(u32, u32), String>> {
    Some(match Special::of(path)? {
        Special::Wic => wic::with_frame(path, |_, frame| {
            let (mut w, mut h) = (0, 0);
            // SAFETY: plain WIC call on a live frame.
            unsafe { frame.GetSize(&mut w, &mut h) }.map_err(|e| e.message())?;
            Ok((w, h))
        }),
        Special::Dicom => dicom::header(path).map(|h| (h.columns, h.rows)),
        Special::Nifti => crate::volume::nifti::info(path).map(|v| slice_dims(&v)),
        Special::Vti => crate::volume::vti::info(path).map(|v| slice_dims(&v)),
    })
}

/// Size of the shown slice.
fn slice_dims(v: &crate::volume::VolumeInfo) -> (u32, u32) {
    (v.dims[0] as u32, v.dims[1] as u32)
}

/// The decoded image; `None` for formats the `image` crate reads.
pub fn special_decode(path: &Path) -> Option<Result<DynamicImage, String>> {
    Some(match Special::of(path)? {
        Special::Wic => wic::decode(path).map(DynamicImage::ImageRgba8),
        Special::Dicom => dicom::decode(path),
        Special::Nifti => crate::volume::nifti::slice(path),
        Special::Vti => crate::volume::vti::slice(path),
    })
}

/// Whether [`load_volume`] can make a 3D volume of `path` (NIfTI, VTI, DICOM).
pub fn is_volume_format(path: &Path) -> bool {
    matches!(
        Special::of(path),
        Some(Special::Dicom | Special::Nifti | Special::Vti)
    )
}

/// The whole 3D volume of `path`: a NIfTI / VTI file, a multi-frame DICOM file, or the
/// DICOM series `path` belongs to (every slice of that series in its folder).
pub fn load_volume(path: &Path) -> Result<stlv_core::volume::VolumeData, String> {
    match Special::of(path) {
        Some(Special::Nifti) => crate::volume::nifti::load(path),
        Some(Special::Vti) => crate::volume::vti::load(path),
        Some(Special::Dicom) => dicom::load_volume(path),
        _ => Err("not a volume format".into()),
    }
}

/// Identifies the volume [`load_volume`] would build for `path`: files of one DICOM
/// series share it, so stepping through their slices keeps the loaded volume.
pub fn volume_key(path: &Path) -> String {
    let file = path.display().to_string();
    match Special::of(path) {
        Some(Special::Dicom) => dicom::series_key(path).unwrap_or(file),
        _ => file,
    }
}

/// Label / value rows describing a medical image for tooltips (no patient data); `None`
/// for other formats.
pub fn medical_details(path: &Path) -> Option<Result<Vec<(&'static str, String)>, String>> {
    Some(match Special::of(path)? {
        Special::Wic => return None,
        Special::Dicom => dicom::header(path).map(|h| h.rows()),
        Special::Nifti => crate::volume::nifti::info(path).map(|v| v.rows()),
        Special::Vti => crate::volume::vti::info(path).map(|v| v.rows()),
    })
}

mod wic {
    use super::*;
    use windows::Win32::Foundation::{GENERIC_READ, WINCODEC_ERR_COMPONENTNOTFOUND};
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoCreateInstance,
        CoInitializeEx, CoUninitialize,
    };
    use windows_core::HSTRING;

    fn describe(path: &Path, e: windows_core::Error) -> String {
        let avif = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("avif"));
        if e.code() == WINCODEC_ERR_COMPONENTNOTFOUND {
            if avif {
                "AVIF needs the \"AV1 Video Extension\" from the Microsoft Store".into()
            } else {
                "HEIC needs the \"HEIF Image Extensions\" from the Microsoft Store".into()
            }
        } else {
            e.message()
        }
    }

    /// Run `f` on the first frame of `path`, with COM initialized on this thread.
    pub fn with_frame<T>(
        path: &Path,
        f: impl FnOnce(&IWICImagingFactory, &IWICBitmapFrameDecode) -> Result<T, String>,
    ) -> Result<T, String> {
        // SAFETY: per-thread COM init, balanced below when it succeeded; a thread already in
        // another apartment can still use the (free-threaded) WIC factory.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED | COINIT_DISABLE_OLE1DDE) };
        let result = (|| {
            // SAFETY: straightforward WIC calls on objects owned by this closure, which
            // releases them all before COM is uninitialized.
            unsafe {
                let factory: IWICImagingFactory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                        .map_err(|e| e.message())?;
                let decoder = factory
                    .CreateDecoderFromFilename(
                        &HSTRING::from(path.as_os_str()),
                        None,
                        GENERIC_READ,
                        WICDecodeMetadataCacheOnDemand,
                    )
                    .map_err(|e| describe(path, e))?;
                let frame = decoder.GetFrame(0).map_err(|e| describe(path, e))?;
                f(&factory, &frame)
            }
        })();
        if com.is_ok() {
            // SAFETY: balances the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        result
    }

    pub fn decode(path: &Path) -> Result<RgbaImage, String> {
        with_frame(path, |factory, frame| {
            // SAFETY: WIC calls on live objects; `CopyPixels` writes within `buf`.
            unsafe {
                let (mut w, mut h) = (0, 0);
                frame.GetSize(&mut w, &mut h).map_err(|e| e.message())?;
                if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 1 << 28 {
                    return Err(format!("unsupported image size {w}x{h}"));
                }
                let converter = factory.CreateFormatConverter().map_err(|e| e.message())?;
                converter
                    .Initialize(
                        frame,
                        &GUID_WICPixelFormat32bppRGBA,
                        WICBitmapDitherTypeNone,
                        None,
                        0.0,
                        WICBitmapPaletteTypeCustom,
                    )
                    .map_err(|e| e.message())?;
                let mut buf = vec![0u8; w as usize * h as usize * 4];
                converter
                    .CopyPixels(std::ptr::null(), w * 4, &mut buf)
                    .map_err(|e| describe(path, e))?;
                RgbaImage::from_raw(w, h, buf).ok_or_else(|| "bad image buffer".into())
            }
        })
    }
}

mod dicom {
    use super::*;
    use dicom_object::{OpenFileOptions, Tag, open_file};
    use dicom_pixeldata::{ConvertOptions, PixelDecoder, VoiLutOption};
    use dicom_transfer_syntax_registry::TransferSyntaxIndex;

    const ROWS: Tag = Tag(0x0028, 0x0010);
    const COLUMNS: Tag = Tag(0x0028, 0x0011);
    const BITS_STORED: Tag = Tag(0x0028, 0x0101);
    const FRAMES: Tag = Tag(0x0028, 0x0008);
    const PHOTOMETRIC: Tag = Tag(0x0028, 0x0004);
    const MODALITY: Tag = Tag(0x0008, 0x0060);
    const BODY_PART: Tag = Tag(0x0018, 0x0015);
    const STUDY_DESCRIPTION: Tag = Tag(0x0008, 0x1030);
    const SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
    const PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
    const SERIES_UID: Tag = Tag(0x0020, 0x000E);
    const POSITION: Tag = Tag(0x0020, 0x0032);
    const ORIENTATION: Tag = Tag(0x0020, 0x0037);
    const INSTANCE: Tag = Tag(0x0020, 0x0013);
    const PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
    const SLICE_THICKNESS: Tag = Tag(0x0018, 0x0050);
    const SLICE_SPACING: Tag = Tag(0x0018, 0x0088);

    pub struct Header {
        pub rows: u32,
        pub columns: u32,
        bits: Option<u32>,
        frames: u32,
        photometric: Option<String>,
        modality: Option<String>,
        body_part: Option<String>,
        description: Option<String>,
        transfer_syntax: String,
    }

    impl Header {
        pub fn rows(&self) -> Vec<(&'static str, String)> {
            let mut rows = Vec::new();
            if let Some(m) = &self.modality {
                rows.push(("Modality", m.clone()));
            }
            if let Some(d) = &self.description {
                rows.push(("Description", d.clone()));
            }
            if let Some(b) = &self.body_part {
                rows.push(("Body part", b.clone()));
            }
            rows.push((
                "Dimensions",
                format!("{} \u{00D7} {} px", self.columns, self.rows),
            ));
            if self.frames > 1 {
                rows.push(("Frames", self.frames.to_string()));
            }
            if let Some(b) = self.bits {
                rows.push(("Bits", b.to_string()));
            }
            if let Some(p) = &self.photometric {
                rows.push(("Color", p.clone()));
            }
            rows.push(("Encoding", self.transfer_syntax.clone()));
            rows
        }
    }

    /// Everything before the pixel data (cheap: the pixels are not read).
    pub fn header(path: &Path) -> Result<Header, String> {
        let obj = OpenFileOptions::new()
            .read_until(PIXEL_DATA)
            .open_file(path)
            .map_err(|e| format!("not a readable DICOM file: {e}"))?;
        let text = |tag: Tag| {
            obj.element_opt(tag)
                .ok()
                .flatten()
                .and_then(|e| e.to_str().ok())
                .map(|s| s.trim().trim_end_matches('\0').to_string())
                .filter(|s| !s.is_empty())
        };
        let int = |tag: Tag| {
            obj.element_opt(tag)
                .ok()
                .flatten()
                .and_then(|e| e.to_int::<u32>().ok())
        };
        let rows = int(ROWS).ok_or("DICOM file has no image (no Rows)")?;
        let columns = int(COLUMNS).ok_or("DICOM file has no image (no Columns)")?;
        let ts_uid = obj.meta().transfer_syntax();
        let transfer_syntax = dicom_transfer_syntax_registry::TransferSyntaxRegistry
            .get(ts_uid.trim_end_matches('\0'))
            .map_or_else(|| ts_uid.to_string(), |ts| ts.name().to_string());
        Ok(Header {
            rows,
            columns,
            bits: int(BITS_STORED),
            frames: int(FRAMES).unwrap_or(1).max(1),
            photometric: text(PHOTOMETRIC),
            modality: text(MODALITY),
            body_part: text(BODY_PART),
            description: text(SERIES_DESCRIPTION).or_else(|| text(STUDY_DESCRIPTION)),
            transfer_syntax,
        })
    }

    /// Header values used to stack a series.
    struct SliceInfo {
        path: std::path::PathBuf,
        series: Option<String>,
        rows: u32,
        columns: u32,
        frames: u32,
        position: Option<[f64; 3]>,
        orientation: Option<[f64; 6]>,
        instance: Option<i64>,
        /// (row spacing, column spacing) in mm.
        pixel_spacing: Option<[f64; 2]>,
        slice_spacing: Option<f64>,
        modality: Option<String>,
    }

    fn slice_info(path: &Path) -> Result<SliceInfo, String> {
        let obj = OpenFileOptions::new()
            .read_until(PIXEL_DATA)
            .open_file(path)
            .map_err(|e| format!("not a readable DICOM file: {e}"))?;
        let el = |tag: Tag| obj.element_opt(tag).ok().flatten();
        let text = |tag: Tag| {
            el(tag)
                .and_then(|e| e.to_str().ok())
                .map(|s| s.trim().trim_end_matches('\0').to_string())
                .filter(|s| !s.is_empty())
        };
        let floats = |tag: Tag| el(tag).and_then(|e| e.to_multi_float64().ok());
        let int = |tag: Tag| el(tag).and_then(|e| e.to_int::<i64>().ok());
        Ok(SliceInfo {
            path: path.to_path_buf(),
            series: text(SERIES_UID),
            rows: int(ROWS).ok_or("DICOM file has no image")? as u32,
            columns: int(COLUMNS).ok_or("DICOM file has no image")? as u32,
            frames: int(FRAMES).unwrap_or(1).max(1) as u32,
            position: floats(POSITION)
                .filter(|v| v.len() >= 3)
                .map(|v| [v[0], v[1], v[2]]),
            orientation: floats(ORIENTATION)
                .filter(|v| v.len() >= 6)
                .map(|v| [v[0], v[1], v[2], v[3], v[4], v[5]]),
            instance: int(INSTANCE),
            pixel_spacing: floats(PIXEL_SPACING)
                .filter(|v| v.len() >= 2 && v[0] > 0.0 && v[1] > 0.0)
                .map(|v| [v[0], v[1]]),
            slice_spacing: floats(SLICE_SPACING)
                .or_else(|| floats(SLICE_THICKNESS))
                .and_then(|v| v.first().copied())
                .filter(|v| *v > 0.0),
            modality: text(MODALITY),
        })
    }

    /// Modality values (Hounsfield units for CT) of every frame of one file.
    fn values(path: &Path) -> Result<Vec<f32>, String> {
        let obj = open_file(path).map_err(|e| format!("not a readable DICOM file: {e}"))?;
        let pixels = obj
            .decode_pixel_data()
            .map_err(|e| format!("cannot decode DICOM pixel data: {e}"))?;
        pixels
            .to_vec::<f32>()
            .map_err(|e| format!("cannot convert DICOM pixel data: {e}"))
    }

    /// "folder|series UID" of a single-frame slice (multi-frame files are their own volume).
    pub fn series_key(path: &Path) -> Option<String> {
        let me = slice_info(path).ok()?;
        if me.frames > 1 {
            return None;
        }
        let dir = path.parent()?;
        Some(format!("{}|{}", dir.display(), me.series?))
    }

    pub fn load_volume(path: &Path) -> Result<stlv_core::volume::VolumeData, String> {
        let me = slice_info(path)?;
        let plane = me.rows as usize * me.columns as usize;
        let [row_mm, col_mm] = me.pixel_spacing.unwrap_or([1.0, 1.0]);
        let ct = me.modality.as_deref() == Some("CT");
        let finish = |dims: [usize; 3], z_mm: f64, values: Vec<f32>, what: String| {
            stlv_core::volume::VolumeData {
                dims,
                spacing: [col_mm, row_mm, z_mm],
                values,
                hounsfield: ct,
                y_up: false,
                description: what,
            }
        };
        if me.frames > 1 {
            let values = values(path)?;
            if values.len() < plane * me.frames as usize {
                return Err("DICOM pixel data is truncated".into());
            }
            let dims = [me.columns as usize, me.rows as usize, me.frames as usize];
            let what = format!("{} DICOM frames", me.frames);
            return Ok(finish(dims, me.slice_spacing.unwrap_or(1.0), values, what));
        }
        // Every slice of the same series (and image size) in the folder.
        let dir = path.parent().ok_or("no folder")?;
        let mut slices: Vec<SliceInfo> = std::fs::read_dir(dir)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| Special::of(p) == Some(Special::Dicom))
            .filter_map(|p| slice_info(&p).ok())
            .filter(|s| {
                s.series == me.series
                    && s.rows == me.rows
                    && s.columns == me.columns
                    && s.frames == 1
            })
            .collect();
        if slices.len() < 2 {
            return Err("a single DICOM slice has no 3D volume (no other slices of its series in this folder)".into());
        }
        // Along the slice normal when positions are known, else by instance number.
        let normal = me.orientation.map(|o| {
            let (r, c) = ([o[0], o[1], o[2]], [o[3], o[4], o[5]]);
            [
                r[1] * c[2] - r[2] * c[1],
                r[2] * c[0] - r[0] * c[2],
                r[0] * c[1] - r[1] * c[0],
            ]
        });
        let along = |s: &SliceInfo| -> Option<f64> {
            let (p, n) = (s.position?, normal?);
            Some(p[0] * n[0] + p[1] * n[1] + p[2] * n[2])
        };
        let mut z_mm = me.slice_spacing.unwrap_or(1.0);
        if slices.iter().all(|s| along(s).is_some()) {
            slices.sort_by(|a, b| along(a).unwrap_or(0.0).total_cmp(&along(b).unwrap_or(0.0)));
            let mut gaps: Vec<f64> = slices
                .windows(2)
                .map(|w| (along(&w[1]).unwrap_or(0.0) - along(&w[0]).unwrap_or(0.0)).abs())
                .filter(|g| *g > 1e-6)
                .collect();
            if !gaps.is_empty() {
                let mid = gaps.len() / 2;
                z_mm = *gaps.select_nth_unstable_by(mid, f64::total_cmp).1;
            }
        } else {
            slices.sort_by_key(|s| s.instance.unwrap_or(0));
        }
        // Decode on all cores.
        let n = slices.len();
        let mut volume = vec![0f32; plane * n];
        let threads = std::thread::available_parallelism()
            .map_or(4, |t| t.get())
            .min(8);
        let per = n.div_ceil(threads);
        let errors: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = volume
                .chunks_mut(plane * per)
                .zip(slices.chunks(per))
                .map(|(out, files)| {
                    s.spawn(move || -> Result<(), String> {
                        for (dst, f) in out.chunks_mut(plane).zip(files) {
                            let v = values(&f.path)?;
                            let m = v.len().min(plane);
                            dst[..m].copy_from_slice(&v[..m]);
                        }
                        Ok(())
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("decoder panicked".into()))
                        .err()
                })
                .collect()
        });
        if let Some(e) = errors.into_iter().next() {
            return Err(e);
        }
        let dims = [me.columns as usize, me.rows as usize, n];
        Ok(finish(dims, z_mm, volume, format!("{n} DICOM slices")))
    }

    pub fn decode(path: &Path) -> Result<DynamicImage, String> {
        let obj = open_file(path).map_err(|e| format!("not a readable DICOM file: {e}"))?;
        let frames = obj
            .element_opt(FRAMES)
            .ok()
            .flatten()
            .and_then(|e| e.to_int::<u32>().ok())
            .unwrap_or(1)
            .max(1);
        let pixels = obj
            .decode_pixel_data_frame(frames / 2)
            .map_err(|e| format!("cannot decode DICOM pixel data: {e}"))?;
        let options = ConvertOptions::new()
            .with_voi_lut(VoiLutOption::Default)
            .force_8bit();
        pixels
            .to_dynamic_image_with_options(0, &options)
            .map_err(|e| format!("cannot convert DICOM pixel data: {e}"))
    }
}

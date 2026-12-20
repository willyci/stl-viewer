//! 3D medical volumes shown as their middle axial (z) slice: NIfTI-1 / NIfTI-2 (`.nii`,
//! `.nii.gz`) and VTK XML image data (`.vti`). Values are windowed between the slice's
//! 0.5th and 99.5th percentiles into 8-bit gray, rows flipped so +y points up as in
//! medical viewers.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use flate2::read::{GzDecoder, ZlibDecoder};
use image::{DynamicImage, GrayImage};
use stlv_core::volume::VolumeData;

/// Largest slice decoded (pixels).
const MAX_SLICE: u64 = 1 << 26;

/// Volume geometry for card strips and tooltips.
pub struct VolumeInfo {
    pub dims: [u64; 3],
    pub spacing: Option<[f64; 3]>,
    /// Data type, e.g. `int16`.
    pub data_type: String,
    /// Volumes in a 4D series (NIfTI) or components per voxel (VTI).
    pub extra: Option<(&'static str, u64)>,
}

impl VolumeInfo {
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let [x, y, z] = self.dims;
        let mut rows = vec![("Volume", format!("{x} \u{00D7} {y} \u{00D7} {z} voxels"))];
        if let Some([sx, sy, sz]) = self.spacing {
            rows.push((
                "Spacing",
                format!("{sx:.3} \u{00D7} {sy:.3} \u{00D7} {sz:.3} mm"),
            ));
        }
        rows.push(("Data type", self.data_type.clone()));
        if let Some((label, n)) = self.extra {
            rows.push((label, n.to_string()));
        }
        if z > 1 {
            rows.push(("Shown", format!("slice {} of {z}", z / 2 + 1)));
        }
        rows
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl Scalar {
    fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::I8 => "int8",
            Self::U8 => "uint8",
            Self::I16 => "int16",
            Self::U16 => "uint16",
            Self::I32 => "int32",
            Self::U32 => "uint32",
            Self::I64 => "int64",
            Self::U64 => "uint64",
            Self::F32 => "float32",
            Self::F64 => "float64",
        }
    }

    /// Value of the element starting at `b`.
    fn read(self, b: &[u8], little: bool) -> f64 {
        macro_rules! get {
            ($t:ty, $n:literal) => {{
                let a: [u8; $n] = b[..$n].try_into().unwrap();
                (if little {
                    <$t>::from_le_bytes(a)
                } else {
                    <$t>::from_be_bytes(a)
                }) as f64
            }};
        }
        match self {
            Self::I8 => b[0] as i8 as f64,
            Self::U8 => b[0] as f64,
            Self::I16 => get!(i16, 2),
            Self::U16 => get!(u16, 2),
            Self::I32 => get!(i32, 4),
            Self::U32 => get!(u32, 4),
            Self::I64 => get!(i64, 8),
            Self::U64 => get!(u64, 8),
            Self::F32 => get!(f32, 4),
            Self::F64 => get!(f64, 8),
        }
    }
}

/// Map values to 8-bit gray between robust (0.5 / 99.5 %) limits; `w * h` values, row 0
/// at the bottom (flipped here).
fn to_gray(values: &[f64], w: u32, h: u32) -> DynamicImage {
    let mut finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    let (lo, hi) = if finite.is_empty() {
        (0.0, 1.0)
    } else {
        finite.sort_by(f64::total_cmp);
        let at = |q: f64| finite[((finite.len() - 1) as f64 * q).round() as usize];
        let (lo, hi) = (at(0.005), at(0.995));
        if hi > lo {
            (lo, hi)
        } else {
            (finite[0], finite[finite.len() - 1].max(finite[0] + 1.0))
        }
    };
    let scale = 255.0 / (hi - lo);
    let mut img = GrayImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let v = values[(y * w + x) as usize];
            let g = if v.is_finite() {
                ((v - lo) * scale).clamp(0.0, 255.0)
            } else {
                0.0
            };
            img.put_pixel(x, h - 1 - y, image::Luma([g.round() as u8]));
        }
    }
    DynamicImage::ImageLuma8(img)
}

/// Largest volume read into memory (raw bytes).
const MAX_VOLUME_BYTES: u64 = 2 << 30;

/// Wrap loaded values; CT is recognised by air near -1000 (Hounsfield units).
pub(crate) fn volume_data(
    dims: [u64; 3],
    spacing: [f64; 3],
    values: Vec<f64>,
    what: &str,
) -> VolumeData {
    let values: Vec<f32> = values.into_iter().map(|v| v as f32).collect();
    let mut v = VolumeData {
        dims: dims.map(|d| d as usize),
        spacing,
        values,
        hounsfield: false,
        y_up: true,
        description: what.to_string(),
    };
    let lo = v.quantile(0.01);
    v.hounsfield = lo <= -900.0 && lo >= -1100.0 && v.quantile(0.999) > 200.0;
    v
}

fn check_slice(w: u64, h: u64) -> Result<(), String> {
    if w == 0 || h == 0 || w * h > MAX_SLICE {
        return Err(format!("unsupported slice size {w}x{h}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// NIfTI
// ---------------------------------------------------------------------------------------

pub mod nifti {
    use super::*;

    struct Header {
        dims: [u64; 3],
        volumes: u64,
        scalar: Scalar,
        little: bool,
        vox_offset: u64,
        slope: f64,
        inter: f64,
        spacing: [f64; 3],
    }

    fn open(path: &Path) -> io::Result<Box<dyn Read>> {
        let file = BufReader::new(File::open(path)?);
        Ok(if crate::formats::is_gz(path) {
            Box::new(GzDecoder::new(file))
        } else {
            Box::new(file)
        })
    }

    /// The header and the bytes read for it (which may run into the voxel data).
    fn header(r: &mut dyn Read) -> Result<(Header, Vec<u8>), String> {
        let mut h = vec![0u8; 540];
        let mut got = 0;
        while got < h.len() {
            match r.read(&mut h[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => return Err(e.to_string()),
            }
        }
        if got < 348 {
            return Err("not a NIfTI file (too short)".into());
        }
        let sizeof = |little: bool| {
            let a: [u8; 4] = h[0..4].try_into().unwrap();
            if little {
                i32::from_le_bytes(a)
            } else {
                i32::from_be_bytes(a)
            }
        };
        let (two, little) = match (sizeof(true), sizeof(false)) {
            (348, _) => (false, true),
            (_, 348) => (false, false),
            (540, _) => (true, true),
            (_, 540) => (true, false),
            _ => return Err("not a NIfTI file".into()),
        };
        let i16_at = |o: usize| {
            let a = [h[o], h[o + 1]];
            if little {
                i16::from_le_bytes(a)
            } else {
                i16::from_be_bytes(a)
            }
        };
        let f32_at = |o: usize| {
            let a: [u8; 4] = h[o..o + 4].try_into().unwrap();
            f64::from(if little {
                f32::from_le_bytes(a)
            } else {
                f32::from_be_bytes(a)
            })
        };
        let i64_at = |o: usize| {
            let a: [u8; 8] = h[o..o + 8].try_into().unwrap();
            if little {
                i64::from_le_bytes(a)
            } else {
                i64::from_be_bytes(a)
            }
        };
        let f64_at = |o: usize| {
            let a: [u8; 8] = h[o..o + 8].try_into().unwrap();
            if little {
                f64::from_le_bytes(a)
            } else {
                f64::from_be_bytes(a)
            }
        };
        let (datatype, dim, pix, vox, slope, inter): (i16, [i64; 8], [f64; 4], f64, f64, f64) =
            if two {
                if got < 540 {
                    return Err("NIfTI-2 header too short".into());
                }
                let dim = std::array::from_fn(|i| i64_at(16 + 8 * i));
                let pix = std::array::from_fn(|i| f64_at(104 + 8 * i));
                (
                    i16_at(12),
                    dim,
                    pix,
                    i64_at(168) as f64,
                    f64_at(176),
                    f64_at(184),
                )
            } else {
                let dim = std::array::from_fn(|i| i64::from(i16_at(40 + 2 * i)));
                let pix = std::array::from_fn(|i| f32_at(76 + 4 * i));
                (i16_at(70), dim, pix, f32_at(108), f32_at(112), f32_at(116))
            };
        let scalar = match datatype {
            2 => Scalar::U8,
            4 => Scalar::I16,
            8 => Scalar::I32,
            16 => Scalar::F32,
            64 => Scalar::F64,
            256 => Scalar::I8,
            512 => Scalar::U16,
            768 => Scalar::U32,
            1024 => Scalar::I64,
            1280 => Scalar::U64,
            other => return Err(format!("unsupported NIfTI data type {other}")),
        };
        let n = dim[0].clamp(1, 7) as usize;
        let d = |i: usize| if i <= n { dim[i].max(1) as u64 } else { 1 };
        let min_offset = if two { 544 } else { 352 };
        let header = Header {
            dims: [d(1), d(2), d(3)],
            volumes: (4..=n).map(d).product(),
            scalar,
            little,
            vox_offset: (vox.max(0.0) as u64).max(min_offset),
            slope,
            inter,
            spacing: [pix[1].abs(), pix[2].abs(), pix[3].abs()],
        };
        h.truncate(got);
        Ok((header, h))
    }

    pub fn info(path: &Path) -> Result<VolumeInfo, String> {
        let mut r = open(path).map_err(|e| e.to_string())?;
        let (h, _) = header(&mut r)?;
        Ok(VolumeInfo {
            dims: h.dims,
            spacing: Some(h.spacing).filter(|s| s.iter().all(|v| *v > 0.0)),
            data_type: h.scalar.name().into(),
            extra: (h.volumes > 1).then_some(("Volumes", h.volumes)),
        })
    }

    /// `slices` z slices of the first volume from slice `first`, as scaled values.
    fn read_slices(path: &Path, first: u64, slices: u64) -> Result<(Header, Vec<f64>), String> {
        let mut r = open(path).map_err(|e| e.to_string())?;
        let (h, read) = header(&mut r)?;
        let [w, hh, _] = h.dims;
        check_slice(w, hh)?;
        let es = h.scalar.size() as u64;
        let slice_bytes = w * hh * es;
        // The header read may have consumed the start of the voxel data already.
        let start = h.vox_offset + first * slice_bytes;
        let consumed = read.len() as u64;
        let leftover = &read[start.min(consumed) as usize..];
        let mut data = leftover.chain(&mut r);
        let skip = start.saturating_sub(consumed);
        io::copy(&mut (&mut data).take(skip), &mut io::sink()).map_err(|e| e.to_string())?;
        let total = slice_bytes
            .checked_mul(slices)
            .filter(|&n| n <= MAX_VOLUME_BYTES)
            .ok_or("NIfTI volume is too large")?;
        let mut buf = vec![0u8; total as usize];
        data.read_exact(&mut buf)
            .map_err(|_| "NIfTI file is truncated".to_string())?;
        let slope = if h.slope == 0.0 || !h.slope.is_finite() {
            1.0
        } else {
            h.slope
        };
        let inter = if h.inter.is_finite() { h.inter } else { 0.0 };
        let values: Vec<f64> = buf
            .chunks_exact(es as usize)
            .map(|b| h.scalar.read(b, h.little) * slope + inter)
            .collect();
        Ok((h, values))
    }

    /// The middle z slice of the first volume.
    pub fn slice(path: &Path) -> Result<DynamicImage, String> {
        let info = info(path)?;
        let (h, values) = read_slices(path, info.dims[2] / 2, 1)?;
        Ok(to_gray(&values, h.dims[0] as u32, h.dims[1] as u32))
    }

    /// The whole first volume.
    pub fn load(path: &Path) -> Result<VolumeData, String> {
        let info = info(path)?;
        let (h, values) = read_slices(path, 0, info.dims[2])?;
        let spacing = h
            .spacing
            .map(|s| if s > 0.0 && s.is_finite() { s } else { 1.0 });
        Ok(volume_data(h.dims, spacing, values, "NIfTI volume"))
    }
}

// ---------------------------------------------------------------------------------------
// VTI (VTK XML ImageData)
// ---------------------------------------------------------------------------------------

pub mod vti {
    use super::*;

    /// `name="value"` of the first `<tag ...>` in `xml`.
    fn attr<'a>(tag_text: &'a str, name: &str) -> Option<&'a str> {
        let mut rest = tag_text;
        while let Some(i) = rest.find(name) {
            let before = rest[..i].chars().last();
            let after = &rest[i + name.len()..];
            let after_trim = after.trim_start();
            if matches!(before, Some(c) if c.is_whitespace()) && after_trim.starts_with('=') {
                let v = after_trim[1..].trim_start();
                let q = v.chars().next()?;
                if q == '"' || q == '\'' {
                    let end = v[1..].find(q)?;
                    return Some(&v[1..1 + end]);
                }
            }
            rest = after;
        }
        None
    }

    /// The text of the opening tag `<name ...>` starting at or after `from`.
    fn tag<'a>(xml: &'a str, name: &str, from: usize) -> Option<(usize, &'a str)> {
        let pat = format!("<{name}");
        let mut at = from;
        loop {
            let i = at + xml[at..].find(&pat)?;
            let next = xml[i + pat.len()..].chars().next()?;
            if next.is_whitespace() || next == '>' || next == '/' {
                let end = i + xml[i..].find('>')?;
                return Some((i, &xml[i..=end]));
            }
            at = i + pat.len();
        }
    }

    struct Layout<'a> {
        /// The XML part (up to `<AppendedData`), as text.
        xml: &'a str,
        dims: [u64; 3],
        spacing: Option<[f64; 3]>,
        little: bool,
        header64: bool,
        compressed: bool,
        /// The chosen `<DataArray ...>` tag and where its content starts.
        array: &'a str,
        array_content: usize,
        scalar: Scalar,
        components: u64,
    }

    fn scalar(name: &str) -> Option<Scalar> {
        Some(match name {
            "Int8" | "Char" => Scalar::I8,
            "UInt8" | "UnsignedChar" => Scalar::U8,
            "Int16" | "Short" => Scalar::I16,
            "UInt16" | "UnsignedShort" => Scalar::U16,
            "Int32" | "Int" => Scalar::I32,
            "UInt32" | "UnsignedInt" => Scalar::U32,
            "Int64" | "Long" | "LongLong" => Scalar::I64,
            "UInt64" | "UnsignedLong" | "UnsignedLongLong" => Scalar::U64,
            "Float32" | "Float" => Scalar::F32,
            "Float64" | "Double" => Scalar::F64,
            _ => return None,
        })
    }

    fn layout(xml: &str) -> Result<Layout<'_>, String> {
        let (_, file) = tag(xml, "VTKFile", 0).ok_or("not a VTK XML file")?;
        if attr(file, "type") != Some("ImageData") {
            return Err("VTK file is not ImageData".into());
        }
        let little = attr(file, "byte_order") != Some("BigEndian");
        let header64 = attr(file, "header_type") == Some("UInt64");
        let compressed = match attr(file, "compressor") {
            None | Some("") => false,
            Some("vtkZLibDataCompressor") => true,
            Some(other) => return Err(format!("unsupported VTK compressor {other}")),
        };
        let (_, image) = tag(xml, "ImageData", 0).ok_or("no <ImageData>")?;
        let ext: Vec<i64> = attr(image, "WholeExtent")
            .ok_or("no WholeExtent")?
            .split_whitespace()
            .filter_map(|v| v.parse().ok())
            .collect();
        if ext.len() != 6 {
            return Err("bad WholeExtent".into());
        }
        let dims = [0, 1, 2].map(|i| (ext[2 * i + 1] - ext[2 * i] + 1).max(1) as u64);
        let spacing = attr(image, "Spacing").and_then(|s| {
            let v: Vec<f64> = s
                .split_whitespace()
                .filter_map(|v| v.parse().ok())
                .collect();
            (v.len() == 3).then(|| [v[0], v[1], v[2]])
        });
        // Point data first (its scalars array if named), else cell data.
        let mut chosen = None;
        for section in ["PointData", "CellData"] {
            let Some((at, sec)) = tag(xml, section, 0) else {
                continue;
            };
            let wanted = attr(sec, "Scalars");
            let end = xml[at..]
                .find(&format!("</{section}>"))
                .map_or(xml.len(), |e| at + e);
            let mut from = at;
            let mut first = None;
            while let Some((i, t)) = tag(xml, "DataArray", from).filter(|(i, _)| *i < end) {
                let content = i + t.len();
                if first.is_none() {
                    first = Some((t, content));
                }
                if wanted.is_some() && attr(t, "Name") == wanted {
                    first = Some((t, content));
                    break;
                }
                from = content;
            }
            if let Some(f) = first {
                let cells = section == "CellData";
                chosen = Some((f, cells));
                break;
            }
        }
        let ((array, array_content), cells) = chosen.ok_or("no data arrays")?;
        // Cell data has one value per voxel cell: one fewer along each axis.
        let dims = if cells {
            dims.map(|d| (d - 1).max(1))
        } else {
            dims
        };
        let scalar = scalar(attr(array, "type").ok_or("DataArray without type")?)
            .ok_or("unsupported DataArray type")?;
        let components = attr(array, "NumberOfComponents")
            .and_then(|c| c.parse().ok())
            .unwrap_or(1u64)
            .max(1);
        Ok(Layout {
            xml,
            dims,
            spacing,
            little,
            header64,
            compressed,
            array,
            array_content,
            scalar,
            components,
        })
    }

    /// Text up to the appended data marker (binary after it is not UTF-8).
    fn xml_part(bytes: &[u8]) -> (&str, Option<usize>) {
        let marker = b"<AppendedData";
        let cut = bytes.windows(marker.len()).position(|w| w == marker);
        let end = cut.unwrap_or(bytes.len());
        (
            std::str::from_utf8(&bytes[..end]).unwrap_or_else(|e| {
                // Keep the valid prefix.
                std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or("")
            }),
            cut,
        )
    }

    pub fn info(path: &Path) -> Result<VolumeInfo, String> {
        // The geometry is in the first few KB.
        let mut head = Vec::new();
        File::open(path)
            .map_err(|e| e.to_string())?
            .take(64 * 1024)
            .read_to_end(&mut head)
            .map_err(|e| e.to_string())?;
        let (xml, _) = xml_part(&head);
        let l = layout(xml)?;
        Ok(VolumeInfo {
            dims: l.dims,
            spacing: l.spacing,
            data_type: l.scalar.name().into(),
            extra: (l.components > 1).then_some(("Components", l.components)),
        })
    }

    fn base64(text: &str) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(text.len() * 3 / 4);
        let (mut acc, mut bits) = (0u32, 0u32);
        for c in text.bytes() {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' => break,
                c if c.is_ascii_whitespace() => continue,
                _ => return Err("bad base64 data".into()),
            };
            acc = (acc << 6) | u32::from(v);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        Ok(out)
    }

    /// Reads the VTK binary block header: `[n_blocks, block, last_block, sizes...]` when
    /// compressed, `[byte_count]` otherwise.
    struct Words<'a> {
        b: &'a [u8],
        at: usize,
        w64: bool,
        little: bool,
    }

    impl Words<'_> {
        fn next(&mut self) -> Result<u64, String> {
            let n = if self.w64 { 8 } else { 4 };
            let b = self
                .b
                .get(self.at..self.at + n)
                .ok_or("VTI data is truncated")?;
            self.at += n;
            Ok(if self.w64 {
                let a: [u8; 8] = b.try_into().unwrap();
                if self.little {
                    u64::from_le_bytes(a)
                } else {
                    u64::from_be_bytes(a)
                }
            } else {
                let a: [u8; 4] = b.try_into().unwrap();
                u64::from(if self.little {
                    u32::from_le_bytes(a)
                } else {
                    u32::from_be_bytes(a)
                })
            })
        }
    }

    /// Uncompressed array bytes from VTK's binary layout (`bytes` starts at the header).
    fn unpack(l: &Layout, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let mut words = Words {
            b: bytes,
            at: 0,
            w64: l.header64,
            little: l.little,
        };
        if !l.compressed {
            let n = words.next()? as usize;
            let start = words.at;
            return bytes
                .get(start..start + n)
                .map(<[u8]>::to_vec)
                .ok_or_else(|| "VTI data is truncated".into());
        }
        let blocks = words.next()? as usize;
        let _block = words.next()?;
        let _last = words.next()?;
        let sizes: Vec<u64> = (0..blocks)
            .map(|_| words.next())
            .collect::<Result<_, _>>()?;
        let mut at = words.at;
        let mut out = Vec::new();
        for size in sizes {
            let chunk = bytes
                .get(at..at + size as usize)
                .ok_or("VTI data is truncated")?;
            ZlibDecoder::new(chunk)
                .read_to_end(&mut out)
                .map_err(|e| format!("bad compressed VTI data: {e}"))?;
            at += size as usize;
        }
        Ok(out)
    }

    /// Inline base64 with compression: the header and the data are encoded separately.
    fn unpack_inline(l: &Layout, text: &str) -> Result<Vec<u8>, String> {
        let text = text.trim();
        if !l.compressed {
            return unpack(l, &base64(text)?);
        }
        let w = if l.header64 { 8 } else { 4 };
        // The first base64 group holds at least the 3 fixed words; decode it to learn the
        // block count, then the full header length.
        let first = base64(&text[..text.len().min(((3 * w + 2) / 3) * 4)])?;
        let mut words = Words {
            b: &first,
            at: 0,
            w64: l.header64,
            little: l.little,
        };
        let blocks = words.next()? as usize;
        let header_bytes = (3 + blocks) * w;
        let header_chars = header_bytes.div_ceil(3) * 4;
        let mut all = base64(text.get(..header_chars).ok_or("VTI data is truncated")?)?;
        all.truncate(header_bytes);
        all.extend(base64(&text[header_chars..])?);
        unpack(l, &all)
    }

    /// Dimensions, spacing and the first component of every point of the chosen array.
    fn read_all(path: &Path) -> Result<([u64; 3], Option<[f64; 3]>, Vec<f64>), String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let (xml, appended_at) = xml_part(&bytes);
        let l = layout(xml)?;
        let [w, h, d] = l.dims;
        check_slice(w, h)?;
        let format = attr(l.array, "format").unwrap_or("ascii");
        let count = w * h * d * l.components;
        let values: Vec<f64> = if format == "ascii" {
            let end = l.xml[l.array_content..]
                .find("</DataArray>")
                .map_or(l.xml.len(), |e| l.array_content + e);
            l.xml[l.array_content..end]
                .split_whitespace()
                .filter_map(|v| v.parse().ok())
                .collect()
        } else {
            let raw = if format == "appended" {
                let start = appended_at.ok_or("no <AppendedData>")?;
                let tag_end = start
                    + bytes[start..]
                        .iter()
                        .position(|&b| b == b'>')
                        .ok_or("bad <AppendedData>")?;
                let tag_text = std::str::from_utf8(&bytes[start..=tag_end]).unwrap_or("");
                let underscore = tag_end
                    + bytes[tag_end..]
                        .iter()
                        .position(|&b| b == b'_')
                        .ok_or("bad <AppendedData>")?;
                let offset: usize = attr(l.array, "offset")
                    .and_then(|o| o.parse().ok())
                    .unwrap_or(0);
                let data = &bytes[underscore + 1..];
                if attr(tag_text, "encoding") == Some("base64") {
                    let end = data
                        .windows(16)
                        .position(|w| w.starts_with(b"</AppendedData"))
                        .unwrap_or(data.len());
                    let text = std::str::from_utf8(&data[..end]).map_err(|e| e.to_string())?;
                    unpack_inline(&l, text.get(offset..).ok_or("bad VTI offset")?)?
                } else {
                    unpack(&l, data.get(offset..).ok_or("bad VTI offset")?)?
                }
            } else {
                let end = l.xml[l.array_content..]
                    .find("</DataArray>")
                    .map_or(l.xml.len(), |e| l.array_content + e);
                unpack_inline(&l, &l.xml[l.array_content..end])?
            };
            let es = l.scalar.size();
            raw.chunks_exact(es)
                .map(|b| l.scalar.read(b, l.little))
                .collect()
        };
        if (values.len() as u64) < count {
            return Err("VTI data is truncated".into());
        }
        let first: Vec<f64> = if l.components > 1 {
            values
                .iter()
                .step_by(l.components as usize)
                .copied()
                .collect()
        } else {
            values
        };
        Ok((l.dims, l.spacing, first))
    }

    /// The middle z slice of the chosen array (first component).
    pub fn slice(path: &Path) -> Result<DynamicImage, String> {
        let ([w, h, d], _, values) = read_all(path)?;
        let plane = (w * h) as usize;
        let z = (d / 2) as usize;
        Ok(to_gray(
            &values[z * plane..(z + 1) * plane],
            w as u32,
            h as u32,
        ))
    }

    /// The whole volume (first component).
    pub fn load(path: &Path) -> Result<VolumeData, String> {
        let (dims, spacing, values) = read_all(path)?;
        let spacing = spacing.unwrap_or([1.0; 3]).map(|s| {
            if s.abs() > 0.0 && s.is_finite() {
                s.abs()
            } else {
                1.0
            }
        });
        Ok(volume_data(dims, spacing, values, "VTK image data"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("stlv-volume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// A 4x3x5 int16 NIfTI-1 volume whose voxel value is its z index * 100 + x.
    fn nifti_bytes() -> Vec<u8> {
        let mut h = vec![0u8; 352];
        h[0..4].copy_from_slice(&348i32.to_le_bytes());
        for (i, d) in [3i16, 4, 3, 5, 1, 1, 1, 1].iter().enumerate() {
            h[40 + 2 * i..42 + 2 * i].copy_from_slice(&d.to_le_bytes());
        }
        h[70..72].copy_from_slice(&4i16.to_le_bytes());
        h[72..74].copy_from_slice(&16i16.to_le_bytes());
        for i in 1..4 {
            h[76 + 4 * i..80 + 4 * i].copy_from_slice(&0.5f32.to_le_bytes());
        }
        h[108..112].copy_from_slice(&352f32.to_le_bytes());
        h[344..348].copy_from_slice(b"n+1\0");
        for z in 0..5i16 {
            for _y in 0..3 {
                for x in 0..4i16 {
                    h.extend((z * 100 + x).to_le_bytes());
                }
            }
        }
        h
    }

    #[test]
    fn nifti_plain_and_gzipped() {
        let plain = temp("v.nii");
        std::fs::write(&plain, nifti_bytes()).unwrap();
        let gz = temp("v.nii.gz");
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&nifti_bytes()).unwrap();
        std::fs::write(&gz, enc.finish().unwrap()).unwrap();
        for p in [&plain, &gz] {
            let info = nifti::info(p).unwrap();
            assert_eq!(info.dims, [4, 3, 5]);
            assert_eq!(info.data_type, "int16");
            let img = nifti::slice(p).unwrap().into_luma8();
            assert_eq!(img.dimensions(), (4, 3));
            // Slice z = 2 holds 200..203: windowed to a left-to-right ramp.
            assert!(img.get_pixel(0, 0)[0] < img.get_pixel(3, 0)[0]);
            let v = nifti::load(p).unwrap();
            assert_eq!(v.dims, [4, 3, 5]);
            assert_eq!(v.spacing, [0.5; 3]);
            // x + 4 * (y + 3 * z): voxel (3, 1, 4) holds 4 * 100 + 3.
            assert_eq!(v.values[3 + 4 * (1 + 3 * 4)], 403.0);
            assert!(!v.hounsfield);
        }
    }

    #[test]
    fn vti_ascii_binary_and_appended() {
        // 3x2x3 Float32 points, value = z * 10 + x.
        let values: Vec<f32> = (0..3)
            .flat_map(|z| (0..2).flat_map(move |_y| (0..3).map(move |x| (z * 10 + x) as f32)))
            .collect();
        let head = |extra: &str| {
            format!(
                "<?xml version=\"1.0\"?>\n<VTKFile type=\"ImageData\" version=\"0.1\" byte_order=\"LittleEndian\" header_type=\"UInt32\"{extra}>\n<ImageData WholeExtent=\"0 2 0 1 0 2\" Origin=\"0 0 0\" Spacing=\"1 1 2\">\n<Piece Extent=\"0 2 0 1 0 2\">\n<PointData Scalars=\"density\">\n"
            )
        };
        let tail = "</PointData>\n</Piece>\n</ImageData>\n";
        let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let b64 = |b: &[u8]| {
            const T: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::new();
            for c in b.chunks(3) {
                let n = (u32::from(c[0]) << 16)
                    | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                    | u32::from(*c.get(2).unwrap_or(&0));
                for i in 0..4 {
                    if i <= c.len() {
                        s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                    } else {
                        s.push('=');
                    }
                }
            }
            s
        };
        let ascii: Vec<String> = values.iter().map(|v| v.to_string()).collect();
        let mut sized = (raw.len() as u32).to_le_bytes().to_vec();
        sized.extend(&raw);
        // zlib, one block.
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&raw).unwrap();
        let zdata = z.finish().unwrap();
        let mut zhead = Vec::new();
        for w in [1u32, raw.len() as u32, raw.len() as u32, zdata.len() as u32] {
            zhead.extend(w.to_le_bytes());
        }
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("ascii.vti", format!("{}<DataArray type=\"Float32\" Name=\"density\" format=\"ascii\">{}</DataArray>\n{tail}</VTKFile>", head(""), ascii.join(" ")).into_bytes()),
            ("binary.vti", format!("{}<DataArray type=\"Float32\" Name=\"density\" format=\"binary\">{}</DataArray>\n{tail}</VTKFile>", head(""), b64(&sized)).into_bytes()),
            ("zbinary.vti", format!("{}<DataArray type=\"Float32\" Name=\"density\" format=\"binary\">{}{}</DataArray>\n{tail}</VTKFile>", head(" compressor=\"vtkZLibDataCompressor\""), b64(&zhead), b64(&zdata)).into_bytes()),
            ("appended.vti", {
                let mut f = format!("{}<DataArray type=\"Float32\" Name=\"density\" format=\"appended\" offset=\"0\"/>\n{tail}<AppendedData encoding=\"raw\">\n_", head(" compressor=\"vtkZLibDataCompressor\"")).into_bytes();
                f.extend(&zhead);
                f.extend(&zdata);
                f.extend(b"\n</AppendedData>\n</VTKFile>");
                f
            }),
        ];
        for (name, bytes) in files {
            let p = temp(name);
            std::fs::write(&p, bytes).unwrap();
            let info = vti::info(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(info.dims, [3, 2, 3], "{name}");
            let img = vti::slice(&p)
                .unwrap_or_else(|e| panic!("{name}: {e}"))
                .into_luma8();
            assert_eq!(img.dimensions(), (3, 2), "{name}");
            assert!(img.get_pixel(0, 0)[0] < img.get_pixel(2, 0)[0], "{name}");
            let v = vti::load(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(v.dims, [3, 2, 3], "{name}");
            assert_eq!(v.values.len(), 18, "{name}");
        }
    }
}

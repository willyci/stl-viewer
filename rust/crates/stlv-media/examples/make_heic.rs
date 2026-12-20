//! Dev tool: write a HEIC test file with the WIC HEIF encoder (needs the Store "HEIF Image
//! Extensions"). `cargo run -p stlv-media --example make_heic -- in.png out.heic`

use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows_core::{GUID, HSTRING};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let img = image::open(&args[1]).expect("input image").into_rgba8();
    let (w, h) = img.dimensions();
    // WIC's HEIF encoder takes 32bpp BGRA.
    let bgra: Vec<u8> = img
        .pixels()
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let f: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let stream = f.CreateStream().unwrap();
        stream
            .InitializeFromFilename(&HSTRING::from(args[2].as_str()), 0x4000_0000)
            .unwrap();
        let enc = f
            .CreateEncoder(&GUID_ContainerFormatHeif, std::ptr::null())
            .expect("HEIF encoder (install HEIF Image Extensions)");
        enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
        let mut frame = None;
        let mut props = None;
        enc.CreateNewFrame(&mut frame, &mut props).unwrap();
        let frame = frame.unwrap();
        frame.Initialize(props.as_ref()).unwrap();
        frame.SetSize(w, h).unwrap();
        let mut fmt: GUID = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt).unwrap();
        frame.WritePixels(h, w * 4, &bgra).unwrap();
        frame.Commit().unwrap();
        enc.Commit().unwrap();
    }
    println!("wrote {} ({w}x{h})", args[2]);
}

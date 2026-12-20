//! File operations from the grid's context menu, done by the Windows shell like Explorer:
//! copy / paste through the system clipboard (so files can go to and from Explorer),
//! duplicate as "name - Copy", and delete to the Recycle Bin.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use windows::Win32::Foundation::{HANDLE, HGLOBAL, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::{
    DROPFILES, DragQueryFileW, FO_COPY, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, HDROP, SHFILEOPSTRUCTW, SHFileOperationW,
};
use windows_core::{BOOL, PCWSTR};

/// What a finished operation did, for the status bar.
pub struct Done {
    pub message: String,
    /// The folder whose listing changed.
    pub folder: Option<PathBuf>,
}

/// One shell operation on a background thread (copying big files shows the shell's
/// progress dialog without freezing the window).
#[derive(Default)]
pub struct FileOps {
    running: Option<Receiver<Done>>,
}

impl FileOps {
    pub fn is_busy(&self) -> bool {
        self.running.is_some()
    }

    pub fn poll(&mut self) -> Option<Done> {
        let done = self.running.as_ref()?.try_recv().ok()?;
        self.running = None;
        Some(done)
    }

    fn spawn(&mut self, ctx: &egui::Context, job: impl FnOnce() -> Done + Send + 'static) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stlv-fileop".into())
            .spawn(move || {
                let _ = tx.send(job());
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.running = Some(rx);
        }
    }

    /// Copies of `files` next to them ("name - Copy.ext").
    pub fn duplicate(&mut self, ctx: &egui::Context, files: Vec<PathBuf>) {
        let Some(folder) = files
            .first()
            .and_then(|f| f.parent())
            .map(Path::to_path_buf)
        else {
            return;
        };
        self.spawn(ctx, move || {
            let n = files.len();
            let message = match shell_op(FO_COPY, &files, Some(&folder)) {
                Ok(()) => format!("Duplicated {}", items(n)),
                Err(e) => format!("Duplicate failed: {e}"),
            };
            Done {
                message,
                folder: Some(folder),
            }
        });
    }

    /// Paste the clipboard's files into `folder` (renamed on a name clash).
    pub fn paste(&mut self, ctx: &egui::Context, folder: PathBuf) {
        let files = match clipboard_files() {
            Ok(f) if !f.is_empty() => f,
            Ok(_) => {
                self.spawn(ctx, || Done {
                    message: "Nothing to paste: copy files first".into(),
                    folder: None,
                });
                return;
            }
            Err(e) => {
                self.spawn(ctx, move || Done {
                    message: format!("Paste failed: {e}"),
                    folder: None,
                });
                return;
            }
        };
        // A folder cannot be pasted into itself.
        if let Some(f) = files.iter().find(|f| folder.starts_with(f)) {
            let message = format!("Cannot paste \"{}\" into itself", crate::text::basename(f));
            self.spawn(ctx, move || Done {
                message,
                folder: None,
            });
            return;
        }
        self.spawn(ctx, move || {
            let n = files.len();
            let message = match shell_op(FO_COPY, &files, Some(&folder)) {
                Ok(()) => format!("Pasted {}", items(n)),
                Err(e) => format!("Paste failed: {e}"),
            };
            Done {
                message,
                folder: Some(folder),
            }
        });
    }

    /// Move `files` to the Recycle Bin (the app asks first).
    pub fn delete(&mut self, ctx: &egui::Context, files: Vec<PathBuf>) {
        let folder = files
            .first()
            .and_then(|f| f.parent())
            .map(Path::to_path_buf);
        self.spawn(ctx, move || {
            let n = files.len();
            let message = match shell_op(FO_DELETE, &files, None) {
                Ok(()) => format!("Moved {} to the Recycle Bin", items(n)),
                Err(e) => format!("Delete failed: {e}"),
            };
            Done { message, folder }
        });
    }
}

pub fn items(n: usize) -> String {
    if n == 1 {
        "1 item".into()
    } else {
        format!("{n} items")
    }
}

/// Double-NUL-terminated list of paths, as the shell APIs take them.
fn path_list<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut out = Vec::new();
    for p in paths {
        out.extend(p.as_os_str().encode_wide());
        out.push(0);
    }
    out.push(0);
    out
}

fn shell_op(func: u32, files: &[PathBuf], to: Option<&Path>) -> Result<(), String> {
    if files.is_empty() {
        return Ok(());
    }
    let from = path_list(files);
    let to = to.map(|t| path_list([&t.to_path_buf()]));
    let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR;
    if func == FO_COPY {
        flags |= FOF_RENAMEONCOLLISION;
    } else {
        // The app already asked.
        flags |= FOF_NOCONFIRMATION;
    }
    let mut op = SHFILEOPSTRUCTW {
        wFunc: func,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: to.as_ref().map_or(PCWSTR::null(), |t| PCWSTR(t.as_ptr())),
        fFlags: flags.0 as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        return Err(format!("error 0x{code:X}"));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("cancelled".into());
    }
    Ok(())
}

/// Put `files` on the clipboard as a file list (Explorer can paste them too).
pub fn copy_to_clipboard(files: &[PathBuf]) -> Result<(), String> {
    let list = path_list(files);
    let header = std::mem::size_of::<DROPFILES>();
    let bytes = header + list.len() * 2;
    unsafe {
        let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            return Err("out of memory".into());
        }
        let drop = DROPFILES {
            pFiles: header as u32,
            pt: POINT::default(),
            fNC: BOOL(0),
            fWide: BOOL(1),
        };
        std::ptr::copy_nonoverlapping((&drop as *const DROPFILES).cast::<u8>(), ptr, header);
        std::ptr::copy_nonoverlapping(list.as_ptr().cast::<u8>(), ptr.add(header), list.len() * 2);
        let _ = GlobalUnlock(mem);
        OpenClipboard(None).map_err(|e| format!("clipboard busy: {e}"))?;
        let result = EmptyClipboard()
            .and_then(|()| SetClipboardData(u32::from(CF_HDROP.0), Some(HANDLE(mem.0))))
            .map(|_| ())
            .map_err(|e| e.to_string());
        let _ = CloseClipboard();
        result
    }
}

/// Files on the clipboard (copied here or in Explorer).
pub fn clipboard_files() -> Result<Vec<PathBuf>, String> {
    use std::os::windows::ffi::OsStringExt;
    unsafe {
        if IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_err() {
            return Ok(Vec::new());
        }
        OpenClipboard(None).map_err(|e| format!("clipboard busy: {e}"))?;
        let mut out = Vec::new();
        if let Ok(h) = GetClipboardData(u32::from(CF_HDROP.0)) {
            let drop = HDROP(h.0);
            let n = DragQueryFileW(drop, u32::MAX, None);
            for i in 0..n {
                let len = DragQueryFileW(drop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                out.push(PathBuf::from(std::ffi::OsString::from_wide(&buf[..got])));
            }
        }
        let _ = CloseClipboard();
        Ok(out)
    }
}

/// Whether the clipboard holds files (enables "Paste").
pub fn clipboard_has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the copy is exercised: the clipboard and the Recycle Bin are the user's.
    #[test]
    fn duplicate_is_named_like_explorer() {
        let dir = std::env::temp_dir().join(format!("stlv-fileops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.stl");
        std::fs::write(&a, b"solid a").unwrap();
        shell_op(FO_COPY, &[a.clone()], Some(&dir)).unwrap();
        assert!(dir.join("a - Copy.stl").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_are_double_nul_terminated() {
        let l = path_list(&[PathBuf::from("a"), PathBuf::from("bc")]);
        assert_eq!(l, vec![97, 0, 98, 99, 0, 0]);
    }
}

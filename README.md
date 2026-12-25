# STL Viewer

**A small, fast preview tool for 3D printing files.** Browse a folder and see every model and
image in it as a thumbnail, open a model to spin it around, check its size, triangle count and
volume, and slice through it before you send it to the slicer.

**[⬇ Download STLViewer.zip](https://github.com/willyci/stl-viewer/releases/latest/download/STLViewer.zip)** (Windows 10/11, 64-bit; about 13 MB; no install needed), or see
[all releases](https://github.com/willyci/stl-viewer/releases).

- **3D models**: STL (ASCII and binary), 3MF (multi-part and multi-color), OBJ, G-code, PLY,
  glTF / GLB, COLLADA (`.dae`), FBX (binary) and DXF. Scene formats (glTF, DAE, FBX) keep their
  part layout and are turned Z-up in millimeters; DXF shows 3D faces and meshes, or the lines of a
  2D drawing (ACIS solids cannot be read).
- **Images and videos**: JPEG, PNG, WebP, HEIC / HEIF, AVIF, BMP, TIFF, GIF and SVG images,
  and WebM, MP4, MOV,
  M4V, WMV, AVI and MKV videos, in the same browser.
- **Medical images**: DICOM (`.dcm`, with the file's window / level; multi-frame files show
  the middle frame), NIfTI (`.nii`, `.nii.gz`) and VTK image data (`.vti`) volumes (the middle
  slice), plus TIFF, JPEG, BMP and GIF, with a "Medical images" entry in the Show dropdown. Tooltips list the
  modality, size, frames / volume dimensions and encoding (never patient data).
- **Medical scans in 2D and 3D**: NIfTI, VTI and DICOM files open as a volume in the preview and the
  full view (a DICOM slice brings in every slice of its series from the same folder). A "2D | 3D" toggle
  switches between browsing the slices (slider or mouse wheel, adjustable black / white window) and GPU
  volume rendering (Volume, MIP and Surface modes, CT presets in Hounsfield units; drag to rotate).
- **Documents (read-only)**: text and code files (`.txt`, `.log`, `.nfo`, `.md`, `.csv`, `.json`,
  `.xml`, `.html`, `.js`, `.py`, `.rs`, `.ini`, …) with line numbers (`.nfo` / `.diz` art in the
  DOS code page); Word documents (`.docx`, `.doc`, `.odt`) as formatted text with headings, lists
  and tables; spreadsheets (`.xlsx`, `.xls`, `.xlsm`, `.xlsb`, `.ods`) as a grid with sheet tabs;
  and PDF pages (rendered in pure Rust). Nothing can be edited. A "Documents" entry in the Show
  dropdown lists them.
- **Familiar layout**: like an image browser (FastStone Image Viewer): folder tree with a live
  preview underneath, thumbnails (large or small) or a Details list on the right, and a "Show"
  dropdown to list all files, 3D models only, images only or videos only.
- **Video thumbnails**: each video's card shows the frame at 10 seconds (cached like model
  previews).
- **Portable, no install**: one `STLViewer.exe` with no runtime, DLLs or installer. Copy it
  anywhere, including a USB stick, and run it.
- **Thumbnail cache**: previews are rendered once and stored in a small SQLite database, so a
  folder you have seen before opens instantly.
- **Remembers your settings**: model color, last folder, icon size, sort order, window size
  and layout come back the next time you start it.
- **Written in Rust for speed**: models load on worker threads, thumbnails render on the GPU in
  the background, and meshes with millions of triangles stay smooth to orbit.

## Screenshots

**Folder grid**: every model and image in a folder as a thumbnail, sortable by name, size or
date.

![Folder grid with model and image thumbnails](rust/docs/screenshots/stl_1.png)

**Large icons and file details**: double the thumbnail size, and hover a card for its type,
size, date, dimensions and triangle count. Thumbnails keep rendering in the background.

![Large icons with the file details tooltip](rust/docs/screenshots/stl_2.png)

**3D view**: orbit, pan and zoom a model, change its color, and read its dimensions and volume.
The slider on the right cuts the model from the top or the bottom to look inside.

![A model in the 3D view with the cross-section slider](rust/docs/screenshots/stl_3.png)

**Large meshes**: an 83 MB, 1.7-million-triangle STL loads in a fraction of a second.

![Close-up of a 1.7 million triangle model](rust/docs/screenshots/stl_4.png)

## Quick start

1. [Download `STLViewer.zip`](https://github.com/willyci/stl-viewer/releases/latest/download/STLViewer.zip) and unzip
   `STLViewer.exe` to any folder.
2. Optional: put an empty file named `portable.txt` next to it to keep the cache and settings
   in a `cache` folder beside the exe (see [Settings and portable mode](#settings-and-portable-mode)).
3. Run it, or drag a folder or file onto it, or from a terminal: `STLViewer C:\path\to\models`.

Pick a folder in the tree (or double-click a folder card) to see its thumbnails. Click a
thumbnail to preview it under the tree; double-click it (or press Enter) to open it full size,
and press Esc or **◀ Back** to return to the thumbnails. Use **Show** to list all files, 3D
models, images, videos, medical images or documents.

## About this version

This is a Rust rewrite of the original PySide6 + VTK app (`app.py` and friends in this folder): the same window,
file browser, thumbnail grid, 3D viewport and media viewers, built on [egui]/[eframe] with a custom
[wgpu] renderer. The Rust code lives in [`rust/`](rust/). It shares the original's thumbnail cache, and adds the features listed under
[Differences from the Python app](#differences-from-the-python-app).

[egui]: https://github.com/emilk/egui
[eframe]: https://github.com/emilk/egui/tree/master/crates/eframe
[wgpu]: https://wgpu.rs

## Building

Requirements: Windows 10/11 and Rust 1.95+.

Every dependency is pure Rust, so no C compiler is needed. With the **MSVC** toolchain (Visual
Studio C++ build tools installed) plain `cargo` works. With the **windows-gnu** toolchain, run
cargo through the wrapper scripts, from the `rust` folder:

```powershell
cd rust
rustup component add llvm-tools     # once
.\build.ps1 build --release          # -> rust\target\release\STLViewer.exe
.\build.ps1 run -- C:\path\to\models
.\build.ps1 test --workspace
```

From Git Bash: `source env.sh` once per shell, then use `cargo` normally.

Why the wrappers exist: the `windows` and `wgpu` crates link system DLLs via `raw-dylib`, which on
windows-gnu needs a `dlltool`. Rust's bundled one requires an assembler that isn't shipped, so the
scripts put LLVM's `llvm-ar` (which acts as an assembler-free dlltool under that name) on PATH from
`.tools/`, together with rust-lld's `ld.lld` shim. `.cargo/config.toml` then links with lld,
because GNU ld mis-links those import libraries (the exe crashes before `main`).

`default-members` is the app crate, so pass `--workspace` to test or lint everything.

## Running

```
STLViewer [PATH] [--cache-db FILE]
```

`PATH` is a folder to browse or a file to select (the tree is rooted one level above its
folder); without it the app reopens the last folder. `--filter all|models|images|videos|medical|docs` picks
the file types shown. `STLViewer --help` lists the debug options (`--select`,
`--shading`, `--preset`, `--screenshot`, `--script`, …) used for automated verification.

The GPU defaults to the power-saving adapter, as Windows does for the original app; set
`WGPU_POWER_PREF=high` to use a discrete GPU.

### Controls

| Action | Input |
|---|---|
| Orbit / pan / zoom | left drag / middle drag (or Shift+left) / wheel or right drag |
| Roll | Ctrl+left drag |
| Camera presets | "View:" dropdown (Isometric, Top, Front, Right, Back, Left, Bottom); pick again to reset |
| Preview a file | click its thumbnail (or move with the arrow keys, Home / End, Page Up / Down) |
| Open full size | double-click the thumbnail or press Enter; a folder card opens that folder |
| Step through files | ◀ Prev / Next ▶, or ← / → in the full view |
| Return to the thumbnails | ◀ Back, Esc or Backspace |
| Search | type in the search box at the top: finds files by name in the current folder and all its subfolders (several words must all appear; `*` and `?` are wildcards, e.g. `*.3mf`); the Show filter applies; Esc or ✕ clears it |
| Choose file types | "Show" dropdown: all files, 3D models, images, videos, medical images (DICOM, NIfTI, VTI, TIFF, JPEG, BMP, GIF) or documents (text, Word, spreadsheets, PDF) |
| Thumbnails or a list | Large Icons / Small Icons / Details dropdown; in Details, click a column header (Name, Date modified, Size) to sort, again to reverse |
| Sort the thumbnails | "Sort" dropdown: name, size or date, each in both directions (folders first) |
| Resize the panes | drag the bars between the tree, the preview and the thumbnails |
| File details | hover a thumbnail: type, size, date, dimensions, counts, and why a preview is missing |
| Cross-section | drag the Z slider handles at the right of the 3D view (the preview or the full view) to cut from the top or bottom; double-click it to reset |
| Document | scroll with the wheel or the scroll bars; spreadsheets: sheet tabs at the bottom; PDF: Ctrl+wheel zooms |
| Medical scan (DICOM / NIfTI / VTI) | "2D | 3D" toggle at the top right; in 2D drag the slice slider or scroll the wheel over the image; the full view adds the window (2D) or Render / Preset / window / opacity (3D) panel at the top left |
| Select several files | Ctrl+click adds or removes one, Shift+click (or Shift+arrows) selects a range, Ctrl+A selects all |
| File operations | right-click a file (or the selection) for Duplicate, Copy, Paste and Delete; Ctrl+C / Ctrl+V / Delete work too. Copy and Paste use the Windows clipboard, so files go to and from Explorer; Delete asks first and moves to the Recycle Bin |
| Video playback | click the left third of the video to jump back 5 s, the right third to jump forward 5 s, the middle to play / pause; click the thin strip at the far left or right edge to jump 30 s; scroll over the video (or the small volume slider) to change the volume; the speaker icon mutes; the **1:1** button at the far right shows a small video at its original size (click again to fit the window); videos larger than the window are always fitted |
| Video right-click menu | **Audio**: stereo, left channel only or right channel only (the chosen channel plays on both speakers, e.g. for karaoke or dual-language videos); **Subtitles**: off, or a subtitle track from inside the video or from a `.srt` / `.vtt` file with the same name beside it (`movie.srt`, `movie.en.srt`, `movie.zh.vtt`); English tracks are listed first and shown by default, then Chinese, then the rest; both choices carry over to the next video |
| Video seek preview | hover the video progress bar: a frame preview and its time (one frame every 30 s, at most 200 per video; a tenth of the length for videos under 5 minutes) |
| Image zoom / pan | wheel (anchored at the cursor) / left drag |
| Copy a file's path | click the Path value in the details pane (shown under the tree in the full view) |

## Thumbnail cache

Thumbnails live in the same SQLite database as the Python app's —
`%USERPROFILE%\.gemini\antigravity-ide\thumbnails.db`, or `<exe dir>\cache\thumbnails.db` when a
`portable.txt` file sits next to the executable — with the same schema and keys
(`MD5(absolute path)`, validated by mtime and size), so both apps can share it. SQLite comes from
Windows' own `winsqlite3.dll`.

## Settings and portable mode

The app remembers the model color, the browser's root and the last folder shown (reopened
at startup when no `PATH` is given), the "Show" file types, the Large Icons / Small Icons / Details view, the sort order,
the window size, the sidebar width and the tree / preview split. They are saved to `settings.json` next to the
thumbnail cache, so with `portable.txt` beside the exe both live in `<exe dir>\cache\`
and the whole app can run from a USB stick.

## Workspace layout

| Crate | Role |
|---|---|
| `stlv-core` | `ModelData`, the STL/3MF/OBJ/G-code parsers, vertex dedup and VTK-equivalent split normals (`vtkPolyDataNormals`), file kinds, formatting, palette. No GUI dependencies. |
| `stlv-render` | wgpu renderer reproducing the VTK look (lights, material, gradient, grid, 8× MSAA): the interactive `Viewport3D` egui widget and a thread-safe off-screen `ThumbnailRenderer`. |
| `stlv-thumbs` | The thumbnail cache and `ThumbnailService`, which parses, renders and decodes thumbnails on background threads for the folder grid and the pre-cache. |
| `stlv-media` | `ImageViewer` (tiled mipmapped rasters, streamed GIFs, re-rasterized SVG) and `VideoPlayer` (WebM, MP4 and more through Media Foundation's `IMFMediaEngine`). |
| `stl-viewer` | The app (`STLViewer.exe`): layout, theme, file tree, details panel, grid, dialogs, flows. |

Threading: parsing and mesh preparation run on worker threads and stale results are discarded by
generation number; the UI thread only uploads GPU buffers. Thumbnails render on one dedicated GPU
thread fed by a bounded parser pool. Video decoding runs on its own COM/Media Foundation thread.

Each library crate has examples used during development, e.g.
`cargo run -p stlv-render --example view_model -- model.stl`,
`cargo run -p stlv-core --example dump_model -- model.3mf` (JSON summary of a parse).

## Differences from the Python app

Deliberate fixes and changes; everything else aims to match the original.

- **3MF transforms** are applied as row vectors, as the 3MF specification defines. The Python
  code applied the transpose, so rotated build items and components came out rotated the wrong way
  (in `models/@.3mf` some parts sank below the plate).
- **3MF units** are converted to millimetres (`unit="inch"` etc.), and the root model part is
  located through `_rels/.rels` before falling back to `3D/3dmodel.model`.
- **Malformed input never crashes or hangs**: OBJ faces and 3MF triangles with out-of-range indices
  are dropped, unparsable 3MF numbers read as 0, a trailing partial ASCII STL triangle is ignored,
  and hostile files (zip bombs, deep nesting, component cycles) are rejected or bounded.
- A binary STL whose header happens to start with `solid … facet` is recognised by its exact size.
- G-code accepts `G00`/`G01` as well as `G0`/`G1`.
- **Layout**: a light, image-browser style window (FastStone Image Viewer) instead of the dark
  sidebar: the tree lists folders only, files are browsed as thumbnails (subfolders as folder
  cards), a click previews a file under the tree and a double-click opens it full size. The
  "Show Images & Media" checkbox became the "Show" dropdown.
- **More formats**: WebP, HEIC / HEIF and AVIF images (HEIC and AVIF decode through Windows:
  they need the free "HEIF Image Extensions" / "AV1 Video Extension" from the Microsoft Store),
  DICOM, NIfTI and VTI medical images, and MP4, MOV, M4V, WMV, AVI and MKV videos (whatever Media
  Foundation can play) besides WebM.
- **Prev / Next** step through the thumbnails in their current sort order.
- Image zoom is anchored at the mouse cursor; SVGs are re-rendered so they stay sharp at any zoom.
- The ground grid is centred under the model (the original centred it on the world origin, so
  models placed away from 0,0 sat off the grid).
- The video button returns to "Play" at the end of the media.
- Thumbnails render on a background GPU thread instead of the UI thread, several times faster.
- The folder grid renders previews for meshes up to 100 MB (the original skipped anything over
  10 MB); files over 10 MB render after the smaller ones so they never hold up the folder.
- Opening a model saves its thumbnail to the cache if it has none, so files the grid skips
  (over 100 MB) get a preview once they have been opened.
- The Error and Color dialogs are in-app dialogs rather than native Qt dialogs.

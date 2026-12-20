//! The main window, laid out like an image browser (FastStone Image Viewer): a toolbar with
//! the folder path, file-type filter, sort order and icon size; the folder tree above a live
//! preview on the left; the thumbnail grid on the right, which a double-click swaps for the
//! full viewer; a segmented status bar.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    Color32, Event, Id, Margin, Rect, Sense, Stroke, TextEdit, Ui, UiBuilder, Vec2,
    ViewportCommand, pos2, vec2,
};
use stlv_core::format::format_file_size;
use stlv_core::{FileFilter, FileKind};
use stlv_media::{ImageViewer, VideoPlayer};
use stlv_render::{ShadingMode, ThumbnailRenderer, ViewPreset, Viewport3D};
use stlv_thumbs::{ThumbEvent, ThumbnailCache, ThumbnailService};

use crate::cli::Args;
use crate::dialogs::{self, ColorDialogResult};
use crate::grid::{GridAction, GridView, SortOrder, ThumbGrid};
use crate::loader::{LoadOutcome, ModelLoader};
use crate::metadata::{Field, Metadata};
use crate::script;
use crate::settings::{Persist, Settings};
use crate::tree::{FileTree, TreeAction};
use crate::widgets::{self, ButtonStyle};
use crate::{fonts, overlay, text, theme};

mod harness;

use harness::HarnessState;

const STATUS_H: f32 = 24.0;
const TOOLBAR_H: f32 = 40.0;
const DECK_H: f32 = 48.0;
const SPLITTER_W: f32 = 5.0;
/// Sidebar and right panel widths at first start.
const DEFAULT_SPLIT: [f32; 2] = [320.0, 960.0];
/// Share of the sidebar's height the folder tree gets at first start.
const DEFAULT_TREE_SHARE: f32 = 0.45;
/// The sidebar's minimum width without long metadata values.
const MIN_SIDEBAR_W: f32 = 200.0;
const MIN_TREE_H: f32 = 80.0;
const MIN_PREVIEW_H: f32 = 120.0;
const MIN_WINDOW_H: f32 = 480.0;
/// Title strip above the preview / details pane ("Preview" in FastStone).
const PANE_TITLE_H: f32 = 22.0;
/// The one-line file summary under the preview.
const INFO_H: f32 = 22.0;
const PAD: f32 = 8.0;
const DECK_SPACING: f32 = 12.0;
/// Gap between a toolbar label and its dropdown.
const LABEL_GAP: f32 = 6.0;
const PATH_EDIT_ID: &str = "path_edit";
const SEARCH_EDIT_ID: &str = "search_edit";
/// Pause after typing before the search starts (seconds).
const SEARCH_DELAY: f64 = 0.35;
/// Search box width, and the least it shrinks to in a narrow window.
const SEARCH_W: f32 = 230.0;
const SEARCH_MIN_W: f32 = 130.0;
/// How long the thumbnail pipeline must be quiet before a screenshot counts as settled.
const QUIET_PERIOD: Duration = Duration::from_millis(300);
/// Screenshots (and `idle` script steps) wait at most this long for the UI to settle.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(30);

/// What the viewer holds (shown in the preview pane, or full size in the right pane).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Empty,
    Viewport,
    Image,
    Video,
    /// Text, Word, spreadsheet or PDF (read-only).
    Document,
}

/// Folder-grid bookkeeping for the status bar; `generation` changes whenever the folder job
/// is replaced or stopped so late messages are ignored.
#[derive(Default)]
struct FolderJob {
    generation: u64,
    file_count: usize,
    folder_count: usize,
    total_bytes: u64,
    loaded_status_pending: bool,
}

/// CLI debug options applied after the first successful model load.
#[derive(Default)]
struct AfterLoad {
    shading: Option<ShadingMode>,
    preset: Option<ViewPreset>,
    auto_rotate: bool,
}

pub struct StlViewerApp {
    viewport: Viewport3D,
    /// 3D rendering of medical volumes in the full view.
    volume: crate::volume_page::VolumePage,
    image_viewer: ImageViewer,
    docs: crate::doc_view::DocView,
    video: VideoPlayer,
    service: ThumbnailService,
    loader: ModelLoader,
    tree: FileTree,
    grid: ThumbGrid,
    meta: Metadata,
    page: Page,
    /// The right pane shows the viewer instead of the thumbnail grid.
    full_view: bool,
    /// The file in the viewer.
    current: Option<PathBuf>,
    status: String,
    path_text: String,
    path_dirty: bool,
    filter: FileFilter,
    loading: Option<String>,
    error: Option<String>,
    color_dialog: Option<(Color32, Color32)>,
    /// Files waiting for the user to confirm "Move to the Recycle Bin".
    confirm_delete: Option<Vec<PathBuf>>,
    fileops: crate::fileops::FileOps,
    /// Sizer widths of the sidebar and the right panel: the space is shared in this ratio
    /// within each side's minimum (initialised on the first frame).
    split: Option<[f32; 2]>,
    /// Share of the sidebar's height taken by the folder tree.
    tree_share: f32,
    /// Minimum window width last sent to the OS.
    min_window_w: f32,
    /// Move the path edit's cursor to the end after its text was set programmatically.
    path_cursor_to_end: bool,
    /// Input time the path edit's caret blink restarts from (typing keeps it visible).
    caret_epoch: f64,
    folder: FolderJob,
    /// Folder shown in the grid (the last one opened).
    grid_folder: Option<PathBuf>,
    /// Text of the search box.
    search_text: String,
    /// When (input time) the typed text is searched for.
    search_due: Option<f64>,
    search_job: Option<crate::search::Job>,
    /// The grid shows search results for this query (in [`Self::grid_folder`] and below).
    search_shown: Option<String>,
    last_thumb_event: Instant,
    after_load: AfterLoad,
    /// Camera view shown in the "View:" dropdown (the last one applied).
    view: ViewPreset,
    /// Cross-section handles over the 3D view.
    zslider: crate::zslider::ZSlider,
    harness: HarnessState,
    started: Instant,
    persist: Persist,
    ctx: egui::Context,
}

impl StlViewerApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        args: Args,
        saved: Settings,
        settings_path: Option<PathBuf>,
    ) -> Result<Self, String> {
        let ctx = cc.egui_ctx.clone();
        fonts::install(&ctx);
        theme::apply(&ctx);
        let render_state = cc
            .wgpu_render_state
            .as_ref()
            .ok_or("The wgpu renderer is not available on this system.")?;
        // wgpu's default handler panics on any error. A surface reconfigure can time out
        // waiting for the GPU while thumbnails render (window resized mid-render); egui
        // reconfigures again on the next frame, so log instead of crashing.
        render_state
            .device
            .on_uncaptured_error(Arc::new(|e| log::error!("wgpu: {e}")));

        let viewport = Viewport3D::new(render_state);
        let volume = crate::volume_page::VolumePage::new(render_state);
        let renderer = Arc::new(ThumbnailRenderer::new(
            render_state.device.clone(),
            render_state.queue.clone(),
        ));
        let cache = Arc::new(open_cache(args.cache_db.as_deref())?);
        let wake_ctx = ctx.clone();
        let saver = crate::loader::ThumbSaver {
            renderer: Arc::clone(&renderer),
            cache: Arc::clone(&cache),
        };
        let service = ThumbnailService::new(Arc::clone(&cache), Some(renderer), move || {
            wake_ctx.request_repaint()
        });
        let reload_ctx = ctx.clone();
        let reload = ThumbnailService::new(cache, None, move || reload_ctx.request_repaint());
        let loader_ctx = ctx.clone();
        let loader = ModelLoader::new(move || loader_ctx.request_repaint()).with_thumbnails(saver);

        let (mut root, initial_file) = startup_target(args.path.as_deref());
        // A folder (or a file's folder) given on the command line opens in the grid, with
        // the tree rooted one level up so that folder shows selected in it.
        let start_folder = args.path.is_some().then(|| root.clone());
        if let Some(parent) = start_folder.as_deref().and_then(Path::parent) {
            root = parent.to_path_buf();
        }
        // Without a [PATH] argument, start where the user left off.
        let resume = args.path.is_none() && args.select.is_none();
        if resume && let Some(saved_root) = Settings::existing_dir(&saved.tree_root) {
            root = saved_root;
        }
        let mut filter = args
            .filter
            .or_else(|| saved.filter.as_deref().and_then(FileFilter::from_key))
            .unwrap_or_default();
        // A file given on the command line is always listed.
        if let Some(f) = &initial_file
            && !filter.accepts(f)
        {
            filter = FileFilter::All;
        }
        let mut script = VecDeque::new();
        if let Some(s) = &args.script {
            script = script::parse(s)?.into();
        }

        let mut tree = FileTree::new(root.clone(), true);
        tree.set_folders_only(true);
        let mut app = Self {
            viewport,
            volume,
            image_viewer: ImageViewer::new(),
            docs: crate::doc_view::DocView::new(&ctx),
            video: VideoPlayer::new(),
            service,
            loader,
            path_text: display_path(&root),
            tree,
            grid: ThumbGrid::new(&ctx, reload),
            meta: Metadata::default(),
            page: Page::Empty,
            full_view: false,
            current: None,
            status: text::READY.into(),
            path_dirty: false,
            filter,
            loading: None,
            error: None,
            color_dialog: None,
            confirm_delete: None,
            fileops: Default::default(),
            split: None,
            tree_share: saved
                .tree_share
                .filter(|s| (0.1..=0.9).contains(s))
                .unwrap_or(DEFAULT_TREE_SHARE),
            min_window_w: 0.0,
            path_cursor_to_end: true,
            caret_epoch: 0.0,
            folder: FolderJob::default(),
            grid_folder: None,
            search_text: String::new(),
            search_due: None,
            search_job: None,
            search_shown: None,
            last_thumb_event: Instant::now(),
            view: ViewPreset::Isometric,
            zslider: Default::default(),
            after_load: AfterLoad {
                shading: args.shading,
                preset: args.preset,
                auto_rotate: args.auto_rotate,
            },
            harness: HarnessState {
                screenshot: args.screenshot.clone(),
                delay: Duration::from_millis(args.screenshot_delay_ms),
                script_active: !script.is_empty(),
                script,
                ..Default::default()
            },
            started: Instant::now(),
            persist: Persist::new(settings_path, saved.clone()),
            ctx,
        };
        if let Some([r, g, b]) = saved.model_color {
            app.viewport
                .set_color([r, g, b].map(|v| f32::from(v) / 255.0));
        }
        app.grid.set_view(
            saved
                .view
                .as_deref()
                .and_then(GridView::from_key)
                .unwrap_or(if saved.large_icons {
                    GridView::Large
                } else {
                    GridView::Small
                }),
        );
        if let Some(order) = saved.sort.as_deref().and_then(SortOrder::from_key) {
            app.grid.set_sort(order);
        }
        app.split = saved.split;
        let watch_ctx = app.ctx.clone();
        app.tree.watch(crate::watch::POLL_INTERVAL, move || {
            watch_ctx.request_repaint()
        });
        app.service.precache_dir(&root);
        if let Some(file) = initial_file {
            app.select_path(&file);
        } else if args.select.is_none() {
            let folder = start_folder
                .or_else(|| Settings::existing_dir(&saved.last_folder).filter(|_| resume))
                .unwrap_or_else(|| root.clone());
            app.select_path(&folder);
        }
        if let Some(sel) = &args.select {
            app.select_path(&absolute(sel));
        }
        app.grid.request_focus();
        if args.color_picker {
            app.open_color_dialog();
        }
        Ok(app)
    }

    // -----------------------------------------------------------------------------------------
    // Flows

    /// Tree input: a changed selection (the tree has already selected the row) or a
    /// folder expanded / collapsed.
    fn on_tree_action(&mut self, action: TreeAction) {
        match action {
            TreeAction::Select(path) => self.on_selected(path),
            TreeAction::Toggle(path) => {
                if self.tree.is_expanded(&path) {
                    self.tree.collapse(&path);
                } else {
                    self.tree.expand(&path);
                    self.open_folder(&path);
                }
            }
        }
    }

    /// Show `path`: a folder opens in the grid; a file opens its folder and is selected
    /// and previewed there.
    fn select_path(&mut self, path: &Path) {
        if path.is_dir() || path.parent().is_none() {
            self.tree.select_and_reveal(path);
            let resolved = self
                .tree
                .selected()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| path.to_path_buf());
            self.on_selected(resolved);
            return;
        }
        if let Some(folder) = path.parent() {
            let shown = self
                .grid_folder
                .as_deref()
                .is_some_and(|g| crate::tree::same_path(g, folder));
            if !shown {
                self.select_path(folder);
            }
        }
        if self.grid.select(path) {
            self.preview_file(path.to_path_buf());
        }
    }

    fn on_selected(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.open_folder(&path);
        } else {
            self.select_path(&path);
        }
    }

    fn stop_folder_job(&mut self) {
        self.service.cancel_folder();
        self.grid.cancel_reload();
        self.grid.progress = None;
        self.grid.generating = false;
        self.folder.generation += 1;
        self.folder.loaded_status_pending = false;
    }

    fn cleanup_media(&mut self) {
        self.image_viewer.clear();
        self.docs.clear();
        self.video.stop();
    }

    fn cancel_model_load(&mut self) {
        self.loader.cancel();
        self.loading = None;
    }

    /// Empty the viewer (another folder is shown, or the file is filtered out).
    fn clear_viewer(&mut self) {
        self.cancel_model_load();
        self.cleanup_media();
        self.viewport.clear_model();
        self.page = Page::Empty;
        self.full_view = false;
        self.current = None;
        self.meta = Metadata::default();
    }

    fn open_folder(&mut self, folder: &Path) {
        self.reset_search();
        self.clear_viewer();
        self.service.cancel_precache();
        self.grid_folder = Some(folder.to_path_buf());
        let listing = match crate::grid::list_folder(folder, self.filter) {
            Ok(l) => l,
            Err(e) => {
                self.status = text::dir_error(&e);
                return;
            }
        };
        let total: u64 = listing.iter().map(|f| f.size).sum();
        let folders = listing.iter().filter(|f| f.is_dir).count();
        self.stop_folder_job();
        let files = self.grid.set_files(listing);
        let count = files.len();
        self.service.start_folder(files);
        self.grid.generating = true;
        self.meta.set_folder(folder, count, total);
        self.set_path_text(display_path(folder));
        self.status = text::folder(&text::basename(folder), count, total);
        self.folder.file_count = count;
        self.folder.folder_count = folders;
        self.folder.total_bytes = total;
        self.folder.loaded_status_pending = true;
    }

    /// List the grid's folder again after a file operation, keeping the shown file.
    fn refresh_folder(&mut self) {
        let Some(folder) = self.grid_folder.clone() else {
            return;
        };
        if let Some(q) = self.search_shown.clone() {
            // Search again so the results reflect the change.
            self.start_search(&q);
            return;
        }
        let current = self.current.clone();
        let full = self.full_view;
        self.open_folder(&folder);
        if let Some(c) = current.filter(|c| c.exists())
            && self.grid.select(&c)
        {
            self.preview_file(c);
            self.full_view = full && self.page != Page::Empty;
        }
    }

    /// Load a file into the viewer (the preview pane, or the full view when open).
    fn preview_file(&mut self, path: PathBuf) {
        let kind = FileKind::from_path(&path);
        if !kind.is_mesh() && !kind.is_media() && !kind.is_document() {
            return;
        }
        if self
            .current
            .as_deref()
            .is_some_and(|c| crate::tree::same_path(c, &path))
        {
            return;
        }
        self.loader.cancel();
        self.cleanup_media();
        self.current = Some(path.clone());
        if kind.is_media() || kind.is_document() {
            self.loading = None;
            self.viewport.clear_model();
            self.load_media(&path, kind);
            return;
        }
        self.page = Page::Viewport;
        let name = text::basename(&path);
        let size = std::fs::metadata(&path).ok().map(|m| m.len());
        self.status = text::reading_model(&name, size);
        self.meta.set_loading();
        self.loading = Some(text::parsing(&name));
        self.loader.load(path);
    }

    fn on_model_loaded(&mut self, out: LoadOutcome) {
        self.loading = None;
        let prepared = match out.result {
            Ok(p) => p,
            Err(e) => {
                self.status = text::MODEL_LOAD_FAILED.into();
                self.error = Some(text::load_error(&e));
                return;
            }
        };
        let model = Arc::clone(&prepared.model);
        self.viewport.set_model(prepared);
        self.view = ViewPreset::Isometric;
        self.zslider.reset();
        self.viewport.set_shading(ShadingMode::Smooth);
        self.viewport.set_auto_rotate(false);
        let size = std::fs::metadata(&out.path).ok().map(|m| m.len());
        self.meta.set_model(&model, &out.path, size);
        self.status = text::loaded(&model);

        let after = std::mem::take(&mut self.after_load);
        if let Some(s) = after.shading {
            self.viewport.set_shading(s);
        }
        if let Some(p) = after.preset {
            self.set_view(p);
        }
        if after.auto_rotate {
            self.viewport.set_auto_rotate(true);
        }
    }

    fn load_media(&mut self, path: &Path, kind: FileKind) {
        let name = text::basename(path);
        self.status = text::reading_media(&name);
        self.meta.set_loading();
        let size = std::fs::metadata(path)
            .map(|m| format_file_size(m.len()))
            .unwrap_or_else(|_| "-".into());
        self.meta.set_media_file(path, &size);
        match kind {
            FileKind::Image => {
                self.page = Page::Image;
                match self.image_viewer.load(path) {
                    Ok(info) => {
                        self.meta.set_image(path, info.width, info.height, &size);
                        let ext = text::ext_upper(path);
                        self.status = text::image(&name, &ext, info.width, info.height, &size);
                    }
                    Err(e) => {
                        log::warn!("image {}: {e}", path.display());
                        self.status = text::IMAGE_LOAD_FAILED.into();
                    }
                }
            }
            FileKind::Gif => {
                self.page = Page::Image;
                let dims = match self.image_viewer.load(path) {
                    Ok(info) => Some((info.width, info.height)),
                    Err(e) => {
                        log::warn!("gif {}: {e}", path.display());
                        None
                    }
                };
                self.meta.set_gif(path, dims, &size);
                self.status = text::gif(&name, dims, &size);
            }
            FileKind::Svg => {
                self.page = Page::Image;
                let (w, h) = match self.image_viewer.load(path) {
                    Ok(info) => (info.width, info.height),
                    Err(e) => {
                        log::warn!("svg {}: {e}", path.display());
                        (0, 0)
                    }
                };
                self.meta.set_svg(path, w, h, &size);
                self.status = text::svg(&name, w, h, &size);
            }
            k if k.is_document() => {
                self.page = Page::Document;
                self.meta
                    .set_document(path, crate::card_info::kind_label(k), &size, "\u{2026}");
                self.docs.load(path);
            }
            FileKind::Video => {
                self.page = Page::Video;
                self.meta.set_video(path, &size);
                self.status = match self.video.open(path) {
                    Ok(()) => text::video(&name, &text::ext_upper(path), &size),
                    Err(e) => text::video_failed(&e),
                };
            }
            _ => {}
        }
    }

    fn on_grid_action(&mut self, action: GridAction) {
        match action {
            // Folder cards: double-click (Enter) goes into the folder.
            GridAction::Open(path) if path.is_dir() => self.select_path(&path),
            GridAction::Select(path) if path.is_dir() => {
                self.cancel_model_load();
                self.cleanup_media();
                self.viewport.clear_model();
                self.page = Page::Empty;
                self.current = None;
                self.meta = Metadata::default();
                self.status = format!("Folder: {}", text::basename(&path));
            }
            GridAction::Sort(order) => self.set_sort(order),
            GridAction::Copy(paths) => {
                self.status = match crate::fileops::copy_to_clipboard(&paths) {
                    Ok(()) => format!(
                        "Copied {} to the clipboard",
                        crate::fileops::items(paths.len())
                    ),
                    Err(e) => format!("Copy failed: {e}"),
                };
            }
            GridAction::Paste => {
                if let Some(folder) = self.grid_folder.clone()
                    && !self.fileops.is_busy()
                {
                    self.fileops.paste(&self.ctx, folder);
                }
            }
            GridAction::Duplicate(paths) => {
                if !self.fileops.is_busy() {
                    self.fileops.duplicate(&self.ctx, paths);
                }
            }
            GridAction::Delete(paths) => {
                if !paths.is_empty() && !self.fileops.is_busy() {
                    self.confirm_delete = Some(paths);
                }
            }
            GridAction::Select(path) => self.preview_file(path),
            GridAction::Open(path) => {
                self.preview_file(path);
                if self.page != Page::Empty {
                    self.full_view = true;
                    // Arrow keys step through the files while the viewer is open.
                    self.ctx.memory_mut(|m| {
                        if let Some(id) = m.focused() {
                            m.surrender_focus(id);
                        }
                    });
                }
            }
        }
    }

    /// "Back": from the full view to the folder's thumbnails (the file stays selected).
    fn back_to_grid(&mut self) {
        if self.full_view {
            self.full_view = false;
            if let Some(c) = self.current.clone() {
                self.grid.select(&c);
            }
            self.grid.request_focus();
        }
    }

    fn set_filter(&mut self, filter: FileFilter) {
        if filter == self.filter {
            return;
        }
        self.filter = filter;
        if let Some(q) = self.search_shown.clone() {
            self.start_search(&q);
            return;
        }
        let current = self.current.clone();
        if let Some(folder) = self.grid_folder.clone() {
            self.open_folder(&folder);
            // Keep showing the file when the new filter still lists it.
            if let Some(c) = current.filter(|c| filter.accepts(c)) {
                self.select_path(&c);
            }
        }
        self.status = text::showing(filter.label());
    }

    fn set_sort(&mut self, order: SortOrder) {
        let paths = self.grid.set_sort(order);
        // Re-sorted while thumbnails are still being made: make them in the new order
        // (cached ones come straight back).
        if self.service.is_busy() {
            self.service.start_folder(paths);
            self.grid.generating = true;
        }
    }

    fn set_root(&mut self, root: PathBuf, status: String) {
        self.tree.set_root(root.clone());
        self.set_path_text(display_path(&root));
        self.status = status;
        self.service.precache_dir(&root);
        self.open_folder(&root);
        self.status = text::navigated(&display_path(&root));
    }

    fn set_path_text(&mut self, text: String) {
        self.path_text = text;
        self.path_dirty = false;
        self.path_cursor_to_end = true;
    }

    /// Path edit: Enter, or focus loss after an edit. Returns whether the path was a folder.
    fn navigate_typed(&mut self) -> bool {
        let norm = text::normpath(self.path_text.trim());
        // A bare drive ("c:") is its root; `absolute` would resolve it to the drive's
        // current directory instead.
        if let Some(root) = drive_root(&norm).filter(|r| r.is_dir()) {
            self.set_root(root, text::navigated(&norm));
            self.set_path_text(norm);
            return true;
        }
        let path = PathBuf::from(&norm);
        if path.is_dir() {
            let root = absolute(&path);
            let shown = display_path(&root);
            self.set_root(root, text::navigated(&shown));
            true
        } else {
            self.status = text::invalid_path(&norm);
            let shown = self
                .grid_folder
                .as_deref()
                .unwrap_or_else(|| self.tree.root());
            self.set_path_text(display_path(shown));
            false
        }
    }

    /// "↑": the parent of the folder shown in the grid (it becomes the tree's root when it
    /// is above it).
    fn navigate_up(&mut self) {
        let from = self
            .grid_folder
            .clone()
            .unwrap_or_else(|| self.tree.root().to_path_buf());
        let current = PathBuf::from(display_path(&from));
        let Some(parent) = current
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && *p != current)
            .map(Path::to_path_buf)
        else {
            return;
        };
        let inside_root = parent
            .ancestors()
            .any(|a| crate::tree::same_path(a, self.tree.root()));
        if inside_root {
            self.select_path(&parent);
        } else {
            let shown = display_path(&parent);
            self.set_root(parent, text::navigated(&shown));
        }
    }

    fn browse(&mut self, frame: &eframe::Frame) {
        let dialog = rfd::FileDialog::new()
            .set_title(text::BROWSE_DIALOG_TITLE)
            .set_directory(self.tree.root())
            .set_parent(frame);
        if let Some(dir) = dialog.pick_folder() {
            let shown = display_path(&dir);
            self.set_root(dir, text::browsing(&shown));
        }
    }

    /// Prev / Next: the neighbouring card in the grid's order.
    fn step_file(&mut self, step: isize) {
        let Some(current) = self.current.clone() else {
            return;
        };
        if let Some(target) = self.grid.step(&current, step) {
            self.grid.select(&target);
            self.preview_file(target);
        }
    }

    fn set_view(&mut self, view: ViewPreset) {
        self.view = view;
        self.viewport.set_view_preset(view);
    }

    fn open_color_dialog(&mut self) {
        let [r, g, b] = self
            .viewport
            .color()
            .map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8);
        let c = Color32::from_rgb(r, g, b);
        self.color_dialog = Some((c, c));
    }

    fn apply_color(&mut self, c: Color32) {
        let [r, g, b, _] = c.to_array();
        self.viewport.set_color([r, g, b].map(|v| v as f32 / 255.0));
    }

    fn copy_path(&mut self, path: String) {
        self.ctx.copy_text(path.clone());
        self.status = text::path_copied(&path);
    }

    // -----------------------------------------------------------------------------------------
    // Background results

    fn pump(&mut self) {
        if let Some(out) = self.loader.poll() {
            self.on_model_loaded(out);
        }
        self.sync_volume();
        self.pump_search();
        match self.docs.poll() {
            Some(crate::doc_view::DocLoaded::Ok { status, contents }) => {
                self.status = status;
                if let Some(c) = self.current.clone() {
                    let kind = crate::card_info::kind_label(FileKind::from_path(&c));
                    let size = std::fs::metadata(&c)
                        .map(|m| format_file_size(m.len()))
                        .unwrap_or_else(|_| "-".into());
                    self.meta.set_document(&c, kind, &size, &contents);
                }
            }
            Some(crate::doc_view::DocLoaded::Err(e)) => {
                self.status = format!("Cannot open the document: {e}")
            }
            None => {}
        }
        if let Some(done) = self.fileops.poll() {
            self.status = done.message.clone();
            if done.folder.is_some() && done.folder == self.grid_folder {
                self.refresh_folder();
                self.status = done.message;
            }
        }
        if std::mem::take(&mut self.folder.loaded_status_pending) && self.current.is_none() {
            self.status = text::folder_loaded(self.folder.file_count);
        }
        let ppp = self.ctx.pixels_per_point();
        self.grid.pump(ppp);
        let quiet = self.current.is_some();
        for event in self.service.poll() {
            self.last_thumb_event = Instant::now();
            match event {
                ThumbEvent::Queued { total } => {
                    self.grid.generating = total > 0;
                    if total > 0 {
                        if !quiet {
                            self.status = text::generating(total);
                        }
                        self.grid.progress = Some((0, total));
                    }
                }
                ThumbEvent::Ready { path, image } => self.grid.on_ready(path, image, ppp),
                ThumbEvent::Progress {
                    done,
                    total,
                    current,
                } => {
                    self.grid.progress = Some((done, total));
                    if !quiet {
                        self.status = text::rendering(done + 1, total, &current);
                    }
                }
                ThumbEvent::Finished { total } => {
                    self.grid.progress = None;
                    self.grid.generating = false;
                    if total > 0 && !quiet {
                        self.status = match &self.search_shown {
                            Some(q) => format!(
                                "All {total} thumbnails ready  \u{2014}  {} search results for \u{201C}{q}\u{201D}",
                                self.grid.len()
                            ),
                            None => text::all_ready(total, self.grid.len()),
                        };
                    }
                }
            }
        }
    }

    /// The viewer shows the current medical scan as a volume (2D slices or 3D).
    fn shows_volume(&self) -> bool {
        self.wants_volume() && !self.volume.failed()
    }

    fn wants_volume(&self) -> bool {
        self.page == Page::Image
            && self
                .current
                .as_deref()
                .is_some_and(|c| self.volume.wants(c))
    }

    /// Load the current scan's volume while it is shown; report finished loads.
    fn sync_volume(&mut self) {
        if self.wants_volume()
            && let Some(c) = self.current.clone()
        {
            self.volume.request(&c, &self.ctx);
        } else if !self
            .current
            .as_deref()
            .is_some_and(stlv_media::is_volume_format)
        {
            // Free the GPU copy once no scan is selected.
            self.volume.clear();
        }
        match self.volume.poll() {
            Some(crate::volume_page::Loaded::Ok(status)) => self.status = status,
            Some(crate::volume_page::Loaded::Err(e)) => {
                self.status = format!("Volume view not available: {e}");
            }
            None => {}
        }
    }

    fn settled(&self) -> bool {
        !self.volume.is_loading()
            && !self.docs.is_loading()
            && self.search_job.is_none()
            && self.search_due.is_none()
            && !self.loader.is_loading()
            && !self.service.is_busy()
            && self.grid.progress.is_none()
            && !self.grid.is_busy()
            && !self.folder.loaded_status_pending
            && self.last_thumb_event.elapsed() >= QUIET_PERIOD
    }

    // -----------------------------------------------------------------------------------------
    // Layout

    /// The sidebar's minimum width, which grows with metadata values that cannot wrap
    /// (e.g. the elided path) while the details are shown.
    fn sidebar_min_width(&self, ui: &Ui) -> f32 {
        if !self.full_view {
            return MIN_SIDEBAR_W;
        }
        (self.meta.min_width(ui) + 2.0 * PAD)
            .ceil()
            .max(MIN_SIDEBAR_W)
    }

    /// Never let the window be narrower than the layout's minimum, and grow it when the
    /// minimum increases; `window` is the current inner size. On the first frame the window
    /// grows to `preferred` instead when that is wider, so it does not open at exactly the
    /// minimum, where the splitter has no room to move.
    fn enforce_min_window_width(&mut self, width: f32, preferred: f32, window: Vec2) {
        let width = width.ceil();
        if width == self.min_window_w {
            return;
        }
        let first = self.min_window_w == 0.0;
        self.min_window_w = width;
        self.ctx
            .send_viewport_cmd(ViewportCommand::MinInnerSize(vec2(width, MIN_WINDOW_H)));
        // The OS only applies the minimum to user resizes, so grow the window explicitly.
        let target = if first {
            width.max(preferred.ceil())
        } else {
            width
        };
        if window.x + 0.5 < target {
            self.ctx
                .send_viewport_cmd(ViewportCommand::InnerSize(vec2(target, window.y)));
        }
    }

    /// Path, ↑, Browse… on the left; Show / Sort dropdowns and the icon size on the right.
    fn toolbar_ui(&mut self, ui: &mut Ui, rect: Rect, frame: &eframe::Frame) {
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, theme::SIDEBAR_BG);
        painter.hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0, theme::BORDER),
        );
        let cy = rect.center().y;
        let style = ButtonStyle::normal();
        let font = fonts::regular(12.0);
        let at =
            |x: f32, size: Vec2| Rect::from_min_size(pos2(x, (cy - size.y / 2.0).round()), size);

        // Right side, laid out from the right edge.
        let mut right = rect.right() - PAD;
        let bh = widgets::button_size(ui, "Ag", &style).y;
        let view_items: Vec<&str> = GridView::ALL.iter().map(|v| v.label()).collect();
        let view_size = widgets::combo_size(ui, &view_items);
        let icons_rect = at(right - view_size.x, view_size);
        right = icons_rect.left() - DECK_SPACING;
        let sort_items = ThumbGrid::sort_items();
        let sort_size = widgets::combo_size(ui, &sort_items);
        let sort_rect = at(right - sort_size.x, sort_size);
        let sort_label = widgets::layout_text(ui, "Sort:", font.clone(), theme::TEXT);
        right = sort_rect.left() - LABEL_GAP - sort_label.size().x;
        let sort_label_pos = pos2(right, cy - sort_label.size().y / 2.0);
        right -= DECK_SPACING;
        let filter_items: Vec<&str> = FileFilter::ALL.iter().map(|f| f.label()).collect();
        let filter_size = widgets::combo_size(ui, &filter_items);
        let filter_rect = at(right - filter_size.x, filter_size);
        let filter_label = widgets::layout_text(ui, "Show:", font.clone(), theme::TEXT);
        right = filter_rect.left() - LABEL_GAP - filter_label.size().x;
        let filter_label_pos = pos2(right, cy - filter_label.size().y / 2.0);
        right -= DECK_SPACING;
        // Search box before the dropdowns; it gives up width before the path edit does.
        let search_w = (right - rect.left() - 330.0).clamp(SEARCH_MIN_W, SEARCH_W);
        let search_rect = Rect::from_min_max(
            pos2(right - search_w, cy - bh / 2.0),
            pos2(right, cy + bh / 2.0),
        );
        right = search_rect.left() - DECK_SPACING;

        // Left side: ↑, Browse…, then the path edit up to the dropdowns.
        let up_style = ButtonStyle::compact(14.0, vec2(4.0, 4.0)).width(30.0);
        let up = widgets::button_size(ui, "\u{2191}", &up_style);
        let up_rect = at(rect.left() + PAD, vec2(up.x, bh));
        let browse_size = widgets::button_size(ui, "Browse...", &style);
        let browse_rect = at(up_rect.right() + 4.0, browse_size);
        let edit_h = bh;
        let edit_rect = Rect::from_min_max(
            pos2(browse_rect.right() + 6.0, cy - edit_h / 2.0),
            pos2(right.max(browse_rect.right() + 60.0), cy + edit_h / 2.0),
        );

        if widgets::button_at(ui, up_rect, Id::new("up_button"), "\u{2191}", &up_style)
            .on_hover_text(text::UP_TOOLTIP)
            .clicked()
        {
            self.navigate_up();
        }
        if widgets::button_at(
            ui,
            browse_rect,
            Id::new("browse_button"),
            "Browse...",
            &style,
        )
        .on_hover_text("Choose the folder tree's root")
        .clicked()
        {
            self.browse(frame);
        }
        self.path_edit(ui, edit_rect);
        self.search_edit(ui, search_rect);

        ui.painter()
            .galley(filter_label_pos.round(), filter_label, theme::TEXT);
        let current = FileFilter::ALL
            .iter()
            .position(|&f| f == self.filter)
            .unwrap_or(0);
        if let Some(i) = widgets::combo_at(
            ui,
            filter_rect,
            Id::new("filter_combo"),
            current,
            &filter_items,
        ) {
            self.set_filter(FileFilter::ALL[i]);
        }
        ui.painter()
            .galley(sort_label_pos.round(), sort_label, theme::TEXT);
        let order = self.grid.sort_order();
        let current = SortOrder::ALL.iter().position(|&o| o == order).unwrap_or(0);
        if let Some(i) =
            widgets::combo_at(ui, sort_rect, Id::new("grid_sort"), current, &sort_items)
        {
            self.set_sort(SortOrder::ALL[i]);
        }
        let view = self.grid.view();
        let current = GridView::ALL.iter().position(|&v| v == view).unwrap_or(0);
        if let Some(i) =
            widgets::combo_at(ui, icons_rect, Id::new("grid_view"), current, &view_items)
        {
            self.grid.set_view(GridView::ALL[i]);
        }
    }

    /// The search box: searches the grid's folder and its subfolders as you type.
    fn search_edit(&mut self, ui: &mut Ui, rect: Rect) {
        let id = Id::new(SEARCH_EDIT_ID);
        let modal_open = self.error.is_some() || self.color_dialog.is_some();
        let focused = !modal_open && ui.memory(|m| m.has_focus(id));
        let border = if focused || self.search_shown.is_some() {
            theme::ACCENT
        } else {
            theme::BUTTON_BORDER
        };
        ui.painter().rect(
            rect,
            egui::CornerRadius::same(2),
            theme::PANEL_BG,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let font = fonts::regular(12.0);
        // Magnifier on the left, a clear button on the right while there is text.
        let icon_w = 20.0;
        ui.painter().text(
            pos2(rect.left() + 11.0, rect.center().y),
            egui::Align2::CENTER_CENTER,
            "\u{1F50D}",
            fonts::regular(11.0),
            theme::TEXT_MUTED,
        );
        let has_text = !self.search_text.is_empty();
        let clear_rect = Rect::from_center_size(
            pos2(rect.right() - 11.0, rect.center().y),
            vec2(18.0, rect.height() - 4.0),
        );
        let inner = Rect::from_min_max(
            pos2(rect.left() + icon_w, rect.top() + 4.0),
            pos2(
                if has_text {
                    clear_rect.left()
                } else {
                    rect.right() - 6.0
                },
                rect.bottom() - 4.0,
            ),
        );
        let edit = TextEdit::singleline(&mut self.search_text)
            .id(id)
            .font(font.clone())
            .text_color(theme::PATH_EDIT_FOCUS_TEXT)
            .frame(egui::Frame::NONE)
            .margin(Margin::ZERO)
            .desired_width(inner.width())
            .vertical_align(egui::Align::Center)
            .hint_text(
                egui::RichText::new("Search folder and subfolders")
                    .color(theme::TEXT_MUTED)
                    .font(font),
            );
        let mut edit_ui = ui.new_child(UiBuilder::new().max_rect(inner).id_salt("search_area"));
        edit_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
        caret_blink(&mut edit_ui, focused, self.caret_epoch);
        let resp = edit_ui.put(inner, edit);
        let now = ui.input(|i| i.time);
        if resp.changed() {
            self.caret_epoch = now;
            self.search_due = Some(now + SEARCH_DELAY);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(SEARCH_DELAY));
        }
        let (enter, esc) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if resp.lost_focus() && enter {
            // Search now, and keep typing.
            self.search_due = Some(now);
            ui.memory_mut(|m| m.request_focus(id));
        }
        if (focused || resp.lost_focus()) && esc {
            self.clear_search();
        }
        if has_text {
            let hit = ui
                .interact(clear_rect, Id::new("search_clear"), Sense::click())
                .on_hover_text("Clear the search");
            let color = if hit.hovered() {
                theme::TEXT_STRONG
            } else {
                theme::TEXT_MUTED
            };
            ui.painter().text(
                clear_rect.center(),
                egui::Align2::CENTER_CENTER,
                "\u{2715}",
                fonts::regular(11.0),
                color,
            );
            if hit.clicked() {
                self.clear_search();
            }
        }
        resp.on_hover_text(
            "Find files by name in this folder and all its subfolders.\n\
             Several words must all appear; * and ? are wildcards (e.g. *.3mf).\n\
             Esc clears the search.",
        );
    }

    /// Empty the search box and, if results were shown, list the folder again.
    fn clear_search(&mut self) {
        self.search_text.clear();
        self.search_due = None;
        self.search_job = None;
        if self.search_shown.is_some()
            && let Some(folder) = self.grid_folder.clone()
        {
            self.open_folder(&folder);
        }
    }

    /// Forget the search (another folder is opened).
    fn reset_search(&mut self) {
        self.search_text.clear();
        self.search_due = None;
        self.search_job = None;
        self.search_shown = None;
        self.grid.search_root = None;
    }

    fn start_search(&mut self, query: &str) {
        let Some(root) = self.grid_folder.clone() else {
            return;
        };
        self.search_job = Some(crate::search::Job::start(
            &root,
            query,
            self.filter,
            &self.ctx,
        ));
        self.status = format!("Searching for \u{201C}{query}\u{201D}\u{2026}");
    }

    /// Starts a due search and shows finished results.
    fn pump_search(&mut self) {
        let now = self.ctx.input(|i| i.time);
        if self.search_due.is_some_and(|t| now >= t) {
            self.search_due = None;
            let q = self.search_text.trim().to_string();
            if q.is_empty() {
                self.clear_search();
            } else {
                self.start_search(&q);
            }
        } else if let Some(t) = self.search_due {
            self.ctx
                .request_repaint_after(std::time::Duration::from_secs_f64((t - now).max(0.01)));
        }
        let Some(job) = &self.search_job else {
            return;
        };
        let mut done = None;
        for msg in job.poll() {
            match msg {
                crate::search::Msg::Progress { folders, found } => {
                    self.status = format!(
                        "Searching for \u{201C}{}\u{201D}\u{2026}  {found} found in {folders} folders",
                        job.query
                    );
                }
                crate::search::Msg::Done(outcome) => done = Some(outcome),
            }
        }
        if let Some(outcome) = done
            && let Some(job) = self.search_job.take()
        {
            self.show_search_results(&job.root, &job.query, outcome);
        }
    }

    fn show_search_results(&mut self, root: &Path, query: &str, out: crate::search::Outcome) {
        let current = self.current.clone();
        let full = self.full_view;
        self.clear_viewer();
        self.service.cancel_precache();
        self.stop_folder_job();
        let total: u64 = out.results.iter().map(|f| f.size).sum();
        self.grid.search_root = Some(root.to_path_buf());
        let files = self.grid.set_files(out.results);
        let count = files.len();
        self.service.start_folder(files);
        self.grid.generating = true;
        self.search_shown = Some(query.to_string());
        self.folder.file_count = count;
        self.folder.folder_count = 0;
        self.folder.total_bytes = total;
        self.status = format!(
            "{count} {} matching \u{201C}{query}\u{201D} in {} and {} subfolders{}",
            if count == 1 { "file" } else { "files" },
            text::basename(root),
            out.folders.saturating_sub(1),
            if out.truncated {
                format!(" (showing the first {})", crate::search::MAX_RESULTS)
            } else {
                String::new()
            }
        );
        // Keep showing the file when it is among the results (e.g. after a file operation).
        if let Some(c) = current
            && self.grid.select(&c)
        {
            self.preview_file(c);
            self.full_view = full && self.page != Page::Empty;
        }
    }

    fn path_edit(&mut self, ui: &mut Ui, rect: Rect) {
        let id = Id::new(PATH_EDIT_ID);
        // A modal dialog deactivates the main window, so the edit is drawn unfocused.
        let modal_open = self.error.is_some() || self.color_dialog.is_some();
        let focused = !modal_open && ui.memory(|m| m.has_focus(id));
        if std::mem::take(&mut self.path_cursor_to_end) {
            // Like QLineEdit::setText: the cursor at the end, scrolled into view.
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            let end = egui::text::CCursor::new(self.path_text.chars().count());
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ui.ctx(), id);
        }
        let border = if focused {
            theme::ACCENT
        } else {
            theme::BUTTON_BORDER
        };
        ui.painter().rect(
            rect,
            egui::CornerRadius::same(2),
            theme::PANEL_BG,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let font = fonts::regular(12.0);
        // Text area inside the 1 px border and `padding: 3px 6px`; the editor is clipped to it.
        let inner = rect.shrink2(vec2(7.0, 4.0));
        // Unfocused, show the end of a long path; egui would show its start, so the idle
        // text is painted by hand on top of a transparent editor.
        let color = if focused {
            theme::PATH_EDIT_FOCUS_TEXT
        } else {
            Color32::TRANSPARENT
        };
        let edit = TextEdit::singleline(&mut self.path_text)
            .id(id)
            .font(font.clone())
            .text_color(color)
            .frame(egui::Frame::NONE)
            .margin(Margin::ZERO)
            .desired_width(inner.width())
            .vertical_align(egui::Align::Center)
            .hint_text(
                egui::RichText::new(text::PATH_PLACEHOLDER)
                    .color(theme::TEXT_MUTED)
                    .font(font.clone()),
            );
        let mut edit_ui = ui.new_child(UiBuilder::new().max_rect(inner).id_salt("path_edit_area"));
        edit_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
        caret_blink(&mut edit_ui, focused, self.caret_epoch);
        let resp = edit_ui.put(inner, edit);
        if resp.changed() {
            self.path_dirty = true;
        }
        let interacted = ui.input(|i| {
            i.events.iter().any(|e| {
                matches!(
                    e,
                    Event::Key { pressed: true, .. } | Event::PointerButton { pressed: true, .. }
                )
            })
        });
        if resp.gained_focus() || resp.changed() || (focused && interacted) {
            self.caret_epoch = ui.input(|i| i.time);
        }
        if !focused && !self.path_text.is_empty() {
            let g = ui
                .painter()
                .layout_no_wrap(self.path_text.clone(), font, theme::TEXT_BRIGHT);
            let x = if g.size().x > inner.width() {
                inner.right() - g.size().x
            } else {
                inner.left()
            };
            let pos = pos2(x, inner.center().y - g.size().y / 2.0);
            ui.painter()
                .with_clip_rect(inner.intersect(ui.clip_rect()))
                .galley(pos.round(), g, theme::TEXT_BRIGHT);
        }
        if resp.lost_focus() {
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter || self.path_dirty {
                let valid = self.navigate_typed();
                // egui drops focus on Enter; keep it after an invalid path.
                if enter && !valid {
                    ui.memory_mut(|m| m.request_focus(id));
                }
            }
        }
    }

    /// Folder tree above, preview (or, with the full view open, the file's details) below.
    fn sidebar_ui(&mut self, ui: &mut Ui, rect: Rect) {
        ui.painter().rect_filled(rect, 0.0, theme::SIDEBAR_BG);
        let avail = (rect.height() - SPLITTER_W).max(0.0);
        let tree_h = (avail * self.tree_share)
            .min(avail - MIN_PREVIEW_H)
            .max(MIN_TREE_H)
            .round();
        let tree_rect = Rect::from_min_size(rect.min, vec2(rect.width(), tree_h));
        let handle = Rect::from_min_size(
            pos2(rect.left(), tree_rect.bottom()),
            vec2(rect.width(), SPLITTER_W),
        );
        let pane = Rect::from_min_max(pos2(rect.left(), handle.bottom()), rect.max);

        let mut side = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("sidebar"));
        side.set_clip_rect(ui.clip_rect().intersect(rect));
        if tree_rect.height() > 20.0 {
            for action in self.tree.show(&mut side, tree_rect) {
                self.on_tree_action(action);
            }
        }
        self.hsplitter(&mut side, handle, rect);
        if self.full_view {
            self.details_pane(&mut side, pane);
        } else {
            self.preview_pane(&mut side, pane);
        }
    }

    /// Drag handle between the tree and the preview.
    fn hsplitter(&mut self, ui: &mut Ui, handle: Rect, sidebar: Rect) {
        ui.painter().rect_filled(handle, 0.0, theme::SIDEBAR_BG);
        let resp = ui.interact(handle, Id::new("tree_splitter"), Sense::drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        if resp.dragged()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let avail = (sidebar.height() - SPLITTER_W).max(1.0);
            let tree_h = (p.y - sidebar.top() - SPLITTER_W / 2.0)
                .clamp(MIN_TREE_H, (avail - MIN_PREVIEW_H).max(MIN_TREE_H));
            self.tree_share = (tree_h / avail).clamp(0.05, 0.95);
        }
    }

    /// A pane with a title strip; returns the content rect.
    fn pane_frame(ui: &Ui, rect: Rect, title: &str) -> Rect {
        let painter = ui.painter();
        painter.rect(
            rect,
            0.0,
            theme::PANEL_BG,
            Stroke::new(1.0, theme::BORDER_SUBTLE),
            egui::StrokeKind::Inside,
        );
        let strip = Rect::from_min_size(rect.min, vec2(rect.width(), PANE_TITLE_H));
        painter.rect_filled(strip.shrink(1.0), 0.0, theme::SIDEBAR_BG);
        painter.hline(
            strip.x_range(),
            strip.bottom() - 0.5,
            Stroke::new(1.0, theme::BORDER_SUBTLE),
        );
        let g = widgets::elided_right(
            ui,
            title,
            fonts::regular(12.0),
            theme::TEXT,
            strip.width() - 2.0 * PAD,
        );
        painter.galley(
            pos2(strip.left() + PAD, strip.center().y - g.size().y / 2.0).round(),
            g,
            theme::TEXT,
        );
        Rect::from_min_max(
            pos2(rect.left() + 1.0, strip.bottom()),
            rect.max - vec2(1.0, 1.0),
        )
    }

    fn preview_pane(&mut self, ui: &mut Ui, rect: Rect) {
        let content = Self::pane_frame(ui, rect, "Preview");
        if content.height() < INFO_H + 20.0 {
            return;
        }
        let view = Rect::from_min_max(
            content.min,
            pos2(content.right(), content.bottom() - INFO_H),
        );
        let info = Rect::from_min_max(pos2(content.left(), view.bottom()), content.max);
        self.viewer_ui(ui, view, false);
        let painter = ui.painter();
        painter.rect_filled(info, 0.0, theme::SIDEBAR_BG);
        painter.hline(
            info.x_range(),
            info.top() + 0.5,
            Stroke::new(1.0, theme::BORDER_SUBTLE),
        );
        let line = self.preview_summary();
        let g = widgets::elided_right(
            ui,
            &line,
            fonts::regular(11.0),
            theme::TEXT,
            info.width() - 2.0 * PAD,
        );
        painter.galley(
            pos2(info.left() + PAD, info.center().y - g.size().y / 2.0).round(),
            g,
            theme::TEXT,
        );
        if self.page != Page::Empty {
            let resp = ui.interact(view, Id::new("preview_open"), Sense::hover());
            resp.on_hover_text("Double-click the thumbnail (or press Enter) to open it full size");
        }
    }

    /// One line under the preview: size, type and the main facts of the file.
    fn preview_summary(&self) -> String {
        if self.page == Page::Empty {
            return match &self.grid_folder {
                Some(_) => "Click a thumbnail to preview it".into(),
                None => String::new(),
            };
        }
        let skip = |v: &str| matches!(v, "" | "-" | "N/A" | "Loading...");
        let mut parts: Vec<String> = Vec::new();
        let mut push = |v: &str, suffix: &str| {
            if !skip(v) {
                parts.push(format!("{v}{suffix}"));
            }
        };
        match self.page {
            Page::Viewport => {
                push(self.meta.value(Field::Bounds), "");
                push(self.meta.value(Field::Triangles), " triangles");
                push(self.meta.value(Field::FileSize), "");
                push(self.meta.value(Field::Format), "");
            }
            _ => {
                push(self.meta.value(Field::Bounds), "");
                push(self.meta.value(Field::Format), "");
                push(self.meta.value(Field::Volume), "");
            }
        }
        if let Some(t) = self
            .current
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
            .and_then(crate::card_info::local_time)
        {
            parts.push(t);
        }
        parts.join("   ")
    }

    fn details_pane(&mut self, ui: &mut Ui, rect: Rect) {
        let content = Self::pane_frame(ui, rect, &self.meta.title.clone());
        let inner = content.shrink(PAD);
        if inner.width() < 20.0 || inner.height() < 20.0 {
            return;
        }
        let layout = self.meta.layout(ui, inner.width());
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner).id_salt("details"));
        child.set_clip_rect(ui.clip_rect().intersect(inner));
        if let Some(path) = self.meta.paint(&mut child, inner, layout) {
            self.copy_path(path);
        }
    }

    /// The loaded file: 3D view (with the cross-section slider), image or
    /// video; an empty, grey area otherwise.
    fn viewer_ui(&mut self, ui: &mut Ui, rect: Rect, full: bool) {
        let mut page_ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(if full {
            "page"
        } else {
            "preview"
        }));
        page_ui.set_clip_rect(ui.clip_rect().intersect(rect));
        match self.page {
            Page::Viewport => {
                let view = self.viewport.show(&mut page_ui).rect;
                if self.loading.is_none()
                    && let Some(z) = self.viewport.model().map(|m| m.bounds[2])
                    && self.zslider.show(&mut page_ui, view, z)
                {
                    self.viewport.set_clip_z(self.zslider.range(z));
                }
                if let Some(msg) = &self.loading {
                    overlay::show(&mut page_ui, rect, msg);
                }
            }
            Page::Image if self.shows_volume() => {
                self.volume.ui(&mut page_ui, rect, full);
            }
            Page::Image => {
                page_ui.painter().rect_filled(rect, 0.0, theme::VIEWER_BG);
                self.image_viewer.show(&mut page_ui);
            }
            Page::Video => {
                page_ui.painter().rect_filled(rect, 0.0, theme::VIEWER_BG);
                self.video.show(&mut page_ui);
            }
            Page::Document => self.docs.show(&mut page_ui, rect),
            Page::Empty => {
                page_ui.painter().rect_filled(rect, 0.0, theme::PANEL_BG);
            }
        }
    }

    fn right_ui(&mut self, ui: &mut Ui, rect: Rect) {
        if !self.full_view {
            let mut grid_ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("grid_page"));
            grid_ui.set_clip_rect(ui.clip_rect().intersect(rect));
            if let Some(action) = self.grid.show(&mut grid_ui, rect) {
                self.on_grid_action(action);
            }
            return;
        }
        let deck = Rect::from_min_max(pos2(rect.left(), rect.bottom() - DECK_H), rect.max);
        let page = Rect::from_min_max(rect.min, pos2(rect.right(), deck.top()));
        self.viewer_ui(ui, page, true);
        self.deck_ui(ui, deck);
    }

    /// Controls under the full view.
    fn deck_ui(&mut self, ui: &mut Ui, rect: Rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, theme::SIDEBAR_BG);
        painter.hline(
            rect.x_range(),
            rect.top() + 0.5,
            Stroke::new(1.0, theme::BORDER),
        );
        let mut deck = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("deck"));
        deck.set_clip_rect(ui.clip_rect().intersect(rect));
        let ui = &mut deck;
        let style = ButtonStyle::normal();
        let layout = DeckLayout::new(ui, rect.left() + PAD + 4.0, rect.center().y);
        let model = self.page == Page::Viewport;

        if widgets::button_at(ui, layout.back, Id::new("back_to_folder"), BACK, &style)
            .on_hover_text("Back to the thumbnails (Esc)")
            .clicked()
        {
            self.back_to_grid();
        }
        for (r, (label, step)) in layout.steps.into_iter().zip(STEPS) {
            if widgets::button_at(ui, r, Id::new(("step", step)), label, &style)
                .on_hover_text("Previous / next file (\u{2190} / \u{2192})")
                .clicked()
            {
                self.step_file(step);
            }
        }
        if !model {
            return;
        }
        for r in layout.separators {
            widgets::vseparator(ui, r);
        }
        let (label_rect, label) = layout.view_label;
        ui.painter().galley(label_rect.min, label, theme::TEXT);
        let views = view_items();
        let current = VIEWS.iter().position(|&(_, v)| v == self.view).unwrap_or(0);
        // Picking the current view again re-applies it (resets an orbited camera).
        if let Some(i) = widgets::combo_pick_at(
            ui,
            layout.view_combo,
            Id::new("view_combo"),
            current,
            &views,
        ) {
            self.set_view(VIEWS[i].1);
        }
        let (label_rect, label) = layout.shading_label;
        ui.painter().galley(label_rect.min, label, theme::TEXT);
        let items = shading_items();
        let current = ShadingMode::ALL
            .iter()
            .position(|&m| m == self.viewport.shading())
            .unwrap_or(0);
        if let Some(i) =
            widgets::combo_at(ui, layout.combo, Id::new("shading_combo"), current, &items)
        {
            self.viewport.set_shading(ShadingMode::ALL[i]);
        }
        if widgets::button_at(
            ui,
            layout.color,
            Id::new("model_color"),
            MODEL_COLOR,
            &ButtonStyle::accent(),
        )
        .clicked()
        {
            self.open_color_dialog();
        }
        let mut rotate = self.viewport.auto_rotate();
        if widgets::checkbox_at(
            ui,
            layout.rotate,
            Id::new("auto_rotate"),
            &mut rotate,
            AUTO_ROTATE,
            &fonts::regular(12.0),
        ) {
            self.viewport.set_auto_rotate(rotate);
        }
    }

    /// Message on the left; file count and the selection on the right (FastStone style).
    fn status_ui(&self, ui: &Ui, rect: Rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, theme::SIDEBAR_BG);
        painter.hline(
            rect.x_range(),
            rect.top() + 0.5,
            Stroke::new(1.0, theme::BORDER),
        );
        let font = fonts::regular(12.0);
        let mut segments = Vec::new();
        if self.folder.folder_count > 0 {
            let n = self.folder.folder_count;
            segments.push(format!("{n} {}", if n == 1 { "folder" } else { "folders" }));
        }
        if self.grid_folder.is_some() {
            segments.push(format!(
                "{} {} ({})",
                self.folder.file_count,
                if self.folder.file_count == 1 {
                    "file"
                } else {
                    "files"
                },
                format_file_size(self.folder.total_bytes)
            ));
        }
        if let Some(c) = &self.current {
            let size = std::fs::metadata(c)
                .map(|m| format_file_size(m.len()))
                .unwrap_or_default();
            segments.push(format!("{}  {size}", text::basename(c)));
        }
        let mut right = rect.right() - PAD;
        for (i, seg) in segments.iter().enumerate().rev() {
            let max_w = if i + 1 == segments.len() {
                320.0
            } else {
                220.0
            };
            let g = widgets::elided_right(ui, seg, font.clone(), theme::TEXT, max_w);
            let w = g.size().x;
            let x = right - w;
            painter.galley(
                pos2(x, rect.center().y - g.size().y / 2.0).round(),
                g,
                theme::TEXT,
            );
            let sep_x = x - PAD - 0.5;
            painter.vline(
                sep_x,
                (rect.top() + 4.0)..=(rect.bottom() - 4.0),
                Stroke::new(1.0, theme::BORDER),
            );
            right = sep_x - PAD;
        }
        let g = widgets::elided_right(
            ui,
            &self.status,
            font,
            theme::TEXT,
            (right - rect.left() - PAD).max(10.0),
        );
        painter.galley(
            pos2(rect.left() + PAD, rect.center().y - g.size().y / 2.0).round(),
            g,
            theme::TEXT,
        );
    }

    fn splitter(&mut self, ui: &mut Ui, handle: Rect, main: Rect, left_min: f32, right_min: f32) {
        ui.painter().rect_filled(handle, 0.0, theme::SIDEBAR_BG);
        let resp = ui.interact(
            handle.expand2(vec2(1.0, 0.0)),
            Id::new("sidebar_splitter"),
            Sense::drag(),
        );
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if resp.dragged()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let avail = main.width() - SPLITTER_W;
            let left = (p.x - main.left() - SPLITTER_W / 2.0)
                .min(avail - right_min)
                .max(left_min);
            self.split = Some([left, avail - left]);
        }
    }

    /// Esc / Backspace leave the full view; ← / → step through the files there.
    fn global_keys(&mut self) {
        if !self.full_view || self.error.is_some() || self.color_dialog.is_some() {
            return;
        }
        let typing = self.ctx.memory(|m| m.focused().is_some());
        if typing {
            return;
        }
        let (back, prev, next) = self.ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Backspace),
                i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::PageUp),
                i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::PageDown),
            )
        });
        if back {
            self.back_to_grid();
        } else if prev {
            self.step_file(-1);
        } else if next {
            self.step_file(1);
        }
    }

    fn dialogs(&mut self) {
        let ctx = self.ctx.clone();
        if let Some(paths) = &self.confirm_delete {
            let what = match paths.as_slice() {
                [one] => format!("\"{}\"", text::basename(one)),
                many => crate::fileops::items(many.len()),
            };
            match dialogs::delete_dialog(&ctx, &what) {
                Some(true) => {
                    let paths = self.confirm_delete.take().unwrap_or_default();
                    // Let go of the file (an open video keeps it locked).
                    if self
                        .current
                        .as_ref()
                        .is_some_and(|c| paths.iter().any(|p| c.starts_with(p)))
                    {
                        self.clear_viewer();
                    }
                    self.fileops.delete(&ctx, paths);
                }
                Some(false) => self.confirm_delete = None,
                None => {}
            }
        }
        if let Some(msg) = &self.error
            && !dialogs::error_dialog(&ctx, msg)
        {
            self.error = None;
        }
        if let Some((mut working, initial)) = self.color_dialog.take() {
            match dialogs::color_dialog(&ctx, &mut working, initial) {
                ColorDialogResult::Open => self.color_dialog = Some((working, initial)),
                ColorDialogResult::Accepted(c) => self.apply_color(c),
                ColorDialogResult::Cancelled => {}
            }
        }
    }

    /// The settings as they are now (see [`Settings`]).
    fn current_settings(&self) -> Settings {
        let [r, g, b] = self
            .viewport
            .color()
            .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
        let window_size = self
            .ctx
            .input(|i| i.viewport().inner_rect)
            .map(|r| [r.width().round(), r.height().round()]);
        Settings {
            model_color: Some([r, g, b]),
            tree_root: Some(self.tree.root().to_path_buf()),
            last_folder: self.grid_folder.clone(),
            filter: Some(self.filter.key().to_string()),
            large_icons: self.grid.is_large(),
            view: Some(self.grid.view().key().to_string()),
            sort: Some(self.grid.sort_order().key().to_string()),
            window_size,
            split: self.split,
            tree_share: Some((self.tree_share * 1000.0).round() / 1000.0),
        }
    }

    fn save_settings(&mut self) {
        let current = self.current_settings();
        self.persist.update(current);
        if self.persist.is_pending() {
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn shutdown(&mut self) {
        self.persist.update(self.current_settings());
        self.persist.flush();
        self.service.cancel_folder();
        self.service.cancel_precache();
        self.loader.cancel();
        self.video.stop();
    }
}

impl eframe::App for StlViewerApp {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.record_frame(frame);
        self.pump();
        self.run_script();
        self.global_keys();

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, theme::WINDOW_BG);
        let toolbar = Rect::from_min_size(full.min, vec2(full.width(), TOOLBAR_H));
        let status_rect = Rect::from_min_max(pos2(full.left(), full.bottom() - STATUS_H), full.max);
        let main = Rect::from_min_max(
            pos2(full.left(), toolbar.bottom()),
            pos2(full.right(), status_rect.top()),
        );
        let (left_min, deck_min) = (self.sidebar_min_width(ui), DeckLayout::min_width(ui));
        // The window always fits the full view's controls; the file list itself can be
        // narrowed to GRID_MIN_W (opening the full view makes room for the controls again).
        let preferred = DEFAULT_SPLIT[0].max(left_min) + SPLITTER_W + deck_min;
        self.enforce_min_window_width(left_min + SPLITTER_W + deck_min, preferred, full.size());
        let right_min = if self.full_view { deck_min } else { GRID_MIN_W };
        let sizers = *self
            .split
            .get_or_insert([DEFAULT_SPLIT[0], DEFAULT_SPLIT[1].max(deck_min)]);
        let avail = main.width() - SPLITTER_W;
        let sidebar_w = split_width(avail, sizers, left_min, right_min);
        let sidebar = Rect::from_min_size(main.min, vec2(sidebar_w, main.height()));
        let handle = Rect::from_min_size(
            pos2(sidebar.right(), main.top()),
            vec2(SPLITTER_W, main.height()),
        );
        let right = Rect::from_min_max(pos2(handle.right(), main.top()), main.max);

        self.toolbar_ui(ui, toolbar, frame);
        self.sidebar_ui(ui, sidebar);
        self.right_ui(ui, right);
        self.splitter(ui, handle, main, left_min, right_min);
        self.status_ui(ui, status_rect);
        self.dialogs();
        self.save_settings();
        self.handle_screenshots(ui);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(batch) = self.harness.input.pop_front() {
            raw_input.events.extend(batch);
            self.harness.input_injected = true;
            ctx.request_repaint();
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::WINDOW_BG.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self) {
        self.shutdown();
    }
}

/// Camera views in the "View:" dropdown.
const VIEWS: [(&str, ViewPreset); 7] = [
    ("Isometric", ViewPreset::Isometric),
    ("Top", ViewPreset::Top),
    ("Front", ViewPreset::Front),
    ("Right", ViewPreset::Right),
    ("Back", ViewPreset::Back),
    ("Left", ViewPreset::Left),
    ("Bottom", ViewPreset::Bottom),
];
const STEPS: [(&str, isize); 2] = [("\u{25C0} Prev", -1), ("Next \u{25B6}", 1)];
const MODEL_COLOR: &str = "Model Color";
const BACK: &str = "\u{25C0} Back";
const AUTO_ROTATE: &str = "Auto-Rotate";

fn view_items() -> Vec<&'static str> {
    VIEWS.iter().map(|&(label, _)| label).collect()
}

fn shading_items() -> Vec<&'static str> {
    ShadingMode::ALL.iter().map(|m| m.label()).collect()
}

/// Geometry of the full view's control row: Back, Prev, Next | View, Shading, Model Color,
/// Auto-Rotate (the model controls only for 3D files).
/// Narrowest the file list (thumbnail grid / details) can be dragged.
const GRID_MIN_W: f32 = 200.0;

struct DeckLayout {
    back: Rect,
    steps: [Rect; 2],
    separators: [Rect; 1],
    view_label: (Rect, Arc<egui::Galley>),
    view_combo: Rect,
    shading_label: (Rect, Arc<egui::Galley>),
    combo: Rect,
    color: Rect,
    rotate: Rect,
    /// Right edge of the last item.
    right: f32,
}

impl DeckLayout {
    fn new(ui: &Ui, left: f32, cy: f32) -> Self {
        let style = ButtonStyle::normal();
        let bh = widgets::button_size(ui, "Ag", &style).y;
        let mut x = left;
        let mut place = |size: Vec2, gap: f32| {
            let r = Rect::from_min_size(pos2(x, (cy - size.y / 2.0).round()), size);
            x += size.x + gap;
            r
        };
        let back = place(
            vec2(widgets::button_size(ui, BACK, &style).x, bh),
            DECK_SPACING,
        );
        let steps = STEPS.map(|(label, _)| {
            place(
                vec2(widgets::button_size(ui, label, &style).x, bh),
                DECK_SPACING / 2.0,
            )
        });
        place(vec2(DECK_SPACING / 2.0, 0.0), 0.0);
        let sep0 = place(vec2(widgets::SEPARATOR_W, bh), DECK_SPACING);
        let font = fonts::regular(12.0);
        let view_text = ui
            .painter()
            .layout_no_wrap("View:".into(), font.clone(), theme::TEXT);
        let view_label = place(view_text.size(), LABEL_GAP);
        let view_combo = place(widgets::combo_size(ui, &view_items()), DECK_SPACING);
        let label = ui
            .painter()
            .layout_no_wrap("Shading:".into(), font.clone(), theme::TEXT);
        let label_rect = place(label.size(), LABEL_GAP);
        let combo = place(widgets::combo_size(ui, &shading_items()), DECK_SPACING);
        let color = place(
            widgets::button_size(ui, MODEL_COLOR, &ButtonStyle::accent()),
            DECK_SPACING,
        );
        let rotate = place(
            widgets::checkbox_size(ui, AUTO_ROTATE, &fonts::regular(12.0)),
            DECK_SPACING,
        );
        Self {
            back,
            steps,
            separators: [sep0],
            view_label: (view_label, view_text),
            view_combo,
            shading_label: (label_rect, label),
            combo,
            color,
            right: rotate.right(),
            rotate,
        }
    }

    /// The deck's minimum width: margins and items (the right panel's minimum).
    fn min_width(ui: &Ui) -> f32 {
        Self::new(ui, 0.0, 0.0).right + 2.0 * PAD + 4.0
    }
}

/// Sidebar width for `avail` (window width minus the handle): the space is shared in
/// proportion to the sizer widths, honouring the right panel's minimum first and the
/// sidebar's last.
fn split_width(avail: f32, sizers: [f32; 2], left_min: f32, right_min: f32) -> f32 {
    let total = (sizers[0] + sizers[1]).max(1.0);
    let left = avail * sizers[0] / total;
    left.min(avail - right_min).max(left_min).round()
}

/// Root folder and optional file to open from the `[PATH]` argument.
fn startup_target(path: Option<&Path>) -> (PathBuf, Option<PathBuf>) {
    let default_root = PathBuf::from("C:\\");
    let Some(path) = path else {
        return (default_root, None);
    };
    let path = absolute(path);
    if path.is_dir() {
        (path, None)
    } else if path.is_file() {
        let parent = path.parent().map(Path::to_path_buf).unwrap_or(default_root);
        (parent, Some(path))
    } else {
        log::warn!("{} does not exist; starting at C:\\", path.display());
        (default_root, None)
    }
}

/// Blink the path edit's caret with one repaint per toggle. egui's own blink timer tends to
/// fire slightly early and then repaints the whole window several times per toggle.
fn caret_blink(ui: &mut Ui, focused: bool, epoch: f64) {
    const HALF_PERIOD: f64 = 0.5;
    const LATE: f64 = 0.02;
    ui.visuals_mut().text_cursor.blink = false;
    if !focused || !ui.input(|i| i.focused) {
        return;
    }
    let phase = (ui.input(|i| i.time) - epoch).rem_euclid(2.0 * HALF_PERIOD);
    if phase >= HALF_PERIOD {
        ui.visuals_mut().text_cursor.stroke.color = Color32::TRANSPARENT;
    }
    let next_toggle = HALF_PERIOD - phase % HALF_PERIOD;
    ui.ctx()
        .request_repaint_after_secs((next_toggle + LATE) as f32);
}

/// `X:\` for a bare drive specifier `X:`.
fn drive_root(text: &str) -> Option<PathBuf> {
    match text.as_bytes() {
        [letter, b':'] if letter.is_ascii_alphabetic() => Some(PathBuf::from(format!("{text}\\"))),
        _ => None,
    }
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn display_path(path: &Path) -> String {
    text::normpath(&path.to_string_lossy())
}

/// The requested (or default) cache; falls back to an in-memory database (`:memory:` is
/// understood by SQLite) so a locked or unwritable cache never stops the app.
fn open_cache(path: Option<&Path>) -> Result<ThumbnailCache, String> {
    let primary = match path {
        Some(p) => ThumbnailCache::open(p),
        None => ThumbnailCache::open_default(),
    };
    primary.or_else(|e| {
        log::error!("thumbnail cache unavailable ({e}); using an in-memory one");
        ThumbnailCache::open(Path::new(":memory:"))
            .map_err(|e| format!("Cannot open the thumbnail cache: {e}"))
    })
}

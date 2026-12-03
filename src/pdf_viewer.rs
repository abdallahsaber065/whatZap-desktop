//! Built-in pure-Rust PDF viewer engine (`hayro`) and lightweight read-only
//! quick previews for plain text/code and ZIP archives.
//!
//! All PDF parsing, page rasterization, thumbnailing, and text extraction run on
//! a dedicated background worker thread so the egui UI thread never blocks.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use egui::{ColorImage, TextureHandle, TextureOptions};
use hayro::kurbo::{Affine, BezPath, Point, Rect};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Rect as PdfRect, String as PdfString,
};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::{LoadPdfError, Pdf};
use hayro_interpret::util::TransformExt;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use sha2::{Digest, Sha256};

/// Maximum PDF file size accepted by the in-app viewer (150 MiB).
pub const MAX_PDF_FILE_BYTES: u64 = 150 * 1024 * 1024;
/// Maximum rasterized pixel dimension on either side (prevents OOM at high zoom).
pub const MAX_RENDER_SIDE: u32 = 3200;
/// Maximum total pixels in a single rasterized page (~48 MB RGBA).
pub const MAX_RENDER_PIXELS: u64 = 12_000_000;
/// Maximum cached full-page GPU textures per open PDF.
const MAX_PAGE_TEXTURES: usize = 10;
/// Maximum cached sidebar thumbnail GPU textures per open PDF.
const MAX_THUMB_TEXTURES: usize = 48;
/// Maximum outline items extracted from a PDF bookmark tree.
const MAX_OUTLINE_ITEMS: usize = 500;
/// Maximum text file preview size (1 MiB).
const MAX_TEXT_PREVIEW_BYTES: usize = 1024 * 1024;
/// Maximum ZIP archive entries listed in quick preview.
const MAX_ZIP_PREVIEW_ENTRIES: usize = 2000;

/// Returns `true` if `path` looks like a PDF file by extension.
pub fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Returns `true` if `path` is a text/code file supported by the read-only quick preview.
pub fn is_text_preview_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt"
            | "md"
            | "markdown"
            | "json"
            | "csv"
            | "tsv"
            | "log"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "ini"
            | "cfg"
            | "conf"
            | "env"
            | "rs"
            | "py"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "jsx"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sql"
            | "sh"
            | "bash"
            | "ps1"
            | "bat"
            | "cmd"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "cc"
            | "java"
            | "kt"
            | "go"
            | "rb"
            | "php"
            | "swift"
            | "cs"
    )
}

/// Returns `true` if `path` is a ZIP archive supported by the read-only archive inspector.
pub fn is_zip_preview_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// Returns `true` if `path` can open inside ZapFast's built-in document viewer.
pub fn is_quick_previewable(path: &Path) -> bool {
    is_pdf_path(path) || is_text_preview_path(path) || is_zip_preview_path(path)
}

/// Logical document category used for color-coded badges and the Files Overview filters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileCategory {
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Archive,
    CodeText,
    Other,
}

impl FileCategory {
    /// Classifies a filename/MIME pair into a clean visual file category.
    pub fn classify(file_name: &str, mime: &str) -> Self {
        let ext = Path::new(file_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        let mime = mime.to_ascii_lowercase();
        if ext == "pdf" || mime == "application/pdf" {
            return Self::Pdf;
        }
        if matches!(ext.as_str(), "doc" | "docx" | "odt" | "rtf" | "pages")
            || mime.contains("wordprocessing")
            || mime.contains("msword")
        {
            return Self::Document;
        }
        if matches!(ext.as_str(), "xls" | "xlsx" | "ods" | "csv" | "tsv" | "numbers")
            || mime.contains("spreadsheet")
            || mime.contains("ms-excel")
        {
            return Self::Spreadsheet;
        }
        if matches!(ext.as_str(), "ppt" | "pptx" | "odp" | "key")
            || mime.contains("presentation")
            || mime.contains("powerpoint")
        {
            return Self::Presentation;
        }
        if matches!(
            ext.as_str(),
            "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz"
        ) || mime.contains("zip")
            || mime.contains("archive")
            || mime.contains("compressed")
        {
            return Self::Archive;
        }
        if is_text_preview_path(Path::new(file_name)) || mime.starts_with("text/") {
            return Self::CodeText;
        }
        Self::Other
    }

    /// Short uppercase badge label drawn inside the file icon tile.
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Document => "DOC",
            Self::Spreadsheet => "XLS",
            Self::Presentation => "PPT",
            Self::Archive => "ZIP",
            Self::CodeText => "TXT",
            Self::Other => "FILE",
        }
    }

    /// Distinct accent color for the file badge tile (readable with white text).
    pub const fn badge_color(self) -> egui::Color32 {
        match self {
            Self::Pdf => egui::Color32::from_rgb(0xd9, 0x38, 0x38),
            Self::Document => egui::Color32::from_rgb(0x2b, 0x6c, 0xb0),
            Self::Spreadsheet => egui::Color32::from_rgb(0x1f, 0x8a, 0x4c),
            Self::Presentation => egui::Color32::from_rgb(0xd4, 0x5d, 0x22),
            Self::Archive => egui::Color32::from_rgb(0xb8, 0x82, 0x1a),
            Self::CodeText => egui::Color32::from_rgb(0x52, 0x62, 0x73),
            Self::Other => egui::Color32::from_rgb(0x5b, 0x67, 0x70),
        }
    }
}

/// Another document in the same chat for quick switching inside the viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatDocItem {
    pub chat: String,
    pub message: String,
    pub sender: String,
    pub timestamp: i64,
    pub file_name: String,
    pub path: Option<PathBuf>,
    pub pages: Option<u32>,
    pub size: u64,
    pub mime: String,
}

/// Zoom strategy in the built-in PDF viewer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FitMode {
    FitWidth,
    FitPage,
    Custom(f32),
}

impl FitMode {
    pub fn zoom_factor(self) -> Option<f32> {
        match self {
            Self::Custom(z) => Some(z),
            _ => None,
        }
    }
}

/// Reading layout mode in the built-in PDF viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageLayoutMode {
    #[default]
    Continuous,
    SinglePage,
}

/// Active sidebar tab in the PDF viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PdfSidebarTab {
    #[default]
    Thumbnails,
    Outline,
}

/// One entry in a PDF's Table of Contents / Outline tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfOutlineItem {
    pub title: String,
    pub depth: usize,
    pub page: Option<usize>,
}

/// Target of a clickable link annotation inside a PDF page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfLinkTarget {
    Page(usize),
    Uri(String),
}

/// Clickable link region on a PDF page, in normalized `[0..1]` top-left coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfLink {
    pub rect_norm: [f32; 4],
    pub target: PdfLinkTarget,
}

/// Extracted text span on a PDF page, in normalized `[0..1]` top-left coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfTextSpan {
    pub text: String,
    pub rect_norm: [f32; 4],
}

/// One search hit located on a specific PDF page.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfSearchHit {
    pub page: usize,
    pub span_index: usize,
    pub rect_norm: [f32; 4],
}

/// One entry inside a read-only ZIP archive preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipPreviewEntry {
    pub name: String,
    pub size: u64,
    pub compressed_size: u64,
    pub is_dir: bool,
}

/// Key identifying a cached page render at a specific quantized zoom & rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderKey {
    pub page: usize,
    pub scale_pct: u16,
    pub rotation: u16,
}

/// Cached GPU texture plus the pixel/scale metadata it was rendered at.
pub struct CachedPageTexture {
    pub key: RenderKey,
    pub texture: TextureHandle,
}

/// Lifecycle state of the PDF worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfLoadState {
    Loading,
    PasswordRequired { wrong_password: bool },
    Ready,
    Failed(String),
}

enum WorkerCommand {
    Unlock(String),
    RenderPage {
        page: usize,
        scale_pct: u16,
        rotation: u16,
    },
    RenderThumb {
        page: usize,
    },
    ExtractAllText,
    Shutdown,
}

enum WorkerEvent {
    PasswordRequired {
        wrong_password: bool,
    },
    Loaded {
        page_sizes: Vec<(f32, f32)>,
        doc_title: Option<String>,
        outline: Vec<PdfOutlineItem>,
        links: Vec<Vec<PdfLink>>,
    },
    LoadFailed(String),
    PageRendered {
        key: RenderKey,
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    ThumbRendered {
        page: usize,
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    PageTextReady {
        page: usize,
        spans: Vec<PdfTextSpan>,
    },
}

/// State specific to an open PDF document.
pub struct PdfDocState {
    pub load_state: PdfLoadState,
    pub doc_title: Option<String>,
    pub page_sizes: Vec<(f32, f32)>,
    pub outline: Vec<PdfOutlineItem>,
    pub links: Vec<Vec<PdfLink>>,
    pub text_pages: HashMap<usize, Vec<PdfTextSpan>>,
    pub text_extraction_started: bool,

    pub current_page: usize,
    pub pending_scroll_to_page: Option<usize>,
    pub page_jump_text: String,
    pub fit_mode: FitMode,
    pub effective_zoom: f32,
    pub rotation: u16,
    pub layout_mode: PageLayoutMode,
    pub dark_paper: bool,

    pub sidebar_open: bool,
    pub sidebar_tab: PdfSidebarTab,

    pub search_open: bool,
    pub search_focus_requested: bool,
    pub search_query: String,
    pub last_searched_query: String,
    pub search_hits: Vec<PdfSearchHit>,
    pub active_hit: usize,

    pub password_input: String,

    /// Drag-to-select state on a page: `(page_index, start_norm, end_norm)`.
    pub selection: Option<(usize, [f32; 2], [f32; 2])>,
    pub selected_text: String,

    /// Rendered full pages keyed by page index (holds most recent texture for
    /// zero-flicker zoom while a newer scale rasterizes).
    pub page_textures: HashMap<usize, CachedPageTexture>,
    page_lru: VecDeque<usize>,
    in_flight_pages: HashSet<RenderKey>,

    /// Rendered sidebar thumbnails keyed by page index.
    pub thumb_textures: HashMap<usize, TextureHandle>,
    thumb_lru: VecDeque<usize>,
    in_flight_thumbs: HashSet<usize>,

    cmd_tx: mpsc::Sender<WorkerCommand>,
    event_rx: mpsc::Receiver<WorkerEvent>,
}

impl Drop for PdfDocState {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
    }
}

/// Content inside the unified built-in document viewer modal.
pub enum ViewerContent {
    Pdf(Box<PdfDocState>),
    Text {
        text: String,
        truncated: bool,
        search_open: bool,
        search_query: String,
        line_count: usize,
    },
    Zip {
        entries: Vec<ZipPreviewEntry>,
        total_uncompressed: u64,
        truncated: bool,
        filter: String,
    },
    Error(String),
}

/// Active built-in document / PDF viewer overlay state owned by [`crate::app::App`].
pub struct DocumentViewerState {
    pub path: PathBuf,
    pub file_name: String,
    pub chat: String,
    pub message: String,
    pub sender: String,
    pub timestamp: i64,
    pub chat_docs: Vec<ChatDocItem>,
    pub content: ViewerContent,
}

impl DocumentViewerState {
    /// Opens a PDF, text/code file, or ZIP archive inside the built-in viewer.
    pub fn open(
        path: PathBuf,
        file_name: String,
        chat: String,
        message: String,
        sender: String,
        timestamp: i64,
        chat_docs: Vec<ChatDocItem>,
        ctx: egui::Context,
    ) -> Self {
        let content = if is_pdf_path(&path) {
            ViewerContent::Pdf(Box::new(PdfDocState::spawn(path.clone(), ctx)))
        } else if is_zip_preview_path(&path) {
            load_zip_preview(&path)
        } else if is_text_preview_path(&path) {
            load_text_preview(&path)
        } else {
            ViewerContent::Error(
                "This file type is not supported by the built-in previewer. Use \"Open externally\" to view it."
                    .to_owned(),
            )
        };
        Self {
            path,
            file_name,
            chat,
            message,
            sender,
            timestamp,
            chat_docs,
            content,
        }
    }

    /// Drains background PDF worker results and uploads ready page/thumbnail textures.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let ViewerContent::Pdf(pdf) = &mut self.content {
            pdf.poll(ctx);
        }
    }

    pub fn pdf(&self) -> Option<&PdfDocState> {
        match &self.content {
            ViewerContent::Pdf(pdf) => Some(pdf),
            _ => None,
        }
    }

    pub fn pdf_mut(&mut self) -> Option<&mut PdfDocState> {
        match &mut self.content {
            ViewerContent::Pdf(pdf) => Some(pdf),
            _ => None,
        }
    }
}

impl PdfDocState {
    fn spawn(path: PathBuf, ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("zapfast-pdf-worker".into())
            .spawn(move || pdf_worker_loop(path, cmd_rx, event_tx, ctx));
        Self {
            load_state: PdfLoadState::Loading,
            doc_title: None,
            page_sizes: Vec::new(),
            outline: Vec::new(),
            links: Vec::new(),
            text_pages: HashMap::new(),
            text_extraction_started: false,
            current_page: 0,
            pending_scroll_to_page: None,
            page_jump_text: "1".to_owned(),
            fit_mode: FitMode::FitWidth,
            effective_zoom: 1.0,
            rotation: 0,
            layout_mode: PageLayoutMode::Continuous,
            dark_paper: false,
            sidebar_open: false,
            sidebar_tab: PdfSidebarTab::Thumbnails,
            search_open: false,
            search_focus_requested: false,
            search_query: String::new(),
            last_searched_query: String::new(),
            search_hits: Vec::new(),
            active_hit: 0,
            password_input: String::new(),
            selection: None,
            selected_text: String::new(),
            page_textures: HashMap::new(),
            page_lru: VecDeque::new(),
            in_flight_pages: HashSet::new(),
            thumb_textures: HashMap::new(),
            thumb_lru: VecDeque::new(),
            in_flight_thumbs: HashSet::new(),
            cmd_tx,
            event_rx,
        }
    }

    pub fn page_count(&self) -> usize {
        self.page_sizes.len()
    }

    /// Returns `(width, height)` in PDF points for `page` after applying the
    /// viewer's current clockwise rotation (`0 / 90 / 180 / 270`).
    pub fn rotated_page_size(&self, page: usize) -> (f32, f32) {
        let (w, h) = self.page_sizes.get(page).copied().unwrap_or((595.0, 842.0));
        if self.rotation % 180 == 90 {
            (h, w)
        } else {
            (w, h)
        }
    }

    pub fn submit_password(&mut self, password: String) {
        self.load_state = PdfLoadState::Loading;
        let _ = self.cmd_tx.send(WorkerCommand::Unlock(password));
    }

    pub fn rotate_cw(&mut self) {
        self.rotation = (self.rotation + 90) % 360;
        self.selection = None;
        self.selected_text.clear();
    }

    pub fn rotate_ccw(&mut self) {
        self.rotation = (self.rotation + 270) % 360;
        self.selection = None;
        self.selected_text.clear();
    }

    pub fn zoom_in(&mut self) {
        let next = (self.effective_zoom * 1.25).clamp(0.25, 4.0);
        self.fit_mode = FitMode::Custom(next);
    }

    pub fn zoom_out(&mut self) {
        let next = (self.effective_zoom / 1.25).clamp(0.25, 4.0);
        self.fit_mode = FitMode::Custom(next);
    }

    pub fn jump_to_page(&mut self, page: usize) {
        if self.page_sizes.is_empty() {
            return;
        }
        let clamped = page.min(self.page_sizes.len() - 1);
        self.current_page = clamped;
        self.page_jump_text = (clamped + 1).to_string();
        self.pending_scroll_to_page = Some(clamped);
    }

    pub fn ensure_text_extraction(&mut self) {
        if !self.text_extraction_started && self.load_state == PdfLoadState::Ready {
            self.text_extraction_started = true;
            let _ = self.cmd_tx.send(WorkerCommand::ExtractAllText);
        }
    }

    /// Requests a page rasterization if the cached texture does not match `(scale_pct, rotation)`.
    pub fn request_page(&mut self, page: usize, scale: f32) {
        if page >= self.page_sizes.len() {
            return;
        }
        let scale_pct = (scale.clamp(0.25, 4.5) * 100.0).round() as u16;
        let key = RenderKey {
            page,
            scale_pct,
            rotation: self.rotation,
        };
        if self.page_textures.get(&page).is_some_and(|c| c.key == key) {
            return;
        }
        if self.in_flight_pages.insert(key) {
            let _ = self.cmd_tx.send(WorkerCommand::RenderPage {
                page,
                scale_pct,
                rotation: self.rotation,
            });
        }
    }

    /// Requests a sidebar thumbnail for `page` if not cached or already in flight.
    pub fn request_thumb(&mut self, page: usize) {
        if page >= self.page_sizes.len()
            || self.thumb_textures.contains_key(&page)
            || !self.in_flight_thumbs.insert(page)
        {
            return;
        }
        let _ = self.cmd_tx.send(WorkerCommand::RenderThumb { page });
    }

    /// Recomputes search matches against extracted page text.
    pub fn recompute_search(&mut self) {
        let needle = self.search_query.trim().to_lowercase();
        self.last_searched_query = self.search_query.clone();
        self.search_hits.clear();
        self.active_hit = 0;
        if needle.is_empty() {
            return;
        }
        for page in 0..self.page_sizes.len() {
            let Some(spans) = self.text_pages.get(&page) else {
                continue;
            };
            for (span_index, span) in spans.iter().enumerate() {
                if span.text.to_lowercase().contains(&needle) {
                    self.search_hits.push(PdfSearchHit {
                        page,
                        span_index,
                        rect_norm: span.rect_norm,
                    });
                }
            }
        }
    }

    pub fn next_search_hit(&mut self) {
        if self.search_hits.is_empty() {
            return;
        }
        self.active_hit = (self.active_hit + 1) % self.search_hits.len();
        let page = self.search_hits[self.active_hit].page;
        self.jump_to_page(page);
    }

    pub fn prev_search_hit(&mut self) {
        if self.search_hits.is_empty() {
            return;
        }
        self.active_hit = if self.active_hit == 0 {
            self.search_hits.len() - 1
        } else {
            self.active_hit - 1
        };
        let page = self.search_hits[self.active_hit].page;
        self.jump_to_page(page);
    }

    /// Extracts all text spans overlapping the normalized drag selection box on `page`.
    pub fn update_selection_text(&mut self) {
        self.selected_text.clear();
        let Some((page, a, b)) = self.selection else {
            return;
        };
        let Some(spans) = self.text_pages.get(&page) else {
            return;
        };
        let min_x = a[0].min(b[0]);
        let max_x = a[0].max(b[0]);
        let min_y = a[1].min(b[1]);
        let max_y = a[1].max(b[1]);
        let mut parts = Vec::new();
        for span in spans {
            let [sx0, sy0, sx1, sy1] = span.rect_norm;
            if sx1 >= min_x && sx0 <= max_x && sy1 >= min_y && sy0 <= max_y {
                let t = span.text.trim();
                if !t.is_empty() {
                    parts.push(t);
                }
            }
        }
        self.selected_text = parts.join(" ");
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut new_text = false;
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                WorkerEvent::PasswordRequired { wrong_password } => {
                    self.load_state = PdfLoadState::PasswordRequired { wrong_password };
                }
                WorkerEvent::Loaded {
                    page_sizes,
                    doc_title,
                    outline,
                    links,
                } => {
                    self.page_sizes = page_sizes;
                    self.doc_title = doc_title;
                    self.outline = outline;
                    self.links = links;
                    self.load_state = PdfLoadState::Ready;
                    self.current_page = 0;
                    self.page_jump_text = "1".to_owned();
                    // Start extracting text in the background right away so
                    // Ctrl+F and drag-to-copy feel instant.
                    self.ensure_text_extraction();
                }
                WorkerEvent::LoadFailed(err) => {
                    self.load_state = PdfLoadState::Failed(err);
                }
                WorkerEvent::PageRendered {
                    key,
                    width,
                    height,
                    rgba,
                } => {
                    self.in_flight_pages.remove(&key);
                    if rgba.len() == width * height * 4 && width > 0 && height > 0 {
                        let image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                        let texture = ctx.load_texture(
                            format!(
                                "pdf-page-{}-{}-{}",
                                key.page, key.scale_pct, key.rotation
                            ),
                            image,
                            TextureOptions::LINEAR,
                        );
                        self.page_textures.insert(
                            key.page,
                            CachedPageTexture { key, texture },
                        );
                        self.page_lru.retain(|&p| p != key.page);
                        self.page_lru.push_back(key.page);
                        while self.page_lru.len() > MAX_PAGE_TEXTURES {
                            if let Some(evict) = self.page_lru.pop_front()
                                && evict != self.current_page
                            {
                                self.page_textures.remove(&evict);
                            }
                        }
                    }
                }
                WorkerEvent::ThumbRendered {
                    page,
                    width,
                    height,
                    rgba,
                } => {
                    self.in_flight_thumbs.remove(&page);
                    if rgba.len() == width * height * 4 && width > 0 && height > 0 {
                        let image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                        let texture = ctx.load_texture(
                            format!("pdf-thumb-{page}"),
                            image,
                            TextureOptions::LINEAR,
                        );
                        self.thumb_textures.insert(page, texture);
                        self.thumb_lru.retain(|&p| p != page);
                        self.thumb_lru.push_back(page);
                        while self.thumb_lru.len() > MAX_THUMB_TEXTURES {
                            if let Some(evict) = self.thumb_lru.pop_front() {
                                self.thumb_textures.remove(&evict);
                            }
                        }
                    }
                }
                WorkerEvent::PageTextReady { page, spans } => {
                    self.text_pages.insert(page, spans);
                    new_text = true;
                }
            }
        }
        if new_text && !self.search_query.trim().is_empty() {
            self.recompute_search();
        }
    }
}

fn pdf_worker_loop(
    path: PathBuf,
    cmd_rx: mpsc::Receiver<WorkerCommand>,
    event_tx: mpsc::Sender<WorkerEvent>,
    ctx: egui::Context,
) {
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => {
            let _ = event_tx.send(WorkerEvent::LoadFailed(format!(
                "Could not read PDF file: {e}"
            )));
            ctx.request_repaint();
            return;
        }
    };
    if meta.len() > MAX_PDF_FILE_BYTES {
        let _ = event_tx.send(WorkerEvent::LoadFailed(format!(
            "PDF exceeds the {} MiB built-in viewer limit. Open it in your external PDF app.",
            MAX_PDF_FILE_BYTES / (1024 * 1024)
        )));
        ctx.request_repaint();
        return;
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => Arc::new(b),
        Err(e) => {
            let _ = event_tx.send(WorkerEvent::LoadFailed(format!(
                "Could not open PDF file: {e}"
            )));
            ctx.request_repaint();
            return;
        }
    };

    // Loop until unlocked or shut down.
    let mut password = String::new();
    let mut tried_password = false;
    let pdf = loop {
        match Pdf::new_with_password(bytes.clone(), &password) {
            Ok(pdf) => break pdf,
            Err(LoadPdfError::Decryption(_)) => {
                let _ = event_tx.send(WorkerEvent::PasswordRequired {
                    wrong_password: tried_password,
                });
                ctx.request_repaint();
                loop {
                    match cmd_rx.recv() {
                        Ok(WorkerCommand::Unlock(pw)) => {
                            password = pw;
                            tried_password = true;
                            break;
                        }
                        Ok(WorkerCommand::Shutdown) | Err(_) => return,
                        Ok(_) => {}
                    }
                }
            }
            Err(LoadPdfError::Invalid) => {
                let _ = event_tx.send(WorkerEvent::LoadFailed(
                    "Could not parse this PDF file. Try opening it in your external PDF viewer."
                        .to_owned(),
                ));
                ctx.request_repaint();
                return;
            }
        }
    };

    let pages = pdf.pages();
    if pages.is_empty() {
        let _ = event_tx.send(WorkerEvent::LoadFailed(
            "This PDF contains no pages.".to_owned(),
        ));
        ctx.request_repaint();
        return;
    }

    let page_sizes: Vec<(f32, f32)> = pages.iter().map(|p| p.render_dimensions()).collect();
    let doc_title = pdf
        .metadata()
        .title
        .as_deref()
        .map(decode_pdf_bytes)
        .filter(|s| !s.trim().is_empty());

    // Build page object-id -> 0-based page index map for outlines & GoTo links.
    let mut page_id_map: HashMap<ObjectIdentifier, usize> = HashMap::new();
    for (idx, page) in pages.iter().enumerate() {
        if let Some(id) = page.raw().obj_id() {
            page_id_map.insert(id, idx);
        }
    }
    let outline = extract_outline(&pdf, &page_id_map);
    let links: Vec<Vec<PdfLink>> = pages
        .iter()
        .map(|p| extract_page_links(p, &page_id_map))
        .collect();

    let _ = event_tx.send(WorkerEvent::Loaded {
        page_sizes,
        doc_title,
        outline,
        links,
    });
    ctx.request_repaint();

    let render_cache = RenderCache::new();
    let interp_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();

    let mut next_text_page: Option<usize> = None;

    loop {
        // Prioritize interactive render commands over background text extraction.
        let cmd = if next_text_page.is_some() {
            match cmd_rx.try_recv() {
                Ok(c) => Some(c),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        } else {
            match cmd_rx.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            }
        };

        if let Some(cmd) = cmd {
            match cmd {
                WorkerCommand::Shutdown => return,
                WorkerCommand::Unlock(_) => {}
                WorkerCommand::ExtractAllText => {
                    if next_text_page.is_none() {
                        next_text_page = Some(0);
                    }
                }
                WorkerCommand::RenderPage {
                    page,
                    scale_pct,
                    rotation,
                } => {
                    if let Some(pdf_page) = pages.get(page) {
                        let scale = f32::from(scale_pct) / 100.0;
                        if let Some((w, h, rgba)) = render_page_rgba(
                            pdf_page,
                            &render_cache,
                            &interp_settings,
                            &render_settings,
                            scale,
                            rotation,
                        ) {
                            let _ = event_tx.send(WorkerEvent::PageRendered {
                                key: RenderKey {
                                    page,
                                    scale_pct,
                                    rotation,
                                },
                                width: w,
                                height: h,
                                rgba,
                            });
                            ctx.request_repaint();
                        }
                    }
                }
                WorkerCommand::RenderThumb { page } => {
                    if let Some(pdf_page) = pages.get(page) {
                        let (pw, _) = pdf_page.render_dimensions();
                        let scale = (160.0 / pw.max(1.0)).clamp(0.1, 1.0);
                        if let Some((w, h, rgba)) = render_page_rgba(
                            pdf_page,
                            &render_cache,
                            &interp_settings,
                            &render_settings,
                            scale,
                            0,
                        ) {
                            let _ = event_tx.send(WorkerEvent::ThumbRendered {
                                page,
                                width: w,
                                height: h,
                                rgba,
                            });
                            ctx.request_repaint();
                        }
                    }
                }
            }
        } else if let Some(p_idx) = next_text_page {
            if let Some(pdf_page) = pages.get(p_idx) {
                let spans = extract_page_text(pdf_page, &interp_settings);
                let _ = event_tx.send(WorkerEvent::PageTextReady {
                    page: p_idx,
                    spans,
                });
                ctx.request_repaint();
            }
            if p_idx + 1 < pages.len() {
                next_text_page = Some(p_idx + 1);
            } else {
                next_text_page = None;
            }
        }
    }
}

/// Renders one `hayro` PDF page into straight RGBA bytes with strict OOM bounds
/// and clockwise `rotation` (`0 / 90 / 180 / 270`).
fn render_page_rgba<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interp_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    requested_scale: f32,
    rotation: u16,
) -> Option<(usize, usize, Vec<u8>)> {
    let (base_w, base_h) = page.render_dimensions();
    if base_w <= 0.0 || base_h <= 0.0 {
        return None;
    }
    let mut scale = requested_scale.clamp(0.1, 4.5);
    let max_side_scale = (MAX_RENDER_SIDE as f32) / base_w.max(base_h);
    scale = scale.min(max_side_scale);
    let pixels = (base_w * scale) as f64 * (base_h * scale) as f64;
    if pixels > MAX_RENDER_PIXELS as f64 {
        scale *= ((MAX_RENDER_PIXELS as f64) / pixels).sqrt() as f32;
    }
    let w = (base_w * scale).round().clamp(1.0, MAX_RENDER_SIDE as f32) as u16;
    let h = (base_h * scale).round().clamp(1.0, MAX_RENDER_SIDE as f32) as u16;
    let x_scale = f32::from(w) / base_w;
    let y_scale = f32::from(h) / base_h;

    let pixmap = hayro::render(
        page,
        cache,
        interp_settings,
        render_settings,
        &PixmapSettings {
            x_scale,
            y_scale,
            bg_color: WHITE,
        },
    );
    let pw = pixmap.width() as usize;
    let ph = pixmap.height() as usize;
    let raw = pixmap.data_as_u8_slice();
    if raw.len() != pw * ph * 4 {
        return None;
    }
    Some(rotate_rgba(raw, pw, ph, rotation))
}

fn rotate_rgba(src: &[u8], w: usize, h: usize, rotation: u16) -> (usize, usize, Vec<u8>) {
    match rotation % 360 {
        90 => {
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let si = (y * w + x) * 4;
                    let dx = h - 1 - y;
                    let dy = x;
                    let di = (dy * h + dx) * 4;
                    out[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
            (h, w, out)
        }
        180 => {
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let si = (y * w + x) * 4;
                    let dx = w - 1 - x;
                    let dy = h - 1 - y;
                    let di = (dy * w + dx) * 4;
                    out[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
            (w, h, out)
        }
        270 => {
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let si = (y * w + x) * 4;
                    let dx = y;
                    let dy = w - 1 - x;
                    let di = (dy * h + dx) * 4;
                    out[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
            (h, w, out)
        }
        _ => (w, h, src.to_vec()),
    }
}

/// Renders page 1 of a local PDF file to a compact JPEG thumbnail and returns
/// `(jpeg_bytes, page_count)` for inline WhatsApp document preview cards and
/// outgoing PDF metadata.
pub fn render_first_page_jpeg(path: &Path, max_width: u32) -> Option<(Vec<u8>, u32)> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_PDF_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    render_first_page_jpeg_from_bytes(bytes, max_width)
}

/// Same as [`render_first_page_jpeg`] from an in-memory PDF buffer (also used by tests).
pub fn render_first_page_jpeg_from_bytes(bytes: Vec<u8>, max_width: u32) -> Option<(Vec<u8>, u32)> {
    let pdf = Pdf::new(Arc::new(bytes)).ok()?;
    let pages = pdf.pages();
    let page = pages.first()?;
    let count = pages.len().min(u32::MAX as usize) as u32;
    let (pw, _ph) = page.render_dimensions();
    let scale = (max_width.clamp(64, 640) as f32 / pw.max(1.0)).clamp(0.1, 2.0);
    let cache = RenderCache::new();
    let (w, h, rgba) = render_page_rgba(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        scale,
        0,
    )?;
    // Convert RGBA -> RGB for compact JPEG encoding.
    let mut rgb = Vec::with_capacity(w * h * 3);
    for px in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82);
    encoder
        .encode(&rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some((jpeg, count))
}

/// Computes the deterministic disk cache path for a locally rendered PDF page-1 thumbnail.
pub fn pdf_thumb_cache_path(cache_dir: &Path, pdf_path: &Path) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(pdf_path.to_string_lossy().as_bytes());
    if let Ok(meta) = std::fs::metadata(pdf_path) {
        hasher.update(meta.len().to_le_bytes());
    }
    let hash: String = hasher
        .finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();
    cache_dir.join("pdf_thumbs").join(format!("{hash}.jpg"))
}

/// Returns an existing cached PDF page-1 thumbnail path on disk, if present.
pub fn existing_pdf_thumb(cache_dir: &Path, pdf_path: &Path) -> Option<PathBuf> {
    let path = pdf_thumb_cache_path(cache_dir, pdf_path);
    path.is_file().then_some(path)
}

/// Generates and stores the PDF page-1 JPEG thumbnail in `cache_dir/pdf_thumbs/`
/// if not already present. Safe to call on a background thread.
pub fn ensure_pdf_thumb_on_disk(cache_dir: &Path, pdf_path: &Path) -> Option<PathBuf> {
    let dest = pdf_thumb_cache_path(cache_dir, pdf_path);
    if dest.is_file() {
        return Some(dest);
    }
    let (jpeg, _pages) = render_first_page_jpeg(pdf_path, 360)?;
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = dest.with_extension("jpg.tmp");
    if std::fs::write(&tmp, &jpeg).is_ok() {
        let _ = std::fs::rename(&tmp, &dest);
    }
    dest.is_file().then_some(dest)
}

// ---------------------------------------------------------------------------
// Text layer extraction via custom hayro_interpret::Device
// ---------------------------------------------------------------------------

struct TextExtractor {
    page_w: f64,
    page_h: f64,
    spans: Vec<PdfTextSpan>,
}

impl TextExtractor {
    fn new(page_w: f32, page_h: f32) -> Self {
        Self {
            page_w: f64::from(page_w).max(1.0),
            page_h: f64::from(page_h).max(1.0),
            spans: Vec::new(),
        }
    }
}

impl<'a> Device<'a> for TextExtractor {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        _: &DrawMode,
    ) {
        let mut text = String::new();
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for glyph in glyph_run.glyphs() {
            let Some(u) = glyph.as_unicode() else {
                continue;
            };
            match u {
                hayro_interpret::hayro_cmap::BfString::Char(c) => text.push(c),
                hayro_interpret::hayro_cmap::BfString::String(s) => text.push_str(&s),
            }
            let xform = props.transform * glyph.transform();
            let adv = 0.6;
            // In PDF glyph space (scaled by font matrix), baseline is y=0 and ascent ~0.9.
            let p0 = xform * Point::new(0.0, 0.0);
            let p1 = xform * Point::new(adv, 0.0);
            let p2 = xform * Point::new(0.0, 0.9);
            let p3 = xform * Point::new(adv, 0.9);
            for p in [p0, p1, p2, p3] {
                if p.x.is_finite() && p.y.is_finite() {
                    min_x = min_x.min(p.x);
                    max_x = max_x.max(p.x);
                    min_y = min_y.min(p.y);
                    max_y = max_y.max(p.y);
                }
            }
        }

        if text.trim().is_empty() || !min_x.is_finite() || !max_x.is_finite() {
            return;
        }
        let x0 = (min_x / self.page_w).clamp(0.0, 1.0) as f32;
        let y0 = (min_y / self.page_h).clamp(0.0, 1.0) as f32;
        let x1 = (max_x / self.page_w).clamp(0.0, 1.0) as f32;
        let y1 = (max_y / self.page_h).clamp(0.0, 1.0) as f32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        // Merge consecutive runs on roughly the same horizontal baseline for cleaner search/selection.
        if let Some(prev) = self.spans.last_mut() {
            let same_line = (prev.rect_norm[1] - y0).abs() < 0.015
                && (prev.rect_norm[3] - y1).abs() < 0.015;
            let gap = x0 - prev.rect_norm[2];
            if same_line && (-0.01..=0.03).contains(&gap) {
                if gap > 0.004 && !prev.text.ends_with(' ') && !text.starts_with(' ') {
                    prev.text.push(' ');
                }
                prev.text.push_str(&text);
                prev.rect_norm[0] = prev.rect_norm[0].min(x0);
                prev.rect_norm[1] = prev.rect_norm[1].min(y0);
                prev.rect_norm[2] = prev.rect_norm[2].max(x1);
                prev.rect_norm[3] = prev.rect_norm[3].max(y1);
                return;
            }
        }
        self.spans.push(PdfTextSpan {
            text,
            rect_norm: [x0, y0, x1, y1],
        });
    }
}

fn extract_page_text<'a>(
    page: &'a Page<'a>,
    interp_settings: &InterpreterSettings,
) -> Vec<PdfTextSpan> {
    let (w, h) = page.render_dimensions();
    let transform = page.initial_transform(true).to_kurbo();
    let target = Rect::new(0.0, 0.0, f64::from(w), f64::from(h));
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        transform,
        target,
        &cache,
        page.xref(),
        interp_settings.clone(),
    );
    let mut extractor = TextExtractor::new(w, h);
    interpret_page(page, &mut ctx, &mut extractor);
    extractor.spans
}

// ---------------------------------------------------------------------------
// Outline (Table of Contents) & Link Annotation extraction
// ---------------------------------------------------------------------------

fn decode_pdf_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Ok(utf8) = std::str::from_utf8(bytes) {
        utf8.to_owned()
    } else {
        bytes.iter().map(|&b| char::from(b)).collect()
    }
}

fn resolve_dest_page(
    dict: &Dict<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Option<usize> {
    if let Some(arr) = dict.get::<Array<'_>>(b"Dest")
        && let Some(idx) = dest_array_to_page(&arr, page_id_map)
    {
        return Some(idx);
    }
    if let Some(action) = dict.get::<Dict<'_>>(b"A")
        && let Some(arr) = action.get::<Array<'_>>(b"D")
        && let Some(idx) = dest_array_to_page(&arr, page_id_map)
    {
        return Some(idx);
    }
    None
}

fn dest_array_to_page(
    arr: &Array<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Option<usize> {
    let first = arr.raw_iter().next()?;
    match first {
        MaybeRef::Ref(r) => page_id_map.get(&ObjectIdentifier::from(r)).copied(),
        MaybeRef::NotRef(Object::Number(n)) => {
            let n = n.as_i64();
            (n >= 0).then_some(n as usize)
        }
        _ => None,
    }
}

fn extract_outline(
    pdf: &Pdf,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Vec<PdfOutlineItem> {
    let mut items = Vec::new();
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return items;
    };
    let Some(outlines) = catalog.get::<Dict<'_>>(b"Outlines") else {
        return items;
    };
    let Some(first) = outlines.get::<Dict<'_>>(b"First") else {
        return items;
    };
    let mut visited = HashSet::new();
    walk_outline(first, 0, page_id_map, &mut visited, &mut items);
    items
}

fn walk_outline<'a>(
    start: Dict<'a>,
    depth: usize,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
    visited: &mut HashSet<ObjectIdentifier>,
    out: &mut Vec<PdfOutlineItem>,
) {
    let mut current = Some(start);
    while let Some(node) = current {
        if out.len() >= MAX_OUTLINE_ITEMS || depth > 12 {
            break;
        }
        if let Some(id) = node.obj_id()
            && !visited.insert(id)
        {
            break;
        }
        if let Some(title) = node.get::<PdfString<'_>>(b"Title") {
            let title = decode_pdf_bytes(title.as_bytes()).trim().to_owned();
            if !title.is_empty() {
                let page = resolve_dest_page(&node, page_id_map);
                out.push(PdfOutlineItem { title, depth, page });
            }
        }
        if let Some(child) = node.get::<Dict<'_>>(b"First") {
            walk_outline(child, depth + 1, page_id_map, visited, out);
        }
        current = node.get::<Dict<'_>>(b"Next");
    }
}

fn extract_page_links(
    page: &Page<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Vec<PdfLink> {
    let mut links = Vec::new();
    let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") else {
        return links;
    };
    let (pw, ph) = page.render_dimensions();
    let transform: Affine = page.initial_transform(true).to_kurbo();
    for annot in annots.iter::<Dict<'_>>() {
        if annot.get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Link") {
            continue;
        }
        let Some(rect) = annot.get::<PdfRect>(b"Rect") else {
            continue;
        };
        let target = if let Some(action) = annot.get::<Dict<'_>>(b"A")
            && let Some(uri) = action.get::<PdfString<'_>>(b"URI")
        {
            let url = decode_pdf_bytes(uri.as_bytes()).trim().to_owned();
            if url.starts_with("http://") || url.starts_with("https://") {
                Some(PdfLinkTarget::Uri(url))
            } else {
                None
            }
        } else {
            resolve_dest_page(&annot, page_id_map).map(PdfLinkTarget::Page)
        };
        let Some(target) = target else {
            continue;
        };
        let p0 = transform * Point::new(rect.x0, rect.y0);
        let p1 = transform * Point::new(rect.x1, rect.y1);
        let x0 = (p0.x.min(p1.x) / f64::from(pw).max(1.0)).clamp(0.0, 1.0) as f32;
        let y0 = (p0.y.min(p1.y) / f64::from(ph).max(1.0)).clamp(0.0, 1.0) as f32;
        let x1 = (p0.x.max(p1.x) / f64::from(pw).max(1.0)).clamp(0.0, 1.0) as f32;
        let y1 = (p0.y.max(p1.y) / f64::from(ph).max(1.0)).clamp(0.0, 1.0) as f32;
        if x1 > x0 && y1 > y0 {
            links.push(PdfLink {
                rect_norm: [x0, y0, x1, y1],
                target,
            });
        }
    }
    links
}

// ---------------------------------------------------------------------------
// Read-only Text/Code & ZIP archive quick previews
// ---------------------------------------------------------------------------

fn load_text_preview(path: &Path) -> ViewerContent {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return ViewerContent::Error(format!("Could not read file: {e}")),
    };
    let mut buf = Vec::new();
    let mut limited = (&mut file).take((MAX_TEXT_PREVIEW_BYTES + 1) as u64);
    if let Err(e) = limited.read_to_end(&mut buf) {
        return ViewerContent::Error(format!("Could not read file: {e}"));
    }
    let truncated = buf.len() > MAX_TEXT_PREVIEW_BYTES;
    if truncated {
        buf.truncate(MAX_TEXT_PREVIEW_BYTES);
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let line_count = text.lines().count().max(1);
    ViewerContent::Text {
        text,
        truncated,
        search_open: false,
        search_query: String::new(),
        line_count,
    }
}

fn load_zip_preview(path: &Path) -> ViewerContent {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return ViewerContent::Error(format!("Could not open archive: {e}")),
    };
    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => return ViewerContent::Error(format!("Could not inspect ZIP archive: {e}")),
    };
    let total_entries = archive.len();
    let truncated = total_entries > MAX_ZIP_PREVIEW_ENTRIES;
    let take = total_entries.min(MAX_ZIP_PREVIEW_ENTRIES);
    let mut entries = Vec::with_capacity(take);
    let mut total_uncompressed = 0u64;
    for i in 0..take {
        if let Ok(entry) = archive.by_index_raw(i) {
            let size = entry.size();
            total_uncompressed = total_uncompressed.saturating_add(size);
            entries.push(ZipPreviewEntry {
                name: entry.name().map(|n| n.into_owned()).unwrap_or_default(),
                size,
                compressed_size: entry.compressed_size(),
                is_dir: entry.is_dir(),
            });
        }
    }
    ViewerContent::Zip {
        entries,
        total_uncompressed,
        truncated,
        filter: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal valid 1-page PDF containing the text "Hello ZapFast PDF".
    fn sample_pdf_bytes() -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();

        let objs: &[&[u8]] = &[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
            b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
            b"5 0 obj\n<< /Length 48 >>\nstream\nBT /F1 18 Tf 24 340 Td (Hello ZapFast PDF) Tj ET\nendstream\nendobj\n",
        ];
        for obj in objs {
            offsets.push(pdf.len());
            pdf.extend_from_slice(obj);
        }
        let xref_pos = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn classifies_file_categories_and_previewable_extensions() {
        assert_eq!(
            FileCategory::classify("report.PDF", "application/pdf"),
            FileCategory::Pdf
        );
        assert_eq!(
            FileCategory::classify("budget.xlsx", ""),
            FileCategory::Spreadsheet
        );
        assert_eq!(
            FileCategory::classify("bundle.zip", ""),
            FileCategory::Archive
        );
        assert_eq!(
            FileCategory::classify("notes.md", "text/markdown"),
            FileCategory::CodeText
        );
        assert!(is_pdf_path(Path::new("contract.pdf")));
        assert!(is_quick_previewable(Path::new("README.md")));
        assert!(is_quick_previewable(Path::new("archive.zip")));
        assert!(!is_quick_previewable(Path::new("installer.exe")));
    }

    #[test]
    fn renders_sample_pdf_thumbnail_and_extracts_searchable_text() {
        let bytes = sample_pdf_bytes();
        let (jpeg, pages) =
            render_first_page_jpeg_from_bytes(bytes.clone(), 240).expect("render page 1 jpeg");
        assert_eq!(pages, 1);
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));

        let pdf = Pdf::new(Arc::new(bytes)).expect("parse pdf");
        let page = &pdf.pages()[0];
        let spans = extract_page_text(page, &InterpreterSettings::default());
        let joined: String = spans.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
        assert!(
            joined.contains("Hello") && joined.contains("ZapFast"),
            "unexpected extracted text: {joined:?}"
        );
    }

    #[test]
    fn rotate_rgba_preserves_dimensions_and_pixels() {
        let src = vec![
            1, 0, 0, 255, 2, 0, 0, 255, // row 0: [1, 2]
            3, 0, 0, 255, 4, 0, 0, 255, // row 1: [3, 4]
        ];
        let (w90, h90, r90) = rotate_rgba(&src, 2, 2, 90);
        assert_eq!((w90, h90), (2, 2));
        // 90 deg CW: top row becomes [3, 1]
        assert_eq!(r90[0], 3);
        assert_eq!(r90[4], 1);
        let (_, _, r180) = rotate_rgba(&src, 2, 2, 180);
        assert_eq!(r180[0], 4);
    }

    #[test]
    fn text_and_zip_quick_previews_handle_files_safely() {
        let dir = tempfile::tempdir().unwrap();
        let txt = dir.path().join("notes.md");
        std::fs::write(&txt, "# Title\nHello world").unwrap();
        match load_text_preview(&txt) {
            ViewerContent::Text {
                text,
                truncated,
                line_count,
                ..
            } => {
                assert!(!truncated);
                assert_eq!(line_count, 2);
                assert!(text.contains("Hello world"));
            }
            _ => panic!("expected text preview"),
        }

        let zip_path = dir.path().join("sample.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("folder/hello.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zw, b"abc123").unwrap();
            zw.finish().unwrap();
        }
        match load_zip_preview(&zip_path) {
            ViewerContent::Zip {
                entries,
                total_uncompressed,
                truncated,
                ..
            } => {
                assert!(!truncated);
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].name, "folder/hello.txt");
                assert_eq!(total_uncompressed, 6);
            }
            _ => panic!("expected zip preview"),
        }
    }
}

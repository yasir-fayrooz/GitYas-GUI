//! Preview of image and document files in the diff viewer.
//!
//! * Images (PNG, JPEG, PSD, TGA, DDS, EXR, SVG, Blender / Unreal thumbnails, …, see [`crate::preview`]): both
//!   versions side by side (2-up), a swipe between them, one faded over the other (onion skin), or the pixels that
//!   changed lit up (difference). Wheel to zoom at the pointer, drag to pan, double-click for fit / 100 %.
//! * Markdown: the rendered document, before, after or both side by side. The text diff stays one click
//!   away (the header's Preview / Code toggle).
//!
//! The file's two sides are loaded raw ([`gityas_engine::Engine::file_sides`]) and decoded off the UI thread;
//! textures are made on the first frame that shows them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Color32, Pos2, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui, Vec2};
use egui_phosphor::regular as icon;
use gityas_core::diff::{FileSides, SideContent};
use gityas_core::{GitYasError, RepoId};

use crate::app::{DiffRequest, GitYasApp};
use crate::bridge::TaskKey;
use crate::preview::compare::{self, Comparison};
use crate::preview::{self as decode, Decoded, MAX_PREVIEW_BYTES, PreviewKind};
use crate::theme::Palette;

pub const TASK_PREVIEW: TaskKey = "diff-preview";

const TOOLBAR_HEIGHT: f32 = 30.0;
const STATUS_HEIGHT: f32 = 24.0;
const MIN_ZOOM: f32 = 1.0 / 64.0;
const MAX_ZOOM: f32 = 64.0;
/// Space kept around a fitted image.
const FIT_MARGIN: f32 = 16.0;
/// Width of a checkerboard square (screen points).
const CHECKER: f32 = 8.0;

/// How two versions of an image are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareMode {
    #[default]
    TwoUp,
    Swipe,
    Onion,
    Difference,
}

impl CompareMode {
    const ALL: [(CompareMode, &'static str, &'static str); 4] = [
        (CompareMode::TwoUp, "2-up", "Before and after side by side"),
        (CompareMode::Swipe, "Swipe", "Drag the divider right to wipe from before to after"),
        (CompareMode::Onion, "Onion skin", "Fade after over before"),
        (CompareMode::Difference, "Difference", "Light up the pixels that changed"),
    ];
}

/// What shows behind transparent pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backdrop {
    #[default]
    Checker,
    Dark,
    Light,
}

/// Which version of a document is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DocSide {
    Before,
    #[default]
    After,
    Both,
}

/// One version of the file.
#[derive(Debug, Clone)]
pub enum Side<T> {
    /// The file doesn't exist on this side (added / deleted).
    Missing,
    TooLarge(u64),
    Failed(String),
    Ready {
        value: T,
        bytes: u64,
    },
}

impl<T> Side<T> {
    fn ready(&self) -> Option<&T> {
        match self {
            Side::Ready { value, .. } => Some(value),
            _ => None,
        }
    }

    fn exists(&self) -> bool {
        !matches!(self, Side::Missing)
    }
}

/// Both versions, decoded.
#[derive(Debug)]
pub enum Content {
    Image {
        old: Side<Decoded>,
        new: Side<Decoded>,
        comparison: Option<Comparison>,
    },
    Document {
        old: Side<String>,
        new: Side<String>,
    },
}

/// Textures of the loaded images (made on the UI thread the first time they are shown).
struct Textures {
    /// The `Content` they were made from.
    of: usize,
    old: Option<TextureHandle>,
    new: Option<TextureHandle>,
    diff: Option<TextureHandle>,
}

/// Zoom and pan of the image views (shared by both panes of 2-up).
#[derive(Debug, Clone, Copy, Default)]
struct View {
    /// `None` = fit to the window.
    zoom: Option<f32>,
    pan: Vec2,
}

/// Per-tab preview state. View choices (compare mode, onion opacity, swipe position, backdrop, document side)
/// carry over from file to file; zoom and pan start fitted for each file.
pub struct PreviewTab {
    request: Option<DiffRequest>,
    generation: u64,
    pub loading: bool,
    pub content: Option<Arc<Content>>,
    pub error: Option<String>,
    /// "Load anyway" cap, per side.
    limit: Option<u64>,
    textures: Option<Textures>,
    checker: Option<TextureHandle>,
    view: View,
    pub mode: CompareMode,
    pub onion: f32,
    pub swipe: f32,
    pub backdrop: Backdrop,
    pub doc_side: DocSide,
    markdown: Option<egui_commonmark::CommonMarkCache>,
}

impl Default for PreviewTab {
    fn default() -> Self {
        Self {
            request: None,
            generation: 0,
            loading: false,
            content: None,
            error: None,
            limit: None,
            textures: None,
            checker: None,
            view: View::default(),
            mode: CompareMode::default(),
            onion: 0.5,
            swipe: 0.5,
            backdrop: Backdrop::default(),
            doc_side: DocSide::default(),
            markdown: None,
        }
    }
}

impl PreviewTab {
    /// The preview of `request` is shown: forget another file's.
    fn reset_for(&mut self, request: &DiffRequest) {
        if self.request.as_ref() == Some(request) {
            return;
        }
        self.request = Some(request.clone());
        self.generation += 1;
        self.loading = false;
        self.content = None;
        self.error = None;
        self.limit = None;
        self.textures = None;
        self.view = View::default();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAct {
    LoadAnyway,
    Retry,
}

// ---- Loading -----------------------------------------------------------------------------------------------

/// Starts loading the preview of `request` into the active tab, if its file has one. The current preview stays
/// visible until the result arrives (a re-fetch after the file changed on disk).
pub fn fetch(app: &mut GitYasApp, request: &DiffRequest) {
    let Some(kind) = PreviewKind::of(&request.file.path) else { return };
    let Some(repo) = app.store.active.clone() else { return };
    let tab = app.tabs.entry(repo.clone()).or_default();
    let pv = &mut tab.diff.preview;
    pv.reset_for(request);
    pv.generation += 1;
    pv.loading = true;
    let generation = pv.generation;
    let limit = pv.limit.unwrap_or(MAX_PREVIEW_BYTES);
    let target = request.target.clone();
    let file = request.file.clone();
    app.bridge.run(
        TASK_PREVIEW,
        move |engine| async move {
            let paths = (file.old_path.clone().unwrap_or_else(|| file.path.clone()), file.path.clone());
            let sides = engine.file_sides(target, file, limit).await?;
            tokio::task::spawn_blocking(move || Arc::new(build(kind, &paths.0, &paths.1, sides)))
                .await
                .map_err(|e| GitYasError::Other(format!("preview failed: {e}")))
        },
        move |app, result| loaded(app, &repo, generation, result),
    );
}

fn loaded(app: &mut GitYasApp, repo: &RepoId, generation: u64, result: gityas_core::Result<Arc<Content>>) {
    let active = app.store.active.as_ref() == Some(repo);
    let Some(tab) = app.tabs.get_mut(repo) else { return };
    let pv = &mut tab.diff.preview;
    if pv.generation != generation {
        return;
    }
    pv.loading = false;
    if !active {
        pv.request = None;
        return;
    }
    match result {
        Ok(content) => {
            pv.content = Some(content);
            pv.error = None;
        }
        Err(err) => {
            pv.content = None;
            pv.error = Some(err.to_string());
        }
    }
}

/// Decodes both sides (called off the UI thread).
fn build(kind: PreviewKind, old_path: &Path, new_path: &Path, sides: FileSides) -> Content {
    fn side<T>(content: &SideContent, f: impl FnOnce(&[u8]) -> Result<T, String>) -> Side<T> {
        match content {
            SideContent::Missing => Side::Missing,
            SideContent::TooLarge { bytes } => Side::TooLarge(*bytes),
            SideContent::Bytes(bytes) => match f(bytes) {
                Ok(value) => Side::Ready {
                    value,
                    bytes: bytes.len() as u64,
                },
                Err(err) => Side::Failed(err),
            },
        }
    }
    match kind {
        PreviewKind::Image { .. } => {
            let old = side(&sides.old, |b| decode::decode_image(old_path, b));
            let new = side(&sides.new, |b| decode::decode_image(new_path, b));
            let comparison = match (old.ready(), new.ready()) {
                (Some(a), Some(b)) => Some(compare::compare(&a.pixels, &b.pixels)),
                _ => None,
            };
            Content::Image { old, new, comparison }
        }
        PreviewKind::Markdown => Content::Document {
            old: side(&sides.old, |b| Ok(String::from_utf8_lossy(b).into_owned())),
            new: side(&sides.new, |b| Ok(String::from_utf8_lossy(b).into_owned())),
        },
    }
}

/// Makes sure the active tab's preview belongs to `request` (loading it when it does not).
pub fn ensure(app: &mut GitYasApp, request: &DiffRequest) {
    if PreviewKind::of(&request.file.path).is_none() {
        return;
    }
    let stale = app.tab().is_none_or(|t| t.diff.preview.request.as_ref() != Some(request));
    if stale {
        fetch(app, request);
    }
}

pub fn apply(app: &mut GitYasApp, request: &DiffRequest, act: PreviewAct) {
    match act {
        PreviewAct::LoadAnyway => {
            if let Some(tab) = app.tab_mut() {
                tab.diff.preview.limit = Some(u64::MAX);
            }
            fetch(app, request);
        }
        PreviewAct::Retry => fetch(app, request),
    }
}

// ---- View --------------------------------------------------------------------------------------------------

/// The preview body. `base_uri` is where relative links and images of a document resolve (`file://…/`), when
/// they can (the working tree).
pub fn body(ui: &mut Ui, p: &Palette, pv: &mut PreviewTab, base_uri: Option<&str>, acts: &mut Vec<PreviewAct>) {
    if let Some(err) = &pv.error {
        super::panel(ui, p, icon::WARNING, "Could not load the preview", Some(err), |ui| {
            if ui.button("Retry").clicked() {
                acts.push(PreviewAct::Retry);
            }
        });
        return;
    }
    let Some(content) = pv.content.clone() else {
        ui.vertical_centered(|ui| {
            ui.add_space(40.0);
            ui.add(egui::Spinner::new());
            ui.label(RichText::new("Loading preview…").color(p.text_muted));
        });
        return;
    };
    match &*content {
        Content::Image { old, new, comparison } => {
            let too_large = [old, new].iter().find_map(|s| match s {
                Side::TooLarge(bytes) => Some(*bytes),
                _ => None,
            });
            if let Some(bytes) = too_large {
                large_panel(ui, p, bytes, acts);
                return;
            }
            image_view(ui, p, pv, &content, old, new, comparison.as_ref());
        }
        Content::Document { old, new } => {
            let too_large = [old, new].iter().find_map(|s| match s {
                Side::TooLarge(bytes) => Some(*bytes),
                _ => None,
            });
            if let Some(bytes) = too_large {
                large_panel(ui, p, bytes, acts);
                return;
            }
            document_view(ui, p, pv, old, new, base_uri);
        }
    }
}

fn large_panel(ui: &mut Ui, p: &Palette, bytes: u64, acts: &mut Vec<PreviewAct>) {
    let title = format!("File too large to preview ({})", super::human_bytes(bytes));
    super::panel(
        ui,
        p,
        icon::IMAGE,
        &title,
        Some("Large files are not loaded by default to keep the app responsive."),
        |ui| {
            if ui.button("Load anyway").clicked() {
                acts.push(PreviewAct::LoadAnyway);
            }
        },
    );
}

/// A row of toggle buttons (left to right); returns the clicked value.
fn segmented<T: Copy + PartialEq>(ui: &mut Ui, current: T, items: &[(T, &str, &str)]) -> Option<T> {
    let mut picked = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (value, label, tip) in items {
            let resp = ui.add(egui::Button::selectable(current == *value, *label)).on_hover_text(*tip);
            if resp.clicked() && current != *value {
                picked = Some(*value);
            }
        }
    });
    picked
}

/// The toolbar strip above the preview.
fn toolbar(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), TOOLBAR_HEIGHT), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.bg_graph_alt);
    ui.painter()
        .hline(rect.x_range(), rect.bottom() - 0.5, egui::Stroke::new(1.0, p.border));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(10.0, 3.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        add,
    );
}

// ---- Images ------------------------------------------------------------------------------------------------

/// Where the images go on screen: a frame (the larger image's size, scaled) centred in `canvas` plus the pan.
#[derive(Debug, Clone, Copy)]
struct Placement {
    zoom: f32,
    frame: Rect,
}

impl Placement {
    fn new(canvas: Rect, frame: [u32; 2], view: View) -> Self {
        let zoom = view.zoom.unwrap_or_else(|| fit_zoom(canvas.size(), frame));
        let size = Vec2::new(frame[0] as f32, frame[1] as f32) * zoom;
        let centre = canvas.center() + view.pan;
        // Whole points, so pixels stay crisp at whole zooms.
        let min = (centre - size / 2.0).round();
        Self {
            zoom,
            frame: Rect::from_min_size(min, size),
        }
    }

    /// Screen rect of an image of `size` pixels, centred in the frame.
    fn image(&self, frame: [u32; 2], size: [u32; 2]) -> Rect {
        let at = compare::centred(frame, size);
        let min = self.frame.min + Vec2::new(at[0] as f32, at[1] as f32) * self.zoom;
        Rect::from_min_size(min, Vec2::new(size[0] as f32, size[1] as f32) * self.zoom)
    }
}

/// Zoom that fits `frame` in `canvas`: shrinks large images; small ones grow by whole steps (sharp pixel art),
/// at most 16×.
fn fit_zoom(canvas: Vec2, frame: [u32; 2]) -> f32 {
    let avail = (canvas - Vec2::splat(FIT_MARGIN * 2.0)).max(Vec2::splat(16.0));
    let fit = (avail.x / frame[0].max(1) as f32).min(avail.y / frame[1].max(1) as f32);
    if fit >= 1.0 { fit.floor().min(16.0) } else { fit }
}

fn size_of(d: &Decoded) -> [u32; 2] {
    [d.pixels.width, d.pixels.height]
}

fn texture(ctx: &egui::Context, name: &str, d: &decode::Pixels) -> TextureHandle {
    let options = TextureOptions {
        magnification: egui::TextureFilter::Nearest,
        minification: egui::TextureFilter::Linear,
        wrap_mode: egui::TextureWrapMode::ClampToEdge,
        mipmap_mode: Some(egui::TextureFilter::Linear),
    };
    ctx.load_texture(name, d.to_color_image(), options)
}

fn checker_texture(ctx: &egui::Context) -> TextureHandle {
    let (a, b) = (Color32::from_gray(0x6a), Color32::from_gray(0x55));
    let image = egui::ColorImage::new([2, 2], vec![a, b, b, a]);
    let options = TextureOptions {
        magnification: egui::TextureFilter::Nearest,
        minification: egui::TextureFilter::Nearest,
        wrap_mode: egui::TextureWrapMode::Repeat,
        mipmap_mode: None,
    };
    ctx.load_texture("preview-checker", image, options)
}

/// The backdrop behind an image at `rect`, clipped to `clip`.
fn paint_backdrop(painter: &egui::Painter, backdrop: Backdrop, checker: &TextureHandle, rect: Rect) {
    match backdrop {
        Backdrop::Checker => {
            let uv = Rect::from_min_max(
                Pos2::ZERO,
                Pos2::new(rect.width() / (CHECKER * 2.0), rect.height() / (CHECKER * 2.0)),
            );
            painter.image(checker.id(), rect, uv, Color32::WHITE);
        }
        Backdrop::Dark => {
            painter.rect_filled(rect, 0.0, Color32::from_gray(0x1e));
        }
        Backdrop::Light => {
            painter.rect_filled(rect, 0.0, Color32::from_gray(0xf4));
        }
    }
}

fn paint_image(painter: &egui::Painter, tex: &TextureHandle, rect: Rect, tint: Color32) {
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    painter.image(tex.id(), rect, uv, tint);
}

/// A small label chip ("Before", "After") at `pos`.
fn chip(painter: &egui::Painter, p: &Palette, pos: Pos2, text: &str, align: egui::Align2, color: Color32) {
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(11.5), color);
    let rect = align.anchor_size(pos, galley.size() + Vec2::new(12.0, 6.0));
    painter.rect_filled(rect, 4.0, p.bg_toolbar.gamma_multiply(0.92));
    painter.rect_stroke(rect, 4.0, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
    painter.galley(rect.min + Vec2::new(6.0, 3.0), galley, color);
}

#[allow(clippy::too_many_arguments)]
fn image_view(
    ui: &mut Ui,
    p: &Palette,
    pv: &mut PreviewTab,
    content: &Arc<Content>,
    old: &Side<Decoded>,
    new: &Side<Decoded>,
    comparison: Option<&Comparison>,
) {
    let ctx = ui.ctx().clone();
    // Textures for this content.
    let key = Arc::as_ptr(content) as usize;
    if pv.textures.as_ref().is_none_or(|t| t.of != key) {
        pv.textures = Some(Textures {
            of: key,
            old: old.ready().map(|d| texture(&ctx, "preview-old", &d.pixels)),
            new: new.ready().map(|d| texture(&ctx, "preview-new", &d.pixels)),
            diff: comparison.map(|c| texture(&ctx, "preview-diff", &c.pixels)),
        });
    }
    let checker = pv.checker.get_or_insert_with(|| checker_texture(&ctx)).clone();
    let Some(tex) = pv.textures.as_ref() else { return };
    let (tex_old, tex_new, tex_diff) = (tex.old.clone(), tex.new.clone(), tex.diff.clone());

    let both = old.ready().is_some() && new.ready().is_some();
    // Both exist but one failed: show them side by side (the failed one explains itself).
    let mode = if both { pv.mode } else { CompareMode::TwoUp };
    let frame = match (old.ready(), new.ready()) {
        (Some(a), Some(b)) => [a.pixels.width.max(b.pixels.width), a.pixels.height.max(b.pixels.height)],
        (Some(a), None) => size_of(a),
        (None, Some(b)) => size_of(b),
        (None, None) => [1, 1],
    };

    // Toolbar.
    let mut view = pv.view;
    let canvas_size = {
        let avail = ui.available_size();
        Vec2::new(avail.x, (avail.y - TOOLBAR_HEIGHT - STATUS_HEIGHT).max(40.0))
    };
    let shown_zoom = view.zoom.unwrap_or_else(|| {
        let canvas = if mode == CompareMode::TwoUp && old.exists() && new.exists() {
            Vec2::new(canvas_size.x / 2.0, canvas_size.y)
        } else {
            canvas_size
        };
        fit_zoom(canvas, frame)
    });
    toolbar(ui, p, |ui| {
        if both && let Some(m) = segmented(ui, mode, &CompareMode::ALL) {
            pv.mode = m;
        } else if !old.exists() || !new.exists() {
            let (text, color) = if new.exists() { ("Added", p.green) } else { ("Deleted", p.red) };
            ui.label(RichText::new(text).small().strong().color(color));
        }
        match mode {
            CompareMode::Onion => {
                ui.add_space(12.0);
                ui.label(RichText::new("Before").small().color(p.text_muted));
                ui.spacing_mut().slider_width = 140.0;
                ui.add(egui::Slider::new(&mut pv.onion, 0.0..=1.0).show_value(false))
                    .on_hover_text("Opacity of the after image");
                ui.label(RichText::new("After").small().color(p.text_muted));
            }
            CompareMode::Difference => {
                if let Some(c) = comparison {
                    ui.add_space(12.0);
                    let text = if c.changed == 0 {
                        "No pixels changed".to_string()
                    } else {
                        format!(
                            "{} of {} pixels changed ({:.2} %)",
                            thousands(c.changed),
                            thousands(c.total),
                            c.percent()
                        )
                    };
                    let color = if c.changed == 0 { p.green } else { p.text };
                    ui.label(RichText::new(text).small().color(color));
                }
            }
            CompareMode::TwoUp | CompareMode::Swipe => {}
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let backdrops = [
                (Backdrop::Light, icon::SUN, "Light backdrop"),
                (Backdrop::Dark, icon::MOON, "Dark backdrop"),
                (Backdrop::Checker, icon::CHECKERBOARD, "Checkerboard backdrop (shows transparency)"),
            ];
            for (b, glyph, tip) in backdrops {
                if ui
                    .add(egui::Button::selectable(pv.backdrop == b, glyph))
                    .on_hover_text(tip)
                    .clicked()
                {
                    pv.backdrop = b;
                }
            }
            ui.add_space(10.0);
            if ui
                .add(egui::Button::selectable(view.zoom == Some(1.0), "1:1"))
                .on_hover_text("Actual size (double-click the image to switch)")
                .clicked()
            {
                view = View {
                    zoom: Some(1.0),
                    pan: Vec2::ZERO,
                };
            }
            if ui
                .add(egui::Button::selectable(view.zoom.is_none(), "Fit"))
                .on_hover_text("Fit to the window")
                .clicked()
            {
                view = View::default();
            }
            if crate::ui::icon_button(ui, icon::MAGNIFYING_GLASS_PLUS, "Zoom in (mouse wheel)").clicked() {
                view.zoom = Some(step_zoom(shown_zoom, true));
            }
            ui.label(RichText::new(format!("{:.0} %", shown_zoom * 100.0)).small().color(p.text_muted));
            if crate::ui::icon_button(ui, icon::MAGNIFYING_GLASS_MINUS, "Zoom out (mouse wheel)").clicked() {
                view.zoom = Some(step_zoom(shown_zoom, false));
            }
        });
    });

    // Canvas.
    let canvas = Rect::from_min_size(ui.cursor().min, canvas_size);
    let resp = ui.allocate_rect(canvas, Sense::click_and_drag());
    let painter = ui.painter_at(canvas);
    painter.rect_filled(canvas, 0.0, p.bg_graph);

    // Panes: two for 2-up when both sides exist, else one.
    let two_up = mode == CompareMode::TwoUp && old.exists() && new.exists();
    let panes: Vec<Rect> = if two_up {
        let half = canvas.width() / 2.0;
        vec![
            Rect::from_min_size(canvas.min, Vec2::new(half, canvas.height())),
            Rect::from_min_size(canvas.min + Vec2::new(half, 0.0), Vec2::new(half, canvas.height())),
        ]
    } else {
        vec![canvas]
    };

    // Swipe divider (drawn and dragged on top of the canvas).
    let place = Placement::new(panes[0], frame, view);
    let mut swipe_drag = false;
    if mode == CompareMode::Swipe {
        let x = place.frame.left() + pv.swipe * place.frame.width();
        let handle = Rect::from_center_size(Pos2::new(x, canvas.center().y), Vec2::new(14.0, canvas.height()));
        let h = ui.interact(handle, ui.id().with("preview-swipe"), Sense::drag());
        if h.hovered() || h.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if h.dragged()
            && let Some(pos) = h.interact_pointer_pos()
            && place.frame.width() > 0.0
        {
            pv.swipe = ((pos.x - place.frame.left()) / place.frame.width()).clamp(0.0, 1.0);
            swipe_drag = true;
        }
    }

    // Zoom (wheel / pinch, at the pointer) and pan (drag).
    if let Some(pointer) = resp.hover_pos() {
        let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
        let factor = pinch * (scroll / 200.0).exp();
        if (factor - 1.0).abs() > 1e-4 {
            let pane = panes.iter().find(|r| r.contains(pointer)).copied().unwrap_or(canvas);
            let placed = Placement::new(pane, frame, view);
            let zoom = (placed.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
            let centre = pane.center() + view.pan;
            let new_centre = pointer - (pointer - centre) * (zoom / placed.zoom);
            view = View {
                zoom: Some(zoom),
                pan: new_centre - pane.center(),
            };
        }
    }
    if resp.dragged() && !swipe_drag {
        if view.zoom.is_none() {
            view.zoom = Some(Placement::new(panes[0], frame, view).zoom);
        }
        view.pan += resp.drag_delta();
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    if resp.double_clicked() {
        view = if view.zoom.is_none() {
            View {
                zoom: Some(1.0),
                pan: Vec2::ZERO,
            }
        } else {
            View::default()
        };
    }
    pv.view = view;

    // Paint.
    let backdrop = pv.backdrop;
    let label = |side: &Side<Decoded>, before: bool| -> String {
        let name = if before { "Before" } else { "After" };
        match side {
            Side::Missing if before => "Added".into(),
            Side::Missing => "Deleted".into(),
            _ => name.into(),
        }
    };
    match mode {
        CompareMode::TwoUp => {
            let sides: Vec<(&Side<Decoded>, Option<&TextureHandle>, bool)> = if two_up {
                vec![(old, tex_old.as_ref(), true), (new, tex_new.as_ref(), false)]
            } else if new.exists() {
                vec![(new, tex_new.as_ref(), false)]
            } else {
                vec![(old, tex_old.as_ref(), true)]
            };
            for (pane, (side, tex, before)) in panes.iter().zip(sides) {
                let painter = ui.painter_at(*pane);
                let place = Placement::new(*pane, frame, view);
                match (side, tex) {
                    (Side::Ready { value, .. }, Some(tex)) => {
                        let rect = place.image(frame, size_of(value));
                        paint_backdrop(&painter, backdrop, &checker, rect);
                        paint_image(&painter, tex, rect, Color32::WHITE);
                    }
                    (Side::Failed(err), _) => {
                        painter.text(
                            pane.center(),
                            egui::Align2::CENTER_CENTER,
                            format!("{}  {err}", icon::WARNING),
                            egui::FontId::proportional(13.0),
                            p.orange,
                        );
                    }
                    _ => {}
                }
                if two_up {
                    let color = if matches!(side, Side::Missing) { p.text_muted } else { p.text };
                    chip(
                        &painter,
                        p,
                        pane.left_top() + Vec2::new(10.0, 10.0),
                        &label(side, before),
                        egui::Align2::LEFT_TOP,
                        color,
                    );
                }
            }
            if two_up {
                painter.vline(canvas.center().x, canvas.y_range(), egui::Stroke::new(1.0, p.border));
            }
        }
        CompareMode::Swipe => {
            if let (Some(a), Some(b), Some(ta), Some(tb)) = (old.ready(), new.ready(), &tex_old, &tex_new) {
                // After is left of the divider and Before right of it, so dragging right wipes from before to after.
                let x = place.frame.left() + pv.swipe * place.frame.width();
                let left = Rect::from_min_max(canvas.min, Pos2::new(x, canvas.max.y));
                let right = Rect::from_min_max(Pos2::new(x, canvas.min.y), canvas.max);
                let (ra, rb) = (place.image(frame, size_of(a)), place.image(frame, size_of(b)));
                let pb = ui.painter_at(left);
                paint_backdrop(&pb, backdrop, &checker, rb);
                paint_image(&pb, tb, rb, Color32::WHITE);
                let pa = ui.painter_at(right);
                paint_backdrop(&pa, backdrop, &checker, ra);
                paint_image(&pa, ta, ra, Color32::WHITE);
                painter.vline(x, canvas.y_range(), egui::Stroke::new(2.0, p.accent));
                let knob = Pos2::new(x, canvas.center().y);
                painter.circle(knob, 11.0, p.accent, egui::Stroke::new(1.5, Color32::WHITE));
                painter.text(
                    knob,
                    egui::Align2::CENTER_CENTER,
                    icon::ARROWS_LEFT_RIGHT,
                    egui::FontId::proportional(13.0),
                    Color32::WHITE,
                );
                // Each label sits on its own half, and goes once that half is too narrow to show it.
                const LABEL_ROOM: f32 = 80.0;
                if left.width() > LABEL_ROOM {
                    chip(
                        &painter,
                        p,
                        canvas.left_top() + Vec2::new(10.0, 10.0),
                        "After",
                        egui::Align2::LEFT_TOP,
                        p.text,
                    );
                }
                if right.width() > LABEL_ROOM {
                    chip(
                        &painter,
                        p,
                        canvas.right_top() + Vec2::new(-10.0, 10.0),
                        "Before",
                        egui::Align2::RIGHT_TOP,
                        p.text,
                    );
                }
            }
        }
        CompareMode::Onion => {
            if let (Some(a), Some(b), Some(ta), Some(tb)) = (old.ready(), new.ready(), &tex_old, &tex_new) {
                let (ra, rb) = (place.image(frame, size_of(a)), place.image(frame, size_of(b)));
                paint_backdrop(&painter, backdrop, &checker, ra.union(rb));
                paint_image(&painter, ta, ra, Color32::WHITE.gamma_multiply(1.0 - pv.onion.powf(3.0)));
                paint_image(&painter, tb, rb, Color32::WHITE.gamma_multiply(pv.onion));
                let text = format!("After at {:.0} %", pv.onion * 100.0);
                chip(
                    &painter,
                    p,
                    canvas.left_top() + Vec2::new(10.0, 10.0),
                    &text,
                    egui::Align2::LEFT_TOP,
                    p.text,
                );
            }
        }
        CompareMode::Difference => {
            if let (Some(c), Some(td)) = (comparison, &tex_diff) {
                let rect = place.frame;
                paint_image(&painter, td, rect, Color32::WHITE);
                if let Some([x, y, w, h]) = c.bounds {
                    // Outline the changed area so a few changed pixels are easy to find.
                    let min = rect.min + Vec2::new(x as f32, y as f32) * place.zoom;
                    let r = Rect::from_min_size(min, Vec2::new(w as f32, h as f32) * place.zoom).expand(3.0);
                    painter.rect_stroke(r, 2.0, egui::Stroke::new(1.0, p.accent), egui::StrokeKind::Outside);
                }
            }
        }
    }

    // Status line: what each side is.
    let (status, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), STATUS_HEIGHT), Sense::hover());
    ui.painter().rect_filled(status, 0.0, p.bg_toolbar);
    ui.painter()
        .hline(status.x_range(), status.top() + 0.5, egui::Stroke::new(1.0, p.border));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(status.shrink2(Vec2::new(10.0, 2.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            for (side, name) in [(old, "Before"), (new, "After")] {
                if !side.exists() {
                    continue;
                }
                ui.label(RichText::new(name).small().strong().color(p.text_muted));
                ui.label(RichText::new(describe(side)).small().color(p.text_muted));
                ui.add_space(16.0);
            }
        },
    );
}

/// "512 × 256 · PNG · RGBA 8-bit · 34.2 KB".
fn describe(side: &Side<Decoded>) -> String {
    match side {
        Side::Missing => String::new(),
        Side::TooLarge(bytes) => format!("too large ({})", super::human_bytes(*bytes)),
        Side::Failed(err) => err.clone(),
        Side::Ready { value, bytes } => {
            let [w, h] = value.original_size;
            let mut text = format!("{w} × {h} · {} · {}", value.info, super::human_bytes(*bytes));
            if [value.pixels.width, value.pixels.height] != value.original_size {
                text.push_str(&format!(" · shown at {} × {}", value.pixels.width, value.pixels.height));
            }
            text
        }
    }
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The next zoom step: whole steps above 100 %, halving / doubling below.
fn step_zoom(zoom: f32, zoom_in: bool) -> f32 {
    let next = match (zoom >= 1.0, zoom_in) {
        (true, true) => zoom.floor() + 1.0,
        (true, false) if zoom.fract() > 0.0 => zoom.floor(),
        (true, false) if zoom > 1.0 => zoom - 1.0,
        (true, false) => 0.5,
        (false, true) => (zoom * 2.0).min(1.0),
        (false, false) => zoom / 2.0,
    };
    next.clamp(MIN_ZOOM, MAX_ZOOM)
}

// ---- Documents ---------------------------------------------------------------------------------------------

fn document_view(ui: &mut Ui, p: &Palette, pv: &mut PreviewTab, old: &Side<String>, new: &Side<String>, base_uri: Option<&str>) {
    let both = old.exists() && new.exists();
    let side = if both {
        pv.doc_side
    } else if new.exists() {
        DocSide::After
    } else {
        DocSide::Before
    };
    toolbar(ui, p, |ui| {
        if both
            && let Some(s) = segmented(
                ui,
                side,
                &[
                    (DocSide::Before, "Before", "The old version"),
                    (DocSide::After, "After", "The new version"),
                    (DocSide::Both, "Side by side", "Both versions"),
                ],
            )
        {
            pv.doc_side = s;
        } else if !both {
            let text = if new.exists() { "Added" } else { "Deleted" };
            ui.label(RichText::new(text).small().strong().color(p.text_muted));
        }
    });
    let cache = pv.markdown.get_or_insert_with(egui_commonmark::CommonMarkCache::default);
    let panes: Vec<(&Side<String>, &str)> = match side {
        DocSide::Before => vec![(old, "before")],
        DocSide::After => vec![(new, "after")],
        DocSide::Both => vec![(old, "before"), (new, "after")],
    };
    let area = ui.available_rect_before_wrap();
    let width = area.width() / panes.len() as f32;
    for (i, (side, id)) in panes.iter().enumerate() {
        let rect = Rect::from_min_size(area.min + Vec2::new(width * i as f32, 0.0), Vec2::new(width, area.height()));
        if i > 0 {
            ui.painter().vline(rect.left(), rect.y_range(), egui::Stroke::new(1.0, p.border));
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(("doc", *id)), |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("doc-scroll", *id))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // A readable measure, centred.
                    let measure = ui.available_width().min(860.0);
                    let margin = ((ui.available_width() - measure) / 2.0).max(0.0);
                    ui.horizontal(|ui| {
                        ui.add_space(margin.max(16.0));
                        ui.vertical(|ui| {
                            ui.set_max_width(measure - 32.0);
                            // Document sizes: headings scale between Body and Heading (h1 = Heading).
                            let styles = &mut ui.style_mut().text_styles;
                            styles.insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
                            styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(28.0));
                            ui.style_mut().spacing.item_spacing.y = 6.0;
                            ui.add_space(12.0);
                            match side {
                                Side::Ready { value, .. } => {
                                    let mut viewer = egui_commonmark::CommonMarkViewer::new();
                                    if let Some(base) = base_uri {
                                        viewer = viewer.default_implicit_uri_scheme(base);
                                    }
                                    viewer.show(ui, cache, value);
                                }
                                Side::Failed(err) => {
                                    ui.label(RichText::new(err).color(p.orange));
                                }
                                Side::Missing | Side::TooLarge(_) => {}
                            }
                            ui.add_space(24.0);
                        });
                    });
                });
        });
    }
    ui.advance_cursor_after_rect(area);
}

/// `file://` URI of the folder holding `path` in the working tree `workdir`, with a trailing slash.
pub fn base_uri(workdir: &Path, path: &Path) -> String {
    let dir: PathBuf = workdir.join(path.parent().unwrap_or(Path::new("")));
    let mut s = dir.to_string_lossy().replace('\\', "/");
    if !s.ends_with('/') {
        s.push('/');
    }
    format!("file://{s}")
}

/// Tests: shows `old` / `new` (the file's bytes) as the preview of `request` without loading it.
#[cfg(test)]
pub(super) fn inject(pv: &mut PreviewTab, request: &DiffRequest, old: Option<&[u8]>, new: Option<&[u8]>) {
    let kind = PreviewKind::of(&request.file.path).expect("previewable");
    let side = |b: Option<&[u8]>| b.map_or(SideContent::Missing, |b| SideContent::Bytes(Arc::from(b)));
    pv.reset_for(request);
    pv.content = Some(Arc::new(build(
        kind,
        &request.file.path,
        &request.file.path,
        FileSides {
            old: side(old),
            new: side(new),
        },
    )));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_shrinks_large_and_grows_small_by_whole_steps() {
        let canvas = Vec2::new(432.0, 232.0);
        assert!((fit_zoom(canvas, [800, 400]) - 0.5).abs() < 1e-6);
        assert_eq!(fit_zoom(canvas, [32, 32]), 6.0);
        assert_eq!(fit_zoom(canvas, [4, 4]), 16.0);
    }

    #[test]
    fn zoom_steps() {
        assert_eq!(step_zoom(1.0, true), 2.0);
        assert_eq!(step_zoom(2.5, false), 2.0);
        assert_eq!(step_zoom(2.0, false), 1.0);
        assert_eq!(step_zoom(1.0, false), 0.5);
        assert_eq!(step_zoom(0.3, true), 0.6);
        assert_eq!(step_zoom(0.75, true), 1.0);
    }

    #[test]
    fn placement_centres_smaller_images() {
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 100.0));
        let view = View {
            zoom: Some(2.0),
            pan: Vec2::ZERO,
        };
        let place = Placement::new(canvas, [40, 20], view);
        assert_eq!(place.frame, Rect::from_min_size(Pos2::new(60.0, 30.0), Vec2::new(80.0, 40.0)));
        assert_eq!(
            place.image([40, 20], [20, 10]),
            Rect::from_min_size(Pos2::new(80.0, 40.0), Vec2::new(40.0, 20.0))
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(12), "12");
        assert_eq!(base_uri(Path::new("/repo"), Path::new("docs/README.md")), "file:///repo/docs/");
        assert_eq!(base_uri(Path::new("/repo"), Path::new("README.md")), "file:///repo/");
    }
}

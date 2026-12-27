//! Screens. One module per area:
//!
//! | module | contents |
//! |---|---|
//! | `repos` | tab bar, repository picker, add / clone dialog, welcome screen |
//! | `history` | commit graph, refs sidebar, commit / stash details, branch / tag dialogs |
//! | `worktree` | WIP panel: staged / unstaged / conflicted files, commit box, stash dialog |
//! | `diff` | diff viewer (Hunk / Inline / Split) |
//! | `merge` | merge-conflict editor |
//! | `settings` | settings page (credentials, signature, appearance) |
//! | `remote` | fetch / pull / push / merge / abort, banner, remote progress |
//! | `side`, `context_bar`, `git_actions`, `status_bar`, this file | layout that calls into the modules above (`side`: the pinned Changes panel and the right-hand drawer; `context_bar`: the profile switcher, the git actions and the Settings gear; `git_actions`: Fetch / Pull / Push / Stash / Pop) |
//! | `splash`, `changelog`, `markdown` | update splash screen, What's new dialog and its Markdown renderer |
//! | `profiles` | profile switcher, New / Rename profile dialogs, switching the engine to another profile |
//! | `busy` | loading overlay that blocks the window while a big operation runs |
//! | `speed` | speed mode | compact always-on-top keyboard panel (stage / commit / push / branches / stash / tag) |

pub mod busy;
pub mod changelog;
pub mod context_bar;
pub mod diff;
pub mod git_actions;
pub mod history;
pub mod markdown;
pub mod merge;
pub mod profiles;
pub mod remote;
pub mod repos;
pub mod settings;
pub mod side;
pub mod speed;
pub mod splash;
pub mod status_bar;
pub mod worktree;

use egui::{Align2, Color32, FontId, Key, KeyboardShortcut, Modifiers, Response, RichText, Sense, Ui, Vec2};
use egui_phosphor::regular as icon;
use gityas_core::AppEvent;
use gityas_core::models::DeltaChange;

use crate::app::GitYasApp;
use crate::theme;

/// Lets each screen react to an engine event after the store applied it (re-fetch a diff, drop a stale
/// selection, close a dialog, ...).
pub fn on_event(app: &mut GitYasApp, event: &AppEvent) {
    repos::on_event(app, event);
    history::on_event(app, event);
    worktree::on_event(app, event);
    diff::on_event(app, event);
    merge::on_event(app, event);
    settings::on_event(app, event);
    remote::on_event(app, event);
    side::on_event(app, event);
    speed::on_event(app, event);
}

/// Modal dialogs and popups owned by the screen modules (drawn after the main layout).
pub fn show_dialogs(ctx: &egui::Context, app: &mut GitYasApp) {
    repos::show_dialogs(ctx, app);
    history::show_dialogs(ctx, app);
    worktree::show_dialogs(ctx, app);
    settings::show_dialogs(ctx, app);
    remote::show_dialogs(ctx, app);
    changelog::show_dialog(ctx, app);
    profiles::show_dialogs(ctx, app);
}

pub const fn cmd(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND, key)
}

pub const fn cmd_shift(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), key)
}

/// Global shortcuts. View-local keys (Cmd+F, J/K, Esc, Cmd+Enter) are handled by the views.
pub fn shortcuts(ctx: &egui::Context, app: &mut GitYasApp) {
    let pressed = |s: KeyboardShortcut| ctx.input_mut(|i| i.consume_shortcut(&s));
    if pressed(cmd(Key::T)) {
        repos::open_picker(app);
    }
    if pressed(cmd(Key::O)) {
        repos::open_add_dialog(app, repos::AddTab::Local);
    }
    if pressed(cmd(Key::Comma)) {
        settings::open(app, settings::Page::Credentials);
    }
    if !app.store.started || app.store.fatal.is_some() {
        return;
    }
    if pressed(cmd(Key::W)) {
        repos::close_active_tab(app);
    }
    let digits = [
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
        Key::Num6,
        Key::Num7,
        Key::Num8,
        Key::Num9,
    ];
    for (i, key) in digits.into_iter().enumerate() {
        if pressed(cmd(key)) {
            repos::switch_to_index(app, i);
        }
    }
    if pressed(KeyboardShortcut::new(Modifiers::CTRL, Key::Tab)) {
        repos::switch_relative(app, 1);
    }
    if pressed(KeyboardShortcut::new(Modifiers::CTRL.plus(Modifiers::SHIFT), Key::Tab)) {
        repos::switch_relative(app, -1);
    }
    if app.store.repo.is_none() {
        return;
    }
    if pressed(cmd_shift(Key::F)) {
        remote::fetch_all(app);
    }
    if pressed(cmd_shift(Key::L)) {
        remote::pull_current(app);
    }
    if pressed(cmd_shift(Key::P)) {
        remote::push_current(app);
    }
    if pressed(cmd(Key::B)) {
        history::open_create_branch(app, None);
    }
}

/// Central area before `Engine::start` finished (replaces the old splashscreen), or the fatal startup error.
pub fn loading_frame(ui: &mut Ui, app: &GitYasApp) {
    let p = theme::pal(ui);
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(p.bg_graph))
        .show(ui, |ui| {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    ui.label(RichText::new(icon::GIT_BRANCH).size(48.0).color(p.accent));
                    ui.add_space(8.0);
                    match &app.store.fatal {
                        Some(message) => {
                            ui.label(RichText::new("GitYas could not start").heading().color(p.red));
                            ui.add(egui::Label::new(RichText::new(message).color(p.text_muted)).wrap());
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new());
                                ui.label(RichText::new("Starting GitYas…").color(p.text_muted));
                            });
                        }
                    }
                });
            });
        });
}

// ---- Shared widgets ---------------------------------------------------------------------------------------------
// Small helpers every screen uses. Add new shared widgets here only via a `shared:` commit (see the brief).

pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

/// Circular avatar with initials, coloured deterministically from the name.
pub fn avatar(ui: &mut Ui, name: &str, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_avatar(ui.painter(), theme::pal(ui), rect.center(), size / 2.0, name, None);
    resp
}

pub fn paint_avatar(painter: &egui::Painter, p: &theme::Palette, center: egui::Pos2, radius: f32, name: &str, ring: Option<Color32>) {
    let hash = name.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
    let fill = p.lane(hash).gamma_multiply(0.75);
    painter.circle_filled(center, radius, fill);
    if let Some(ring) = ring {
        painter.circle_stroke(center, radius, egui::Stroke::new(2.0, ring));
    }
    painter.text(
        center,
        Align2::CENTER_CENTER,
        initials(name),
        FontId::proportional(radius * 0.9),
        Color32::WHITE,
    );
}

/// Icon and colour for a change type.
pub fn change_icon(p: &theme::Palette, change: DeltaChange) -> (&'static str, Color32) {
    match change {
        DeltaChange::Added | DeltaChange::Untracked | DeltaChange::Copied => (icon::PLUS, p.green),
        DeltaChange::Modified => (icon::PENCIL_SIMPLE, p.orange),
        DeltaChange::Deleted => (icon::MINUS, p.red),
        DeltaChange::Renamed => (icon::ARROW_RIGHT, p.accent),
        DeltaChange::Typechange => (icon::SWAP, p.orange),
        DeltaChange::Conflicted => (icon::WARNING, p.orange),
        DeltaChange::Ignored | DeltaChange::Unreadable => (icon::QUESTION, p.text_muted),
    }
}

/// Text colour that reads on `fill`: white on deep fills, near-black on light / pastel ones (the dark theme's accent
/// and lane colours).
pub fn text_on(fill: Color32) -> Color32 {
    let lum = 0.2126 * f32::from(fill.r()) + 0.7152 * f32::from(fill.g()) + 0.0722 * f32::from(fill.b());
    if lum > 150.0 {
        Color32::from_rgb(0x12, 0x14, 0x1a)
    } else {
        Color32::WHITE
    }
}

/// Small rounded button filled with a solid colour (e.g. "Save").
/// Disabled: a translucent fill in the dark theme; in the light theme a translucent fill under white text is
/// unreadable, so it becomes a neutral grey button with faint text.
pub fn solid_button(ui: &mut Ui, text: &str, fill: Color32, enabled: bool) -> Response {
    let p = theme::pal(ui);
    let (fill, text_color) = match (enabled, p.dark) {
        (true, _) => (fill, text_on(fill)),
        (false, true) => (fill.gamma_multiply(0.35), Color32::WHITE.gamma_multiply(0.7)),
        (false, false) => (p.bg_hover, p.text_faint),
    };
    let button = egui::Button::new(RichText::new(text).color(text_color).strong())
        .fill(fill)
        .corner_radius(6);
    ui.add_enabled(enabled, button)
}

/// Quiet button: a light tint of `color` with `color` text (section actions such as "Stage all changes").
pub fn tinted_button(ui: &mut Ui, text: &str, color: Color32, enabled: bool) -> Response {
    let p = theme::pal(ui);
    let (fill, text_color) = if enabled {
        (color.gamma_multiply(if p.dark { 0.16 } else { 0.12 }), color)
    } else {
        (p.bg_hover.gamma_multiply(0.6), p.text_faint)
    };
    let button = egui::Button::new(RichText::new(text).color(text_color).size(12.0).strong())
        .fill(fill)
        .stroke(egui::Stroke::NONE)
        .corner_radius(6);
    ui.add_enabled(enabled, button)
}

/// Frameless icon-only button (always has a tooltip).
pub fn icon_button(ui: &mut Ui, glyph: &str, tooltip: &str) -> Response {
    ui.add(egui::Button::new(RichText::new(glyph).size(15.0)).frame(false))
        .on_hover_text(tooltip)
}

/// Clickable widgets that are not button-like (diff lines, graph rows) and keep the default cursor this frame.
#[derive(Clone, Default)]
struct PlainCursor(Vec<egui::Id>);

/// Opts `resp` out of [`pointer_cursor`] for this frame.
pub fn plain_cursor(resp: &Response) {
    resp.ctx
        .data_mut(|d| d.get_temp_mut_or_default::<PlainCursor>(egui::Id::NULL).0.push(resp.id));
}

/// End of frame: a pointing hand over anything enabled and clickable (buttons, file rows, pills, tabs) that set no
/// cursor of its own. Covers the custom-painted rows too, which egui's `Visuals::interact_cursor` does not.
pub fn pointer_cursor(ctx: &egui::Context) {
    let plain = ctx.data_mut(|d| std::mem::take(&mut d.get_temp_mut_or_default::<PlainCursor>(egui::Id::NULL).0));
    if ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::new(MIDDLE_PANNING))) == Some(true) {
        ctx.set_cursor_icon(egui::CursorIcon::AllScroll);
        return;
    }
    if ctx.output(|o| o.cursor_icon) != egui::CursorIcon::Default || ctx.dragged_id().is_some() {
        return;
    }
    let hovered: Vec<egui::Id> = ctx.interaction_snapshot(|i| i.hovered.iter().copied().collect());
    let clickable = hovered.into_iter().filter(|id| !plain.contains(id)).any(|id| {
        // An area's own response (popup / menu background, "click to bring to front") is not a button.
        ctx.read_response(id)
            .is_some_and(|r| r.enabled() && r.sense.senses_click() && r.id != r.layer_id.id)
    });
    if clickable {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// Temp-data key: a middle-button autoscroll is running this frame.
const MIDDLE_PANNING: &str = "middle_panning";

/// Pointer distance from the anchor (points) that scrolls nothing, so a click with a slight wobble stays still.
const AUTOSCROLL_DEAD_ZONE: f32 = 10.0;
/// Scroll speed per point of distance beyond the dead zone, in points per second.
const AUTOSCROLL_SPEED: f32 = 8.0;
/// A middle press released within this distance of where it started is a click: scrolling then keeps going until the
/// next click. Moved further, it was a hold, and letting go stops.
const AUTOSCROLL_CLICK_SLOP: f32 = 6.0;

/// A running autoscroll: where it started, and whether it outlives the middle button (started by a click).
#[derive(Clone, Copy, Debug)]
struct Autoscroll {
    anchor: egui::Pos2,
    sticky: bool,
    frame: u64,
}

/// Browser-style middle-button autoscroll over `ui`'s rect. Click the middle button to drop an anchor; moving the
/// pointer away from it scrolls that way (down, up, left, right or diagonally), faster the further away it is; any
/// click or Esc stops. Holding the middle button works too: scrolling stops when it is let go.
///
/// Call it at the top of a viewer, then [`autoscroll_area`] after each of its scroll areas (or [`autoscroll_step`]
/// for a hand-made scroll): the area under the anchor scrolls, wherever the pointer has moved to since.
pub fn middle_autoscroll(ui: &Ui) {
    let ctx = ui.ctx().clone();
    let id = ui.id().with("middle_autoscroll");
    let frame = ctx.cumulative_frame_nr();
    let (middle_pressed, middle_released, any_pressed, pos, dt) = ui.input(|i| {
        (
            i.pointer.button_pressed(egui::PointerButton::Middle),
            i.pointer.button_released(egui::PointerButton::Middle),
            i.pointer.any_pressed(),
            i.pointer.latest_pos(),
            i.stable_dt.min(0.1),
        )
    });
    // Dropped when the viewer was not drawn last frame (closed or switched away).
    let mut state = ctx.data(|d| d.get_temp::<Autoscroll>(id)).filter(|s| s.frame + 1 >= frame);
    let mut swallow_press = false;
    match state.as_mut() {
        None => {
            if middle_pressed
                && ui.is_enabled()
                && let Some(p) = pos.filter(|p| ui.max_rect().contains(*p))
            {
                state = Some(Autoscroll {
                    anchor: p,
                    sticky: false,
                    frame,
                });
                swallow_press = true;
            }
        }
        Some(s) if s.sticky => {
            // The click (or key) that ends it does nothing else.
            if any_pressed || ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                state = None;
                swallow_press = any_pressed;
            }
        }
        Some(_) => {}
    }
    if let Some(s) = state.as_mut()
        && !s.sticky
        && middle_released
    {
        if pos.is_some_and(|p| p.distance(s.anchor) <= AUTOSCROLL_CLICK_SLOP) {
            s.sticky = true;
        } else {
            state = None;
        }
    }
    // egui starts a widget drag with any button, and scroll areas ignore wheel input during a drag.
    if (swallow_press || state.is_some()) && !ui.input(|i| i.pointer.primary_down() && !i.pointer.primary_pressed()) {
        ctx.stop_dragging();
    }
    let Some(mut s) = state else {
        ctx.data_mut(|d| d.remove::<Autoscroll>(id));
        return;
    };
    s.frame = frame;
    ctx.data_mut(|d| d.insert_temp(id, s));
    // The cursor is set at the end of the frame (in `pointer_cursor`), over the rows' own text cursor.
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(MIDDLE_PANNING), true));
    if let Some(p) = pos {
        let delta = autoscroll_delta(p - s.anchor, dt);
        if delta != Vec2::ZERO {
            let step = AutoscrollStep {
                anchor: s.anchor,
                delta,
                frame,
            };
            ctx.data_mut(|d| d.insert_temp(egui::Id::new(AUTOSCROLL_STEP), step));
        }
    }
    paint_autoscroll_anchor(ui, s.anchor);
    ctx.request_repaint();
}

/// Temp-data key: this frame's [`AutoscrollStep`].
const AUTOSCROLL_STEP: &str = "autoscroll_step";

/// How far the scroll area under `anchor` moves this frame.
#[derive(Clone, Copy, Debug)]
struct AutoscrollStep {
    anchor: egui::Pos2,
    delta: Vec2,
    frame: u64,
}

/// Scroll-offset change for one frame of `dt` seconds with the pointer `offset` from the anchor. Each axis scrolls on
/// its own, towards the pointer: below the anchor scrolls down (a growing offset).
fn autoscroll_delta(offset: Vec2, dt: f32) -> Vec2 {
    let axis = |d: f32| {
        let beyond = (d.abs() - AUTOSCROLL_DEAD_ZONE).max(0.0);
        d.signum() * beyond * AUTOSCROLL_SPEED * dt
    };
    Vec2::new(axis(offset.x), axis(offset.y))
}

/// This frame's autoscroll offset change for a scroll region at `rect`: `Some` while autoscrolling with the anchor
/// inside it.
pub fn autoscroll_step(ctx: &egui::Context, rect: egui::Rect) -> Option<Vec2> {
    let step = ctx.data(|d| d.get_temp::<AutoscrollStep>(egui::Id::new(AUTOSCROLL_STEP)))?;
    (step.frame == ctx.cumulative_frame_nr() && rect.contains(step.anchor)).then_some(step.delta)
}

/// Applies this frame's autoscroll to a scroll area just shown, when the anchor is inside it, along the `axes`
/// (`[horizontal, vertical]`) it scrolls. Takes effect next frame.
pub fn autoscroll_area<R>(ctx: &egui::Context, out: &egui::scroll_area::ScrollAreaOutput<R>, axes: [bool; 2]) {
    let Some(delta) = autoscroll_step(ctx, out.inner_rect) else {
        return;
    };
    let max = (out.content_size - out.inner_rect.size()).max(Vec2::ZERO);
    let mut state = out.state;
    for d in 0..2 {
        if axes[d] {
            state.offset[d] = (state.offset[d] + delta[d]).clamp(0.0, max[d]);
        }
    }
    if state.offset != out.state.offset {
        state.store(ctx, out.id);
    }
}

/// The anchor: a ring with four arrows, as browsers draw it.
fn paint_autoscroll_anchor(ui: &Ui, anchor: egui::Pos2) {
    let painter = ui
        .ctx()
        .layer_painter(egui::LayerId::new(egui::Order::Foreground, ui.id().with("autoscroll_anchor")));
    let v = ui.visuals();
    let fg = v.strong_text_color();
    painter.circle(anchor, 14.0, v.window_fill, egui::Stroke::new(1.0, v.weak_text_color()));
    painter.circle_filled(anchor, 2.0, fg);
    for dir in [Vec2::UP, Vec2::DOWN, Vec2::LEFT, Vec2::RIGHT] {
        let tip = anchor + dir * 10.0;
        let base = anchor + dir * 5.5;
        let side = dir.rot90() * 3.5;
        painter.add(egui::Shape::convex_polygon(
            vec![tip, base + side, base - side],
            fg,
            egui::Stroke::NONE,
        ));
    }
}

/// A row with right-aligned controls: `trailing` is laid out first (right to left), then `leading` gets the width
/// that is left, left to right. Truncated labels in `leading` then shrink instead of running under the controls
/// when the panel is narrow.
pub fn trailing_row(ui: &mut Ui, trailing: impl FnOnce(&mut Ui), leading: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            trailing(ui);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), leading);
        });
    });
}

/// Paints single-line text, truncated with "…" to fit `max_width`. Returns the painted rect.
pub fn paint_truncated(
    painter: &egui::Painter,
    left_center: egui::Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> egui::Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(0.0));
    let galley = painter.layout_job(job);
    let pos = left_center - egui::vec2(0.0, galley.size().y / 2.0);
    let rect = egui::Rect::from_min_size(pos, galley.size());
    painter.galley(pos, galley, color);
    rect
}

/// Local date/time of a git timestamp, e.g. "Oct 17, 2026 6:15 PM".
pub fn format_time(seconds: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(seconds, 0) {
        chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => t.format("%b %-d, %Y %-I:%M %p").to_string(),
        chrono::LocalResult::None => "—".into(),
    }
}

/// Short age of a git timestamp for timelines: "just now", "12m ago", "5h ago", "3d ago", then the date ("Oct 17",
/// with the year when it is not this year).
pub fn format_relative(seconds: i64) -> String {
    use chrono::{Datelike, TimeZone};
    let now = chrono::Local::now();
    let age = now.timestamp() - seconds;
    match age {
        i64::MIN..60 => "just now".into(),
        60..3_600 => format!("{}m ago", age / 60),
        3_600..86_400 => format!("{}h ago", age / 3_600),
        86_400..604_800 => format!("{}d ago", age / 86_400),
        _ => match chrono::Local.timestamp_opt(seconds, 0) {
            chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) if t.year() == now.year() => {
                t.format("%b %-d").to_string()
            }
            chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => t.format("%b %-d, %Y").to_string(),
            chrono::LocalResult::None => "—".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time() {
        let now = chrono::Local::now().timestamp();
        assert_eq!(format_relative(now), "just now");
        assert_eq!(format_relative(now - 120), "2m ago");
        assert_eq!(format_relative(now - 3 * 3_600), "3h ago");
        assert_eq!(format_relative(now - 2 * 86_400), "2d ago");
        assert!(format_relative(1_700_000_000).contains("2023"));
    }

    #[test]
    fn initials_and_time() {
        assert_eq!(initials("Ada  lovelace"), "AL");
        assert_eq!(initials(""), "");
        assert!(format_time(1_700_000_000).contains("2023"));
        assert_eq!(format_time(i64::MAX), "—");
    }
}

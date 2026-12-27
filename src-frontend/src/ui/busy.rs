//! Loading overlay for operations that turn out to be big (switching or merging large branches, staging thousands
//! of files, a long pull).
//!
//! How much work a command has is only known by running it, so it is detected by time: once one of [`WORK`] has run
//! longer than its delay, the window is dimmed and takes no input until it finishes. The engine runs one command at a
//! time, so anything clicked meanwhile would only queue up behind it. Quick operations never show the overlay.

use std::time::Duration;

use egui::{Color32, Event, RichText};

use crate::app::GitYasApp;
use crate::bridge::TaskKey;
use crate::theme;
use crate::ui::{diff, history, merge, remote, speed, worktree};

/// Operations on local files: noticeably slow after this long.
const LOCAL: Duration = Duration::from_millis(400);
/// Operations that mostly wait for the network: a second or two is normal and does not need the window blocked.
const NETWORK: Duration = Duration::from_secs(3);

struct Work {
    key: TaskKey,
    label: &'static str,
    delay: Duration,
}

const fn local(key: TaskKey, label: &'static str) -> Work {
    Work { key, label, delay: LOCAL }
}

const fn network(key: TaskKey, label: &'static str) -> Work {
    Work {
        key,
        label,
        delay: NETWORK,
    }
}

/// The operations that can block the window. Not listed: loading what is shown (diffs, history), opening a repository
/// (its tab says so, and another tab can be picked meanwhile) and cloning (has its own dialog with progress).
const WORK: &[Work] = &[
    local(history::actions::TASK_CHECKOUT, "Switching branch…"),
    local(remote::TASK_MERGE, "Merging…"),
    local(remote::TASK_ABORT_MERGE, "Aborting the merge…"),
    local(history::actions::TASK_RESET, "Resetting…"),
    local(history::actions::TASK_CREATE_BRANCH, "Creating branch…"),
    local(history::actions::TASK_REWORD, "Rewording commit…"),
    local(history::actions::TASK_WORKTREE, "Updating worktrees…"),
    local(history::actions::TASK_STASH, "Updating stashes…"),
    local(worktree::TASK_STASH, "Stashing changes…"),
    local(worktree::TASK_POP, "Popping stash…"),
    local(worktree::TASK_COMMIT, "Committing…"),
    local(worktree::TASK_FILES, "Updating files…"),
    local(diff::TASK_HUNK, "Updating files…"),
    local(diff::TASK_FILE, "Updating files…"),
    local(merge::TASK_SAVE, "Saving the resolved file…"),
    local(merge::TASK_ACTION, "Resolving conflict…"),
    local(speed::TASK_PROMPT, "Working…"),
    network(remote::TASK_PULL, "Pulling…"),
    network(remote::TASK_PUSH, "Pushing…"),
    network(remote::TASK_FETCH, "Fetching…"),
];

#[cfg(test)]
thread_local! {
    /// Off unless a test asks for it: on an overloaded machine any operation can pass its delay, and the overlay
    /// would drop the input of tests about something else. (Tests run the app on their own thread.)
    static ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The operation blocking the window now: the one running longest past its delay.
fn blocking(app: &GitYasApp) -> Option<&'static Work> {
    #[cfg(test)]
    if !ENABLED.get() {
        return None;
    }
    WORK.iter()
        .filter_map(|w| app.bridge.running_for(w.key).filter(|t| *t >= w.delay).map(|t| (t, w)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, w)| w)
}

/// Whether a big operation is blocking the window.
pub fn active(app: &GitYasApp) -> bool {
    blocking(app).is_some()
}

/// Top of the frame: while the window is blocked, drops keyboard input so no shortcut or dialog acts on it (the
/// overlay itself only stops the pointer).
pub fn block_keys(ctx: &egui::Context, app: &GitYasApp) {
    if active(app) {
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                !matches!(
                    e,
                    Event::Key { .. } | Event::Text(_) | Event::Ime(_) | Event::Paste(_) | Event::Cut | Event::Copy
                )
            });
        });
    }
}

/// End of the frame (over dialogs and toasts): draws the overlay, or wakes the window when it will be due.
pub fn show(ctx: &egui::Context, app: &GitYasApp) {
    let id = egui::Id::new("busy_overlay");
    let work = blocking(app);
    let opacity = ctx.animate_bool_with_time(id, work.is_some(), 0.15);
    let Some(work) = work else {
        let due = WORK
            .iter()
            .filter_map(|w| app.bridge.running_for(w.key).map(|t| w.delay.saturating_sub(t)))
            .min();
        if let Some(due) = due {
            ctx.request_repaint_after(due);
        }
        return;
    };
    let p = theme::palette(ctx);
    // The operation's own progress ("Pulling main… 45 %") when there is one.
    let progress = remote::running_progress(app);
    let label = match &progress {
        Some(progress) if progress.key == work.key => progress.label.clone(),
        _ => work.label.to_owned(),
    };
    let modal = egui::Modal::new(id)
        .backdrop_color(Color32::from_black_alpha(120).gamma_multiply(opacity))
        .frame(
            egui::Frame::new()
                .fill(p.bg_panel)
                .stroke(egui::Stroke::new(1.0, p.border))
                .corner_radius(6)
                .inner_margin(20)
                .multiply_with_opacity(opacity),
        )
        .show(ctx, |ui| {
            ui.set_opacity(opacity);
            ui.set_width(240.0_f32.min(ctx.content_rect().width() - 64.0));
            ui.vertical_centered(|ui| {
                ui.add(egui::Spinner::new().size(28.0).color(p.accent));
                ui.add_space(10.0);
                ui.add(egui::Label::new(RichText::new(label).strong()).wrap());
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new("This can take a moment.").small().color(p.text_muted)).wrap());
                // A local operation may itself be waiting for a remote one, and a commit for the repository's hooks.
                if progress.is_some() || work.key == worktree::TASK_COMMIT {
                    ui.add_space(10.0);
                    if ui.button("Cancel").clicked() {
                        remote::cancel(app);
                    }
                }
            });
        });
    // Above dialogs and toasts that appeared since.
    ctx.move_to_top(modal.response.layer_id);
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::testutil::{TestApp, temp_repo};
    use crate::ui::repos;

    /// Holds `key` for `ms`, as a slow operation would.
    fn slow(t: &mut TestApp, key: TaskKey, ms: u64) {
        t.app().bridge.run(
            key,
            move |_| async move {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                Ok(())
            },
            |_, _: gityas_core::Result<()>| {},
        );
    }

    #[test]
    fn a_long_operation_blocks_the_window_until_it_finishes() {
        ENABLED.set(true);
        let mut t = TestApp::engine();
        let (dir, _repo) = temp_repo();
        t.add_and_open(dir.path());
        slow(&mut t, history::actions::TASK_CHECKOUT, 2_000);
        t.harness.step();
        assert!(t.harness.query_by_label("Switching branch…").is_none(), "not before the delay");

        t.settle_until("overlay due", active);
        t.harness.step();
        t.harness.step();
        t.harness.get_by_label("Switching branch…");
        assert!(t.harness.query_by_label("This can take a moment.").is_some());

        // Neither shortcuts nor clicks reach the window behind it.
        t.harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::W);
        t.harness.get_by_label("Notifications").click();
        t.harness.step();
        t.harness.step();
        assert!(active(t.app()), "still running");
        assert_eq!(t.app().store.open_tabs.open.len(), 1);
        assert!(t.harness.query_by_label("No notifications").is_none());

        t.settle();
        assert!(t.harness.query_by_label("Switching branch…").is_none());
        t.harness.get_by_label("Notifications").click();
        t.harness.step();
        t.harness.step();
        assert!(t.harness.query_by_label("No notifications").is_some(), "usable again");
    }

    #[test]
    fn it_covers_an_open_dialog() {
        ENABLED.set(true);
        let mut t = TestApp::engine();
        repos::open_add_dialog(t.app(), repos::AddTab::Local);
        t.harness.step();
        slow(&mut t, worktree::TASK_FILES, 1_500);
        t.settle_until("overlay due", active);
        t.harness.step();
        t.harness.key_press(egui::Key::Escape);
        t.harness.step();
        t.harness.step();
        let top = t.harness.ctx.memory(|m| m.top_modal_layer());
        assert_eq!(top.map(|l| l.id), Some(egui::Id::new("busy_overlay")));
        t.settle();
        let top = t.harness.ctx.memory(|m| m.top_modal_layer());
        assert!(
            top.is_some_and(|l| l.id != egui::Id::new("busy_overlay")),
            "Esc did not close the dialog"
        );
    }

    #[test]
    fn network_operations_get_longer_and_loading_never_blocks() {
        ENABLED.set(true);
        let mut t = TestApp::mock();
        slow(&mut t, remote::TASK_FETCH, 900);
        slow(&mut t, diff::TASK_LOAD, 900);
        std::thread::sleep(LOCAL + Duration::from_millis(100));
        t.harness.step();
        assert!(t.app().bridge.is_running(remote::TASK_FETCH));
        assert!(!active(t.app()));
        t.settle();
    }
}

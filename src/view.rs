//! Main event loop — mirrors `mainLoop()` / `updateView()` in `view.c`.
//!
//! Routes SDL events to key handlers, keeps the program's name in the window
//! title, and drives the Vulkan render loop.

use crate::app_state::{
    AppRenderer, AppState, CommandPhase, Coordinate, History, Task, WINDOW_TITLE, WindowAction,
};
use crate::handlers;
use crate::layout::ListItem;
use crate::render;
use sdl3::event::{Event, WindowEvent};
use sdl3::keyboard::{Keycode, Mod};
use sdl3::mouse::MouseButton;
use tracing;

/// The list shows rows of the app's own: the beginner's manual (itself, a search over
/// its lines, or scroll mode reading it as one page), the keys, the timeline, the tabs,
/// the cuts and copies, or the answers to a question. They are not the
/// provider's, so a provider refresh must not rebuild them or restore the cursor
/// through them (a manual row's id is one level deep, and would replace the
/// cursor's real place in the provider's tree).
pub(crate) fn manual_on_screen(r: &AppRenderer) -> bool {
    // The two flags are only meaningful in their own modes: `manual_scroll` is
    // set when scroll mode starts and never cleared.
    match r.coordinate.base() {
        Coordinate::Manual => true,
        // A rebuild would drop what was typed to narrow these down, and move the cursor.
        Coordinate::Meta
        | Coordinate::TimelineView
        | Coordinate::TabSwitcher
        | Coordinate::Paste => true,
        // Nor are the answers to a question.
        Coordinate::ConfirmCloseTab => true,
        Coordinate::SimpleSearch | Coordinate::ExtendedSearch => r.search_in_manual,
        Coordinate::Scroll | Coordinate::ScrollSearch => r.manual_scroll,
        _ => false,
    }
}

/// What the line under the header starts with where something is typed on it. Every search
/// says the same. A line being written for a prompt is not one.
pub(crate) fn search_line_label(r: &AppRenderer) -> &'static str {
    if handlers::in_compose(r) {
        "insert: "
    } else {
        "search: "
    }
}

/// Whether the line under the header names the parent of the list. The top list has none,
/// nor has a single page (`AppRenderer::single_page`), and the manuals and the timeline are
/// lists of their own, not what the cursor's place in the tree holds.
pub(crate) fn has_parent_line(r: &AppRenderer) -> bool {
    r.current_id.depth() > r.top_depth()
        && !matches!(
            r.coordinate.base(),
            Coordinate::Manual | Coordinate::TimelineView
        )
}

/// The active provider's `tick` had news: re-read its directory and rebuild the list, with
/// the cursor on the row it was on, or the one that took its place.
pub fn refresh_after_tick(r: &mut AppRenderer) {
    // Errors are drained after the rebuild below, not here:
    // `create_list_current_layer` clears the header, so an error
    // drained first never reached the screen or the screen reader.
    // Detect whether the cursor is parked on a terminal/chat-style
    // `<input></input>` slot. Streaming output (e.g. `ls` results) shifts
    // the trailing input slot's index in the rebuilt FFON; without this
    // snap, the cursor would silently drift onto an output line.
    // The terminal/claude `+i` live input slot is an Obj; recognise it
    // only when the active provider actually exposes such a slot.
    let on_live_input_provider = matches!(
        crate::provider::get_active_provider_ref(r).map(|p| p.name()),
        Some("terminal") | Some("claude")
    );
    let was_on_input = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .and_then(|arr| {
            let idx = r.current_id.last()?;
            match arr.get(idx)? {
                sicompass_sdk::ffon::FfonElement::Str(s) if s.ends_with("<input></input>") => {
                    Some(())
                }
                sicompass_sdk::ffon::FfonElement::Obj(o)
                    if on_live_input_provider && sicompass_sdk::tags::has_input(&o.key) =>
                {
                    Some(())
                }
                _ => None,
            }
        })
        .is_some();

    let row = crate::list::CursorRow::of(r);
    r.error_message.clear();
    crate::provider::refresh_current_directory(r);
    let said = std::mem::take(&mut r.error_message);

    if was_on_input
        && let Some(arr) = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        && let Some(idx) = arr.iter().rposition(|e| match e {
            sicompass_sdk::ffon::FfonElement::Str(s) => s.ends_with("<input></input>"),
            sicompass_sdk::ffon::FfonElement::Obj(o) => {
                on_live_input_provider && sicompass_sdk::tags::has_input(&o.key)
            }
        })
    {
        r.current_id.set_last(idx);
        r.scroll_offset = -1;
    }
    // Rebuild the rendered list from the updated ffon tree — same as
    // what handlers.rs does after notify_button_pressed. Not while the
    // beginner's manual is on screen: its rows are not the provider's,
    // and rebuilding them would put the reader back on its first line.
    if !manual_on_screen(r) {
        crate::list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        if let Some(row) = row.filter(|_| !was_on_input && !is_insert_mode(r.coordinate)) {
            row.follow(r);
        }
    }
    drain_errors_after(r, said);
    r.needs_redraw = true;
}

/// The header after a refresh the provider asked for. `said` is what it had to say while
/// its list was read, which the rebuild of the list has cleared since.
fn drain_errors_after(r: &mut AppRenderer, said: String) {
    crate::events::drain_provider_errors(r);
    if r.error_message.is_empty() {
        r.error_message = said;
    }
}

/// Act on the active provider's `needs_refresh` signal: re-read its directory,
/// rebuild the list and put the cursor back on the row it was on.
///
/// Only the *active* provider's flag is read, so another provider's pending
/// signal is not cleared before the user has navigated there. Nothing happens
/// while the user types (the caret must not jump mid-typing) or while the
/// beginner's manual is on screen ([`manual_on_screen`]). The flag stays set
/// then, so the refresh runs as soon as the user is back.
pub fn drain_needs_refresh(r: &mut AppRenderer) {
    if is_insert_mode(r.coordinate) || manual_on_screen(r) {
        return;
    }
    let active_refresh = r
        .current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.needs_refresh())
        .unwrap_or(false);
    if !active_refresh {
        return;
    }
    // Save the current list-item label so we can restore the cursor after rebuild.
    let saved_label = r.current_list_item().map(|it| it.label.clone());
    let row = crate::list::CursorRow::of(r);

    // Clear flag before rebuild so a signal that arrives *during*
    // rebuild (e.g. IDLE push arriving mid-frame) is preserved.
    if let Some(i) = r.current_id.get(0)
        && let Some(p) = r.providers.get_mut(i)
    {
        p.clear_needs_refresh();
    }
    r.error_message.clear();
    crate::provider::refresh_current_directory(r);
    crate::provider::refresh_parent_row(r);
    let said = std::mem::take(&mut r.error_message);
    crate::list::create_list_current_layer(r);
    // After the rebuild, which clears the header (see the tick path).
    drain_errors_after(r, said);

    // Restore cursor to the same labelled item when possible.
    if let Some(label) = saved_label {
        if let Some(pos) = r.total_list.iter().position(|it| it.label == label) {
            if let Some(id) = r.total_list.get(pos).map(|it| it.id.clone()) {
                r.current_id = id;
                r.list_index = pos;
            }
        } else {
            r.sync_list_index_from_current_id();
            if let Some(row) = row {
                row.follow(r);
            }
        }
    } else {
        r.sync_list_index_from_current_id();
    }
    r.needs_redraw = true;
}

// Modes where the caret blinks and we need continuous redraw
pub(crate) fn is_insert_mode(c: Coordinate) -> bool {
    matches!(
        c.base(),
        Coordinate::Insert
            | Coordinate::Normal
            | Coordinate::Visual
            | Coordinate::SimpleSearch
            | Coordinate::ExtendedSearch
            | Coordinate::Command
            | Coordinate::ScrollSearch
            | Coordinate::InputSearch
            // Dashboard's interactive variant takes typed characters too;
            // without this SDL would not fire TextInput events while it owns
            // the screen. The image variant ignores text input, so always
            // enabling it in Dashboard is harmless.
            | Coordinate::Dashboard
            // The tab switcher has a type-to-filter search field (like the
            // colon command palette), so it needs SDL text input too. This only
            // enables text events — the overlay still renders as a list, not
            // element-editing (see the separate render-local `in_insert_mode`).
            | Coordinate::TabSwitcher
            // Meta mode filters its hints the same way, and the buffers too.
            | Coordinate::Meta
            | Coordinate::Paste
    )
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Pacing: draw what changed, and sleep while nothing does
// ---------------------------------------------------------------------------

/// One frame, about 60 a second, while anything happens.
const FRAME_MS: u64 = 16;
/// How long the loop keeps the frame rate after the last thing that happened.
const KEEP_PACE_MS: u64 = 1000;
/// After that, how often the providers are still asked for news while the window
/// waits for input. A plugin cannot wake the window, it answers a poll.
const IDLE_POLL_MS: u64 = 100;
/// After a longer quiet, they are asked less often.
const DEEP_IDLE_AFTER_MS: u64 = 10_000;
const DEEP_IDLE_POLL_MS: u64 = 250;
/// The window draws at least this often, so a change nothing announced still shows.
const REDRAW_AT_LEAST_MS: u64 = 1000;

/// When the main loop last saw something happen and last drew.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pace {
    pub last_activity_ms: u64,
    pub last_draw_ms: u64,
}

impl Pace {
    pub(crate) fn new(now_ms: u64) -> Self {
        Pace {
            last_activity_ms: now_ms,
            last_draw_ms: now_ms,
        }
    }

    /// How long to wait for input before the next iteration, or `None` to sleep
    /// one frame. `next_blink_ms` is when the caret blinks next, in a mode that
    /// shows one.
    pub(crate) fn idle_wait_ms(&self, now_ms: u64, next_blink_ms: Option<u64>) -> Option<u64> {
        let quiet = now_ms.saturating_sub(self.last_activity_ms);
        if quiet < KEEP_PACE_MS {
            return None;
        }
        let poll = if quiet < DEEP_IDLE_AFTER_MS {
            IDLE_POLL_MS
        } else {
            DEEP_IDLE_POLL_MS
        };
        let redraw = (self.last_draw_ms + REDRAW_AT_LEAST_MS).saturating_sub(now_ms);
        let blink = next_blink_ms.map_or(u64::MAX, |t| t.saturating_sub(now_ms));
        Some(poll.min(redraw).min(blink).max(1))
    }
}

#[cfg(test)]
mod pace_tests {
    use super::*;

    #[test]
    fn keeps_the_frame_rate_for_a_second_after_anything_happens() {
        let pace = Pace::new(1000);
        assert_eq!(pace.idle_wait_ms(1000, None), None);
        assert_eq!(pace.idle_wait_ms(1000 + KEEP_PACE_MS - 1, None), None);
    }

    #[test]
    fn then_waits_for_input_and_polls_less_often_the_longer_it_is_quiet() {
        let mut pace = Pace::new(0);
        pace.last_draw_ms = 5000;
        assert_eq!(pace.idle_wait_ms(5000, None), Some(IDLE_POLL_MS));
        pace.last_draw_ms = 20_000;
        assert_eq!(pace.idle_wait_ms(20_000, None), Some(DEEP_IDLE_POLL_MS));
    }

    #[test]
    fn wakes_for_the_least_redraw_and_the_caret_blink() {
        let mut pace = Pace::new(0);
        pace.last_draw_ms = 20_000;
        // The least redraw is 30 ms away.
        assert_eq!(
            pace.idle_wait_ms(20_000 + REDRAW_AT_LEAST_MS - 30, None),
            Some(30)
        );
        // The caret blinks in 40 ms.
        assert_eq!(pace.idle_wait_ms(20_000, Some(20_040)), Some(40));
        // Overdue: wait as little as SDL can, never 0, which would not wait at all.
        assert_eq!(pace.idle_wait_ms(20_000, Some(19_000)), Some(1));
    }
}

/// Wait before the next iteration of the main loop: one frame while something
/// happened lately (`active` says whether something did in this one), else until
/// input comes or a provider poll, a caret blink or the least redraw is due. An
/// event that ends the wait is kept in `carried` for the next iteration.
fn wait_for_next(app: &mut AppState, pace: &mut Pace, carried: &mut Option<Event>, active: bool) {
    let now = handlers::sdl_ticks();
    if active {
        pace.last_activity_ms = now;
    }
    let next_blink =
        is_insert_mode(app.renderer.coordinate).then(|| app.renderer.caret.next_toggle_ms());
    match pace.idle_wait_ms(now, next_blink) {
        None => std::thread::sleep(std::time::Duration::from_millis(FRAME_MS)),
        Some(ms) => {
            *carried = app
                .event_pump
                .wait_event_timeout(std::time::Duration::from_millis(ms));
        }
    }
}

/// Keep the screen on while a video plays in a window that shows, and let the desktop
/// blank and lock it as usual otherwise. Runs on every pass of the loop, so a pause, the
/// end, a replay and leaving the big view need nothing of their own.
fn follow_video_playback(app: &AppState) {
    let keep_on = app.video.as_ref().is_some_and(|a| a.player.is_playing())
        && !app.renderer.suspended
        && !app.window.is_minimized();
    if keep_on != app._video.is_screen_saver_enabled() {
        // It is that way already.
        return;
    }
    if keep_on {
        // The desktop may show this as the reason. SDL's own is "Playing a game".
        sdl3::hint::set(
            "SDL_SCREENSAVER_INHIBIT_ACTIVITY_NAME",
            &sicompass_sdk::localize::t("video-keeps-screen-on"),
        );
        app._video.disable_screen_saver();
    } else {
        app._video.enable_screen_saver();
    }
}

/// Run the application until the user quits.
pub fn main_loop(app: &mut AppState) {
    update_window_title(app);
    let mut was_suspended = false;
    let mut pace = Pace::new(handlers::sdl_ticks());
    let mut carried: Option<Event> = None;

    while app.running {
        // Timestamp the start of the iteration. A provider operation (notably a
        // webbrowser page load, which blocks on Chrome over CDP) can freeze this
        // loop for several seconds. While frozen we cannot service AT-SPI, so a
        // screen reader drops focus tracking on our window — after the load the
        // user's arrow keys go silent until they alt-tab away and back. We detect
        // such a long frame below and re-assert window focus to recover, doing
        // programmatically what that alt-tab does. See the end of the loop.
        let frame_start = handlers::sdl_ticks();

        follow_video_playback(app);

        // ---- Runtime maximize/restore (checkbox toggle) ---------------------
        // pending_maximized is set by a live settings change and must fire
        // every iteration.  At startup this is always None (the startup drain
        // skips "maximized"; the window builder flag covers initial state).
        if let Some(maximize) = app.renderer.pending_maximized.take() {
            if maximize {
                app.window.maximize();
            } else {
                app.window.restore();
            }
        }

        // ---- Custom titlebar window actions ---------------------------------
        // Set by the `c` controls palette or a titlebar-button click; performed
        // here because only the main loop owns the SDL window.
        if let Some(action) = app.renderer.pending_window_action.take() {
            match action {
                WindowAction::Minimize => {
                    app.window.minimize();
                }
                WindowAction::MaximizeToggle => {
                    if app.window.is_maximized() {
                        app.window.restore();
                    } else {
                        app.window.maximize();
                    }
                }
                WindowAction::Close => {
                    app.running = false;
                }
            }
        }

        // ---- First-iteration startup: wait for AT-SPI, then show window -----
        // The window is created hidden (render.rs) with the correct maximized
        // state already baked into the window builder flags.  We defer show()
        // so AccessKit can register with AT-SPI on Linux before the window is
        // mapped, ensuring Orca announces sicompass immediately on focus.
        // The !maximized_ready gate also ensures we don't write a stale value
        // to settings.json from the Restored event SDL fires during window
        // creation before the window is fully mapped.
        if !app.maximized_ready {
            // Wait until AT-SPI has called request_initial_tree (meaning the
            // accessibility tree is already registered on D-Bus) before making
            // the window visible.  The 400 ms timeout covers the case where no
            // screen reader is running.
            if let Some(adapter) = app.accesskit_adapter.as_mut() {
                adapter.wait_for_registration(std::time::Duration::from_millis(400));
            }
            app.window.show();
            app.maximized_ready = true;
        }

        // ---- Collect all pending SDL events (avoids split borrow) -----------
        // The first may be the one that ended the last wait.
        let mut events: Vec<Event> = carried.take().into_iter().collect();
        events.extend(app.event_pump.poll_iter());
        let had_events = !events.is_empty();

        for event in events {
            match event {
                Event::Quit { .. } => {
                    app.running = false;
                }

                Event::KeyDown {
                    keycode,
                    keymod,
                    window_id,
                    repeat,
                    ..
                } => {
                    if window_id != app.window.id() {
                        continue;
                    }
                    tracing::debug!(
                        ?keycode,
                        ?keymod,
                        mode = app.renderer.coordinate.as_str(),
                        coord = ?app.renderer.coordinate,
                        "keydown"
                    );
                    app.renderer.key_repeat = repeat;
                    handle_keydown(app, keycode, keymod);
                    app.renderer.key_repeat = false;
                    // Enable/disable SDL text input based on new mode (mirrors C view.c).
                    if is_insert_mode(app.renderer.coordinate) {
                        app._video.text_input().start(&app.window);
                    } else {
                        app._video.text_input().stop(&app.window);
                    }
                }

                Event::KeyUp {
                    keycode, window_id, ..
                } => {
                    if window_id != app.window.id() {
                        continue;
                    }
                    crate::shortcuts::canvas_key_up(&mut app.renderer, keycode);
                    // Releasing Ctrl commits the held MRU tab switcher (VS Code
                    // style). No-op in every other mode / for the sticky `t`
                    // palette, which commits on Enter instead.
                    if matches!(keycode, Some(Keycode::LCtrl) | Some(Keycode::RCtrl)) {
                        handlers::handle_tab_switcher_commit(&mut app.renderer);
                        if is_insert_mode(app.renderer.coordinate) {
                            app._video.text_input().start(&app.window);
                        } else {
                            app._video.text_input().stop(&app.window);
                        }
                    }
                }

                Event::Window {
                    win_event,
                    window_id,
                    ..
                } => {
                    if window_id != app.window.id() {
                        continue;
                    }
                    match win_event {
                        WindowEvent::Resized(..)
                        | WindowEvent::PixelSizeChanged(..)
                        | WindowEvent::Exposed => {
                            app.framebuffer_resized = true;
                            report_window_bounds(app);
                            // Keep the borderless hit-test region (draggable
                            // strip + resize borders) in sync with the new size.
                            let (wp, hp) = app.window.size();
                            use std::sync::atomic::Ordering;
                            app.hit_test_win_pt.0.store(wp as i32, Ordering::Relaxed);
                            app.hit_test_win_pt.1.store(hp as i32, Ordering::Relaxed);
                        }
                        WindowEvent::Moved(..) => report_window_bounds(app),
                        WindowEvent::Maximized | WindowEvent::Restored => {
                            app.framebuffer_resized = true;
                            let is_maximized = matches!(win_event, WindowEvent::Maximized);
                            // Track maximized state for the `c` palette's
                            // maximize/restore label.
                            app.renderer.window_is_maximized = is_maximized;
                            // Persist so the window reopens in the same state.
                            // Gated on `maximized_ready` so the Restored event SDL
                            // fires during startup window-creation doesn't write a
                            // stale value. `write_maximized` is a no-op when the
                            // value is unchanged, so it never needlessly rewrites
                            // settings.json.
                            if app.maximized_ready {
                                app.renderer.hooks.write_maximized(is_maximized);
                            }
                        }
                        WindowEvent::CloseRequested => {
                            app.running = false;
                        }
                        WindowEvent::FocusGained => {
                            if let Some(adapter) = app.accesskit_adapter.as_mut() {
                                adapter.update_window_focus(true);
                            }
                            if let Some(run) = app.renderer.canvas.as_mut() {
                                run.focus(true);
                            }
                        }
                        WindowEvent::FocusLost => {
                            if let Some(adapter) = app.accesskit_adapter.as_mut() {
                                adapter.update_window_focus(false);
                            }
                            // The key ups will not come: a game must not keep
                            // running left with a key it thinks is held.
                            if let Some(run) = app.renderer.canvas.as_mut() {
                                run.focus(false);
                            }
                        }
                        _ => {}
                    }
                }

                Event::TextInput {
                    text, window_id, ..
                } => {
                    if window_id != app.window.id() {
                        continue;
                    }
                    tracing::debug!(
                        text = %text,
                        mode = app.renderer.coordinate.as_str(),
                        coord = ?app.renderer.coordinate,
                        "text_input"
                    );
                    handlers::handle_input(&mut app.renderer, &text);
                }

                // ---- The mouse -----------------------------------------------
                // The titlebar's button rects are filled by the renderer each
                // frame in logical point space, the same space SDL reports mouse
                // coords in. Everything else goes to `pointer`, in pixels. Mouse
                // events SDL makes up from a touch are dropped: the touch itself
                // comes as finger events below.
                Event::MouseMotion {
                    x,
                    y,
                    window_id,
                    which,
                    ..
                } => {
                    if window_id != app.window.id() {
                        continue;
                    }
                    let hover =
                        crate::app_state::window_button_at(&app.renderer.window_button_rects, x, y);
                    if hover != app.renderer.window_button_hover {
                        app.renderer.window_button_hover = hover;
                        app.renderer.needs_redraw = true;
                    }
                    if which == TOUCH_MOUSE_ID {
                        continue;
                    }
                    let k = app.renderer.hit_map.px_per_pt;
                    if crate::pointer::motion(&mut app.renderer, x * k, y * k) {
                        app.running = false;
                    }
                    pointer_after_event(app);
                }

                Event::MouseButtonDown {
                    x,
                    y,
                    mouse_btn,
                    clicks,
                    window_id,
                    which,
                    ..
                } => {
                    if window_id != app.window.id() {
                        continue;
                    }
                    if mouse_btn == MouseButton::Left
                        && let Some(idx) = crate::app_state::window_button_at(
                            &app.renderer.window_button_rects,
                            x,
                            y,
                        )
                    {
                        app.renderer.pending_window_action = Some(match idx {
                            0 => WindowAction::Minimize,
                            1 => WindowAction::MaximizeToggle,
                            _ => WindowAction::Close,
                        });
                        continue;
                    }
                    if which == TOUCH_MOUSE_ID {
                        continue;
                    }
                    let Some(button) = crate::pointer::Button::from_sdl(mouse_btn) else {
                        continue;
                    };
                    let k = app.renderer.hit_map.px_per_pt;
                    if crate::pointer::button_down(
                        &mut app.renderer,
                        button,
                        x * k,
                        y * k,
                        clicks,
                        shift_held(),
                    ) {
                        app.running = false;
                    }
                    pointer_after_event(app);
                }

                Event::MouseButtonUp {
                    x,
                    y,
                    mouse_btn,
                    window_id,
                    which,
                    ..
                } => {
                    if window_id != app.window.id() || which == TOUCH_MOUSE_ID {
                        continue;
                    }
                    let Some(button) = crate::pointer::Button::from_sdl(mouse_btn) else {
                        continue;
                    };
                    let k = app.renderer.hit_map.px_per_pt;
                    if crate::pointer::button_up(&mut app.renderer, button, x * k, y * k) {
                        app.running = false;
                    }
                    pointer_after_event(app);
                }

                Event::MouseWheel {
                    x,
                    y,
                    window_id,
                    which,
                    ..
                } => {
                    if window_id != app.window.id() || which == TOUCH_MOUSE_ID {
                        continue;
                    }
                    let now = handlers::sdl_ticks();
                    if crate::pointer::wheel(&mut app.renderer, x, y, now) {
                        app.running = false;
                    }
                    pointer_after_event(app);
                }

                // ---- A touch screen ---------------------------------------
                // Finger positions are 0..1 across the window.
                Event::FingerDown {
                    finger_id,
                    x,
                    y,
                    window_id,
                    ..
                }
                | Event::FingerMotion {
                    finger_id,
                    x,
                    y,
                    window_id,
                    ..
                }
                | Event::FingerUp {
                    finger_id,
                    x,
                    y,
                    window_id,
                    ..
                } if window_id == app.window.id() => {
                    let (px, py) = (
                        x * app.swapchain_extent.width as f32,
                        y * app.swapchain_extent.height as f32,
                    );
                    let now = handlers::sdl_ticks();
                    let r = &mut app.renderer;
                    let quit = match event {
                        Event::FingerDown { .. } => {
                            crate::pointer::finger_down(r, finger_id, px, py, now)
                        }
                        Event::FingerMotion { .. } => {
                            crate::pointer::finger_motion(r, finger_id, px, py)
                        }
                        _ => crate::pointer::finger_up(r, finger_id, px, py, now),
                    };
                    if quit {
                        app.running = false;
                    }
                    pointer_after_event(app);
                }

                _ => {}
            }
        }

        if !app.running || app.renderer.hooks.should_quit() {
            break;
        }

        // ---- Drain settings apply-callback events ---------------------------
        // The queue itself lives on AppState; what to do with its contents is
        // the embedder's business, so the hook reads it back off the renderer.
        if app.renderer.settings_queue.is_some() {
            let hooks =
                std::mem::replace(&mut app.renderer.hooks, Box::new(crate::registry::NoHooks));
            hooks.apply_pending_settings(&mut app.renderer, false);
            app.renderer.hooks = hooks;
        }

        // ---- Launcher: Escape asked for the window to go away ---------------
        // Escape only raises the flag (a key handler holds the renderer, not
        // the embedder's hooks); what dismissing means is the embedder's call.
        if std::mem::take(&mut app.renderer.dismiss_requested) {
            let hooks =
                std::mem::replace(&mut app.renderer.hooks, Box::new(crate::registry::NoHooks));
            hooks.dismiss(&mut app.renderer);
            app.renderer.hooks = hooks;
        }

        // ---- Drain updater events + refresh "update available" banner ------
        // Hot-reload events run between frames so no provider call is in
        // flight when we drop the old library and load the new one.
        // FUTURE NOTIFICATION SYSTEM: the banner goes to `notice_message`,
        // which the header shows while there is no error.
        {
            let hooks =
                std::mem::replace(&mut app.renderer.hooks, Box::new(crate::registry::NoHooks));
            hooks.process_update_events(&mut app.renderer);
            app.renderer.hooks = hooks;
        }

        // ---- Rebuild font renderer when fontScale changes -------------------
        if app.renderer.rebuild_font_renderer {
            app.renderer.rebuild_font_renderer = false;
            unsafe {
                app.device.device_wait_idle().unwrap();
                if let Some(old_fr) = app.font_renderer.take() {
                    old_fr.destroy(&app.device);
                }
                let content_scale = app
                    .window
                    .get_display()
                    .and_then(|d| d.get_content_scale())
                    .unwrap_or(1.0);
                let font_scale = app.renderer.hooks.read_font_scale();
                let effective_dpi =
                    (96.0_f32 * content_scale * font_scale).round().max(48.0) as u32;
                match crate::text::FontRenderer::new(
                    &app.device,
                    &app.instance,
                    app.physical_device,
                    app.command_pool,
                    app.graphics_queue,
                    app.render_pass,
                    effective_dpi,
                ) {
                    Ok(fr) => {
                        app.font_renderer = Some(fr);
                    }
                    Err(e) => {
                        app.renderer.error_message = format!("font reload failed: {e}");
                    }
                }
            }
            app.renderer.needs_redraw = true;
        }

        // ---- Let providers drive background state (e.g. async OAuth login) --
        // `active_tick_update` is scoped to the *active* provider: a background
        // provider (e.g. an enabled-but-unfocused terminal polling its shell)
        // ticks every frame, and refreshing the active view on its behalf
        // corrupts navigation in whatever the user is looking at.
        let (active_tick_update, dashboard_requests) =
            crate::events::run_provider_ticks(&mut app.renderer);
        // Honor only requests from the *active* provider — never yank the user
        // out of one tab into another tab's dashboard. The gate itself lives in
        // `events` so the loop and the tests exercise the same code.
        crate::events::apply_dashboard_requests(&mut app.renderer, dashboard_requests);
        // Every frame, not behind `active_tick_update`: an arrow key inside an
        // interactive dashboard moves the provider's own cursor without ticking,
        // and that move is exactly what needs announcing.
        crate::events::drain_provider_announcements(&mut app.renderer);
        crate::events::drain_dashboard_timeline_entries(&mut app.renderer);
        // Sync SDL text-input state with the coordinate after the dispatch.
        // Without this, the dashboard's text-input-enabled state lingers
        // through auto-leave; the next `i` keypress would fire BOTH the
        // mode-switch (General+i → Insert) AND a queued TextInput("i")
        // event, typing the literal `i` into the just-entered Insert mode.
        if is_insert_mode(app.renderer.coordinate) {
            app._video.text_input().start(&app.window);
        } else {
            app._video.text_input().stop(&app.window);
        }
        if active_tick_update {
            refresh_after_tick(&mut app.renderer);
        }

        // ---- Honour provider-requested cursor moves -------------------------
        // After the refresh above, so a provider that just delivered content
        // (e.g. the web browser finishing a page load while the cursor sits on
        // the URL bar) moves into the tree that content produced.
        if crate::events::apply_navigation_requests(&mut app.renderer) {
            app.renderer.needs_redraw = true;
        }

        // ---- Drain needs_refresh signals (e.g. async folder load, IMAP IDLE) -
        drain_needs_refresh(&mut app.renderer);

        // ---- Ctrl+F: what the provider's walk found since the last frame ----
        crate::live_search::drain(&mut app.renderer);

        // ---- Scroll mode: load more of the levels below ---------------------
        crate::scroll_fill::drain(&mut app.renderer);

        // ---- Files being copied and deleted, in every tab -------------------
        crate::file_jobs::poll(&mut app.renderer);

        // ---- Suspended: off screen, so draw nothing -------------------------
        // A launcher the compositor has unmapped keeps its loop (events, hooks,
        // provider ticks all ran above) but must not present: nothing shows
        // the surface, so an acquire or a FIFO present could wait forever.
        // Coming back, the swapchain is rebuilt, since the window may have been
        // resized while it was away.
        if app.renderer.suspended {
            was_suspended = true;
            // Nothing is drawn, so a redraw asked for is done with. Coming back
            // draws anyway.
            let active = had_events || std::mem::take(&mut app.renderer.needs_redraw);
            wait_for_next(app, &mut pace, &mut carried, active);
            continue;
        }
        if was_suspended {
            was_suspended = false;
            app.framebuffer_resized = true;
            app.renderer.needs_redraw = true;
        }

        // ---- Advance caret blink state --------------------------------------
        // A blink redraws in a mode that shows the caret.
        let now_ms = handlers::sdl_ticks();
        let caret_was = app.renderer.caret.visible;
        app.renderer.caret.update(now_ms);
        let blinked =
            is_insert_mode(app.renderer.coordinate) && app.renderer.caret.visible != caret_was;

        // ---- A screen reader's or voice control's "activate" ---------------
        let activations = crate::accesskit_sdl::take_activations();
        for _ in 0..activations {
            if crate::pointer::activate(&mut app.renderer) {
                app.running = false;
            }
            pointer_after_event(app);
        }

        // ---- Whether this frame is drawn ------------------------------------
        // Only when something changed: input, a provider's news (which sets
        // `needs_redraw`), something moving, a blink. A dashboard is asked for
        // its cells while it is drawn, and a canvas is a game, so both draw every
        // frame. And at least once a second, for a change nothing announced.
        let continuous =
            app.renderer.coordinate == Coordinate::Dashboard || app.renderer.canvas.is_some();
        let active = had_events || app.renderer.needs_redraw || activations > 0 || continuous;
        let draw = active
            || blinked
            || app.framebuffer_resized
            || now_ms.saturating_sub(pace.last_draw_ms) >= REDRAW_AT_LEAST_MS;

        // ---- Update window title when needed --------------------------------
        if app.renderer.needs_redraw {
            update_window_title(app);
            app.renderer.needs_redraw = false;
        }

        // ---- Fill vertex buffers for this frame ----------------------------
        if draw {
            update_view(app);
            crate::pointer::after_frame(&mut app.renderer);
            pointer_after_event(app);
            // The draggable strip ends where the header line does, and stands aside
            // where the header is a click.
            {
                let map = &app.renderer.hit_map;
                let header_is_click = map
                    .regions
                    .iter()
                    .any(|(_, hit)| *hit == crate::pointer::Hit::Header);
                let drag_h = if header_is_click {
                    0
                } else {
                    (map.line_height / map.px_per_pt.max(0.01)) as i32
                };
                app.hit_test_drag_h_pt
                    .store(drag_h, std::sync::atomic::Ordering::Relaxed);
            }
            // Overlay the custom titlebar controls on top of whatever update_view
            // rendered (every render path has already begun the passes; the submit
            // happens below in draw_frame).
            //
            // Skipped when sicompass *is* the session: desicompass tiles, so it has
            // nothing to minimise to, no other window to restore from and no window
            // to move. The buttons would be decoration costing vertical space that
            // matters at tile sizes. Off by default; see `session_mode`.
            if !crate::session_mode::is_session_mode() {
                draw_window_controls(app);
            }
        }

        // ---- Update accessibility tree (no-op when no AT is active) ---------
        if let Some(adapter) = app.accesskit_adapter.as_mut() {
            adapter.update_if_active(&app.renderer);

            // A screen reader that arrived after the window was shown (the
            // greeter starts Orca itself, and Orca takes longer to come up than
            // the registration wait above) has the tree but no focus event, so
            // it stays silent until the first key press. Give it one.
            if adapter.take_late_registration() {
                adapter.update_window_focus(false);
                adapter.update_window_focus(true);
                // That toggle can land before the screen reader listens for
                // events (see `a11y_refocus_on_move`); try again on the first
                // cursor move, when it certainly does.
                app.renderer.a11y_refocus_on_move = true;
            }
            if app.renderer.take_refocus_after_move() {
                adapter.update_window_focus(false);
                adapter.update_window_focus(true);
            }

            // A blocking provider op (e.g. a webbrowser page load) can freeze
            // this loop long enough that a screen reader stops tracking focus on
            // our window — the user's arrow keys then go silent until they alt-tab
            // away and back. Detect that long frame and re-assert window focus
            // (toggle off→on, the same transition alt-tab produces) so the screen
            // reader re-enters focus mode on its own. The tree rebuild alone is
            // not enough: with the focused node unchanged, no focus event fires.
            // Normal frames are sub-frame-time; only blocking ops (or a one-off
            // swapchain/font rebuild) cross this threshold, and re-asserting focus
            // there is harmless. Windows handles this in the provider via a
            // foreground bounce, and `update_window_focus` is a no-op there.
            const LONG_FRAME_MS: u64 = 750;
            if handlers::sdl_ticks().saturating_sub(frame_start) >= LONG_FRAME_MS {
                adapter.update_window_focus(false);
                adapter.update_window_focus(true);
            }
        }
        // Note: pending_announcement is NOT cleared here. It persists until a
        // handler overwrites it with the next announcement, so the AT has
        // unlimited time to query the live-region node. This matches the C
        // behaviour where the announcement text stays in the tree between speaks.

        // ---- Recreate swapchain if needed -----------------------------------
        // A window with no area (minimised) skips drawing and keeps the flag,
        // so the loop goes on polling events and retries next frame. A lost
        // surface has cleared `app.running` and the loop ends.
        if draw && app.framebuffer_resized {
            app.framebuffer_resized = false;
            if !render::rebuild_swapchain(app) {
                wait_for_next(app, &mut pace, &mut carried, had_events || activations > 0);
                continue;
            }
        }

        if draw {
            // ---- Sync clear colour from active palette ----------------------
            app.clear_color = rgba_u32_to_f32(app.renderer.palette().background);

            // ---- Draw frame -------------------------------------------------
            render::draw_frame(app);
            pace.last_draw_ms = now_ms;
            // An animation or a transition still on its way draws the next one.
            if app.renderer.motion.take_moving() {
                app.renderer.needs_redraw = true;
            }
        }

        // ~60 FPS while anything happens, else wait for input
        wait_for_next(app, &mut pace, &mut carried, active);
    }

    unsafe {
        let _ = app.device.device_wait_idle();
    }
}

// ---------------------------------------------------------------------------
// updateView — fill CPU vertex buffers for this frame
// ---------------------------------------------------------------------------

struct ParentInfo {
    display_text: String,
    is_radio: bool,
    radio_summary: Option<String>,
}

/// Append the custom titlebar controls (minimize / maximize / close) to the
/// current frame's vertex buffers and record their hit-test rects.
///
/// Called once per frame after `update_view`, so it covers every render path
/// (each has already called `begin_*_rendering`; the submit happens afterwards
/// in `draw_frame`). Geometry is computed in logical point space — the space SDL
/// reports mouse coords in — and scaled to physical pixels for drawing via the
/// device pixel ratio. All colours come from the active palette, so the controls
/// follow light/dark theme switching automatically.
fn draw_window_controls(app: &mut AppState) {
    let p = *app.renderer.palette();
    let win_w_px = app.swapchain_extent.width as f32;
    let (sz_w, _) = app.window.size();
    let device_scale = if sz_w > 0 {
        win_w_px / sz_w as f32
    } else {
        1.0
    };
    let win_w_pt = if device_scale > 0.0 {
        win_w_px / device_scale
    } else {
        win_w_px
    };
    let on_left = crate::app_state::controls_on_left();

    // The buttons are exactly as tall as the header line, which follows the
    // font scale, so they never hang below the header separator. Both values
    // were set by `update_view` earlier in this frame.
    let map = &app.renderer.hit_map;
    let button_h_pt = if map.line_height > 0.0 && map.px_per_pt > 0.0 {
        map.line_height / map.px_per_pt
    } else {
        crate::app_state::WINDOW_BUTTON_H
    };
    app.hit_test_button_h_pt
        .store(button_h_pt.to_bits(), std::sync::atomic::Ordering::Relaxed);

    let rects = crate::app_state::window_button_rects(win_w_pt, on_left, button_h_pt);
    app.renderer.window_button_rects = rects;
    let hover = app.renderer.window_button_hover;

    let maximized = app.renderer.window_is_maximized;

    let Some(rr) = app.rect_renderer.as_mut() else {
        return;
    };
    // All three icons are drawn as strokes (no font glyph), so they look
    // consistent at any size and don't depend on the font's glyph coverage.
    for (i, &(bx, by, bw, bh)) in rects.iter().enumerate() {
        let px = bx * device_scale;
        let py = by * device_scale;
        let pw = bw * device_scale;
        let ph = bh * device_scale;

        // Hovered button face: red for close, selection highlight otherwise.
        if hover == Some(i) {
            let bg = if i == 2 { p.error } else { p.selected };
            rr.prepare_rectangle(px, py, pw, ph, bg, 0.0);
        }

        let cx = px + pw / 2.0;
        let cy = py + ph / 2.0;
        // Icon half-extent and stroke thickness, scaled with the button (so
        // with DPI and the font scale alike).
        let h = (ph * 0.17).round().max(3.0);
        let t = (ph * 0.05).round().max(1.0);

        match i {
            0 => {
                // Minimize: a horizontal line.
                rr.prepare_line(cx - h, cy, cx + h, cy, t, p.text);
            }
            1 => {
                // Maximize / restore: a square outline drawn as four strokes.
                // When maximized, draw two offset squares to read as "restore".
                let square =
                    |rr: &mut crate::rectangle::RectangleRenderer, ox: f32, oy: f32, he: f32| {
                        let (x0, y0, x1, y1) =
                            (cx - he + ox, cy - he + oy, cx + he + ox, cy + he + oy);
                        rr.prepare_line(x0, y0, x1, y0, t, p.text); // top
                        rr.prepare_line(x0, y1, x1, y1, t, p.text); // bottom
                        rr.prepare_line(x0, y0, x0, y1, t, p.text); // left
                        rr.prepare_line(x1, y0, x1, y1, t, p.text); // right
                    };
                if maximized {
                    let off = (h * 0.55).round();
                    square(rr, off, -off, h - off / 2.0);
                    square(rr, -off, off, h - off / 2.0);
                } else {
                    square(rr, 0.0, 0.0, h);
                }
            }
            _ => {
                // Close: an X drawn as two diagonal strokes.
                rr.prepare_line(cx - h, cy - h, cx + h, cy + h, t, p.text);
                rr.prepare_line(cx - h, cy + h, cx + h, cy - h, t, p.text);
            }
        }
    }
}

/// The non-editable text drawn before the buffer on the insert line.
///
/// A placeholder's `i ` / `ci ` marker invites typing into a new element; it is
/// not part of what is being written, so it is gone as soon as the edit starts.
/// `input_prefix` still holds it, because the commit paths read it.
pub(crate) fn insert_line_prefix(raw: &str, placeholder_mode: bool) -> String {
    if placeholder_mode || matches!(raw.trim(), "i" | "ci") {
        return String::new();
    }
    strip_for_insert_line(raw)
}

/// Display form of `input_prefix` / `input_suffix` on the insert line.
///
/// `strip_tags` drops the tag *tokens* and keeps what sits between them, which
/// is right for a dangling `<input>` but wrong for a metadata tag: a provider
/// that identifies its rows with `<id>7</id>` would have the bare `7` show up in
/// front of the text while the user types. An id is bookkeeping, never display
/// text — `strip_display` already drops the tag and its content, and this does
/// the same for the one place that cannot use it (a prefix holds half a tag
/// pair, which `strip_display` is not built to read).
pub(crate) fn strip_for_insert_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find("<id>") {
        out.push_str(&rest[..open]);
        match rest[open..].find("</id>") {
            Some(close) => rest = &rest[open + close + "</id>".len()..],
            // Unterminated: drop the opening token and keep the rest, so a
            // stray `<id>` cannot swallow the line.
            None => {
                rest = &rest[open + "<id>".len()..];
                break;
            }
        }
    }
    out.push_str(rest);
    sicompass_sdk::tags::strip_tags(&out)
}

/// One frame of a canvas dashboard (`crate::canvas`): ask the provider for its
/// next frame, act on what it asked, then draw the header and the last frame it
/// gave, in its letterbox below the header.
#[allow(clippy::too_many_arguments)]
fn draw_canvas_dashboard(
    app: &mut AppState,
    header: &str,
    p: &crate::app_state::ColorPalette,
    header_h: f32,
    header_baseline: f32,
    scale: f32,
    text_x: f32,
    win_w: f32,
    win_h: f32,
) {
    let area = [
        0.0,
        header_h + 1.0,
        win_w,
        (win_h - header_h - 1.0).max(1.0),
    ];
    let palette = sicompass_sdk::DashboardPalette {
        background: p.background,
        text: p.text,
        header_sep: p.header_sep,
        selected: p.selected,
        ext_search: p.ext_search,
        scroll_search: p.scroll_search,
        error: p.error,
    };
    if let Some(run) = app.renderer.canvas.as_mut() {
        run.open_sound(Some(&app._sdl));
    }
    let now = crate::handlers::sdl_ticks();
    if !crate::handlers::canvas_step(&mut app.renderer, area, palette, now) {
        return;
    }

    // The mouse: a cell is a pixel, see `forward_dashboard_mouse`.
    app.renderer.hit_map.grid = Some(crate::pointer::CellGrid {
        top: 0.0,
        cell_w: 1.0,
        cell_h: 1.0,
        cols: win_w.clamp(1.0, f32::from(u16::MAX)) as u16,
        rows: win_h.clamp(1.0, f32::from(u16::MAX)) as u16,
    });
    app.renderer.hit_map.push(
        crate::pointer::Rect::new(0.0, 0.0, win_w, header_h),
        crate::pointer::Hit::Header,
    );

    let Some(fr) = app.font_renderer.as_mut() else {
        return;
    };
    fr.begin_text_rendering();
    let (line_px, font_ascender) = (fr.line_height, fr.ascender);
    if let Some(rr) = app.rect_renderer.as_mut() {
        rr.begin_rect_rendering();
        rr.prepare_rectangle(0.0, header_h, win_w, 1.0, p.header_sep, 0.0);
    }
    if let Some(ir) = app.image_renderer.as_mut() {
        ir.begin_image_rendering();
    }
    if let Some(fr) = app.font_renderer.as_mut() {
        fr.prepare_text_for_rendering(header, text_x, header_baseline, scale, p.text);
    }
    // Out of the renderer while it draws, which borrows the whole app.
    if let Some(run) = app.renderer.canvas.take() {
        crate::canvas::draw(app, &run, line_px, font_ascender);
        app.renderer.canvas = Some(run);
    }
}

fn update_view(app: &mut AppState) {
    // Speak any error that reached the header since the last frame. Done once
    // here, before the header is drawn, so every error path is covered.
    app.renderer.announce_error_if_new();

    // ---- Snapshot palette before mutable borrows ---------------------------
    let p = *app.renderer.palette();

    // ---- Collect rendering data (before borrowing font/rect renderers) ----
    let scale;
    let line_height;
    let ascender;
    let em_width;

    {
        let fr = match app.font_renderer.as_ref() {
            Some(f) => f,
            None => return,
        };
        scale = fr.get_text_scale(crate::text::FONT_SIZE_PT);
        line_height = fr.get_line_height(scale, crate::text::TEXT_PADDING) as i32;
        ascender = fr.ascender;
        em_width = fr.get_width_em(scale);
    }

    // The visual tabs band has been removed; content starts at the top.
    let top_offset: f32 = 0.0;

    // Snapshot the display state so we can borrow font_renderer mutably after
    let header = build_header_text(&app.renderer, line_height);
    let win_w = app.swapchain_extent.width as f32;
    let win_h = app.swapchain_extent.height as f32;

    // ---- Where things are drawn, for the mouse (`crate::pointer`) -----------
    // Refilled below as each part of the frame is laid out.
    app.renderer.hit_map.clear();
    app.renderer.hit_map.px_per_pt = match app.window.size() {
        (w_pt, _) if w_pt > 0 => win_w / w_pt as f32,
        _ => 1.0,
    };
    app.renderer.hit_map.line_height = line_height as f32;
    // What a length in a stylesheet means on this frame.
    let style_env = crate::style::StyleEnv {
        base_em: app
            .font_renderer
            .as_ref()
            .map_or(16.0, |fr| crate::text::FONT_SIZE_PT * fr.dpi / 72.0),
        base_ch: em_width,
        px_scale: app.font_renderer.as_ref().map_or(1.0, |fr| fr.dpi / 96.0),
        scheme: match app.renderer.palette_theme {
            crate::app_state::PaletteTheme::Dark => crate::style::Scheme::Dark,
            crate::app_state::PaletteTheme::Light => crate::style::Scheme::Light,
        },
        reduce_motion: app.renderer.reduce_motion,
    };
    let row_count = app.renderer.active_list_len();

    // Meta/timeline items are plain strings without a type-indicator prefix, so
    // skip column alignment there (matches C render.c which renders all items at a
    // fixed itemX with no prefix-column offset). The colon command palette
    // (`Command` + `CommandPhase::None`) is a button list: its items carry a `-b `
    // prefix and render through the normal prefix-column path. The secondary
    // command list (`CommandPhase::Provider`, e.g. "open with") has no prefix and
    // stays flat.
    let is_flat_list = matches!(
        app.renderer.coordinate,
        Coordinate::Meta | Coordinate::TimelineView
    ) || (app.renderer.coordinate.base() == Coordinate::Command
        && app.renderer.current_command == CommandPhase::Provider);

    // Compute indent and max prefix width before centering so the full visual
    // width (indent + prefix + content) can be centered in the window.
    let (list_indent_px, max_prefix_px, list_has_indicators) = {
        let fr = match app.font_renderer.as_ref() {
            Some(f) => f,
            None => return,
        };
        let indent = fr.measure_text_width("    ", scale);
        let column = list_column(&mut app.renderer, fr, scale, &style_env);
        let prefix = if is_flat_list {
            0.0_f32
        } else {
            let numbered = match longest_line_number(&app.renderer, &column) {
                Some(longest) => {
                    column.numbered_px
                        + column.numbered_font
                            * fr.measure_text_width(&format!("{longest} "), scale)
                }
                None => 0.0,
            };
            // When any item has an indicator, all items reserve the same indicator width
            let indicator_w = if column.has_indicators {
                indicator_width(line_height as f32, em_width)
            } else {
                0.0
            };
            let text_w = column.plain_px.max(numbered);
            if row_count == 0 {
                0.0
            } else {
                text_w + indicator_w
            }
        };
        (indent, prefix, column.has_indicators)
    };
    let left_inset = 10.0 + list_indent_px + max_prefix_px;
    // The column's width is the `ul`'s `max-width`: 120 characters, unless a
    // stylesheet says otherwise.
    let ul_style = app.renderer.sheets.list_style(&style_env);
    let content_w = ul_style
        .max_width
        .and_then(|width| {
            width.px(&crate::style::LengthContext {
                em: style_env.base_em,
                ch: style_env.base_ch,
                percent_of: win_w,
                px_scale: style_env.px_scale,
            })
        })
        .unwrap_or(win_w)
        .min(win_w);
    let content_x = ((win_w - content_w - left_inset) / 2.0).max(0.0);
    let text_x = content_x + 10.0;
    let max_content_w = content_w.min(win_w - text_x - left_inset);

    // ---- Scroll / ScrollSearch early dispatch ---------------------------------
    if matches!(
        app.renderer.coordinate,
        Coordinate::Scroll | Coordinate::ScrollSearch
    ) {
        // Cache layout metrics for handlers
        app.renderer.window_height = win_h as i32;
        app.renderer.cached_line_height = line_height;

        // Snapshot state needed before mutable borrows
        let mut text_scroll_offset = app.renderer.text_scroll_offset;
        let list_index = app.renderer.list_index;
        let search_query = app.renderer.input_buffer.clone();
        let search_cursor = app.renderer.cursor_position;
        let search_caret_visible = app.renderer.caret.visible;
        let search_selection = app
            .renderer
            .selection_anchor
            .filter(|&a| a != search_cursor)
            .map(|a| (a.min(search_cursor), a.max(search_cursor)));
        let mut search_current_match = app.renderer.scroll_search_current_match;
        let search_needs_position = app.renderer.scroll_search_needs_position;
        let search_snap = app.renderer.scroll_search_snap;
        let search_page = app.renderer.scroll_search_page.take();
        let in_search = app.renderer.coordinate == Coordinate::ScrollSearch;
        // Each level below the entered list is indented so its dash or arrow
        // starts where its parent's text starts (capped at half the width, so
        // a deep level still has room to wrap).
        let indicator_gutter = if list_has_indicators {
            indicator_width(line_height as f32, em_width)
        } else {
            0.0
        };
        let indent_step = scroll_indent_step(max_prefix_px, indicator_gutter);
        // Content viewport = window minus tabs band + header (+ search bar in
        // search modes). Cached so scroll handlers clamp to the exact area the
        // renderer uses — otherwise the last line/image bottom is unreachable.
        let scroll_clip_y = if in_search {
            line_height as f32 * 2.0 + top_offset
        } else {
            line_height as f32 + top_offset
        };
        app.renderer.text_scroll_viewport_h = (win_h - scroll_clip_y).max(0.0) as i32;
        app.renderer.hit_map.push(
            crate::pointer::Rect::new(0.0, scroll_clip_y, win_w, (win_h - scroll_clip_y).max(0.0)),
            crate::pointer::Hit::Page,
        );
        let error_msg = app.renderer.header_message().to_owned();
        let error_color = app.renderer.header_message_color(&p);

        // Begin render passes
        let fr = match app.font_renderer.as_mut() {
            Some(f) => f,
            None => return,
        };
        fr.begin_text_rendering();
        if let Some(rr) = app.rect_renderer.as_mut() {
            rr.begin_rect_rendering();
        }
        if let Some(ir) = app.image_renderer.as_mut() {
            ir.begin_image_rendering();
        }

        // Header separator and text
        if let Some(rr) = app.rect_renderer.as_mut() {
            rr.prepare_rectangle(
                0.0,
                line_height as f32 + top_offset,
                win_w,
                1.0,
                p.header_sep,
                0.0,
            );
        }
        let header_baseline = (ascender * scale + crate::text::TEXT_PADDING) + top_offset;
        let chrome_w = (win_w - text_x - 10.0).min(max_content_w).max(1.0);
        let fr = app.font_renderer.as_mut().unwrap();
        let header_shown = fr.truncate_to_width(&header, scale, chrome_w).into_owned();
        fr.prepare_text_for_rendering(&header_shown, text_x, header_baseline, scale, p.text);
        if !error_msg.is_empty() {
            let err_x = text_x + fr.measure_text_width(&header_shown, scale) + 10.0;
            let err_w = (win_w - err_x - 10.0).max(1.0);
            let err_shown = fr.truncate_to_width(&error_msg, scale, err_w).into_owned();
            fr.prepare_text_for_rendering(&err_shown, err_x, header_baseline, scale, error_color);
        }

        // Render scroll content — full list with pixel-smooth scrolling. Where each
        // row is stays the same from frame to frame, so it is kept.
        let key = ScrollKey {
            list: app.renderer.list_revision,
            rows: app.renderer.total_list.len(),
            scale,
            line_height,
            max_w: max_content_w.max(1.0),
            indent_step,
        };
        let kept = app.renderer.scroll_layout.take();
        let mut layout = ScrollLayout::of(
            kept,
            key,
            &app.renderer.total_list,
            app.font_renderer.as_ref().unwrap(),
            app.image_renderer.as_mut(),
            text_scroll_offset.max(0)..text_scroll_offset.max(0) + win_h as i32,
        );
        if let Some(anchor) = app.renderer.scroll_anchor.take() {
            let rows = &app.renderer.total_list;
            if in_search {
                layout.search(app.font_renderer.as_ref().unwrap(), rows, &search_query);
            }
            (text_scroll_offset, search_current_match) =
                anchor.keep(&layout, rows, text_scroll_offset, search_current_match);
        }
        let rows = RowSource::new(&app.renderer, &style_env);
        if in_search {
            let result = render_scroll_search_full(
                app.font_renderer.as_mut().unwrap(),
                app.rect_renderer.as_mut(),
                app.image_renderer.as_mut(),
                &rows,
                &mut layout,
                list_has_indicators,
                list_index,
                text_scroll_offset,
                &search_query,
                search_cursor,
                search_caret_visible,
                search_selection,
                search_current_match,
                search_needs_position,
                search_snap,
                search_page,
                scale,
                line_height,
                ascender,
                em_width,
                text_x,
                max_prefix_px,
                max_content_w,
                win_h,
                top_offset,
                &p,
                &style_env,
            );
            app.renderer.text_scroll_total_height = result.total_height;
            app.renderer.scroll_search_match_count = result.match_count;
            app.renderer.scroll_search_current_match = result.current_match;
            app.renderer.scroll_search_current_match_y = result.current_match_y;
            // Keep list_index on the current match so Enter navigates to it.
            app.renderer.list_index = result.current_item;
            app.renderer.text_scroll_offset = result.scroll_offset;
            // Announce the match the user just moved to. `snap` is set only by
            // the Up/Down handlers, so this fires on explicit navigation and
            // never while the query is still being typed. The announcement has
            // to happen here rather than in the handler: locating a match needs
            // the wrap offsets only the renderer has.
            if let Some(line) = result.current_match_line.as_deref().filter(|_| search_snap) {
                handlers::announce_text(&mut app.renderer, line);
            }
            // needs_position is cleared by Up/Down navigation (not by the renderer);
            // while the user is still typing it stays true so viewport-aware selection
            // re-fires on every frame with an updated match set.
            app.renderer.scroll_search_snap = false;
        } else {
            let (total_height, resolved_offset) = render_scroll_full(
                app.font_renderer.as_mut().unwrap(),
                app.rect_renderer.as_mut(),
                app.image_renderer.as_mut(),
                &rows,
                &layout,
                list_has_indicators,
                list_index,
                text_scroll_offset,
                scale,
                line_height,
                ascender,
                em_width,
                text_x,
                max_prefix_px,
                win_h,
                top_offset,
                &p,
                &style_env,
            );
            app.renderer.text_scroll_total_height = total_height;
            app.renderer.text_scroll_offset = resolved_offset;
        }
        app.renderer.scroll_layout = Some(layout);
        return;
    }

    // ---- The video in the big view ------------------------------------------
    // The key handlers ask, and this answers: it owns the player and the audio.
    match app.renderer.video_request.take() {
        Some(crate::video::Request::Open(path)) => {
            app.video = None;
            if let Some(ir) = app.image_renderer.as_mut() {
                unsafe { ir.clear_video() };
            }
            match crate::video::Active::start(&path, Some(&app._sdl)) {
                Ok(active) => {
                    app.video = Some(active);
                    app.renderer.video_open = Some(path.clone());
                }
                Err(e) => {
                    app.renderer.video_open = None;
                    app.renderer.error_message = e;
                }
            }
        }
        Some(crate::video::Request::TogglePause) => {
            if app.video.as_ref().is_some_and(|a| a.player.has_ended()) {
                // Played to the end: Enter plays it again.
                if let Some(path) = app.renderer.video_open.clone() {
                    app.renderer.video_request = Some(crate::video::Request::Open(path));
                    app.renderer.needs_redraw = true;
                }
            } else if let Some(active) = app.video.as_mut() {
                active.toggle_pause();
                let paused = active.player.is_paused();
                app.renderer
                    .announce_provider_line(sicompass_sdk::localize::t(if paused {
                        "video-paused"
                    } else {
                        "video-playing"
                    }));
            }
        }
        Some(crate::video::Request::Stop) => {
            app.video = None;
            app.renderer.video_open = None;
            if let Some(ir) = app.image_renderer.as_mut() {
                unsafe { ir.clear_video() };
            }
        }
        None => {}
    }
    if let Some(active) = app.video.as_mut() {
        let polled = active.update();
        if let (Some(frame), Some(ir)) = (polled.frame, app.image_renderer.as_mut()) {
            unsafe { ir.upload_video_frame(&frame) };
        }
        // Keep drawing while it plays, and once more when it stops.
        if !active.player.is_paused() || polled.ended {
            app.renderer.needs_redraw = true;
        }
    }

    // ---- Dashboard early dispatch --------------------------------------------
    // Single coordinate for both flavors. Image vs interactive (cell-grid) is
    // decided by the active provider's `dashboard_kind()`.
    if app.renderer.coordinate == Coordinate::Dashboard {
        let is_interactive = crate::handlers::active_dashboard_is_interactive(&app.renderer);

        if is_interactive {
            crate::handlers::ensure_canvas(&mut app.renderer);
        }
        if is_interactive && app.renderer.canvas.is_some() {
            let header_h = line_height as f32 + top_offset;
            let header_baseline = (ascender * scale + crate::text::TEXT_PADDING) + top_offset;
            draw_canvas_dashboard(
                app,
                &header,
                &p,
                header_h,
                header_baseline,
                scale,
                text_x,
                win_w,
                win_h,
            );
        } else if is_interactive {
            let cell_w = em_width.max(1.0);
            let cell_h = line_height.max(1) as f32;
            let header_h = line_height as f32 + top_offset;
            let grid_top = header_h;
            let avail_h = (win_h - grid_top).max(0.0);
            let cols = (win_w / cell_w).floor().max(1.0) as u16;
            let rows = (avail_h / cell_h).floor().max(1.0) as u16;

            // Forward resize once whenever the cell-grid size changes (incl. on
            // first entry, since `dashboard_cell_size` starts at (0, 0)).
            let prev_size = app.renderer.dashboard_cell_size;
            // Hand the provider the live palette before it draws. Per frame
            // rather than on entry, so a theme switch reaches the dashboard on
            // the next frame and a provider never has to watch for one.
            let palette = sicompass_sdk::DashboardPalette {
                background: p.background,
                text: p.text,
                header_sep: p.header_sep,
                selected: p.selected,
                ext_search: p.ext_search,
                scroll_search: p.scroll_search,
                error: p.error,
            };
            let (frame, rules) = match crate::provider::get_active_provider(&mut app.renderer) {
                Some(prov) => {
                    if prev_size != (cols, rows) {
                        prov.dashboard_resize(rows, cols);
                    }
                    prov.set_dashboard_palette(palette);
                    let frame = prov.dashboard_render(cols, rows);
                    (frame, prov.dashboard_rules())
                }
                None => return,
            };
            app.renderer.dashboard_cell_size = (cols, rows);
            app.renderer.dashboard_has_caret = frame.cursor.is_some();
            app.renderer.hit_map.grid = Some(crate::pointer::CellGrid {
                top: grid_top,
                cell_w,
                cell_h,
                cols,
                rows,
            });
            app.renderer.hit_map.push(
                crate::pointer::Rect::new(0.0, 0.0, win_w, header_h),
                crate::pointer::Hit::Header,
            );

            // Begin render passes
            let fr = match app.font_renderer.as_mut() {
                Some(f) => f,
                None => return,
            };
            fr.begin_text_rendering();
            if let Some(rr) = app.rect_renderer.as_mut() {
                rr.begin_rect_rendering();
            }
            if let Some(ir) = app.image_renderer.as_mut() {
                ir.begin_image_rendering();
            }

            // Header separator + title
            if let Some(rr) = app.rect_renderer.as_mut() {
                rr.prepare_rectangle(
                    0.0,
                    line_height as f32 + top_offset,
                    win_w,
                    1.0,
                    p.header_sep,
                    0.0,
                );
            }
            let header_baseline = (ascender * scale + crate::text::TEXT_PADDING) + top_offset;
            app.font_renderer
                .as_mut()
                .unwrap()
                .prepare_text_for_rendering(&header, text_x, header_baseline, scale, p.text);

            // Pass 1: cell backgrounds (and the cursor block), merged into
            // horizontal runs of one colour.
            //
            // Not an optimisation, though it is one — a full grid drops from
            // cols*rows rectangles to a handful. `cell_w` is the font's em width
            // and is fractional, so a rectangle per cell put every interior edge
            // on a fractional pixel and left hairline seams straight through any
            // filled band: a solid column head came out visibly striped. A run
            // has no interior edges left to seam, and rounding its two outer
            // edges to whole pixels makes them meet exactly — the end of one run
            // and the start of the next round the same boundary to the same
            // pixel, so they abut with no gap and no overlap.
            // A row's top edge, including any half-lines the provider asked to be
            // opened above it. `half` is a whole number of pixels so two rows on
            // the same side of a gap still land exactly one `cell_h` apart.
            let half = (cell_h / 2.0).round();
            let row_y = |row: u16| -> f32 {
                (grid_top + row as f32 * cell_h).round() + frame.half_gaps_above(row) as f32 * half
            };

            // A block cursor fills the cell and inverts the glyph on top of it; a
            // bar is its own rectangle, so the cell under it keeps its own
            // colours in both passes.
            let block_cursor = matches!(frame.cursor_style, sicompass_sdk::DashboardCursor::Block);

            if let Some(rr) = app.rect_renderer.as_mut() {
                // The selection, if the provider named one: **one** rounded
                // rectangle for the whole region, at the same radius the list
                // uses for its selected row, and exactly as tall as the rows it
                // covers — `lines * line_height`, the list's own geometry.
                //
                // The region has to be named rather than inferred, because corner
                // rounding is per rectangle: a multi-row selection drawn row by
                // row would come out as a stack of separate blobs.
                //
                // Nothing is shaved off it here. This used to inset the block
                // vertically to leave breathing space, which made every dashboard
                // highlight visibly shorter than the list's. The air belongs to
                // the provider instead: it names a region that stops at its own
                // text, the way the list fits its block to the row's.
                let sel = frame.selection.filter(|s| s.cols > 0 && s.rows > 0);
                if let Some(s) = sel {
                    let x0 = (s.col as f32 * cell_w).round();
                    let x1 = ((s.col + s.cols) as f32 * cell_w).round();
                    let y0 = row_y(s.row);
                    let y1 = row_y(s.row + s.rows);
                    let bg = frame.cell(s.col, s.row).bg;
                    if (bg & 0xFF) != 0 && y1 > y0 {
                        rr.prepare_rectangle(x0, y0, x1 - x0, y1 - y0, bg, 5.0);
                    }
                }
                let in_selection = |col: u16, row: u16| -> bool {
                    sel.is_some_and(|s| {
                        col >= s.col && col < s.col + s.cols && row >= s.row && row < s.row + s.rows
                    })
                };
                let bg_at = |col: u16, row: u16| -> u32 {
                    let cell = frame.cell(col, row);
                    if block_cursor && frame.cursor == Some((col, row)) {
                        cell.fg
                    } else if in_selection(col, row) {
                        // Already painted, as one rounded shape.
                        0
                    } else {
                        cell.bg
                    }
                };
                for row in 0..rows {
                    let y0 = row_y(row);
                    let y1 = y0 + cell_h.round();
                    let mut col = 0u16;
                    while col < cols {
                        let bg = bg_at(col, row);
                        if (bg & 0xFF) == 0 {
                            col += 1;
                            continue;
                        }
                        let start = col;
                        while col < cols && bg_at(col, row) == bg {
                            col += 1;
                        }
                        let x0 = (start as f32 * cell_w).round();
                        let x1 = (col as f32 * cell_w).round();
                        rr.prepare_rectangle(x0, y0, x1 - x0, y1 - y0, bg, 0.0);
                    }
                }

                // The provider's rules: thin lines along cell edges, over the
                // backgrounds and under the text, as thick as the header's
                // separator above. A line is centred on its edge and rounded to
                // whole pixels, so a rule between two filled cells covers the
                // same pixels as the seam between them.
                for rule in &rules {
                    if let Some((x, y, w, h)) = rule_rect(rule, cols, rows, cell_w, &row_y) {
                        rr.prepare_rectangle(x, y, w, h, rule.color, 0.0);
                    }
                }

                // The caret, for a provider editing text rather than running a
                // program: the same thin blinking bar the app draws in its own
                // insert mode, not a terminal's filled cell.
                if !block_cursor
                    && app.renderer.caret.visible
                    && let Some((col, row)) = frame.cursor
                {
                    let pad = crate::text::TEXT_PADDING;
                    rr.prepare_rectangle(
                        (col as f32 * cell_w).round(),
                        row_y(row) + pad,
                        2.0,
                        cell_h - 2.0 * pad,
                        frame.cell(col, row).fg,
                        0.0,
                    );
                }
            }

            // Pass 2: glyphs. Cursor cell is rendered with fg/bg swapped so the
            // character stays legible against the cursor block.
            let fr = app.font_renderer.as_mut().unwrap();
            let mut utf8 = [0u8; 4];
            for row in 0..rows {
                let baseline = row_y(row) + (ascender * scale + crate::text::TEXT_PADDING);
                for col in 0..cols {
                    let cell = frame.cell(col, row);
                    if cell.ch == ' ' {
                        continue;
                    }
                    let is_cursor = block_cursor && frame.cursor == Some((col, row));
                    let fg = if is_cursor { cell.bg } else { cell.fg };
                    if (fg & 0xFF) == 0 {
                        continue;
                    }
                    let s: &str = cell.ch.encode_utf8(&mut utf8);
                    let x = col as f32 * cell_w;
                    fr.prepare_text_for_rendering(s, x, baseline, scale, fg);
                }
            }
        } else {
            // Image (or legacy `None` + dashboard_image_path) flavor.
            let dashboard_path = app.renderer.dashboard_image_path.clone();
            let header_h = line_height as f32 + top_offset;
            app.renderer.hit_map.push(
                crate::pointer::Rect::new(0.0, 0.0, win_w, header_h),
                crate::pointer::Hit::Header,
            );
            app.renderer.hit_map.push(
                crate::pointer::Rect::new(0.0, header_h, win_w, (win_h - header_h).max(0.0)),
                crate::pointer::Hit::Dashboard,
            );

            // Begin render passes
            let fr = match app.font_renderer.as_mut() {
                Some(f) => f,
                None => return,
            };
            fr.begin_text_rendering();
            if let Some(rr) = app.rect_renderer.as_mut() {
                rr.begin_rect_rendering();
            }
            if let Some(ir) = app.image_renderer.as_mut() {
                ir.begin_image_rendering();
            }

            // Header separator and text
            if let Some(rr) = app.rect_renderer.as_mut() {
                rr.prepare_rectangle(
                    0.0,
                    line_height as f32 + top_offset,
                    win_w,
                    1.0,
                    p.header_sep,
                    0.0,
                );
            }
            let header_baseline = (ascender * scale + crate::text::TEXT_PADDING) + top_offset;
            app.font_renderer
                .as_mut()
                .unwrap()
                .prepare_text_for_rendering(&header, text_x, header_baseline, scale, p.text);
            let error_msg = app.renderer.header_message().to_owned();
            let error_color = app.renderer.header_message_color(&p);
            if !error_msg.is_empty() {
                let fr = app.font_renderer.as_mut().unwrap();
                let err_x = text_x + (header.len() as f32 * fr.get_width_em(scale)) + 10.0;
                fr.prepare_text_for_rendering(
                    &error_msg,
                    err_x,
                    header_baseline,
                    scale,
                    error_color,
                );
            }

            // Render the dashboard image (tabs band + header occupy two line_heights)
            if app.video.is_some() {
                if let Some(ir) = app.image_renderer.as_mut() {
                    let top = line_height as f32 + top_offset;
                    let area = [0.0, top, win_w, (win_h - top - line_height as f32).max(1.0)];
                    unsafe { ir.prepare_video(area, crate::style::ObjectFit::Contain, top, win_h) };
                }
            } else if !dashboard_path.is_empty()
                && let Some(ir) = app.image_renderer.as_mut()
            {
                let avail_w = if app.renderer.element_image_view {
                    win_w - 20.0
                } else {
                    win_w - 100.0
                };
                let avail_h = win_h - line_height as f32 * 2.0 - top_offset;
                if let Some((img_w, img_h)) = unsafe { ir.texture_size(&dashboard_path) } {
                    let img_w = img_w as f32;
                    let img_h = img_h as f32;
                    let mut display_scale = 1.0_f32;
                    if img_w > avail_w {
                        display_scale = avail_w / img_w;
                    }
                    if img_h * display_scale > avail_h {
                        display_scale = avail_h / img_h;
                    }
                    // A row's image was opened to see it big, so a small one
                    // grows to the window too.
                    if app.renderer.element_image_view {
                        display_scale = (avail_w / img_w).min(avail_h / img_h);
                    }
                    let display_w = img_w * display_scale;
                    let display_h = img_h * display_scale;
                    let img_x = (win_w - display_w) / 2.0;
                    let img_y = line_height as f32 + top_offset + (avail_h - display_h) / 2.0;
                    unsafe {
                        ir.prepare_image(&dashboard_path, img_x, img_y, display_w, display_h);
                    }
                }
            }
        }

        return;
    }

    // Snapshot insert-mode state before mutable borrows
    let in_insert_mode = matches!(
        app.renderer.coordinate,
        Coordinate::Insert | Coordinate::Normal | Coordinate::Visual
    );
    // InputSearch searches within the element being edited, so that element
    // must keep rendering as an inline editable buffer while the search bar is
    // up. Caret and selection, however, belong to the search field — those stay
    // keyed off `in_insert_mode`.
    let in_input_search = app.renderer.coordinate == Coordinate::InputSearch;
    let renders_insert_buffer = in_insert_mode || in_input_search;
    // For a `<password>` field, render the buffer as one `*` per character so
    // the secret never reaches the glyph pipeline. Cursor/selection are byte
    // offsets into the real buffer; remap them to the masked string (each
    // mask char is one byte) so the caret and highlight stay aligned. Done
    // once here so every downstream use (glyphs, caret, selection, line
    // counting) sees the same masked text.
    let mask_password = renders_insert_buffer && app.renderer.masks_input();
    let (insert_buf, insert_cursor, insert_sel) = if mask_password {
        let raw = &app.renderer.input_buffer;
        let masked: String = raw
            .chars()
            .map(|c| if c == '\n' { '\n' } else { '*' })
            .collect();
        let to_masked = |b: usize| {
            raw.get(..b)
                .map(|s| s.chars().count())
                .unwrap_or_else(|| raw.chars().count())
        };
        (
            masked,
            to_masked(app.renderer.cursor_position),
            app.renderer.selection_anchor.map(to_masked),
        )
    } else {
        (
            app.renderer.input_buffer.clone(),
            app.renderer.cursor_position,
            app.renderer.selection_anchor,
        )
    };
    // `input_prefix`/`input_suffix` are kept raw (they reconstruct the FFON
    // key on commit), but an input slot puts a dangling `<input>` in the
    // prefix and `</input>` in the suffix — strip all tag tokens for display.
    let insert_prefix = insert_line_prefix(
        &app.renderer.input_prefix,
        app.renderer.placeholder_insert_mode,
    );
    let insert_suffix = strip_for_insert_line(&app.renderer.input_suffix);
    let caret_visible = app.renderer.caret.visible;
    let search_str = if app.renderer.coordinate == Coordinate::ConfirmCloseTab {
        // Modal prompt above the two `-b` button options.
        Some(crate::list::confirm_close_tab_prompt(&app.renderer))
    } else if app.renderer.coordinate == Coordinate::Confirm {
        app.renderer.confirm.as_ref().map(|c| c.question.clone())
    } else if matches!(
        app.renderer.coordinate,
        Coordinate::SimpleSearch
            | Coordinate::ExtendedSearch
            | Coordinate::Command
            | Coordinate::SecondCommand
            | Coordinate::TabSwitcher
            | Coordinate::Paste
            | Coordinate::Goto
            | Coordinate::Meta
            | Coordinate::VisualList
            | Coordinate::InputSearch
    ) {
        let (prefix, text) = match app.renderer.coordinate {
            // Letters are keys in visual mode: only what its search left the list narrowed
            // by is shown, and `f` is where it is typed.
            Coordinate::VisualList if app.renderer.search_string.is_empty() => ("", ""),
            Coordinate::SimpleSearch
            | Coordinate::Goto
            | Coordinate::VisualList
            | Coordinate::InputSearch => (
                search_line_label(&app.renderer),
                app.renderer.search_string.as_str(),
            ),
            _ => (
                search_line_label(&app.renderer),
                app.renderer.input_buffer.as_str(),
            ),
        };
        // Tab (SimpleSearch) and Ctrl-F (ExtendedSearch) append a result count,
        // matching the `[N items]` readout shown by scroll-mode searches; the
        // tab switcher shows a tab count. InputSearch counts substring hits
        // inside the element being edited, not list rows.
        let count_suffix = match app.renderer.coordinate {
            // While writing a line the match count is the useful readout, the
            // same as for the search modes. The ordinary command palette keeps
            // its bare prompt.
            Coordinate::SecondCommand if handlers::in_compose(&app.renderer) => {
                format!(" [{row_count} items]")
            }
            // The one row of an empty list is not a buffer.
            Coordinate::Paste if app.renderer.buffers.list.is_empty() => " [0 items]".to_owned(),
            Coordinate::SimpleSearch | Coordinate::VisualList if app.renderer.visual.is_some() => {
                let checked = crate::visual::spoken_count(&app.renderer).unwrap_or_default();
                format!(" [{row_count} items, {checked}]")
            }
            Coordinate::SimpleSearch | Coordinate::Goto | Coordinate::Meta | Coordinate::Paste => {
                format!(" [{row_count} items]")
            }
            // A provider's walk may still be adding rows (`live_search`).
            Coordinate::ExtendedSearch => format!(
                " [{row_count} items{}]",
                crate::live_search::header_suffix(&app.renderer)
            ),
            // Not `row_count`: the first row is the new-tab button.
            Coordinate::TabSwitcher => format!(" [{} tabs]", app.renderer.tabs.len()),
            Coordinate::InputSearch => {
                format!(" [{} items]", app.renderer.input_search_match_count)
            }
            _ => String::new(),
        };
        Some(match prefix {
            "" => count_suffix.trim_start().to_owned(),
            _ => format!("{prefix}{text}{count_suffix}"),
        })
    } else {
        None
    };
    // The label is pinned: it stays visible while an overlong query elides from the
    // front. Byte length of that label.
    let search_pin_len = match app.renderer.coordinate {
        Coordinate::VisualList if app.renderer.search_string.is_empty() => 0,
        Coordinate::Command
        | Coordinate::SecondCommand
        | Coordinate::SimpleSearch
        | Coordinate::Goto
        | Coordinate::Meta
        | Coordinate::Paste
        | Coordinate::VisualList
        | Coordinate::InputSearch
        | Coordinate::ExtendedSearch
        | Coordinate::TabSwitcher => search_line_label(&app.renderer).len(),
        // No editable query (e.g. the ConfirmCloseTab prompt): pin nothing.
        _ => 0,
    };
    // Where the search caret ends up once the line has been windowed. Filled
    // in by the search-line draw below, read by the caret block after it.
    let mut search_caret_x: Option<f32> = None;
    let error_msg = app.renderer.header_message().to_owned();
    let error_color = app.renderer.header_message_color(&p);

    // ---- Parent element snapshot -------------------------------------------
    // Always present (empty at root level), so list items are consistently
    // indented one level below the parent line.
    //
    // The text itself is `list::parent_line_text`, which the speech for entering
    // a list reads too.
    let parent_info: ParentInfo = if has_parent_line(&app.renderer) {
        let mut parent_id = app.renderer.current_id.clone();
        parent_id.pop();
        let parent_idx = parent_id.last();
        let parent_slice = sicompass_sdk::ffon::get_ffon_at_id(&app.renderer.ffon, &parent_id);
        parent_slice
            .zip(parent_idx)
            .and_then(|(slice, idx)| {
                let elem = slice.get(idx)?;
                let display_text = crate::list::parent_line_text(&app.renderer);
                let (is_radio, radio_summary) =
                    if let sicompass_sdk::ffon::FfonElement::Obj(obj) = elem {
                        if sicompass_sdk::tags::has_radio(&obj.key) {
                            (true, crate::list::checked_choice(&obj.children))
                        } else {
                            (false, None)
                        }
                    } else {
                        (false, None)
                    };
                Some(ParentInfo {
                    display_text,
                    is_radio,
                    radio_summary,
                })
            })
            .unwrap_or(ParentInfo {
                display_text: String::new(),
                is_radio: false,
                radio_summary: None,
            })
    } else {
        ParentInfo {
            display_text: String::new(),
            is_radio: false,
            radio_summary: None,
        }
    };

    // ---- Scroll-into-view: compute start_index from scroll_offset/list_index --
    // Pre-compute per-item line counts (needed before item_metrics so the scroll
    // algorithm can run first, matching the C render.c viewport logic).
    let extra_lines = if search_str.is_some() {
        1
    } else {
        1 + if parent_info.radio_summary.is_some() {
            1
        } else {
            0
        }
    };
    let first_item_y = (line_height as f32) * (1.0 + extra_lines as f32)
        + ascender * scale
        + crate::text::TEXT_PADDING
        + top_offset;
    let available_lines = ((win_h - first_item_y) / line_height as f32).max(1.0) as usize;
    let item_max_w = max_content_w.max(1.0);

    let is_extended_search = app.renderer.coordinate == Coordinate::ExtendedSearch;
    let list_index = app.renderer.list_index.min(row_count.saturating_sub(1));
    let list_viewport_h = available_lines as f32 * line_height as f32;
    // The field being edited, scrolled inside its row: see `layout::FieldView`.
    let mut field_view = if renders_insert_buffer {
        app.renderer.field_view
    } else {
        crate::layout::FieldView::default()
    };
    let mut field_lines = 0;
    // In the element search the caret is the query's, and the field keeps its own.
    let field_caret = if in_input_search {
        app.renderer.input_search_origin_cursor
    } else {
        insert_cursor
    };
    // ---- The rows on screen, each measured once -----------------------------
    // The scrolling, the placing, the selection and the draw below all read these. A row
    // is only looked at when it is on screen or close to it: a folder can hold a hundred
    // thousand, and this runs for every key.
    let (start_index, list_items, shapes, measured, field_first) = {
        let fr = match app.font_renderer.as_ref() {
            Some(f) => f,
            None => return,
        };
        let metrics = crate::layout::ListMetrics {
            scale,
            line_height: line_height as f32,
            em_width,
            win_h,
            header_lines: 1 + extra_lines,
            max_content_w,
            list_has_indicators,
            is_flat_list,
            is_extended_search,
            edited_row: renders_insert_buffer.then_some(crate::layout::EditedRow {
                index: list_index,
                prefix: insert_prefix.as_str(),
                buffer: insert_buf.as_str(),
                suffix: insert_suffix.as_str(),
            }),
            boxes: Some(crate::layout::BoxEnv {
                sheets: &app.renderer.sheets,
                env: &style_env,
            }),
        };
        let source = RowSource::new(&app.renderer, &style_env);
        // From the file's header, so laying a list out never decodes a photo.
        let mut image_size =
            |path: &str| crate::image::dimensions(path).or_else(|| crate::video::dimensions(path));
        let mut seen: std::collections::BTreeMap<usize, (ListItem, crate::layout::RowShape)> =
            std::collections::BTreeMap::new();
        let mut height = |i: usize| {
            seen.entry(i)
                .or_insert_with(|| {
                    let item = source.item(i).unwrap_or_default();
                    let row_box =
                        crate::layout::RowBoxStyle::for_row(&item.style, &style_env, max_content_w);
                    let shape = crate::layout::measure_row(
                        fr,
                        &metrics,
                        i,
                        &item,
                        &row_box,
                        &mut image_size,
                    );
                    (item, shape)
                })
                .1
                .height
        };
        let scroll_offset = app.renderer.scroll_offset;
        let start = if app.renderer.scroll_offset_exact && scroll_offset >= 0 {
            crate::layout::first_visible_row_from_by(
                row_count,
                &mut height,
                list_viewport_h,
                list_index,
                scroll_offset as usize,
            )
        } else {
            crate::layout::first_visible_row_by(
                row_count,
                &mut height,
                list_viewport_h,
                list_index,
                scroll_offset,
            )
        };
        // A field taller than the list's area scrolls inside its row, so that the caret,
        // or the match of a search in it, is on screen. It is then the first row drawn.
        let (start, field_first) = if renders_insert_buffer && row_count > 0 {
            let at = if in_input_search && !mask_password {
                handlers::input_search_matches(&app.renderer)
                    .get(app.renderer.input_search_current_match)
                    .map_or(field_caret, |&(off, _)| off)
            } else {
                field_caret
            };
            let flow = field_flow(
                fr,
                &insert_prefix,
                &insert_buf,
                &insert_suffix,
                scale,
                item_max_w,
            );
            let lines = flow.lines_to_show(at, available_lines);
            field_lines = flow.total_lines();
            field_view.follow(
                lines,
                crate::layout::FieldSeen {
                    at,
                    text_len: insert_buf.len(),
                    lines: field_lines,
                    fit: available_lines,
                },
            );
            match field_view.first {
                0 => (start, 0),
                first => (list_index, first),
            }
        } else {
            (start, 0)
        };
        let field_scroll = field_first as f32 * line_height as f32;
        // Down to the bottom of the window, and two screens either way for PgUp and PgDn,
        // which page by the heights the last frame saw.
        let mut end = start;
        let mut below = -field_scroll;
        while end < row_count && below <= win_h {
            below += height(end);
            end += 1;
        }
        let mut i = end;
        while i < row_count && below <= 2.0 * list_viewport_h + win_h {
            below += height(i);
            i += 1;
        }
        let mut i = start;
        let mut above = 0.0;
        while i > 0 && above <= 2.0 * list_viewport_h {
            i -= 1;
            above += height(i);
        }
        let measured: Vec<(usize, f32)> = seen.iter().map(|(&i, (_, s))| (i, s.height)).collect();
        let mut on_screen = seen.split_off(&start);
        on_screen.split_off(&end);
        let (items, shapes): (Vec<ListItem>, Vec<crate::layout::RowShape>) =
            on_screen.into_values().unzip();
        (start, items, shapes, measured, field_first)
    };
    app.renderer.field_view = field_view;
    if renders_insert_buffer {
        let tall = field_lines > available_lines;
        // The header names the mode, and is already made.
        app.renderer.needs_redraw |= app.renderer.field_is_tall != tall;
        app.renderer.field_is_tall = tall;
    }
    let field_scroll = field_first as f32 * line_height as f32;
    app.renderer.scroll_offset_exact = false;
    app.renderer.scroll_offset = start_index as i32;

    // ---- Rows placed on screen, from the first visible one ------------------
    let rows = crate::layout::place_rows(
        &shapes,
        0,
        first_item_y - field_scroll,
        win_h,
        text_x + list_indent_px + max_prefix_px,
        (max_prefix_px + item_max_w + 20.0).min(win_w - content_x - list_indent_px),
        ascender * scale + crate::text::TEXT_PADDING,
    );
    // Where the cursor's row is in `list_items` and `shapes`, which start at the first
    // row on screen.
    let selected_at = list_index.wrapping_sub(start_index);

    if app.renderer.coordinate != Coordinate::InElement {
        app.renderer.row_scroll = 0.0;
    }

    // In element mode's Up and Down ask where the targets are. In a row of boxes that is
    // where its boxes are.
    if app.renderer.coordinate == Coordinate::InElement
        && let Some(laid) = shapes.get(selected_at).and_then(|s| s.boxes.as_ref())
    {
        app.renderer.nav_positions = laid
            .targets
            .iter()
            .map(|t| crate::layout::TargetPos { x: t.x, y: t.y })
            .collect();
    } else if app.renderer.coordinate == Coordinate::InElement
        && let (Some(fr), Some(item)) = (app.font_renderer.as_ref(), list_items.get(selected_at))
    {
        let (_, content) = split_label(&item.label);
        let positions = crate::layout::target_positions(
            fr,
            app.renderer
                .nav_targets
                .iter()
                .map(|t| t.display_span.start),
            content,
            scale,
            item_max_w,
            line_height as f32,
        );
        app.renderer.nav_positions = positions;
    }

    // Cache layout metrics for handler use
    app.renderer.window_height = win_h as i32;
    app.renderer.cached_line_height = line_height;
    app.renderer.cached_list_viewport_h = list_viewport_h;
    remember_heights(&mut app.renderer, row_count, &measured, line_height as f32);

    // ---- Begin rendering --------------------------------------------------
    let fr = match app.font_renderer.as_mut() {
        Some(f) => f,
        None => return,
    };
    let rr_opt = app.rect_renderer.as_mut();

    fr.begin_text_rendering();
    if let Some(rr) = rr_opt {
        rr.begin_rect_rendering();
    }
    if let Some(ir) = app.image_renderer.as_mut() {
        ir.begin_image_rendering();
        // Pictures a decoder thread has finished, a few a frame. Keep drawing while any
        // are still on their way.
        if unsafe { ir.pump_loads() } {
            app.renderer.needs_redraw = true;
        }
    }

    // ---- Header separator line (between header and content) --------------
    if let Some(rr) = app.rect_renderer.as_mut() {
        rr.prepare_rectangle(
            0.0,
            line_height as f32 + top_offset,
            win_w,
            1.0,
            p.header_sep,
            0.0,
        );
    }

    // ---- Header text -----------------------------------------------------
    // Chrome lines cannot wrap without shifting every row below them, so they
    // elide instead. `chrome_w` is the content column, or the window edge when
    // that is nearer.
    let chrome_w = (win_w - text_x - 10.0).min(max_content_w).max(1.0);
    let header_baseline = (ascender * scale + crate::text::TEXT_PADDING) + top_offset;
    let header_shown = fr.truncate_to_width(&header, scale, chrome_w).into_owned();
    fr.prepare_text_for_rendering(&header_shown, text_x, header_baseline, scale, p.text);

    // ---- Error message (right of header) ---------------------------------
    if !error_msg.is_empty() {
        let err_x = text_x + fr.measure_text_width(&header_shown, scale) + 10.0;
        let err_w = (win_w - err_x - 10.0).max(1.0);
        let err_shown = fr.truncate_to_width(&error_msg, scale, err_w).into_owned();
        fr.prepare_text_for_rendering(&err_shown, err_x, header_baseline, scale, error_color);
    }

    // ---- Parent element (when navigated into a child level) ---------------
    if !parent_info.display_text.is_empty() && search_str.is_none() {
        let parent_y =
            line_height as f32 + ascender * scale + crate::text::TEXT_PADDING + top_offset;
        let parent_display = if parent_info.is_radio {
            let state = parent_info.radio_summary.as_deref().unwrap_or("");
            format!("{} [{}]", parent_info.display_text, state)
        } else {
            parent_info.display_text.clone()
        };
        let parent_display = if crate::handlers::left_leaves_this_list(&app.renderer) {
            format!("{} {parent_display}", crate::fonts::ICON_ARROW_LEFT)
        } else {
            parent_display
        };
        // The link that was followed to get here is drawn the way a link is drawn.
        let arrow_chars =
            usize::from(parent_display.starts_with(crate::fonts::ICON_ARROW_LEFT)) * 2;
        let followed = followed_link_span(&app.renderer)
            .map(|s| (s.start + arrow_chars)..(s.end + arrow_chars));
        let link_look = app.renderer.sheets.style_for(
            &[
                crate::style::StyleNode::new("ul"),
                crate::style::StyleNode::new("li"),
                crate::style::StyleNode::new("link"),
            ],
            &style_env,
        );
        // A line too long for the window is cut at its end, unless the link is out there:
        // then the front is cut instead, so the link is what you read.
        let (shown_chars, followed): (Vec<char>, Option<std::ops::Range<usize>>) = match followed {
            Some(span) if fr.measure_text_width(&parent_display, scale) > chrome_w => {
                let chars: Vec<char> = parent_display.chars().collect();
                let (shown, span) = window_on_link(
                    &|s| fr.measure_text_width(s, scale),
                    &chars,
                    arrow_chars,
                    span,
                    chrome_w,
                );
                (shown, Some(span))
            }
            other => (
                fr.truncate_to_width(&parent_display, scale, chrome_w)
                    .chars()
                    .collect(),
                other,
            ),
        };
        let parent_shown: String = shown_chars.iter().collect();
        match followed {
            Some(span) if span.start < shown_chars.len() && span.start < span.end => {
                let end = span.end.min(shown_chars.len());
                let before: String = shown_chars[..span.start].iter().collect();
                let link: String = shown_chars[span.start..end].iter().collect();
                let after: String = shown_chars[end..].iter().collect();
                let link_x = text_x + fr.measure_text_width(&before, scale);
                let after_x = link_x + {
                    fr.set_bold(link_look.bold);
                    let w = fr.measure_text_width(&link, scale);
                    fr.set_bold(false);
                    w
                };
                fr.prepare_text_for_rendering(&before, text_x, parent_y, scale, p.text);
                fr.set_bold(link_look.bold);
                let color = crate::style::readable_color(link_look.color, p.background, p.text);
                fr.prepare_text_for_rendering(&link, link_x, parent_y, scale, color);
                fr.set_bold(false);
                fr.prepare_text_for_rendering(&after, after_x, parent_y, scale, p.text);
            }
            _ => {
                fr.prepare_text_for_rendering(&parent_shown, text_x, parent_y, scale, p.text);
            }
        }
        if let Some(ref summary) = parent_info.radio_summary {
            let indent = fr.measure_text_width("    ", scale);
            let summary_x = text_x + indent;
            let summary_y = parent_y + line_height as f32;
            let display = format!("{} {}", prefix_for_display("-rc"), summary);
            let indicator_offset = if let Some(rr) = app.rect_renderer.as_mut() {
                render_radio_indicator(
                    rr,
                    &RadioType::Checked,
                    (summary_x, summary_y),
                    LineMetrics {
                        scale,
                        ascender,
                        line_h: line_height as f32,
                        em_width,
                    },
                    &p,
                )
            } else {
                0.0
            };
            fr.prepare_text_for_rendering(
                &display,
                summary_x + indicator_offset,
                summary_y,
                scale,
                p.text,
            );
        }
    }

    // ---- Search / command line -------------------------------------------
    if let Some(ref s) = search_str {
        let search_y =
            line_height as f32 + ascender * scale + crate::text::TEXT_PADDING + top_offset;
        // Keep the `search: ` label pinned and window the query around the
        // caret, so a long query elides from the front instead of running off
        // the right edge with the caret behind it.
        let pin_len = search_pin_len.min(s.len());
        let pin_w = fr.measure_text_width(&s[..pin_len], scale);
        let pin_shown = fr
            .truncate_to_width(&s[..pin_len], scale, chrome_w)
            .into_owned();
        fr.prepare_text_for_rendering(&pin_shown, text_x, search_y, scale, p.text);
        let field_x = text_x + pin_w;
        let field_w = (chrome_w - pin_w).max(1.0);
        let window = fr.caret_window(&s[pin_len..], insert_cursor, scale, field_w);
        fr.prepare_text_for_rendering(&window.text, field_x, search_y, scale, p.text);
        search_caret_x = Some(field_x + window.caret_dx);
        // Where a click puts the caret: the query only, not the count after it.
        // Visual mode only shows it.
        if search_pin_len > 0 && app.renderer.coordinate != Coordinate::VisualList {
            let query_len = match app.renderer.coordinate.base() {
                Coordinate::SimpleSearch | Coordinate::InputSearch => {
                    app.renderer.search_string.len()
                }
                _ => app.renderer.input_buffer.len(),
            };
            let src = &s[pin_len..];
            let query = &src[..query_len.min(src.len())];
            let mut x = field_x + window.text_dx;
            let mut stops = vec![(window.start, x)];
            if let Some(shown) = query.get(window.start..) {
                for (i, ch) in shown.char_indices() {
                    x += fr.measure_text_width(ch.encode_utf8(&mut [0; 4]), scale);
                    if x > field_x + field_w + 1.0 {
                        break;
                    }
                    stops.push((window.start + i + ch.len_utf8(), x));
                }
            }
            let top = line_height as f32 + top_offset;
            app.renderer.hit_map.field = vec![crate::pointer::CaretLine {
                top,
                bottom: top + line_height as f32,
                stops,
            }];
        }
    }

    // ---- List items — selection highlight rectangles ----------------------
    let selected_image_frame = crate::in_element::selected_is_image(&app.renderer);
    let list_background = ul_style.background.unwrap_or(p.background);
    // The `ul`'s background, behind the column.
    if let (Some(color), Some(rr)) = (ul_style.background, app.rect_renderer.as_mut()) {
        let top = first_item_y - ascender * scale - crate::text::TEXT_PADDING;
        let radius =
            crate::layout::RowBoxStyle::resolve(&ul_style, &style_env, max_content_w).radius;
        rr.prepare_rectangle(content_x, top, content_w, win_h - top, color, radius);
    }
    // The cursor's row is the list's own background with a border in the selection
    // colour, rounded like every background. In element mode the cursor is on a target
    // inside the row, which is also marked by its own highlight.
    // What is drawn behind a row: its border and its background, the cursor's row
    // always having one.
    let now_ms = crate::handlers::sdl_ticks() as f64;
    let reduce_motion = app.renderer.reduce_motion;
    for (
        i,
        ListItem {
            is_selected,
            style,
            row_key,
            ..
        },
    ) in list_items.iter().take(rows.len()).enumerate()
    {
        // In insert mode the border is deferred: it goes round the field being edited
        // (drawn in the text pass below), not round the full row.
        if *is_selected && renders_insert_buffer {
            continue;
        }
        let row = &rows[i];
        let x = content_x + 4.0 * em_width + row.style.margin[3];
        let colors = li_colors(
            style,
            *row_key,
            &mut app.renderer.motion,
            now_ms,
            reduce_motion,
            &p,
        );
        let background = colors.background;
        let radius = row.style.radius;
        let ring = Ring {
            width: row.style.ring,
            color: crate::style::visible_focus(
                style.ring.color,
                style.unfocused_background.unwrap_or(list_background),
                p.selected,
            ),
        };
        // A picture's row fits round the picture and its text.
        if let (true, Some(layout)) = (*is_selected, &row.image) {
            let bg_top = row.y
                - ascender * scale
                - crate::text::TEXT_PADDING
                - if layout.prefix_lines == 0 {
                    crate::text::TEXT_PADDING
                } else {
                    0.0
                };
            let img_y = if layout.prefix_lines > 0 {
                bg_top + layout.prefix_lines as f32 * line_height as f32
            } else {
                row.y - ascender * scale - crate::text::TEXT_PADDING
            };
            let bg_top = bg_top - row.style.room;
            let bg_right =
                row.content_x + layout.img_w + crate::text::TEXT_PADDING + row.style.room;
            let img_display_h = layout.image_lines as f32 * line_height as f32;
            let bg_bottom = if layout.suffix_lines > 0 {
                img_y + img_display_h + layout.suffix_lines as f32 * line_height as f32
            } else {
                img_y + layout.img_h + crate::text::TEXT_PADDING
            } + row.style.room;
            if let Some(rr) = app.rect_renderer.as_mut() {
                let (w, h) = (bg_right - x, bg_bottom - bg_top);
                focus_outline(rr, (x, bg_top, w, h), radius, ring, list_background);
                // In element mode's selected image: its frame shows in the 2 px the
                // image is inset by.
                if selected_image_frame {
                    rr.prepare_rectangle(
                        row.content_x,
                        img_y,
                        layout.img_w,
                        layout.img_h,
                        p.link,
                        0.0,
                    );
                }
            }
            continue;
        }
        if let Some(rr) = app.rect_renderer.as_mut() {
            let border = row.style.border;
            if *is_selected {
                let inner = style.unfocused_background.unwrap_or(list_background);
                focus_outline(
                    rr,
                    (x, row.box_y, row.highlight_w, row.box_h),
                    radius,
                    ring,
                    inner,
                );
            } else if border > 0.0 {
                let color = colors.border;
                rr.prepare_rectangle(x, row.box_y, row.highlight_w, row.box_h, color, radius);
                let inner = background.unwrap_or(list_background);
                rr.prepare_rectangle(
                    x + border,
                    row.box_y + border,
                    (row.highlight_w - 2.0 * border).max(0.0),
                    (row.box_h - 2.0 * border).max(0.0),
                    inner,
                    (radius - border).max(0.0),
                );
            } else if let Some(color) = background {
                rr.prepare_rectangle(x, row.box_y, row.highlight_w, row.box_h, color, radius);
            }
        }
    }

    // ---- List items — text / images ----------------------------------------
    let item_prefix_x = text_x + 4.0 * em_width;
    // Positions written during insert-mode rendering, read by caret/selection renderers below.
    let mut captured_elem_x: f32 = 0.0;
    let mut captured_elem_base_x: f32 = 0.0;
    let mut captured_elem_y: f32 = 0.0;
    let mut field_drawn = false;
    // How many of the edited field's own lines are scrolled up behind the header.
    let mut field_hidden = 0;
    // The edited field's visual lines, shared by the selection pass below and,
    // through the renderer, by Up/Down. Empty when no field is drawn.
    let mut captured_lines: Vec<sicompass_sdk::input::InputLine> = Vec::new();
    for (
        i,
        ListItem {
            label,
            line_number,
            data: item_data,
            is_selected,
            match_pos,
            ext_prefix,
            style,
            row_key,
            ..
        },
    ) in list_items.iter().take(rows.len()).enumerate()
    {
        let (item_y, content_start_x) = (rows[i].y, rows[i].content_x);
        if let Some(laid) = rows[i].boxes.as_ref() {
            let background =
                row_background(style, false, list_background, &p).unwrap_or(list_background);
            let top = item_y - ascender * scale - crate::text::TEXT_PADDING;
            let chrome_bottom = first_item_y - ascender * scale - crate::text::TEXT_PADDING;
            let prefix_x = if list_has_indicators {
                item_prefix_x + indicator_width(line_height as f32, em_width)
            } else {
                item_prefix_x
            };
            let selected_target = (app.renderer.coordinate == Coordinate::InElement
                && *is_selected)
                .then_some(app.renderer.nav_index);
            // A row taller than the window scrolls inside itself to keep the target on
            // screen.
            let scroll = match selected_target.and_then(|n| laid.targets.get(n)) {
                Some(t) => crate::boxes::scroll_to_show(
                    app.renderer.row_scroll,
                    t.y,
                    t.h,
                    win_h - top,
                    laid.height,
                ),
                None => 0.0,
            };
            app.renderer.row_scroll = scroll;
            let top = top - scroll;
            if let Some(rr) = app.rect_renderer.as_mut() {
                render_toggle_indicator(
                    rr,
                    label,
                    (item_prefix_x, item_y),
                    LineMetrics {
                        scale,
                        ascender,
                        line_h: line_height as f32,
                        em_width,
                    },
                    &p,
                );
            }
            if let Some(fr) = app.font_renderer.as_mut() {
                let (prefix, _) = split_label(label.as_str());
                let marker = crate::style::readable_color(style.marker_color, background, p.text);
                fr.prepare_text_for_rendering(
                    &prefix_for_display(prefix),
                    prefix_x,
                    item_y,
                    scale,
                    marker,
                );
            }
            // What moves is drawn in a layer of its own, cut to the list, so a box that
            // slides or grows never paints over the header.
            if laid.moving {
                crate::render::begin_layer(
                    app,
                    Some([0.0, chrome_bottom, win_w, win_h - chrome_bottom]),
                );
            }
            if let Some(fr) = app.font_renderer.as_mut() {
                draw_box_row(
                    laid,
                    fr,
                    app.rect_renderer.as_mut(),
                    app.image_renderer.as_mut(),
                    &p,
                    &mut app.renderer.motion,
                    BoxRowPlace {
                        origin: (content_start_x, top),
                        clip: (chrome_bottom, win_h),
                        row_background: background,
                        ascender,
                        selected_target,
                        row_key: *row_key,
                        now_ms,
                        env: style_env,
                        reduce_motion: app.renderer.reduce_motion,
                    },
                );
            }
            if laid.moving {
                crate::render::begin_layer(app, None);
            }
            continue;
        }

        // Draw graphical indicator (radio/checkbox) and compute x shift.
        // When any item has an indicator, all items shift their text right by the
        // same indicator_width so prefixes align across the entire list.
        let scrolled_lines = if *is_selected && renders_insert_buffer {
            field_first
        } else {
            0
        };
        if scrolled_lines == 0
            && let Some(rr) = app.rect_renderer.as_mut()
        {
            render_toggle_indicator(
                rr,
                label,
                (item_prefix_x, item_y),
                LineMetrics {
                    scale,
                    ascender,
                    line_h: line_height as f32,
                    em_width,
                },
                &p,
            );
        }
        let text_prefix_x = if list_has_indicators {
            item_prefix_x + indicator_width(line_height as f32, em_width)
        } else {
            item_prefix_x
        };

        if is_extended_search {
            // item_data is a breadcrumb, not an image path; ext_prefix carries
            // an image path for image elements.
            let right_edge = text_x + max_content_w;
            let (prefix_str, content) = split_label(label.as_str());
            if let Some(path) = ext_prefix {
                // Image result, laid out like general mode: breadcrumb + the
                // image's prefix text (tag + caption) on line 1, the image
                // below, then any trailing (suffix) text under it.
                let (prefix_text, suffix_text, _) = split_image_label(label.as_str(), path);
                let layout = rows[i].image.as_ref();
                // Match positions run over the whole label; split them around
                // the image path into the caption-prefix and caption-suffix
                // ranges so the search term highlights in both.
                let prefix_char_count = prefix_text.chars().count() as u32;
                let path_char_count = path.chars().count() as u32;
                let prefix_positions: Vec<u32> = match_pos
                    .iter()
                    .copied()
                    .filter(|&pp| pp < prefix_char_count)
                    .collect();
                let suffix_positions: Vec<u32> = match_pos
                    .iter()
                    .filter(|&&pp| pp >= prefix_char_count + path_char_count)
                    .map(|&pp| pp - prefix_char_count - path_char_count)
                    .collect();
                let img_w = layout.map(|l| l.img_w).unwrap_or(1.0).max(1.0);
                let prefix_lines = layout.map(|l| l.prefix_lines).unwrap_or(1);
                if let Some(fr) = app.font_renderer.as_mut() {
                    // Same continuous flow as a text result: the breadcrumb
                    // wraps, then the caption resumes after its last line.
                    let breadcrumb = item_data.as_deref().unwrap_or("");
                    let flow = ext_flow(
                        fr,
                        breadcrumb,
                        "",
                        &label_for_display(prefix_text),
                        scale,
                        img_w,
                        em_width,
                    );
                    for (n, (bc_line, _)) in flow.bc_lines.iter().enumerate() {
                        fr.prepare_text_for_rendering(
                            bc_line,
                            text_prefix_x,
                            item_y + n as f32 * line_height as f32,
                            scale,
                            p.ext_search,
                        );
                    }
                    let label_x = text_prefix_x + flow.content_dx;
                    let label_y = item_y + flow.content_line as f32 * line_height as f32;
                    let wrap = Some(WrapLayout {
                        first_width: flow.first_w,
                        rest_x: text_prefix_x,
                        rest_width: img_w,
                    });
                    let rr = app.rect_renderer.as_mut();
                    render_with_highlights(
                        fr,
                        rr,
                        &label_for_display(prefix_text),
                        (label_x, label_y),
                        TextLook {
                            scale,
                            ascender,
                            line_height: line_height as f32,
                            text_color: p.text,
                            highlight_color: p.scroll_search,
                            highlight_pad: 0.0,
                        },
                        &positions_for_display(prefix_text, &prefix_positions),
                        wrap,
                    );
                }
                // Image below the breadcrumb/caption flow.
                let img_top_y = item_y + prefix_lines as f32 * line_height as f32;
                if let (Some(ir), Some(layout)) = (app.image_renderer.as_mut(), layout) {
                    let img_y = img_top_y - ascender * scale - crate::text::TEXT_PADDING;
                    let border = 2.0_f32;
                    unsafe {
                        ir.prepare_image(
                            path,
                            text_prefix_x + border,
                            img_y + border,
                            layout.img_w - 2.0 * border,
                            layout.img_h - 2.0 * border,
                        );
                    }
                }
                // Trailing text below the image.
                if !suffix_text.is_empty()
                    && let (Some(fr), Some(layout)) = (app.font_renderer.as_mut(), layout)
                {
                    let suffix_y = img_top_y + layout.image_lines as f32 * line_height as f32;
                    let img_w = layout.img_w.max(1.0);
                    if suffix_positions.is_empty() {
                        fr.prepare_text_wrapped(
                            suffix_text,
                            (text_prefix_x, suffix_y),
                            scale,
                            img_w,
                            line_height as f32,
                            p.text,
                        );
                    } else {
                        let rr = app.rect_renderer.as_mut();
                        render_with_highlights(
                            fr,
                            rr,
                            suffix_text,
                            (text_prefix_x, suffix_y),
                            TextLook {
                                scale,
                                ascender,
                                line_height: line_height as f32,
                                text_color: p.text,
                                highlight_color: p.scroll_search,
                                highlight_pad: 0.0,
                            },
                            &suffix_positions,
                            Some(WrapLayout {
                                first_width: img_w,
                                rest_x: text_prefix_x,
                                rest_width: img_w,
                            }),
                        );
                    }
                }
            } else if let Some(fr) = app.font_renderer.as_mut() {
                // Render [breadcrumb in ext_search color][prefix][content] as
                // one continuous flow: the breadcrumb wraps, then the prefix and
                // content resume after its last line.
                let rest_w = (right_edge - text_prefix_x).max(1.0);
                let breadcrumb = item_data.as_deref().unwrap_or("");
                let flow = ext_flow(
                    fr,
                    breadcrumb,
                    &prefix_for_display(prefix_str),
                    content,
                    scale,
                    rest_w,
                    em_width,
                );
                for (n, (bc_line, _)) in flow.bc_lines.iter().enumerate() {
                    fr.prepare_text_for_rendering(
                        bc_line,
                        text_prefix_x,
                        item_y + n as f32 * line_height as f32,
                        scale,
                        p.ext_search,
                    );
                }
                let content_y = item_y + flow.content_line as f32 * line_height as f32;
                let prefix_x = text_prefix_x + flow.content_dx;
                fr.prepare_text_for_rendering(
                    &prefix_for_display(prefix_str),
                    prefix_x,
                    content_y,
                    scale,
                    p.text,
                );
                let content_x = text_prefix_x + flow.content_x();
                // Adjust match positions to be relative to content (subtract prefix char count)
                let prefix_char_count = prefix_str.chars().count() as u32;
                let content_positions: Vec<u32> = match_pos
                    .iter()
                    .filter(|&&p| p >= prefix_char_count)
                    .map(|&p| p - prefix_char_count)
                    .collect();
                let rr = app.rect_renderer.as_mut();
                // First content line trails the breadcrumb + prefix; wrapped
                // continuation lines drop below with a hanging indent, aligned
                // under the content rather than under the `- ` tag. Widths must
                // match what `ext_flow` reserved height for.
                render_with_highlights(
                    fr,
                    rr,
                    content,
                    (content_x, content_y),
                    TextLook {
                        scale,
                        ascender,
                        line_height: line_height as f32,
                        text_color: p.text,
                        highlight_color: p.scroll_search,
                        highlight_pad: 0.0,
                    },
                    &content_positions,
                    Some(WrapLayout {
                        first_width: flow.first_w,
                        rest_x: text_prefix_x + flow.rest_dx,
                        rest_width: (rest_w - flow.rest_dx).max(1.0),
                    }),
                );
            }
        } else if let Some(path) = item_data {
            let (prefix_text, suffix_text, has_prefix) = split_image_label(label, path);
            let (prefix_lines, img_h_precomp) = rows[i]
                .image
                .as_ref()
                .map(|l| (l.prefix_lines, l.img_h))
                .unwrap_or((0, 0.0));
            // Match positions run over the whole label; the path splits them
            // into caption-prefix and caption-suffix ranges.
            let prefix_char_count = prefix_text.chars().count() as u32;
            let path_char_count = path.chars().count() as u32;

            // Render prefix text above image (or bare "-p" when no meaningful prefix).
            // The "-p" list tag always renders at text_prefix_x; content text at content_start_x.
            let mut current_y = item_y;
            if has_prefix {
                let (tag, content) = split_label(prefix_text);
                // Content trails the "-p " tag — shift match positions past it.
                let tag_char_count = tag.chars().count() as u32;
                let content_positions: Vec<u32> = match_pos
                    .iter()
                    .filter(|&&pp| pp >= tag_char_count && pp < prefix_char_count)
                    .map(|&pp| pp - tag_char_count)
                    .collect();
                if let Some(fr) = app.font_renderer.as_mut() {
                    fr.prepare_text_for_rendering(
                        &prefix_for_display(tag),
                        text_prefix_x,
                        current_y,
                        scale,
                        p.text,
                    );
                    if !content.is_empty() {
                        // Wrap at the content column — `prefix_lines` above was
                        // reserved on that assumption.
                        let wrap_w = max_content_w.max(1.0);
                        if content_positions.is_empty() {
                            fr.prepare_text_wrapped(
                                content,
                                (content_start_x, current_y),
                                scale,
                                wrap_w,
                                line_height as f32,
                                p.text,
                            );
                        } else {
                            let rr = app.rect_renderer.as_mut();
                            render_with_highlights(
                                fr,
                                rr,
                                content,
                                (content_start_x, current_y),
                                TextLook {
                                    scale,
                                    ascender,
                                    line_height: line_height as f32,
                                    text_color: p.text,
                                    highlight_color: p.scroll_search,
                                    highlight_pad: 0.0,
                                },
                                &content_positions,
                                Some(WrapLayout {
                                    first_width: wrap_w,
                                    rest_x: content_start_x,
                                    rest_width: wrap_w,
                                }),
                            );
                        }
                    }
                }
                current_y += prefix_lines as f32 * line_height as f32;
            } else {
                if let Some(fr) = app.font_renderer.as_mut() {
                    fr.prepare_text_for_rendering(
                        &prefix_for_display(split_label(prefix_text).0.trim_end()),
                        text_prefix_x,
                        current_y,
                        scale,
                        p.text,
                    );
                }
            }

            // Render image with 2px border inset
            if let Some(ir) = app.image_renderer.as_mut() {
                let img_w = max_content_w.max(1.0);
                let img_h = if img_h_precomp > 0.0 {
                    img_h_precomp
                } else {
                    crate::layout::scaled_image_height(unsafe { ir.texture_size(path) }, img_w)
                };
                let img_y = current_y - ascender * scale - crate::text::TEXT_PADDING;
                let border = 2.0_f32;
                unsafe {
                    ir.prepare_image(
                        path,
                        content_start_x + border,
                        img_y + border,
                        img_w - 2.0 * border,
                        img_h - 2.0 * border,
                    );
                }
                current_y += (img_h / line_height as f32).ceil() * line_height as f32;
            }

            // Render suffix text below image
            if !suffix_text.is_empty() {
                let suffix_positions: Vec<u32> = match_pos
                    .iter()
                    .filter(|&&pp| pp >= prefix_char_count + path_char_count)
                    .map(|&pp| pp - prefix_char_count - path_char_count)
                    .collect();
                if let Some(fr) = app.font_renderer.as_mut() {
                    let wrap_w = max_content_w.max(1.0);
                    if suffix_positions.is_empty() {
                        fr.prepare_text_wrapped(
                            suffix_text,
                            (content_start_x, current_y),
                            scale,
                            wrap_w,
                            line_height as f32,
                            p.text,
                        );
                    } else {
                        let rr = app.rect_renderer.as_mut();
                        render_with_highlights(
                            fr,
                            rr,
                            suffix_text,
                            (content_start_x, current_y),
                            TextLook {
                                scale,
                                ascender,
                                line_height: line_height as f32,
                                text_color: p.text,
                                highlight_color: p.scroll_search,
                                highlight_pad: 0.0,
                            },
                            &suffix_positions,
                            Some(WrapLayout {
                                first_width: wrap_w,
                                rest_x: content_start_x,
                                rest_width: wrap_w,
                            }),
                        );
                    }
                }
            }
        } else if let Some(fr) = app.font_renderer.as_mut() {
            if *is_selected && renders_insert_buffer {
                let buf = insert_buf.as_str();
                let lh = line_height as f32;
                // The label, wrapped, the buffer after it, and the text after that. Same flow the height
                // reservation above reads, and the caret below has where it starts, so
                // all three stay in step.
                let FieldFlow {
                    label: label_lines,
                    first_line,
                    first_x: pfx_w,
                    segs,
                    after,
                } = field_flow(fr, &insert_prefix, buf, &insert_suffix, scale, item_max_w);
                // Non-editable, no highlight. They scroll away with the field.
                let label_lines = label_lines.iter().enumerate().map(|(n, l)| (n, 0.0, l));
                let after_lines = after.iter().map(|(n, x, l)| (*n, *x, l));
                for (n, x, line) in label_lines.chain(after_lines) {
                    let y = item_y + n as f32 * lh;
                    if n >= field_first && y - ascender * scale < win_h {
                        fr.prepare_text_for_rendering(line, text_prefix_x + x, y, scale, p.text);
                    }
                }
                let after_prefix_x = text_prefix_x + pfx_w;
                let field_y = item_y + first_line as f32 * lh;
                let hidden = field_first.saturating_sub(first_line);
                // Store positions for caret/selection rendering
                captured_elem_x = after_prefix_x;
                captured_elem_base_x = text_prefix_x;
                captured_elem_y = field_y;
                field_hidden = hidden;
                field_drawn = true;

                // A masked password's bytes do not line up with the real
                // buffer's, so its layout is not handed to Up/Down.
                if !mask_password {
                    let prefix_cols = (pfx_w / em_width.max(1.0)).round() as usize;
                    captured_lines = insert_lines_from_segments(&segs, prefix_cols);
                }
                // An empty line still counts as one space wide, so an empty
                // field remains visible.
                let seg_text = |byte_start: usize, byte_end: usize| match &buf[byte_start..byte_end]
                {
                    "" => " ",
                    s => s,
                };
                let seg_x = |n: usize| {
                    if n == 0 {
                        after_prefix_x
                    } else {
                        text_prefix_x
                    }
                };
                // One border round the whole field, like the cursor's row has in
                // general mode, but in the blue of a link.
                let right = segs
                    .iter()
                    .enumerate()
                    .map(|(n, &(s, e, _))| seg_x(n) + fr.measure_text_width(seg_text(s, e), scale))
                    .fold(after_prefix_x, f32::max);
                let last = segs.len().saturating_sub(1);
                let last_end = segs.last().map_or(after_prefix_x, |&(s, e, _)| {
                    seg_x(last) + fr.measure_text_width(seg_text(s, e), scale)
                });
                let blank = |text: &str| fr.measure_text_width(text, scale);
                let row_style = rows[i].style;
                let (left, right) = insert_field_sides(
                    &InsertFieldText {
                        prefix_x: text_prefix_x,
                        text_x: after_prefix_x,
                        text_right: right,
                        last_line_right: last_end,
                        // What goes on below the field is not beside it.
                        suffix_right: after
                            .first()
                            .filter(|&&(n, _, _)| n == first_line + last)
                            .map_or(last_end, |(_, _, text)| last_end + blank(text)),
                        gap_before: blank(
                            &insert_prefix[insert_prefix.trim_end_matches(' ').len()..],
                        ),
                        gap_after: blank(
                            &insert_suffix[..insert_suffix.len()
                                - insert_suffix.trim_start_matches(' ').len()],
                        ),
                        wrapped: segs.len() > 1,
                    },
                    row_style.ring + crate::text::TEXT_PADDING,
                );
                if let Some(rr) = app.rect_renderer.as_mut() {
                    // Round the lines from the top of the list down, when it is scrolled.
                    // Under a line of the label it keeps clear of that line's letters.
                    let room_above = if field_first < first_line {
                        -0.5 * crate::text::TEXT_PADDING
                    } else {
                        row_style.room
                    };
                    let top = field_y + hidden as f32 * lh
                        - ascender * scale
                        - crate::text::TEXT_PADDING
                        - room_above;
                    let room_below = match after.last() {
                        Some(&(n, _, _)) if n > first_line + last => 0.0,
                        _ => row_style.room,
                    };
                    let height = (segs.len().max(1) - hidden) as f32 * lh + room_above + room_below;
                    // The text in it is the palette's, so what is behind it must let
                    // that be read, whatever a stylesheet gave the list.
                    let inside =
                        crate::style::readable_color(Some(list_background), p.text, p.background);
                    let ring = Ring {
                        width: row_style.ring,
                        color: crate::style::visible_focus(Some(p.link), inside, p.selected),
                    };
                    focus_outline(
                        rr,
                        (left, top, right - left, height),
                        row_style.radius,
                        ring,
                        inside,
                    );
                }
                for (n, &(byte_start, byte_end, _)) in segs.iter().enumerate() {
                    let seg_y = field_y + n as f32 * lh;
                    if n >= hidden && seg_y - ascender * scale < win_h {
                        let text = seg_text(byte_start, byte_end);
                        fr.prepare_text_for_rendering(text, seg_x(n), seg_y, scale, p.text);
                    }
                }
            } else if is_flat_list {
                // Command/Meta: no prefix split — render the full label.
                // Use fuzzy highlights when match positions are available.
                let shown = label_for_display(label.as_str());
                let wrap_w = max_content_w.max(1.0);
                if match_pos.is_empty() {
                    fr.prepare_text_wrapped(
                        &shown,
                        (text_prefix_x, item_y),
                        scale,
                        wrap_w,
                        line_height as f32,
                        p.text,
                    );
                } else {
                    // Same uniform wrap as the branch above: highlighted items
                    // must wrap too, and the line count reserved above assumes it.
                    let rr = app.rect_renderer.as_mut();
                    render_with_highlights(
                        fr,
                        rr,
                        &shown,
                        (text_prefix_x, item_y),
                        TextLook {
                            scale,
                            ascender,
                            line_height: line_height as f32,
                            text_color: p.text,
                            highlight_color: p.scroll_search,
                            highlight_pad: 0.0,
                        },
                        match_pos,
                        Some(WrapLayout {
                            first_width: wrap_w,
                            rest_x: text_prefix_x,
                            rest_width: wrap_w,
                        }),
                    );
                }
            } else {
                let (prefix, content) = split_label(label.as_str());
                let prefix_char_count = prefix.chars().count() as u32;
                let row = &rows[i];
                let font = row.style.font_scale;
                let row_scale = scale * font;
                let row_line_h = line_height as f32 * font;
                let colors = li_colors(
                    style,
                    *row_key,
                    &mut app.renderer.motion,
                    now_ms,
                    app.renderer.reduce_motion,
                    &p,
                );
                let background = colors.background.unwrap_or(list_background);
                let wanted = colors.color;
                let text_color = crate::style::readable_color(wanted, background, p.text);
                let marker = style.marker_color.or(wanted);
                let marker_color = crate::style::readable_color(marker, background, p.text);
                let bold = style.li.bold;
                fr.set_bold(bold);
                fr.prepare_text_for_rendering(
                    &prefix_for_display(prefix),
                    text_prefix_x + row.left,
                    item_y,
                    row_scale,
                    marker_color,
                );
                if let Some(number) = line_number {
                    fr.prepare_text_for_rendering(
                        &number.to_string(),
                        line_number_x(fr, *number, content_start_x, row_scale),
                        item_y,
                        row_scale,
                        marker_color,
                    );
                }
                let content_positions: Vec<u32> = match_pos
                    .iter()
                    .filter(|&&p| p >= prefix_char_count)
                    .map(|&p| p - prefix_char_count)
                    .collect();
                let wrap_w = (max_content_w - row.style.extra_width()).max(1.0);
                let align = style.li.text_align;
                let runs = style.runs.as_slice();
                let in_element_target =
                    app.renderer.coordinate == Coordinate::InElement && *is_selected;
                // A whole row underlined (`<u>…</u>`) draws by lines too, which is where
                // the line goes.
                let underline = style.li.underline;
                // The prefix is never slanted, only what follows it.
                let italic = style.li.italic;
                fr.set_italic(italic);
                let by_lines =
                    align != crate::style::TextAlign::Left || !runs.is_empty() || underline;
                // In element mode the target is lit too, and the row keeps the rest of its
                // links and buttons looking as they do at rest.
                if by_lines && (content_positions.is_empty() || in_element_target) {
                    for (n, (line, offset)) in fr
                        .wrap_lines_with_offsets(content, row_scale, wrap_w)
                        .iter()
                        .enumerate()
                    {
                        let free = (wrap_w - fr.measure_text_width(line, row_scale)).max(0.0);
                        let mut x = content_start_x
                            + match align {
                                crate::style::TextAlign::Left => 0.0,
                                crate::style::TextAlign::Center => free / 2.0,
                                crate::style::TextAlign::Right => free,
                            };
                        let line_y = item_y + n as f32 * row_line_h;
                        let first = content[..*offset].chars().count();
                        let len = line.chars().count();
                        let chars: Vec<char> = line.chars().collect();
                        if in_element_target && let Some(rr) = app.rect_renderer.as_mut() {
                            let pad = em_width * 0.4;
                            let mut i = 0;
                            while i < len {
                                if content_positions
                                    .binary_search(&((first + i) as u32))
                                    .is_err()
                                {
                                    i += 1;
                                    continue;
                                }
                                let start = i;
                                while i < len
                                    && content_positions
                                        .binary_search(&((first + i) as u32))
                                        .is_ok()
                                {
                                    i += 1;
                                }
                                let before: String = chars[..start].iter().collect();
                                let lit: String = chars[start..i].iter().collect();
                                let (hx, hy) = (
                                    x + fr.measure_text_width(&before, row_scale) - pad,
                                    line_y - ascender * row_scale - crate::text::TEXT_PADDING
                                        + INSIDE_THE_FOCUS_BORDER,
                                );
                                let hw = fr.measure_text_width(&lit, row_scale) + 2.0 * pad;
                                rr.prepare_rectangle(
                                    hx,
                                    hy,
                                    hw,
                                    row_line_h - 2.0 * INSIDE_THE_FOCUS_BORDER,
                                    p.link,
                                    3.0,
                                );
                            }
                        }
                        for (from, to, run) in
                            crate::layout::split_at_runs(first, first + len, runs)
                        {
                            let piece: String = chars[from - first..to - first].iter().collect();
                            // The target the cursor is on shows the focus and nothing the
                            // content gave it: no pill, no link colour.
                            let lit = in_element_target
                                && content_positions.binary_search(&(from as u32)).is_ok();
                            let run = run.filter(|_| !lit);
                            // In element mode the cursor is on one target, and the rest
                            // of the buttons are quiet so that one is what you see.
                            let pill = run.and_then(|run| run.background).map(|back| {
                                if in_element_target && back == p.link {
                                    p.header_sep
                                } else {
                                    back
                                }
                            });
                            // On a pill the text is dark or light, whichever can be read.
                            let on = |back: u32| {
                                crate::style::readable_color(Some(p.text), back, p.background)
                            };
                            let color = if lit {
                                on(p.link)
                            } else {
                                run.map_or(text_color, |run| {
                                    let wanted = run.color.or(wanted);
                                    match pill {
                                        Some(back) => {
                                            crate::style::readable_color(wanted, back, on(back))
                                        }
                                        None => {
                                            crate::style::readable_color(wanted, background, p.text)
                                        }
                                    }
                                })
                            };
                            fr.set_bold(lit || run.map_or(bold, |run| run.bold));
                            fr.set_italic(!lit && run.map_or(italic, |run| run.italic));
                            let width = fr.measure_text_width(&piece, row_scale);
                            if let (Some(back), Some(rr)) = (pill, app.rect_renderer.as_mut()) {
                                // A little wider than the word, so it reads as a button.
                                let pad = em_width * 0.4;
                                rr.prepare_rectangle(
                                    x - pad,
                                    line_y - ascender * row_scale - crate::text::TEXT_PADDING
                                        + INSIDE_THE_FOCUS_BORDER,
                                    width + 2.0 * pad,
                                    row_line_h - 2.0 * INSIDE_THE_FOCUS_BORDER,
                                    back,
                                    row.style.radius,
                                );
                            }
                            fr.prepare_text_for_rendering(&piece, x, line_y, row_scale, color);
                            if run.map_or(underline, |run| run.underline)
                                && let Some(rr) = app.rect_renderer.as_mut()
                            {
                                let (uy, uh) =
                                    crate::layout::underline_rect(line_y, fr.em_px(row_scale));
                                rr.prepare_rectangle(x, uy, width, uh, color, 0.0);
                            }
                            x += width;
                        }
                    }
                    fr.set_bold(bold);
                    fr.set_italic(italic);
                } else if content_positions.is_empty() {
                    fr.prepare_text_wrapped(
                        content,
                        (content_start_x, item_y),
                        row_scale,
                        wrap_w,
                        row_line_h,
                        text_color,
                    );
                } else {
                    // Same uniform wrap as the branch above: highlighted items
                    // must wrap too, and the line count reserved above assumes it.
                    let rr = app.rect_renderer.as_mut();
                    render_with_highlights(
                        fr,
                        rr,
                        content,
                        (content_start_x, item_y),
                        TextLook {
                            scale: row_scale,
                            ascender,
                            line_height: row_line_h,
                            text_color,
                            highlight_color: p.scroll_search,
                            highlight_pad: if in_element_target {
                                em_width * 0.4
                            } else {
                                0.0
                            },
                        },
                        &content_positions,
                        Some(WrapLayout {
                            first_width: wrap_w,
                            rest_x: content_start_x,
                            rest_width: wrap_w,
                        }),
                    );
                }
                fr.set_bold(false);
                fr.set_italic(false);
            }
        }
    }

    // ---- The rows, their targets, the parent line and the edited field -----
    {
        use crate::pointer::{CaretLine, Hit, Rect};
        let ascent = ascender * scale + crate::text::TEXT_PADDING;
        let lh = line_height as f32;
        let col_w = (content_w + left_inset).min(win_w - content_x).max(1.0);
        let coord = app.renderer.coordinate;
        let chrome_bottom = first_item_y - ascent;
        if !parent_info.display_text.is_empty()
            && search_str.is_none()
            && matches!(
                coord.base(),
                Coordinate::General | Coordinate::InElement | Coordinate::Insert
            )
        {
            let lines = if parent_info.radio_summary.is_some() {
                2.0
            } else {
                1.0
            };
            app.renderer.hit_map.push(
                Rect::new(content_x, lh + top_offset, col_w, lh * lines),
                Hit::Parent,
            );
        }
        let tree_rows = matches!(coord.base(), Coordinate::General | Coordinate::InElement);
        for (i, row) in rows.iter().enumerate() {
            let n = start_index + i;
            let row_top = row.y - ascent;
            let height = shapes.get(i).map_or(lh, |s| s.height);
            // A row taller than the window passes behind the chrome above it.
            let top = row_top.max(chrome_bottom);
            let bottom = (row_top + height).min(win_h);
            app.renderer
                .hit_map
                .push(Rect::new(content_x, top, col_w, bottom - top), Hit::Row(n));
            if !tree_rows {
                continue;
            }
            if let Some(laid) = row.boxes.as_ref() {
                let scroll = if coord == Coordinate::InElement && n == list_index {
                    app.renderer.row_scroll
                } else {
                    0.0
                };
                for (t, tr) in laid.targets.iter().enumerate() {
                    let rect = Rect::new(row.content_x + tr.x, row_top - scroll + tr.y, tr.w, tr.h);
                    if rect.y + rect.h > chrome_bottom && rect.y < win_h {
                        app.renderer
                            .hit_map
                            .push(rect, Hit::Target { row: n, target: t });
                    }
                }
            } else if let (Some(fr), Some(item)) = (app.font_renderer.as_ref(), list_items.get(i)) {
                // A row of one target is used by a click on the row. A checkbox's
                // or a radio choice's is not (the click changes the row), and
                // neither is any of several.
                let targets = row_targets(&app.renderer, n);
                let toggle = get_checkbox_type(&item.label) != CheckboxType::None
                    || get_radio_type(&item.label) != RadioType::None;
                if targets.len() >= 2 || (targets.len() == 1 && toggle) {
                    let (_, content) = split_label(&item.label);
                    let at = |pick: fn(&sicompass_sdk::tags::Target) -> usize| {
                        crate::layout::target_positions(
                            fr,
                            targets.iter().map(pick),
                            content,
                            scale,
                            item_max_w,
                            lh,
                        )
                    };
                    let starts = at(|t| t.display_span.start);
                    let ends = at(|t| t.display_span.end);
                    for (t, (s, e)) in starts.iter().zip(&ends).enumerate() {
                        // One that wraps is clickable to the end of its first line.
                        let w = if e.y == s.y {
                            e.x - s.x
                        } else {
                            item_max_w - s.x
                        };
                        app.renderer.hit_map.push(
                            Rect::new(row.content_x + s.x, row_top + s.y, w.max(em_width), lh),
                            Hit::Target { row: n, target: t },
                        );
                    }
                }
            }
        }
        // The field being edited: where a click puts the caret, line by line.
        if in_insert_mode
            && field_drawn
            && let Some(fr) = app.font_renderer.as_ref()
        {
            let buf = insert_buf.as_str();
            let raw = &app.renderer.input_buffer;
            // A masked password draws one byte per character of the real value.
            let to_raw = |b: usize| {
                if mask_password {
                    raw.char_indices().nth(b).map_or(raw.len(), |(i, _)| i)
                } else {
                    b
                }
            };
            let pfx_w = captured_elem_x - captured_elem_base_x;
            let segs = insert_buf_segments(fr, buf, scale, pfx_w, item_max_w);
            let first_top = captured_elem_y - ascender * scale - crate::text::TEXT_PADDING;
            app.renderer.hit_map.field_top = first_top + field_hidden as f32 * lh;
            app.renderer.hit_map.field = segs
                .iter()
                .enumerate()
                .map(|(n, &(start, end, _))| {
                    let mut x = if n == 0 {
                        captured_elem_x
                    } else {
                        captured_elem_base_x
                    };
                    let mut stops = vec![(to_raw(start), x)];
                    for (i, ch) in buf[start..end].char_indices() {
                        x += fr.measure_text_width(ch.encode_utf8(&mut [0; 4]), scale);
                        stops.push((to_raw(start + i + ch.len_utf8()), x));
                    }
                    let top = first_top + n as f32 * lh;
                    CaretLine {
                        top,
                        bottom: top + lh,
                        stops,
                    }
                })
                .collect();
        }
    }

    // Write back element positions captured during insert-mode rendering
    app.renderer.current_element_x = captured_elem_x;
    app.renderer.current_element_base_x = captured_elem_base_x;
    app.renderer.current_element_y = captured_elem_y;
    if renders_insert_buffer && !captured_lines.is_empty() {
        app.renderer.insert_lines = captured_lines.clone();
        app.renderer.insert_lines_text = app.renderer.input_buffer.clone();
    } else {
        app.renderer.insert_lines.clear();
        app.renderer.insert_lines_text.clear();
    }

    // ---- Input-search match highlights ---------------------------------------
    // Drawn after the item text pass so these rects sit on top of the field's
    // border and what is inside it (later rects win in the rect renderer). Geometry
    // matches the caret/selection blocks below: the buffer's first line trails
    // the non-editable prefix at `captured_elem_x`, continuation lines start at
    // `captured_elem_base_x`.
    if in_input_search && !app.renderer.masks_input() {
        let matches = handlers::input_search_matches(&app.renderer);
        let current = app.renderer.input_search_current_match;
        let buf = insert_buf.clone();
        let lh = line_height as f32;
        let hl_height = lh - 2.0 * crate::text::TEXT_PADDING;

        if let Some(fr) = app.font_renderer.as_ref() {
            // `captured_lines` is the wrapped layout this buffer was just drawn
            // with; handing it over (rather than re-deriving one here) is what
            // keeps the boxes on the same rows as the glyphs.
            let rects = input_search_highlight_rects(
                fr,
                &buf,
                &captured_lines,
                &matches,
                current,
                &HighlightGeom {
                    first_x: captured_elem_x,
                    rest_x: captured_elem_base_x,
                    top_y: captured_elem_y - ascender * scale,
                    scale,
                    line_height: lh,
                    height: hl_height,
                    current_color: p.scroll_search,
                    other_color: p.ext_search,
                },
            );
            // Not on the lines scrolled up behind the header.
            let first_y = captured_elem_y - ascender * scale + (field_hidden as f32 - 0.5) * lh;
            if let Some(rr) = app.rect_renderer.as_mut() {
                for (x, y, w, h, color) in rects.into_iter().filter(|r| r.1 > first_y) {
                    rr.prepare_rectangle(x, y, w, h, color, 3.0);
                }
            }
        }
    }

    // ---- Selection highlight rectangles (behind text, rendered now) ----------
    // Selection highlights for search/command/insert modes.
    let has_sel = handlers::has_selection(&app.renderer);
    if has_sel && let Some((sel_start, sel_end)) = handlers::selection_range(&app.renderer) {
        // base_y is the cell-top Y (not the baseline) so selection rects align with glyphs
        let (base_x, base_y) = if in_insert_mode {
            (captured_elem_x, captured_elem_y - ascender * scale)
        } else {
            let prefix = search_line_label(&app.renderer);
            let pfx_w = app
                .font_renderer
                .as_ref()
                .map(|fr| fr.measure_text_width(prefix, scale))
                .unwrap_or(0.0);
            // search baseline is (line_height + ascender*scale + TEXT_PADDING); shift to cell top
            (
                text_x + pfx_w,
                line_height as f32 + crate::text::TEXT_PADDING + top_offset,
            )
        };
        let sel_height = line_height as f32 - 2.0 * crate::text::TEXT_PADDING;
        let search_buf;
        let buf = if matches!(
            app.renderer.coordinate.base(),
            Coordinate::SimpleSearch | Coordinate::InputSearch
        ) {
            search_buf = app.renderer.search_string.clone();
            search_buf.as_str()
        } else {
            insert_buf.as_str()
        };

        // The edited field selects along the same wrapped lines it was
        // drawn with; a search bar never wraps, so `\n` is all it needs.
        let sel_lines = if in_insert_mode && !captured_lines.is_empty() {
            std::mem::take(&mut captured_lines)
        } else {
            sicompass_sdk::input::hard_lines(buf)
        };

        if let Some(fr) = app.font_renderer.as_ref() {
            for (line, clamp_start, clamp_end) in
                sicompass_sdk::input::selection_spans(&sel_lines, sel_start, sel_end)
            {
                if in_insert_mode && line < field_hidden {
                    continue;
                }
                let line_start_off = sel_lines[line].start;
                let line_x = if in_insert_mode && line > 0 {
                    captured_elem_base_x
                } else {
                    base_x
                };
                let line_y = base_y + line as f32 * line_height as f32;

                let x_start =
                    line_x + fr.measure_text_width(&buf[line_start_off..clamp_start], scale);
                let x_end = line_x + fr.measure_text_width(&buf[line_start_off..clamp_end], scale);
                let sel_w = x_end - x_start;
                if sel_w > 0.0
                    && let Some(rr) = app.rect_renderer.as_mut()
                {
                    rr.prepare_rectangle(x_start, line_y, sel_w, sel_height, p.scroll_search, 0.0);
                }
            }
        }
    }

    // ---- Caret rectangle (on top of text) ------------------------------------
    if caret_visible {
        let lh = line_height as f32;
        let caret_h = lh - 2.0 * crate::text::TEXT_PADDING;

        // Note: `in_insert_mode` excludes InputSearch, so an InputSearch caret
        // falls through to the search-field branch below even though the
        // element buffer is rendered inline behind it.
        if in_insert_mode {
            // Insert mode caret using stored element position. The buffer
            // wraps, so the caret's row comes from the same segmentation the
            // draw used — counting newlines would put it on the wrong line.
            let buf = insert_buf.as_str();
            let pos = insert_cursor.min(buf.len());
            let pfx_w = captured_elem_x - captured_elem_base_x;
            let (cursor_line, line_start_off) = app
                .font_renderer
                .as_ref()
                .map(|fr| insert_buf_segments(fr, buf, scale, pfx_w, item_max_w))
                .and_then(|segs| {
                    segs.iter()
                        .rposition(|&(byte_start, _, _)| byte_start <= pos)
                        .map(|n| (n, segs[n].0))
                })
                .unwrap_or((0, 0));
            let line_x = if cursor_line == 0 {
                captured_elem_x
            } else {
                captured_elem_base_x
            };
            let col_text = &buf[line_start_off..pos];
            let caret_x = if let Some(fr) = app.font_renderer.as_ref() {
                line_x + fr.measure_text_width(col_text, scale)
            } else {
                line_x
            };
            // Shift from baseline to cell top + padding so the caret sits inside the row
            let caret_y = captured_elem_y - ascender * scale + cursor_line as f32 * lh;
            if cursor_line >= field_hidden
                && let Some(rr) = app.rect_renderer.as_mut()
            {
                rr.prepare_rectangle(caret_x, caret_y, 2.0, caret_h, p.text, 0.0);
            }
        } else if matches!(
            app.renderer.coordinate,
            Coordinate::SimpleSearch
                | Coordinate::ExtendedSearch
                | Coordinate::Command
                | Coordinate::SecondCommand
                | Coordinate::ScrollSearch
                | Coordinate::InputSearch
                | Coordinate::TabSwitcher
                | Coordinate::Paste
                | Coordinate::Goto
                | Coordinate::Meta
        ) {
            // search_y is the baseline — shift to cell top + padding
            let search_y =
                line_height as f32 + ascender * scale + crate::text::TEXT_PADDING + top_offset;
            let caret_top_y = search_y - ascender * scale;
            // Position comes from the windowed draw above, so the caret follows
            // the query when a long one elides from the front.
            if let Some(caret_x) = search_caret_x
                && let Some(rr) = app.rect_renderer.as_mut()
            {
                rr.prepare_rectangle(caret_x, caret_top_y, 2.0, caret_h, p.text, 0.0);
            }
        }
    }

    // Suppress unused-variable warnings for snapshots only used by caret/selection
    let _ = (insert_sel, insert_prefix, insert_suffix);
}

// ---------------------------------------------------------------------------
// Scroll mode rendering
// ---------------------------------------------------------------------------

/// Per-item vertical layout for scroll mode. Each item renders its element
/// content, indented one step per level below the entered list: wrapped text
/// for text items, a scaled image (with caption text above and below it) for
/// image items.
struct ScrollItemLayout {
    /// Virtual-space (pre-scroll) pixel top of the item.
    top: i32,
    /// Full item height in pixels.
    height: i32,
    /// Horizontal indent in pixels: one [`scroll_indent_step`] per level below
    /// the entered list.
    indent: f32,
    /// Image layout for image items; `None` for text items.
    img: Option<ScrollImg>,
}

/// Image-item layout within a scroll-mode row: the scaled image plus the
/// wrapped caption text rendered above (prefix) and below (suffix) it.
struct ScrollImg {
    /// `(display_w, display_h)` of the scaled image.
    img_w: f32,
    img_h: f32,
    /// Number of line-height rows the image itself occupies.
    image_lines: usize,
    /// Wrapped lines of caption text rendered above the image.
    caption_prefix_lines: usize,
}

/// Display caption text wrapped around an image item's path: `(prefix, suffix)`,
/// each trimmed. `prefix` is the text between the `-p` list tag and the path;
/// `suffix` is the text after the path. Either may be empty.
fn scroll_image_caption<'a>(label: &'a str, path: &str) -> (&'a str, &'a str) {
    let (prefix_text, suffix_text, _) = split_image_label(label, path);
    let (_, caption_prefix) = split_label(prefix_text);
    (caption_prefix.trim(), suffix_text.trim())
}

/// Display-stripped `(list_prefix, content)` parts of a scroll-mode label.
/// `list_prefix` is the type tag (`-`, `+`, `-c`, …) with no trailing space;
/// `content` is the element text. Mirrors general-mode column alignment.
fn scroll_item_parts(label: &str) -> (std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>) {
    // Nothing to strip: no tag and no escape. This is looked at for every row of a list
    // that can be very long.
    if !label.contains(['<', '\\']) {
        let (prefix, content) = split_label(label);
        return (prefix.trim_end().into(), content.into());
    }
    let display = sicompass_sdk::tags::strip_display(label);
    let (prefix, content) = split_label(&display);
    (
        prefix.trim_end().to_owned().into(),
        content.to_owned().into(),
    )
}

/// How far scroll mode indents each level. An item's dash or arrow is drawn
/// `gutter` (the radio/checkbox indicator's room, 0 when the list has none)
/// right of its prefix column, and its text `max_prefix_px` right of it, so
/// this step puts a child's dash or arrow under its parent's first letter.
fn scroll_indent_step(max_prefix_px: f32, gutter: f32) -> f32 {
    (max_prefix_px - gutter).max(0.0)
}

/// Width an item's content wraps at: the content column minus its indent.
fn scroll_item_width(max_w: f32, indent: f32) -> f32 {
    (max_w - indent).max(1.0)
}

/// The height of one scroll-mode item in lines, and where its picture goes if it is one.
/// `image_size` is the picture's own, `None` while it is not known.
fn measure_scroll_item(
    fr: &crate::text::FontRenderer,
    item: &crate::app_state::RenderListItem,
    image_size: Option<(u32, u32)>,
    item_w: f32,
    scale: f32,
    line_height: i32,
) -> (usize, Option<ScrollImg>) {
    let Some(path) = &item.data else {
        let (_, content) = scroll_item_parts(&item.label);
        return (fr.count_wrapped_lines(&content, scale, item_w).max(1), None);
    };
    let img_w = item_w;
    let img_h = match image_size {
        Some((tw, th)) if tw != 0 => img_w * th as f32 / tw as f32,
        _ => img_w,
    };
    let image_lines = ((img_h / line_height as f32).ceil() as usize).max(1);
    let (caption_prefix, caption_suffix) = scroll_image_caption(&item.label, path);
    let lines_of = |caption: &str| {
        if caption.is_empty() {
            0
        } else {
            fr.count_wrapped_lines(caption, scale, item_w).max(1)
        }
    };
    let caption_prefix_lines = lines_of(caption_prefix);
    let lines = caption_prefix_lines + image_lines + lines_of(caption_suffix);
    (
        lines,
        Some(ScrollImg {
            img_w,
            img_h,
            image_lines,
            caption_prefix_lines,
        }),
    )
}

/// What a [`ScrollLayout`] was worked out for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ScrollKey {
    list: u64,
    rows: usize,
    scale: f32,
    line_height: i32,
    max_w: f32,
    /// How far each level is indented.
    indent_step: f32,
}

/// Where every item of the scroll-mode list is, from the top of the first. Every item is
/// measured for it, so it is worked out once for a list and kept from frame to frame.
#[derive(Debug, Clone)]
pub(crate) struct ScrollLayout {
    key: ScrollKey,
    /// The top of each item, and after them the bottom of the last.
    tops: Vec<i32>,
    /// See [`ScrollItemLayout::indent`].
    indents: Vec<f32>,
    /// The items that are pictures, in order, and the size of each once it is known.
    images: Vec<(usize, Option<(u32, u32)>)>,
    /// What scroll search last looked for, and every place that has it.
    hits: Option<(String, Vec<ScrollMatch>)>,
}

impl ScrollLayout {
    /// The layout for `key`: `kept` if it is that one and its pictures still have their
    /// sizes. Looked at are those not known yet, and those within `near`, in pixels.
    fn of(
        kept: Option<Self>,
        key: ScrollKey,
        rows: &[crate::app_state::RenderListItem],
        fr: &crate::text::FontRenderer,
        ir: Option<&mut crate::image::ImageRenderer>,
        near: std::ops::Range<i32>,
    ) -> Self {
        let mut size_of = {
            let mut ir = ir;
            move |i: usize| {
                let path = rows.get(i)?.data.as_deref()?;
                ir.as_deref_mut()
                    .and_then(|ir| unsafe { ir.texture_size(path) })
            }
        };
        let Some(mut layout) = kept.filter(|kept| kept.key == key) else {
            let images = rows
                .iter()
                .enumerate()
                .filter(|(_, item)| item.data.is_some())
                .map(|(i, _)| (i, size_of(i)))
                .collect();
            return Self::measure(key, rows, fr, images);
        };
        let on_screen = layout.rows_between(near);
        let mut resized = false;
        for (i, size) in &mut layout.images {
            if size.is_some() && !on_screen.contains(i) {
                continue;
            }
            let now = size_of(*i);
            if now.is_some() && now != *size {
                *size = now;
                resized = true;
            }
        }
        if resized {
            return Self::measure(key, rows, fr, layout.images);
        }
        layout
    }

    fn measure(
        key: ScrollKey,
        rows: &[crate::app_state::RenderListItem],
        fr: &crate::text::FontRenderer,
        images: Vec<(usize, Option<(u32, u32)>)>,
    ) -> Self {
        let indents: Vec<f32> = crate::list::scroll_indent_levels(rows)
            .into_iter()
            .map(|level| (level as f32 * key.indent_step).min(key.max_w / 2.0))
            .collect();
        // Most items are a short line, and need no measuring to know that they fit.
        let widest = fr.widest_ascii_advance() * key.scale;
        let mut sizes = images.iter().map(|(_, size)| *size);
        let mut tops = Vec::with_capacity(rows.len() + 1);
        let mut y: i32 = 0;
        tops.push(y);
        for (item, &indent) in rows.iter().zip(&indents) {
            let item_w = scroll_item_width(key.max_w, indent);
            let size = item.data.as_ref().and_then(|_| sizes.next().flatten());
            let label = item.label.as_str();
            let fits = item.data.is_none()
                && (label.len() + 1) as f32 * widest <= item_w
                && label.is_ascii()
                && !label.contains(['\n', '\t', '<', '\\']);
            let lines = if fits {
                1
            } else {
                measure_scroll_item(fr, item, size, item_w, key.scale, key.line_height).0
            };
            y += lines as i32 * key.line_height;
            tops.push(y);
        }
        ScrollLayout {
            key,
            tops,
            indents,
            images,
            hits: None,
        }
    }

    fn total_height(&self) -> i32 {
        self.tops.last().copied().unwrap_or(0)
    }

    /// The top of item `i`, the first one's when there is none.
    fn top(&self, i: usize) -> i32 {
        if i < self.indents.len() {
            self.tops[i]
        } else {
            0
        }
    }

    /// The items with a part between these heights.
    fn rows_between(&self, px: std::ops::Range<i32>) -> std::ops::Range<usize> {
        let first = self.tops.partition_point(|&top| top <= px.start);
        let end = self.tops.partition_point(|&top| top < px.end);
        let end = end.min(self.indents.len());
        first.saturating_sub(1).min(end)..end
    }

    fn item(
        &self,
        fr: &crate::text::FontRenderer,
        rows: &[crate::app_state::RenderListItem],
        i: usize,
    ) -> ScrollItemLayout {
        let indent = self.indents[i];
        let img = rows[i].data.as_ref().and_then(|_| {
            let size = self
                .images
                .binary_search_by_key(&i, |(at, _)| *at)
                .ok()
                .and_then(|n| self.images[n].1);
            let item_w = scroll_item_width(self.key.max_w, indent);
            let key = &self.key;
            measure_scroll_item(fr, &rows[i], size, item_w, key.scale, key.line_height).1
        });
        ScrollItemLayout {
            top: self.tops[i],
            height: self.tops[i + 1] - self.tops[i],
            indent,
            img,
        }
    }

    /// The searchable text of item `i`, as it is wrapped. Each segment's text is exactly
    /// what the item renders at its indented content column, so wrap offsets and highlight
    /// rects line up: element content for text items, or the caption text above and below
    /// the image for image items.
    fn segments(
        &self,
        fr: &crate::text::FontRenderer,
        rows: &[crate::app_state::RenderListItem],
        i: usize,
    ) -> Vec<SearchSegment> {
        let l = self.item(fr, rows, i);
        let label = rows[i].label.as_str();
        let item_w = scroll_item_width(self.key.max_w, l.indent);
        let one_line = l.height == self.key.line_height;
        let segment = |below_image: bool, text: &str, virtual_top: i32| SearchSegment {
            below_image,
            text: text.to_owned(),
            wrap: if one_line {
                vec![(text.to_owned(), 0)]
            } else {
                fr.wrap_lines_with_offsets(text, self.key.scale, item_w)
            },
            virtual_top,
        };
        let (Some(path), Some(img)) = (&rows[i].data, l.img.as_ref()) else {
            return vec![segment(false, &scroll_item_parts(label).1, l.top)];
        };
        let (caption_prefix, caption_suffix) = scroll_image_caption(label, path);
        let mut segments = Vec::new();
        if !caption_prefix.is_empty() {
            segments.push(segment(false, caption_prefix, l.top));
        }
        if !caption_suffix.is_empty() {
            let lines = (img.caption_prefix_lines + img.image_lines) as i32;
            let top = l.top + lines * self.key.line_height;
            segments.push(segment(true, caption_suffix, top));
        }
        segments
    }

    /// Look for `query` in every item, unless that was what was last looked for. The
    /// matches come out ordered by vertical position: the items are, and
    /// `find_matches_ci` returns hits left-to-right.
    fn search(
        &mut self,
        fr: &crate::text::FontRenderer,
        rows: &[crate::app_state::RenderListItem],
        query: &str,
    ) {
        let last = self.hits.take();
        if last.as_ref().is_some_and(|(q, _)| q == query) {
            self.hits = last;
            return;
        }
        // With more letters after it, a query is only found where it was before.
        let among: Option<Vec<usize>> = last
            .filter(|(q, _)| !q.is_empty() && query.is_ascii() && query.starts_with(q.as_str()))
            .map(|(_, hits)| {
                let mut among: Vec<usize> = hits.iter().map(|hit| hit.item_idx).collect();
                among.dedup();
                among
            });
        let mut hits = Vec::new();
        let mut look = |i: usize| {
            // Most items are one line of text, and there is nothing to wrap in them. In
            // the others, wrapping costs more than looking.
            if rows[i].data.is_none() {
                let (_, text) = scroll_item_parts(&rows[i].label);
                let found = handlers::find_matches_ci(&text, query);
                let one_line = self.tops[i + 1] - self.tops[i] == self.key.line_height;
                if found.is_empty() || one_line {
                    hits.extend(found.into_iter().map(|(byte_off, mlen)| ScrollMatch {
                        item_idx: i,
                        below_image: false,
                        byte_off,
                        mlen,
                        virtual_y: self.tops[i],
                    }));
                    return;
                }
            }
            for seg in self.segments(fr, rows, i) {
                for (byte_off, mlen) in handlers::find_matches_ci(&seg.text, query) {
                    hits.push(ScrollMatch {
                        item_idx: i,
                        below_image: seg.below_image,
                        byte_off,
                        mlen,
                        virtual_y: seg.virtual_top
                            + seg.line_of(byte_off) as i32 * self.key.line_height,
                    });
                }
            }
        };
        match among {
            _ if query.is_empty() => {}
            Some(among) => among.into_iter().for_each(&mut look),
            None => (0..rows.len()).for_each(&mut look),
        }
        self.hits = Some((query.to_owned(), hits));
    }
}

/// What the reader looks at in scroll mode, to keep it in place when the levels below
/// come in ([`crate::scroll_fill`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ScrollAnchor {
    /// The first item on screen, and how much of it is above the screen.
    item: sicompass_sdk::ffon::IdArray,
    above: i32,
    /// The current match of a search: its item, and where in it it is.
    hit: Option<(sicompass_sdk::ffon::IdArray, bool, usize)>,
}

/// What is on screen now, `None` when scroll mode has not been drawn yet.
pub(crate) fn scroll_anchor(r: &AppRenderer) -> Option<ScrollAnchor> {
    let layout = r
        .scroll_layout
        .as_ref()
        .filter(|layout| layout.key.list == r.list_revision && r.text_scroll_offset >= 0)?;
    let offset = r.text_scroll_offset;
    let first = layout.rows_between(offset..offset + 1).next()?;
    let hit = layout
        .hits
        .as_ref()
        .filter(|_| r.coordinate == Coordinate::ScrollSearch)
        .and_then(|(_, hits)| hits.get(r.scroll_search_current_match))
        .and_then(|hit| {
            let item = r.total_list.get(hit.item_idx)?;
            Some((item.id.clone(), hit.below_image, hit.byte_off))
        });
    Some(ScrollAnchor {
        item: r.total_list.get(first)?.id.clone(),
        above: offset - layout.top(first),
        hit,
    })
}

impl ScrollAnchor {
    /// The scroll offset and the current match that keep it where it was, in the new
    /// `rows`. What is not there any more leaves `offset` and `current` as they are.
    fn keep(
        &self,
        layout: &ScrollLayout,
        rows: &[crate::app_state::RenderListItem],
        offset: i32,
        current: usize,
    ) -> (i32, usize) {
        let place = |id: &sicompass_sdk::ffon::IdArray| rows.iter().position(|row| row.id == *id);
        let offset = place(&self.item).map_or(offset, |i| layout.top(i) + self.above);
        let current = self
            .hit
            .as_ref()
            .and_then(|(id, below_image, at)| {
                let i = place(id)?;
                let (_, hits) = layout.hits.as_ref()?;
                hits.iter().position(|hit| {
                    (hit.item_idx, hit.below_image, hit.byte_off) == (i, *below_image, *at)
                })
            })
            .unwrap_or(current);
        (offset, current)
    }
}

/// Draw wrapped `text` at `x`, one line per row from `top`, skipping rows
/// outside `[clip_y, win_h)`.
#[allow(clippy::too_many_arguments)]
fn render_scroll_lines(
    fr: &mut crate::text::FontRenderer,
    text: &str,
    x: f32,
    top: f32,
    width: f32,
    scale: f32,
    ascender: f32,
    lh: f32,
    clip_y: f32,
    win_h: f32,
    color: u32,
) {
    for (n, (line, _)) in fr
        .wrap_lines_with_offsets(text, scale, width)
        .iter()
        .enumerate()
    {
        let line_top = top + n as f32 * lh;
        if line_top + lh <= clip_y {
            continue;
        }
        if line_top >= win_h {
            break;
        }
        let baseline = line_top + ascender * scale + crate::text::TEXT_PADDING;
        fr.prepare_text_for_rendering(line, x, baseline, scale, color);
    }
}

/// Render one scroll-mode item, shifted right by its indent: the list prefix
/// in the left column (a graphical radio/checkbox indicator plus its `-c`/`-r`
/// tag, or a plain `-`/`+` tag) on the item's first row, and the element
/// content at `content_x` — wrapped text, or an image's caption prefix text,
/// the scaled image, and its caption suffix text. Lines/images outside
/// `[clip_y, win_h)` are clipped.
#[allow(clippy::too_many_arguments)]
fn render_scroll_item(
    fr: &mut crate::text::FontRenderer,
    mut rr: Option<&mut crate::rectangle::RectangleRenderer>,
    ir: Option<&mut crate::image::ImageRenderer>,
    label: &str,
    img_data: &Option<String>,
    layout: &ScrollItemLayout,
    item_top_screen: f32,
    scale: f32,
    ascender: f32,
    line_height: i32,
    em_width: f32,
    list_has_indicators: bool,
    prefix_x: f32,
    content_x: f32,
    content_w: f32,
    clip_y: f32,
    win_h: f32,
    p: &crate::app_state::ColorPalette,
    look: &ScrollLook,
) {
    let lh = line_height as f32;
    if let (Some(color), Some(rr)) = (look.background, rr.as_deref_mut()) {
        // Clipped by hand: a scrolled row must not paint over the header.
        let top = item_top_screen.max(clip_y);
        let bottom = (item_top_screen + layout.height as f32).min(win_h);
        if bottom > top {
            rr.prepare_rectangle(
                prefix_x + layout.indent,
                top,
                content_x - prefix_x + scroll_item_width(content_w, layout.indent),
                bottom - top,
                color,
                look.radius,
            );
        }
    }
    fr.set_bold(look.bold);
    let prefix_x = prefix_x + layout.indent;
    let content_x = content_x + layout.indent;
    let content_w = scroll_item_width(content_w, layout.indent);
    let (list_prefix, content) = scroll_item_parts(label);

    // First row: list prefix (and indicator) in the left column.
    if item_top_screen + lh > clip_y && item_top_screen < win_h {
        let baseline = item_top_screen + ascender * scale + crate::text::TEXT_PADDING;
        // When any item in the list carries an indicator, every item reserves
        // the same indicator-width gutter so the text prefixes stay aligned.
        let text_prefix_x = if list_has_indicators {
            prefix_x + indicator_width(lh, em_width)
        } else {
            prefix_x
        };
        // Graphical radio/checkbox indicator (matches general mode).
        if let Some(rr) = rr {
            render_toggle_indicator(
                rr,
                label,
                (prefix_x, baseline),
                LineMetrics {
                    scale,
                    ascender,
                    line_h: lh,
                    em_width,
                },
                p,
            );
        }
        if !list_prefix.is_empty() {
            fr.prepare_text_for_rendering(
                &prefix_for_display(&list_prefix),
                text_prefix_x,
                baseline,
                scale,
                look.marker,
            );
        }
        if let Some(number) = look.line_number {
            fr.prepare_text_for_rendering(
                &number.to_string(),
                line_number_x(fr, number, content_x, scale),
                baseline,
                scale,
                look.marker,
            );
        }
    }

    let content_top = item_top_screen;
    if let (Some(path), Some(img)) = (img_data, layout.img.as_ref()) {
        let (caption_prefix, caption_suffix) = scroll_image_caption(label, path);
        // Caption text rendered above the image, at the content column.
        render_scroll_lines(
            fr,
            caption_prefix,
            content_x,
            content_top,
            content_w,
            scale,
            ascender,
            lh,
            clip_y,
            win_h,
            look.color,
        );
        let img_top = content_top + img.caption_prefix_lines as f32 * lh;
        if img_top + img.img_h > clip_y
            && img_top < win_h
            && let Some(ir) = ir
        {
            let border = 2.0_f32;
            // Clip vertically so a scrolled image never bleeds over the
            // header / tabs band (or below the window).
            unsafe {
                ir.prepare_image_clipped(
                    path,
                    [
                        content_x + border,
                        img_top + border,
                        img.img_w - 2.0 * border,
                        img.img_h - 2.0 * border,
                    ],
                    clip_y,
                    win_h,
                );
            }
        }
        // Caption text rendered below the image.
        let suffix_top = img_top + img.image_lines as f32 * lh;
        render_scroll_lines(
            fr,
            caption_suffix,
            content_x,
            suffix_top,
            content_w,
            scale,
            ascender,
            lh,
            clip_y,
            win_h,
            look.color,
        );
    } else {
        render_scroll_lines(
            fr,
            &content,
            content_x,
            content_top,
            content_w,
            scale,
            ascender,
            lh,
            clip_y,
            win_h,
            look.color,
        );
    }
    fr.set_bold(false);
}

/// What a row's style changes in the scroll view, which reads as one flow of text: no
/// focus, one font size, and a picture or two instead of a grid.
struct ScrollLook {
    line_number: Option<usize>,
    background: Option<u32>,
    color: u32,
    marker: u32,
    bold: bool,
    radius: f32,
}

fn scroll_look(
    style: &crate::layout::RowStyle,
    env: &crate::style::StyleEnv,
    column: f32,
    p: &crate::app_state::ColorPalette,
) -> ScrollLook {
    let behind = style.li.background.unwrap_or(p.background);
    let wanted = style.li.color;
    ScrollLook {
        line_number: None,
        background: style.li.background,
        color: crate::style::readable_color(wanted, behind, p.text),
        marker: crate::style::readable_color(style.marker_color.or(wanted), behind, p.text),
        bold: style.li.bold,
        radius: crate::layout::RowBoxStyle::resolve(&style.li, env, column).radius,
    }
}

/// Render the recursively-flattened list with pixel-smooth scrolling.
/// Each item shows its content (text or image), indented by its level.
/// Returns `(total_height_px, resolved_scroll_offset_px)`.
#[allow(clippy::too_many_arguments)]
fn render_scroll_full(
    fr: &mut crate::text::FontRenderer,
    rr: Option<&mut crate::rectangle::RectangleRenderer>,
    ir: Option<&mut crate::image::ImageRenderer>,
    rows: &RowSource,
    layout: &ScrollLayout,
    list_has_indicators: bool,
    list_index: usize,
    text_scroll_offset: i32,
    scale: f32,
    line_height: i32,
    ascender: f32,
    em_width: f32,
    text_x: f32,
    max_prefix_px: f32,
    win_h: f32,
    top_offset: f32,
    p: &crate::app_state::ColorPalette,
    env: &crate::style::StyleEnv,
) -> (i32, i32) {
    let clip_y = line_height as f32 + top_offset;
    let viewport_h = win_h - clip_y;
    // List prefix sits in a left column; content aligns here.
    let content_x = text_x + max_prefix_px;
    let total_height = layout.total_height();

    // Resolve sentinel (-1): place the selected item at viewport top.
    let max_offset = (total_height - viewport_h as i32).max(0);
    let scroll_offset = if text_scroll_offset < 0 {
        layout.top(list_index).min(max_offset)
    } else {
        text_scroll_offset.clamp(0, max_offset)
    };

    // Plain scroll mode is a continuous reading view — no focused-element
    // highlight (search sub-modes highlight matches instead).

    // Render visible items.
    render_scroll_items(
        fr,
        rr,
        ir,
        rows,
        layout,
        scroll_offset,
        list_has_indicators,
        scale,
        line_height,
        ascender,
        em_width,
        text_x,
        content_x,
        clip_y,
        win_h,
        p,
        env,
    );

    (total_height, scroll_offset)
}

/// Draw the items on screen.
#[allow(clippy::too_many_arguments)]
fn render_scroll_items(
    fr: &mut crate::text::FontRenderer,
    mut rr: Option<&mut crate::rectangle::RectangleRenderer>,
    mut ir: Option<&mut crate::image::ImageRenderer>,
    rows: &RowSource,
    layout: &ScrollLayout,
    scroll_offset: i32,
    list_has_indicators: bool,
    scale: f32,
    line_height: i32,
    ascender: f32,
    em_width: f32,
    text_x: f32,
    content_x: f32,
    clip_y: f32,
    win_h: f32,
    p: &crate::app_state::ColorPalette,
    env: &crate::style::StyleEnv,
) {
    let max_w = layout.key.max_w;
    let bottom = scroll_offset + (win_h - clip_y).ceil() as i32;
    for i in layout.rows_between(scroll_offset..bottom) {
        let Some(item) = rows.item(i) else {
            continue;
        };
        let l = layout.item(fr, &rows.r.total_list, i);
        render_scroll_item(
            fr,
            rr.as_deref_mut(),
            ir.as_deref_mut(),
            &item.label,
            &item.data,
            &l,
            clip_y + (l.top - scroll_offset) as f32,
            scale,
            ascender,
            line_height,
            em_width,
            list_has_indicators,
            text_x,
            content_x,
            max_w,
            clip_y,
            win_h,
            p,
            &ScrollLook {
                line_number: item.line_number,
                ..scroll_look(&item.style, env, max_w, p)
            },
        );
    }
}

struct ScrollSearchResult {
    total_height: i32,
    match_count: usize,
    current_match: usize,
    /// List index of the item containing the current match — written back to
    /// `list_index` so Enter navigates to the right element.
    current_item: usize,
    /// Wrapped line of text holding the current match. Matches are only locatable
    /// here (finding them needs font metrics and wrap offsets), so the caller
    /// announces this line on explicit Up/Down navigation — the handlers cannot.
    /// `None` when there are no matches.
    current_match_line: Option<String>,
    /// How far below the top of the viewport the current match is, in pixels.
    current_match_y: i32,
    scroll_offset: i32,
}

/// One searchable text region within a scroll-search row. A text item
/// contributes a single segment; an image item contributes two — the caption
/// text above the image and the caption text below it — since the image
/// splits them into separate regions.
struct SearchSegment {
    /// The caption under an image item's picture.
    below_image: bool,
    /// The searchable text.
    text: String,
    /// Wrapped lines of `text`: `(line, byte_offset_into_text)`.
    wrap: Vec<(String, usize)>,
    /// Virtual-space (pre-scroll) pixel top of the segment's first line.
    virtual_top: i32,
}

impl SearchSegment {
    /// The wrapped line that holds byte `at` of the text.
    fn line_of(&self, at: usize) -> usize {
        self.wrap
            .partition_point(|(_, off)| *off <= at)
            .saturating_sub(1)
    }
}

/// A single case-insensitive query hit located within a `SearchSegment`.
#[derive(Debug, Clone, PartialEq)]
struct ScrollMatch {
    /// Index of the row it is in, and whether it is in the caption under its picture.
    item_idx: usize,
    below_image: bool,
    byte_off: usize,
    mlen: usize,
    /// Virtual-space pixel top of the wrapped line containing the hit.
    virtual_y: i32,
}

/// Render a scroll search (Ctrl+F) across the flattened list's element content.
/// Returns computed state for write-back.
#[allow(clippy::too_many_arguments)]
fn render_scroll_search_full(
    fr: &mut crate::text::FontRenderer,
    mut rr: Option<&mut crate::rectangle::RectangleRenderer>,
    ir: Option<&mut crate::image::ImageRenderer>,
    rows: &RowSource,
    layout: &mut ScrollLayout,
    list_has_indicators: bool,
    list_index: usize,
    text_scroll_offset: i32,
    search_query: &str,
    cursor_position: usize,
    caret_visible: bool,
    selection: Option<(usize, usize)>,
    search_current_match: usize,
    needs_position: bool,
    snap: bool,
    page: Option<crate::app_state::ScrollSearchPage>,
    scale: f32,
    line_height: i32,
    ascender: f32,
    em_width: f32,
    text_x: f32,
    max_prefix_px: f32,
    max_content_w: f32,
    win_h: f32,
    top_offset: f32,
    p: &crate::app_state::ColorPalette,
    env: &crate::style::StyleEnv,
) -> ScrollSearchResult {
    // Tabs band + header + search bar occupy three line_heights from the top.
    let clip_y = line_height as f32 * 2.0 + top_offset;
    let viewport_h = win_h - clip_y;
    let lh = line_height as f32;
    // List prefix sits in a left column; content aligns here.
    let content_x = text_x + max_prefix_px;
    let total_height = layout.total_height();
    let items = &rows.r.total_list;

    layout.search(fr, items, search_query);
    let layout = &*layout;
    let all_matches: &[ScrollMatch] = layout.hits.as_ref().map_or(&[], |(_, hits)| hits);
    let match_count = all_matches.len();

    let viewport_top = if text_scroll_offset < 0 {
        layout.top(list_index)
    } else {
        text_scroll_offset
    };

    // Select current match (see original scroll-search docs): on entry/typing
    // pick the first match visible in the viewport; on explicit nav use clamped.
    let max_offset = (total_height - viewport_h as i32).max(0);
    let current_match = if match_count == 0 {
        0
    } else {
        let clamped = search_current_match.min(match_count - 1);
        if let Some(page) = page {
            // PgUp/PgDn: the match nearest where the current one was on screen,
            // or the end the key was heading for when the text could not move.
            if page.moved {
                let goal = viewport_top.clamp(0, max_offset) + page.screen_y;
                all_matches
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, m)| (m.virtual_y - goal).abs())
                    .map_or(clamped, |(i, _)| i)
            } else if page.down {
                match_count - 1
            } else {
                0
            }
        } else if needs_position {
            // They are in order of height.
            let first = all_matches.partition_point(|m| m.virtual_y + line_height <= viewport_top);
            if first < match_count { first } else { 0 }
        } else {
            clamped
        }
    };
    let current_item = if match_count == 0 {
        list_index
    } else {
        all_matches[current_match].item_idx
    };
    // The wrapped line holding the current match, for the screen-reader
    // announcement on Up/Down. Same lookup the highlight pass below performs.
    let current_match_line = all_matches.get(current_match).and_then(|m| {
        let segments = layout.segments(fr, items, m.item_idx);
        let seg = segments.iter().find(|s| s.below_image == m.below_image)?;
        seg.wrap
            .get(seg.line_of(m.byte_off))
            .map(|(t, _)| t.clone())
    });

    // Snap the viewport only on explicit Up/Down navigation.
    let scroll_offset = if snap && match_count > 0 {
        let match_item = all_matches[current_match].item_idx;
        layout.top(match_item).clamp(0, max_offset)
    } else {
        viewport_top.clamp(0, max_offset)
    };

    // Search bar at line 1 (below the header separator, under the tabs band).
    let search_bar_y =
        line_height as f32 + ascender * scale + crate::text::TEXT_PADDING + top_offset;
    // The `search: ` label stays pinned; the query beyond it is windowed
    // around the caret so a long one elides from the front rather than running
    // off the right edge.
    let bar_pin = "search: ";
    let bar_query = format!("{search_query} [{match_count} items]");
    let chrome_w = (max_content_w - fr.measure_text_width(bar_pin, scale)).max(1.0);
    let window = fr.caret_window(&bar_query, cursor_position, scale, chrome_w);
    fr.prepare_text_for_rendering(bar_pin, text_x, search_bar_y, scale, p.text);
    let base_x = text_x + fr.measure_text_width(bar_pin, scale);
    fr.prepare_text_for_rendering(&window.text, base_x, search_bar_y, scale, p.text);

    // Text-selection highlight + blinking caret in the search input, placed
    // against the same window the query was drawn from.
    if let Some(rr) = rr.as_deref_mut() {
        let field_top = search_bar_y - ascender * scale;
        let field_h = lh - 2.0 * crate::text::TEXT_PADDING;
        if let Some((sel_start, sel_end)) = selection {
            let s = sel_start.min(search_query.len());
            let e = sel_end.min(search_query.len());
            if e > s {
                let sel_x = base_x + fr.window_offset_x(&window, &bar_query, s, scale);
                let sel_end_x = base_x + fr.window_offset_x(&window, &bar_query, e, scale);
                let sel_w = (sel_end_x - sel_x).max(0.0).min(chrome_w);
                rr.prepare_rectangle(sel_x, field_top, sel_w, field_h, p.scroll_search, 0.0);
            }
        }
        if caret_visible {
            let caret_x = base_x + window.caret_dx;
            rr.prepare_rectangle(caret_x, field_top, 2.0, field_h, p.text, 0.0);
        }
    }

    // Match highlights, drawn first so item text renders on top of them. Each
    // match is placed from its segment's virtual top, so highlights on an image
    // item's caption-suffix segment sit correctly below the image.
    if let Some(rr) = rr.as_deref_mut() {
        let bottom = scroll_offset + viewport_h.ceil() as i32;
        let first = all_matches.partition_point(|m| m.virtual_y + line_height <= scroll_offset);
        let end = all_matches.partition_point(|m| m.virtual_y < bottom);
        // The matches of a row follow each other.
        let mut segments: (usize, Vec<SearchSegment>) = (usize::MAX, Vec::new());
        for (mi, m) in all_matches.iter().enumerate().take(end).skip(first) {
            if segments.0 != m.item_idx {
                segments = (m.item_idx, layout.segments(fr, items, m.item_idx));
            }
            let Some(seg) = segments.1.iter().find(|s| s.below_image == m.below_image) else {
                continue;
            };
            let (line_text, line_byte_off) = match seg.wrap.get(seg.line_of(m.byte_off)) {
                Some((t, o)) => (t.as_str(), *o),
                None => continue,
            };
            let line_top = clip_y + (m.virtual_y - scroll_offset) as f32;
            if line_top + lh <= clip_y || line_top >= win_h {
                continue;
            }
            let local_start = m.byte_off.saturating_sub(line_byte_off);
            let safe_start = local_start.min(line_text.len());
            let safe_end = (local_start + m.mlen).min(line_text.len());
            let match_x = content_x
                + layout.indents[m.item_idx]
                + fr.measure_text_width(&line_text[..safe_start], scale);
            let match_w = fr
                .measure_text_width(&line_text[safe_start..safe_end], scale)
                .max(2.0);
            let color = if mi == current_match {
                p.scroll_search
            } else {
                p.selected
            };
            rr.prepare_rectangle(match_x, line_top, match_w, lh, color, 3.0);
        }
    }

    // Render visible items on top of the highlights.
    render_scroll_items(
        fr,
        rr,
        ir,
        rows,
        layout,
        scroll_offset,
        list_has_indicators,
        scale,
        line_height,
        ascender,
        em_width,
        text_x,
        content_x,
        clip_y,
        win_h,
        p,
        env,
    );

    let current_match_y = all_matches
        .get(current_match)
        .map_or(0, |m| m.virtual_y - scroll_offset);
    ScrollSearchResult {
        total_height,
        match_count,
        current_match,
        current_item,
        current_match_line,
        current_match_y,
        scroll_offset,
    }
}

/// A packed 0xRRGGBBAA color as the linear `[r, g, b, a]` the clear colour takes.
fn rgba_u32_to_f32(c: u32) -> [f32; 4] {
    crate::color::to_linear(c)
}

/// Build the header status line (mirrors C updateView header format).
fn build_header_text(r: &AppRenderer, line_height: i32) -> String {
    let _ = line_height;
    r.header_text()
}

/// Snapshot the active list for rendering (avoids mixed borrows later).
/// Returns `(label, item_data, is_selected, fuzzy_match_positions, ext_prefix)`.
/// The targets of row `n` of the active list, for the mouse.
fn row_targets(r: &AppRenderer, n: usize) -> Vec<sicompass_sdk::tags::Target> {
    let item = if r.filtered_list_indices.is_empty() {
        r.total_list.get(n)
    } else {
        r.filtered_list_indices
            .get(n)
            .and_then(|&i| r.total_list.get(i))
    };
    let Some(item) = item else {
        return Vec::new();
    };
    let raw = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &item.id)
        .and_then(|slice| slice.get(item.id.last().unwrap_or(0)))
        .map(|e| match e {
            sicompass_sdk::ffon::FfonElement::Str(s) => s.clone(),
            sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.clone(),
        });
    raw.map(|raw| crate::in_element::targets_of(r, &raw))
        .unwrap_or_default()
}

/// Every row of the active list as it is drawn. On screen only the ones in sight are
/// made, through [`RowSource`].
#[cfg(test)]
fn collect_list_items(r: &AppRenderer, env: &crate::style::StyleEnv) -> Vec<ListItem> {
    let source = RowSource::new(r, env);
    (0..r.active_list_len())
        .filter_map(|i| source.item(i))
        .collect()
}

/// The rows of the active list as they are drawn, made one at a time.
struct RowSource<'a> {
    r: &'a AppRenderer,
    env: &'a crate::style::StyleEnv,
    scrolling: bool,
    /// The rows are elements of the tree.
    tree_rows: bool,
    /// And can be markup.
    markup_here: bool,
    /// The row being edited is drawn as an edit buffer, whatever it looks like at rest.
    editing: bool,
    /// A row with no markup looks like any other, so two styles cover a list of any
    /// length: without the cursor, and with it.
    plain: [std::sync::Arc<crate::layout::RowStyle>; 2],
}

impl<'a> RowSource<'a> {
    fn new(r: &'a AppRenderer, env: &'a crate::style::StyleEnv) -> Self {
        // Only the tree's own lists hold rows that can be markup: a row of the meta list
        // or the timeline has no element behind it.
        let scrolling = matches!(r.coordinate, Coordinate::Scroll | Coordinate::ScrollSearch);
        let tree_rows = scrolling
            || matches!(
                r.coordinate.base(),
                Coordinate::General
                    | Coordinate::InElement
                    | Coordinate::Insert
                    | Coordinate::Normal
                    | Coordinate::Visual
                    | Coordinate::SimpleSearch
                    | Coordinate::VisualList
            );
        RowSource {
            r,
            env,
            scrolling,
            tree_rows,
            markup_here: r.sheets.markup_here() && tree_rows,
            editing: matches!(
                r.coordinate.base(),
                Coordinate::Insert
                    | Coordinate::Normal
                    | Coordinate::Visual
                    | Coordinate::InputSearch
            ),
            plain: [
                r.sheets.row_style(None, false, env),
                r.sheets.row_style(None, true, env),
            ],
        }
    }

    /// Row `i` of the active list, as the list holds it.
    fn row(&self, i: usize) -> Option<&'a crate::app_state::RenderListItem> {
        let r = self.r;
        if r.filtered_list_indices.is_empty() {
            r.total_list.get(i)
        } else {
            r.filtered_list_indices
                .get(i)
                .and_then(|&raw| r.total_list.get(raw))
        }
    }

    /// The row's text in the tree, when it may be markup or hold a link or a button.
    fn tagged_text(&self, item: &crate::app_state::RenderListItem) -> Option<&'a str> {
        // Most rows hold no `<` at all, or only the `<input>` of a file's name.
        self.tree_rows
            .then(|| crate::list::text_ref_at(&self.r.ffon, &item.id))
            .flatten()
            .filter(|row| !crate::list::is_simple_row(row))
            .filter(|row| row.contains('<'))
    }

    /// The row's style, and whether its text is markup.
    fn style(
        &self,
        item: &crate::app_state::RenderListItem,
        focus: bool,
    ) -> (std::sync::Arc<crate::layout::RowStyle>, Option<&'a str>) {
        let raw = self.tagged_text(item);
        let markup = raw.filter(|row| self.markup_here && sicompass_sdk::markup::has_markup(row));
        // A link or a button stands out wherever it is, so its row has a style of
        // its own even when it is not markup.
        let with_targets = raw
            .filter(|row| markup.is_some() || row.contains("<link>") || row.contains("<button>"));
        // Scrolling has no cursor to show, and no boxes: it reads as one flow.
        let styled_focus = focus && !self.scrolling;
        let style = match with_targets {
            Some(row) if !(self.editing && focus) => {
                self.r
                    .sheets
                    .row_style_for(Some(row), self.markup_here, styled_focus, self.env)
            }
            _ => std::sync::Arc::clone(&self.plain[usize::from(styled_focus)]),
        };
        (style, markup)
    }

    fn item(&self, i: usize) -> Option<ListItem> {
        let r = self.r;
        let item = self.row(i)?;
        let focus = i == r.list_index;
        let (style, markup) = self.style(item, focus);
        let boxed = style.boxed && !self.scrolling;
        let row_key = if boxed || style.li.motion.is_active() {
            crate::motion::row_hash(&item.id, &item.label)
        } else {
            0
        };
        Some(ListItem {
            label: item.label.clone(),
            line_number: crate::list::shown_line_number(r, item, i),
            // A row of boxes draws its own pictures.
            data: if boxed { None } else { item.data.clone() },
            is_selected: focus,
            match_pos: if boxed {
                Vec::new()
            } else if r.coordinate == Coordinate::InElement && focus {
                crate::in_element::highlight_positions(r, &item.label)
            } else {
                crate::list::match_positions(r, i)
            },
            ext_prefix: item.ext_prefix.clone(),
            style,
            // The box or the circle is drawn beside the row, so its tag is not in it.
            markup: markup
                .filter(|_| boxed)
                .map(|row| crate::list::without_toggle_tags(row).into_owned()),
            row_key,
        })
    }
}

/// What the whole list decides about each of its rows: how wide the column of prefixes
/// is. Every row has a say, so it is worked out once for a list and kept: see
/// [`list_column`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ListColumn {
    key: ColumnKey,
    /// A row has a checkbox or a radio circle, so every row leaves room for one.
    has_indicators: bool,
    /// The widest prefix of a row without a line number.
    plain_px: f32,
    /// The widest prefix of a row with one, less the number, and its font's scale.
    numbered_px: f32,
    numbered_font: f32,
    /// The highest line number, and the first and the last row with one.
    longest_line: Option<usize>,
    numbered_rows: Option<(usize, usize)>,
}

/// What a [`ListColumn`] was worked out for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ColumnKey {
    list: u64,
    /// Which filter is on the list, 0 for none.
    filter: u64,
    rows: usize,
    sheets: u64,
    scale: f32,
    scheme: crate::style::Scheme,
    reduce_motion: bool,
    tree_rows: bool,
    markup_here: bool,
    extended_search: bool,
    line_numbers: crate::app_state::LineNumbers,
}

/// The column of the active list's prefixes, worked out again only when the list, the
/// stylesheets or the font did.
fn list_column(
    r: &mut AppRenderer,
    fr: &crate::text::FontRenderer,
    scale: f32,
    env: &crate::style::StyleEnv,
) -> ListColumn {
    let source = RowSource::new(r, env);
    let key = ColumnKey {
        list: r.list_revision,
        filter: if r.filtered_list_indices.is_empty() {
            0
        } else {
            r.filter_revision
        },
        rows: r.active_list_len(),
        sheets: r.sheets.revision(),
        scale,
        scheme: env.scheme,
        reduce_motion: env.reduce_motion,
        tree_rows: source.tree_rows,
        markup_here: source.markup_here,
        extended_search: r.coordinate.base() == Coordinate::ExtendedSearch,
        line_numbers: r.line_numbers,
    };
    if let Some(column) = r.list_columns.iter().find(|c| c.key == key) {
        return column.clone();
    }
    let column = measure_list_column(r, fr, key, env);
    // The whole list's stays while a search filters it or scroll mode shows another, and
    // is needed again after them.
    r.list_columns.retain(|c| c.key.filter == 0);
    if r.list_columns.len() > 1 {
        r.list_columns.remove(0);
    }
    r.list_columns.push(column.clone());
    column
}

fn measure_list_column(
    r: &AppRenderer,
    fr: &crate::text::FontRenderer,
    key: ColumnKey,
    env: &crate::style::StyleEnv,
) -> ListColumn {
    let source = RowSource::new(r, env);
    let mut column = ListColumn {
        key,
        has_indicators: false,
        plain_px: 0.0,
        numbered_px: 0.0,
        numbered_font: 0.0,
        longest_line: None,
        numbered_rows: None,
    };
    // A list has few different prefixes, however long it is: each is looked at once.
    let mut prefixes: Vec<(&str, f32)> = Vec::new();
    for i in 0..key.rows {
        let Some(item) = source.row(i) else {
            continue;
        };
        let (prefix, _) = split_label(&item.label);
        let width = match prefixes.iter().find(|(p, _)| *p == prefix) {
            Some(&(_, width)) => width,
            None => {
                column.has_indicators |= get_radio_type(&item.label) != RadioType::None
                    || get_checkbox_type(&item.label) != CheckboxType::None;
                let width = fr.measure_text_width(&prefix_for_display(prefix), key.scale);
                prefixes.push((prefix, width));
                width
            }
        };
        let font = source.style(item, false).0.li.font_scale;
        match crate::list::line_of_row(r, item) {
            Some(line) => {
                column.numbered_px = column.numbered_px.max(width * font);
                column.numbered_font = column.numbered_font.max(font);
                column.longest_line = column.longest_line.max(Some(line));
                let first = column.numbered_rows.map_or(i, |(first, _)| first);
                column.numbered_rows = Some((first, i));
            }
            None => column.plain_px = column.plain_px.max(width * font),
        }
    }
    column
}

/// The longest line number in the list as it shows now: `None` when it has none. The
/// whole list counts, so scrolling never moves the column.
fn longest_line_number(r: &AppRenderer, column: &ListColumn) -> Option<usize> {
    let (first, last) = column.numbered_rows?;
    if !crate::list::is_relative(r) {
        return column.longest_line;
    }
    let at = r.list_index;
    let own = r
        .total_list
        .get(at)
        .and_then(|item| crate::list::line_of_row(r, item));
    own.max(Some(at.abs_diff(first).max(at.abs_diff(last))))
}

/// The column for the longest line number among `list_items`, worked out from all of
/// them: what [`longest_line_number`] is checked against.
#[cfg(test)]
fn line_number_column(list_items: &[ListItem]) -> Option<String> {
    list_items
        .iter()
        .filter_map(|item| item.line_number)
        .max()
        .map(|longest| format!("{longest} "))
}

/// Keep the heights of the rows a frame measured, for PgUp and PgDn. A row that was not
/// looked at is taken to be one line, until it comes near the screen.
fn remember_heights(r: &mut AppRenderer, len: usize, measured: &[(usize, f32)], line_height: f32) {
    if r.cached_row_heights.len() != len {
        r.cached_row_heights = vec![line_height; len];
    }
    if r.cached_line_counts.len() != len {
        r.cached_line_counts = vec![1; len];
    }
    for &(i, height) in measured {
        r.cached_row_heights[i] = height;
        r.cached_line_counts[i] = crate::layout::line_count(height, line_height);
    }
}

/// Where a line number starts: right-aligned against the row's text at `content_x`, so
/// numbers line up whatever the letters before them say and however long they are.
fn line_number_x(fr: &crate::text::FontRenderer, number: usize, content_x: f32, scale: f32) -> f32 {
    content_x - fr.measure_text_width(&format!("{number} "), scale)
}

/// Paint a row of boxes: backgrounds and borders, text with its runs, pictures, and the
/// frame round the target in element mode is on. `origin` is the row's top left on the
/// screen, `clip` the rows of the screen it may use.
/// Where a box row goes on screen, and what it draws over.
struct BoxRowPlace {
    origin: (f32, f32),
    /// The top and bottom of what may be drawn.
    clip: (f32, f32),
    row_background: u32,
    ascender: f32,
    selected_target: Option<usize>,
    /// The row, to the motion clock: see [`ListItem::row_key`].
    row_key: u64,
    /// This frame's time, in milliseconds.
    now_ms: f64,
    env: crate::style::StyleEnv,
    reduce_motion: bool,
}

/// `color` with its alpha multiplied by `opacity`.
fn with_opacity(color: u32, opacity: f32) -> u32 {
    if opacity >= 1.0 {
        return color;
    }
    let alpha = ((color & 0xFF) as f32 * opacity.clamp(0.0, 1.0)).round() as u32;
    (color & 0xFFFF_FF00) | alpha
}

/// How a box is drawn on this frame: where its corners go, how opaque it is, and what
/// is behind what it holds.
#[derive(Clone, Copy)]
struct BoxPaint {
    xf: glam::Affine2,
    opacity: f32,
    /// The colour of the first background found at or above this box, if any.
    backdrop: Option<u32>,
}

#[allow(clippy::too_many_arguments)]
fn draw_box_row(
    laid: &crate::boxes::RowLayout,
    fr: &mut crate::text::FontRenderer,
    mut rr: Option<&mut crate::rectangle::RectangleRenderer>,
    mut ir: Option<&mut crate::image::ImageRenderer>,
    p: &crate::app_state::ColorPalette,
    motion: &mut crate::motion::Motion,
    BoxRowPlace {
        origin,
        clip,
        row_background,
        ascender,
        selected_target,
        row_key,
        now_ms,
        env,
        reduce_motion,
    }: BoxRowPlace,
) {
    use crate::boxes::PlacedContent;
    let still = BoxPaint {
        xf: glam::Affine2::IDENTITY,
        opacity: 1.0,
        backdrop: None,
    };
    // Each box's paint, by index, for the boxes inside it.
    let mut painted: Vec<BoxPaint> = Vec::with_capacity(laid.boxes.len());
    for (index, placed) in laid.boxes.iter().enumerate() {
        let (x, y) = (origin.0 + placed.x, origin.1 + placed.y);
        let parent = placed.parent.and_then(|i| painted.get(i as usize)).copied();
        let base_border = placed
            .style
            .border_color
            .or(placed.style.color)
            .unwrap_or(p.text);
        let paint = if placed.style.motion.is_active() {
            let cx = crate::boxes::length_context(&placed.style, &env, placed.w);
            let base = crate::motion::Paint {
                opacity: placed.style.motion.opacity,
                transform: crate::motion::resolve(
                    &placed.style.motion.transform,
                    placed.w,
                    placed.h,
                    &cx,
                ),
                color: placed.style.color.unwrap_or(p.text),
                background: placed.style.background.unwrap_or(0),
                border_color: base_border,
            };
            let key = crate::motion::ElementKey {
                row: row_key,
                part: u16::try_from(index).unwrap_or(u16::MAX),
            };
            motion.sample(
                key,
                &placed.style.motion,
                base,
                (placed.w, placed.h),
                &cx,
                now_ms,
                reduce_motion,
            )
        } else {
            crate::motion::Paint {
                opacity: 1.0,
                transform: Vec::new(),
                color: placed.style.color.unwrap_or(p.text),
                background: placed.style.background.unwrap_or(0),
                border_color: base_border,
            }
        };
        let up = parent.unwrap_or(still);
        let own = paint.affine(x + placed.w / 2.0, y + placed.h / 2.0);
        let here = BoxPaint {
            xf: up.xf * own,
            opacity: up.opacity * paint.opacity,
            backdrop: if paint.background & 0xFF != 0 {
                Some(paint.background)
            } else {
                up.backdrop
            },
        };
        painted.push(here);
        if y > clip.1 || y + placed.h < clip.0 {
            continue;
        }
        let BoxPaint { xf, opacity, .. } = here;
        let moved = xf != glam::Affine2::IDENTITY || opacity < 1.0;
        let behind = here.backdrop.unwrap_or(row_background);
        let inner_behind = up.backdrop.unwrap_or(row_background);
        if let Some(rr) = rr.as_deref_mut() {
            if placed.border > 0.0 {
                let color = with_opacity(paint.border_color, opacity);
                if moved {
                    // Four edges and the inside, so a faded border does not show
                    // through what it is filled with.
                    let (w, h, b) = (placed.w, placed.h, placed.border);
                    for (ex, ey, ew, eh) in [
                        (x, y, w, b),
                        (x, y + h - b, w, b),
                        (x, y + b, b, h - 2.0 * b),
                        (x + w - b, y + b, b, h - 2.0 * b),
                    ] {
                        rr.prepare_rectangle_xf(ex, ey, ew, eh, color, 0.0, xf);
                    }
                    if paint.background & 0xFF != 0 {
                        rr.prepare_rectangle_xf(
                            x + b,
                            y + b,
                            (w - 2.0 * b).max(0.0),
                            (h - 2.0 * b).max(0.0),
                            with_opacity(paint.background, opacity),
                            0.0,
                            xf,
                        );
                    }
                } else {
                    rr.prepare_rectangle(x, y, placed.w, placed.h, color, placed.radius);
                    rr.prepare_rectangle(
                        x + placed.border,
                        y + placed.border,
                        (placed.w - 2.0 * placed.border).max(0.0),
                        (placed.h - 2.0 * placed.border).max(0.0),
                        if paint.background & 0xFF != 0 {
                            paint.background
                        } else {
                            inner_behind
                        },
                        (placed.radius - placed.border).max(0.0),
                    );
                }
            } else if paint.background & 0xFF != 0 {
                rr.prepare_rectangle_xf(
                    x,
                    y,
                    placed.w,
                    placed.h,
                    with_opacity(paint.background, opacity),
                    placed.radius,
                    xf,
                );
            }
        }
        match &placed.content {
            PlacedContent::Container => {}
            PlacedContent::Text {
                lines,
                runs,
                scale: box_scale,
                line_height,
            } => {
                let color = crate::style::readable_color(Some(paint.color), behind, p.text);
                let text_opacity = crate::motion::readable_opacity(color, behind, opacity);
                let top = y + placed.inset[0];
                let bold = placed.style.bold;
                let italic = placed.style.italic;
                let underline = placed.style.underline;
                for (n, (line, first)) in lines.iter().enumerate() {
                    let baseline = top
                        + ascender * box_scale
                        + crate::text::TEXT_PADDING
                        + n as f32 * line_height;
                    let mut at = crate::boxes::line_x(placed, fr, line, *box_scale) + origin.0;
                    let chars: Vec<char> = line.chars().collect();
                    for (from, to, run) in
                        crate::layout::split_at_runs(*first, first + chars.len(), runs)
                    {
                        let piece: String = chars[from - first..to - first].iter().collect();
                        let piece_color = run.map_or(color, |run| {
                            crate::style::readable_color(
                                run.color.or(Some(paint.color)),
                                behind,
                                p.text,
                            )
                        });
                        fr.set_bold(run.map_or(bold, |run| run.bold));
                        fr.set_italic(run.map_or(italic, |run| run.italic));
                        fr.prepare_text_xf(
                            &piece,
                            at,
                            baseline,
                            *box_scale,
                            piece_color,
                            text_opacity,
                            xf,
                        );
                        let width = fr.measure_text_width(&piece, *box_scale);
                        if run.map_or(underline, |run| run.underline)
                            && let Some(rr) = rr.as_deref_mut()
                        {
                            let (uy, uh) =
                                crate::layout::underline_rect(baseline, fr.em_px(*box_scale));
                            // The same transform as the text, so it moves with it.
                            rr.prepare_rectangle_xf(at, uy, width, uh, piece_color, 0.0, xf);
                        }
                        at += width;
                    }
                }
                fr.set_bold(false);
                fr.set_italic(false);
            }
            PlacedContent::Media {
                path,
                is_video,
                poster,
                fit,
                ..
            } => {
                let inner = [
                    x + placed.inset[3],
                    y + placed.inset[0],
                    (placed.w - placed.inset[1] - placed.inset[3]).max(0.0),
                    (placed.h - placed.inset[0] - placed.inset[2]).max(0.0),
                ];
                // A video with no poster shows its first picture.
                let source = match (*is_video, poster.as_deref()) {
                    (false, _) => path.clone(),
                    (true, Some(poster)) => poster.to_owned(),
                    (true, None) => format!("{}{path}", crate::video::THUMBNAIL_PREFIX),
                };
                let tint = [1.0, 1.0, 1.0, opacity];
                let shown = ir.as_deref_mut().is_some_and(|ir| {
                    ir.prepare_picture_xf(&source, inner, *fit, clip.0, clip.1, tint, xf)
                });
                if !shown && let Some(rr) = rr.as_deref_mut() {
                    // Still on its way: a patch of the right size.
                    rr.prepare_rectangle_xf(
                        inner[0],
                        inner[1],
                        inner[2],
                        inner[3],
                        with_opacity(p.header_sep, opacity),
                        4.0,
                        xf,
                    );
                }
                if *is_video {
                    // The icon over the middle of it.
                    let size = (inner[2].min(inner[3]) / 3.0).clamp(12.0, 96.0);
                    let icon_scale = size / fr.get_width_em(1.0).max(1.0);
                    let icon = crate::fonts::ICON_PLAY.to_string();
                    let at = inner[0] + (inner[2] - fr.measure_text_width(&icon, icon_scale)) / 2.0;
                    fr.prepare_text_xf(
                        &icon,
                        at,
                        inner[1] + inner[3] / 2.0 + size / 3.0,
                        icon_scale,
                        p.text,
                        opacity,
                        xf,
                    );
                }
            }
        }
    }
    if let (Some(index), Some(rr)) = (selected_target, rr)
        && let Some(target) = laid.targets.get(index)
    {
        // The target in element mode is on, framed inside its edge, in the room the
        // layout keeps clear there: never over a picture, a neighbour or the row's ring.
        // It moves with its box, so the mark is always on what it marks.
        let t = target.outline;
        let color = crate::style::visible_focus(target.outline_color, row_background, p.text);
        let xf = painted
            .get(target.box_index as usize)
            .map_or(glam::Affine2::IDENTITY, |b| b.xf);
        let (x, y) = (origin.0 + target.x, origin.1 + target.y);
        let (w, h) = (target.w, target.h);
        for (fx, fy, fw, fh) in [
            (x, y, w, t),
            (x, y + h - t, w, t),
            (x, y, t, h),
            (x + w - t, y, t, h),
        ] {
            rr.prepare_rectangle_xf(fx, fy, fw, fh, color, 0.0, xf);
        }
    }
}

/// How far a button's pill or a lit target stays from the top and bottom of its line, so
/// the cursor row's ring (3 px by default, see [`focus_outline`]) is never covered by it.
const INSIDE_THE_FOCUS_BORDER: f32 = 4.0;

/// `chars` cut so the link at `span` is on the line: the front is cut when what comes before
/// it does not fit, with as much as fits of what follows it, and an ellipsis at each end
/// that was cut. The first `keep` characters (the left arrow) stay. `measure` is the width
/// of a string. Returns what to draw and where the link is in it.
fn window_on_link(
    measure: &dyn Fn(&str) -> f32,
    chars: &[char],
    keep: usize,
    span: std::ops::Range<usize>,
    max_w: f32,
) -> (Vec<char>, std::ops::Range<usize>) {
    const ELLIPSIS: char = '\u{2026}';
    let n = chars.len();
    let end_of_link = span.end.min(n);
    let start_of_link = span.start.min(end_of_link).max(keep);
    let build = |from: usize, to: usize| -> Vec<char> {
        let mut out: Vec<char> = chars[..keep.min(n)].to_vec();
        if from > keep {
            out.push(ELLIPSIS);
        }
        out.extend_from_slice(&chars[from.max(keep).min(to)..to]);
        if to < n {
            out.push(ELLIPSIS);
        }
        out
    };
    let width = |text: &[char]| measure(&text.iter().collect::<String>());
    // The most that comes before the link and still fits with it.
    let from = (keep..=start_of_link)
        .find(|&from| width(&build(from, end_of_link)) <= max_w)
        .unwrap_or(start_of_link);
    // Then whatever follows it, while there is room.
    let mut to = end_of_link;
    while to < n && width(&build(from, to + 1)) <= max_w {
        to += 1;
    }
    let shown = build(from, to);
    let lead = keep.min(n) + usize::from(from > keep);
    let start = lead + start_of_link - from.max(keep);
    (shown, start..start + (end_of_link - start_of_link))
}

/// Where, in what the parent line shows, the link followed to reach this level is. `None`
/// when this level was reached any other way.
fn followed_link_span(r: &AppRenderer) -> Option<std::ops::Range<usize>> {
    let (row, which, url) = r.followed_link.as_ref()?;
    let mut parent = r.current_id.clone();
    parent.pop();
    if &parent != row {
        return None;
    }
    let raw = crate::list::text_ref_at(&r.ffon, row)?;
    let links: Vec<_> = sicompass_sdk::markup::targets(&crate::list::without_toggle_tags(raw))
        .into_iter()
        .filter(|t| t.kind == sicompass_sdk::tags::TargetKind::Link)
        .collect();
    // The nth link, which is the one: a row can hold several that go to the same place.
    links
        .get(*which)
        .filter(|t| &t.value == url)
        .or_else(|| links.iter().find(|t| &t.value == url))
        .map(|t| t.display_span.clone())
}

/// `li:focus`'s outline, resolved: how wide and in what colour.
#[derive(Clone, Copy)]
struct Ring {
    width: f32,
    color: u32,
}

/// Where the text of the field being edited is, for [`insert_field_sides`]. In pixels.
struct InsertFieldText {
    /// Where the text before the field starts, and the field's lines after its first.
    prefix_x: f32,
    /// Where the field's first line starts.
    text_x: f32,
    /// The end of the field's longest line.
    text_right: f32,
    /// The end of its last line, which the text after the field follows.
    last_line_right: f32,
    /// The end of the text after the field, or of the last line when there is none.
    suffix_right: f32,
    /// The blank room at the end of the text before the field, and at the start of the
    /// text after it.
    gap_before: f32,
    gap_after: f32,
    wrapped: bool,
}

/// The left and right edge of the border round the field being edited, `pad` away from
/// what is in it. The text before or after the field is left out where there is room for
/// the border between them. Where there is none it is inside, so the border never runs
/// through a letter.
fn insert_field_sides(t: &InsertFieldText, pad: f32) -> (f32, f32) {
    let has_prefix = t.text_x > t.prefix_x;
    let left = if t.wrapped || (has_prefix && t.gap_before < pad) {
        t.prefix_x
    } else {
        t.text_x
    };
    let has_suffix = t.suffix_right > t.last_line_right;
    let clear = !has_suffix || (t.last_line_right + t.gap_after >= t.text_right + pad);
    let right = if clear {
        t.text_right
    } else {
        t.text_right.max(t.suffix_right)
    };
    (left - pad, right + pad)
}

/// The cursor's row: its ring inside the row's edge, round a plain `inside`, with the
/// corners rounded the way every background is.
fn focus_outline(
    rr: &mut crate::rectangle::RectangleRenderer,
    (x, y, w, h): (f32, f32, f32, f32),
    radius: f32,
    Ring { width: edge, color }: Ring,
    inside: u32,
) {
    rr.prepare_rectangle(x, y, w, h, color, radius);
    rr.prepare_rectangle(
        x + edge,
        y + edge,
        (w - 2.0 * edge).max(0.0),
        (h - 2.0 * edge).max(0.0),
        inside,
        (radius - edge).max(0.0),
    );
}

/// What a styled row has behind it, `None` for nothing. The cursor's row always has
/// something, and something that shows: see [`crate::style::visible_focus`].
/// A plain row's colours on this frame. An `li` may animate its colour, background and
/// border colour; its transform and opacity are for rows of boxes.
struct LiColors {
    background: Option<u32>,
    color: Option<u32>,
    border: u32,
}

fn li_colors(
    style: &crate::layout::RowStyle,
    row_key: u64,
    motion: &mut crate::motion::Motion,
    now_ms: f64,
    reduce_motion: bool,
    p: &crate::app_state::ColorPalette,
) -> LiColors {
    let li = &style.li;
    let border = li.border_color.or(li.color).unwrap_or(p.text);
    if !li.motion.is_active() {
        return LiColors {
            background: li.background,
            color: li.color,
            border,
        };
    }
    let base = crate::motion::Paint {
        opacity: 1.0,
        transform: Vec::new(),
        color: li.color.unwrap_or(p.text),
        background: li.background.unwrap_or(0),
        border_color: border,
    };
    let key = crate::motion::ElementKey {
        row: row_key,
        part: u16::MAX,
    };
    let still_cx = crate::style::LengthContext {
        em: 0.0,
        ch: 0.0,
        percent_of: 0.0,
        px_scale: 1.0,
    };
    let shown = motion.sample(
        key,
        &li.motion,
        base,
        (0.0, 0.0),
        &still_cx,
        now_ms,
        reduce_motion,
    );
    LiColors {
        background: (shown.background & 0xFF != 0).then_some(shown.background),
        // A colour the stylesheet never set stays the palette's until it moves.
        color: (li.color.is_some() || shown.color != p.text).then_some(shown.color),
        border: shown.border_color,
    }
}

fn row_background(
    style: &crate::layout::RowStyle,
    selected: bool,
    list_background: u32,
    p: &crate::app_state::ColorPalette,
) -> Option<u32> {
    if selected {
        let around = style.unfocused_background.unwrap_or(list_background);
        Some(crate::style::visible_focus(
            style.li.background,
            around,
            p.selected,
        ))
    } else {
        style.li.background
    }
}

/// Word-wrap layout for `render_with_highlights`. The first wrapped line keeps
/// the caller's `x` and wraps at `first_width`; continuation lines start at
/// `rest_x` and wrap at `rest_width`.
///
/// ExtendedSearch results use the hanging form, where line 1 trails the
/// breadcrumb + prefix and the remaining lines run full-width below them at the
/// left margin, or in ExtendedSearch under the content, a prefix width in. The
/// ordinary list (including SimpleSearch) uses the uniform form — all three
/// fields matching the sibling `prepare_text_wrapped` call, so highlighted items
/// break at exactly the same points as unhighlighted ones.
struct WrapLayout {
    first_width: f32,
    rest_x: f32,
    rest_width: f32,
}

/// Continuous-flow layout of one ExtendedSearch result row.
///
/// The ancestor breadcrumb used to be drawn as a single unwrapped run, so a
/// deep tree (a web page, typically) pushed both it and the start of the item
/// text past the right edge of the content column. Here it wraps like ordinary
/// text and the prefix + content resume inline right after its last line,
/// dropping to a fresh line when too little room is left.
///
/// The three passes that lay out these rows — scroll metrics, draw metrics and
/// the draw itself — all go through [`ext_flow`], so the height a row reserves
/// cannot drift from the height it draws.
pub(crate) struct ExtFlow {
    /// Breadcrumb wrapped uniformly at `rest_w`; empty when there is none.
    bc_lines: Vec<(String, usize)>,
    /// Line index, relative to the row's first line, that the prefix starts on.
    content_line: usize,
    /// X offset from the left margin at which the prefix starts on that line.
    content_dx: f32,
    /// Wrap width of the content's first line (what the prefix leaves over).
    first_w: f32,
    /// X offset from the left margin of every wrapped continuation line: the
    /// width of the list prefix, so the text hangs under the content rather
    /// than under the `- ` tag, the way an ordinary list row wraps.
    rest_dx: f32,
    /// Total visual lines the row occupies.
    pub(crate) total_lines: usize,
}

/// Visual line segments of the insert-mode edit buffer, as
/// `(byte_start, byte_end, char_start)` into `buf`.
///
/// The buffer used to break on `\n` only, so a long single-line value ran past
/// the right edge and took the selection highlight and the caret with it. It
/// now wraps at the content column: the first line starts `pfx_w` in, after the
/// non-editable prefix, and continuation lines run full-width at the left
/// margin. Height reservation, draw and caret all read this one segmentation,
/// so they cannot disagree.
pub(crate) fn insert_buf_segments(
    fr: &crate::text::FontRenderer,
    buf: &str,
    scale: f32,
    pfx_w: f32,
    wrap_w: f32,
) -> Vec<(usize, usize, u32)> {
    fr.line_segments(buf, scale, Some(((wrap_w - pfx_w).max(1.0), wrap_w)))
}

/// The field being edited with the text before and after it, in a column `wrap_w` wide.
///
/// The label wraps like any text, and the field goes on after its last line. Where the
/// field's first word does not fit there it starts on the next line, which is where the
/// row outside insert mode has it too, so the text stays put when an edit begins. The text
/// after the field follows its last line the same way.
pub(crate) struct FieldFlow {
    /// The label's lines, from the row's first. Empty without a label.
    pub(crate) label: Vec<String>,
    /// The line of the row the field starts on.
    pub(crate) first_line: usize,
    /// How far in the field's first line starts. Its other lines start at the margin.
    pub(crate) first_x: f32,
    /// The field's own lines: see [`insert_buf_segments`].
    pub(crate) segs: Vec<(usize, usize, u32)>,
    /// The lines of the text after the field: the line of the row, how far in, the text.
    pub(crate) after: Vec<(usize, f32, String)>,
}

impl FieldFlow {
    pub(crate) fn total_lines(&self) -> usize {
        let field_end = self.first_line + self.segs.len().max(1);
        self.after
            .last()
            .map_or(field_end, |&(n, _, _)| field_end.max(n + 1))
    }

    /// The lines of the row to have on screen for byte `at` of the field, where `fit`
    /// lines are. The field's first line brings the label back with it, and its last one
    /// the text after the field, as far as there is room for them.
    pub(crate) fn lines_to_show(&self, at: usize, fit: usize) -> std::ops::RangeInclusive<usize> {
        let seg = self.segs.iter().rposition(|s| s.0 <= at).unwrap_or(0);
        let line = self.first_line + seg;
        let (mut from, mut to) = (line, line);
        if seg == 0 && line < fit {
            from = 0;
        }
        let end = self.total_lines() - 1;
        if seg + 1 >= self.segs.len() && end - from < fit {
            to = end;
        }
        from..=to
    }
}

pub(crate) fn field_flow(
    fr: &crate::text::FontRenderer,
    label: &str,
    buf: &str,
    after: &str,
    scale: f32,
    wrap_w: f32,
) -> FieldFlow {
    let (label, first_line, first_x) = if label.is_empty() {
        (Vec::new(), 0, 0.0)
    } else {
        // Wrapped with the field's first word, and the blank after it, so that the lines
        // break where they do in the row outside insert mode. An empty field keeps the
        // room of one blank, which no line may break at here.
        let word = match buf.split_inclusive([' ', '\n']).next() {
            None | Some(" " | "\n") => "\u{a0}",
            Some(word) => word.trim_end_matches('\n'),
        };
        let lines = fr.wrap_lines_with_offsets(&format!("{label}{word}"), scale, wrap_w);
        let at = lines
            .iter()
            .rposition(|&(_, start)| start <= label.len())
            .unwrap_or(0);
        let before = &label[lines[at].1..];
        let mut shown: Vec<String> = lines[..at].iter().map(|(line, _)| line.clone()).collect();
        if !before.is_empty() {
            shown.push(before.to_owned());
        }
        (shown, at, fr.measure_text_width(before, scale))
    };
    let segs = insert_buf_segments(fr, buf, scale, first_x, wrap_w);
    let last = segs.len().saturating_sub(1);
    let last_line = first_line + last;
    let last_w = match segs.last().map_or("", |&(s, e, _)| &buf[s..e]) {
        // An empty line is one space wide.
        "" => fr.measure_text_width(" ", scale),
        text => fr.measure_text_width(text, scale),
    };
    let end_x = if last == 0 { first_x } else { 0.0 } + last_w;
    // Its first word, with the blanks round it, stays beside the field or goes below it.
    let word = after
        .trim_start_matches(' ')
        .split_inclusive([' ', '\n'])
        .next();
    let blanks = after.len() - after.trim_start_matches(' ').len();
    let beside = &after[..blanks + word.map_or(0, |w| w.trim_end_matches('\n').len())];
    let after = if after.is_empty() {
        Vec::new()
    } else if end_x + fr.measure_text_width(beside, scale) <= wrap_w {
        fr.wrap_lines_with_offsets_hanging(after, scale, wrap_w - end_x, wrap_w)
            .into_iter()
            .enumerate()
            .map(|(n, (text, _))| (last_line + n, if n == 0 { end_x } else { 0.0 }, text))
            .collect()
    } else {
        fr.wrap_lines_with_offsets(after.trim_start_matches(' '), scale, wrap_w)
            .into_iter()
            .enumerate()
            .map(|(n, (text, _))| (last_line + 1 + n, 0.0, text))
            .collect()
    };
    FieldFlow {
        label,
        first_line,
        first_x,
        segs,
        after,
    }
}

/// The shared text-field model's view of [`insert_buf_segments`]: the same byte
/// ranges, with the first line pushed right by the prefix drawn before it.
fn insert_lines_from_segments(
    segs: &[(usize, usize, u32)],
    prefix_cols: usize,
) -> Vec<sicompass_sdk::input::InputLine> {
    segs.iter()
        .enumerate()
        .map(|(n, &(start, end, _))| sicompass_sdk::input::InputLine {
            start,
            end,
            indent_cols: if n == 0 { prefix_cols } else { 0 },
        })
        .collect()
}

/// Lay out `[breadcrumb][prefix][content]` as one continuous flow `rest_w` wide.
/// See [`ExtFlow`]. Pass an empty `prefix` when the caller draws no separate tag.
impl ExtFlow {
    /// Where the content's first line starts: after the breadcrumb and the prefix as it
    /// is drawn. The drawn prefix is wider than the label's when it has letters (`-cl `
    /// is `— cl `), so measuring the label's puts the text over the prefix's last letter.
    pub(crate) fn content_x(&self) -> f32 {
        self.content_dx + self.rest_dx
    }
}

pub(crate) fn ext_flow(
    fr: &crate::text::FontRenderer,
    breadcrumb: &str,
    prefix: &str,
    content: &str,
    scale: f32,
    rest_w: f32,
    em_width: f32,
) -> ExtFlow {
    let bc_lines = if breadcrumb.is_empty() {
        Vec::new()
    } else {
        fr.wrap_lines_with_offsets(breadcrumb, scale, rest_w)
    };
    let last_bc_w = bc_lines
        .last()
        .map(|(line, _)| fr.measure_text_width(line, scale))
        .unwrap_or(0.0);
    let prefix_w = fr.measure_text_width(prefix, scale);
    // Resume on the breadcrumb's last line unless that leaves a sliver too
    // narrow to read, in which case the content starts fresh below it. Capped
    // at half the column so a narrow window cannot force every row onto two
    // lines.
    let min_first_w = (8.0 * em_width).min(rest_w * 0.5);
    let (content_line, content_dx, first_w) = if rest_w - last_bc_w - prefix_w < min_first_w {
        (bc_lines.len(), 0.0, (rest_w - prefix_w).max(1.0))
    } else {
        (
            bc_lines.len().saturating_sub(1),
            last_bc_w,
            (rest_w - last_bc_w - prefix_w).max(1.0),
        )
    };
    // Continuation lines hang under the content, not under the `- ` tag, so a
    // wrapped result reads as one element instead of as a new list row. The
    // width has to shrink by the same amount the line is pushed in, or the text
    // would run past the right edge.
    let rest_dx = prefix_w;
    let content_rest_w = (rest_w - rest_dx).max(1.0);
    let content_lines = fr
        .wrap_lines_with_offsets_hanging(content, scale, first_w, content_rest_w)
        .len()
        .max(1);
    ExtFlow {
        bc_lines,
        content_line,
        content_dx,
        first_w,
        rest_dx,
        total_lines: content_line + content_lines,
    }
}

/// Where an in-element search draws its highlight boxes, and in what colours.
/// `top_y` is the cell top of the buffer's first line, not the baseline.
struct HighlightGeom {
    /// Left edge of the first line, which trails the non-editable prefix.
    first_x: f32,
    /// Left edge of every wrapped continuation line.
    rest_x: f32,
    top_y: f32,
    scale: f32,
    line_height: f32,
    height: f32,
    current_color: u32,
    other_color: u32,
}

/// Highlight rectangles for the hits of an in-element (Ctrl+F) search, as
/// `(x, y, w, h, color)`.
///
/// `drawn_lines` is the wrapped layout the buffer was *drawn* with. Placing the
/// boxes along it is the whole point: the field soft-wraps, so segmenting on
/// `\n` alone would put every hit past the first wrap on the wrong row and
/// measure its x across the whole logical line, throwing the box off the right
/// edge, where it reads as a missing highlight. The caret and the selection
/// pass read the same layout for that reason. Owning the fallback here (rather
/// than at the call site) leaves the caller no layout to get wrong.
///
/// Rects for the current match come last: overlapping hits are possible ("aa"
/// in "aaa"), and the current one must stay visible when a later hit covers it.
///
/// Split out of `update_view` so this geometry can be tested without a GPU.
fn input_search_highlight_rects(
    fr: &crate::text::FontRenderer,
    buf: &str,
    drawn_lines: &[sicompass_sdk::input::InputLine],
    matches: &[(usize, usize)],
    current: usize,
    g: &HighlightGeom,
) -> Vec<(f32, f32, f32, f32, u32)> {
    // Empty when the edited row never rendered (scrolled out of view); hard
    // lines are always a valid view of the text.
    let fallback;
    let lines = if drawn_lines.is_empty() {
        fallback = sicompass_sdk::input::hard_lines(buf);
        &fallback[..]
    } else {
        drawn_lines
    };
    let mut rects: Vec<(f32, f32, f32, f32, u32)> = Vec::new();
    let mut current_rects: Vec<(f32, f32, f32, f32, u32)> = Vec::new();
    for (mi, &(off, len)) in matches.iter().enumerate() {
        let m_start = off.min(buf.len());
        let m_end = (off + len).min(buf.len());
        let color = if mi == current {
            g.current_color
        } else {
            g.other_color
        };
        // A hit that wraps (or spans a newline) covers several lines; each one
        // gets its own rect, as the selection loop does.
        for (line, clamp_start, clamp_end) in
            sicompass_sdk::input::selection_spans(lines, m_start, m_end)
        {
            let line_start_off = lines[line].start;
            let line_x = if line == 0 { g.first_x } else { g.rest_x };
            let line_y = g.top_y + line as f32 * g.line_height;
            let x_start =
                line_x + fr.measure_text_width(&buf[line_start_off..clamp_start], g.scale);
            let w = fr
                .measure_text_width(&buf[clamp_start..clamp_end], g.scale)
                .max(2.0);
            let target = if mi == current {
                &mut current_rects
            } else {
                &mut rects
            };
            target.push((x_start, line_y, w, g.height, color));
        }
    }
    rects.extend(current_rects);
    rects
}

/// How the text of a row looks.
struct TextLook {
    scale: f32,
    ascender: f32,
    line_height: f32,
    text_color: u32,
    highlight_color: u32,
    /// How far a highlight reaches past its text on each side, so a target in element
    /// mode reads as a pill and not as a clipped word.
    highlight_pad: f32,
}

/// Render `text` at `(x, y)` with background highlight rectangles behind
/// characters at `match_positions`, matching scroll-search style. Text is
/// rendered in `text_color`; highlights use `highlight_color` as background.
/// Newlines in `text` start a new visual row, matching `prepare_text_wrapped`.
/// When `wrap` is `Some`, the text is also word-wrapped per the `WrapLayout`.
fn render_with_highlights(
    fr: &mut crate::text::FontRenderer,
    mut rr: Option<&mut crate::rectangle::RectangleRenderer>,
    text: &str,
    (x, y): (f32, f32),
    TextLook {
        scale,
        ascender,
        line_height,
        text_color,
        highlight_color,
        highlight_pad,
    }: TextLook,
    match_positions: &[u32],
    wrap: Option<WrapLayout>,
) {
    // Split `text` into segments: (byte_start, byte_end, char_start).
    // With `wrap` set the text is word-wrapped — the first line optionally
    // narrowed by a preceding breadcrumb/prefix, continuation lines at
    // `rest_width` (explicit `\n` still break lines); otherwise it splits only
    // on `\n`.
    let segs = fr.line_segments(
        text,
        scale,
        wrap.as_ref().map(|w| (w.first_width, w.rest_width)),
    );

    for (n, &(byte_start, byte_end, char_start)) in segs.iter().enumerate() {
        let seg_text = &text[byte_start..byte_end];
        let seg_y = y + n as f32 * line_height;
        // Wrapped continuation lines drop back to the left margin.
        let seg_x = match &wrap {
            Some(w) if n > 0 => w.rest_x,
            _ => x,
        };

        if let Some(rr) = rr.as_deref_mut() {
            let seg_chars: Vec<char> = seg_text.chars().collect();
            let seg_char_len = seg_chars.len() as u32;
            let local_positions: Vec<u32> = match_positions
                .iter()
                .filter(|&&p| p >= char_start && p < char_start + seg_char_len)
                .map(|&p| p - char_start)
                .collect();
            if !local_positions.is_empty() {
                let mut i = 0usize;
                let mut byte_off = 0usize;
                let rect_y = seg_y - ascender * scale - crate::text::TEXT_PADDING;
                while i < seg_chars.len() {
                    if local_positions.binary_search(&(i as u32)).is_ok() {
                        let start_byte = byte_off;
                        while i < seg_chars.len()
                            && local_positions.binary_search(&(i as u32)).is_ok()
                        {
                            byte_off += seg_chars[i].len_utf8();
                            i += 1;
                        }
                        let match_x = seg_x + fr.measure_text_width(&seg_text[..start_byte], scale);
                        let match_w = fr.measure_text_width(&seg_text[start_byte..byte_off], scale);
                        rr.prepare_rectangle(
                            match_x - highlight_pad,
                            rect_y,
                            match_w + 2.0 * highlight_pad,
                            line_height,
                            highlight_color,
                            3.0,
                        );
                    } else {
                        byte_off += seg_chars[i].len_utf8();
                        i += 1;
                    }
                }
            }
        }

        fr.prepare_text_for_rendering(seg_text, seg_x, seg_y, scale, text_color);
    }
}

// ---------------------------------------------------------------------------
// Key dispatch
// ---------------------------------------------------------------------------

/// Tell the accessibility adapter where the window is on the screen, for a
/// magnifier following the focus. Only X11 knows (see
/// `AccessKitAdapter::set_window_bounds`).
fn report_window_bounds(app: &mut AppState) {
    if app._video.current_video_driver() != "x11" {
        return;
    }
    let (x, y) = app.window.position();
    let (w, h) = app.window.size_in_pixels();
    if let Some(adapter) = app.accesskit_adapter.as_mut() {
        adapter.set_window_bounds(f64::from(x), f64::from(y), f64::from(w), f64::from(h));
    }
}

/// The id SDL gives the mouse events it makes up from a touch.
const TOUCH_MOUSE_ID: u32 = u32::MAX;

fn shift_held() -> bool {
    crate::pointer::modifiers_held().1
}

thread_local! {
    /// The cursor now shown, kept alive while SDL shows it.
    static CURSOR: std::cell::RefCell<Option<(crate::pointer::CursorShape, sdl3::mouse::Cursor)>> =
        const { std::cell::RefCell::new(None) };
}

/// What a pointer event leaves to the window: text input on or off for the mode it
/// ended in, the dashboard's mouse events, and the cursor's shape.
fn pointer_after_event(app: &mut AppState) {
    if is_insert_mode(app.renderer.coordinate) {
        app._video.text_input().start(&app.window);
    } else {
        app._video.text_input().stop(&app.window);
    }
    crate::provider::forward_dashboard_mouse(&mut app.renderer);
    let want = app.renderer.pointer.cursor;
    CURSOR.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().map(|(shape, _)| *shape) == Some(want) {
            return;
        }
        use crate::pointer::CursorShape;
        use sdl3::mouse::SystemCursor;
        let system = match want {
            CursorShape::Arrow => SystemCursor::Arrow,
            CursorShape::Hand => SystemCursor::Hand,
            CursorShape::Text => SystemCursor::IBeam,
        };
        if let Ok(cursor) = sdl3::mouse::Cursor::from_system(system) {
            cursor.set();
            *c = Some((want, cursor));
        }
    });
}

fn handle_keydown(app: &mut AppState, keycode: Option<Keycode>, keymod: Mod) {
    if crate::events::dispatch_key(&mut app.renderer, keycode, keymod) {
        app.running = false;
    }
}

// ---------------------------------------------------------------------------
// Window title
// ---------------------------------------------------------------------------

fn update_window_title(app: &mut AppState) {
    let _ = app.window.set_title(&window_title(&app.renderer));
    app.renderer.needs_redraw = false;
}

/// "sicompass - <program>", with the name of the program the cursor is in.
///
/// Nothing more: the desktop shows it in its window list (the Super or Windows
/// key, Mission Control), where a screen reader reads all of it out. The mode
/// and the place in the program are the header's and Ctrl+W's.
pub(crate) fn window_title(r: &AppRenderer) -> String {
    match r.program_name() {
        Some(name) => format!("{WINDOW_TITLE} - {name}"),
        None => WINDOW_TITLE.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Checkbox / radio indicator helpers (mirrors render.c:263-338)
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
enum RadioType {
    None,
    Unchecked,
    Checked,
}

#[derive(PartialEq)]
enum CheckboxType {
    None,
    Unchecked,
    Checked,
}

/// A label's first word, the list prefix. A label with no text after it has none, so
/// a colon command called `-c` is not a checkbox.
fn toggle_prefix(label: &str) -> Option<&str> {
    let (prefix, _) = label.split_once(' ')?;
    crate::list::is_toggle_prefix(prefix).then_some(prefix)
}

fn get_radio_type(label: &str) -> RadioType {
    match toggle_prefix(label) {
        Some(p) if p.starts_with("-rc") => RadioType::Checked,
        Some(p) if p.starts_with("-r") => RadioType::Unchecked,
        _ => RadioType::None,
    }
}

fn get_checkbox_type(label: &str) -> CheckboxType {
    let prefix = toggle_prefix(label);
    if let Some(checked) = prefix.and_then(crate::list::checked_input) {
        return if checked {
            CheckboxType::Checked
        } else {
            CheckboxType::Unchecked
        };
    }
    match prefix {
        Some(p) if p[1..].starts_with("cc") => CheckboxType::Checked,
        Some(p) if p[1..].starts_with('c') => CheckboxType::Unchecked,
        _ => CheckboxType::None,
    }
}

/// Returns the pixel width consumed by the indicator (circle/box + one em gap).
pub(crate) fn indicator_width(line_h: f32, em_width: f32) -> f32 {
    line_h * 0.8 + em_width
}

/// The measures of a line, for drawing what sits at its start.
struct LineMetrics {
    scale: f32,
    ascender: f32,
    line_h: f32,
    em_width: f32,
}

/// Draw a radio indicator. Returns the x offset to add before drawing text.
/// The circle of a radio choice or the box of a checkbox, if `label` is one.
fn render_toggle_indicator(
    rr: &mut crate::rectangle::RectangleRenderer,
    label: &str,
    at: (f32, f32),
    metrics: LineMetrics,
    p: &crate::app_state::ColorPalette,
) {
    let radio = get_radio_type(label);
    let checkbox = get_checkbox_type(label);
    if radio != RadioType::None {
        render_radio_indicator(rr, &radio, at, metrics, p);
    } else if checkbox != CheckboxType::None {
        render_checkbox_indicator(rr, &checkbox, at, metrics, p);
    }
}

fn render_radio_indicator(
    rr: &mut crate::rectangle::RectangleRenderer,
    radio_type: &RadioType,
    (x, item_y): (f32, f32),
    LineMetrics {
        scale,
        ascender,
        line_h,
        em_width,
    }: LineMetrics,
    p: &crate::app_state::ColorPalette,
) -> f32 {
    let size = line_h * 0.8;
    let line_top = item_y - ascender * scale - crate::text::TEXT_PADDING;
    let indicator_y = line_top + (line_h - size) / 2.0;

    // Outer circle
    rr.prepare_rectangle(x, indicator_y, size, size, p.text, size / 2.0);
    // Inner circle
    let inner_size = size * 0.55;
    let inner_offset = (size - inner_size) / 2.0;
    let inner_color = if *radio_type == RadioType::Checked {
        p.selected
    } else {
        p.background
    };
    rr.prepare_rectangle(
        x + inner_offset,
        indicator_y + inner_offset,
        inner_size,
        inner_size,
        inner_color,
        inner_size / 2.0,
    );

    size + em_width
}

/// Draw a checkbox indicator. Returns the x offset to add before drawing text.
fn render_checkbox_indicator(
    rr: &mut crate::rectangle::RectangleRenderer,
    checkbox_type: &CheckboxType,
    (x, item_y): (f32, f32),
    LineMetrics {
        scale,
        ascender,
        line_h,
        em_width,
    }: LineMetrics,
    p: &crate::app_state::ColorPalette,
) -> f32 {
    let size = line_h * 0.8;
    let line_top = item_y - ascender * scale - crate::text::TEXT_PADDING;
    let box_y = line_top + (line_h - size) / 2.0;

    if *checkbox_type == CheckboxType::Checked {
        rr.prepare_rectangle(x, box_y, size, size, p.selected, 0.0);
        let pad = size * 0.02;
        rr.prepare_checkmark(x + pad, box_y + pad, size - pad * 2.0, p.text);
    } else {
        rr.prepare_rectangle(x, box_y, size, size, p.text, 0.0);
        let border = size * 0.07;
        let inner = size - border * 2.0;
        rr.prepare_rectangle(x + border, box_y + border, inner, inner, p.background, 0.0);
    }

    size + em_width
}

/// The list prefixes the app builds (`list::build_label_for_element`). Only these
/// are drawn with an icon: a colon command's raw label can start with a `-` that
/// is its own text.
const LIST_PREFIXES: &[&str] = &[
    "-", "-p", "-v", "-pv", "-l", "-lv", "+v", "+lv", "-cc", "-c", "-rc", "-r", "-b", "-i", "-ci",
    "+", "+cc", "+c", "+l", "+R", "+i", "+ci", "+di", "+fi", "+p", "+pv", "+b",
];

/// A list prefix as it is drawn: the `+` or `-` becomes its Bootstrap icon, and
/// the letters that say what kind of row it is stay, after a space (`+l` is
/// arrow-right, space, `l`, `-b` is dash, space, `b`).
///
/// Drawing only. The label itself keeps `+` and `-`, because launcher search,
/// speech and the rename parsing all read it. Anything not in [`LIST_PREFIXES`]
/// comes back as it was. Keeps a trailing space.
pub(crate) fn prefix_for_display(prefix: &str) -> std::borrow::Cow<'_, str> {
    use crate::fonts::{ICON_ARROW_RIGHT, ICON_DASH};
    let bare = prefix.trim_end_matches(' ');
    if !LIST_PREFIXES.contains(&bare) && !crate::list::is_toggle_prefix(bare) {
        return prefix.into();
    }
    let icon = match prefix.as_bytes().first() {
        Some(b'+') => ICON_ARROW_RIGHT,
        Some(b'-') => ICON_DASH,
        _ => return prefix.into(),
    };
    let rest = crate::list::letters_shown(prefix);
    if rest.trim_end_matches(' ').is_empty() {
        format!("{icon}{rest}").into()
    } else {
        format!("{icon} {rest}").into()
    }
}

/// A search match's character positions in `label`, moved to where those
/// characters are in [`label_for_display`]: the space after the icon pushes
/// everything behind the sign along by one.
fn positions_for_display(label: &str, positions: &[u32]) -> Vec<u32> {
    let added = label_for_display(label).chars().count() as u32 - label.chars().count() as u32;
    positions
        .iter()
        .map(|&p| if p >= 1 { p + added } else { p })
        .collect()
}

/// A whole label with its list prefix as it is drawn, for the lists that draw
/// the label in one piece (meta, timeline, an image result's caption).
pub(crate) fn label_for_display(label: &str) -> std::borrow::Cow<'_, str> {
    let (prefix, content) = split_label(label);
    match prefix_for_display(prefix) {
        std::borrow::Cow::Borrowed(_) => label.into(),
        std::borrow::Cow::Owned(shown) => format!("{shown}{content}").into(),
    }
}

/// Split a list label at the first space into (prefix_with_space, content).
/// E.g. `"-c My item"` -> `("-c ", "My item")`.
pub(crate) fn split_label(label: &str) -> (&str, &str) {
    if let Some(i) = label.find(' ') {
        (&label[..=i], &label[i + 1..])
    } else {
        (label, "")
    }
}

/// For image items, splits the label around the image path into (prefix, suffix,
/// has_meaningful_prefix). Prefix is everything before the path (including "-p "),
/// suffix is everything after. has_meaningful_prefix is true when there is text
/// beyond the bare marker, which is longer than "-p " on a checkbox or a radio choice.
pub(crate) fn split_image_label<'a>(label: &'a str, path: &str) -> (&'a str, &'a str, bool) {
    if let Some(pos) = label.find(path) {
        let prefix = &label[..pos];
        let suffix = &label[pos + path.len()..];
        let has_prefix = !split_label(prefix).1.is_empty();
        (prefix, suffix, has_prefix)
    } else {
        ("-p ", "", false)
    }
}

/// Where a provider's rule lands, in pixels, as `(x, y, w, h)`: 1 px thick, on
/// the pixel row or column that starts at its edge, and pulled inside the grid
/// at the far edges so the bottom and right borders show. `row_y` places a row
/// the way the cell pass does, half-gaps included. `None` for a rule that
/// spans nothing or lies outside the grid.
fn rule_rect(
    rule: &sicompass_sdk::DashboardRule,
    cols: u16,
    rows: u16,
    cell_w: f32,
    row_y: &dyn Fn(u16) -> f32,
) -> Option<(f32, f32, f32, f32)> {
    const THICK: f32 = 1.0;
    let col_x = |col: u16| (col as f32 * cell_w).round();
    match rule.axis {
        sicompass_sdk::RuleAxis::Horizontal => {
            let to = rule.to.min(cols);
            if rule.at > rows || rule.from >= to {
                return None;
            }
            let y = row_y(rule.at).min(row_y(rows) - THICK);
            let (x0, x1) = (col_x(rule.from), col_x(to));
            Some((x0, y, x1 - x0, THICK))
        }
        sicompass_sdk::RuleAxis::Vertical => {
            let to = rule.to.min(rows);
            if rule.at > cols || rule.from >= to {
                return None;
            }
            let x = col_x(rule.at).min(col_x(cols) - THICK);
            let (y0, y1) = (row_y(rule.from), row_y(to));
            Some((x, y0, THICK, y1 - y0))
        }
    }
}

#[cfg(test)]
mod rule_tests {
    use super::rule_rect;
    use sicompass_sdk::{DashboardRule, RuleAxis};

    fn rule(axis: RuleAxis, at: u16, from: u16, to: u16) -> DashboardRule {
        DashboardRule {
            axis,
            at,
            from,
            to,
            color: 0x2D4A28FF,
        }
    }

    /// 10 px cells, 20 px rows, a grid starting at y 30.
    fn place(r: DashboardRule) -> Option<(f32, f32, f32, f32)> {
        rule_rect(&r, 8, 4, 10.0, &|row| 30.0 + row as f32 * 20.0)
    }

    /// A rule is one pixel thick and lies on its edge: no row of its own.
    #[test]
    fn a_rule_is_one_pixel_on_its_edge() {
        assert_eq!(
            place(rule(RuleAxis::Horizontal, 1, 2, 5)),
            Some((20.0, 50.0, 30.0, 1.0))
        );
        assert_eq!(
            place(rule(RuleAxis::Vertical, 3, 0, 2)),
            Some((30.0, 30.0, 1.0, 40.0))
        );
    }

    /// The bottom and right borders sit on the grid's far edges, and are
    /// pulled inside it so they show.
    #[test]
    fn the_far_edges_are_drawn_inside_the_grid() {
        assert_eq!(
            place(rule(RuleAxis::Horizontal, 4, 0, 8)),
            Some((0.0, 109.0, 80.0, 1.0))
        );
        assert_eq!(
            place(rule(RuleAxis::Vertical, 8, 0, 4)),
            Some((79.0, 30.0, 1.0, 80.0))
        );
    }

    /// A rule running past the grid stops at it, and one outside it or
    /// spanning nothing is not drawn.
    #[test]
    fn a_rule_is_clipped_to_the_grid() {
        assert_eq!(
            place(rule(RuleAxis::Horizontal, 0, 6, u16::MAX)),
            Some((60.0, 30.0, 20.0, 1.0))
        );
        assert_eq!(place(rule(RuleAxis::Horizontal, 5, 0, 8)), None);
        assert_eq!(place(rule(RuleAxis::Vertical, 9, 0, 4)), None);
        assert_eq!(place(rule(RuleAxis::Vertical, 2, 3, 3)), None);
        assert_eq!(place(rule(RuleAxis::Horizontal, 1, 8, u16::MAX)), None);
    }
}

#[cfg(test)]
mod prefix_display_tests {
    use super::{
        AppRenderer, CheckboxType, LIST_PREFIXES, RadioType, get_checkbox_type, get_radio_type,
        label_for_display, positions_for_display, prefix_for_display,
    };
    use crate::fonts::{ICON_ARROW_RIGHT as ARROW, ICON_DASH as DASH};

    /// A row of boxes is a checkbox like any row: its prefix says so, which is what draws
    /// the box, and the tag is not left in the boxes as text.
    #[test]
    fn a_checkbox_that_is_a_row_of_boxes_leaves_its_tag_out_of_them() {
        use sicompass_sdk::ffon::{FfonElement, IdArray};
        struct Markup;
        impl sicompass_sdk::provider::Provider for Markup {
            fn name(&self) -> &str {
                "markup"
            }
            fn fetch(&mut self) -> Vec<FfonElement> {
                Vec::new()
            }
            fn markup(&self) -> bool {
                true
            }
        }
        let row = r#"<checkbox checked>Pick <img src="a.png" alt="A"><img src="b.png" alt="B">"#;
        let mut root = FfonElement::new_obj("root");
        root.as_obj_mut().unwrap().push(FfonElement::new_str(row));
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.providers.push(Box::new(Markup));
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        r.current_id = id;
        crate::list::create_list_current_layer(&mut r);
        let env = crate::style::StyleEnv {
            base_em: 16.0,
            base_ch: 8.0,
            px_scale: 1.0,
            scheme: crate::style::Scheme::Dark,
            ..Default::default()
        };
        let items = super::collect_list_items(&r, &env);
        assert!(items[0].style.boxed);
        assert!(items[0].label.starts_with("-ccp "), "{}", items[0].label);
        assert!(get_checkbox_type(&items[0].label) == CheckboxType::Checked);
        let markup = items[0].markup.as_deref().unwrap();
        assert!(!markup.contains("checkbox"), "{markup}");
        assert!(markup.starts_with("Pick <img"), "{markup}");
    }

    /// The box and the circle are drawn whatever the row holds, and the letters stay.
    #[test]
    fn a_toggle_with_letters_is_still_drawn_as_a_toggle() {
        assert!(get_checkbox_type("-cl x") == CheckboxType::Unchecked);
        assert!(get_checkbox_type("-ccb x") == CheckboxType::Checked);
        assert!(get_checkbox_type("+cc x") == CheckboxType::Checked);
        assert!(get_radio_type("-rl x") == RadioType::Unchecked);
        assert!(get_radio_type("-rcb x") == RadioType::Checked);
        assert!(get_checkbox_type("-ci x") == CheckboxType::None);
        assert!(get_checkbox_type("-ic x") == CheckboxType::Unchecked);
        assert!(get_checkbox_type("+dicc x") == CheckboxType::Checked);
        assert!(get_radio_type("-cl x") == RadioType::None);
        assert!(get_checkbox_type("-rcl x") == CheckboxType::None);
        assert_eq!(prefix_for_display("-cl"), format!("{DASH} cl"));
        assert_eq!(prefix_for_display("-rcb "), format!("{DASH} rcb "));
    }

    /// A picture in a checkbox: the tag is not a caption, however long it is.
    #[test]
    fn a_longer_tag_on_a_picture_is_not_a_caption() {
        use super::split_image_label;
        assert!(!split_image_label("-p a.png", "a.png").2);
        assert!(!split_image_label("-cp a.png", "a.png").2);
        assert!(split_image_label("-cp look a.png", "a.png").2);
    }

    /// Numbers of any length end in the same place, against the row's text, and the
    /// column is as wide as the longest of them.
    #[test]
    fn line_numbers_are_right_aligned_in_their_column() {
        use super::{line_number_column, line_number_x};
        let fr = crate::text::make_fr_uniform(10.0);
        let item = |line_number| crate::layout::ListItem {
            label: "-ci x".to_owned(),
            line_number,
            ..Default::default()
        };
        let items = [item(Some(7)), item(Some(120)), item(None)];
        assert_eq!(line_number_column(&items).as_deref(), Some("120 "));
        assert_eq!(line_number_column(&[item(None)]), None);
        // A cell is 10 px: the number and its space end at the text.
        assert_eq!(line_number_x(&fr, 7, 100.0, 1.0), 80.0);
        assert_eq!(line_number_x(&fr, 12, 100.0, 1.0), 70.0);
        assert_eq!(line_number_x(&fr, 120, 100.0, 1.0), 60.0);
    }

    /// The column that is kept for a list is the one its rows add up to, wherever the
    /// cursor is.
    #[test]
    fn the_kept_column_is_what_all_the_rows_add_up_to() {
        use super::{RadioType, line_number_column, prefix_for_display, split_label};
        use crate::app_state::LineNumbers;
        use sicompass_sdk::ffon::{FfonElement, IdArray};
        use sicompass_sdk::tags;
        let fr = crate::text::make_fr_uniform(10.0);
        let env = crate::style::StyleEnv {
            base_em: 16.0,
            base_ch: 8.0,
            px_scale: 1.0,
            scheme: crate::style::Scheme::Dark,
            ..Default::default()
        };
        let line = |n: usize| tags::format_input(&format!("{}x", tags::format_src(n)));
        let lists: [Vec<String>; 5] = [
            (0..30).map(|i| format!("<input>f{i}</input>")).collect(),
            vec![
                "plain".into(),
                "<checkbox>on".into(),
                "<link>u</link>l".into(),
            ],
            (0..12).map(line).collect(),
            vec!["no number".into(), line(0), line(998), "after".into()],
            vec!["<button>b</button>B".into(), "x".into()],
        ];
        for list in lists {
            for numbers in [
                LineNumbers::None,
                LineNumbers::Absolute,
                LineNumbers::Relative,
            ] {
                let mut root = FfonElement::new_obj("root");
                for row in &list {
                    root.as_obj_mut().unwrap().push(FfonElement::new_str(row));
                }
                let mut r = AppRenderer::new();
                r.ffon = vec![root];
                r.current_id = IdArray::new();
                r.current_id.push(0);
                r.current_id.push(0);
                r.line_numbers = numbers;
                crate::list::create_list_current_layer(&mut r);
                for at in 0..list.len() {
                    r.list_index = at;
                    r.current_id.set_last(at);
                    let items = super::collect_list_items(&r, &env);
                    let column = super::list_column(&mut r, &fr, 1.0, &env);
                    let longest = super::longest_line_number(&r, &column);
                    assert_eq!(
                        longest.map(|n| format!("{n} ")),
                        line_number_column(&items),
                        "{list:?} {numbers:?} on {at}"
                    );
                    assert_eq!(
                        column.has_indicators,
                        items.iter().any(|item| {
                            super::get_radio_type(&item.label) != RadioType::None
                                || get_checkbox_type(&item.label) != CheckboxType::None
                        })
                    );
                    let widest = items
                        .iter()
                        .map(|item| {
                            fr.measure_text_width(
                                &prefix_for_display(split_label(&item.label).0),
                                1.0,
                            )
                        })
                        .fold(0.0, f32::max);
                    assert_eq!(column.plain_px.max(column.numbered_px), widest);
                }
            }
        }
    }

    fn scroll_rows() -> Vec<crate::app_state::RenderListItem> {
        let labels = [
            "-i short.txt",
            "+i a folder with a name that is too long for one line of this list",
            "- one\ntwo\nthree",
            "- \ttab",
            "- é, ü and 日本 are wider than one byte",
            "-l a \\<tag\\> that is text",
            "-p before the picture /p.png and after the picture, which is long",
            "-p /p.png",
            "- ",
            "-",
            "- The other the",
        ];
        (0..120)
            .map(|n| {
                let label = labels[n % labels.len()];
                let mut id = sicompass_sdk::ffon::IdArray::new();
                for _ in 0..=(n / 7) % 4 + usize::from(n > 0) {
                    id.push(n);
                }
                crate::app_state::RenderListItem {
                    id,
                    label: label.to_owned(),
                    data: label.contains("/p.png").then(|| "/p.png".to_owned()),
                    nav_path: None,
                    ext_prefix: None,
                }
            })
            .collect()
    }

    fn scroll_key(rows: usize, max_w: f32) -> super::ScrollKey {
        super::ScrollKey {
            list: 1,
            rows,
            scale: 1.0,
            line_height: 20,
            max_w,
            indent_step: 30.0,
        }
    }

    /// Scroll mode keeps where its rows are, and measures only the ones that may wrap:
    /// that has to be where measuring every row puts them.
    #[test]
    fn the_kept_scroll_layout_is_where_every_row_measured_is() {
        let rows = scroll_rows();
        let fr = crate::text::make_fr_uniform(10.0);
        for max_w in [1.0, 100.0, 300.0, 5000.0] {
            let key = scroll_key(rows.len(), max_w);
            let layout = super::ScrollLayout::of(None, key, &rows, &fr, None, 0..0);
            let mut y = 0;
            let mut tops = Vec::new();
            for (row, &indent) in rows.iter().zip(&layout.indents) {
                tops.push(y);
                let width = super::scroll_item_width(max_w, indent);
                y += super::measure_scroll_item(&fr, row, None, width, 1.0, 20).0 as i32 * 20;
            }
            assert_eq!(layout.total_height(), y);
            assert_eq!(&layout.tops[..rows.len()], tops);
            for from in (0..y).step_by(7) {
                let shown: Vec<usize> = (0..rows.len())
                    .filter(|&i| layout.tops[i + 1] > from && layout.tops[i] < from + 130)
                    .collect();
                let between: Vec<usize> = layout.rows_between(from..from + 130).collect();
                assert_eq!(between, shown, "from {from} at {max_w}");
            }

            let mut kept = layout.clone();
            kept.tops[0] = -1;
            let same = super::ScrollLayout::of(Some(kept.clone()), key, &rows, &fr, None, 0..0);
            assert_eq!(same.tops, kept.tops, "kept as it was");
            let other = super::ScrollKey { list: 2, ..key };
            let new = super::ScrollLayout::of(Some(kept), other, &rows, &fr, None, 0..0);
            assert_eq!(new.tops, layout.tops, "another list is measured");
        }
    }

    /// Rows that come in above what is being read, and matches before the current one,
    /// leave both where they were on screen.
    #[test]
    fn what_is_read_stays_in_place_when_rows_come_in_above_it() {
        let all = scroll_rows();
        let some = all.iter().filter(|r| r.id.depth() <= 2);
        let some: Vec<_> = some.cloned().collect();
        assert!(some.len() < all.len());
        let fr = crate::text::make_fr_uniform(10.0);
        let mut layout =
            super::ScrollLayout::of(None, scroll_key(some.len(), 300.0), &some, &fr, None, 0..0);
        layout.search(&fr, &some, "the");
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::ScrollSearch;
        r.list_revision = 1;
        r.total_list = some.clone();
        r.text_scroll_offset = layout.top(20) + 7;
        let current = layout.hits.as_ref().unwrap().1.len() / 2;
        r.scroll_search_current_match = current;
        let hit = layout.hits.as_ref().unwrap().1[current].clone();
        r.scroll_layout = Some(layout);
        let anchor = super::scroll_anchor(&r).unwrap();

        let key = super::ScrollKey {
            list: 2,
            ..scroll_key(all.len(), 300.0)
        };
        let mut layout = super::ScrollLayout::of(None, key, &all, &fr, None, 0..0);
        layout.search(&fr, &all, "the");
        let (offset, now) = anchor.keep(&layout, &all, r.text_scroll_offset, current);
        let first = layout.rows_between(offset..offset + 1).start;
        assert_eq!(all[first].id, some[20].id);
        assert_eq!(offset - layout.top(first), 7);
        assert!(offset > r.text_scroll_offset && now > current);
        let same = &layout.hits.as_ref().unwrap().1[now];
        assert_eq!(all[same.item_idx].id, some[hit.item_idx].id);
        assert_eq!(same.byte_off, hit.byte_off);

        r.list_revision = 3;
        assert!(
            super::scroll_anchor(&r).is_none(),
            "drawn from another list"
        );
    }

    /// The matches of a scroll search are looked for once for a query, and for one letter
    /// more only where the query was: that has to find what looking everywhere finds.
    #[test]
    fn a_scroll_search_typed_letter_by_letter_finds_what_a_new_one_does() {
        let rows = scroll_rows();
        let fr = crate::text::make_fr_uniform(10.0);
        let key = scroll_key(rows.len(), 300.0);
        let new = || super::ScrollLayout::of(None, key, &rows, &fr, None, 0..0);
        let mut typed = new();
        for query in [
            "", "t", "th", "the", "the p", "th", "日", "日本", "", "O", "xyz", "xyzz", "<tag",
        ] {
            typed.search(&fr, &rows, query);
            let mut fresh = new();
            fresh.search(&fr, &rows, query);
            assert_eq!(typed.hits, fresh.hits, "{query:?}");

            let mut every = Vec::new();
            for i in 0..rows.len() {
                for seg in typed.segments(&fr, &rows, i) {
                    for (at, _) in crate::handlers::find_matches_ci(&seg.text, query) {
                        every.push((i, seg.below_image, at));
                    }
                }
            }
            let (_, hits) = typed.hits.as_ref().unwrap();
            let found: Vec<_> = hits
                .iter()
                .map(|h| (h.item_idx, h.below_image, h.byte_off))
                .collect();
            assert_eq!(found, every, "{query:?}");
            assert!(hits.is_sorted_by_key(|h| h.virtual_y), "{query:?}");
            assert_eq!(
                hits.is_empty(),
                query.is_empty() || query.starts_with("xyz")
            );
        }
    }

    /// The number is not part of the label, so a search never finds it and its highlight
    /// stays on the same letters.
    #[test]
    fn a_line_number_stays_out_of_the_label() {
        use crate::app_state::LineNumbers;
        use sicompass_sdk::ffon::{FfonElement, IdArray};
        use sicompass_sdk::tags;
        let mut root = FfonElement::new_obj("root");
        for (n, line) in ["a", "b"].iter().enumerate() {
            let row = tags::format_input(&format!("{}{line}", tags::format_src(n)));
            root.as_obj_mut().unwrap().push(FfonElement::new_str(row));
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        r.current_id = id;
        r.line_numbers = LineNumbers::Relative;
        crate::list::create_list_current_layer(&mut r);
        let env = crate::style::StyleEnv {
            base_em: 16.0,
            base_ch: 8.0,
            px_scale: 1.0,
            scheme: crate::style::Scheme::Dark,
            ..Default::default()
        };
        let items = super::collect_list_items(&r, &env);
        assert_eq!(items[0].label, "-ci a");
        assert_eq!(items[1].label, "-ci b");
        assert_eq!(
            items[0].line_number,
            Some(1),
            "the cursor's row says its line"
        );
        assert_eq!(items[1].line_number, Some(1), "one row from the cursor");
    }

    /// Every prefix swaps its sign and keeps every letter after it, one space on.
    #[test]
    fn every_list_prefix_keeps_its_letters() {
        for p in LIST_PREFIXES {
            let sign = if p.starts_with('+') { ARROW } else { DASH };
            let want = if p.len() == 1 {
                sign.to_string()
            } else {
                format!("{sign} {}", &p[1..])
            };
            assert_eq!(prefix_for_display(p), want, "{p}");
        }
        assert_eq!(prefix_for_display("+l"), format!("{ARROW} l"));
        assert_eq!(prefix_for_display("-b"), format!("{DASH} b"));
        assert_eq!(prefix_for_display("-p"), format!("{DASH} p"));
        assert_eq!(prefix_for_display("-v"), format!("{DASH} v"));
        assert_eq!(prefix_for_display("-l"), format!("{DASH} l"));
        assert_eq!(prefix_for_display("-lv"), format!("{DASH} lv"));
        assert_eq!(prefix_for_display("+v"), format!("{ARROW} v"));
        assert_eq!(prefix_for_display("+lv"), format!("{ARROW} lv"));
        assert_eq!(prefix_for_display("-pv"), format!("{DASH} pv"));
    }

    #[test]
    fn a_trailing_space_survives() {
        assert_eq!(prefix_for_display("+ "), format!("{ARROW} "));
        assert_eq!(prefix_for_display("+l "), format!("{ARROW} l "));
    }

    /// A raw colon-command label is not a list prefix.
    #[test]
    fn other_text_is_left_alone() {
        assert_eq!(prefix_for_display("-force "), "-force ");
        assert_eq!(prefix_for_display("plain "), "plain ");
        assert_eq!(prefix_for_display(""), "");
        assert_eq!(label_for_display("-force push"), "-force push");
    }

    /// Search highlights index the label by character, so a bare sign must not
    /// move anything: the flat lists (meta, timeline) draw only those.
    #[test]
    fn a_bare_sign_keeps_the_character_count() {
        for label in ["- x", "+ x", "- > undone"] {
            let shown = label_for_display(label);
            assert_eq!(shown.chars().count(), label.chars().count(), "{label}");
        }
    }

    /// A highlight in `-p caption` stays on the same letter of the caption.
    #[test]
    fn highlights_follow_the_space_after_the_icon() {
        let label = "-p cat";
        let shown: Vec<char> = label_for_display(label).chars().collect();
        let raw: Vec<char> = label.chars().collect();
        for (p, q) in
            (0..raw.len() as u32).zip(positions_for_display(label, &(0..6).collect::<Vec<u32>>()))
        {
            if p >= 1 {
                assert_eq!(shown[q as usize], raw[p as usize], "position {p}");
            }
        }
        assert_eq!(positions_for_display("- cat", &[0, 2]), vec![0, 2]);
    }

    /// Only the list prefix changes, not a dash inside the content.
    #[test]
    fn a_label_swaps_only_its_prefix() {
        assert_eq!(label_for_display("- - bullet"), format!("{DASH} - bullet"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider that carries a row id in the prefix must not show the number
    /// to the user while they type. `strip_tags` alone keeps whatever sits
    /// between the tokens, so `<id>7</id>` would render as a bare `7`.
    #[test]
    fn the_insert_line_never_shows_a_row_id() {
        assert_eq!(strip_for_insert_line("<id>7</id>"), "");
        assert_eq!(strip_for_insert_line("<id>4711</id>"), "");
        // The dangling half of an input slot still goes, as before.
        assert_eq!(strip_for_insert_line("<id>7</id><input>"), "");
    }

    /// Ordinary prefixes are untouched: a field label, a shell prompt.
    #[test]
    fn the_insert_line_keeps_real_prefix_text() {
        assert_eq!(strip_for_insert_line("Body: "), "Body: ");
        assert_eq!(
            strip_for_insert_line("nico@host:~$ <input>"),
            "nico@host:~$ "
        );
        assert_eq!(strip_for_insert_line(""), "");
    }

    /// A stray opening tag must not swallow the rest of the line.
    #[test]
    fn an_unterminated_id_tag_does_not_eat_the_prefix() {
        assert_eq!(strip_for_insert_line("<id>oops"), "oops");
    }

    // `find_matches_ci` moved to handlers.rs (shared with InputSearch); its
    // tests moved with it.

    // ---- ext_flow / insert_buf_segments ---
    //
    // `make_fr_uniform(10.0)` gives every glyph a 10px advance at scale 1.0, so
    // a string of N chars is exactly N * 10 px wide and line breaks are easy to
    // reason about. `em_width` is passed as 10.0 to match.

    use crate::text::make_fr_uniform;

    const EM: f32 = 10.0;

    #[test]
    fn ext_flow_no_breadcrumb_matches_plain_hanging_wrap() {
        let fr = make_fr_uniform(10.0);
        let flow = ext_flow(&fr, "", "- ", "hello world", 1.0, 200.0, EM);
        assert!(flow.bc_lines.is_empty());
        assert_eq!(flow.content_line, 0);
        assert!((flow.content_dx - 0.0).abs() < 1e-3);
        // The prefix eats 20px of the first line.
        assert!((flow.first_w - 180.0).abs() < 1e-3);
        assert_eq!(flow.total_lines, 1);
    }

    /// The content starts past the prefix as it is drawn, letters and all, whether it
    /// stays on the breadcrumb's line or drops below it.
    #[test]
    fn ext_flow_content_starts_past_the_drawn_prefix() {
        let fr = make_fr_uniform(10.0);
        for prefix in ["-cl ", "+ci ", "-rc ", "-b ", "- ", "+ ", "-cplbv "] {
            let shown = prefix_for_display(prefix);
            let width = fr.measure_text_width(&shown, 1.0);
            let inline = ext_flow(&fr, "Home > ", &shown, "Contact", 1.0, 300.0, EM);
            assert_eq!(inline.content_line, 0);
            assert!(
                (inline.content_x() - (70.0 + width)).abs() < 1e-3,
                "{prefix}"
            );
            let below = ext_flow(&fr, "1234567890", &shown, "Contact", 1.0, 100.0, EM);
            assert_eq!(below.content_line, 1, "{prefix}");
            assert!((below.content_x() - width).abs() < 1e-3, "{prefix}");
        }
        // The case that overlapped: the drawn prefix is a character longer.
        assert_eq!(
            fr.measure_text_width(&prefix_for_display("-cl "), 1.0),
            fr.measure_text_width("-cl ", 1.0) + 10.0
        );
    }

    #[test]
    fn ext_flow_short_breadcrumb_keeps_content_inline() {
        let fr = make_fr_uniform(10.0);
        // "Home > " is 7 chars = 70px, well inside a 300px column.
        let flow = ext_flow(&fr, "Home > ", "- ", "Contact", 1.0, 300.0, EM);
        assert_eq!(flow.bc_lines.len(), 1);
        assert_eq!(flow.content_line, 0, "content stays on the breadcrumb line");
        assert!((flow.content_dx - 70.0).abs() < 1e-3);
        assert!((flow.first_w - 210.0).abs() < 1e-3, "300 - 70 - 20");
        assert_eq!(flow.total_lines, 1);
    }

    #[test]
    fn ext_flow_long_breadcrumb_wraps_instead_of_overflowing() {
        let fr = make_fr_uniform(10.0);
        // 100px column = 10 chars per line. This breadcrumb is far wider, and
        // used to be drawn as one unwrapped run running off the right edge.
        let bc = "Home > Onze diensten > Pakket versturen > ";
        let flow = ext_flow(&fr, bc, "- ", "Frankrijk", 1.0, 100.0, EM);
        assert!(flow.bc_lines.len() > 1, "breadcrumb must wrap");
        for (line, _) in &flow.bc_lines {
            assert!(
                fr.measure_text_width(line, 1.0) <= 100.0,
                "breadcrumb line {line:?} overflows the column",
            );
        }
        assert!(flow.total_lines >= flow.bc_lines.len());
        assert!(flow.first_w <= 100.0);
    }

    #[test]
    fn ext_flow_pushes_content_down_when_the_last_line_is_nearly_full() {
        let fr = make_fr_uniform(10.0);
        // 200px column: min_first_w is min(8 em, half the column) = 80px.
        // A 15-char breadcrumb (150px) plus a 20px prefix leaves only 30px, so
        // the content must start on a fresh line.
        let flow = ext_flow(&fr, "abcdefghijklmno", "- ", "text", 1.0, 200.0, EM);
        assert_eq!(flow.bc_lines.len(), 1);
        assert_eq!(flow.content_line, 1, "content moves below the breadcrumb");
        assert!((flow.content_dx - 0.0).abs() < 1e-3);
        assert!(
            (flow.first_w - 180.0).abs() < 1e-3,
            "full width minus prefix"
        );
        assert_eq!(flow.total_lines, 2);
    }

    #[test]
    fn ext_flow_hangs_wrapped_lines_under_the_content() {
        // A wrapped result has to read as one element. Continuation lines
        // indent past the "- " tag, so they cannot be mistaken for a new row.
        let fr = make_fr_uniform(10.0);
        let flow = ext_flow(&fr, "", "- ", "one two three four five six", 1.0, 100.0, EM);
        assert!(flow.total_lines > 1, "this test needs content that wraps");
        assert!(
            (flow.rest_dx - 20.0).abs() < 1e-3,
            "continuation lines hang by the prefix width, got {}",
            flow.rest_dx
        );
    }

    #[test]
    fn ext_flow_without_a_prefix_has_no_hanging_indent() {
        // The image branch passes an empty prefix and draws the caption itself;
        // there is no tag to hang under, so nothing should shift.
        let fr = make_fr_uniform(10.0);
        let flow = ext_flow(
            &fr,
            "Home > ",
            "",
            "a caption that wraps here",
            1.0,
            100.0,
            EM,
        );
        assert!((flow.rest_dx - 0.0).abs() < 1e-3);
    }

    #[test]
    fn ext_flow_narrower_continuation_is_reflected_in_the_reserved_height() {
        // The indent eats into the wrap width, so the row can need a line it
        // would not have needed at full width. Reservation and draw both read
        // `ext_flow`, so this is the check that they agree.
        let fr = make_fr_uniform(10.0);
        let content = "aaaaaaaa bbbbbbbb cccccccc dddddddd";
        let flow = ext_flow(&fr, "", "- ", content, 1.0, 100.0, EM);
        let at_indented_width = fr
            .wrap_lines_with_offsets_hanging(content, 1.0, flow.first_w, 100.0 - flow.rest_dx)
            .len();
        assert_eq!(flow.total_lines, flow.content_line + at_indented_width);
    }

    #[test]
    fn ext_flow_total_lines_covers_every_drawn_line() {
        let fr = make_fr_uniform(10.0);
        // The height a row reserves must cover the breadcrumb lines plus the
        // wrapped content that follows them — the invariant the three call
        // sites depend on.
        for bc in ["", "Home > ", "a > b > c > d > e > f > g > h > i > "] {
            for content in ["x", "one two three four five six seven eight"] {
                for rest_w in [80.0_f32, 200.0, 400.0] {
                    let flow = ext_flow(&fr, bc, "- ", content, 1.0, rest_w, EM);
                    let content_lines = fr
                        .wrap_lines_with_offsets_hanging(
                            content,
                            1.0,
                            flow.first_w,
                            (rest_w - flow.rest_dx).max(1.0),
                        )
                        .len()
                        .max(1);
                    assert_eq!(
                        flow.total_lines,
                        flow.content_line + content_lines,
                        "bc={bc:?} content={content:?} rest_w={rest_w}",
                    );
                    assert!(
                        flow.total_lines >= flow.bc_lines.len(),
                        "reserved height must cover the breadcrumb: bc={bc:?} rest_w={rest_w}",
                    );
                }
            }
        }
    }

    #[test]
    fn insert_buf_segments_wraps_a_long_single_line() {
        let fr = make_fr_uniform(10.0);
        // 30 chars in a 100px column with a 20px prefix: the first line holds
        // 8, the rest 10 each. Before wrapping this was a single 300px run.
        let buf = "abcdefghijklmnopqrstuvwxyz0123";
        let segs = insert_buf_segments(&fr, buf, 1.0, 20.0, 100.0);
        assert!(segs.len() > 1, "long buffer must wrap");
        for (n, &(start, end, _)) in segs.iter().enumerate() {
            let avail = if n == 0 { 80.0 } else { 100.0 };
            assert!(
                fr.measure_text_width(&buf[start..end], 1.0) <= avail,
                "segment {n} ({:?}) overflows",
                &buf[start..end],
            );
        }
    }

    #[test]
    fn insert_buf_segments_still_break_on_newlines() {
        let fr = make_fr_uniform(10.0);
        let segs = insert_buf_segments(&fr, "a\nb\nc", 1.0, 0.0, 1000.0);
        assert_eq!(segs.len(), 3);
    }

    #[test]
    fn insert_line_prefix_hides_the_placeholder_marker() {
        assert_eq!(insert_line_prefix("i ", false), "");
        assert_eq!(insert_line_prefix("ci ", false), "");
        assert_eq!(insert_line_prefix("", true), "");
        assert_eq!(insert_line_prefix("<id>7</id>name: ", false), "name: ");
    }

    #[test]
    fn insert_buf_segments_empty_buffer_is_one_line() {
        let fr = make_fr_uniform(10.0);
        assert_eq!(insert_buf_segments(&fr, "", 1.0, 0.0, 100.0).len(), 1);
    }

    #[test]
    fn insert_buf_caret_lands_on_the_segment_holding_the_cursor() {
        let fr = make_fr_uniform(10.0);
        let buf = "abcdefghijklmnopqrstuvwxyz0123";
        let segs = insert_buf_segments(&fr, buf, 1.0, 20.0, 100.0);
        // Same lookup the caret renderer does, for every cursor position.
        for pos in 0..=buf.len() {
            let n = segs
                .iter()
                .rposition(|&(start, _, _)| start <= pos)
                .expect("a segment always starts at 0");
            let (start, end, _) = segs[n];
            assert!(
                pos >= start && (pos <= end || n + 1 < segs.len()),
                "cursor {pos} fell outside segment {n} ({start}..{end})",
            );
        }
    }

    // ---- the label before the field being edited ---

    /// What is drawn, line by line, with the field in brackets.
    fn drawn(label: &str, buf: &str, wrap_w: f32) -> Vec<String> {
        let fr = make_fr_uniform(10.0);
        let flow = field_flow(&fr, label, buf, "", 1.0, wrap_w);
        let mut lines = flow.label.clone();
        lines.resize(flow.total_lines(), String::new());
        for (n, &(start, end, _)) in flow.segs.iter().enumerate() {
            let x = if n == 0 { flow.first_x } else { 0.0 };
            let line = &mut lines[flow.first_line + n];
            assert!(x >= fr.measure_text_width(line, 1.0), "over the label");
            assert!(
                x + fr.measure_text_width(&buf[start..end], 1.0) <= wrap_w,
                "off the right side"
            );
            *line = format!("{line}[{}]", &buf[start..end]);
        }
        lines
    }

    #[test]
    fn a_short_label_has_its_field_on_the_same_line() {
        assert_eq!(drawn("name: ", "ann", 200.0), ["name: [ann]"]);
        assert_eq!(drawn("name: ", "", 200.0), ["name: []"]);
        assert_eq!(drawn("", "ann", 200.0), ["[ann]"]);
    }

    #[test]
    fn a_long_label_wraps_and_its_field_follows_it() {
        assert_eq!(
            drawn("what is your name: ", "ann lee", 130.0),
            ["what is your", "name: [ann lee]"]
        );
    }

    #[test]
    fn a_field_whose_first_word_does_not_fit_starts_below_its_label() {
        assert_eq!(
            drawn("the label: ", "lorem ipsum dolor", 130.0),
            ["the label:", "[lorem ipsum]", "[dolor]"]
        );
        // Not even the caret fits after this one.
        assert_eq!(drawn("the label: ", "", 110.0), ["the label:", "[]"]);
        // Without a blank between them the label's last word goes along.
        assert_eq!(drawn("the label:", "", 100.0), ["the", "label:[]"]);
    }

    #[test]
    fn a_word_longer_than_the_window_starts_below_its_label() {
        assert_eq!(
            drawn("url: ", "abcdefghijklmno", 100.0),
            ["url:", "[abcdefghij]", "[klmno]"]
        );
    }

    /// Going into insert mode does not move the text: the row reserves as many lines as
    /// it had.
    #[test]
    fn a_labelled_field_wraps_the_way_its_row_does_outside_insert_mode() {
        let fr = make_fr_uniform(10.0);
        let (label, buf) = ("the label of it: ", "lorem ipsum dolor sit amet");
        for w in (60..500).step_by(10) {
            let w = w as f32;
            let row = format!("{label}{buf}");
            assert_eq!(
                field_flow(&fr, label, buf, "", 1.0, w).total_lines(),
                fr.wrap_lines_with_offsets(&row, 1.0, w).len(),
                "{w} wide"
            );
        }
    }

    #[test]
    fn the_label_comes_back_with_the_first_line_of_a_tall_field() {
        let fr = make_fr_uniform(10.0);
        let flow = field_flow(&fr, "the label: ", "lorem ipsum dolor sit", "", 1.0, 60.0);
        assert_eq!(flow.first_line, 2);
        assert_eq!(flow.lines_to_show(0, 3), 0..=2);
        assert_eq!(
            flow.lines_to_show(0, 2),
            2..=2,
            "the caret goes before the label"
        );
        assert_eq!(flow.lines_to_show(7, 3), 3..=3);
    }

    // ---- the text after the field being edited ---

    fn after(buf: &str, after: &str, wrap_w: f32) -> Vec<(usize, f32, String)> {
        let fr = make_fr_uniform(10.0);
        let flow = field_flow(&fr, "", buf, after, 1.0, wrap_w);
        for (_, x, text) in &flow.after {
            assert!(
                x + fr.measure_text_width(text, 1.0) <= wrap_w,
                "{text:?} runs off the right side"
            );
        }
        flow.after
    }

    #[test]
    fn the_text_after_a_field_follows_it_and_wraps() {
        assert_eq!(after("ann", "", 100.0), []);
        assert_eq!(after("ann", ", hi", 100.0), [(0, 30.0, ", hi".into())]);
        assert_eq!(
            after("ann", " is the name", 110.0),
            [(0, 30.0, " is the".into()), (1, 0.0, "name".into())]
        );
        // After the field's last line, and below it when no word fits there.
        assert_eq!(after("ann lee", " x", 50.0), [(1, 30.0, " x".into())]);
        assert_eq!(after("ann lee", " below", 80.0), [(1, 0.0, "below".into())]);
    }

    #[test]
    fn a_field_with_text_round_it_wraps_the_way_its_row_does_outside_insert_mode() {
        let fr = make_fr_uniform(10.0);
        let (label, buf, after) = ("the label: ", "lorem ipsum", " and then some more text");
        for w in (60..500).step_by(10) {
            let w = w as f32;
            let row = format!("{label}{buf}{after}");
            assert_eq!(
                field_flow(&fr, label, buf, after, 1.0, w).total_lines(),
                fr.wrap_lines_with_offsets(&row, 1.0, w).len(),
                "{w} wide"
            );
        }
    }

    #[test]
    fn the_text_after_a_tall_field_comes_with_its_last_line() {
        let fr = make_fr_uniform(10.0);
        let flow = field_flow(&fr, "", "aa\nbb\ncc", " dddd eeee", 1.0, 50.0);
        assert_eq!(flow.total_lines(), 5);
        assert_eq!(flow.lines_to_show(7, 3), 2..=4);
        assert_eq!(flow.lines_to_show(7, 2), 2..=2, "the caret goes before it");
        assert_eq!(flow.lines_to_show(4, 3), 1..=1);
    }

    // ---- the border round the field being edited ---

    /// A one-line field from 100 to 200 with nothing round it.
    fn bare_field() -> InsertFieldText {
        InsertFieldText {
            prefix_x: 100.0,
            text_x: 100.0,
            text_right: 200.0,
            last_line_right: 200.0,
            suffix_right: 200.0,
            gap_before: 0.0,
            gap_after: 0.0,
            wrapped: false,
        }
    }

    #[test]
    fn the_insert_border_goes_round_the_field_only() {
        assert_eq!(insert_field_sides(&bare_field(), 7.0), (93.0, 207.0));
        // "name: " before it and " km" after it, each with a space the border fits in.
        let t = InsertFieldText {
            prefix_x: 40.0,
            suffix_right: 230.0,
            gap_before: 10.0,
            gap_after: 10.0,
            ..bare_field()
        };
        assert_eq!(insert_field_sides(&t, 7.0), (93.0, 207.0));
    }

    #[test]
    fn the_insert_border_never_runs_through_a_letter() {
        // "name:" and "km" touch the field, so they are inside the border.
        let t = InsertFieldText {
            prefix_x: 50.0,
            suffix_right: 220.0,
            ..bare_field()
        };
        assert_eq!(insert_field_sides(&t, 7.0), (43.0, 227.0));
        // A field of several lines starts where the text before it does, and what
        // follows its short last line is inside.
        let t = InsertFieldText {
            prefix_x: 40.0,
            last_line_right: 120.0,
            suffix_right: 150.0,
            gap_before: 10.0,
            gap_after: 10.0,
            wrapped: true,
            ..bare_field()
        };
        assert_eq!(insert_field_sides(&t, 7.0), (33.0, 207.0));
    }

    /// Links, buttons and the border round the field being edited are one blue, which
    /// shows on its scheme.
    #[test]
    fn inputs_links_and_buttons_are_one_blue() {
        use crate::app_state::{PALETTE_DARK, PALETTE_LIGHT};
        for (name, p) in [("dark", PALETTE_DARK), ("light", PALETTE_LIGHT)] {
            let blue = p.link >> 8;
            let rule = format!(
                "(prefers-color-scheme: {name}) {{ a {{ color: #{blue:06X} }} \
                 button {{ color: #{:06X}; background: #{blue:06X} }}",
                p.background >> 8
            );
            assert!(crate::style::DEFAULT_CSS.contains(&rule), "{rule}");
            assert!(crate::style::contrast(p.link, p.background) >= 4.5);
        }
    }

    // ---- in-element search highlight geometry ---

    /// The buffer, layout and geometry the two tests below share: a 30-char
    /// line with no newline in it, wrapped by a 10px-per-char font into a
    /// column that fits 8 characters on the first line (behind a 20px prefix)
    /// and 10 on each one after.
    fn wrapped_highlight_fixture() -> (
        crate::text::FontRenderer,
        &'static str,
        Vec<sicompass_sdk::input::InputLine>,
        HighlightGeom,
    ) {
        let fr = make_fr_uniform(10.0);
        let buf = "abcdefghijklmnopqrstuvwxyz0123";
        let pfx_w = 20.0;
        let segs = insert_buf_segments(&fr, buf, 1.0, pfx_w, 100.0);
        assert!(segs.len() > 1, "this fixture needs a buffer that wraps");
        let lines = insert_lines_from_segments(&segs, 2);
        let geom = HighlightGeom {
            first_x: pfx_w,
            rest_x: 0.0,
            top_y: 0.0,
            scale: 1.0,
            line_height: 10.0,
            height: 8.0,
            current_color: 0xAAAAAAFF,
            other_color: 0xBBBBBBFF,
        };
        (fr, buf, lines, geom)
    }

    #[test]
    fn a_hit_past_the_first_wrap_is_drawn_on_its_own_row() {
        // Regression guard: the highlight pass used to segment the buffer on
        // '\n' alone while the field soft-wraps, so a hit past the first wrap
        // was placed on row 0 and measured from the start of the whole logical
        // line — drawing the box far off the right edge, where it reads as a
        // missing highlight.
        let (fr, buf, lines, geom) = wrapped_highlight_fixture();
        let last = buf.len() - 3;
        let rects = input_search_highlight_rects(&fr, buf, &lines, &[(last, 3)], 0, &geom);

        let (x, y, ..) = rects[0];
        assert!(y > 0.0, "a hit after the wrap belongs below the first row");
        assert!(
            x < 100.0,
            "hit drawn at x={x}, outside the 100px column it should sit in"
        );

        // The layout this replaced: one hard line, so the same hit is claimed
        // to be on row 0 and measured across everything before it.
        let hard = sicompass_sdk::input::hard_lines(buf);
        let (bad_x, bad_y, ..) =
            input_search_highlight_rects(&fr, buf, &hard, &[(last, 3)], 0, &geom)[0];
        assert_eq!(bad_y, 0.0);
        assert!(bad_x > 100.0, "expected the old geometry to overflow");
    }

    #[test]
    fn every_hit_is_drawn_on_the_row_the_caret_would_use() {
        // Highlight and caret must agree on which row an offset sits on, or the
        // box lands away from the text it marks.
        let (fr, buf, lines, geom) = wrapped_highlight_fixture();
        let segs = insert_buf_segments(&fr, buf, 1.0, geom.first_x, 100.0);
        for start in 0..buf.len() {
            let len = 3.min(buf.len() - start);
            let rects = input_search_highlight_rects(&fr, buf, &lines, &[(start, len)], 0, &geom);
            let row = (rects[0].1 / geom.line_height).round() as usize;
            // The lookup the caret renderer does for the same offset.
            let caret_row = segs
                .iter()
                .rposition(|&(byte_start, _, _)| byte_start <= start)
                .expect("a segment always starts at 0");
            assert_eq!(row, caret_row, "hit at {start} drawn on the wrong row");
        }
    }

    #[test]
    fn an_unrendered_row_falls_back_to_hard_lines() {
        // The edited row can be scrolled out of view, so nothing was captured.
        // The hits still have to be placed somewhere sane rather than vanish.
        let (fr, buf, _, geom) = wrapped_highlight_fixture();
        let rects = input_search_highlight_rects(&fr, buf, &[], &[(0, 3)], 0, &geom);
        assert_eq!(rects.len(), 1);
        assert_eq!(
            rects[0].1, geom.top_y,
            "one hard line puts the hit on row 0"
        );
    }

    #[test]
    fn the_current_hit_is_drawn_last_so_an_overlap_cannot_hide_it() {
        // "aa" in "aaa" produces overlapping hits; whichever one is current has
        // to survive the one drawn over it.
        let fr = make_fr_uniform(10.0);
        let lines = sicompass_sdk::input::hard_lines("aaa");
        let geom = HighlightGeom {
            first_x: 0.0,
            rest_x: 0.0,
            top_y: 0.0,
            scale: 1.0,
            line_height: 10.0,
            height: 8.0,
            current_color: 0xAAAAAAFF,
            other_color: 0xBBBBBBFF,
        };
        let rects = input_search_highlight_rects(&fr, "aaa", &lines, &[(0, 2), (1, 2)], 0, &geom);
        assert_eq!(rects.len(), 2);
        assert_eq!(
            rects.last().unwrap().4,
            geom.current_color,
            "the current hit must be drawn last"
        );
    }

    #[test]
    fn rgba_u32_to_f32_black() {
        let [r, g, b, a] = rgba_u32_to_f32(0x000000FF);
        assert!((r - 0.0).abs() < 1e-6);
        assert!((g - 0.0).abs() < 1e-6);
        assert!((b - 0.0).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);
    }

    #[test]
    fn rgba_u32_to_f32_white() {
        let [r, g, b, a] = rgba_u32_to_f32(0xFFFFFFFF);
        assert!((r - 1.0).abs() < 1e-6);
        assert!((g - 1.0).abs() < 1e-6);
        assert!((b - 1.0).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);
    }

    #[test]
    fn rgba_u32_to_f32_red() {
        let [r, g, b, a] = rgba_u32_to_f32(0xFF0000FF);
        assert!((r - 1.0).abs() < 1e-6);
        assert!((g - 0.0).abs() < 1e-6);
        assert!((b - 0.0).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);
    }

    #[test]
    fn scroll_child_dash_starts_under_the_parents_text() {
        // An item's dash is at indent + gutter, its text at indent + prefix
        // column, so a child's dash lands on its parent's text column.
        for (prefix_col, gutter) in [(30.0_f32, 0.0_f32), (52.0, 22.0), (75.5, 33.25)] {
            let step = scroll_indent_step(prefix_col, gutter);
            let parent_text = 0.0 + prefix_col;
            let child_dash = step + gutter;
            assert_eq!(child_dash, parent_text);
        }
        assert_eq!(scroll_indent_step(10.0, 0.0), 10.0);
        assert_eq!(scroll_indent_step(10.0, 25.0), 0.0);
    }

    #[test]
    fn split_label_with_space() {
        let (prefix, content) = split_label("-c My item");
        assert_eq!(prefix, "-c ");
        assert_eq!(content, "My item");
    }

    #[test]
    fn split_label_no_space() {
        let (prefix, content) = split_label("nospace");
        assert_eq!(prefix, "nospace");
        assert_eq!(content, "");
    }

    #[test]
    fn split_label_obj_prefix() {
        let (prefix, content) = split_label("+ Section name");
        assert_eq!(prefix, "+ ");
        assert_eq!(content, "Section name");
    }

    /// The parent line shows which of a row's links was followed, and only that one.
    #[test]
    fn the_parent_line_marks_the_link_that_was_followed() {
        use sicompass_sdk::ffon::{FfonElement, IdArray};
        let row = "See <link>u1</link> or <link>u2</link>";
        let mut folder = FfonElement::new_obj(row);
        folder
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("page"));
        let mut root = FfonElement::new_obj("root");
        root.as_obj_mut().unwrap().push(folder);
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        let mut row_id = IdArray::new();
        row_id.push(0);
        row_id.push(0);
        let mut inside = row_id.clone();
        inside.push(0);
        r.current_id = inside;

        assert_eq!(followed_link_span(&r), None, "nothing followed yet");
        r.followed_link = Some((row_id.clone(), 1, "u2".to_owned()));
        // "See u1 or u2": the second link is "or u2", chars 7 to 12.
        assert_eq!(followed_link_span(&r), Some(7..12));
        r.followed_link = Some((row_id.clone(), 0, "u1".to_owned()));
        assert_eq!(followed_link_span(&r), Some(0..6));
        r.followed_link = Some((row_id.clone(), 0, "elsewhere".to_owned()));
        assert_eq!(followed_link_span(&r), None, "a link the row does not hold");
        let mut other = IdArray::new();
        other.push(0);
        other.push(1);
        r.followed_link = Some((other, 0, "u1".to_owned()));
        assert_eq!(followed_link_span(&r), None, "another row's link");
    }

    /// A line cut to fit shows an ellipsis at each end that was cut: the front when the
    /// link is far along, the end when something comes after it.
    #[test]
    fn the_window_on_a_link_has_an_ellipsis_at_each_cut_end() {
        // One column a character.
        let measure = |s: &str| s.chars().count() as f32;
        let text: Vec<char> = "\u{2190} aaaa bbbb cccc dddd eeee ffff".chars().collect();
        let shown = |span: std::ops::Range<usize>, width: f32| {
            let (chars, at) = window_on_link(&measure, &text, 2, span, width);
            let shown: String = chars.iter().collect();
            let link: String = chars[at].iter().collect();
            (shown, link)
        };
        // The last link: the front is cut, nothing follows.
        let (shown_last, link) = shown(27..31, 16.0);
        assert!(shown_last.starts_with("\u{2190} \u{2026}"), "{shown_last}");
        assert!(shown_last.ends_with("ffff"), "{shown_last}");
        assert_eq!(link, "ffff");
        // One before it: the front is cut and so is the end.
        let (shown_next, link) = shown(22..26, 16.0);
        assert!(shown_next.starts_with("\u{2190} \u{2026}"), "{shown_next}");
        assert!(shown_next.ends_with('\u{2026}'), "{shown_next}");
        assert_eq!(link, "eeee");
        // The first link: nothing before it is cut, the end is.
        let (shown_first, link) = shown(2..6, 16.0);
        assert!(!shown_first.contains("\u{2026}\u{2026}"), "{shown_first}");
        assert!(shown_first.ends_with('\u{2026}'), "{shown_first}");
        assert_eq!(link, "aaaa");
        for line in [shown_last, shown_next, shown_first] {
            assert!(line.chars().count() <= 16, "fits: {line}");
        }
    }

    /// Links to the same place are told apart by which of them it was.
    #[test]
    fn the_parent_line_marks_the_right_one_of_several_links_to_one_place() {
        use sicompass_sdk::ffon::{FfonElement, IdArray};
        let row = "A <link>u</link> B <link>u</link> C <link>u</link>";
        let mut folder = FfonElement::new_obj(row);
        folder
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("page"));
        let mut root = FfonElement::new_obj("root");
        root.as_obj_mut().unwrap().push(folder);
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        let mut row_id = IdArray::new();
        row_id.push(0);
        row_id.push(0);
        let mut inside = row_id.clone();
        inside.push(0);
        r.current_id = inside;
        // Shown: "A u B u C u".
        for (which, span) in [(0, 0..3), (1, 4..7), (2, 8..11)] {
            r.followed_link = Some((row_id.clone(), which, "u".to_owned()));
            assert_eq!(followed_link_span(&r), Some(span), "link {which}");
        }
    }

    #[test]
    fn a_scrolled_row_keeps_its_colours_and_rounded_background() {
        let env = crate::style::StyleEnv::default();
        let p = crate::app_state::PALETTE_DARK;
        let plain = crate::layout::RowStyle::default();
        let look = scroll_look(&plain, &env, 800.0, &p);
        assert_eq!(look.background, None);
        assert_eq!(look.color, p.text);
        assert!(!look.bold);

        let mut styled = crate::layout::RowStyle::default();
        styled.li.background = Some(0x123456ff);
        styled.li.bold = true;
        let look = scroll_look(&styled, &env, 800.0, &p);
        assert_eq!(look.background, Some(0x123456ff));
        assert!(look.bold);
        assert_eq!(look.radius, crate::style::DEFAULT_RADIUS * env.px_scale);
    }

    #[test]
    fn scroll_image_caption_splits_prefix_and_suffix() {
        let label = "-p Caption above /img/pic.png trailing words";
        let (prefix, suffix) = scroll_image_caption(label, "/img/pic.png");
        assert_eq!(prefix, "Caption above");
        assert_eq!(suffix, "trailing words");
    }

    #[test]
    fn scroll_image_caption_bare_marker_has_no_caption() {
        let label = "-p /img/pic.png";
        let (prefix, suffix) = scroll_image_caption(label, "/img/pic.png");
        assert_eq!(prefix, "");
        assert_eq!(suffix, "");
    }

    #[test]
    fn scroll_image_caption_prefix_only() {
        let label = "-p A photo of the harbour /img/pic.png";
        let (prefix, suffix) = scroll_image_caption(label, "/img/pic.png");
        assert_eq!(prefix, "A photo of the harbour");
        assert_eq!(suffix, "");
    }
}

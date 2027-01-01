//! Central shortcut table — single source of truth for key dispatch and hint display.
//!
//! Each [`Shortcut`] row carries:
//! - which key (+ optional alias, ctrl flag, shift flag) triggers the action,
//! - which [`Coordinate`] modes the shortcut is active in,
//! - a display label (empty → dispatch-only, not shown in the Ctrl+M hint screen),
//! - an `is_available` predicate that must also pass, and
//! - the handler function to call.
//!
//! [`dispatch_key`] iterates the table and calls the first matching handler.
//! [`hints_for`] iterates the table and returns formatted strings for all entries
//! whose `label` is non-empty and whose `is_available` passes in the current state.
//!
//! This unifies three previously disconnected systems:
//! - `Provider::meta()` / `list_actions()` (hint declarations),
//! - the per-mode `match keycode` dispatcher in `events.rs`, and
//! - ad-hoc `provider_allows_shortcut` guards inside handler functions.

use crate::app_state::{AppRenderer, Coordinate};
use crate::handlers;
use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::get_ffon_at_id;
use sicompass_sdk::tags;

// ---------------------------------------------------------------------------
// Mode group constants
// ---------------------------------------------------------------------------

const GENERAL: &[Coordinate] = &[Coordinate::General];

const VISUAL_LIST: &[Coordinate] = &[Coordinate::VisualList];

const INSERT: &[Coordinate] = &[Coordinate::Insert, Coordinate::Normal, Coordinate::Visual];

const SEARCH: &[Coordinate] = &[Coordinate::SimpleSearch, Coordinate::ExtendedSearch];

const TEXT: &[Coordinate] = &[
    Coordinate::Insert,
    Coordinate::Normal,
    Coordinate::Visual,
    Coordinate::SimpleSearch,
    Coordinate::ExtendedSearch,
    Coordinate::Command,
    Coordinate::ScrollSearch,
];

// Modes where Up/Down navigate the list (not text cursor movement)
const NAV_UP_DOWN: &[Coordinate] = &[
    Coordinate::General,
    Coordinate::VisualList,
    Coordinate::SimpleSearch,
    Coordinate::ExtendedSearch,
    Coordinate::Command,
    Coordinate::Scroll,
    Coordinate::ScrollSearch,
    Coordinate::Meta,
    Coordinate::TimelineView,
    Coordinate::Manual,
    Coordinate::ConfirmCloseTab,
    Coordinate::TabSwitcher,
    Coordinate::Paste,
];

// Modes where PgUp/PgDn move a screen (`handlers::page`): every mode with a
// list, a row's targets, a text field or scroll mode's text. Not the in-field
// search, which has only its matches, nor a dashboard, which gets its keys itself.
const PAGE_MODES: &[Coordinate] = &[
    Coordinate::General,
    Coordinate::VisualList,
    Coordinate::Insert,
    Coordinate::InElement,
    Coordinate::Normal,
    Coordinate::Visual,
    Coordinate::SimpleSearch,
    Coordinate::ExtendedSearch,
    Coordinate::Command,
    Coordinate::Scroll,
    Coordinate::ScrollSearch,
    Coordinate::Meta,
    Coordinate::TimelineView,
    Coordinate::Manual,
    Coordinate::ConfirmCloseTab,
    Coordinate::TabSwitcher,
    Coordinate::Paste,
];

// Every base mode (`Coordinate::base()` folds the colon-command family into
// General and Command). For Ctrl chords that must work everywhere: they emit no
// text event, so they never collide with type-to-filter or text editing.
const ALL_MODES: &[Coordinate] = &[
    Coordinate::General,
    Coordinate::VisualList,
    Coordinate::Insert,
    Coordinate::InElement,
    Coordinate::Normal,
    Coordinate::Visual,
    Coordinate::SimpleSearch,
    Coordinate::ExtendedSearch,
    Coordinate::Command,
    Coordinate::Scroll,
    Coordinate::ScrollSearch,
    Coordinate::InputSearch,
    Coordinate::Dashboard,
    Coordinate::Meta,
    Coordinate::TimelineView,
    Coordinate::Manual,
    Coordinate::ConfirmCloseTab,
    Coordinate::TabSwitcher,
    Coordinate::Paste,
];

// Tab management (Ctrl+T, Ctrl+Shift+T, Ctrl+1..9): every mode except the two
// tab overlays themselves. `handlers::settle_mode_for_tab_action` first brings a
// transient mode back to rest, so the tab being left keeps a mode it can return
// to (General, or its dashboard).
const TAB_MODES: &[Coordinate] = &[
    Coordinate::General,
    Coordinate::VisualList,
    Coordinate::Insert,
    Coordinate::Normal,
    Coordinate::Visual,
    Coordinate::SimpleSearch,
    Coordinate::ExtendedSearch,
    Coordinate::Command,
    Coordinate::Scroll,
    Coordinate::ScrollSearch,
    Coordinate::InputSearch,
    Coordinate::Dashboard,
    Coordinate::Meta,
    Coordinate::TimelineView,
    Coordinate::Paste,
];

// Ctrl+Tab / Ctrl+Shift+Tab: `TAB_MODES` plus the switcher they open, so repeated
// taps keep walking it.
const TAB_CYCLE_MODES: &[Coordinate] = &[
    Coordinate::General,
    Coordinate::VisualList,
    Coordinate::Insert,
    Coordinate::Normal,
    Coordinate::Visual,
    Coordinate::SimpleSearch,
    Coordinate::ExtendedSearch,
    Coordinate::Command,
    Coordinate::Scroll,
    Coordinate::ScrollSearch,
    Coordinate::InputSearch,
    Coordinate::Dashboard,
    Coordinate::Meta,
    Coordinate::TimelineView,
    Coordinate::TabSwitcher,
    Coordinate::Paste,
];

// Modes where Undo/Redo are active
const UNDO_MODES_ALL: &[Coordinate] = &[
    Coordinate::General,
    Coordinate::VisualList,
    Coordinate::SimpleSearch,
    Coordinate::ExtendedSearch,
    Coordinate::Insert,
    Coordinate::Normal,
    Coordinate::Visual,
    Coordinate::Command,
    Coordinate::Scroll,
    Coordinate::ScrollSearch,
];

// ---------------------------------------------------------------------------
// Shortcut struct
// ---------------------------------------------------------------------------

/// One row in the SHORTCUTS table.
pub struct Shortcut {
    /// Primary Keycode.
    pub key: Keycode,
    /// Optional alias (e.g. `KpEnter` for `Return`, `K` for `Up`).
    pub key2: Option<Keycode>,
    /// True if Ctrl must be held.
    pub ctrl: bool,
    /// True if Shift must be held.
    pub shift: bool,
    /// Modes in which this shortcut is active.
    pub modes: &'static [Coordinate],
    /// Display label for the Ctrl+M hint screen. Empty string → dispatch-only.
    pub label: &'static str,
    /// Extra availability predicate (mode + ctrl + shift + modes already checked).
    pub is_available: fn(&AppRenderer) -> bool,
    /// Handler to invoke.
    pub handle: fn(&mut AppRenderer),
}

// ---------------------------------------------------------------------------
// Predicates
// ---------------------------------------------------------------------------

fn always(_: &AppRenderer) -> bool {
    true
}

fn more_than_one_tab(r: &AppRenderer) -> bool {
    app_keys(r) && r.tabs.len() > 1
}

/// Keys only the application has: tabs, undo/redo and the timeline. A
/// launcher's window (`AppRenderer::launcher_window`) is one list that edits
/// nothing it keeps, so none of them mean anything there.
fn app_keys(r: &AppRenderer) -> bool {
    !r.launcher_window
}

/// In goto mode, which searches like search mode but goes to its row its own way.
fn choosing(r: &AppRenderer) -> bool {
    r.coordinate == Coordinate::Goto
}

fn not_choosing(r: &AppRenderer) -> bool {
    !choosing(r)
}

/// `v`, where the program has visual mode.
fn can_open_visual(r: &AppRenderer) -> bool {
    app_keys(r) && crate::visual::offered(r)
}

/// Not while the checked rows of visual mode are edited together: one text is typed for
/// all of them, so nothing opens over it.
fn not_editing_together(r: &AppRenderer) -> bool {
    !crate::visual::editing(r)
}

/// Ctrl+Shift+M, and its hint when the list of keys is open over the mode it is for.
fn can_open_modes_manual(r: &AppRenderer) -> bool {
    let mode = match r.coordinate {
        Coordinate::Meta => r.previous_coordinate,
        mode => mode,
    };
    mode != Coordinate::ModesManual && !r.input_is_password && not_editing_together(r)
}

fn can_open_buffers(r: &AppRenderer) -> bool {
    crate::buffers::available(r) && not_editing_together(r)
}

/// Visual mode's checks are for one list, so its search stays in it.
fn can_search_below(r: &AppRenderer) -> bool {
    not_choosing(r) && (r.visual.is_none() || r.coordinate == Coordinate::Insert)
}

/// Nothing was done yet in the tab goto mode opened, so there is nothing to undo.
fn undo_keys(r: &AppRenderer) -> bool {
    app_keys(r) && !choosing(r)
}

/// Goto mode opens a tab on the list of programs, so it is for something that has both.
fn can_goto(r: &AppRenderer) -> bool {
    app_keys(r) && !r.launcher_mode && !r.single_page && !r.pending_file_browser_open
}

/// Keys that change a file, where the list is the trash.
fn in_trash(r: &AppRenderer) -> bool {
    crate::trash::here(r)
}

/// Whether trash mode refuses the key of this row, so its hint is not one there.
fn refused_in_trash(s: &Shortcut, mode: Coordinate) -> bool {
    !s.shift
        && match s.key {
            Keycode::I => true,
            // Visual mode's Ctrl+A checks every row.
            Keycode::A => !(s.ctrl && mode == Coordinate::VisualList),
            Keycode::X | Keycode::V => s.ctrl,
            _ => false,
        }
}

fn not_at_root_and_app_keys(r: &AppRenderer) -> bool {
    not_at_root(r) && app_keys(r)
}

/// Escape in General closes a launcher's window (`AppRenderer::launcher_window`)
/// instead of doing what it does in the app. Exactly General: the
/// colon-command views relabelled as General still step back out of the view.
fn escape_dismisses(r: &AppRenderer) -> bool {
    r.launcher_window && r.coordinate == Coordinate::General
}

fn not_at_root_unless_escape_dismisses(r: &AppRenderer) -> bool {
    not_at_root(r) && !escape_dismisses(r)
}

/// True when the background updater has staged an app update ready for
/// `Ctrl+U` to apply. Keeps the keybind invisible at all other times so
/// the help text doesn't advertise a command that does nothing.
fn update_pending(r: &AppRenderer) -> bool {
    r.app_update_pending
}

fn not_at_root(r: &AppRenderer) -> bool {
    r.current_id.depth() > 1
}

fn at_root(r: &AppRenderer) -> bool {
    r.current_id.depth() <= 1
}

/// True when the focused element is an Obj with children (can navigate into with Right).
/// The list keys work in the manual wherever it was opened from.
fn not_at_root_or_manual(r: &AppRenderer) -> bool {
    r.coordinate.base() == Coordinate::Manual || not_at_root(r)
}

/// S scrolls the list you are in, and the manual wherever you opened it.
fn avail_scroll(r: &AppRenderer) -> bool {
    r.coordinate.base() == Coordinate::Manual || not_at_root(r)
}

fn focused_has_children(r: &AppRenderer) -> bool {
    use sicompass_sdk::ffon::FfonElement;
    let Some(slice) = get_ffon_at_id(&r.ffon, &r.current_id) else {
        return false;
    };
    let idx = r.current_id.last().unwrap_or(0);
    matches!(slice.get(idx), Some(FfonElement::Obj(o)) if !o.children.is_empty())
}

fn not_at_root_and_no_input_children(r: &AppRenderer) -> bool {
    not_at_root(r) && !children_have_input(r)
}

fn active_provider_name(r: &AppRenderer) -> Option<&str> {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.name())
}

/// True in the terminal's folder-browse view, where `:` opens a shell there.
fn terminal_browsing(r: &AppRenderer) -> bool {
    active_provider_name(r) == Some("terminal") && !handlers::in_session_view(r)
}

/// True in claude's folder-browse view, where `:` starts a claude session there.
///
/// Separate from [`terminal_browsing`] only because `Shortcut::label` is a
/// `&'static str`: the two providers need the same handler but different hints.
fn claude_browsing(r: &AppRenderer) -> bool {
    active_provider_name(r) == Some("claude") && !handlers::in_session_view(r)
}

/// True on a session list's own level.
fn session_list_open(r: &AppRenderer) -> bool {
    handlers::in_session_list(r)
}

/// True in a browse-then-session provider's session view, where Escape goes back
/// to the folder listing.
fn in_session_view(r: &AppRenderer) -> bool {
    handlers::in_session_view(r)
}

/// True where Left steps out to the parent list. A session level is the
/// exception: Left is inert there, leaving is Escape's job.
fn left_goes_back(r: &AppRenderer) -> bool {
    // A session's own level used to be a flat dead end. It still is for a
    // provider with nothing between its folders and its session (the terminal),
    // but where a session list exists Left steps down to it, so the hint has to
    // appear.
    if handlers::at_session_input_level(r) {
        return handlers::session_list_available(r);
    }
    not_at_root(r) && !crate::trash::at_top(r)
}

/// True in the git client's folder-browse view, where `:` opens the repository
/// that folder is in.
fn git_browsing(r: &AppRenderer) -> bool {
    handlers::browse_then_view_is_browsing(r)
}

/// True anywhere inside an open repository, where Escape closes it and goes
/// back to the folder listing — the same shape as `in_session_view` for a
/// shell.
fn git_can_close(r: &AppRenderer) -> bool {
    handlers::browse_then_view_is_open(r)
}

/// True for every provider that actually has a command palette *right now*. The
/// browse-then-session providers never do: their `:` opens a session instead,
/// and leaving this true for them would advertise two conflicting `:` hints at
/// once. The git client does, but not while it is still picking a repository.
fn has_command_palette(r: &AppRenderer) -> bool {
    !handlers::is_browse_then_session_provider(r) && !git_browsing(r) && !compose_available(r)
}

/// True where `:` opens second command mode, to write a line for a session's
/// prompt (`handlers::compose_available`).
fn compose_available(r: &AppRenderer) -> bool {
    handlers::compose_available(r)
}

/// True while a line is being written in second command mode.
fn in_compose(r: &AppRenderer) -> bool {
    handlers::in_compose(r)
}

/// True for the generic Command-mode Enter: every palette but a line being
/// written, which has its own Enter that puts the line in the prompt.
///
/// Without this the hint screen would advertise two different Enter actions at
/// once: `hints_for` filters by availability but dedupes only by label.
fn generic_command_enter(r: &AppRenderer) -> bool {
    !handlers::in_compose(r)
}

fn is_filebrowser(r: &AppRenderer) -> bool {
    active_provider_name(r) == Some("filebrowser")
}

fn is_editor(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.has_editor_semantics())
        .unwrap_or(false)
}

/// True when the active provider declared `supports_structural_edit()`.
///
/// The published way to ask for the generic editing keymap. Providers used to
/// be recognised here by name; this is what replaced that, so a plugin can
/// opt in the same way a built-in does.
fn provider_supports_structural_edit(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.supports_structural_edit())
        .unwrap_or(false)
}

fn has_dashboard(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .and_then(|p| p.dashboard_image_path())
        .is_some()
}

fn supports_config_files(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.supports_config_files())
        .unwrap_or(false)
}

/// Show config-file hints only when inside a provider (not at root provider list).
fn supports_config_files_hint(r: &AppRenderer) -> bool {
    not_at_root(r) && supports_config_files(r)
}

/// True when the active provider's command list includes `"delete"`.
/// Used to gate Ctrl+D / Delete key so they only act as message-delete in the
/// email client and remain inert (or fall through to other handlers) elsewhere.
fn avail_provider_has_delete(r: &AppRenderer) -> bool {
    crate::provider::get_commands(r)
        .iter()
        .any(|c| c == "delete")
}

/// True when the cursor is on a session row of a session list.
///
/// Gated on the row being an `Obj`, which is what excludes the `new session`
/// button and the first-prompt row: only the sessions themselves are `Obj`s.
fn avail_session_row_delete(r: &AppRenderer) -> bool {
    handlers::in_session_list(r) && handlers::focused_is_obj(r)
}

/// True when the active provider's command list includes `"toggle bookmark"`.
///
/// Gates `b` on the advertised command rather than on a provider name, so any
/// provider that grows bookmarks gets the key for free. `not_at_root` is
/// required and is not redundant: `get_commands` resolves through
/// `current_id.get(0)`, which on the root provider list still returns the
/// *highlighted* provider, so without it `b` there would bookmark.
fn avail_provider_has_toggle_bookmark(r: &AppRenderer) -> bool {
    not_at_root(r)
        && crate::provider::get_commands(r)
            .iter()
            .any(|c| c == crate::handlers::CMD_TOGGLE_BOOKMARK)
}

/// True when the focused container's children contain an `<input>` element.
fn children_have_input(r: &AppRenderer) -> bool {
    let Some(slice) = get_ffon_at_id(&r.ffon, &r.current_id) else {
        return false;
    };
    slice.iter().any(|elem| {
        let key = match elem {
            sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
            sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
        };
        tags::has_input(key)
    })
}

/// True when the focused element is a button.
fn focused_is_button(r: &AppRenderer) -> bool {
    let Some(slice) = get_ffon_at_id(&r.ffon, &r.current_id) else {
        return false;
    };
    let idx = r.current_id.last().unwrap_or(0);
    slice.get(idx).is_some_and(|e| {
        let k = match e {
            sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
            sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
        };
        tags::has_button(k)
    })
}

/// True when the focused element is a hyperlink.
fn focused_is_link(r: &AppRenderer) -> bool {
    // A real `<a href>` in a markup row is a link too.
    handlers::focused_element_raw(r).is_some_and(|raw| {
        let text = if r.sheets.markup_here() {
            sicompass_sdk::markup::plain(&raw)
        } else {
            raw
        };
        tags::has_link(&text)
    })
}

/// True when the focused element itself carries an `<input>`, `<input-all>`,
/// or `<password>` tag. A `<password>` field is edited exactly like an
/// `<input>` (it just renders masked), so the `i`/`a` insert shortcuts must
/// treat it as editable.
fn focused_is_input(r: &AppRenderer) -> bool {
    let Some(slice) = get_ffon_at_id(&r.ffon, &r.current_id) else {
        return false;
    };
    let idx = r.current_id.last().unwrap_or(0);
    slice.get(idx).is_some_and(|e| {
        let k = match e {
            sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
            sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
        };
        tags::has_input(k) || tags::has_password(k)
    })
}

/// I/A (generic): not at root and the focused element is an `<input>`.
fn avail_insert_on_input(r: &AppRenderer) -> bool {
    not_at_root(r) && focused_is_input(r)
}

/// A (filebrowser / editor): mirror of `avail_i_edit_hint` so rename via A shows the hint.
fn avail_a_edit_hint(r: &AppRenderer) -> bool {
    not_at_root(r) && (is_filebrowser(r) || is_editor(r))
}

/// True when we're navigated inside an email compose / reply / forward body section.
fn in_email_compose_body(r: &AppRenderer) -> bool {
    crate::provider::is_in_email_compose_body(r)
}

/// True when we're navigated inside any email compose / reply / forward context
/// (header fields OR body).
fn in_email_compose(r: &AppRenderer) -> bool {
    let path = crate::provider::current_path(r);
    let compose_roots = ["compose", "reply", "reply all", "forward"];
    let has_compose = path
        .trim_matches('/')
        .split('/')
        .any(|s| compose_roots.contains(&s));
    has_compose && not_at_root(r)
}

/// Structural editing is available wherever the active provider says it is.
///
/// This used to be three unrelated tests: a provider *name* (the file browser),
/// a *shape* (an "Add element:" sibling) and a *path* (the email compose body).
/// The first two are gone: `supports_structural_edit()` is asked of the
/// provider, may vary with its current path, and can be answered by a plugin.
///
/// The compose body stays a special case, and deliberately. The capability's
/// contract is that a provider will be handed *any* of its lists, at any depth,
/// through `sync_ffon_body_children` and must cope. The mail client's
/// implementation of that hook means one specific thing — "this is the draft
/// body" — so handing it a list from two levels deeper overwrites the draft
/// with a fragment of itself. Declaring a capability it cannot honour would buy
/// a tidier predicate and a corrupted draft.
///
/// The editor provider stays out: it has dedicated rows (`avail_editor_edit`),
/// and keeping it out stops the generic general-mode handlers from racing the
/// editor-specific ones now that editor providers share the general coordinate.
fn avail_structural_edit(r: &AppRenderer) -> bool {
    not_at_root(r) && (provider_supports_structural_edit(r) || in_email_compose_body(r))
}

/// FFON-tree delete: a provider that declared the capability *and* does not
/// route delete to disk.
///
/// The exclusion is load-bearing. `SHORTCUTS` is first-match-wins, and the
/// file-delete rows sit below the generic one, so without it a file browser
/// (which declares the capability, for Ctrl+I/A/X/V) would have Ctrl+D remove
/// the row instead of the file.
fn avail_ffon_delete(r: &AppRenderer) -> bool {
    not_at_root(r)
        && ((provider_supports_structural_edit(r) && !avail_file_delete(r))
            || in_email_compose_body(r))
}

/// Structural edit available in email compose body (General).
fn avail_compose_body_edit(r: &AppRenderer) -> bool {
    not_at_root(r) && in_email_compose_body(r)
}

/// File-level delete (General Delete / Ctrl+D) — filebrowser or editor provider.
fn avail_file_delete(r: &AppRenderer) -> bool {
    not_at_root(r) && (is_filebrowser(r) || is_editor(r))
}

/// Ctrl+X/V in General on files, and on the rows of a program with visual mode.
fn avail_file_clipboard(r: &AppRenderer) -> bool {
    not_at_root(r) && (is_filebrowser(r) || crate::visual::offered(r))
}

/// Ctrl+C copy target — any focused FFON element exists (root list included).
fn avail_copy(r: &AppRenderer) -> bool {
    let Some(slice) = get_ffon_at_id(&r.ffon, &r.current_id) else {
        return false;
    };
    slice.get(r.current_id.last().unwrap_or(0)).is_some()
}

/// Ctrl+Shift+C — advertised only when the focused element has an underlying
/// value distinct from its display text (link URL, image path, input value).
fn avail_copy_value(r: &AppRenderer) -> bool {
    let Some(slice) = get_ffon_at_id(&r.ffon, &r.current_id) else {
        return false;
    };
    let idx = r.current_id.last().unwrap_or(0);
    let Some(raw) = slice.get(idx).map(|e| match e {
        sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
        sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
    }) else {
        return false;
    };
    tags::has_link(raw) || tags::has_image(raw) || tags::has_input(raw)
}

/// Enter "Toggle" — focused item is a checkbox or a radio choice.
fn avail_enter_toggle(r: &AppRenderer) -> bool {
    not_at_root(r) && handlers::focused_is_toggle(r)
}

/// Enter "Activate" — focused item is a button.
fn avail_enter_activate(r: &AppRenderer) -> bool {
    not_at_root(r) && focused_is_button(r)
}

/// Enter "Follow link" — focused item is a link.
fn avail_enter_follow_link(r: &AppRenderer) -> bool {
    not_at_root(r) && focused_is_link(r)
}

/// Enter in General: not at root, not a link/button hint
fn avail_enter_op(r: &AppRenderer) -> bool {
    not_at_root(r)
}

/// I key (edit/enter insert) visible as "Edit" for filebrowser, invisible for others.
fn avail_i_edit_hint(r: &AppRenderer) -> bool {
    not_at_root(r) && is_filebrowser(r)
}

fn avail_editor_edit(r: &AppRenderer) -> bool {
    not_at_root(r) && is_editor(r)
}

/// What a left click on the selected row in General does, in keys. A click acts
/// at once: it is whichever key a user would press to use that row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Click {
    /// Press this key, through the table like any key.
    Press(Keycode),
    /// Go into the row's children. Right would start element mode on a row of
    /// several targets, and the click was beside them, not on one.
    Open,
    /// Selecting the row was all there was to do.
    Nothing,
}

/// The [`Click`] for the selected row in General. Built from the table's own
/// predicates, so it follows what Enter and Right do here.
///
/// - The provider list: Right, into the provider.
/// - An editor's line: `i`, to edit it (Enter there does nothing). One with
///   children opens.
/// - Beside the targets of a row of several: its children, or nothing.
/// - A checkbox, a radio choice, a link, a button, a lone image: Enter.
/// - An `<input>` field: `i`, to edit it. Not where the provider owns its rows'
///   editing (the file browser's names): there Enter opens the row.
/// - A row with children: Right.
/// - Anything else: Enter, which is what using a row is.
pub(crate) fn general_click(r: &AppRenderer) -> Click {
    if !not_at_root(r) {
        return Click::Press(Keycode::Right);
    }
    let multi_target = crate::in_element::wants_element_mode(r);
    let open = || {
        if multi_target {
            Click::Open
        } else {
            Click::Press(Keycode::Right)
        }
    };
    if is_editor(r) {
        return if focused_has_children(r) {
            open()
        } else {
            Click::Press(Keycode::I)
        };
    }
    // Beside the targets of a row of several: Enter would use the first one, and
    // the click was on none of them. Its children, if it has any, are what is left.
    if crate::in_element::enter_uses_first_target(r) {
        return if focused_has_children(r) {
            Click::Open
        } else {
            Click::Nothing
        };
    }
    if avail_enter_toggle(r)
        || avail_enter_follow_link(r)
        || avail_enter_activate(r)
        || crate::in_element::focused_is_only_an_image(r)
    {
        return Click::Press(Keycode::Return);
    }
    if focused_is_input(r) && !handlers::provider_declared_structural_edit(r) {
        return Click::Press(Keycode::I);
    }
    if focused_has_children(r) {
        return open();
    }
    Click::Press(Keycode::Return)
}

// ---------------------------------------------------------------------------
// Handler wrappers (for History param or mode-specific disambiguation)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// SHORTCUTS table
// ---------------------------------------------------------------------------

pub static SHORTCUTS: &[Shortcut] = &[
    // ---- In element mode, and the big view it opens ------------------------
    // First: these modes own these keys.
    Shortcut {
        key: Keycode::Escape,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Esc    Leave element",
        is_available: always,
        handle: crate::in_element::handle_escape,
    },
    Shortcut {
        key: Keycode::Right,
        key2: Some(Keycode::L),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Right  Next target",
        is_available: always,
        handle: crate::in_element::handle_right,
    },
    Shortcut {
        key: Keycode::Left,
        key2: Some(Keycode::H),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Left   Previous target",
        is_available: always,
        handle: crate::in_element::handle_left,
    },
    Shortcut {
        key: Keycode::Up,
        key2: Some(Keycode::K),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Up     Line above",
        is_available: always,
        handle: crate::in_element::handle_up,
    },
    Shortcut {
        key: Keycode::Down,
        key2: Some(Keycode::J),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Down   Line below",
        is_available: always,
        handle: crate::in_element::handle_down,
    },
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Enter  Activate",
        is_available: always,
        handle: crate::in_element::handle_enter,
    },
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "D      View image",
        is_available: crate::in_element::selected_is_image,
        handle: crate::in_element::handle_enter,
    },
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Ctrl+C Copy",
        is_available: always,
        handle: crate::in_element::handle_copy,
    },
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::InElement],
        label: "Ctrl+Shift+C Copy URL/value",
        is_available: always,
        handle: crate::in_element::handle_copy,
    },
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Dashboard],
        label: "Enter  Pause",
        is_available: crate::in_element::video_is_open,
        handle: crate::in_element::handle_toggle_video,
    },
    Shortcut {
        key: Keycode::Right,
        key2: Some(Keycode::L),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Dashboard],
        label: "Right  Next image",
        is_available: crate::in_element::in_image_view,
        handle: crate::in_element::handle_image_next,
    },
    Shortcut {
        key: Keycode::Left,
        key2: Some(Keycode::H),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Dashboard],
        label: "Left   Previous image",
        is_available: crate::in_element::in_image_view,
        handle: crate::in_element::handle_image_previous,
    },
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Dashboard],
        label: "Home   First image",
        is_available: crate::in_element::in_image_view,
        handle: crate::in_element::handle_image_first,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Dashboard],
        label: "End    Last image",
        is_available: crate::in_element::in_image_view,
        handle: crate::in_element::handle_image_last,
    },
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::Dashboard],
        label: "",
        is_available: crate::in_element::in_image_view,
        handle: crate::in_element::handle_image_first,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::Dashboard],
        label: "",
        is_available: crate::in_element::in_image_view,
        handle: crate::in_element::handle_image_last,
    },
    // ---- Escape (all meaningful modes) -----------------------------------
    // Hint only inside providers; dispatch fires everywhere.
    // In the terminal's shell view Escape returns to the folder listing rather
    // than popping a level, so it advertises that instead of the generic "Back".
    // Same handler either way — only the hint differs.
    // Escape in General in a launcher's window: close it, the way Escape in
    // launcher mode does. First, so nothing below takes the key.
    Shortcut {
        key: Keycode::Escape,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Esc    Close",
        is_available: escape_dismisses,
        handle: handlers::handle_dismiss,
    },
    Shortcut {
        key: Keycode::Escape,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Esc    Folders",
        is_available: in_session_view,
        handle: handlers::handle_escape,
    },
    Shortcut {
        key: Keycode::Escape,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Esc    Folders",
        is_available: git_can_close,
        handle: handlers::handle_escape,
    },
    Shortcut {
        key: Keycode::Escape,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Esc    Folders",
        is_available: in_trash,
        handle: handlers::handle_escape,
    },
    Shortcut {
        key: Keycode::Escape,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::Manual,
            Coordinate::Dashboard,
            Coordinate::ConfirmCloseTab,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
        ],
        label: "Esc    Back",
        is_available: not_at_root_unless_escape_dismisses,
        handle: handlers::handle_escape,
    },
    Shortcut {
        key: Keycode::Escape,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::Manual,
            Coordinate::Dashboard,
            Coordinate::ConfirmCloseTab,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
        ],
        label: "",
        is_available: always,
        handle: handlers::handle_escape,
    },
    // ---- Up / K ----------------------------------------------------------
    Shortcut {
        key: Keycode::Up,
        key2: Some(Keycode::K),
        ctrl: false,
        shift: false,
        modes: NAV_UP_DOWN,
        label: "Up     Previous",
        is_available: always,
        handle: handlers::handle_up,
    },
    Shortcut {
        key: Keycode::Up,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InputSearch],
        label: "Up     Prev match",
        is_available: always,
        handle: handlers::handle_input_search_up,
    },
    Shortcut {
        key: Keycode::Up,
        key2: None,
        ctrl: false,
        shift: false,
        modes: INSERT,
        label: "Up     Previous",
        is_available: always,
        handle: handlers::handle_up_insert,
    },
    Shortcut {
        key: Keycode::Up,
        key2: None,
        ctrl: false,
        shift: true,
        modes: INSERT,
        label: "Shift+Up Select up",
        is_available: always,
        handle: handlers::handle_shift_up_insert,
    },
    // ---- Down / J --------------------------------------------------------
    Shortcut {
        key: Keycode::Down,
        key2: Some(Keycode::J),
        ctrl: false,
        shift: false,
        modes: NAV_UP_DOWN,
        label: "Down   Next",
        is_available: always,
        handle: handlers::handle_down,
    },
    Shortcut {
        key: Keycode::Down,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InputSearch],
        label: "Down   Next match",
        is_available: always,
        handle: handlers::handle_input_search_down,
    },
    Shortcut {
        key: Keycode::Down,
        key2: None,
        ctrl: false,
        shift: false,
        modes: INSERT,
        label: "Down   Next",
        is_available: always,
        handle: handlers::handle_down_insert,
    },
    Shortcut {
        key: Keycode::Down,
        key2: None,
        ctrl: false,
        shift: true,
        modes: INSERT,
        label: "Shift+Down Select dn",
        is_available: always,
        handle: handlers::handle_shift_down_insert,
    },
    // ---- Right / L -------------------------------------------------------
    // A row with several targets: Right goes into element mode. First, so it wins over
    // the rows below. Right on the last target there goes into the row's children,
    // if it has any. A checkbox or a radio choice holding even one target goes in too,
    // because Enter changes it.
    Shortcut {
        key: Keycode::Right,
        key2: Some(Keycode::L),
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "Right  In element",
        is_available: crate::in_element::wants_element_mode,
        handle: crate::in_element::handle_enter_mode,
    },
    // A row's one link is followed with Enter, so Right does nothing on it.
    Shortcut {
        key: Keycode::Right,
        key2: Some(Keycode::L),
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "",
        is_available: focused_is_link,
        handle: handlers::ignore_key,
    },
    Shortcut {
        key: Keycode::Right,
        key2: Some(Keycode::L),
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "Right  Open",
        is_available: focused_has_children,
        handle: handlers::handle_right,
    },
    Shortcut {
        key: Keycode::Right,
        key2: Some(Keycode::L),
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "",
        is_available: always,
        handle: handlers::handle_right,
    },
    Shortcut {
        key: Keycode::Right,
        key2: None,
        ctrl: false,
        shift: false,
        modes: SEARCH,
        label: "Right  Navigate",
        is_available: always,
        handle: handlers::handle_search_right,
    },
    Shortcut {
        key: Keycode::Right,
        key2: None,
        ctrl: false,
        shift: false,
        modes: INSERT,
        label: "Right  Cursor right",
        is_available: always,
        handle: handlers::handle_text_cursor_right,
    },
    Shortcut {
        key: Keycode::Right,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Command],
        label: "Right  Cursor right",
        is_available: always,
        handle: handlers::handle_command_right,
    },
    Shortcut {
        key: Keycode::Right,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::ScrollSearch, Coordinate::InputSearch],
        label: "Right  Cursor right",
        is_available: always,
        handle: handlers::handle_text_cursor_right,
    },
    Shortcut {
        key: Keycode::Right,
        key2: None,
        ctrl: false,
        shift: true,
        modes: TEXT,
        label: "Shift+Right Select right",
        is_available: always,
        handle: handlers::handle_shift_right,
    },
    // ---- Left / H --------------------------------------------------------
    Shortcut {
        key: Keycode::Left,
        key2: Some(Keycode::H),
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "Left   Back",
        is_available: left_goes_back,
        handle: handlers::handle_left,
    },
    Shortcut {
        key: Keycode::Left,
        key2: Some(Keycode::H),
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "",
        is_available: always,
        handle: handlers::handle_left,
    },
    Shortcut {
        key: Keycode::Left,
        key2: None,
        ctrl: false,
        shift: false,
        modes: SEARCH,
        label: "Left   Navigate",
        is_available: always,
        handle: handlers::handle_search_left,
    },
    Shortcut {
        key: Keycode::Left,
        key2: None,
        ctrl: false,
        shift: false,
        modes: INSERT,
        label: "Left   Cursor left",
        is_available: always,
        handle: handlers::handle_text_cursor_left,
    },
    Shortcut {
        key: Keycode::Left,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Command],
        label: "Left   Cursor left",
        is_available: always,
        handle: handlers::handle_text_cursor_left,
    },
    Shortcut {
        key: Keycode::Left,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::ScrollSearch, Coordinate::InputSearch],
        label: "Left   Cursor left",
        is_available: always,
        handle: handlers::handle_text_cursor_left,
    },
    Shortcut {
        key: Keycode::Left,
        key2: None,
        ctrl: false,
        shift: true,
        modes: TEXT,
        label: "Shift+Left Select left",
        is_available: always,
        handle: handlers::handle_shift_left,
    },
    // ---- PageUp / PageDown -----------------------------------------------
    // Hint only inside providers; dispatch fires in every mode of `PAGE_MODES`.
    Shortcut {
        key: Keycode::PageUp,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::Manual,
        ],
        label: "PgUp   Page up",
        is_available: not_at_root_or_manual,
        handle: handlers::handle_page_up,
    },
    Shortcut {
        key: Keycode::PageUp,
        key2: None,
        ctrl: false,
        shift: false,
        modes: PAGE_MODES,
        label: "",
        is_available: always,
        handle: handlers::handle_page_up,
    },
    Shortcut {
        key: Keycode::PageDown,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::Manual,
        ],
        label: "PgDn   Page dn",
        is_available: not_at_root_or_manual,
        handle: handlers::handle_page_down,
    },
    Shortcut {
        key: Keycode::PageDown,
        key2: None,
        ctrl: false,
        shift: false,
        modes: PAGE_MODES,
        label: "",
        is_available: always,
        handle: handlers::handle_page_down,
    },
    // ---- Home / End (no modifier) ----------------------------------------
    // Element mode: the start or end of the line the selected target is on, the
    // row of any grid. Ctrl+Home and Ctrl+End take the first and last target.
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "Home   Row start",
        is_available: always,
        handle: handlers::handle_home,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InElement],
        label: "End    Row end",
        is_available: always,
        handle: handlers::handle_end,
    },
    // Hint only inside providers; dispatch fires everywhere.
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::Manual,
        ],
        label: "Home   First",
        is_available: not_at_root_or_manual,
        handle: handlers::handle_home,
    },
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
            Coordinate::ConfirmCloseTab,
        ],
        label: "",
        is_available: always,
        handle: handlers::handle_home,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::Manual,
        ],
        label: "End    Last",
        is_available: not_at_root_or_manual,
        handle: handlers::handle_end,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
            Coordinate::ConfirmCloseTab,
        ],
        label: "",
        is_available: always,
        handle: handlers::handle_end,
    },
    // ---- Home / End (Ctrl) -----------------------------------------------
    // Home and End are the ends of a line, Ctrl+Home and Ctrl+End the ends of
    // the whole thing (`handlers::handle_ctrl_home`): a text field's whole text,
    // a list's first and last row, a row of targets' first and last target. In a
    // search or a colon prompt the query is one line, so they take the list's.
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
        ],
        label: "Ctrl+Home First item",
        is_available: always,
        handle: handlers::handle_ctrl_home,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
        ],
        label: "Ctrl+End  Last item",
        is_available: always,
        handle: handlers::handle_ctrl_end,
    },
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::InputSearch,
        ],
        label: "Ctrl+Home Text start",
        is_available: always,
        handle: handlers::handle_ctrl_home,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::InputSearch,
        ],
        label: "Ctrl+End  Text end",
        is_available: always,
        handle: handlers::handle_ctrl_end,
    },
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::InElement,
            Coordinate::Scroll,
            Coordinate::Manual,
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
            Coordinate::ConfirmCloseTab,
        ],
        label: "",
        is_available: always,
        handle: handlers::handle_ctrl_home,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::VisualList,
            Coordinate::InElement,
            Coordinate::Scroll,
            Coordinate::Manual,
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
            Coordinate::ConfirmCloseTab,
        ],
        label: "",
        is_available: always,
        handle: handlers::handle_ctrl_end,
    },
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: true,
        shift: true,
        modes: INSERT,
        label: "",
        is_available: always,
        handle: handlers::handle_shift_text_start,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: true,
        shift: true,
        modes: INSERT,
        label: "",
        is_available: always,
        handle: handlers::handle_shift_text_end,
    },
    // ---- Home / End (Shift) ---------------------------------------------
    Shortcut {
        key: Keycode::Home,
        key2: None,
        ctrl: false,
        shift: true,
        modes: TEXT,
        label: "Shift+Home Sel. start",
        is_available: always,
        handle: handlers::handle_shift_home,
    },
    Shortcut {
        key: Keycode::End,
        key2: None,
        ctrl: false,
        shift: true,
        modes: TEXT,
        label: "Shift+End  Sel. end",
        is_available: always,
        handle: handlers::handle_shift_end,
    },
    // ---- Tab -------------------------------------------------------------
    Shortcut {
        key: Keycode::Tab,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "Tab    Manual",
        is_available: always,
        handle: handlers::handle_manual,
    },
    // f (general mode): search the list. It was Tab, which is the beginner's manual now.
    Shortcut {
        key: Keycode::F,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::Manual,
            Coordinate::VisualList,
        ],
        label: "F      Search",
        is_available: always,
        handle: handlers::handle_tab,
    },
    // Second command mode: Tab completes the line from the highlighted row.
    Shortcut {
        key: Keycode::Tab,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Command],
        label: "Tab    Complete",
        is_available: in_compose,
        handle: handlers::handle_tab_compose,
    },
    // Insert: Tab is four spaces, or the selected lines indented, in every
    // field. Shift+Tab takes an indent off.
    Shortcut {
        key: Keycode::Tab,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Insert],
        label: "Tab    Indent",
        is_available: always,
        handle: handlers::handle_tab_insert,
    },
    Shortcut {
        key: Keycode::Tab,
        key2: None,
        ctrl: false,
        shift: true,
        modes: &[Coordinate::Insert],
        label: "Shift+Tab Unindent",
        is_available: always,
        handle: handlers::handle_shift_tab_insert,
    },
    // Insert: Ctrl+: searches one list from the field, its completions, the
    // commands and the rows around it, and Enter fills the field or runs the
    // command. `:` is Shift+`;` on some layouts and a key of its own on others
    // (AZERTY), so two rows, as for `:` itself.
    Shortcut {
        key: Keycode::Semicolon,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::Insert],
        label: "Ctrl+:  Command",
        is_available: not_editing_together,
        handle: handlers::handle_ctrl_colon_insert,
    },
    Shortcut {
        key: Keycode::Colon,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::Insert],
        label: "Ctrl+:  Command",
        is_available: not_editing_together,
        handle: handlers::handle_ctrl_colon_insert,
    },
    // ---- Words (Ctrl+Left/Right, Ctrl+Backspace/Delete) --------------------
    // In every text there is: a field, a search query, a colon prompt, the
    // filters of meta and the tab switcher (deletion only, they have no caret to
    // move). Ctrl+Shift grows the selection by words.
    Shortcut {
        key: Keycode::Left,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
        ],
        label: "Ctrl+Left Word left",
        is_available: always,
        handle: handlers::handle_word_left,
    },
    Shortcut {
        key: Keycode::Right,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
        ],
        label: "Ctrl+Right Word right",
        is_available: always,
        handle: handlers::handle_word_right,
    },
    Shortcut {
        key: Keycode::Left,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
        ],
        label: "",
        is_available: always,
        handle: handlers::handle_shift_word_left,
    },
    Shortcut {
        key: Keycode::Right,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
        ],
        label: "",
        is_available: always,
        handle: handlers::handle_shift_word_right,
    },
    Shortcut {
        key: Keycode::Backspace,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::Insert,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
            Coordinate::Meta,
        ],
        label: "Ctrl+Bspc Delete word",
        is_available: always,
        handle: handlers::handle_delete_word_back,
    },
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::Insert,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
        ],
        label: "Ctrl+Del Delete word fwd",
        is_available: always,
        handle: handlers::handle_delete_word_forward,
    },
    // ---- Backspace -------------------------------------------------------
    Shortcut {
        key: Keycode::Backspace,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Bspc   Backspace",
        is_available: not_at_root,
        handle: handlers::handle_backspace,
    },
    Shortcut {
        key: Keycode::Backspace,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
            Coordinate::Meta,
        ],
        label: "Bspc   Backspace",
        is_available: always,
        handle: handlers::handle_backspace,
    },
    // ---- Delete (forward) ------------------------------------------------
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
        ],
        label: "Del    Delete fwd",
        is_available: always,
        handle: handlers::handle_delete_forward,
    },
    // ---- Return ----------------------------------------------------------
    // General: Enter → change a checkbox or a radio choice, whatever it holds.
    // First, in an editor too, and before the rows below: a link, button,
    // picture or video in it is reached with Right.
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Enter  Toggle",
        is_available: avail_enter_toggle,
        handle: handlers::handle_enter_general,
    },
    // General: Enter does nothing in an editor provider, at any depth. It used
    // to append a line, which a user took for a slip of the key: Ctrl+A is how
    // a line is added. Unlabelled so no key list offers it, and before the
    // other `handle_enter_general` rows below, which would commit the row's text
    // unchanged (an editor's lines are `<input>`s). After the toggle row: an
    // editor's checkboxes and radio choices (the word processor's page size)
    // still change with Enter.
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "",
        is_available: is_editor,
        handle: handlers::ignore_key,
    },
    // General: Enter on a row with several targets → what Enter in element mode does
    // on the first. After the toggle row: a checkbox or a radio choice is changed.
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Enter  Use first",
        is_available: crate::in_element::enter_uses_first_target,
        handle: crate::in_element::handle_enter_first,
    },
    // General: Enter → activate element
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Enter  View image",
        is_available: crate::in_element::focused_is_only_an_image,
        handle: crate::in_element::handle_view_only_image,
    },
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Enter  Follow link",
        is_available: avail_enter_follow_link,
        handle: crate::in_element::handle_enter_link,
    },
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Enter  Activate",
        is_available: avail_enter_activate,
        handle: crate::in_element::handle_enter_button,
    },
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Enter  Open",
        is_available: avail_enter_op,
        handle: handlers::handle_enter_general,
    },
    // Goto: Enter → the new tab is there, inside the row if it has children. Before the
    // search's Enter, which goes to the row.
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::SimpleSearch],
        label: "Enter  Go there",
        is_available: choosing,
        handle: handlers::handle_enter_goto,
    },
    // Search: Enter → go to the highlighted element in General mode (never
    // activates it — a checkbox/radio is toggled by a second Enter once the
    // cursor has landed).
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: SEARCH,
        label: "Enter  Go to element",
        is_available: always,
        handle: handlers::handle_enter_search,
    },
    // Second command mode: Enter → put the line in the prompt and edit it
    // there. Must precede the generic Command Enter below.
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Command],
        label: "Enter  Fill input",
        is_available: in_compose,
        handle: handlers::handle_enter_compose,
    },
    // Command: Enter → execute command
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Command],
        label: "Enter  Execute",
        is_available: generic_command_enter,
        handle: handlers::handle_enter_command,
    },
    // Scroll modes: Enter → go to the highlighted element in General mode
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Scroll, Coordinate::ScrollSearch],
        label: "Enter  Go to element",
        is_available: always,
        handle: handlers::handle_enter_scroll,
    },
    // Input search: Enter → back to Insert with the caret at the current match
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::InputSearch],
        label: "Enter  Go to match",
        is_available: always,
        handle: handlers::handle_enter_input_search,
    },
    // Close-tab confirmation: Enter → activate highlighted button
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::ConfirmCloseTab],
        label: "Enter  Confirm",
        is_available: always,
        handle: handlers::handle_enter_confirm_close_tab,
    },
    // Tab switcher: Enter → switch to highlighted tab
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::TabSwitcher],
        label: "Enter  Switch",
        is_available: always,
        handle: handlers::handle_enter_tab_switcher,
    },
    // Tab switcher: Delete / Ctrl+D → close the highlighted tab. Plain `d` is
    // not bound: it would also reach the type-to-filter query as text.
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::TabSwitcher],
        label: "Del    Close tab",
        is_available: more_than_one_tab,
        handle: handlers::handle_tab_switcher_delete,
    },
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::TabSwitcher],
        label: "Ctrl+D Close tab",
        is_available: more_than_one_tab,
        handle: handlers::handle_tab_switcher_delete,
    },
    // The cut and copy buffers: Enter → paste the highlighted one
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Paste],
        label: "Enter  Paste",
        is_available: always,
        handle: handlers::handle_enter_buffers,
    },
    // Delete / Ctrl+D → take it out of the list, for good
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Paste],
        label: "Del    Remove buffer",
        is_available: always,
        handle: handlers::handle_buffers_delete,
    },
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::Paste],
        label: "Ctrl+D Remove buffer",
        is_available: always,
        handle: handlers::handle_buffers_delete,
    },
    // Insert modes: Ctrl+Return → newline
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: true,
        shift: false,
        modes: &[Coordinate::Insert],
        label: "Ctrl+Enter Newline",
        is_available: always,
        handle: handlers::handle_ctrl_enter_insert,
    },
    // Normal: Return → commit + escape (no disk write)
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Normal],
        label: "Enter  Confirm",
        is_available: always,
        handle: handlers::handle_return_in_normal,
    },
    // Insert / Insert: Return → commit edit (disk write via provider)
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: &[Coordinate::Insert],
        label: "Enter  Confirm",
        is_available: always,
        handle: handlers::handle_enter_insert,
    },
    // ---- Colon / Semicolon+Shift (command mode entry) --------------------
    // `handle_colon` branches on the provider itself; these rows differ only in
    // the hint they advertise. The browse-then-session providers have no command
    // palette — their `:` opens a session in the folder being listed — so each
    // gets its own label, and only the generic row is left for everyone else.
    // Inside a session `:` writes a line (the Compose rows), and Escape is the
    // only way back to the folders.
    //
    // `:` is Shift+`;` on most layouts, but SDL reports it as either
    // `Semicolon` with shift or `Colon` without, depending on the layout — hence
    // two keycodes per hint.
    // In a session with a prompt, `:` writes a line for it (second command
    // mode) rather than swapping views. Keyed on the provider listing
    // `COMPOSE_COMMAND`, not on its name, so a plugin gets it too. Must precede
    // the rows below, which are about the folder view. Only in General: typing,
    // `:` is a typed colon.
    Shortcut {
        key: Keycode::Semicolon,
        key2: None,
        ctrl: false,
        shift: true,
        modes: &[Coordinate::General],
        label: ":      Compose",
        is_available: compose_available,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Colon,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: ":      Compose",
        is_available: compose_available,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Semicolon,
        key2: None,
        ctrl: false,
        shift: true,
        modes: &[Coordinate::General],
        label: ":      Shell",
        is_available: terminal_browsing,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Semicolon,
        key2: None,
        ctrl: false,
        shift: true,
        modes: &[Coordinate::General],
        label: ":      Claude",
        is_available: claude_browsing,
        handle: handlers::handle_colon,
    },
    // In the session list `:` has nowhere left to go, and matching no row at
    // all would make the key look broken. `handle_colon` routes to
    // `open_session_view`, which refuses with the spoken "press Escape to
    // leave" — the same answer `:` gives inside a session.
    Shortcut {
        key: Keycode::Semicolon,
        key2: None,
        ctrl: false,
        shift: true,
        modes: &[Coordinate::General],
        label: "",
        is_available: session_list_open,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Semicolon,
        key2: None,
        ctrl: false,
        shift: true,
        modes: &[Coordinate::General],
        label: ":      Repository",
        is_available: git_browsing,
        handle: handlers::handle_colon,
    },
    // Also in Dashboard: an interactive dashboard is a second view of the same
    // provider, so the palette that reaches its commands should not vanish
    // because the user is looking at the other view. Same shape as the `t` row
    // further down. The dashboard fast-path in `dispatch_key` decides when `:`
    // gets this far; the browse-then-session providers are excluded by
    // `has_command_palette`, so a shell never loses the character.
    Shortcut {
        key: Keycode::Semicolon,
        key2: None,
        ctrl: false,
        shift: true,
        modes: &[Coordinate::General, Coordinate::Dashboard],
        label: ":      Command",
        is_available: has_command_palette,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Colon,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: ":      Shell",
        is_available: terminal_browsing,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Colon,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: ":      Claude",
        is_available: claude_browsing,
        handle: handlers::handle_colon,
    },
    // In the session list `:` has nowhere left to go, and matching no row at
    // all would make the key look broken. `handle_colon` routes to
    // `open_session_view`, which refuses with the spoken "press Escape to
    // leave" — the same answer `:` gives inside a session.
    Shortcut {
        key: Keycode::Colon,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "",
        is_available: session_list_open,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Colon,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: ":      Repository",
        is_available: git_browsing,
        handle: handlers::handle_colon,
    },
    Shortcut {
        key: Keycode::Colon,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General, Coordinate::Dashboard],
        label: ":      Command",
        is_available: has_command_palette,
        handle: handlers::handle_colon,
    },
    // ---- I / A (enter insert/append mode) --------------------------------
    // Editor provider: i/a enter Insert so commit_edit fires on Enter → writes to disk.
    // These rows must precede the generic avail_insert_on_input rows to take priority.
    // ---- Trash mode: keys that change a file say why they do not here --------
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "",
        is_available: in_trash,
        handle: crate::trash::refuse,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "",
        is_available: in_trash,
        handle: crate::trash::refuse,
    },
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: true,
        shift: false,
        modes: GENERAL,
        label: "",
        is_available: in_trash,
        handle: crate::trash::refuse,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: true,
        shift: false,
        modes: GENERAL,
        label: "",
        is_available: in_trash,
        handle: crate::trash::refuse,
    },
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "I      Edit",
        is_available: avail_editor_edit,
        handle: handlers::handle_editor_provider_i,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "A      Append",
        is_available: avail_editor_edit,
        handle: handlers::handle_editor_provider_a,
    },
    // Generic i/a for filebrowser and other providers with <input> elements.
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "I      Edit input",
        is_available: avail_i_edit_hint,
        handle: handlers::handle_i,
    },
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "I      Edit input",
        is_available: avail_insert_on_input,
        handle: handlers::handle_i,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "A      Append",
        is_available: avail_a_edit_hint,
        handle: handlers::handle_a,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "A      Append",
        is_available: avail_insert_on_input,
        handle: handlers::handle_a,
    },
    // ---- Ctrl+I / Ctrl+A (structural insert/append) ----------------------
    // General: insert/append placeholder
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+I Insert before",
        is_available: avail_structural_edit,
        handle: handlers::handle_ctrl_i_general,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+A Insert after",
        is_available: avail_structural_edit,
        handle: handlers::handle_ctrl_a_general,
    },
    // General, editor provider: custom insert/append (file-line or dir-placeholder).
    // Must precede the generic ctrl_i_editor / ctrl_a_editor rows.
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+I Insert before",
        is_available: avail_editor_edit,
        handle: handlers::handle_editor_ctrl_i,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+A Insert after",
        is_available: avail_editor_edit,
        handle: handlers::handle_editor_ctrl_a,
    },
    // Insert: Ctrl+Shift+I/A — escape, insert/append, re-enter insert
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::Insert],
        label: "Ctrl+Shift+I Insert before",
        is_available: avail_structural_edit,
        handle: handlers::handle_ctrl_shift_i_insert,
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::Insert],
        label: "Ctrl+Shift+A Insert after",
        is_available: avail_structural_edit,
        handle: handlers::handle_ctrl_shift_a_insert,
    },
    // The search of visual mode: the rows it shows, as in the mode itself.
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::SimpleSearch],
        label: "Ctrl+A Select all",
        is_available: |r| r.visual.is_some(),
        handle: crate::visual::toggle_all,
    },
    // Search/Insert/Command: Ctrl+A → select all
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TEXT,
        label: "Ctrl+A Select all",
        is_available: always,
        handle: handlers::handle_select_all,
    },
    // ---- D ---------------------------------------------------------------
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "D      View image",
        is_available: crate::in_element::focused_is_only_an_image,
        handle: crate::in_element::handle_view_only_image,
    },
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "D      Dashboard",
        is_available: has_dashboard,
        handle: handlers::handle_dashboard,
    },
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "",
        is_available: always,
        handle: handlers::handle_dashboard,
    },
    // ---- S (enter scroll mode) -------------------------------------------
    // General mode only — including when the active provider is an editor.
    Shortcut {
        key: Keycode::S,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General, Coordinate::Manual],
        label: "S      Scroll",
        is_available: avail_scroll,
        handle: handlers::handle_s,
    },
    // ---- M (show or hide the meta of a list) -----------------------------
    // General mode only. Two rows, because the hint says which of the two it does,
    // and a nameless one that says there is no meta here.
    Shortcut {
        key: Keycode::M,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "M      Show meta",
        is_available: crate::meta::can_show,
        handle: crate::meta::toggle,
    },
    Shortcut {
        key: Keycode::M,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "M      Hide meta",
        is_available: crate::meta::can_hide,
        handle: crate::meta::toggle,
    },
    Shortcut {
        key: Keycode::M,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "",
        is_available: always,
        handle: crate::meta::toggle,
    },
    // ---- Ctrl+M (meta mode, the keys there are here) ----------------------
    Shortcut {
        key: Keycode::M,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::InElement,
            Coordinate::VisualList,
            Coordinate::Manual,
        ],
        label: "Ctrl+M Meta mode",
        is_available: always,
        handle: handlers::handle_meta,
    },
    // ---- Ctrl+Shift+M (what every mode is for) ----------------------------
    Shortcut {
        key: Keycode::M,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[
            Coordinate::General,
            Coordinate::Insert,
            Coordinate::InElement,
            Coordinate::VisualList,
            Coordinate::Manual,
        ],
        label: "Ctrl+Shift+M Modes manual",
        is_available: can_open_modes_manual,
        handle: handlers::handle_modes_manual,
    },
    // ---- Z (per-tab Timeline inspection view) ----------------------------
    // General mode only. Ctrl+Z / Ctrl+Shift+Z (undo/redo) are bound below.
    Shortcut {
        key: Keycode::Z,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Z      Timeline",
        is_available: app_keys,
        handle: handlers::handle_z,
    },
    // ---- v (visual mode: act on several rows at once) ----------------------
    Shortcut {
        key: Keycode::V,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "v      Visual mode",
        is_available: can_open_visual,
        handle: crate::visual::open,
    },
    Shortcut {
        key: Keycode::Return,
        key2: Some(Keycode::KpEnter),
        ctrl: false,
        shift: false,
        modes: VISUAL_LIST,
        label: "Enter  Toggle",
        is_available: always,
        handle: crate::visual::toggle,
    },
    Shortcut {
        key: Keycode::Up,
        key2: None,
        ctrl: false,
        shift: true,
        modes: VISUAL_LIST,
        label: "Shift+Up Select up",
        is_available: always,
        handle: |r| crate::visual::extend_range(r, false),
    },
    Shortcut {
        key: Keycode::Down,
        key2: None,
        ctrl: false,
        shift: true,
        modes: VISUAL_LIST,
        label: "Shift+Down Select dn",
        is_available: always,
        handle: |r| crate::visual::extend_range(r, true),
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: true,
        shift: false,
        modes: VISUAL_LIST,
        label: "Ctrl+A Select all",
        is_available: always,
        handle: crate::visual::toggle_all,
    },
    Shortcut {
        key: Keycode::I,
        key2: None,
        ctrl: false,
        shift: false,
        modes: VISUAL_LIST,
        label: "I      Edit",
        is_available: always,
        handle: |r| crate::visual::edit(r, false),
    },
    Shortcut {
        key: Keycode::A,
        key2: None,
        ctrl: false,
        shift: false,
        modes: VISUAL_LIST,
        label: "A      Append",
        is_available: always,
        handle: |r| crate::visual::edit(r, true),
    },
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: VISUAL_LIST,
        label: "Del    Delete",
        is_available: always,
        handle: handlers::handle_file_delete,
    },
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: VISUAL_LIST,
        label: "Ctrl+D Delete",
        is_available: always,
        handle: handlers::handle_file_delete,
    },
    Shortcut {
        key: Keycode::X,
        key2: None,
        ctrl: true,
        shift: false,
        modes: VISUAL_LIST,
        label: "Ctrl+X Cut",
        is_available: always,
        handle: handlers::handle_ctrl_x,
    },
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: false,
        modes: VISUAL_LIST,
        label: "Ctrl+C Copy",
        is_available: always,
        handle: handlers::handle_ctrl_c,
    },
    Shortcut {
        key: Keycode::V,
        key2: None,
        ctrl: true,
        shift: false,
        modes: VISUAL_LIST,
        label: "Ctrl+V Paste",
        is_available: always,
        handle: handlers::handle_ctrl_v,
    },
    // ---- r (trash mode: put a file back where it was) ------------------------
    Shortcut {
        key: Keycode::R,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General, Coordinate::VisualList],
        label: "r      Revert",
        is_available: crate::trash::can_revert,
        handle: crate::trash::revert,
    },
    // ---- b (toggle bookmark) ---------------------------------------------
    // General mode only, and only for a provider advertising the command (the
    // web browser). Marks the focused history row, or the page being read.
    Shortcut {
        key: Keycode::B,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "b      Bookmark",
        is_available: avail_provider_has_toggle_bookmark,
        handle: handlers::handle_toggle_bookmark,
    },
    // ---- Ctrl+D / Delete key → provider delete command (email message delete) ----
    // These must come before the editor/filebrowser Ctrl+D rows so they win when
    // the active provider advertises "delete" (e.g. email client in folder/message view).
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+D Delete",
        is_available: avail_provider_has_delete,
        handle: handlers::invoke_provider_delete,
    },
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Del    Delete",
        is_available: avail_provider_has_delete,
        handle: handlers::invoke_provider_delete,
    },
    // ---- Ctrl+D / Delete on a session row -------------------------
    // Deliberately not routed through the reserved `"delete"` command id above:
    // `invoke_provider_delete` unwinds the cursor to depth 3 before acting, and
    // a session list sits at whatever depth the folder it describes does, so
    // that would walk the user out of the list before deleting anything. The
    // board provider and the git client avoid that id for the same reason.
    //
    // Nothing below could match anyway (claude declares neither editor
    // semantics nor structural edit), so the position here is documentation
    // rather than arbitration. The provider answers with a confirmation; this
    // key removes nothing on its own.
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+D Delete",
        is_available: avail_session_row_delete,
        handle: handlers::handle_session_row_delete,
    },
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Del    Delete",
        is_available: avail_session_row_delete,
        handle: handlers::handle_session_row_delete,
    },
    // ---- Ctrl+D / Delete in General for editor provider -----------
    // Routes to handle_file_delete so the provider's delete_item is called (writes to disk).
    // Must precede the generic structural-delete rows so editor provider wins.
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+D Delete",
        is_available: avail_editor_edit,
        handle: handlers::handle_file_delete,
    },
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Del    Delete",
        is_available: avail_editor_edit,
        handle: handlers::handle_file_delete,
    },
    // ---- Ctrl+D / Delete (delete FFON element in General) ---------
    // Fires for the compose body, and for any provider that declared
    // `supports_structural_edit()` and does not route delete to disk.
    // Filebrowser/editor have dedicated file-delete rows above.
    //
    // Both keys are bound: the Delete key had no `avail_ffon_delete` row at all,
    // so a provider on this path could only delete with Ctrl+D.
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+D Delete",
        is_available: avail_ffon_delete,
        handle: handlers::handle_structural_delete,
    },
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Del    Delete",
        is_available: avail_ffon_delete,
        handle: handlers::handle_structural_delete,
    },
    // General Ctrl+D → compose body element delete (before filebrowser entry)
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+D Delete",
        is_available: avail_compose_body_edit,
        handle: handlers::handle_delete_body_element,
    },
    // General Ctrl+D → file delete
    Shortcut {
        key: Keycode::D,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+D Delete",
        is_available: avail_file_delete,
        handle: handlers::handle_file_delete,
    },
    // ---- Delete key (file delete in General) --------------------
    // Compose body delete (before filebrowser entry)
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Del    Delete",
        is_available: avail_compose_body_edit,
        handle: handlers::handle_delete_body_element,
    },
    Shortcut {
        key: Keycode::Delete,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "Del    Delete",
        is_available: avail_file_delete,
        handle: handlers::handle_file_delete,
    },
    // ---- Ctrl+X / C / V -------------------------------------------------
    // The manual is read-only: Ctrl+C copies the line, and Ctrl+X does too.
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::Manual],
        label: "Ctrl+C Copy",
        is_available: always,
        handle: handlers::handle_ctrl_c,
    },
    Shortcut {
        key: Keycode::X,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::Manual],
        label: "Ctrl+X Cut",
        is_available: always,
        handle: handlers::handle_ctrl_x,
    },
    // General: compose body clipboard (before filebrowser entries)
    Shortcut {
        key: Keycode::X,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+X Cut",
        is_available: avail_compose_body_edit,
        handle: handlers::handle_ctrl_x,
    },
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+C Copy",
        is_available: avail_compose_body_edit,
        handle: handlers::handle_ctrl_c,
    },
    Shortcut {
        key: Keycode::V,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+V Paste",
        is_available: avail_compose_body_edit,
        handle: handlers::handle_ctrl_v,
    },
    // General: filebrowser file clipboard (show hint)
    Shortcut {
        key: Keycode::X,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+X Cut",
        is_available: avail_file_clipboard,
        handle: handlers::handle_ctrl_x,
    },
    Shortcut {
        key: Keycode::V,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+V Paste",
        is_available: avail_file_clipboard,
        handle: handlers::handle_ctrl_v,
    },
    // Copy: available for any focused element (all providers, root included).
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+C Copy",
        is_available: avail_copy,
        handle: handlers::handle_ctrl_c,
    },
    // Copy underlying value (link URL / image path / input value).
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::General],
        label: "Ctrl+Shift+C Copy URL/value",
        is_available: avail_copy_value,
        handle: handlers::handle_ctrl_shift_c,
    },
    // General + text modes: clipboard (dispatch always, hint for structural contexts)
    Shortcut {
        key: Keycode::X,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+X Cut",
        is_available: avail_structural_edit,
        handle: handlers::handle_ctrl_x,
    },
    Shortcut {
        key: Keycode::X,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TEXT,
        label: "Ctrl+X Cut",
        is_available: always,
        handle: handlers::handle_ctrl_x,
    },
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TEXT,
        label: "Ctrl+C Copy",
        is_available: always,
        handle: handlers::handle_ctrl_c,
    },
    Shortcut {
        key: Keycode::V,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+V Paste",
        is_available: avail_structural_edit,
        handle: handlers::handle_ctrl_v,
    },
    Shortcut {
        key: Keycode::V,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TEXT,
        label: "Ctrl+V Paste",
        is_available: always,
        handle: handlers::handle_ctrl_v,
    },
    // The cut and copy buffers. A dashboard keeps the key for its program, see
    // `dispatch_key`.
    Shortcut {
        key: Keycode::V,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::General, Coordinate::Insert],
        label: "Ctrl+Shift+V Paste mode",
        is_available: can_open_buffers,
        handle: handlers::handle_ctrl_shift_v,
    },
    // ---- Ctrl+F (extended search) ----------------------------------------
    Shortcut {
        key: Keycode::F,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[
            Coordinate::General,
            Coordinate::Insert,
            Coordinate::Normal,
            Coordinate::Visual,
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Scroll,
            Coordinate::ScrollSearch,
            Coordinate::InputSearch,
            Coordinate::Manual,
        ],
        label: "Ctrl+F Extended search",
        is_available: can_search_below,
        handle: handlers::handle_ctrl_f,
    },
    // ---- Ctrl+Z / Ctrl+Shift+Z (undo / redo) ----------------------------
    Shortcut {
        key: Keycode::Z,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+Z Undo",
        is_available: not_at_root_and_app_keys,
        handle: handlers::handle_undo,
    },
    Shortcut {
        key: Keycode::Z,
        key2: None,
        ctrl: true,
        shift: false,
        modes: UNDO_MODES_ALL,
        label: "Ctrl+Z Undo",
        is_available: undo_keys,
        handle: handlers::handle_undo,
    },
    Shortcut {
        key: Keycode::Z,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::General],
        label: "Ctrl+Shift+Z Redo",
        is_available: not_at_root_and_app_keys,
        handle: handlers::handle_redo,
    },
    Shortcut {
        key: Keycode::Z,
        key2: None,
        ctrl: true,
        shift: true,
        modes: UNDO_MODES_ALL,
        label: "Ctrl+Shift+Z Redo",
        is_available: undo_keys,
        handle: handlers::handle_redo,
    },
    // ---- Ctrl+U (apply staged self-update) -------------------------------
    // Visible only when a staged update is actually pending; the header
    // banner is the discoverability hint.
    Shortcut {
        key: Keycode::U,
        key2: None,
        ctrl: true,
        shift: false,
        modes: GENERAL,
        label: "Ctrl+U Install update",
        is_available: update_pending,
        handle: handlers::handle_apply_update,
    },
    // ---- F5 / Ctrl+R (refresh) ------------------------------------------
    Shortcut {
        key: Keycode::F5,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General],
        label: "F5     Refresh",
        is_available: always,
        handle: handlers::handle_f5,
    },
    // A Mac keyboard's F5 is a system key (backlight, Dictation) that never
    // reaches the app without Fn, so refresh has a second key everywhere.
    Shortcut {
        key: Keycode::R,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+R Refresh",
        is_available: always,
        handle: handlers::handle_f5,
    },
    // ---- Tab management (Ctrl+T / Ctrl+Shift+T / Ctrl+Tab / Ctrl+Shift+Tab / Ctrl+1..9)
    Shortcut {
        key: Keycode::T,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "Ctrl+T New tab",
        is_available: app_keys,
        handle: handlers::handle_tab_new,
    },
    Shortcut {
        key: Keycode::T,
        key2: None,
        ctrl: true,
        shift: true,
        modes: TAB_MODES,
        label: "Ctrl+Shift+T Close tab",
        is_available: more_than_one_tab,
        handle: handlers::handle_tab_close,
    },
    // Ctrl+W — whereami from any mode (there is no plain `w` binding). A Ctrl
    // chord is never typed into a filter or an editor, so it works everywhere.
    Shortcut {
        key: Keycode::W,
        key2: None,
        ctrl: true,
        shift: false,
        modes: ALL_MODES,
        label: "Ctrl+W Where am I",
        is_available: always,
        handle: handlers::handle_whereami_any_mode,
    },
    // Ctrl+Tab / Ctrl+Shift+Tab open the held MRU switcher and walk it; they
    // stay active inside TabSwitcher so repeated taps keep advancing. Releasing
    // Ctrl commits (handled via Event::KeyUp, not the shortcut table).
    Shortcut {
        key: Keycode::Tab,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_CYCLE_MODES,
        label: "Ctrl+Tab Next tab",
        is_available: more_than_one_tab,
        handle: handlers::handle_ctrl_tab,
    },
    Shortcut {
        key: Keycode::Tab,
        key2: None,
        ctrl: true,
        shift: true,
        modes: TAB_CYCLE_MODES,
        label: "Ctrl+Shift+Tab Prev tab",
        is_available: more_than_one_tab,
        handle: handlers::handle_ctrl_shift_tab,
    },
    // t (general mode) — open the sticky MRU tab switcher palette. Available
    // with a single tab too: its first row creates a new tab.
    Shortcut {
        key: Keycode::T,
        key2: None,
        ctrl: false,
        shift: false,
        modes: &[Coordinate::General, Coordinate::Dashboard],
        label: "t      Switch tab",
        is_available: app_keys,
        handle: handlers::handle_t_tab_switcher,
    },
    // g (general mode): goto mode, a new tab on the list of programs.
    Shortcut {
        key: Keycode::G,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "g      Goto",
        is_available: can_goto,
        handle: handlers::handle_goto,
    },
    // c (general mode) — open the window-controls palette (minimize/maximize/close).
    Shortcut {
        key: Keycode::C,
        key2: None,
        ctrl: false,
        shift: false,
        modes: GENERAL,
        label: "c      Controls",
        is_available: always,
        handle: handlers::handle_controls,
    },
    // Ctrl+1..9 — labels empty (Ctrl+Tab/Ctrl+Shift+Tab already advertise tab nav)
    Shortcut {
        key: Keycode::_1,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_1,
    },
    Shortcut {
        key: Keycode::_2,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_2,
    },
    Shortcut {
        key: Keycode::_3,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_3,
    },
    Shortcut {
        key: Keycode::_4,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_4,
    },
    Shortcut {
        key: Keycode::_5,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_5,
    },
    Shortcut {
        key: Keycode::_6,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_6,
    },
    Shortcut {
        key: Keycode::_7,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_7,
    },
    Shortcut {
        key: Keycode::_8,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_8,
    },
    Shortcut {
        key: Keycode::_9,
        key2: None,
        ctrl: true,
        shift: false,
        modes: TAB_MODES,
        label: "",
        is_available: app_keys,
        handle: handlers::handle_tab_select_9,
    },
    // ---- Ctrl+S / Ctrl+Shift+S / Ctrl+O (config file ops) ---------------
    // Hints only inside providers; dispatch fires anywhere the provider supports it.
    Shortcut {
        key: Keycode::S,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+S Save",
        is_available: supports_config_files_hint,
        handle: handlers::handle_save_provider_config,
    },
    Shortcut {
        key: Keycode::S,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "",
        is_available: supports_config_files,
        handle: handlers::handle_save_provider_config,
    },
    Shortcut {
        key: Keycode::S,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::General],
        label: "Ctrl+Shift+S Save as",
        is_available: supports_config_files_hint,
        handle: handlers::handle_save_as_provider_config,
    },
    Shortcut {
        key: Keycode::S,
        key2: None,
        ctrl: true,
        shift: true,
        modes: &[Coordinate::General],
        label: "",
        is_available: supports_config_files,
        handle: handlers::handle_save_as_provider_config,
    },
    Shortcut {
        key: Keycode::O,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "Ctrl+O Open",
        is_available: supports_config_files_hint,
        handle: handlers::handle_file_browser_open,
    },
    Shortcut {
        key: Keycode::O,
        key2: None,
        ctrl: true,
        shift: false,
        modes: &[Coordinate::General],
        label: "",
        is_available: supports_config_files,
        handle: handlers::handle_file_browser_open,
    },
];

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Time window for the double-Ctrl+C gesture that exits the interactive
/// dashboard (see the dashboard fast-path in `dispatch_key`). A second Ctrl+C
/// within this many milliseconds of the first leaves the dashboard.
const DASHBOARD_CTRL_C_EXIT_MS: u64 = 1000;

/// Dispatch a key event using the SHORTCUTS table.
///
/// Returns `true` if the application should quit (same semantics as `events::dispatch_key`).
pub fn dispatch_key(r: &mut AppRenderer, keycode: Option<Keycode>, keymod: Mod) -> bool {
    let Some(k) = keycode else { return false };
    let ctrl = keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD);
    let shift = keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD);
    let alt = keymod.intersects(Mod::LALTMOD | Mod::RALTMOD);

    // A launcher has its own, much smaller keymap. See `launcher_dispatch`.
    if r.launcher_mode {
        launcher_dispatch(r, k, ctrl, shift, alt);
        return false;
    }

    // Interactive-dashboard fast-path: forward every key to the active
    // provider verbatim — including Escape (vim's normal mode etc.) and
    // Ctrl+C (the SIGINT byte that lets `btop`/`htop`/etc. terminate). The
    // dashboard auto-leaves when the program emits ESC[?1049l. The image
    // variant ignores keystrokes entirely, so we gate on
    // `active_dashboard_is_interactive`; image dashboards still exit on Esc
    // via the SHORTCUTS table further down.
    if r.coordinate == Coordinate::Dashboard && handlers::active_dashboard_is_interactive(r) {
        // Ctrl+Shift+V pastes the clipboard into the dashboard program. The
        // app reads the system clipboard here (the provider has no windowing
        // access) and hands the text to `dashboard_paste`, which brackets it
        // when the program has bracketed-paste mode enabled. Plain Ctrl+V
        // keeps falling through to `dashboard_key` as the literal 0x16 byte.
        if ctrl && shift && k == Keycode::V && r.canvas.is_none() {
            if let Some(text) = handlers::sdl_get_clipboard()
                && let Some(p) = crate::provider::get_active_provider(r)
            {
                p.dashboard_paste(&text);
                r.needs_redraw = true;
            }
            return false;
        }
        // Double Ctrl+C leaves the interactive dashboard. The first press is
        // still forwarded to the program below (the 0x03 SIGINT byte, so a
        // lone Ctrl+C interrupts whatever is running); a second press within
        // DASHBOARD_CTRL_C_EXIT_MS exits instead. Without this the dashboard
        // has no exit key — every keystroke goes to the program, and a shell
        // that never emits the alt-screen-leave sequence traps the user.
        if ctrl && !shift && !alt && k == Keycode::C {
            let now = handlers::sdl_ticks();
            let prev = r.dashboard_last_ctrl_c;
            if prev != 0 && now.saturating_sub(prev) <= DASHBOARD_CTRL_C_EXIT_MS {
                handlers::handle_dashboard_leave(r); // resets dashboard_last_ctrl_c
                return false;
            }
            r.dashboard_last_ctrl_c = now;
            // Fall through: forward this first Ctrl+C to the program as 0x03.
        } else {
            // The two presses must be *consecutive*. Without this, any two Ctrl+C
            // within the window exit however many keystrokes fall between them,
            // which makes Ctrl+C unusable as a copy key: copy a card, move, copy
            // another, and the board vanishes. The escape hatch is untouched —
            // two presses in a row still leave — so a provider never has to ask
            // for a safety mechanism to be switched off.
            r.dashboard_last_ctrl_c = 0;
        }
        // Undo/redo belong to the app: the timeline lives there, and a provider
        // cannot reach it. Only for providers that ask, because the terminal
        // needs Ctrl+Z to reach the running program as SIGTSTP.
        if ctrl
            && !alt
            && crate::provider::get_active_provider_ref(r)
                .map(|p| p.dashboard_uses_app_undo())
                .unwrap_or(false)
        {
            if k == Keycode::Z && !shift {
                handlers::handle_undo(r);
                return false;
            }
            if k == Keycode::Y || (k == Keycode::Z && shift) {
                handlers::handle_redo(r);
                return false;
            }
        }
        // Tab keys no terminal program can tell apart from something else
        // (Ctrl+Tab arrives as Tab, Ctrl+digit as the digit) and the Ctrl+Shift
        // chords, which belong to the app here as Ctrl+Shift+V does above.
        if is_reserved_dashboard_tab_key(k, ctrl, shift, alt) {
            dispatch_table(r, k, ctrl, shift);
            return false;
        }
        // A canvas gets every other key as it goes down, and later as it comes up
        // (`canvas_key_up`), for a game that moves while a key is held.
        let repeat = r.key_repeat;
        if let Some(run) = r.canvas.as_mut() {
            if let Some(keysym) = sdl_keycode_to_dashboard_keysym(k) {
                run.key_down(keysym, (ctrl, shift, alt), repeat);
            }
            return false;
        }
        let mut consumed = false;
        if let Some(keysym) = sdl_keycode_to_dashboard_keysym(k) {
            let key = sicompass_sdk::DashboardKey {
                keysym,
                ctrl,
                shift,
                alt,
            };
            if let Some(p) = crate::provider::get_active_provider(r) {
                consumed = p.dashboard_key(key);
                if consumed {
                    // Restart the blink, the way every insert-mode handler does.
                    // A free-running caret can be in its dark half when the key
                    // lands, so the bar appears late or not at all and the whole
                    // dashboard feels like it is lagging behind the keyboard.
                    r.caret.reset(handlers::sdl_ticks());
                    r.needs_redraw = true;
                }
            }
        }
        // Ctrl+T, `t` and `:` go to the program first: vim and readline use
        // Ctrl+T, `:` is vim's own command line, and the terminal consumes every
        // key. Only a dashboard that declines them (the board) hands them back.
        // Any of the three is text while the dashboard shows a caret, even though
        // the provider takes text through `dashboard_text` and so declines the
        // key itself -- that is what keeps a colon typed into a card a colon.
        //
        // `:` is matched by shape rather than by one keycode, because SDL reports
        // it as `Colon` on some layouts and shifted `Semicolon` on others, and
        // `dispatch_table` compares `shift` exactly. A bare `;` matches no row and
        // so dispatches nothing.
        let is_colon = !ctrl
            && !alt
            && ((k == Keycode::Colon && !shift) || (k == Keycode::Semicolon && shift));
        let hand_back = (k == Keycode::T && !shift && !alt && (ctrl || !r.dashboard_has_caret))
            || (is_colon && !r.dashboard_has_caret);
        if !consumed && hand_back {
            dispatch_table(r, k, ctrl, shift);
        }
        return false;
    }

    // During the file-browser-open dialog restrict General/General
    // to navigation + selection only (same semantics as the original pre-filter).
    if r.pending_file_browser_open {
        match r.coordinate.base() {
            Coordinate::General => {
                const ALLOWED: &[Keycode] = &[
                    Keycode::Up,
                    Keycode::K,
                    Keycode::Down,
                    Keycode::J,
                    Keycode::Right,
                    Keycode::L,
                    Keycode::Left,
                    Keycode::H,
                    Keycode::PageUp,
                    Keycode::PageDown,
                    Keycode::Home,
                    Keycode::End,
                    Keycode::Return,
                    Keycode::KpEnter,
                    Keycode::Escape,
                    Keycode::Backspace,
                    Keycode::Tab,
                    Keycode::F,
                ];
                if !ALLOWED.contains(&k) {
                    return false;
                }
                // Ctrl+F and the list's ends (Ctrl+Home, Ctrl+End) allowed;
                // other ctrl combos blocked.
                if ctrl && !matches!(k, Keycode::F | Keycode::Home | Keycode::End) {
                    return false;
                }
            }
            Coordinate::SimpleSearch | Coordinate::ExtendedSearch
                if ctrl && matches!(k, Keycode::X | Keycode::V | Keycode::Z) =>
            {
                return false;
            }
            _ => {}
        }
    }

    dispatch_table(r, k, ctrl, shift);
    false
}

/// The keymap of launcher mode (`AppRenderer::launcher_mode`).
///
/// A launcher lives in simple search: typed text filters, Enter does what the
/// row is for (`handlers::handle_enter_launcher`), and Escape asks the embedder
/// to dismiss the window. Moving through the list, stepping out with Left and
/// editing the query go through the ordinary table. Everything else is left
/// out on purpose: tabs, the `:` palette, Ctrl+F, undo, insert mode. None of
/// them means anything in a list of things to launch, and each would strand the
/// user in a mode the launcher never explains.
fn launcher_dispatch(r: &mut AppRenderer, k: Keycode, ctrl: bool, shift: bool, alt: bool) {
    if alt {
        return;
    }
    match k {
        Keycode::Escape if !ctrl && !shift => r.dismiss_requested = true,
        Keycode::Return | Keycode::KpEnter if !ctrl && !shift => {
            handlers::handle_enter_launcher(r);
        }
        _ if launcher_key_allowed(k, ctrl) => {
            dispatch_table(r, k, ctrl, shift);
        }
        _ => {}
    }
}

/// The keys launcher mode hands to the ordinary table (see `launcher_dispatch`).
fn launcher_key_allowed(k: Keycode, ctrl: bool) -> bool {
    use Keycode::*;
    if ctrl {
        // Whereami, the ends of the list, and the query's clipboard and word
        // editing.
        matches!(
            k,
            W | Home | End | A | C | V | X | Backspace | Delete | Left | Right
        )
    } else {
        matches!(
            k,
            Up | Down | PageUp | PageDown | Home | End | Left | Right | Backspace | Delete
        )
    }
}

/// Run the first `SHORTCUTS` row matching the key, modifiers and current mode.
/// Returns whether one ran.
pub(crate) fn dispatch_table(r: &mut AppRenderer, k: Keycode, ctrl: bool, shift: bool) -> bool {
    for s in SHORTCUTS {
        if s.ctrl != ctrl || s.shift != shift {
            continue;
        }
        if s.key != k && s.key2 != Some(k) {
            continue;
        }
        // `base()`, not the raw coordinate: the colon-command family are
        // relabelled views of General and Command, so every row of this table
        // keeps working in them without needing an entry of its own. A new mode
        // *name* must never be able to change a keymap.
        if !s.modes.contains(&r.coordinate.base()) {
            continue;
        }
        if !(s.is_available)(r) {
            continue;
        }
        // A move, a mode change: what was typed is no longer news.
        r.typed_speech = None;
        (s.handle)(r);
        return true;
    }
    false
}

/// Tab keys the app keeps inside an interactive dashboard instead of forwarding:
/// Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+Shift+T and Ctrl+1..9.
fn is_reserved_dashboard_tab_key(k: Keycode, ctrl: bool, shift: bool, alt: bool) -> bool {
    if !ctrl || alt {
        return false;
    }
    match k {
        Keycode::Tab => true,
        Keycode::T => shift,
        Keycode::_1
        | Keycode::_2
        | Keycode::_3
        | Keycode::_4
        | Keycode::_5
        | Keycode::_6
        | Keycode::_7
        | Keycode::_8
        | Keycode::_9 => !shift,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Hints
// ---------------------------------------------------------------------------

/// Derive a Fluent message ID from a SHORTCUTS `label` literal. Collapses
/// every run of non-alphanumeric characters into a single `-`, lowercases,
/// and prefixes with `hint-`. So `"Esc    Back"` → `"hint-esc-back"` and
/// `"Ctrl+Shift+I Insert before"` →
/// `"hint-ctrl-shift-i-insert-before"`. Keeps the derivation in-code so
/// every entry's key is computable from its label — no parallel field on
/// the Shortcut struct to keep in sync.
pub(crate) fn label_fluent_key(label: &str) -> String {
    let mut key = String::with_capacity(label.len() + 5);
    key.push_str("hint-");
    let mut prev_dash = true; // suppress the leading boundary
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            for lc in c.to_lowercase() {
                key.push(lc);
            }
            prev_dash = false;
        } else if !prev_dash {
            key.push('-');
            prev_dash = true;
        }
    }
    if key.ends_with('-') {
        key.pop();
    }
    key
}

/// Line `n` (from 1) of the application's beginner's manual, in the language in
/// use. An embedder's own manual is read through [`crate::app_state::ManualText`].
pub fn manual_line(n: usize) -> String {
    crate::app_state::ManualText::default().line(n)
}

/// Register this crate's translation bundles (keyboard hints). Idempotent.
pub fn register_translations() {
    use std::sync::OnceLock;
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let _ =
            sicompass_sdk::localize::register_bundle("en-US", include_str!("../locales/en-US.ftl"));
        let _ =
            sicompass_sdk::localize::register_bundle("nl-BE", include_str!("../locales/nl-BE.ftl"));
        let _ =
            sicompass_sdk::localize::register_bundle("fr-BE", include_str!("../locales/fr-BE.ftl"));
        let _ =
            sicompass_sdk::localize::register_bundle("de-BE", include_str!("../locales/de-BE.ftl"));
    });
}

/// Return formatted hint strings for all shortcuts whose label is non-empty
/// and whose `is_available` predicate passes in the current state.
///
/// Used by `get_meta` to populate the M-key hint screen. Each entry's label
/// is treated as a Fluent message ID (via [`label_fluent_key`]); if no
/// translation is registered the raw English literal is used as the
/// fallback. So mixing translated and untranslated entries is safe — the
/// untranslated ones just stay English.
pub fn hints_for(r: &AppRenderer) -> Vec<String> {
    register_translations();

    // When showing meta mode, hints are derived from the coordinate we
    // came from (previous_coordinate), not from Coordinate::Meta itself.
    let coord = if r.coordinate == Coordinate::Meta {
        r.previous_coordinate
    } else {
        r.coordinate
    }
    // After the pick, not before: `previous_coordinate` can itself hold one of
    // the colon-command relabellings.
    .base();

    // Collect entries: skip dispatch-only (empty label) and deduplicate by label.
    let mut seen_labels = std::collections::HashSet::new();
    let trash = in_trash(r);
    SHORTCUTS
        .iter()
        .filter(|s| {
            !s.label.is_empty()
                && s.modes.contains(&coord)
                && !(trash && refused_in_trash(s, coord))
                && (s.is_available)(r)
                && seen_labels.insert(s.label)
        })
        .map(|s| {
            let key = label_fluent_key(s.label);
            let translated = sicompass_sdk::localize::t(&key);
            if translated == key {
                s.label.to_string()
            } else {
                translated
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// SDL → DashboardKeysym mapping (interactive dashboard input)
// ---------------------------------------------------------------------------

/// Translate an SDL keycode into the SDK-side keysym a provider sees in
/// interactive-dashboard mode. Returns `None` for keys we don't want to
/// surface (modifier keys, lock keys, …).
/// A key let go while a canvas shows.
pub fn canvas_key_up(r: &mut AppRenderer, keycode: Option<Keycode>) {
    if r.coordinate != Coordinate::Dashboard {
        return;
    }
    if let (Some(run), Some(keysym)) = (
        r.canvas.as_mut(),
        keycode.and_then(sdl_keycode_to_dashboard_keysym),
    ) {
        run.key_up(keysym);
    }
}

fn sdl_keycode_to_dashboard_keysym(k: Keycode) -> Option<sicompass_sdk::DashboardKeysym> {
    use sicompass_sdk::DashboardKeysym as K;
    let s = match k {
        Keycode::Return | Keycode::KpEnter => K::Enter,
        Keycode::Backspace => K::Backspace,
        Keycode::Tab => K::Tab,
        Keycode::Escape => K::Escape,
        Keycode::Up => K::Up,
        Keycode::Down => K::Down,
        Keycode::Left => K::Left,
        Keycode::Right => K::Right,
        Keycode::Home => K::Home,
        Keycode::End => K::End,
        Keycode::PageUp => K::PageUp,
        Keycode::PageDown => K::PageDown,
        Keycode::Insert => K::Insert,
        Keycode::Delete => K::Delete,
        Keycode::F1 => K::F(1),
        Keycode::F2 => K::F(2),
        Keycode::F3 => K::F(3),
        Keycode::F4 => K::F(4),
        Keycode::F5 => K::F(5),
        Keycode::F6 => K::F(6),
        Keycode::F7 => K::F(7),
        Keycode::F8 => K::F(8),
        Keycode::F9 => K::F(9),
        Keycode::F10 => K::F(10),
        Keycode::F11 => K::F(11),
        Keycode::F12 => K::F(12),
        Keycode::A => K::Char('a'),
        Keycode::B => K::Char('b'),
        Keycode::C => K::Char('c'),
        Keycode::D => K::Char('d'),
        Keycode::E => K::Char('e'),
        Keycode::F => K::Char('f'),
        Keycode::G => K::Char('g'),
        Keycode::H => K::Char('h'),
        Keycode::I => K::Char('i'),
        Keycode::J => K::Char('j'),
        Keycode::K => K::Char('k'),
        Keycode::L => K::Char('l'),
        Keycode::M => K::Char('m'),
        Keycode::N => K::Char('n'),
        Keycode::O => K::Char('o'),
        Keycode::P => K::Char('p'),
        Keycode::Q => K::Char('q'),
        Keycode::R => K::Char('r'),
        Keycode::S => K::Char('s'),
        Keycode::T => K::Char('t'),
        Keycode::U => K::Char('u'),
        Keycode::V => K::Char('v'),
        Keycode::W => K::Char('w'),
        Keycode::X => K::Char('x'),
        Keycode::Y => K::Char('y'),
        Keycode::Z => K::Char('z'),
        Keycode::_0 => K::Char('0'),
        Keycode::_1 => K::Char('1'),
        Keycode::_2 => K::Char('2'),
        Keycode::_3 => K::Char('3'),
        Keycode::_4 => K::Char('4'),
        Keycode::_5 => K::Char('5'),
        Keycode::_6 => K::Char('6'),
        Keycode::_7 => K::Char('7'),
        Keycode::_8 => K::Char('8'),
        Keycode::_9 => K::Char('9'),
        Keycode::Space => K::Char(' '),
        _ => return Some(K::Unknown),
    };
    Some(s)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::AppRenderer;

    fn no_mod() -> Mod {
        Mod::empty()
    }
    fn ctrl() -> Mod {
        Mod::LCTRLMOD
    }
    fn shift() -> Mod {
        Mod::LSHIFTMOD
    }

    // --- The colon-command family dispatches as its base mode ---
    //
    // The regression these guard against is *silence*: a relabelled mode that
    // stops matching a `modes: &[...]` row makes that key do nothing at all, and
    // only inside a terminal shell or a claude session. Nothing else in the
    // build catches it.

    /// The labels of every SHORTCUTS row that passes the *mode* filter for
    /// `coord` — the one thing `Coordinate::base()` affects. Deliberately
    /// ignores `is_available`, which is a separate and deliberate axis.
    fn rows_matching_mode(coord: Coordinate) -> Vec<&'static str> {
        SHORTCUTS
            .iter()
            .filter(|s| s.modes.contains(&coord.base()))
            .map(|s| {
                if s.label.is_empty() {
                    "<dispatch-only>"
                } else {
                    s.label
                }
            })
            .collect()
    }

    #[test]
    fn the_session_views_match_exactly_the_same_rows_as_general() {
        let general = rows_matching_mode(Coordinate::General);
        assert!(!general.is_empty(), "sanity: General matches some rows");
        assert_eq!(rows_matching_mode(Coordinate::SessionFirstCommand), general);
    }

    #[test]
    fn the_second_layer_matches_exactly_the_same_rows_as_the_command_palette() {
        let command = rows_matching_mode(Coordinate::Command);
        assert!(!command.is_empty(), "sanity: Command matches some rows");
        assert_eq!(rows_matching_mode(Coordinate::SecondCommand), command);
    }

    #[test]
    fn hints_are_byte_identical_in_general_and_the_session_views() {
        // Stronger than the row test above: this also runs every
        // `is_available` predicate. None of them may read the mode *name*.
        register_translations();
        let mut r = AppRenderer::new();
        r.current_id.push(0);
        r.current_id.push(0);

        r.coordinate = Coordinate::General;
        let want = hints_for(&r);
        assert!(!want.is_empty(), "sanity: General produces hints");

        r.coordinate = Coordinate::SessionFirstCommand;
        assert_eq!(
            hints_for(&r),
            want,
            "first command mode hints diverged from General"
        );
    }

    /// S used to be switched off for an editor, a leftover of the vim-style
    /// modes that M was already freed from. Nothing else takes plain S there.
    #[test]
    fn s_enters_scroll_mode_in_an_editor() {
        use sicompass_sdk::ffon::FfonElement;
        use sicompass_sdk::provider::Provider;
        struct Editor;
        impl Provider for Editor {
            fn name(&self) -> &str {
                "texteditor"
            }
            fn fetch(&mut self) -> Vec<FfonElement> {
                Vec::new()
            }
            fn has_editor_semantics(&self) -> bool {
                true
            }
        }
        let mut root = FfonElement::new_obj("text editor");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("<input>line one</input>"));
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.providers.push(Box::new(Editor));
        r.current_id = sicompass_sdk::ffon::IdArray::new();
        r.current_id.push(0);
        r.current_id.push(0);
        r.coordinate = Coordinate::General;
        dispatch_key(&mut r, Some(Keycode::S), no_mod());
        assert_eq!(r.coordinate, Coordinate::Scroll);
    }

    /// Enter does nothing on an editor's line, but still picks a radio choice
    /// in it: the word processor's page size and fonts are radio groups.
    #[test]
    fn enter_in_an_editor_picks_a_radio_choice_and_leaves_a_line() {
        use sicompass_sdk::ffon::FfonElement;
        use sicompass_sdk::provider::Provider;
        use std::sync::{Arc, Mutex};
        struct Editor(Arc<Mutex<Vec<(String, String)>>>);
        impl Provider for Editor {
            fn name(&self) -> &str {
                "wordprocessor"
            }
            fn fetch(&mut self) -> Vec<FfonElement> {
                Vec::new()
            }
            fn has_editor_semantics(&self) -> bool {
                true
            }
            fn on_radio_change(&mut self, group: &str, value: &str) {
                self.0
                    .lock()
                    .unwrap()
                    .push((group.to_owned(), value.to_owned()));
            }
        }
        let picked = Arc::new(Mutex::new(Vec::new()));
        let mut group = FfonElement::new_obj("<radio>page size");
        group.as_obj_mut().unwrap().push(FfonElement::new_str(
            sicompass_sdk::tags::format_checked("A4"),
        ));
        group.as_obj_mut().unwrap().push(FfonElement::new_str("A5"));
        let mut root = FfonElement::new_obj("word processor");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("<input>line one</input>"));
        root.as_obj_mut().unwrap().push(group);
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.providers.push(Box::new(Editor(picked.clone())));
        r.coordinate = Coordinate::General;

        r.current_id = sicompass_sdk::ffon::IdArray::new();
        r.current_id.push(0);
        r.current_id.push(0);
        let before = r.ffon.clone();
        dispatch_key(&mut r, Some(Keycode::Return), no_mod());
        assert_eq!(r.ffon, before, "Enter on a line does nothing");

        r.current_id.set_last(1);
        r.current_id.push(1);
        dispatch_key(&mut r, Some(Keycode::Return), no_mod());
        assert_eq!(
            picked.lock().unwrap().as_slice(),
            [("page size".to_owned(), "A5".to_owned())]
        );
    }

    #[test]
    fn every_mode_can_dispatch_something() {
        // A variant added without a `modes:` entry anywhere would be a mode the
        // user can reach and then be stuck in with a dead keyboard.
        for c in Coordinate::ALL {
            assert!(
                !rows_matching_mode(c).is_empty(),
                "{c:?} matches no shortcut row at all"
            );
        }
    }

    // --- key derivation ---

    #[test]
    fn label_fluent_key_basic() {
        assert_eq!(label_fluent_key("Esc    Back"), "hint-esc-back");
        assert_eq!(label_fluent_key("Up     Previous"), "hint-up-previous");
        assert_eq!(label_fluent_key("PgUp   Page up"), "hint-pgup-page-up");
    }

    #[test]
    fn label_fluent_key_chord_modifiers() {
        assert_eq!(
            label_fluent_key("Ctrl+Shift+I Insert before"),
            "hint-ctrl-shift-i-insert-before"
        );
        assert_eq!(
            label_fluent_key("Shift+Up Select up"),
            "hint-shift-up-select-up"
        );
    }

    #[test]
    fn label_fluent_key_punctuation_chord() {
        // Leading colon (": Command") must be collapsed without leaving a
        // stray hyphen at the start of the suffix.
        assert_eq!(label_fluent_key(":      Command"), "hint-command");
    }

    #[test]
    fn label_fluent_key_trailing_punct_trimmed() {
        // Trailing dashes must be trimmed so we never emit a key ending in `-`.
        assert_eq!(label_fluent_key("F5     "), "hint-f5");
    }

    /// Sanity: every SHORTCUTS label with a non-empty string must have a
    /// corresponding entry in the en-US bundle. Catches typos where a label
    /// in the table doesn't match any FTL key (would silently fall back to
    /// the literal English text — fine but hides typos).
    #[test]
    fn every_label_has_en_us_ftl_entry() {
        register_translations();
        sicompass_sdk::localize::set_locale("en-US");
        let mut missing: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for s in SHORTCUTS {
            if s.label.is_empty() {
                continue;
            }
            if !seen.insert(s.label) {
                continue;
            }
            let key = label_fluent_key(s.label);
            let resolved = sicompass_sdk::localize::t(&key);
            if resolved == key {
                missing.push(format!("{:?} -> {:?}", s.label, key));
            }
        }
        assert!(
            missing.is_empty(),
            "Missing FTL entries for {} hint labels:\n{}",
            missing.len(),
            missing.join("\n")
        );
    }

    // --- dispatch correctness ---

    #[test]
    fn f_in_general_switches_to_simple_search() {
        let mut r = AppRenderer::new();
        dispatch_key(&mut r, Some(Keycode::F), no_mod());
        assert_eq!(r.coordinate, Coordinate::SimpleSearch);
    }

    /// Tab opens the beginner's manual: a list with no parent, a dash row to a line, and
    /// Escape goes back to general mode, where Tab opens it again.
    #[test]
    fn tab_opens_the_manual_and_escape_leaves_it() {
        let mut r = AppRenderer::new();
        for _ in 0..2 {
            dispatch_key(&mut r, Some(Keycode::Tab), no_mod());
            assert_eq!(r.coordinate, Coordinate::Manual);
            assert_eq!(r.total_list.len(), crate::list::MANUAL_LINES);
            assert!(r.total_list.iter().all(|i| i.label.starts_with("- ")));
            assert_eq!(r.list_index, 0);
            dispatch_key(&mut r, Some(Keycode::Down), no_mod());
            assert_eq!(r.list_index, 1, "Down walks the manual");
            dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
            assert_eq!(r.coordinate, Coordinate::General);
        }
    }

    /// In the manual, Ctrl+M shows the keys that work there and Escape comes back to the same
    /// line, and s reads the manual as one page with Escape coming back the same way.
    #[test]
    fn meta_and_scroll_work_inside_the_manual() {
        let mut r = AppRenderer::new();
        dispatch_key(&mut r, Some(Keycode::Tab), no_mod());
        for _ in 0..3 {
            dispatch_key(&mut r, Some(Keycode::Down), no_mod());
        }
        assert_eq!(r.list_index, 3);

        dispatch_key(&mut r, Some(Keycode::M), ctrl());
        assert_eq!(r.coordinate, Coordinate::Meta, "Ctrl+M opens the hints");
        dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
        assert_eq!(r.coordinate, Coordinate::Manual);
        assert_eq!(r.list_index, 3, "back on the same line");
        assert_eq!(r.total_list.len(), crate::list::MANUAL_LINES);

        dispatch_key(&mut r, Some(Keycode::S), no_mod());
        assert_eq!(r.coordinate, Coordinate::Scroll, "s scrolls the manual");
        assert_eq!(r.total_list.len(), crate::list::MANUAL_LINES);
        dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
        assert_eq!(r.coordinate, Coordinate::Manual);
        assert_eq!(r.list_index, 3, "back on the same line");

        // Enter in the scrolled manual reads on in the manual, never goes to an element.
        dispatch_key(&mut r, Some(Keycode::S), no_mod());
        dispatch_key(&mut r, Some(Keycode::Return), no_mod());
        assert_eq!(r.coordinate, Coordinate::Manual);

        // Leaving the manual and scrolling the list underneath is no longer the manual.
        dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
        assert_eq!(r.coordinate, Coordinate::General);
        assert_ne!(r.total_list.len(), crate::list::MANUAL_LINES);
    }

    /// Typing in meta mode filters the hints, like the tab switcher: no f or Ctrl+F
    /// first, an `m` is typed like any letter, Backspace widens the filter again, a word no hint holds shows nothing, and Escape leaves with the filter gone.
    #[test]
    fn typing_in_meta_filters_the_hints() {
        let mut r = AppRenderer::new();
        dispatch_key(&mut r, Some(Keycode::M), ctrl());
        assert_eq!(r.coordinate, Coordinate::Meta);
        let all = r.active_list_len();
        assert!(all > 1, "meta lists the keys: {all}");

        crate::handlers::handle_input(&mut r, "m");
        assert_eq!(
            r.input_buffer, "m",
            "Ctrl+M types nothing, so this is the first"
        );
        dispatch_key(&mut r, Some(Keycode::Backspace), no_mod());
        assert!(r.input_buffer.is_empty());

        dispatch_key(&mut r, Some(Keycode::F), ctrl());
        assert_eq!(r.coordinate, Coordinate::Meta, "no Ctrl+F in meta");

        crate::handlers::handle_input(&mut r, "f");
        assert_eq!(
            r.coordinate,
            Coordinate::Meta,
            "f is typed, it opens no search"
        );
        assert_eq!(r.input_buffer, "f");
        crate::handlers::handle_input(&mut r, "s");
        crate::handlers::handle_input(&mut r, "e");
        crate::handlers::handle_input(&mut r, "a");
        let shown = r.active_list_len();
        assert!((1..all).contains(&shown), "filtered: {shown} of {all}");
        assert!(
            r.current_list_item()
                .unwrap()
                .label
                .to_lowercase()
                .contains("sea"),
            "the best match is first: {}",
            r.current_list_item().unwrap().label
        );

        for _ in 0..3 {
            dispatch_key(&mut r, Some(Keycode::Backspace), no_mod());
        }
        assert_eq!(r.input_buffer, "f");
        assert!(r.active_list_len() > shown, "Backspace widens the filter");

        crate::handlers::handle_input(&mut r, "zqxzqx");
        assert_eq!(r.active_list_len(), 0, "nothing matches");
        assert!(r.current_list_item().is_none());

        dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
        assert_eq!(r.coordinate, Coordinate::General);
        assert!(r.input_buffer.is_empty(), "the filter is gone");

        dispatch_key(&mut r, Some(Keycode::M), ctrl());
        assert_eq!(r.active_list_len(), all, "meta opens unfiltered");
    }

    /// The list keys work in the manual, and the tab keys do not.
    #[test]
    fn the_manual_has_the_list_keys_and_no_tab_keys() {
        let mut r = AppRenderer::new();
        dispatch_key(&mut r, Some(Keycode::Tab), no_mod());
        let last = crate::list::MANUAL_LINES - 1;
        dispatch_key(&mut r, Some(Keycode::End), no_mod());
        assert_eq!(r.list_index, last, "End goes to the last line");
        dispatch_key(&mut r, Some(Keycode::Home), no_mod());
        assert_eq!(r.list_index, 0, "Home goes to the first");
        dispatch_key(&mut r, Some(Keycode::PageDown), no_mod());
        assert!(r.list_index > 0, "PgDn moves down");
        let down = r.list_index;
        dispatch_key(&mut r, Some(Keycode::PageUp), no_mod());
        assert!(r.list_index < down, "PgUp moves back");

        // No tabs from the manual: the keys that make or switch tabs do nothing.
        let tabs = r.tabs.len();
        dispatch_key(&mut r, Some(Keycode::T), ctrl());
        assert_eq!(r.tabs.len(), tabs, "no new tab");
        assert_eq!(r.coordinate, Coordinate::Manual);
        dispatch_key(&mut r, Some(Keycode::T), no_mod());
        assert_eq!(r.coordinate, Coordinate::Manual, "t opens no switcher here");
    }

    /// f and Ctrl+F search the manual's lines, and the manual is where you are after.
    #[test]
    fn the_manual_can_be_searched() {
        for ctrl_f in [false, true] {
            let mut r = AppRenderer::new();
            dispatch_key(&mut r, Some(Keycode::Tab), no_mod());
            dispatch_key(&mut r, Some(Keycode::Down), no_mod());
            dispatch_key(&mut r, Some(Keycode::Down), no_mod());
            if ctrl_f {
                dispatch_key(&mut r, Some(Keycode::F), ctrl());
                assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
            } else {
                dispatch_key(&mut r, Some(Keycode::F), no_mod());
                assert_eq!(r.coordinate, Coordinate::SimpleSearch);
            }
            assert_eq!(r.total_list.len(), crate::list::MANUAL_LINES);
            let query = "Sicompass"; // in every language, so it does not matter which one is set
            if ctrl_f {
                r.input_buffer = query.to_owned();
                r.cursor_position = query.len();
                crate::list::populate_list_current_layer(&mut r, query);
            } else {
                r.search_string = query.to_owned();
                r.cursor_position = query.len();
                crate::list::populate_list_current_layer(&mut r, query);
            }
            let shown = r.active_list_len();
            assert!(
                (1..crate::list::MANUAL_LINES).contains(&shown),
                "filtered: {shown}"
            );
            // A fuzzy match may come first, so look at what is shown, not at the first line.
            assert!(
                r.filtered_list_indices
                    .iter()
                    .any(|&i| r.total_list[i].label.contains("Sicompass")),
                "a line with the word is among the matches"
            );
            // Enter lands on the line in the manual.
            let line = r.current_list_item().unwrap().id.get(0).unwrap();
            dispatch_key(&mut r, Some(Keycode::Return), no_mod());
            assert_eq!(r.coordinate, Coordinate::Manual);
            assert_eq!(r.list_index, line);
            assert_eq!(r.total_list.len(), crate::list::MANUAL_LINES);
            // Escape from a search puts you back on the line you were on.
            r.list_index = 2;
            dispatch_key(
                &mut r,
                Some(Keycode::F),
                if ctrl_f { ctrl() } else { no_mod() },
            );
            dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
            assert_eq!(r.coordinate, Coordinate::Manual);
            assert_eq!(r.list_index, 2);
            dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
            assert_eq!(r.coordinate, Coordinate::General);
        }
    }

    #[test]
    fn ctrl_f_in_general_switches_to_extended_search() {
        let mut r = AppRenderer::new();
        dispatch_key(&mut r, Some(Keycode::F), ctrl());
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
    }

    #[test]
    fn up_key_sets_needs_redraw() {
        let mut r = AppRenderer::new();
        dispatch_key(&mut r, Some(Keycode::Up), no_mod());
        assert!(r.needs_redraw);
    }

    #[test]
    fn k_sets_needs_redraw() {
        let mut r = AppRenderer::new();
        dispatch_key(&mut r, Some(Keycode::K), no_mod());
        assert!(r.needs_redraw);
    }

    #[test]
    fn escape_in_insert_returns_to_general() {
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::Insert;
        dispatch_key(&mut r, Some(Keycode::Escape), no_mod());
        assert_eq!(r.coordinate, Coordinate::General);
    }

    // --- hints ---

    #[test]
    fn hints_for_at_root_contains_search_and_ctrl_f() {
        let r = AppRenderer::new();
        let hints = hints_for(&r);
        assert!(hints.iter().any(|h| h.contains("Search")));
        assert!(hints.iter().any(|h| h.contains("Ctrl+F")));
    }

    #[test]
    fn hints_for_no_duplicates() {
        let r = AppRenderer::new();
        let hints = hints_for(&r);
        let mut seen = std::collections::HashSet::new();
        for h in &hints {
            assert!(seen.insert(h.clone()), "duplicate hint: {h}");
        }
    }

    #[test]
    fn hints_for_in_insert_mode_has_navigation_and_editing() {
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::Insert;
        // Simulate being inside a provider (Insert always happens at depth > 1).
        r.current_id.push(0);
        r.current_id.push(0);
        let hints = hints_for(&r);
        // Insert mode should expose navigation + editing hints.
        assert!(
            hints.iter().any(|h| h.contains("Ctrl+F")),
            "Ctrl+F missing, got: {hints:?}"
        );
        assert!(
            hints.iter().any(|h| h.contains("Up")),
            "Up missing, got: {hints:?}"
        );
        assert!(
            hints.iter().any(|h| h.contains("Esc")),
            "Esc missing, got: {hints:?}"
        );
    }
}

//! `AppState` — owns the SDL3 window, the entire Vulkan context, and the
//! application-level renderer state (`AppRenderer`).
//!
//! Equivalent to `SiCompassApplication` + `AppRenderer` in the C code.

use crate::render;
use crate::view;
use sicompass_sdk::ffon::{FfonElement, IdArray};
use sicompass_sdk::provider::Provider;
use sicompass_sdk::timeline::TimelineEntry;
use std::fmt;
use std::time::Instant;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

pub const MAX_FRAMES_IN_FLIGHT: usize = 2;
pub const WINDOW_TITLE: &str = "sicompass";

/// The title the window opens with. The main loop replaces it with "sicompass -
/// <program>" (`view::window_title`).
///
/// A debug build keeps its config, state, data and cache in a separate tree
/// from an installed release build (see `sicompass_sdk::platform::app_dir_name`),
/// so the two are meant to run side by side. Two identically-titled entries in
/// the taskbar is what makes that confusing in practice, and the title is the
/// only identity worth splitting: the Wayland `app_id` stays `sicompass` because
/// the compositor resolves it to `sicompass.desktop` for the icon, and the
/// Vulkan `pApplicationName` stays put because drivers key app profiles off it.
pub fn window_title() -> &'static str {
    if cfg!(debug_assertions) {
        "sicompass (dev)"
    } else {
        WINDOW_TITLE
    }
}
pub const WINDOW_WIDTH: u32 = 800;
pub const WINDOW_HEIGHT: u32 = 600;

// ---------------------------------------------------------------------------
// AppConfig
// ---------------------------------------------------------------------------

/// Everything `build_app` used to hardcode.
///
/// [`Default`] reproduces the application exactly, and that is the contract
/// this type exists to make checkable: a reviewer reads one `impl Default`
/// rather than diffing `render::build_app`. A field added here must default to
/// whatever the line it replaced did.
///
/// It is an explicit argument rather than an ambient mode (compare
/// [`crate::session_mode`], which is a process-wide fact read out of the air):
/// two embedders can want different windows in the same process image, and
/// threading a struct says so.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Window title bar text.
    pub title: String,
    /// SDL app metadata name and identifier. The identifier becomes the
    /// Wayland `app_id`, which the compositor resolves to `<app_id>.desktop`
    /// to find an icon.
    pub app_name: String,
    pub app_id: String,
    /// Vulkan `pApplicationName`. Separate from `title` because drivers key
    /// their app profiles off it.
    pub vulkan_app_name: String,
    pub width: u32,
    pub height: u32,
    /// Draw our own min/max/close controls and install the drag/resize hit
    /// test. A greeter has no titlebar and nothing to minimise to.
    pub custom_titlebar: bool,
    /// Start maximised. The application passes what it remembered; an embedder
    /// with no settings file passes `false`.
    pub maximized: bool,
    pub fullscreen: bool,
    /// Set the embedded window icon.
    pub window_icon: bool,
    /// Interface scale, before the display's own content scale is applied.
    pub font_scale: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            title: window_title().to_owned(),
            app_name: crate::icon::APP_NAME.to_owned(),
            app_id: crate::icon::APP_ID.to_owned(),
            vulkan_app_name: WINDOW_TITLE.to_owned(),
            width: WINDOW_WIDTH,
            height: WINDOW_HEIGHT,
            custom_titlebar: true,
            maximized: false,
            fullscreen: false,
            window_icon: true,
            font_scale: crate::registry::DEFAULT_FONT_SCALE,
        }
    }
}

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum SiError {
    Sdl(String),
    Vulkan(ash::vk::Result),
    VulkanLoad(ash::LoadingError),
    Other(String),
}

impl fmt::Display for SiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SiError::Sdl(s) => write!(f, "SDL: {s}"),
            SiError::Vulkan(r) => write!(f, "Vulkan: {r}"),
            SiError::VulkanLoad(e) => write!(f, "Vulkan load: {e}"),
            SiError::Other(s) => write!(f, "{s}"),
        }
    }
}

impl From<ash::vk::Result> for SiError {
    fn from(r: ash::vk::Result) -> Self {
        SiError::Vulkan(r)
    }
}

impl From<ash::LoadingError> for SiError {
    fn from(e: ash::LoadingError) -> Self {
        SiError::VulkanLoad(e)
    }
}

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

/// Where the beginner's manual (Tab, [`Coordinate::Manual`]) takes its lines: the
/// Fluent keys `<prefix>-01` to `<prefix>-<lines>`, read in that order. The
/// default is the application's own manual, `manual-01` to `manual-34` in this
/// crate's locale files. An embedder with its own manual registers its keys in
/// every language it offers and sets [`AppRenderer::manual`]. The rules the
/// lines are written to are in `docs/manual-guidelines.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManualText {
    pub prefix: &'static str,
    pub lines: usize,
}

impl Default for ManualText {
    fn default() -> Self {
        Self {
            prefix: crate::list::MANUAL_PREFIX,
            lines: crate::list::MANUAL_LINES,
        }
    }
}

impl ManualText {
    /// Line `n` (from 1), in the language in use. Empty when the key is missing.
    pub fn line(&self, n: usize) -> String {
        crate::shortcuts::register_translations();
        let key = format!("{}-{n:02}", self.prefix);
        let line = sicompass_sdk::localize::t(&key);
        if line == key { String::new() } else { line }
    }
}

/// The setting of the text editor's section that says how its lines are numbered. The
/// app hands its value to [`LineNumbers::from_setting`].
pub const LINE_NUMBERS_SETTING: &str = "textEditorLineNumbers";

/// The provider [`LINE_NUMBERS_SETTING`] belongs to. Its lines are the only ones
/// numbered: another editor's rows (the spreadsheet's cells) are lines of a file
/// too, and a number in front of each is noise there.
pub const LINE_NUMBERS_PROVIDER: &str = "texteditor";

/// What the list prefix of a line of a file says about where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineNumbers {
    #[default]
    None,
    /// Its line in the file.
    Absolute,
    /// How many rows it is from the cursor. The cursor's own row says its line in the
    /// file, or nothing would.
    Relative,
}

impl LineNumbers {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "absolute" => Self::Absolute,
            "relative" => Self::Relative,
            _ => Self::None,
        }
    }
}

/// Theme selection. Mirrors C `colorScheme` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaletteTheme {
    #[default]
    Dark,
    Light,
}

/// RGBA color values for all rendered elements (packed as 0xRRGGBBAA).
///
/// Mirrors C `ColorPalette` struct.
#[derive(Debug, Clone, Copy)]
pub struct ColorPalette {
    pub background: u32,
    pub text: u32,
    pub header_sep: u32,
    pub selected: u32,
    pub ext_search: u32,
    pub scroll_search: u32,
    /// The one blue of what can be used: a link's text, a button's pill, the border
    /// round the field being edited, and the target element mode is on.
    pub link: u32,
    pub error: u32,
}

pub const PALETTE_DARK: ColorPalette = ColorPalette {
    background: 0x000000FF,
    text: 0xFFFFFFFF,
    header_sep: 0x7C7C7CFF,
    selected: 0x75936EFF,
    ext_search: 0xACACACFF,
    scroll_search: 0x264F78FF,
    // Links and buttons have it from `style::DEFAULT_CSS`, here and in the light
    // palette, and element mode compares a button's with it.
    link: 0x6CB8FFFF,
    error: 0xFF0000FF,
};

pub const PALETTE_LIGHT: ColorPalette = ColorPalette {
    background: 0xFFFFFFFF,
    text: 0x000000FF,
    header_sep: 0xE0E0E0FF,
    selected: 0xC0ECB8FF,
    ext_search: 0x333333FF,
    scroll_search: 0xA8C7FAFF,
    link: 0x005CAFFF,
    error: 0xFF0000FF,
};

// ---------------------------------------------------------------------------

/// Navigation / edit mode. Vim-style modes (general/insert/normal/visual)
/// apply to every provider; general vs editor behavior is decided by
/// `Provider::has_editor_semantics()`, not by the variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Coordinate {
    #[default]
    General,
    Insert,
    /// Moving between the images, links and buttons in one row (`in_element.rs`).
    InElement,
    Normal,
    Visual,
    SimpleSearch,
    ExtendedSearch,
    Command,
    Scroll,
    ScrollSearch,
    InputSearch,
    Dashboard,
    Meta,
    TimelineView,
    /// The beginner's manual (Tab): a list with no parent, read from the top with Down.
    /// Escape goes back to the mode it was opened from.
    Manual,
    /// Modal yes/no list before a tab closes, since a closed tab cannot be
    /// undone. Ctrl+Shift+T always shows it, Delete / Ctrl+D in the tab switcher
    /// only for a busy tab (e.g. a terminal running a foreground command). The list
    /// holds two `<button>` options; Enter activates the highlighted one.
    ConfirmCloseTab,
    /// MRU tab switcher overlay (VS Code style). Lists open tabs in
    /// most-recently-used order with `-b` button prefixes. Entered by the `t`
    /// key (sticky: Enter confirms, Escape cancels) or by held Ctrl+Tab /
    /// Ctrl+Shift+Tab (releasing Ctrl commits, see `tab_switcher_held`).
    TabSwitcher,
    /// The last cuts and copies (Ctrl+Shift+V), narrowed down by typing. Enter
    /// pastes one ([`crate::buffers`]).
    Paste,
    /// `g`: a new tab on the list of programs, searched and walked to where it should
    /// be. Enter goes there, Escape closes the tab again. Behaves like
    /// [`Coordinate::SimpleSearch`], see [`Coordinate::base`], but for those two keys
    /// (`handlers::handle_enter_goto`, `handlers::leave_goto`).
    Goto,
    /// Trash mode: the list is what is in the system trash. Behaves like
    /// [`Coordinate::General`], see [`Coordinate::base`]. Set only by
    /// `handlers::rest_coordinate` ([`crate::trash`]).
    Trash,
    /// A question with `no` and `yes`, before something that cannot be undone
    /// ([`crate::trash::Confirm`]). Behaves like [`Coordinate::ConfirmCloseTab`].
    Confirm,
    /// What every mode is for (Ctrl+Shift+M), a line to a mode, with the cursor on the one
    /// it was opened from. A list like the beginner's manual: behaves like
    /// [`Coordinate::Manual`], see [`Coordinate::base`].
    ModesManual,
    /// `v`: the current list with a checkbox on every row, and one action for all the
    /// checked ones ([`crate::visual`]). Not [`Coordinate::Visual`], which is a text
    /// field's mode of the same name.
    VisualList,
    // ---- The colon-command family ----------------------------------------
    //
    // Two relabelled views of two base modes. They exist so each colon layer
    // can name itself: the header line and the Ctrl+W announcement both read
    // `mode_display_label`, and before these variants a shell called itself
    // "general mode". Behaviour is unchanged from the base mode in every case,
    // see [`Coordinate::base`], which is what key dispatch and every mode gate
    // read. One ordinal per `:`: general mode, first command mode, second
    // command mode.
    /// A view reached by pressing `:`: the terminal's shell, claude's list of
    /// past sessions and a session opened from it, and the git client's opened
    /// repository. Behaves exactly like [`Coordinate::General`]. Set only by
    /// `handlers::rest_coordinate`, never assigned literally.
    ///
    /// What a second `:` opens differs: the terminal's and claude's is the line
    /// they write ([`Coordinate::SecondCommand`] with
    /// [`CommandPhase::Compose`]), the git client's its command palette
    /// ([`Coordinate::SecondCommand`] too).
    SessionFirstCommand,
    /// The second colon layer, over a view of [`Coordinate::SessionFirstCommand`]:
    /// the git client's palette, or the line written for a prompt
    /// ([`CommandPhase::Compose`]). Behaves exactly like [`Coordinate::Command`].
    SecondCommand,
}

impl Coordinate {
    /// True in list-navigation mode, whatever that mode calls itself — General
    /// and the two session-view relabellings of it. Every gate that means "the
    /// user is browsing a list, not editing text" wants this, not a bare
    /// `== Coordinate::General`.
    pub fn is_general(self) -> bool {
        self.base() == Coordinate::General
    }

    /// The mode whose *behaviour* this coordinate has.
    ///
    /// The colon-command family are relabelled views of two base modes, so key
    /// dispatch (`shortcuts::dispatch_key`), the hint screen (`hints_for`), the
    /// list builder and every mode gate read `base()`. That is what guarantees
    /// a new label can never change a keymap: the `SHORTCUTS` table still names
    /// only the base modes and needs no entry for the relabellings.
    pub fn base(self) -> Coordinate {
        match self {
            Coordinate::SessionFirstCommand => Coordinate::General,
            Coordinate::SecondCommand => Coordinate::Command,
            Coordinate::Goto => Coordinate::SimpleSearch,
            Coordinate::Trash => Coordinate::General,
            Coordinate::Confirm => Coordinate::ConfirmCloseTab,
            Coordinate::ModesManual => Coordinate::Manual,
            other => other,
        }
    }

    /// True in a view reached by `:` (a session, its list, an opened
    /// repository), which only Escape leaves.
    pub fn is_session_view(self) -> bool {
        self == Coordinate::SessionFirstCommand
    }

    /// Every variant. Exists so the locale-coverage test can assert that each
    /// mode resolves in all four bundles without a hand-maintained list that
    /// silently misses a new variant.
    pub const ALL: [Coordinate; 25] = [
        Coordinate::General,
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
        Coordinate::Goto,
        Coordinate::Trash,
        Coordinate::Confirm,
        Coordinate::ModesManual,
        Coordinate::VisualList,
        Coordinate::SessionFirstCommand,
        Coordinate::SecondCommand,
    ];

    /// Stable English identifier — used in logs (`tracing::debug!`) and
    /// internal tracing where translation would hurt grep-ability. For
    /// user-facing UI (screen-reader announcements, header status line) use
    /// [`Coordinate::display_label`] instead.
    ///
    /// The literals stay label-shaped because this is `display_label`'s
    /// fallback when no bundle is registered.
    pub fn as_str(self) -> &'static str {
        match self {
            Coordinate::General => "general mode",
            Coordinate::InElement => "in element mode",
            Coordinate::Insert => "insert mode",
            Coordinate::Normal => "normal mode",
            Coordinate::Visual => "visual mode",
            Coordinate::SimpleSearch => "search mode",
            Coordinate::ExtendedSearch => "extended search mode",
            Coordinate::Command => "command mode",
            Coordinate::Scroll => "scroll mode",
            Coordinate::ScrollSearch => "scroll search mode",
            Coordinate::InputSearch => "input search mode",
            Coordinate::Dashboard => "dashboard mode",
            Coordinate::Meta => "meta mode",
            Coordinate::TimelineView => "timeline mode",
            Coordinate::Manual => "beginner's manual mode",
            Coordinate::ConfirmCloseTab => "confirm close tab mode",
            Coordinate::TabSwitcher => "tab switcher mode",
            Coordinate::Paste => "paste mode",
            Coordinate::Goto => "goto mode",
            Coordinate::Trash => "trash mode",
            Coordinate::Confirm => "confirm mode",
            Coordinate::ModesManual => "modes manual mode",
            Coordinate::VisualList => "visual mode",
            Coordinate::SessionFirstCommand => "first command mode",
            Coordinate::SecondCommand => "second command mode",
        }
    }

    /// Localized mode name for user-facing surfaces (screen reader, header
    /// status line). Resolves through the SDK localizer with
    /// `mode-<id>` keys; falls back to the English `as_str()` literal if no
    /// translation is registered.
    pub fn display_label(self) -> String {
        crate::shortcuts::register_translations();
        let key = self.label_key();
        let resolved = sicompass_sdk::localize::t(key);
        if resolved == key {
            self.as_str().to_owned()
        } else {
            resolved
        }
    }

    /// The Fluent key of the mode's name.
    fn label_key(self) -> &'static str {
        match self {
            Coordinate::General => "mode-general",
            Coordinate::InElement => "mode-in-element",
            Coordinate::Insert => "mode-insert",
            Coordinate::Normal => "mode-normal",
            Coordinate::Visual => "mode-visual",
            Coordinate::SimpleSearch => "mode-search",
            Coordinate::ExtendedSearch => "mode-extended-search",
            Coordinate::Command => "mode-command",
            Coordinate::Scroll => "mode-scroll",
            Coordinate::ScrollSearch => "mode-scroll-search",
            Coordinate::InputSearch => "mode-input-search",
            Coordinate::Dashboard => "mode-dashboard",
            Coordinate::Meta => "mode-meta",
            Coordinate::TimelineView => "mode-timeline",
            Coordinate::Manual => "mode-manual",
            Coordinate::ConfirmCloseTab => "mode-confirm-close-tab",
            Coordinate::TabSwitcher => "mode-tab-switcher",
            Coordinate::Paste => "mode-paste",
            Coordinate::Goto => "mode-goto",
            Coordinate::Trash => "mode-trash",
            Coordinate::Confirm => "mode-confirm",
            Coordinate::ModesManual => "mode-modes-manual",
            Coordinate::VisualList => "mode-visual",
            Coordinate::SessionFirstCommand => "mode-first-command",
            Coordinate::SecondCommand => "mode-second-command",
        }
    }

    /// The mode's id in the locale files: its name is `mode-<id>`, and what the modes
    /// manual says about it `modes-manual-<id>`.
    pub fn id(self) -> &'static str {
        self.label_key().trim_start_matches("mode-")
    }
}

/// The application's modes manual (Ctrl+Shift+M): the id of every mode a user can be in
/// ([`Coordinate::id`]), what one meets first before the rest. `normal` is not in it, because
/// nothing enters it. `controls` and `insert-scroll` are modes by name only
/// ([`AppRenderer::mode_id`]).
pub const MODES_MANUAL: &[&str] = &[
    "general",
    "insert",
    "insert-scroll",
    "search",
    "extended-search",
    "input-search",
    "scroll",
    "scroll-search",
    "in-element",
    "visual",
    "command",
    "first-command",
    "second-command",
    "goto",
    "tab-switcher",
    "paste",
    "trash",
    "timeline",
    "dashboard",
    "controls",
    "confirm",
    "confirm-close-tab",
    "manual",
    "meta",
    "modes-manual",
];

/// What the modes manual says about the mode with this id, in the language in use: the
/// Fluent key `modes-manual-<id>`. Empty when the key is missing.
pub fn modes_manual_line(id: &str) -> String {
    crate::shortcuts::register_translations();
    let key = format!("modes-manual-{id}");
    let line = sicompass_sdk::localize::t(&key);
    if line == key { String::new() } else { line }
}

/// Pending edit task — mirrors the C `Task` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Task {
    #[default]
    None,
    Input,
    Append,
    AppendAppend,
    Insert,
    InsertInsert,
    Delete,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Cut,
    Copy,
    Paste,
}

impl Task {
    pub fn as_str(self) -> &'static str {
        match self {
            Task::None => "none",
            Task::Input => "input",
            Task::Append => "append",
            Task::AppendAppend => "append append",
            Task::Insert => "insert",
            Task::InsertInsert => "insert insert",
            Task::Delete => "delete",
            Task::ArrowUp => "up",
            Task::ArrowDown => "down",
            Task::ArrowLeft => "left",
            Task::ArrowRight => "right",
            Task::Cut => "cut",
            Task::Copy => "copy",
            Task::Paste => "paste",
        }
    }
}

/// Undo/redo direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum History {
    #[default]
    None,
    Undo,
    Redo,
}

/// Two-phase command execution state — mirrors C `currentCommand`.
///
/// `None` → showing the command list.
/// `Provider` → showing the secondary selection list for `provider_command_name`.
/// `Controls` → showing the window-controls palette (minimize/maximize/close),
///   opened with the `c` key. Reuses the `Coordinate::Command` machinery; only
///   `build_command_list` and `handle_enter_command` branch on it.
/// `Compose` → writing a line for a session's prompt (the second `:` of the
///   terminal and claude, under `Coordinate::SecondCommand`). The buffer is the
///   line, the rows are [`AppRenderer::compose`], Tab completes and Enter puts
///   the line in the prompt.
/// `Field` → the list Ctrl+: opens from a field in Insert: completions, commands
///   and the field's sibling rows, searched by the buffer. The field waits in
///   [`AppRenderer::field_stash`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommandPhase {
    #[default]
    None,
    Provider,
    Controls,
    Compose,
    Field,
}

/// What a row of the Ctrl+: field list does on Enter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldRow {
    /// Goes in place of the word at the field's caret.
    Word,
    /// Takes the place of the field's whole text.
    Line,
    /// A command of the provider, run on the field's row once it is saved.
    Command,
    /// Another row of the list, its text put in at the caret.
    Row,
    /// Something the provider does to the field, such as making the highlighted
    /// text bold (`Provider::field_actions`): it gives the field back changed.
    Action,
}

/// A field being edited, kept aside while Ctrl+: has its list up, with that
/// list's rows and what each does. The buffers (Ctrl+Shift+V) keep it the same way,
/// and have rows of their own.
#[derive(Debug, Clone)]
pub struct FieldStash {
    pub input_buffer: String,
    pub cursor_position: usize,
    pub selection_anchor: Option<usize>,
    pub current_id: IdArray,
    pub list_index: usize,
    pub scroll_offset: i32,
    pub previous_coordinate: Coordinate,
    pub rows: Vec<RenderListItem>,
    pub kinds: Vec<FieldRow>,
}

/// The session view fields of the tab goto mode was opened from
/// ([`AppRenderer::goto_return`]).
#[derive(Debug, Clone, Default)]
pub struct GotoReturn {
    pub session_view_return_id: Option<IdArray>,
    pub session_view_parent_label: Option<String>,
    pub session_view_row_id: Option<String>,
}

/// A window-management action requested from the keyboard (`c` controls palette)
/// or the custom titlebar buttons. The `AppRenderer` only records the request in
/// `pending_window_action`; the `view.rs` main loop, which owns the SDL window,
/// drains and performs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Minimize,
    /// Maximize if currently restored, restore if currently maximized.
    MaximizeToggle,
    Close,
}

impl WindowAction {
    /// Dispatch key used in the controls palette `nav_path` (stable identifier,
    /// independent of the display label which varies with window state).
    pub fn key(self) -> &'static str {
        match self {
            WindowAction::Minimize => "minimize",
            WindowAction::MaximizeToggle => "maximize",
            WindowAction::Close => "close",
        }
    }

    pub fn from_key(key: &str) -> Option<WindowAction> {
        match key {
            "minimize" => Some(WindowAction::Minimize),
            "maximize" => Some(WindowAction::MaximizeToggle),
            "close" => Some(WindowAction::Close),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Custom titlebar button geometry
//
// All geometry here is in **logical point space** — the coordinate system SDL
// uses for both mouse events and the `set_hit_test` callback. The renderer
// multiplies by the device pixel ratio (`size_in_pixels / size`) to draw in
// physical pixels. Keeping one source of truth (these pure functions) means the
// hit-test region, the mouse hit-testing, and the drawn rects can never drift.
// ---------------------------------------------------------------------------

/// Logical width of each titlebar button at [`WINDOW_BUTTON_H`]. The buttons
/// are as tall as the header line, which follows the font scale, and keep this
/// width-to-height shape.
pub const WINDOW_BUTTON_W: f32 = 46.0;
/// Reference height of each titlebar button, used until the first frame has
/// measured the header line.
pub const WINDOW_BUTTON_H: f32 = 30.0;

/// Whether the window controls sit at the top-left (macOS traffic-light
/// convention) rather than the top-right (Windows/Linux).
pub const fn controls_on_left() -> bool {
    cfg!(target_os = "macos")
}

/// Point-space rects `(x, y, w, h)` of the three titlebar buttons, laid out in a
/// row in the order `[minimize, maximize, close]`. `win_w_pt` is the window width
/// in logical points; `on_left` selects the left/right corner; `button_h_pt` is
/// the buttons' height (the header line's), and sets their width too.
pub fn window_button_rects(
    win_w_pt: f32,
    on_left: bool,
    button_h_pt: f32,
) -> [(f32, f32, f32, f32); 3] {
    let button_h = if button_h_pt > 0.0 {
        button_h_pt
    } else {
        WINDOW_BUTTON_H
    };
    let button_w = button_h * WINDOW_BUTTON_W / WINDOW_BUTTON_H;
    let strip_w = button_w * 3.0;
    let start_x = if on_left {
        0.0
    } else {
        (win_w_pt - strip_w).max(0.0)
    };
    let mut rects = [(0.0, 0.0, 0.0, 0.0); 3];
    let mut i = 0;
    while i < 3 {
        rects[i] = (start_x + button_w * i as f32, 0.0, button_w, button_h);
        i += 1;
    }
    rects
}

/// Index of the button containing point `(x, y)` (point space), or `None`.
pub fn window_button_at(rects: &[(f32, f32, f32, f32); 3], x: f32, y: f32) -> Option<usize> {
    rects
        .iter()
        .position(|&(bx, by, bw, bh)| x >= bx && x < bx + bw && y >= by && y < by + bh)
}

// ---------------------------------------------------------------------------
// AppRenderer supporting types
// ---------------------------------------------------------------------------

/// A single item in the right-panel list.
#[derive(Debug, Clone)]
pub struct RenderListItem {
    /// Navigation path to this element in the FFON tree.
    pub id: IdArray,
    /// Display label including prefix (e.g. `"- item"`, `"+ Section"`).
    pub label: String,
    /// Breadcrumb text for extended search results.
    pub data: Option<String>,
    /// Non-None for extended-search results: the provider-level navigation path.
    pub nav_path: Option<String>,
    /// Image path for an image element in a search result list (`data` holds
    /// the breadcrumb there); `None` elsewhere.
    pub ext_prefix: Option<String>,
}

// ---------------------------------------------------------------------------
// Timeline (unified undo/redo, per-tab)
// ---------------------------------------------------------------------------

/// Per-tab undo/redo timeline.
///
/// Coalescing rules live in `state::record_entry`:
/// - `TimelineEntry::TextChunk` entries on the same `id` within
///   `TEXT_CHUNK_IDLE_MS` collapse into the tail entry.
/// - `TimelineEntry::Navigate` entries collapse with the immediately
///   preceding `Navigate` so a burst of arrow keys is one undo step.
#[derive(Debug, Default, Clone)]
pub struct Timeline {
    pub entries: Vec<TimelineEntry>,
    /// 0 = at HEAD. Walking back increments; walking forward decrements.
    pub position: usize,
    pub last_text_edit_at: Option<Instant>,
    pub last_text_id: Option<IdArray>,
    pub next_chunk_seq: u32,
    /// Set by `walk_back` / `walk_forward` to prevent the next `record_entry`
    /// from coalescing the next user action with the entry that ended up at
    /// the new HEAD. Without this flag, undoing and then pressing another
    /// arrow key would silently extend the pre-undo Navigate entry instead
    /// of recording a new branch.
    pub coalesce_break: bool,
    /// The files being copied and deleted for this tab, and what waits for them.
    pub jobs: crate::file_jobs::Queue,
    /// How many entries were ever taken out in front of those that can be undone, so a
    /// [`mark`](Self::mark) still points at the same place after that.
    pub removed: usize,
}

impl Timeline {
    pub fn new() -> Self {
        Self::default()
    }

    /// The place the next entry gets, which stays right while old ones are dropped. It
    /// goes up with every entry recorded, which the length does not in a full timeline
    /// or after an undo.
    pub fn mark(&self) -> usize {
        self.removed + self.entries.len().saturating_sub(self.position)
    }

    /// Index of the first entry recorded since `mark`, or the length when there is none.
    pub fn since(&self, mark: usize) -> usize {
        // Recording takes back what was undone, so while there is any nothing was recorded.
        if self.position > 0 {
            return self.entries.len();
        }
        mark.saturating_sub(self.removed).min(self.entries.len())
    }

    /// Throw away what was recorded since `mark`. The next entry merges with none before it.
    pub fn rewind(&mut self, mark: usize) {
        let at = self.since(mark);
        self.entries.truncate(at);
        self.last_text_id = None;
        self.last_text_edit_at = None;
        self.coalesce_break = true;
    }

    /// Drop the oldest entries until one more fits. One that a file job still works from
    /// stays until the job is done, and what is behind it with it.
    pub fn make_room(&mut self) {
        let over = (self.entries.len() + 1).saturating_sub(TIMELINE_CAPACITY);
        let drop = self
            .entries
            .iter()
            .take(over)
            .take_while(|e| !self.jobs.needs(e))
            .count();
        self.entries.drain(..drop);
        self.removed += drop;
    }
}

/// How many steps a tab can undo.
pub const TIMELINE_CAPACITY: usize = 128;
/// How many tabs there can be. One more closes the oldest (`handlers::close_oldest_tabs`).
pub const MAX_TABS: usize = 128;
pub const TEXT_CHUNK_IDLE_MS: u64 = 500;

// ---------------------------------------------------------------------------
// PlaceholderCancel
// ---------------------------------------------------------------------------

/// Stashed state for cancelling an in-progress placeholder insertion via Escape.
///
/// Set by `insert_placeholder_typed`, `insert_general_placeholder`, and the
/// insert path in `handle_enter_command`. Consumed (and cleared) by
/// `handle_escape` when the user presses Escape during `Insert`.
#[derive(Clone)]
pub struct PlaceholderCancel {
    /// Full navigation id of the inserted (or replaced) placeholder element.
    pub insertion_id: IdArray,
    /// The original element that was replaced in place, if any.
    /// `None` means a fresh slot was inserted and should be removed on cancel.
    pub replaced_element: Option<FfonElement>,
    /// The `current_id` to restore after undoing the insertion.
    pub return_id: IdArray,
}

// ---------------------------------------------------------------------------
// InsertSession
// ---------------------------------------------------------------------------

/// State captured when entering insert mode on an `<input>` tag, used to
/// drive per-keystroke FFON mutation + TextChunk recording during typing.
///
/// Each buffer-mutating handler in Insert mode (handle_input, handle_backspace,
/// handle_delete_in_insert, paste, etc.) calls `apply_insert_session_chunk` to:
/// 1. Rewrite the current FFON element's key to wrap `input_buffer` in
///    `<input>...</input>` (preserving prefix/suffix).
/// 2. Record a TextChunk timeline entry. The merge logic in
///    `state::record_entry` (TEXT_CHUNK_IDLE_MS) collapses consecutive
///    keystrokes within 500 ms into a single entry; an idle gap > 500 ms
///    starts a fresh chunk so ctrl-Z reverts one typing-burst at a time.
///
/// `handle_escape` restores `original_element` and rewinds the timeline
/// to `timeline_mark_at_start`, fully discarding the edit session.
#[derive(Debug, Clone)]
pub struct InsertSession {
    /// FFON element snapshot taken at insert-mode entry, before any
    /// per-keystroke mutation. Restored on Escape.
    pub original_element: FfonElement,
    /// FFON id of the element being edited.
    pub original_id: IdArray,
    /// `active_timeline().mark()` at insert-mode entry. On Escape, the timeline
    /// is rewound to it to drop per-keystroke TextChunks recorded during the
    /// abandoned edit.
    pub timeline_mark_at_start: usize,
}

/// The live `<input>` edit that the insert palette suspended when it opened.
///
/// `Coordinate::Command` borrows `input_buffer` for its type-to-filter query, so
/// the text being edited has to be parked for the palette's lifetime. The
/// `InsertSession` is parked with it, and not merely left in place, because
/// `handle_backspace` shares one arm across Command and Insert and ends in
/// `apply_insert_session_chunk` — with the session taken, that call is a no-op,
/// so a Backspace typed into the filter cannot reach the FFON.
///
/// `None` inside `Option` for a palette opened from General, where there is no
/// edit in progress to suspend.
/// A PgUp/PgDn in ScrollSearch, waiting for the frame that can see the matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollSearchPage {
    /// Where the current match was, below the top of the viewport, in pixels.
    pub screen_y: i32,
    pub down: bool,
    /// Whether the text moved. When it could not, the first or last match is taken.
    pub moved: bool,
}

// ---------------------------------------------------------------------------
// AppRenderer
// ---------------------------------------------------------------------------

/// Application-level renderer / state. Equivalent to the C `AppRenderer`.
///
/// Owns FFON data, providers, navigation state, list state, input buffer,
/// undo history, and all UI flags.
pub struct AppRenderer {
    // ---- FFON data & providers ---------------------------------------------
    /// Root element per provider (Obj with key=displayName, children=fetched).
    pub ffon: Vec<FfonElement>,
    /// Providers in parallel with `ffon`.
    pub providers: Vec<Box<dyn Provider>>,
    /// Undo/redo operations whose provider is currently checked out.
    ///
    /// `Provider::undo` is async, and a spawned task needs to own the provider
    /// for the duration — a borrow out of this `Vec` cannot cross an `.await`.
    /// Rather than wrap every provider in a lock (which would make all ~200
    /// provider calls pay for one rare operation), the provider is moved out,
    /// handed to the task, and put back when it finishes. A
    /// [`PlaceholderProvider`] stands in meanwhile so indices stay stable.
    pub pending_provider_ops: Vec<PendingProviderOp>,

    // ---- Navigation state --------------------------------------------------
    /// Current navigation path (depth=1 means at root, depth≥2 inside a provider).
    pub current_id: IdArray,
    /// Previous path (restored on back navigation).
    pub previous_id: IdArray,
    /// Path used when entering insert/append mode.
    pub current_insert_id: IdArray,
    /// Current editing/navigation mode.
    pub coordinate: Coordinate,
    /// Previous mode (restored on Escape).
    pub previous_coordinate: Coordinate,

    // ---- List state --------------------------------------------------------
    pub total_list: Vec<RenderListItem>,
    /// Goes up whenever `total_list` or its filter is built, for what is worked out from
    /// the whole list and kept (`list::rows_changed`).
    pub(crate) list_revision: u64,
    /// The highest `list_revision` there was: rows put aside come back with their own.
    pub(crate) last_list_revision: u64,
    /// `total_list` is the whole level the cursor is on, a row for each of its elements.
    pub(crate) list_is_level: bool,
    /// Goes up with every filter put on `total_list`.
    pub(crate) filter_revision: u64,
    /// What `filtered_list_indices` was filtered by, empty when `total_list` changed since.
    pub(crate) filter_query: String,
    /// The width the list's prefixes take, kept while the list stays the same: that of
    /// the whole list, and that of the list as a search filters it.
    pub(crate) list_columns: Vec<crate::view::ListColumn>,
    /// Where each row of scroll mode is, kept while its list stays the same.
    pub(crate) scroll_layout: Option<crate::view::ScrollLayout>,
    /// What scroll mode shows is still being loaded.
    pub(crate) scroll_fill: Option<crate::scroll_fill::ScrollFill>,
    /// What to keep in place in the next frame, in a scroll list with new rows.
    pub(crate) scroll_anchor: Option<crate::view::ScrollAnchor>,
    /// The list scroll mode was opened on, for when it closes.
    pub(crate) level_aside: Option<crate::list::LevelAside>,
    /// Indices into `total_list` matching the current search string.
    /// Empty = no filter active, use `total_list` directly.
    pub filtered_list_indices: Vec<usize>,
    /// Per-filtered-item matched character positions (parallel to `filtered_list_indices`,
    /// of which it can hold only the first: `list::match_positions` has them for any row).
    /// Each inner Vec contains the character indices within the label that matched.
    pub fuzzy_match_positions: Vec<Vec<u32>>,
    /// Currently selected item in the active list.
    pub list_index: usize,

    // ---- In element mode (`in_element.rs`) -------------------------------------
    /// The focused row's images, links and buttons.
    pub nav_targets: Vec<sicompass_sdk::tags::Target>,
    /// The selected one of `nav_targets`.
    pub nav_index: usize,
    /// Where `nav_targets` are on screen, published by the view each frame, for
    /// Up and Down.
    pub nav_positions: Vec<crate::layout::TargetPos>,
    /// The mode in element mode returns to. Its own, because the big view it opens
    /// uses `previous_coordinate` and has to come back here.
    pub nav_return: Coordinate,
    /// The link last followed with Enter: the row it is in, which of the row's links it is
    /// (a row can hold several to the same place), and where it goes. The parent line of
    /// the page it opened shows which one it was.
    pub followed_link: Option<(IdArray, usize, String)>,
    /// Scroll mode was entered from the beginner's manual, so it reads the manual and not
    /// the list underneath.
    pub manual_scroll: bool,
    /// Where the cursor was in the manual while Meta or Scroll mode is open on top of it.
    pub manual_index: usize,
    /// The mode the manual was opened from, which Escape goes back to. Its own, because
    /// Meta and Scroll mode opened inside the manual overwrite `previous_coordinate`.
    pub manual_return: Coordinate,
    /// The manual that is on screen, or under a search, scroll or meta mode opened from it:
    /// [`Coordinate::Manual`] or [`Coordinate::ModesManual`].
    pub manual_open: Coordinate,
    /// Where Escape goes from the modes manual: the mode it was opened from, and the row
    /// when that is the beginner's manual.
    pub modes_manual_return: (Coordinate, usize),
    /// A search opened from the beginner's manual searches the manual's lines, not the
    /// elements of the list underneath.
    pub search_in_manual: bool,
    /// The dashboard is showing a row's image, not the provider's dashboard.
    pub element_image_view: bool,
    /// How far in element mode has scrolled the row it is in, for a row of boxes taller
    /// than the window.
    pub row_scroll: f32,
    /// What the key handlers want done with the playing video, taken by the frame loop.
    pub video_request: Option<crate::video::Request>,
    /// The video open in the big view, by path.
    pub video_open: Option<String>,

    /// The stylesheets in force.
    pub sheets: crate::style::Sheets,

    // ---- Input editing state -----------------------------------------------
    /// Text being edited (UTF-8).
    pub input_buffer: String,
    /// Byte offset of the cursor within `input_buffer`.
    pub cursor_position: usize,
    /// Byte offset of the selection anchor, or `None` if no selection.
    pub selection_anchor: Option<usize>,
    /// Non-editable text displayed before the input widget.
    pub input_prefix: String,
    /// Non-editable text displayed after the input widget.
    pub input_suffix: String,
    /// True while editing a `<password>` field: the rendered insert buffer and
    /// the committed FFON element are masked (one asterisk per character).
    /// Set by `populate_input_buffer`, reset on insert-mode exit.
    pub input_is_password: bool,
    /// Show the password being typed instead of masking it. Set by the
    /// embedder (the greeter's "show password" box), never by the renderer.
    /// Only the *masking* follows it ([`masks_input`](Self::masks_input)): the
    /// drawn buffer, the spoken echo and the password role. The buffer is
    /// still zeroized and still committed as `<password>`, because those
    /// follow `input_is_password`.
    pub password_revealed: bool,
    /// Visual lines of the field being edited, as the last frame wrapped them,
    /// and the buffer they were laid out for. Written by the view, read by
    /// Up/Down so they follow the wrapping on screen.
    pub insert_lines: Vec<sicompass_sdk::input::InputLine>,
    pub insert_lines_text: String,
    /// How far the field being edited is scrolled inside its row (insert scroll mode).
    pub field_view: crate::layout::FieldView,
    /// The field being edited is taller than the list's area. Guessed from the row when
    /// editing starts, then kept true by the view. See [`Self::insert_scrolls`].
    pub field_is_tall: bool,
    /// `(caret, column)` left by the last Up/Down, so a run of them keeps its
    /// column across short lines. Stale as soon as the caret moves elsewhere.
    pub insert_goal: Option<(usize, usize)>,

    /// Active per-keystroke edit session on an `<input>` tag (see
    /// [`InsertSession`]). `Some` from insert-mode entry until Enter or Escape.
    pub insert_session: Option<InsertSession>,

    // ---- Scroll state ------------------------------------------------------
    pub scroll_offset: i32,
    pub text_scroll_offset: i32,
    pub text_scroll_total_height: i32,
    /// Pixel height of the scroll-mode content viewport (window minus the tabs
    /// band, header, and — in search sub-modes — the search bar). Cached by the
    /// renderer each frame so scroll handlers clamp to the exact visible area.
    pub text_scroll_viewport_h: i32,

    // ---- Input search state (Ctrl+F while editing an element) ---------------
    /// Query hits of `search_string` inside `input_buffer`, and which one is
    /// current. The InputSearch analogue of `scroll_search_match_count` /
    /// `scroll_search_current_match`.
    pub input_search_match_count: usize,
    pub input_search_current_match: usize,
    /// `cursor_position` at the moment Ctrl+F was pressed, restored on Escape so
    /// a cancelled search doesn't move the caret. The InputSearch analogue of
    /// `search_origin_id`.
    pub input_search_origin_cursor: usize,

    // ---- Scroll search state -----------------------------------------------
    pub scroll_search_match_count: usize,
    pub scroll_search_current_match: usize,
    /// When true the renderer picks the first match in/after the current viewport
    /// on the next frame, then clears this flag. Set only by Ctrl+F entry.
    pub scroll_search_needs_position: bool,
    /// When true the renderer snaps the viewport to the current match on the
    /// next frame, then clears this flag. Set by Up/Down navigation in ScrollSearch.
    pub scroll_search_snap: bool,
    /// PgUp/PgDn in ScrollSearch, for the next frame: the renderer makes the
    /// match nearest this height on the new screen the current one, then clears it.
    pub scroll_search_page: Option<ScrollSearchPage>,
    /// How far below the top of the text viewport the current match was drawn,
    /// in pixels, as of the last frame. Where PgUp/PgDn look for the next one.
    pub scroll_search_current_match_y: i32,

    // ---- Dashboard state ---------------------------------------------------
    pub dashboard_image_path: String,
    /// Last (cols, rows) the active provider was told about while in
    /// `Coordinate::Dashboard` with `DashboardKind::Interactive`. Used by
    /// view.rs to fire `dashboard_resize` only on actual size changes.
    /// Reset to `(0, 0)` on enter/leave.
    pub dashboard_cell_size: (u16, u16),
    /// `sdl_ticks()` of the last Ctrl+C pressed inside the interactive
    /// dashboard. A second Ctrl+C within `DASHBOARD_CTRL_C_EXIT_MS` leaves the
    /// dashboard; the first press still forwards `0x03` to the program so a
    /// lone Ctrl+C interrupts what's running inside. `0` means no pending
    /// first press. Reset to `0` on dashboard enter/leave.
    pub dashboard_last_ctrl_c: u64,
    /// Whether the last interactive dashboard frame drew a text caret, i.e. the
    /// provider is taking typed text (the board while a card is being edited).
    /// A plain `t` the provider declines opens the tab switcher only when this
    /// is false.
    pub dashboard_has_caret: bool,
    /// The canvas the active provider draws in place of the cell grid, on this visit
    /// to its dashboard (`sicompass_sdk::canvas`).
    pub canvas: Option<crate::canvas::CanvasRun>,
    /// Whether the provider was asked for a canvas on this visit. It is asked once,
    /// on the visit's first frame.
    pub canvas_asked: bool,
    /// The key being handled is one the keyboard repeats, which a canvas is told.
    pub key_repeat: bool,

    // ---- Keypress timing (for double-tap detection) ------------------------
    pub last_keypress_time: u64,

    // ---- Search string (Tab search) ----------------------------------------
    pub search_string: String,
    /// `current_id` at the moment SimpleSearch/ExtendedSearch was entered.
    /// Restored on Escape so search navigation doesn't permanently move the cursor.
    pub search_origin_id: IdArray,
    /// The provider's own walk behind an open Ctrl+F, with what it found so
    /// far (see [`crate::live_search`]).
    pub live_search: Option<crate::live_search::LiveSearch>,

    // ---- Caret (cursor blink) ----------------------------------------------
    pub caret: crate::caret::CaretState,

    // ---- Clipboard ---------------------------------------------------------
    pub clipboard: Option<FfonElement>,
    pub file_clipboard_path: String,
    pub file_clipboard_is_cut: bool,
    /// The rows after the first when several were copied at once ([`crate::visual`]),
    /// for `clipboard` and `file_clipboard_path`. Read them with
    /// [`crate::buffers::copied_rows`] and [`crate::buffers::copied_files`].
    pub clipboard_more: Vec<FfonElement>,
    pub file_clipboard_more: Vec<String>,
    /// Visual mode's checks. There while the mode is, its search, its meta mode and its
    /// edit included.
    pub visual: Option<crate::visual::VisualState>,
    /// How far this tab's file job is, for the header.
    pub job_message: String,
    /// The last things cut or copied, listed by Ctrl+Shift+V.
    pub buffers: crate::buffers::Buffers,

    // ---- Flags -------------------------------------------------------------
    pub needs_redraw: bool,
    pub input_down: bool,
    /// True when the current Insert session is for a `*` placeholder —
    /// the typed text is interpreted by `parse_placeholder` at commit time
    /// to resolve to either a `Str` or an `Obj`.
    pub placeholder_insert_mode: bool,

    // ---- Cached layout (filled by render loop) ----------------------------
    pub window_height: i32,
    pub cached_line_height: i32,
    /// Visual line count per list item — index matches `current_id.last()`.
    /// Populated after each render; empty until first render of a given list.
    pub cached_line_counts: Vec<usize>,
    /// Height of each row of the list, in pixels, as the last frame laid it out.
    /// What PgUp/PgDn page through (`layout::page_step`).
    pub cached_row_heights: Vec<f32>,
    /// Height of the area the list's rows are drawn in, in pixels, as of the last
    /// frame. One screen for PgUp/PgDn.
    pub cached_list_viewport_h: f32,
    /// Set by PgUp/PgDn: the next frame starts the list exactly at `scroll_offset`
    /// (`layout::first_visible_row_from`), then clears it.
    pub scroll_offset_exact: bool,
    /// X position after the input prefix — first-line caret origin.
    pub current_element_x: f32,
    /// X position before the input prefix — continuation-line caret origin.
    pub current_element_base_x: f32,
    /// Y position of the editable element.
    pub current_element_y: f32,

    // ---- Error display -----------------------------------------------------
    pub error_message: String,
    /// A standing notice for the header, such as the "update available"
    /// banner. Shown in the error's place while there is no error, but it is
    /// not one: nothing reads it as a refusal. Kept apart from
    /// `error_message` because every handler takes a non-empty
    /// `error_message` to mean the provider refused, so a banner there kept
    /// Enter in Insert and made the `:` commands look refused.
    pub notice_message: String,
    /// The notice last spoken, so `announce_error_if_new` says each one once.
    pub last_spoken_notice: String,
    /// The last error text already announced via `pending_announcement`. Lets
    /// `announce_error_if_new` speak each error exactly once (and re-speak it
    /// if the same text is set again after being cleared).
    pub last_spoken_error: String,

    // ---- Command execution state ------------------------------------------
    pub current_command: CommandPhase,
    pub provider_command_name: String,
    /// The rows second command mode writes a line from (see
    /// [`CommandPhase::Compose`]): asked of the provider once as the mode
    /// opens, empty the rest of the time.
    pub compose: sicompass_sdk::provider::Completions,
    /// The field Ctrl+: was pressed in, kept aside while its list is up (see
    /// [`CommandPhase::Field`]). `None` the rest of the time.
    pub field_stash: Option<FieldStash>,

    // ---- Palette -----------------------------------------------------------
    pub palette_theme: PaletteTheme,

    // ---- Pending window commands (set by settings apply, consumed by main loop) --
    /// `Some(true)` → maximize window, `Some(false)` → restore, `None` → no-op.
    pub pending_maximized: Option<bool>,
    /// Set by `apply_setting("fontScale")` — consumed by the main loop to
    /// rebuild the font renderer without a restart.
    pub rebuild_font_renderer: bool,

    // ---- Custom window controls (borderless titlebar) ----------------------
    /// Window-management action requested by the `c` controls palette or a
    /// titlebar-button click; drained and performed by the `view.rs` main loop
    /// (which owns the SDL window). `None` = nothing pending.
    pub pending_window_action: Option<WindowAction>,
    /// Pixel rects `(x, y, w, h)` of the three custom titlebar buttons
    /// (minimize, maximize, close), filled by the renderer each frame so the
    /// event loop can hit-test mouse clicks against them.
    pub window_button_rects: [(f32, f32, f32, f32); 3],
    /// Index (0..3) of the titlebar button under the mouse cursor, for hover
    /// highlight. `None` when the cursor is over none of them.
    pub window_button_hover: Option<usize>,
    /// Where the rows, targets, parent line and text field were on the last
    /// frame, filled by the view every frame, for the mouse and touch.
    pub hit_map: crate::pointer::HitMap,
    /// The mouse's and touch's state between events. See [`crate::pointer`].
    pub pointer: crate::pointer::PointerState,
    /// Tracks whether the window is currently maximized, updated from SDL
    /// Maximized/Restored events. Drives the `c` palette's maximize/restore
    /// label (the action toggle itself queries SDL directly in the main loop).
    pub window_is_maximized: bool,

    // ---- Save/load path (set by save-as dialog, used by Ctrl+S) ------------
    /// The filesystem path last used for Ctrl+S / save-as. Empty = no path set yet.
    pub current_save_path: String,

    // ---- Placeholder cancel state -------------------------------------------
    /// Set when a placeholder element is freshly inserted for a create session
    /// (Ctrl+I/A or `:create` command). Consumed by `handle_escape` to undo the
    /// insertion and restore the prior selection. `None` when no cancel is pending
    /// (e.g. pressing `i` on a persistent `I_PLACEHOLDER` — nothing was inserted).
    pub placeholder_cancel: Option<PlaceholderCancel>,

    // ---- Save-as / open dialog state ----------------------------------------
    /// True while navigating the filebrowser to pick a save-as destination.
    pub pending_file_browser_save_as: bool,
    /// True while navigating the filebrowser to pick a file to open/load.
    pub pending_file_browser_open: bool,
    /// Provider index of the data source when doing save-as/open (not the filebrowser).
    pub save_as_source_root_idx: usize,
    /// Navigation state to restore after save-as/open completes.
    pub save_as_return_id: IdArray,
    /// Configured save folder (relative to home, absolute, or empty → Downloads).
    pub save_folder_path: String,

    // ---- Terminal shell view -----------------------------------------------
    /// `current_id` at the moment `:` swapped the terminal's folder listing for
    /// the shell scrollback, so Escape can put the cursor back on the row it
    /// came from. `None` when no swap is outstanding.
    ///
    /// It has to be remembered across the two key events: while the shell is up,
    /// the cursor's last index is a position in the scrollback, which says
    /// nothing about which folder was focused before the swap.
    pub session_view_return_id: Option<IdArray>,
    /// What the line between the header and the list should say while a session
    /// view is up, when the FFON cannot say it.
    ///
    /// A session replaces the folder listing's level *in place*, so the element
    /// one level up — which is what that line normally reads — is the folder,
    /// not the session. The app knows the answer at the two moments a session
    /// opens (the row Right was pressed on, and the prompt a new session was
    /// started with) and remembers it here. Cleared on the way back out.
    pub session_view_parent_label: Option<String>,
    /// The `<id>` of the session row a session was opened from, so Left back to
    /// the list can put the cursor on it rather than on the `new session`
    /// button. `None` for a session started from the prompt row, which has no
    /// row to have come from yet.
    pub session_view_row_id: Option<String>,

    // ---- Current URI -------------------------------------------------------
    pub current_uri: String,

    // ---- Accessibility announcements --------------------------------------
    /// Text to announce via the live-region node on the next `update_if_active`
    /// call. Persists until overwritten by the next announcement — the main
    /// loop no longer clears it per-frame, so the AT has unlimited time to
    /// query the node. Set by `speak_mode_change` and `announce_char`.
    pub pending_announcement: Option<String>,
    /// Toggled on every announcement to force an AccessKit tree diff even when
    /// the announced text is the same as the previous one. A zero-width space
    /// (\u{200B}) is appended when the toggle is true; screen readers ignore it.
    pub announcement_parity: bool,

    /// A screen reader here hears the keyboard and can say typed keys itself. Which ones it
    /// does is `typing_echo`. True on Linux where the compositor lends Orca the keyboard
    /// (`org.freedesktop.a11y.KeyboardMonitor`), on Windows while NVDA runs, and always on
    /// macOS. Set from the thread `typing_echo` starts.
    pub keys_heard_by_screen_reader: std::sync::Arc<std::sync::atomic::AtomicBool>,

    /// Which typed keys the screen reader says itself. The app says the others.
    pub typing_echo: std::sync::Arc<crate::typing_echo::TypingEcho>,

    /// What was just typed into a search, said in front of the focused row until the next
    /// shortcut key. See [`AppRenderer::speak_typed_then_element`].
    pub typed_speech: Option<String>,
    /// Goes up with every such key, so that each one is spoken even when the words repeat.
    pub typed_speech_seq: u64,

    // ---- Privacy -----------------------------------------------------------
    /// When true the visual output is suppressed (blank screen). Navigation,
    /// FFON state, and AccessKit/screen-reader output continue to work normally.
    pub privacy_blank: bool,
    /// The reduce motion setting: every animation and transition holds still.
    pub reduce_motion: bool,
    /// The clocks of what moves on screen, see [`crate::motion`].
    pub motion: crate::motion::Motion,
    /// See [`LineNumbers`].
    pub line_numbers: LineNumbers,

    // ---- Embedder ----------------------------------------------------------
    /// Which lines the beginner's manual (Tab) reads. See [`ManualText`]. The
    /// application keeps the default, the app's own 33 lines. The greeter names
    /// its own, because the app's lines speak of programs, tabs and a Store that a
    /// login screen does not have.
    pub manual: ManualText,
    /// The modes the modes manual (Ctrl+Shift+M) has a line for, in this order, see
    /// [`MODES_MANUAL`]. The greeter names the ones it has.
    pub modes_manual: &'static [&'static str],
    /// Whether the meta of a list is on screen, in every program ([`crate::meta`]).
    pub meta_shown: bool,
    /// The window shows one provider's page and nothing above it: the list of
    /// providers (one row, the provider's name) is out of reach. The page has no
    /// parent line, Left does nothing on it, double Home and a double Ctrl+F stop
    /// at it, and Ctrl+W leaves the provider's name out of the path. Off for the
    /// application, on for the greeter, whose page used to sit under a "Sign in"
    /// row that held nothing else.
    pub single_page: bool,

    // ---- Launcher ----------------------------------------------------------
    /// The embedder is a launcher (desicompass-superkey): the list lives in
    /// simple search, Enter activates the row it lands on (a button is
    /// pressed, an object is entered, and search goes on inside it), Escape
    /// asks the embedder to dismiss the window through `HostHooks::dismiss`,
    /// and the provider list above the root is out of reach. Off for the
    /// application and the greeter, which keep today's keymap exactly.
    pub launcher_mode: bool,
    /// The window is a launcher's, even where the embedder has turned
    /// `launcher_mode` off for part of its list that works like the app (the
    /// superkey's tutorial, in General mode with the whole keymap). Escape in
    /// General then dismisses the window as Escape in launcher mode does, and
    /// the keys only the application has do nothing: a launcher is one list
    /// that keeps nothing, so there are no tabs (`t`, Ctrl+T, Ctrl+Shift+T,
    /// Ctrl+Tab, Ctrl+1..9) and no undo, redo or timeline (Ctrl+Z,
    /// Ctrl+Shift+Z, `z`). Off for the application and the greeter.
    pub launcher_window: bool,
    /// The window is not on screen (a launcher the compositor has unmapped):
    /// the loop keeps polling events and running the hooks, but draws
    /// nothing. Presenting to a surface nobody displays would block on the
    /// swapchain, so the loop must not even try.
    pub suspended: bool,
    /// Set by Escape in launcher mode (or in General, in a `launcher_window`),
    /// taken by the loop, which then calls
    /// `HostHooks::dismiss`. A flag rather than a direct call because key
    /// handlers only hold the renderer, and the hooks are the embedder's.
    pub dismiss_requested: bool,
    /// What the screen reader calls the window: the embedder's `app_id`
    /// ("sicompass", or "loginsicompass" at the login screen). Set from
    /// [`AppConfig`] by `init_stack`.
    pub a11y_name: String,

    // ---- Screen reader hand-over --------------------------------------------
    /// Set when a screen reader has just started (by the embedder, or when the
    /// AccessKit adapter registers late). Orca enables the accessibility bus
    /// early in its startup and only later starts listening for events, so a
    /// focus event sent while it comes up is lost, and it is left not knowing
    /// which object has focus: it then ignores the label changes every cursor
    /// move makes. The render loop answers the first cursor move after this is
    /// set with a window focus toggle, which Orca, listening by then, takes as
    /// "this is the focused object", and every move after that is spoken.
    pub a11y_refocus_on_move: bool,
    /// Set by the embedder when the screen reader it started is listening
    /// (`accessibility::ScreenReader::take_ready`). The render loop answers it
    /// with a window focus toggle at once, so the focused row is read without
    /// a key press, and disarms `a11y_refocus_on_move`, which is then not
    /// needed.
    pub a11y_refocus_now: bool,
    /// Where the cursor was when `a11y_refocus_on_move` was armed, so the loop
    /// can tell when it moves. Maintained by
    /// [`take_refocus_after_move`](Self::take_refocus_after_move) only.
    pub a11y_refocus_anchor: Option<(IdArray, Coordinate)>,

    // ---- Tabs --------------------------------------------------------------
    /// Saved navigation snapshots, one per tab. `tabs[active_tab]` mirrors
    /// the live `current_id` + active provider's path between tab switches.
    pub tabs: Vec<TabSnapshot>,
    /// Index into `tabs` of the currently active tab.
    pub active_tab: usize,
    /// Per-tab undo/redo timeline, parallel to `tabs`. `tab_timelines.len()`
    /// is always equal to `tabs.len()`. `tab_timelines[active_tab]` is the
    /// timeline that ctrl-Z / ctrl-Shift-Z operate on.
    pub tab_timelines: Vec<Timeline>,
    /// Most-recently-used tab order (VS Code style switcher). Holds every tab
    /// index exactly once, most-recent first; `tab_mru[0]` is always the active
    /// tab. Maintained at the three `tabs` mutation sites (new/close/switch),
    /// saved as `sicompass.tabMru` by `persist_tabs` and restored by the app at
    /// startup. Drives the `Coordinate::TabSwitcher` list.
    pub tab_mru: Vec<usize>,
    /// True while a `Coordinate::TabSwitcher` overlay was opened by held
    /// Ctrl+Tab / Ctrl+Shift+Tab (releasing Ctrl commits the highlighted tab).
    /// False for the sticky `t`-key palette (Enter commits, Escape cancels).
    pub tab_switcher_held: bool,
    /// The mode the tab switcher and the close-tab prompt return to. Kept apart
    /// from `previous_coordinate`, which a dashboard needs intact for its own
    /// Escape: the switcher can open on top of one.
    pub tab_overlay_return: Coordinate,
    /// Where Escape goes from trash mode ([`crate::trash`]). Left behind when undo or
    /// a restart ended the mode, so it means something only while the program shows the
    /// trash.
    pub trash_return: Option<crate::trash::TrashReturn>,
    /// The question of `Coordinate::Confirm`.
    pub confirm: Option<crate::trash::Confirm>,
    /// Tab index the open `Coordinate::ConfirmCloseTab` prompt would close.
    pub pending_close_tab: Option<usize>,
    /// `Some(mode)` when the close prompt was opened from the tab switcher
    /// (Delete / Ctrl+D on a busy tab). Cancelling or confirming then returns to
    /// the switcher, and `mode` is what the switcher itself returns to.
    pub close_confirm_switcher_return: Option<Coordinate>,
    /// What the tab `g` was pressed in knew of its session view. Set while
    /// `Coordinate::Goto` is open, and put back when it is cancelled.
    pub goto_return: Option<GotoReturn>,
    /// Whether the tab in `pending_close_tab` has a running program. Picks the
    /// prompt text and the "Close tab and kill process" button label.
    pub pending_close_busy: bool,

    /// Set by `walk_back` / `walk_forward` while applying an undo/redo so
    /// `record_entry` can ignore side-effect emissions (e.g. a Create undo
    /// invokes `delete_item_by_name`, which would otherwise enqueue a fresh
    /// Delete entry and become the next redo target).
    pub in_history_action: bool,

    // ---- Self-update state -------------------------------------------------
    //
    // The updater itself belongs to the embedder: its channel and its status
    // snapshot live in the app's `HostHooks` implementation, because a greeter
    // has no updater at all and must not link one. What the renderer keeps is
    // the part it actually draws with.
    // ---- Settings apply queue ----------------------------------------------
    /// Receives (key, value) events fired by the settings provider's ApplyFn.
    /// Drained each frame in the main loop via
    /// [`crate::registry::HostHooks::apply_pending_settings`]. The renderer
    /// only carries it; what the pairs mean is the embedder's business.
    pub settings_queue: Option<crate::registry::SettingsQueue>,

    // ---- Embedder callbacks ------------------------------------------------
    /// What the render loop calls when it needs something only the embedder
    /// knows. Defaults to [`crate::registry::NoHooks`], which is correct for an
    /// embedder with no settings file, no updater and no tabs.
    pub hooks: Box<dyn crate::registry::HostHooks>,

    /// True while an application update is staged and `Ctrl+U` would apply it.
    /// Maintained by [`crate::registry::HostHooks::process_update_events`];
    /// `shortcuts` reads it to decide whether to advertise the keybind.
    pub app_update_pending: bool,
}

/// One tab's state.
///
/// Each tab owns an independent set of *content* providers (terminal, file
/// browser, …) and their FFON roots — its own shell process, own navigation,
/// "like separate windows". The single shared `settings` provider is the one
/// exception: it is never duplicated and always lives as the last entry of the
/// live `AppRenderer.providers`.
///
/// Invariant: the **active** tab's providers/ffon live in `AppRenderer`'s
/// `providers`/`ffon` (the working set), so its parked `providers`/`ffon` here
/// are empty. **Inactive** tabs park their content providers/ffon in these
/// fields. Switching tabs is a swap of the content slices (see
/// `AppRenderer::switch_to_tab`) — no tree rebuild, because the provider
/// instances retain their own live state.
///
/// `current_id` + `provider_path` are also what gets persisted to disk so the
/// layout can be reconstructed across restarts (`persist_tabs`).
pub struct TabSnapshot {
    pub current_id: IdArray,
    /// `current_path()` of the provider at `current_id[0]` at snapshot time.
    /// Empty when there is no provider (shouldn't happen in practice).
    pub provider_path: String,
    /// Parked content providers for an INACTIVE tab (everything except the
    /// shared settings provider, in the same order). Empty for the active tab.
    pub providers: Vec<Box<dyn Provider>>,
    /// FFON roots parallel to `providers`. Empty for the active tab.
    pub ffon: Vec<FfonElement>,
    /// The mode an INACTIVE tab was left in, restored when it becomes active
    /// again, so a tab left showing its dashboard comes back showing it. `None`
    /// means the tab is at rest: a fresh tab, one restored from disk, and the
    /// active tab.
    pub mode: Option<ParkedMode>,
}

/// A background tab's mode. Only rest modes are ever parked (the General
/// family or a dashboard); `handlers::settle_mode_for_tab_action` brings any
/// other mode to rest before a tab is left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedMode {
    pub coordinate: Coordinate,
    pub previous_coordinate: Coordinate,
    pub dashboard_image_path: String,
    pub trash_return: Option<crate::trash::TrashReturn>,
}

impl TabSnapshot {
    /// A fresh tab record holding the given navigation, with no parked
    /// providers (used for the tab that is about to become active, whose
    /// providers live in `AppRenderer`).
    pub fn nav_only(current_id: IdArray, provider_path: String) -> Self {
        TabSnapshot {
            current_id,
            provider_path,
            providers: Vec::new(),
            ffon: Vec::new(),
            mode: None,
        }
    }
}

/// `current_path()` of the active provider (`current_id[0]`) in `r`, or empty.
pub fn active_provider_path(r: &AppRenderer) -> String {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.current_path().to_owned())
        .unwrap_or_default()
}

impl AppRenderer {
    pub fn new() -> Self {
        let mut current_id = IdArray::new();
        current_id.push(0);
        let current_id_clone = current_id.clone();

        AppRenderer {
            ffon: Vec::new(),
            providers: Vec::new(),
            pending_provider_ops: Vec::new(),
            current_id,
            previous_id: IdArray::new(),
            current_insert_id: IdArray::new(),
            coordinate: Coordinate::General,
            previous_coordinate: Coordinate::General,
            total_list: Vec::new(),
            list_revision: 0,
            last_list_revision: 0,
            list_is_level: false,
            filter_revision: 0,
            filter_query: String::new(),
            list_columns: Vec::new(),
            scroll_layout: None,
            scroll_fill: None,
            scroll_anchor: None,
            level_aside: None,
            filtered_list_indices: Vec::new(),
            fuzzy_match_positions: Vec::new(),
            list_index: 0,
            nav_targets: Vec::new(),
            nav_index: 0,
            nav_positions: Vec::new(),
            nav_return: Coordinate::General,
            followed_link: None,
            manual_scroll: false,
            manual_index: 0,
            manual_return: Coordinate::General,
            manual_open: Coordinate::Manual,
            modes_manual_return: (Coordinate::General, 0),
            search_in_manual: false,
            element_image_view: false,
            row_scroll: 0.0,
            video_request: None,
            video_open: None,
            sheets: crate::style::Sheets::default(),
            input_buffer: String::new(),
            cursor_position: 0,
            selection_anchor: None,
            input_prefix: String::new(),
            input_suffix: String::new(),
            input_is_password: false,
            password_revealed: false,
            insert_lines: Vec::new(),
            insert_lines_text: String::new(),
            field_view: crate::layout::FieldView::default(),
            field_is_tall: false,
            insert_goal: None,
            insert_session: None,
            compose: sicompass_sdk::provider::Completions::default(),
            field_stash: None,
            scroll_offset: 0,
            text_scroll_offset: 0,
            text_scroll_total_height: 0,
            text_scroll_viewport_h: 0,
            input_search_match_count: 0,
            input_search_current_match: 0,
            input_search_origin_cursor: 0,
            scroll_search_match_count: 0,
            scroll_search_current_match: 0,
            scroll_search_needs_position: false,
            scroll_search_snap: false,
            scroll_search_page: None,
            scroll_search_current_match_y: 0,
            dashboard_image_path: String::new(),
            dashboard_cell_size: (0, 0),
            dashboard_last_ctrl_c: 0,
            dashboard_has_caret: false,
            canvas: None,
            canvas_asked: false,
            key_repeat: false,
            last_keypress_time: 0,
            search_string: String::new(),
            search_origin_id: IdArray::new(),
            live_search: None,
            caret: crate::caret::CaretState::new(),
            clipboard: None,
            file_clipboard_path: String::new(),
            file_clipboard_is_cut: false,
            clipboard_more: Vec::new(),
            file_clipboard_more: Vec::new(),
            visual: None,
            job_message: String::new(),
            buffers: crate::buffers::Buffers::default(),
            needs_redraw: true,
            input_down: false,
            placeholder_insert_mode: false,
            window_height: WINDOW_HEIGHT as i32,
            cached_line_height: 20,
            cached_line_counts: Vec::new(),
            cached_row_heights: Vec::new(),
            cached_list_viewport_h: 0.0,
            scroll_offset_exact: false,
            current_element_x: 0.0,
            current_element_base_x: 0.0,
            current_element_y: 0.0,
            error_message: String::new(),
            notice_message: String::new(),
            last_spoken_notice: String::new(),
            last_spoken_error: String::new(),
            current_command: CommandPhase::None,
            provider_command_name: String::new(),
            palette_theme: PaletteTheme::Dark,
            pending_maximized: None,
            rebuild_font_renderer: false,
            pending_window_action: None,
            window_button_rects: [(0.0, 0.0, 0.0, 0.0); 3],
            window_button_hover: None,
            hit_map: crate::pointer::HitMap::default(),
            pointer: crate::pointer::PointerState::default(),
            window_is_maximized: false,
            current_save_path: String::new(),
            placeholder_cancel: None,
            pending_file_browser_save_as: false,
            pending_file_browser_open: false,
            save_as_source_root_idx: 0,
            save_as_return_id: IdArray::new(),
            save_folder_path: String::new(),
            session_view_return_id: None,
            trash_return: None,
            confirm: None,
            session_view_parent_label: None,
            session_view_row_id: None,
            current_uri: String::new(),
            pending_announcement: None,
            announcement_parity: false,
            keys_heard_by_screen_reader: Default::default(),
            typing_echo: Default::default(),
            typed_speech: None,
            typed_speech_seq: 0,
            privacy_blank: false,
            reduce_motion: false,
            motion: crate::motion::Motion::default(),
            line_numbers: LineNumbers::None,
            manual: ManualText::default(),
            modes_manual: MODES_MANUAL,
            meta_shown: false,
            single_page: false,
            launcher_mode: false,
            launcher_window: false,
            suspended: false,
            dismiss_requested: false,
            a11y_name: crate::icon::APP_ID.to_owned(),
            a11y_refocus_on_move: false,
            a11y_refocus_now: false,
            a11y_refocus_anchor: None,
            tabs: vec![TabSnapshot::nav_only(current_id_clone, String::new())],
            active_tab: 0,
            tab_timelines: vec![Timeline::new()],
            tab_mru: vec![0],
            tab_switcher_held: false,
            tab_overlay_return: Coordinate::General,
            pending_close_tab: None,
            close_confirm_switcher_return: None,
            goto_return: None,
            pending_close_busy: false,
            in_history_action: false,
            settings_queue: None,
            hooks: Box::new(crate::registry::NoHooks),
            app_update_pending: false,
        }
    }

    /// Borrow the active tab's timeline. Panics if `active_tab` is out of
    /// bounds — but the constructor and tab handlers maintain the invariant
    /// that `tab_timelines.len() == tabs.len() > 0`.
    pub fn active_timeline(&self) -> &Timeline {
        &self.tab_timelines[self.active_tab]
    }

    pub fn active_timeline_mut(&mut self) -> &mut Timeline {
        &mut self.tab_timelines[self.active_tab]
    }

    /// Detach the active tab's *content* providers/ffon (everything except the
    /// trailing shared settings provider) out of the live working set, leaving
    /// only settings in `self.providers`/`self.ffon`. Returns the detached
    /// content vectors so the caller can park them in a tab slot.
    pub fn detach_content(&mut self) -> (Vec<Box<dyn Provider>>, Vec<FfonElement>) {
        // Settings is always the last provider; keep it in place.
        let settings_p = self.providers.pop();
        let settings_f = self.ffon.pop();
        let content_p = std::mem::take(&mut self.providers);
        let content_f = std::mem::take(&mut self.ffon);
        if let Some(p) = settings_p {
            self.providers.push(p);
        }
        if let Some(f) = settings_f {
            self.ffon.push(f);
        }
        (content_p, content_f)
    }

    /// Inverse of [`detach_content`]: splice `content_p`/`content_f` back in
    /// front of the trailing shared settings provider, making them the live
    /// working set. Assumes `self.providers`/`self.ffon` currently hold only the
    /// settings provider (i.e. a prior `detach_content`).
    pub fn attach_content(
        &mut self,
        mut content_p: Vec<Box<dyn Provider>>,
        mut content_f: Vec<FfonElement>,
    ) {
        let settings_p = self.providers.pop();
        let settings_f = self.ffon.pop();
        if let Some(p) = settings_p {
            content_p.push(p);
        }
        if let Some(f) = settings_f {
            content_f.push(f);
        }
        self.providers = content_p;
        self.ffon = content_f;
    }

    /// Switch to the tab at `target`. Parks the active tab's content providers
    /// into its slot (saving its navigation) and swaps in the target tab's
    /// parked providers. No FFON rebuild is needed — each tab's provider
    /// instances retain their own live state. No-op if `target` is out of range
    /// or already active.
    /// Move `idx` to the front of the MRU order (most-recently-used). Called by
    /// user-driven tab switches so `tab_mru[0]` tracks the active tab. No-op for
    /// an out-of-range index.
    pub fn touch_mru(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.tab_mru.retain(|&x| x != idx);
        self.tab_mru.insert(0, idx);
    }

    /// Reset the MRU order to a default front-first sequence with `active` at
    /// the front, then `0..len` skipping `active`. Used when the tab set is
    /// rebuilt wholesale (cold-start restore), where no real visit history
    /// exists yet.
    pub fn reset_mru_default(&mut self, active: usize) {
        let mut mru = Vec::with_capacity(self.tabs.len());
        if active < self.tabs.len() {
            mru.push(active);
        }
        for i in 0..self.tabs.len() {
            if i != active {
                mru.push(i);
            }
        }
        self.tab_mru = mru;
    }

    pub fn switch_to_tab(&mut self, target: usize) {
        if target >= self.tabs.len() || target == self.active_tab {
            return;
        }
        let active = self.active_tab;
        // Save outgoing navigation, then park its content providers.
        self.tabs[active].current_id = self.current_id.clone();
        self.tabs[active].provider_path = active_provider_path(self);
        let (cp, cf) = self.detach_content();
        self.tabs[active].providers = cp;
        self.tabs[active].ffon = cf;
        self.park_active_mode();
        // Swap in the target tab's parked content. The pending shell-return row
        // belongs to the outgoing tab's tree, so it dies with the switch rather
        // than being consumed by an Escape over here.
        self.session_view_return_id = None;
        self.session_view_parent_label = None;
        self.session_view_row_id = None;
        self.active_tab = target;
        let cp = std::mem::take(&mut self.tabs[target].providers);
        let cf = std::mem::take(&mut self.tabs[target].ffon);
        self.attach_content(cp, cf);
        self.current_id = self.tabs[target].current_id.clone();
        self.list_index = self.current_id.last().unwrap_or(0);
        self.restore_shared_path();
        self.restore_active_mode();
    }

    /// Point the shared settings provider at the place the tab that just became active
    /// has in it. Every other provider is the tab's own and kept its path.
    pub(crate) fn restore_shared_path(&mut self) {
        let shared = self.providers.len().checked_sub(1);
        if shared.is_none() || self.current_id.get(0) != shared {
            return;
        }
        let path = self.tabs[self.active_tab].provider_path.clone();
        if let Some(p) = self.providers.last_mut()
            && !path.is_empty()
            && p.current_path() != path
        {
            p.set_current_path(&path);
        }
    }

    /// Store the active tab's mode in its snapshot, before it goes to the
    /// background. A dashboard's provider is not told to leave: a terminal keeps
    /// its full-screen program, the board its open card edit.
    pub fn park_active_mode(&mut self) {
        let a = self.active_tab;
        self.tabs[a].mode = Some(ParkedMode {
            coordinate: self.coordinate,
            previous_coordinate: self.previous_coordinate,
            dashboard_image_path: std::mem::take(&mut self.dashboard_image_path),
            trash_return: self.trash_return.take(),
        });
        self.reset_dashboard_session();
    }

    /// Bring back the mode of the tab that just became active. Its content must
    /// already be the live working set, because a tab at rest takes the label
    /// its current view calls for (`handlers::rest_coordinate`).
    pub fn restore_active_mode(&mut self) {
        let a = self.active_tab;
        match self.tabs[a].mode.take() {
            Some(m) => {
                self.coordinate = m.coordinate;
                self.previous_coordinate = m.previous_coordinate;
                self.dashboard_image_path = m.dashboard_image_path;
                self.trash_return = m.trash_return;
            }
            None => {
                self.trash_return = None;
                self.coordinate = crate::handlers::rest_coordinate(self);
                self.previous_coordinate = Coordinate::General;
                self.dashboard_image_path.clear();
            }
        }
        self.reset_dashboard_session();
    }

    /// Per-visit dashboard state: the cell size (so the next frame resizes the
    /// provider to this window) and a pending first Ctrl+C.
    fn reset_dashboard_session(&mut self) {
        self.dashboard_cell_size = (0, 0);
        self.dashboard_last_ctrl_c = 0;
        self.dashboard_has_caret = false;
        self.canvas = None;
        self.canvas_asked = false;
    }

    /// Rebuild the active tab's saved provider FFON tree (for the cold-start
    /// restore path, where providers were freshly instantiated and need their
    /// saved navigation re-grafted) and clamp `current_id` to what actually
    /// resolves. The active tab's providers must already be the live working
    /// set. Used by `apply_tabs_section` and `handle_tab_close`.
    pub fn load_active_tab(&mut self) {
        let provider_path = self.tabs[self.active_tab].provider_path.clone();
        let current_id = self.tabs[self.active_tab].current_id.clone();
        self.rebuild_and_clamp(&provider_path, current_id);
    }

    /// [`Self::rebuild_and_clamp`] for a background tab: walk its provider at
    /// `current_id[0]` back down to `provider_path` and leave the tab's cursor
    /// there. For a provider that was replaced while the tab was parked (a
    /// plugin reloaded after an update), whose new instance starts at its root.
    /// A switch to a tab does not rebuild anything, so without this the tab
    /// would come back with a cursor pointing into a tree that is gone.
    ///
    /// No-op for the active tab or an index out of range.
    pub fn rebuild_parked_tab(&mut self, tab: usize, provider_path: &str, current_id: IdArray) {
        if tab == self.active_tab || tab >= self.tabs.len() {
            return;
        }
        // `rebuild_and_clamp` works on the live set, so lend it the parked one
        // for the call. It touches nothing but the providers, their trees, the
        // cursor and the list index, which are all put back below.
        std::mem::swap(&mut self.providers, &mut self.tabs[tab].providers);
        std::mem::swap(&mut self.ffon, &mut self.tabs[tab].ffon);
        let active_id = std::mem::replace(&mut self.current_id, IdArray::new());
        let active_list_index = self.list_index;
        self.rebuild_and_clamp(provider_path, current_id);
        let tab_id = std::mem::replace(&mut self.current_id, active_id);
        self.list_index = active_list_index;
        std::mem::swap(&mut self.providers, &mut self.tabs[tab].providers);
        std::mem::swap(&mut self.ffon, &mut self.tabs[tab].ffon);

        let path = tab_id
            .get(0)
            .and_then(|i| self.tabs[tab].providers.get(i))
            .map(|p| p.current_path().to_owned())
            .unwrap_or_default();
        self.tabs[tab].current_id = tab_id;
        self.tabs[tab].provider_path = path;
    }

    /// Restore a tab by rebuilding the tree from the filesystem root to locate
    /// `path` by name, leaving the cursor inside it.
    ///
    /// Used for a terminal saved with a shell open. The shell level cannot come
    /// back, and the folder it was running in need not be anywhere in the tree
    /// the user browsed — a `cd` can jump clean across the filesystem — so the
    /// ordinary "descend the saved path" restore has nothing to work from.
    /// Landing inside the folder is what makes `:` after a restart reopen the
    /// shell in the directory it was left in.
    ///
    /// Falls back to [`Self::rebuild_and_clamp`] if the path cannot be walked,
    /// e.g. a directory removed between sessions.
    pub fn rebuild_on_path(&mut self, path: &str, current_id: IdArray) {
        self.current_id = current_id;
        if let Some(pi) = self.current_id.get(0)
            && pi < self.providers.len()
            && pi < self.ffon.len()
        {
            self.providers[pi].set_current_path(path);
            if crate::provider::rebuild_path_from_root(self) {
                self.list_index = self.current_id.last().unwrap_or(0);
                return;
            }
        }
        let id = self.current_id.clone();
        self.rebuild_and_clamp(path, id);
    }

    /// Deep-rebuild the provider tree at `provider_path` (if it differs from the
    /// provider's current path) and set `self.current_id` to `current_id`
    /// clamped to the rebuilt tree.
    pub fn rebuild_and_clamp(&mut self, provider_path: &str, current_id: IdArray) {
        // A program nobody went into in this tab has no rows yet (a plugin the app has
        // not started). On the list of programs it stays so, and starts where it starts
        // once the user goes in. Inside it the rows are needed, and come before its path
        // is looked at, which is only sure once it runs.
        if let Some(idx) = current_id.get(0) {
            if current_id.depth() >= 2 {
                crate::provider::fetch_empty_program(self, idx);
            } else if crate::provider::has_no_rows(self, idx) {
                self.list_index = idx;
                self.current_id = current_id;
                return;
            }
        }
        // Rebuild the saved provider's FFON tree at full depth so a deep
        // `current_id` still resolves into it (see `deep_rebuild_provider_tree`).
        let mut current_id = current_id;
        // How many segments of the path were levels to walk down, once walked.
        let mut path_levels = None;
        if let Some(provider_idx) = current_id.get(0)
            && provider_idx < self.providers.len()
            && provider_idx < self.ffon.len()
            && !provider_path.is_empty()
            && self.providers[provider_idx].current_path() != provider_path
        {
            let (rows, levels) =
                self.deep_rebuild_provider_tree(provider_idx, provider_path, current_id.depth());
            path_levels = levels;
            // Walk down by name, not by the saved row numbers. The descent
            // found each folder by its name; the saved numbers are where
            // those rows were when the tab was saved. A folder that gained
            // an entry before one on the path (a new dot-folder in the home
            // folder, a new checkout beside the project) shifts every number
            // below it, and the clamp would then pop the cursor back to that
            // folder, or all the way to "/".
            for (k, row) in rows.into_iter().enumerate() {
                current_id.set(1 + k, row);
            }
            // A cursor saved deeper than its path names levels for, where
            // path segments are levels. Configs written while a reloaded
            // plugin restarted at its root under a deep cursor have them.
            // The levels past the path's are not in the tree, and counting
            // them as levels the clamp drops would pop that many real
            // segments off the path below, leaving the provider folders
            // above the cursor. The path is the truth: keep its levels and
            // the row the cursor was on in the deepest.
            if let Some(levels) = levels
                && self.providers[provider_idx].path_is_filesystem()
            {
                while current_id.depth() > levels + 2 {
                    current_id.pop();
                }
            }
        }

        // Clamp the cursor position to the actual children count at the
        // restored path. Providers with ephemeral content (terminal
        // scrollback, chat backlog) often have fewer elements after restart
        // than when last saved, so a stale `current_id.last()` would point
        // past the end. Without this clamp, downstream code that propagates
        // `current_id.last()` into `list_index` (see view.rs after a tick)
        // would leave focus on a non-existent row.
        let restored_provider = current_id.get(0);
        let restored_depth = current_id.depth();
        // Pop trailing indices while the path no longer resolves through the
        // rebuilt FFON tree — handles providers whose tree shrinks at any
        // depth after restart, e.g. the webbrowser, which does not persist
        // its loaded page so a cursor saved inside the previous page tree
        // must collapse back onto the URL bar.
        //
        // A level that resolves but is *empty* is popped too. It would leave
        // the cursor on a list with no rows, which renders blank and announces
        // nothing — the user lands in a void with no way to tell where they
        // are. Popping puts them on the parent entry they were inside, which
        // is always a real, speakable row. The terminal reaches this every time
        // it is closed with a shell open: the shell view is not persisted, so
        // the saved cursor comes back pointing inside a folder that may have no
        // subfolders to list.
        while current_id.depth() > 0
            && sicompass_sdk::ffon::get_ffon_at_id(&self.ffon, &current_id)
                .is_none_or(|slice| slice.is_empty())
        {
            current_id.pop();
        }
        // Keep the provider path in step with the cursor. `deep_rebuild_provider_tree`
        // deliberately leaves it at the full saved path to match the *saved* depth,
        // so every level the clamp just dropped is a path segment with no level
        // left in the tree. Leaving them on desyncs the two: the next descent
        // pushes a segment that is already there, and the terminal would open a
        // shell in `…/workspace/workspace` — which does not exist, so the shell
        // falls back to the home directory.
        //
        // Only for providers whose path segments map one-to-one onto tree levels
        // (`path_is_filesystem`). Others build their path by other rules, and
        // popping it here would be guesswork: the webbrowser clears its segment
        // list in `set_current_path`, so `pop_path` there is a no-op, and the
        // email client's `pop_path` writes the open draft to IMAP.
        //
        // At depth <= 2 there is nothing to guess. The cursor is back on the
        // provider's own root listing, and `"/"` is the root every provider that
        // does not override `Provider::at_root` reports — the same value
        // `sync_inmemory_provider_path_to_cursor` derives for a depth-2 cursor
        // and `collapse_inactive_for_relocalize` resets to. Without this the
        // webbrowser, which does not persist its page so a restored cursor
        // always lands back on the URL bar, keeps the previous page's path:
        // `at_root()` stays false and the depth-2 parent line announces
        // "form_1" instead of "web browser". Keyed off the *final* cursor depth
        // rather than "the clamp popped something" — quitting while sitting on
        // the URL bar with a page open saves depth 2 with a stale path, which
        // `deep_rebuild_provider_tree` restores verbatim with nothing to pop.
        if let Some(pi) = restored_provider
            && pi < self.providers.len()
        {
            if self.providers[pi].path_is_filesystem() {
                for _ in 0..restored_depth.saturating_sub(current_id.depth()) {
                    self.providers[pi].pop_path();
                }
            } else if current_id.depth() <= 2 {
                self.providers[pi].set_current_path("/");
            } else if let Some(dropped) = path_levels
                .and_then(|n| n.checked_sub(current_id.depth() - 2))
                .filter(|n| *n > 0)
            {
                // Between the two: the walk down stopped part way, at a level that is
                // still loading (the Store's programs after a restart) or no longer
                // has the row. Every level above was fetched at its own prefix of the
                // path, so the prefix of the level the cursor is on is that level's
                // path, in the provider's words. Left at the full path, the next
                // refresh put the rows of the level below in this one's place, and
                // after Left this one's in the place of the level above.
                let mut kept = provider_path.trim_end_matches('/');
                for _ in 0..dropped {
                    kept = kept.rfind('/').map_or("", |i| &kept[..i]);
                }
                let kept = if kept.is_empty() { "/" } else { kept };
                self.providers[pi].set_current_path(kept);
            }
        }
        if let Some(parent_slice) = sicompass_sdk::ffon::get_ffon_at_id(&self.ffon, &current_id) {
            let last_idx = current_id.last().unwrap_or(0);
            let max_idx = parent_slice.len().saturating_sub(1);
            if last_idx > max_idx {
                current_id.set_last(max_idx);
            }
        }
        self.current_id = current_id;
        self.list_index = self.current_id.last().unwrap_or(0);
    }

    /// Rebuild a provider's FFON tree at full depth so a saved deep `current_id`
    /// resolves after a tab switch / app restart.
    ///
    /// Navigation is uniformly in-memory: each `Right` grafts a fetched level
    /// onto the Obj it descends into. Re-fetching only the deepest path would
    /// collapse every ancestor and clamp a deep `current_id` back to depth 2.
    ///
    /// `cursor_depth` (the saved `current_id` depth) tells us how many path
    /// segments were *navigated* — `current_id` depth 2 sits at the provider
    /// root, and each level beyond that is one navigated segment. The tree root
    /// is the path prefix above those navigated segments: this matters for the
    /// file browser, whose `current_path` is an absolute path rooted wherever
    /// the session started, not `"/"`. We fetch the root at that prefix and
    /// then graft each navigated segment's children onto the matching Obj
    /// (matched by the stripped display text of the key). If a segment cannot
    /// be matched the descent stops there; the `load_active_tab` clamp then
    /// trims `current_id` to the depth that was rebuilt.
    ///
    /// Returns the row each matched segment was found at, from the root
    /// down (`current_id[1 + k]` for segment `k`), and how many levels below
    /// its root the path names, `None` for a whole-tree provider.
    fn deep_rebuild_provider_tree(
        &mut self,
        provider_idx: usize,
        path: &str,
        cursor_depth: usize,
    ) -> (Vec<usize>, Option<usize>) {
        use sicompass_sdk::ffon::FfonElement;
        use sicompass_sdk::tags::strip_display;
        use std::path::PathBuf;

        // Whole-tree providers (currently `settings`) return their entire
        // navigable structure from a single `fetch()` regardless of
        // `current_path`. The per-segment re-fetch + graft pattern below
        // would replace each ancestor's children with the WHOLE top-level
        // tree (sections nested inside sections), so a deep cursor like
        // `[settings, sicompass_idx, language_radio_idx, option_idx]` would
        // resolve into a *sibling section* (e.g. email client) rather than
        // back into the language radio. Handle them specially: one fetch,
        // descend by key-match without re-fetching.
        if self.providers[provider_idx].name() == "settings" {
            let display_name = self.providers[provider_idx].display_name();
            self.providers[provider_idx].set_current_path(path);
            let root_children = self.providers[provider_idx].fetch();
            let mut root = FfonElement::new_obj(&display_name);
            if let Some(obj) = root.as_obj_mut() {
                for c in root_children {
                    obj.push(c);
                }
            }
            self.ffon[provider_idx] = root;
            return (Vec::new(), None);
        }

        // Filesystem providers (filebrowser, texteditor) use native paths —
        // on Windows those carry backslash separators and drive prefixes
        // (`C:\…`). Splitting them on `/` collapses the whole path into one
        // opaque segment and rebases the root to `"/"`, which on Windows is
        // the drive-list sentinel — every navigated tab restored on Windows
        // ended up showing `C:\, D:\` instead of its real directory. Route
        // those paths through `std::path::PathBuf` so file-name extraction
        // and joining stay platform-correct.
        let is_fs = self.providers[provider_idx].path_is_filesystem();
        let navigated_count = cursor_depth.saturating_sub(2);

        let (root_prefix, segments): (String, Vec<String>) = if is_fs {
            let mut buf = PathBuf::from(path);
            let mut leaf: Vec<String> = Vec::with_capacity(navigated_count);
            for _ in 0..navigated_count {
                let Some(name) = buf.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    break;
                };
                leaf.push(name);
                if !buf.pop() {
                    break;
                }
            }
            leaf.reverse();
            (buf.to_string_lossy().into_owned(), leaf)
        } else {
            let all: Vec<String> = path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            let n = navigated_count.min(all.len());
            let split = all.len() - n;
            let joined = all[..split].join("/");
            let root = if joined.is_empty() {
                "/".to_owned()
            } else {
                format!("/{joined}")
            };
            (root, all[split..].to_vec())
        };

        let display_name = self.providers[provider_idx].display_name().to_owned();

        // Fetch the children at the root prefix and at each navigated segment.
        let mut levels: Vec<Vec<FfonElement>> = Vec::with_capacity(segments.len() + 1);
        self.providers[provider_idx].set_current_path(&root_prefix);
        levels.push(self.providers[provider_idx].fetch());

        let mut indices: Vec<usize> = Vec::with_capacity(segments.len());
        let mut prefix = root_prefix.clone();
        for seg in &segments {
            let next_prefix = if is_fs {
                let mut buf = PathBuf::from(&prefix);
                buf.push(seg);
                buf.to_string_lossy().into_owned()
            } else if prefix == "/" {
                format!("/{seg}")
            } else {
                format!("{prefix}/{seg}")
            };
            // Move the provider down first, so it can name the row it was
            // descended through. A saved segment is the *provider's* word for
            // that row, and for a provider whose path is a set of opaque tokens
            // (notes' `n3`, the board's `c3`) it never equals the row's display
            // text — the descent stopped at the first level and the tab reopened
            // at the provider root. `fetch_subtree_parent_key` answers with the
            // row exactly as that provider renders it. Providers whose segments
            // *are* display text match on the first test and never reach it,
            // and one that does not implement it behaves as it always did.
            self.providers[provider_idx].set_current_path(&next_prefix);
            let parent_key = self.providers[provider_idx].fetch_subtree_parent_key();
            let matches_seg = |e: &FfonElement| {
                let Some(o) = e.as_obj() else {
                    return false;
                };
                strip_display(&o.key) == *seg
                    || parent_key
                        .as_ref()
                        .is_some_and(|k| strip_display(&o.key) == strip_display(k))
            };
            // By the id where that row has one: others may read the same.
            let parent_id = parent_key.as_deref().and_then(crate::provider::row_id);
            let has_parent_id = |e: &FfonElement| {
                e.as_obj()
                    .is_some_and(|o| crate::provider::row_id(&o.key) == parent_id)
            };
            let level = levels.last().unwrap();
            let by_id = parent_id
                .as_ref()
                .and_then(|_| level.iter().position(has_parent_id));
            let idx = match by_id.or_else(|| level.iter().position(matches_seg)) {
                Some(i) => i,
                None => break, // can't descend further — graft what matched
            };
            indices.push(idx);
            prefix = next_prefix;
            levels.push(self.providers[provider_idx].fetch());
        }

        // Graft each fetched child level onto its parent Obj, deepest first.
        let rows = indices.clone();
        for k in (0..indices.len()).rev() {
            let child_level = levels.pop().unwrap();
            if let FfonElement::Obj(o) = &mut levels[k][indices[k]] {
                o.children = child_level;
            }
        }
        let root_children = levels.pop().unwrap_or_default();

        let mut root = FfonElement::new_obj(&display_name);
        if let Some(obj) = root.as_obj_mut() {
            for c in root_children {
                obj.push(c);
            }
        }
        self.ffon[provider_idx] = root;

        // Live provider path = the full restored path, matching the deep cursor.
        self.providers[provider_idx].set_current_path(path);
        (rows, Some(segments.len()))
    }

    /// Set the screen-reader announcement to "tab N/M: <label>". Toggles the
    /// parity sentinel so back-to-back identical announcements still produce
    /// an AccessKit tree diff.
    pub fn speak_tab_change(&mut self, label: &str) {
        crate::shortcuts::register_translations();
        let mut args = sicompass_sdk::localize::Args::new();
        args.set("idx", (self.active_tab + 1) as i64);
        args.set("total", self.tabs.len() as i64);
        args.set("label", label.to_owned());
        let text = sicompass_sdk::localize::t_args("speak-tab-change", &args);
        // Fallback: if no translation is registered the message ID is
        // returned verbatim. Use the legacy English template in that case
        // so the screen reader still announces something readable.
        let text = if text == "speak-tab-change" {
            format!("tab {}/{}: {}", self.active_tab + 1, self.tabs.len(), label)
        } else {
            text
        };
        self.announcement_parity = !self.announcement_parity;
        let sentinel = if self.announcement_parity {
            "\u{200B}"
        } else {
            ""
        };
        self.pending_announcement = Some(format!("{text}{sentinel}"));
    }

    /// True while the text being edited must be hidden: a password field the
    /// embedder has not revealed. Everything that draws or speaks the buffer
    /// asks this; what keeps the secret safe (zeroizing, the `<password>`
    /// re-wrap) asks `input_is_password` instead.
    pub fn masks_input(&self) -> bool {
        self.input_is_password && !self.password_revealed
    }

    /// The screen reader is given the field being edited as a text field (see
    /// `accesskit_sdl`), and says moving and deleting in it by its own settings. The app then
    /// says neither, and of what is typed only what the screen reader leaves out
    /// (`typing_echo`). Only where the screen reader hears the
    /// keyboard, since it tells what happened by the key it heard, and never for a hidden
    /// password, whose text it is not given.
    pub fn screen_reader_reads_field(&self) -> bool {
        matches!(
            self.coordinate,
            Coordinate::Insert | Coordinate::Normal | Coordinate::Visual
        ) && !self.masks_input()
            && self
                .keys_heard_by_screen_reader
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Set the screen-reader announcement to the current coordinate's spoken
    /// name, optionally suffixed with a context string.
    ///
    /// Mirrors `accesskitSpeakModeChange` from the C source. The announcement
    /// persists in `pending_announcement` until the next call overwrites it —
    /// the main loop no longer clears it per-frame.
    ///
    /// `announcement_parity` is toggled on every call so that identical
    /// consecutive announcements still produce an AccessKit tree diff (a
    /// zero-width space is appended when parity is true — screen readers
    /// universally ignore it in speech output).
    pub fn speak_mode_change(&mut self, context: Option<String>) {
        let mode = self.mode_display_label();
        // A field it reads holds the context already.
        let context = context.filter(|_| !self.screen_reader_reads_field());
        // Never speak a password field's value: mask the spoken context so the
        // screen reader announces asterisks, not the secret.
        let context = match context {
            Some(ctx) if self.masks_input() => Some(sicompass_sdk::tags::mask_password(&ctx)),
            other => other,
        };
        let text = match context {
            Some(ctx) if !ctx.is_empty() => format!("{mode} - {ctx}"),
            _ => mode,
        };
        self.announcement_parity = !self.announcement_parity;
        let sentinel = if self.announcement_parity {
            "\u{200B}"
        } else {
            ""
        };
        self.pending_announcement = Some(format!("{text}{sentinel}"));
    }

    /// Announce a UI language switch via the live region, resolved in the
    /// now-active locale so the screen reader re-reads in the new voice. This is
    /// necessary because the language radio shows each option's *native* name
    /// regardless of locale, so the focused control's text does not change on a
    /// switch and would not, on its own, prompt a re-read. Toggles
    /// `announcement_parity` so a repeat switch still produces a tree diff.
    pub fn speak_language_change(&mut self) {
        crate::shortcuts::register_translations();
        let resolved = sicompass_sdk::localize::t("speak-language-change");
        // Fall back to a readable English literal if no bundle is registered.
        let text = if resolved == "speak-language-change" {
            "language changed".to_owned()
        } else {
            resolved
        };
        self.announcement_parity = !self.announcement_parity;
        let sentinel = if self.announcement_parity {
            "\u{200B}"
        } else {
            ""
        };
        self.pending_announcement = Some(format!("{text}{sentinel}"));
    }

    /// Announce a line a provider asked for, via the live region.
    ///
    /// Drained from the **active** provider's `take_announcement()` every frame.
    /// It exists for the interactive dashboard, where the provider owns its own
    /// cursor and the app forwards every keystroke without interpreting it —
    /// `speak_current_element` has no list item to read there, and
    /// `announce_error_if_new` would paint routine cursor movement onto the
    /// error line.
    ///
    /// Toggles `announcement_parity` like every other `speak_*` helper, so two
    /// identical consecutive announcements still produce an AccessKit tree diff
    /// and the second is actually spoken.
    pub fn announce_provider_line(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.announcement_parity = !self.announcement_parity;
        let sentinel = if self.announcement_parity {
            "\u{200B}"
        } else {
            ""
        };
        self.pending_announcement = Some(format!("{text}{sentinel}"));
    }

    /// True exactly once: on the first cursor move (or mode change) after
    /// [`a11y_refocus_on_move`](Self::a11y_refocus_on_move) was set, which the
    /// render loop answers with a window focus toggle. The first call after
    /// arming only records where the cursor is.
    pub fn take_refocus_after_move(&mut self) -> bool {
        if std::mem::take(&mut self.a11y_refocus_now) {
            // The screen reader is known to be listening: now, not on a move.
            self.a11y_refocus_on_move = false;
            self.a11y_refocus_anchor = None;
            return true;
        }
        if !self.a11y_refocus_on_move {
            self.a11y_refocus_anchor = None;
            return false;
        }
        let here = (self.current_id.clone(), self.coordinate);
        match &self.a11y_refocus_anchor {
            None => {
                self.a11y_refocus_anchor = Some(here);
                false
            }
            Some(anchor) if *anchor == here => false,
            Some(_) => {
                self.a11y_refocus_on_move = false;
                self.a11y_refocus_anchor = None;
                true
            }
        }
    }

    /// If `error_message` holds a new error, announce it via the live region.
    /// Called once per render frame so any error reaching the header is spoken
    /// exactly once, regardless of which code path set it. Clears the tracker
    /// when the error clears, so the same text spoken again is re-announced.
    /// Toggles `announcement_parity` so a repeat still produces a tree diff.
    pub fn announce_error_if_new(&mut self) {
        // A notice is spoken once, when it appears or changes, and not again
        // each time an error in front of it clears.
        // A notice that appears behind an error waits until the error clears.
        let message = if !self.error_message.is_empty() {
            self.error_message.clone()
        } else if self.notice_message != self.last_spoken_notice {
            self.last_spoken_notice = self.notice_message.clone();
            if self.notice_message.is_empty() {
                self.last_spoken_error.clear();
                return;
            }
            self.notice_message.clone()
        } else {
            self.last_spoken_error.clear();
            return;
        };
        if message == self.last_spoken_error {
            return;
        }
        self.last_spoken_error = message.clone();
        self.announcement_parity = !self.announcement_parity;
        let sentinel = if self.announcement_parity {
            "\u{200B}"
        } else {
            ""
        };
        self.pending_announcement = Some(format!("{message}{sentinel}"));
    }

    /// What the header shows after its title: the error when there is one,
    /// else how far a file job is, else the standing notice (see `notice_message`).
    pub fn header_message(&self) -> &str {
        if !self.error_message.is_empty() {
            &self.error_message
        } else if !self.job_message.is_empty() {
            &self.job_message
        } else {
            &self.notice_message
        }
    }

    /// The colour of [`Self::header_message`]: how far a job is, is no error.
    pub(crate) fn header_message_color(&self, p: &ColorPalette) -> u32 {
        if self.error_message.is_empty() && !self.job_message.is_empty() {
            p.text
        } else {
            p.error
        }
    }

    /// Set the pending screen-reader announcement to the currently selected
    /// list item's spoken label. Used by filter modes (search/command/extended
    /// search) after any action that changes which item is selected — mode
    /// entry, typing, backspace, up/down/page/ctrl-home/ctrl-end navigation.
    ///
    /// Mirrors `accesskitSpeakCurrentElement` in C. No-op if the list is empty.
    /// Toggles `announcement_parity` so back-to-back identical items still
    /// produce an AccessKit tree diff.
    /// What was typed into a search goes in front of the row it landed on, in the row's own
    /// speech. Speaking the row cuts off anything said before it, the screen reader's echo of
    /// the key included, so the two have to be one thing. Nothing to land on leaves the key
    /// to whoever says keys.
    pub fn speak_typed_then_element(&mut self, typed: &str) {
        if self.current_list_item().is_some() || self.search_found_nothing() {
            self.typed_speech_seq += 1;
            self.typed_speech = Some(typed.to_owned());
        } else {
            self.typed_speech = None;
            crate::handlers::announce_typed_text(self, typed);
        }
    }

    pub fn speak_current_element(&mut self) {
        let Some(item) = self.current_list_item() else {
            return;
        };
        let text = crate::accesskit_sdl::label_to_speech(&item.label);
        self.announcement_parity = !self.announcement_parity;
        let sentinel = if self.announcement_parity {
            "\u{200B}"
        } else {
            ""
        };
        self.pending_announcement = Some(format!("{text}{sentinel}"));
    }

    /// User-facing mode label for the header and the spoken mode change. Identical to [`Coordinate::display_label`] except for the one
    /// thing that reuses `Coordinate::Command` machinery without being a colon
    /// command palette: the window-controls palette (`c`), reported as
    /// "controls". It is keyed off `CommandPhase` rather than the coordinate, so
    /// the ordinary palette (`CommandPhase::None`) is unaffected.
    ///
    /// The second colon layer used to need a branch here too, for the same
    /// reason — the *same* key opens it and the ordinary palette depending on
    /// what is on screen, so without a distinct label there is no way to tell by
    /// ear which one answered. It now has its own coordinate
    /// (`Coordinate::SecondCommand`) and so needs no special case. The header and
    /// the Ctrl+W focus announcement both route through here.
    pub(crate) fn mode_display_label(&self) -> String {
        if self.coordinate == Coordinate::Command && self.current_command == CommandPhase::Controls
        {
            crate::shortcuts::register_translations();
            let resolved = sicompass_sdk::localize::t("mode-controls");
            return if resolved == "mode-controls" {
                "controls mode".to_owned()
            } else {
                resolved
            };
        }
        if self.insert_scrolls() {
            crate::shortcuts::register_translations();
            let resolved = sicompass_sdk::localize::t("mode-insert-scroll");
            return if resolved == "mode-insert-scroll" {
                "insert scroll mode".to_owned()
            } else {
                resolved
            };
        }
        self.coordinate.display_label()
    }

    /// Insert scroll mode: a field taller than the list's area is being edited, so its
    /// text scrolls inside its row. A mode by name only: the keys are insert mode's.
    pub fn insert_scrolls(&self) -> bool {
        self.coordinate == Coordinate::Insert && self.field_is_tall
    }

    /// The id of the mode in the locale files ([`Coordinate::id`]), the modes by name only
    /// included. What the modes manual opens on.
    pub fn mode_id(&self) -> &'static str {
        if self.insert_scrolls() {
            "insert-scroll"
        } else {
            self.coordinate.id()
        }
    }

    /// Whether the cursor's row was taller than the list's area on the last frame, in
    /// whole lines. False when that frame drew another list.
    pub(crate) fn cursor_row_is_tall(&self) -> bool {
        let lh = self.cached_line_height.max(1) as f32;
        self.cached_row_heights.len() == self.active_list_len()
            && self.cached_list_viewport_h > 0.0
            && self
                .cached_row_heights
                .get(self.list_index)
                .is_some_and(|h| (h / lh).floor() > (self.cached_list_viewport_h / lh).round())
    }

    /// The header status line: spoken mode name, layer depth, and 1-based
    /// position within the active list. Shared by the renderer
    /// (`view::build_header_text`) and `speak_focus_position`.
    ///
    /// Public for the same reason `speak_focus_position` is: it is one of the two
    /// surfaces that report the current mode, and the integration tests assert
    /// that the two agree.
    pub fn header_text(&self) -> String {
        let mode = self.mode_display_label();
        let depth = self.current_id.depth().saturating_sub(1);
        let last_id = self.current_id.last().unwrap_or(0);
        let total = self.active_list_len();
        // Nothing found has no position to report: the cursor id still names a row that is
        // not on screen.
        let position = if self.search_found_nothing() {
            0
        } else if !crate::handlers::list_row_is_cursor_id(self)
            || self.coordinate == Coordinate::VisualList
        {
            // Its rows are not the level's, which the cursor id stays on, or a search can
            // still narrow them.
            self.list_index + 1
        } else {
            // A hidden meta is in the level and not on screen.
            crate::meta::row_of(self, last_id).unwrap_or(0) + 1
        };
        format!("{mode}, layer: {depth} list: {position}/{total}")
    }

    /// The name of the program the cursor is in, or on in the list of programs.
    pub(crate) fn program_name(&self) -> Option<String> {
        let provider = self.providers.get(self.current_id.get(0)?)?;
        Some(provider.display_name()).filter(|name| !name.is_empty())
    }

    /// The shallowest depth the cursor's list can be at: 1, the list of
    /// providers, or 2, the provider's own page, when the window is a
    /// [`single_page`](Self::single_page). No parent line is drawn at it, and
    /// nothing climbs above it.
    pub fn top_depth(&self) -> usize {
        if self.single_page { 2 } else { 1 }
    }

    /// The Ctrl+F-style absolute breadcrumb path to the current focus, e.g.
    /// "Files > home > projects > main.rs". Empty at a provider root (depth 0/1
    /// with no descended segment). Uses the same builder the tab switcher and
    /// extended search render with, so the spoken path matches what is shown.
    pub(crate) fn focus_path(&self) -> String {
        let mut path = crate::list::tab_breadcrumb(&self.ffon, &self.current_id);
        // A single page leaves its provider's name out: it is not a place the
        // user can reach.
        if self.single_page
            && let Some(FfonElement::Obj(root)) =
                self.current_id.get(0).and_then(|i| self.ffon.get(i))
        {
            let name = sicompass_sdk::tags::strip_display(&root.key);
            let name = name.trim();
            if let Some(rest) = path.strip_prefix(&format!("{name} > ")) {
                path = rest.to_owned();
            } else if path == name {
                path.clear();
            }
        }
        if self.sheets.markup_here() {
            sicompass_sdk::markup::plain(&path)
        } else {
            path
        }
    }

    /// Announce the position of the focus: the header line followed by the
    /// breadcrumb path to where the cursor is. Bound to Ctrl+W (whereami) in
    /// every mode. Toggles `announcement_parity` like the other `speak_*`
    /// helpers so a repeat press still produces an AccessKit tree diff.
    pub fn speak_focus_position(&mut self) {
        let header = self.header_text();
        let path = self.focus_path();
        let mut text = if path.is_empty() {
            header
        } else {
            format!("{header}, {path}")
        };
        if let Some(count) = crate::visual::spoken_count(self) {
            text.push_str(&format!(", {count}"));
        }
        // The same back arrow the parent line draws and entering a list says.
        if crate::handlers::left_leaves_this_list(self) {
            let parent = crate::list::parent_line_text(self);
            if !parent.is_empty() {
                text.push_str(&format!(", la, {parent}"));
            }
        }
        self.announcement_parity = !self.announcement_parity;
        let sentinel = if self.announcement_parity {
            "\u{200B}"
        } else {
            ""
        };
        self.pending_announcement = Some(format!("{text}{sentinel}"));
    }

    /// Return the active color palette.
    pub fn palette(&self) -> &'static ColorPalette {
        match self.palette_theme {
            PaletteTheme::Dark => &PALETTE_DARK,
            PaletteTheme::Light => &PALETTE_LIGHT,
        }
    }

    // ---- List helpers ------------------------------------------------------

    /// A search with text in it that matched nothing.
    ///
    /// An empty `filtered_list_indices` means no filter, and also a filter matching nothing.
    /// In a search those must differ: showing the whole list for a word it does not hold
    /// reads as if every row matched. Palettes decide this for themselves.
    pub fn search_found_nothing(&self) -> bool {
        if !self.filtered_list_indices.is_empty() {
            return false;
        }
        match self.coordinate.base() {
            Coordinate::SimpleSearch | Coordinate::VisualList => !self.search_string.is_empty(),
            Coordinate::ExtendedSearch => !self.input_buffer.is_empty(),
            // The typed filter over the keys, the cuts and copies, and the tabs.
            Coordinate::Meta | Coordinate::Paste | Coordinate::TabSwitcher => {
                !self.input_buffer.is_empty()
            }
            // A line being written filters like a search (`list::filter_compose`).
            Coordinate::Command if self.current_command == CommandPhase::Compose => {
                !self.input_buffer.is_empty()
            }
            _ => false,
        }
    }

    /// Number of items in the currently active list (filtered or total).
    pub fn active_list_len(&self) -> usize {
        if self.search_found_nothing() {
            0
        } else if self.filtered_list_indices.is_empty() {
            self.total_list.len()
        } else {
            self.filtered_list_indices.len()
        }
    }

    /// Currently selected item.
    pub fn current_list_item(&self) -> Option<&RenderListItem> {
        if self.search_found_nothing() {
            None
        } else if self.filtered_list_indices.is_empty() {
            self.total_list.get(self.list_index)
        } else {
            let raw_idx = *self.filtered_list_indices.get(self.list_index)?;
            self.total_list.get(raw_idx)
        }
    }

    /// Id of the currently selected item.
    pub fn current_list_item_id(&self) -> Option<IdArray> {
        self.current_list_item().map(|item| item.id.clone())
    }

    /// Update `current_id.last()` to match the selected list item.
    pub fn sync_current_id_from_list(&mut self) {
        // The manual's lines are not elements of the tree, so the cursor id stays where it was.
        if self.search_in_manual {
            return;
        }
        // Nor is a row a Ctrl+F walk found: its id names no element.
        if let Some(item_id) = self.current_list_item_id()
            && let Some(last_idx) = item_id.last()
            && last_idx != crate::live_search::NOT_IN_TREE
        {
            self.current_id.set_last(last_idx);
        }
    }

    /// Move `list_index` to the row that displays `current_id` — the inverse of
    /// [`Self::sync_current_id_from_list`].
    ///
    /// Filter-aware, so it stays correct when `total_list` is a subset of the
    /// layer (the Ctrl+O open dialog hides non-`.json` files). Where the list
    /// is 1:1 with the raw indices this is identical to assigning
    /// `current_id.last()` clamped to the list length.
    pub fn sync_list_index_from_current_id(&mut self) {
        let raw = self.current_id.last();
        let pos = if self.filtered_list_indices.is_empty() {
            // Where the row is unless more than the meta is left out, without a walk
            // through a list that can be very long.
            let at = raw.and_then(|at| crate::meta::row_of(self, at));
            at.filter(|&at| {
                self.total_list
                    .get(at)
                    .is_some_and(|it| it.id.last() == raw)
            })
            .or_else(|| self.total_list.iter().position(|it| it.id.last() == raw))
        } else {
            self.filtered_list_indices
                .iter()
                .position(|&i| self.total_list.get(i).and_then(|it| it.id.last()) == raw)
        };
        self.list_index = pos.unwrap_or_else(|| {
            raw.unwrap_or(0)
                .min(self.active_list_len().saturating_sub(1))
        });
    }
}

impl Default for AppRenderer {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// AppState
// ---------------------------------------------------------------------------

/// Owns the SDL3 window, Vulkan context, and application renderer state.
pub struct AppState {
    // ---- SDL ----------------------------------------------------------------
    /// Keep the SDL context alive for the duration of the app.
    pub(crate) _sdl: sdl3::Sdl,
    /// Keep the video subsystem alive; window is derived from it.
    pub(crate) _video: sdl3::VideoSubsystem,
    pub window: sdl3::video::Window,
    pub event_pump: sdl3::EventPump,

    // ---- Vulkan core --------------------------------------------------------
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    /// `None` when the driver does not expose `VK_EXT_debug_utils`, which is
    /// the normal case on macOS, where MoltenVK is loaded as the driver rather
    /// than through the loader and so offers no layers or debug extensions.
    #[cfg(debug_assertions)]
    pub debug: Option<(
        ash::ext::debug_utils::Instance,
        ash::vk::DebugUtilsMessengerEXT,
    )>,
    pub surface_loader: ash::khr::surface::Instance,
    pub surface: ash::vk::SurfaceKHR,
    pub physical_device: ash::vk::PhysicalDevice,
    pub device: ash::Device,
    pub graphics_queue: ash::vk::Queue,
    pub present_queue: ash::vk::Queue,
    pub graphics_family: u32,
    pub present_family: u32,

    // ---- Swapchain ----------------------------------------------------------
    pub swapchain_loader: ash::khr::swapchain::Device,
    pub swapchain: ash::vk::SwapchainKHR,
    pub swapchain_images: Vec<ash::vk::Image>,
    pub swapchain_format: ash::vk::Format,
    pub swapchain_extent: ash::vk::Extent2D,
    pub swapchain_image_views: Vec<ash::vk::ImageView>,

    // ---- Render pass + framebuffers -----------------------------------------
    pub render_pass: ash::vk::RenderPass,
    pub framebuffers: Vec<ash::vk::Framebuffer>,

    // ---- Command recording --------------------------------------------------
    pub command_pool: ash::vk::CommandPool,
    pub command_buffers: Vec<ash::vk::CommandBuffer>,

    // ---- Synchronisation ----------------------------------------------------
    pub image_available: [ash::vk::Semaphore; MAX_FRAMES_IN_FLIGHT],
    /// One per swapchain image, not per frame in flight: the present engine
    /// holds a render-finished semaphore until that *image* is re-acquired,
    /// so indexing it by frame reuses one still pending when there are more
    /// images than frames (VUID-vkQueueSubmit-pSignalSemaphores-00067).
    /// Rebuilt by `recreate_swapchain` whenever the image count can change.
    pub render_finished: Vec<ash::vk::Semaphore>,
    pub in_flight: [ash::vk::Fence; MAX_FRAMES_IN_FLIGHT],
    pub current_frame: usize,

    // ---- App render state ---------------------------------------------------
    pub framebuffer_resized: bool,
    pub running: bool,
    /// RGBA clear colour (background). Set from active palette.
    pub clear_color: [f32; 4],

    // ---- Application renderer (providers, FFON, navigation) ----------------
    pub renderer: AppRenderer,

    // ---- Rendering sub-systems (Phase 5) -----------------------------------
    pub font_renderer: Option<crate::text::FontRenderer>,
    pub rect_renderer: Option<crate::rectangle::RectangleRenderer>,
    pub image_renderer: Option<crate::image::ImageRenderer>,
    /// Where this frame's layers begin, see [`crate::render::begin_layer`]. Empty for a
    /// frame of one layer, which is most of them.
    pub layers: Vec<crate::render::LayerMark>,
    /// The video open in the big view, if any.
    pub video: Option<crate::video::Active>,

    // ---- Accessibility -----------------------------------------------------
    pub accesskit_adapter: Option<crate::accesskit_sdl::AccessKitAdapter>,

    // ---- Startup guard -----------------------------------------------------
    /// Set to `true` once the initial `pending_maximized` has been applied.
    /// Window Maximized/Restored events are ignored until then to prevent the
    /// startup race where SDL fires a Restored event before the window is
    /// maximized, which would write `maximized: false` to settings.json.
    pub maximized_ready: bool,

    // ---- Custom titlebar hit-test ------------------------------------------
    /// Current window size in logical points `(width, height)`, shared with the
    /// `set_hit_test` callback (which is `'static` and gets no window handle).
    /// The main loop writes the new size on every resize so the draggable strip
    /// and resize borders track the window.
    pub hit_test_win_pt:
        std::sync::Arc<(std::sync::atomic::AtomicI32, std::sync::atomic::AtomicI32)>,
    /// The draggable strip's height in logical points, which the view keeps at
    /// the header line's, so the strip never covers the parent line, which the
    /// mouse clicks. Zero while the header is itself a click (a full-screen
    /// view's, which leaves it).
    pub hit_test_drag_h_pt: std::sync::Arc<std::sync::atomic::AtomicI32>,
    /// The titlebar buttons' height in logical points (`f32` bits), the header
    /// line's, written by the view each frame. The callback lays the buttons out
    /// with the very value they were drawn with, so a click on a drawn button is
    /// never taken for a drag.
    pub hit_test_button_h_pt: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl AppState {
    /// Window, Vulkan, fonts, rectangles, images, AccessKit — everything up to
    /// but not including "what goes in it".
    ///
    /// Both constructors below are this plus a way of filling the renderer.
    pub fn init_stack(cfg: &AppConfig) -> Result<Self, SiError> {
        let mut state = render::build_app_with(cfg)?;

        // Effective DPI: the display's own scale times the interface scale.
        let content_scale = state
            .window
            .get_display()
            .and_then(|d| d.get_content_scale())
            .unwrap_or(1.0);
        let effective_dpi = (96.0_f32 * content_scale * cfg.font_scale)
            .round()
            .max(48.0) as u32;

        // Initialise rendering sub-systems
        unsafe {
            let fr = crate::text::FontRenderer::new(
                &state.device,
                &state.instance,
                state.physical_device,
                state.command_pool,
                state.graphics_queue,
                state.render_pass,
                effective_dpi,
            )?;
            state.font_renderer = Some(fr);

            let rr = crate::rectangle::RectangleRenderer::new(
                &state.device,
                &state.instance,
                state.physical_device,
                state.render_pass,
            )?;
            state.rect_renderer = Some(rr);

            let ir = crate::image::ImageRenderer::new(
                &state.device,
                &state.instance,
                state.physical_device,
                state.command_pool,
                state.graphics_queue,
                state.render_pass,
            )?;
            state.image_renderer = Some(ir);
        }

        // Initialise accessibility adapter (no-op if no AT is active)
        // Before the adapter, whose first tree names the window.
        state.renderer.a11y_name = cfg.app_id.clone();
        state.accesskit_adapter =
            crate::accesskit_sdl::AccessKitAdapter::new(&state.window, &state.renderer);

        Ok(state)
    }

    /// The same stack, filled with providers the caller supplies.
    ///
    /// Deliberately touches no settings file, restores no tabs and runs no
    /// first-run check: an embedder that brings its own providers owns its own
    /// persistence. The login greeter is the caller this exists for.
    pub fn with_providers(
        cfg: &AppConfig,
        providers: Vec<Box<dyn sicompass_sdk::provider::Provider>>,
        hooks: Box<dyn crate::registry::HostHooks>,
    ) -> Result<Self, SiError> {
        let mut state = Self::init_stack(cfg)?;
        state
            .renderer
            .sheets
            .set_user(hooks.user_stylesheet().as_deref());
        state.renderer.meta_shown = hooks.read_meta_shown();
        state.renderer.hooks = hooks;
        for p in providers {
            crate::registry::register_provider(&mut state.renderer, p);
        }
        crate::list::create_list_current_layer(&mut state.renderer);
        Ok(state)
    }

    /// Run the main event loop until the window is closed.
    pub fn run(&mut self) {
        view::main_loop(self);
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        render::cleanup(self);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Serializes the unit tests that set the process-global Fluent localizer to English
/// or read it.
///
/// `localize::set_locale` is process-wide and cargo runs a crate's tests in
/// parallel threads of **one** process, so a test switching to `nl-BE` would be
/// visible to every other test, and most of those read a text without taking this.
/// So a test that switches to another language does not go here: it goes in
/// `tests/languages.rs`, which is a process of its own and checks that.
///
/// Poison is deliberately ignored: a panicking test has already failed, and
/// letting it poison the mutex would fail every later locale test too and bury
/// the real one.
#[cfg(test)]
pub(crate) fn locale_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Async undo/redo: checked-out providers
// ---------------------------------------------------------------------------

/// A provider that has been moved out for an in-flight async undo/redo.
pub struct PendingProviderOp {
    /// Slot in `AppRenderer::providers` the provider came from.
    pub idx: usize,
    /// Whether this was an undo (false = redo), for the completion message.
    pub is_undo: bool,
    /// Display name captured before check-out, for the completion message.
    pub provider_name: String,
    /// Delivers the provider back, with whatever error it reported.
    pub rx: std::sync::mpsc::Receiver<(Box<dyn Provider>, String)>,
}

/// Stands in for a provider while its undo/redo is running.
///
/// Only `name` and `fetch` are required by the trait; every other method keeps
/// its default, which is exactly the inert behaviour wanted here.
pub struct PlaceholderProvider {
    name: String,
    display: String,
}

impl PlaceholderProvider {
    pub fn new(name: &str, display: &str) -> Self {
        PlaceholderProvider {
            name: name.to_owned(),
            display: display.to_owned(),
        }
    }
}

#[async_trait::async_trait]
impl Provider for PlaceholderProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn display_name(&self) -> String {
        self.display.clone()
    }

    fn fetch(&mut self) -> Vec<FfonElement> {
        vec![FfonElement::new_str("Working…".to_owned())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    // English only: a test that switches the language goes in `tests/languages.rs`.
    fn locale_test_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::app_state::locale_test_lock()
    }

    // --- Restoring a tab ---

    /// A list that is loaded in the background: one line until it is there. Its levels
    /// are `/list` and `/list/entry`, and every row says which level it is of.
    struct Loads {
        path: String,
        loaded: bool,
    }
    impl Provider for Loads {
        fn name(&self) -> &str {
            "loads"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            match self.path.as_str() {
                "/" => vec![FfonElement::new_obj("list")],
                _ if !self.loaded => vec![FfonElement::new_str("loading")],
                "/list" => vec![FfonElement::new_obj("other"), FfonElement::new_obj("entry")],
                _ => vec![
                    FfonElement::new_str("inside"),
                    FfonElement::new_str("inside"),
                ],
            }
        }
        fn push_path(&mut self, s: &str) {
            self.path = format!("{}/{s}", self.path.trim_end_matches('/'));
        }
        fn pop_path(&mut self) {
            let i = self.path.rfind('/').unwrap_or(0);
            self.path.truncate(i.max(1));
        }
        fn current_path(&self) -> &str {
            &self.path
        }
        fn set_current_path(&mut self, path: &str) {
            self.path = path.to_owned();
        }
    }

    /// A tab saved inside an entry of a list that is still loading when it is restored.
    /// The cursor stops at the loading line, and so must the path: left inside the entry,
    /// the entry's rows took the place of the list once it was there.
    #[test]
    fn a_restore_that_stops_at_a_loading_list_leaves_the_path_there() {
        let mut r = AppRenderer::new();
        let path = "/".to_owned();
        let loads = Loads {
            path,
            loaded: false,
        };
        crate::registry::register_provider(&mut r, Box::new(loads));
        let mut saved = IdArray::new();
        for i in [0, 0, 1, 1] {
            saved.push(i);
        }
        r.rebuild_and_clamp("/list/entry", saved.clone());
        assert_eq!(r.current_id.as_slice(), &[0, 0, 0]);
        assert_eq!(r.providers[0].current_path(), "/list");

        // Loaded in time, it goes all the way in, as before.
        let path = "/".to_owned();
        r.providers[0] = Box::new(Loads { path, loaded: true });
        r.rebuild_and_clamp("/list/entry", saved);
        assert_eq!(r.current_id.as_slice(), &[0, 0, 1, 1]);
        assert_eq!(r.providers[0].current_path(), "/list/entry");
    }

    /// A tab saved on the first level of a program nobody went into yet in this run: the
    /// path is where the program starts, so nothing but the empty row says it is not there.
    #[test]
    fn a_restore_into_a_program_with_no_rows_yet_fetches_them() {
        let mut r = AppRenderer::new();
        r.providers.push(Box::new(Loads {
            path: "/".to_owned(),
            loaded: true,
        }));
        r.ffon.push(FfonElement::new_obj("loads"));
        let mut saved = IdArray::new();
        saved.push(0);

        // On the list of programs: it is not gone into.
        r.rebuild_and_clamp("/list", saved.clone());
        assert_eq!(r.current_id.as_slice(), &[0]);
        assert!(r.ffon[0].as_obj().unwrap().children.is_empty());

        saved.push(0);
        r.rebuild_and_clamp("/", saved);
        assert_eq!(r.current_id.as_slice(), &[0, 0], "still in the program");
        assert_eq!(r.ffon[0].as_obj().unwrap().children.len(), 1);
    }

    // --- Custom titlebar button geometry ---

    #[test]
    fn window_buttons_right_aligned_by_default() {
        let rects = window_button_rects(1000.0, false, WINDOW_BUTTON_H);
        // Three buttons flush to the right edge, in min/max/close order.
        let strip = WINDOW_BUTTON_W * 3.0;
        assert_eq!(rects[0].0, 1000.0 - strip);
        assert_eq!(rects[1].0, 1000.0 - strip + WINDOW_BUTTON_W);
        assert_eq!(rects[2].0, 1000.0 - WINDOW_BUTTON_W);
        // Rightmost button ends at the window edge.
        assert_eq!(rects[2].0 + rects[2].2, 1000.0);
        for r in &rects {
            assert_eq!(r.1, 0.0);
            assert_eq!(r.2, WINDOW_BUTTON_W);
            assert_eq!(r.3, WINDOW_BUTTON_H);
        }
    }

    #[test]
    fn window_buttons_left_aligned_on_mac_layout() {
        let rects = window_button_rects(1000.0, true, WINDOW_BUTTON_H);
        assert_eq!(rects[0].0, 0.0);
        assert_eq!(rects[1].0, WINDOW_BUTTON_W);
        assert_eq!(rects[2].0, WINDOW_BUTTON_W * 2.0);
    }

    #[test]
    fn window_buttons_follow_the_header_height() {
        // A small font scale makes a short header: the buttons shrink with it,
        // keeping their shape, so they never hang below the header line.
        let h = 20.0;
        let w = h * WINDOW_BUTTON_W / WINDOW_BUTTON_H;
        let right = window_button_rects(1000.0, false, h);
        for r in &right {
            assert_eq!(r.1, 0.0);
            assert_eq!(r.2, w);
            assert_eq!(r.3, h);
        }
        assert_eq!(right[2].0 + right[2].2, 1000.0);
        let left = window_button_rects(1000.0, true, h);
        assert_eq!(left[0].0, 0.0);
        assert_eq!(left[2].0, w * 2.0);
        // Before the first frame has measured the header, the reference size.
        assert_eq!(window_button_rects(1000.0, true, 0.0)[0].3, WINDOW_BUTTON_H);
    }

    #[test]
    fn window_button_at_hits_each_button_and_misses_gaps() {
        let rects = window_button_rects(1000.0, false, WINDOW_BUTTON_H);
        // A point in the middle of each button resolves to that index.
        for i in 0..3 {
            let (x, y, w, h) = rects[i];
            assert_eq!(window_button_at(&rects, x + w / 2.0, y + h / 2.0), Some(i));
        }
        // Below the strip and far to the left hit nothing.
        assert_eq!(window_button_at(&rects, 10.0, 10.0), None);
        assert_eq!(window_button_at(&rects, 999.0, WINDOW_BUTTON_H + 5.0), None);
    }

    #[test]
    fn window_action_key_roundtrips() {
        for a in [
            WindowAction::Minimize,
            WindowAction::MaximizeToggle,
            WindowAction::Close,
        ] {
            assert_eq!(WindowAction::from_key(a.key()), Some(a));
        }
        assert_eq!(WindowAction::from_key("bogus"), None);
    }

    // --- Coordinate::display_label (i18n) ---

    #[test]
    fn coordinate_display_label_en_us_matches_as_str() {
        let _g = locale_test_lock();
        sicompass_sdk::localize::set_locale("en-US");
        assert_eq!(Coordinate::General.display_label(), "general mode");
        assert_eq!(Coordinate::Insert.display_label(), "insert mode");
        assert_eq!(Coordinate::SimpleSearch.display_label(), "search mode");
        sicompass_sdk::localize::set_locale("en-US");
    }

    // --- The colon-command family: base(), gates, labels ---

    #[test]
    fn base_maps_every_relabelled_coordinate_and_leaves_the_rest_alone() {
        assert_eq!(Coordinate::SessionFirstCommand.base(), Coordinate::General);
        assert_eq!(Coordinate::SecondCommand.base(), Coordinate::Command);
        assert_eq!(Coordinate::Goto.base(), Coordinate::SimpleSearch);
        assert_eq!(Coordinate::Trash.base(), Coordinate::General);
        assert_eq!(Coordinate::Confirm.base(), Coordinate::ConfirmCloseTab);
        assert_eq!(Coordinate::ModesManual.base(), Coordinate::Manual);
        // Every other variant is its own base, so `base()` can be applied at a
        // dispatch site without changing what any existing mode matches.
        for c in Coordinate::ALL {
            if matches!(
                c,
                Coordinate::SessionFirstCommand
                    | Coordinate::SecondCommand
                    | Coordinate::Goto
                    | Coordinate::Trash
                    | Coordinate::Confirm
                    | Coordinate::ModesManual
            ) {
                continue;
            }
            assert_eq!(c.base(), c, "{c:?} must be its own base");
        }
        // base() is idempotent, so applying it twice cannot drift.
        for c in Coordinate::ALL {
            assert_eq!(c.base().base(), c.base(), "{c:?}");
        }
    }

    #[test]
    fn is_general_covers_the_session_views_and_nothing_else() {
        for c in Coordinate::ALL {
            let want = matches!(
                c,
                Coordinate::General | Coordinate::SessionFirstCommand | Coordinate::Trash
            );
            assert_eq!(c.is_general(), want, "{c:?}");
        }
    }

    #[test]
    fn is_session_view_is_the_first_command_layer() {
        for c in Coordinate::ALL {
            // The session list is one too: it is inside the same escape-only
            // layer, and Left must not pop the folder path out from under it.
            let want = c == Coordinate::SessionFirstCommand;
            assert_eq!(c.is_session_view(), want, "{c:?}");
        }
    }

    #[test]
    fn all_lists_every_variant_exactly_once() {
        // A new variant that never reaches `ALL` would slip past the
        // locale-coverage and base() tests below without failing anything.
        let mut seen: Vec<Coordinate> = Vec::new();
        for c in Coordinate::ALL {
            assert!(!seen.contains(&c), "{c:?} listed twice");
            seen.push(c);
        }
        assert_eq!(Coordinate::ALL.len(), 25);
    }

    #[test]
    fn the_colon_command_family_names_itself_in_english() {
        let _g = locale_test_lock();
        sicompass_sdk::localize::set_locale("en-US");
        // The whole point of the family: one name per colon layer.
        assert_eq!(Coordinate::Command.display_label(), "command mode");
        assert_eq!(
            Coordinate::SessionFirstCommand.display_label(),
            "first command mode"
        );
        assert_eq!(
            Coordinate::SecondCommand.display_label(),
            "second command mode"
        );
        sicompass_sdk::localize::set_locale("en-US");
    }

    #[test]
    fn the_command_palette_still_reads_command_mode_in_both_phases() {
        let _g = locale_test_lock();
        sicompass_sdk::localize::set_locale("en-US");
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::Command;

        for phase in [CommandPhase::None, CommandPhase::Provider] {
            r.current_command = phase;
            assert!(
                r.header_text().starts_with("command mode, layer:"),
                "{phase:?}: {}",
                r.header_text()
            );
            r.speak_focus_position();
            let ann = r.pending_announcement.take().expect("ann set");
            assert!(
                ann.trim_end_matches('\u{200B}')
                    .starts_with("command mode, layer:"),
                "{phase:?}: {ann:?}"
            );
        }

        // The `c` palette borrows the same coordinate and must keep its own name.
        r.current_command = CommandPhase::Controls;
        assert!(r.header_text().starts_with("controls mode, layer:"));
        sicompass_sdk::localize::set_locale("en-US");
    }

    #[test]
    fn the_second_layer_reads_second_command_mode_in_both_phases() {
        let _g = locale_test_lock();
        sicompass_sdk::localize::set_locale("en-US");
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::SecondCommand;
        // The coordinate decides the label, whichever palette is open on it:
        // the git client's, or a line being written.
        for phase in [
            CommandPhase::None,
            CommandPhase::Provider,
            CommandPhase::Compose,
        ] {
            r.current_command = phase;
            assert!(
                r.header_text().starts_with("second command mode, layer:"),
                "{phase:?}: {}",
                r.header_text()
            );
            r.speak_focus_position();
            let ann = r.pending_announcement.take().expect("ann set");
            assert!(
                ann.trim_end_matches('\u{200B}')
                    .starts_with("second command mode, layer:"),
                "{phase:?}: {ann:?}"
            );
        }
        sicompass_sdk::localize::set_locale("en-US");
    }

    #[test]
    fn the_header_and_the_whereami_announcement_report_the_same_mode() {
        // The reported complaint was these two disagreeing. They share
        // `mode_display_label`, and this pins that they keep sharing it.
        let _g = locale_test_lock();
        sicompass_sdk::localize::set_locale("en-US");
        let mut r = AppRenderer::new();
        for c in Coordinate::ALL {
            r.coordinate = c;
            r.current_command = CommandPhase::None;
            let header = r.header_text();
            r.speak_focus_position();
            let ann = r.pending_announcement.take().expect("ann set");
            let ann = ann.trim_end_matches('\u{200B}');
            assert!(
                ann.starts_with(&header),
                "{c:?}: header {header:?} is not the head of {ann:?}"
            );
        }
        sicompass_sdk::localize::set_locale("en-US");
    }

    // --- Coordinate::as_str ---

    #[test]
    fn coordinate_as_str_general() {
        assert_eq!(Coordinate::General.as_str(), "general mode");
    }

    #[test]
    fn coordinate_as_str_insert() {
        assert_eq!(Coordinate::Insert.as_str(), "insert mode");
    }

    #[test]
    fn coordinate_as_str_normal() {
        assert_eq!(Coordinate::Normal.as_str(), "normal mode");
    }

    #[test]
    fn coordinate_as_str_visual() {
        assert_eq!(Coordinate::Visual.as_str(), "visual mode");
    }

    #[test]
    fn coordinate_as_str_simple_search() {
        assert_eq!(Coordinate::SimpleSearch.as_str(), "search mode");
    }

    #[test]
    fn coordinate_as_str_extended_search() {
        assert_eq!(Coordinate::ExtendedSearch.as_str(), "extended search mode");
    }

    #[test]
    fn coordinate_as_str_command() {
        assert_eq!(Coordinate::Command.as_str(), "command mode");
    }

    #[test]
    fn coordinate_as_str_colon_command_family() {
        assert_eq!(
            Coordinate::SessionFirstCommand.as_str(),
            "first command mode"
        );
        assert_eq!(Coordinate::SecondCommand.as_str(), "second command mode");
    }

    #[test]
    fn coordinate_as_str_scroll() {
        assert_eq!(Coordinate::Scroll.as_str(), "scroll mode");
    }

    #[test]
    fn coordinate_as_str_scroll_search() {
        assert_eq!(Coordinate::ScrollSearch.as_str(), "scroll search mode");
    }

    #[test]
    fn coordinate_as_str_input_search() {
        assert_eq!(Coordinate::InputSearch.as_str(), "input search mode");
    }

    #[test]
    fn coordinate_as_str_dashboard() {
        assert_eq!(Coordinate::Dashboard.as_str(), "dashboard mode");
    }

    // --- Task::as_str ---

    #[test]
    fn task_as_str_none() {
        assert_eq!(Task::None.as_str(), "none");
    }

    #[test]
    fn task_as_str_input() {
        assert_eq!(Task::Input.as_str(), "input");
    }

    #[test]
    fn task_as_str_append() {
        assert_eq!(Task::Append.as_str(), "append");
    }

    #[test]
    fn task_as_str_append_append() {
        assert_eq!(Task::AppendAppend.as_str(), "append append");
    }

    #[test]
    fn task_as_str_insert() {
        assert_eq!(Task::Insert.as_str(), "insert");
    }

    #[test]
    fn task_as_str_insert_insert() {
        assert_eq!(Task::InsertInsert.as_str(), "insert insert");
    }

    #[test]
    fn task_as_str_delete() {
        assert_eq!(Task::Delete.as_str(), "delete");
    }

    #[test]
    fn task_as_str_arrow_up() {
        assert_eq!(Task::ArrowUp.as_str(), "up");
    }

    #[test]
    fn task_as_str_arrow_down() {
        assert_eq!(Task::ArrowDown.as_str(), "down");
    }

    #[test]
    fn task_as_str_arrow_left() {
        assert_eq!(Task::ArrowLeft.as_str(), "left");
    }

    #[test]
    fn task_as_str_arrow_right() {
        assert_eq!(Task::ArrowRight.as_str(), "right");
    }

    #[test]
    fn task_as_str_cut() {
        assert_eq!(Task::Cut.as_str(), "cut");
    }

    #[test]
    fn task_as_str_copy() {
        assert_eq!(Task::Copy.as_str(), "copy");
    }

    #[test]
    fn task_as_str_paste() {
        assert_eq!(Task::Paste.as_str(), "paste");
    }

    // --- a11y_refocus_on_move ---

    #[test]
    fn refocus_fires_once_on_the_first_move_after_arming() {
        let mut r = AppRenderer::new();
        r.current_id.push(0);
        r.current_id.push(2);
        assert!(!r.take_refocus_after_move(), "not armed");

        r.a11y_refocus_on_move = true;
        assert!(!r.take_refocus_after_move(), "the first call only records");
        assert!(!r.take_refocus_after_move(), "no move yet");

        r.current_id.set_last(3);
        assert!(r.take_refocus_after_move(), "the move fires it");
        assert!(!r.a11y_refocus_on_move, "and disarms it");

        r.current_id.set_last(4);
        assert!(!r.take_refocus_after_move(), "only once");
    }

    #[test]
    fn a_listening_screen_reader_is_refocused_at_once_and_not_again_on_a_move() {
        let mut r = AppRenderer::new();
        r.current_id.push(0);
        r.current_id.push(2);
        r.a11y_refocus_on_move = true;
        assert!(!r.take_refocus_after_move());

        r.a11y_refocus_now = true;
        assert!(r.take_refocus_after_move(), "without waiting for a move");
        assert!(!r.a11y_refocus_now);

        r.current_id.set_last(3);
        assert!(
            !r.take_refocus_after_move(),
            "the move-triggered toggle is no longer needed"
        );
    }

    #[test]
    fn a_mode_change_counts_as_a_move() {
        let mut r = AppRenderer::new();
        r.a11y_refocus_on_move = true;
        assert!(!r.take_refocus_after_move());
        r.coordinate = Coordinate::Insert;
        assert!(r.take_refocus_after_move());
    }

    // --- AppRenderer.error_message ---

    #[test]
    fn error_message_simple() {
        let mut r = AppRenderer::new();
        r.error_message = "test error".to_owned();
        assert_eq!(r.error_message, "test error");
    }

    #[test]
    fn error_message_empty() {
        let mut r = AppRenderer::new();
        r.error_message = String::new();
        assert_eq!(r.error_message, "");
    }

    #[test]
    fn error_message_overwrites() {
        let mut r = AppRenderer::new();
        r.error_message = "first".to_owned();
        r.error_message = "second".to_owned();
        assert_eq!(r.error_message, "second");
    }
}

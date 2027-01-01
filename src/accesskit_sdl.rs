//! AccessKit ↔ SDL3 bridge.
//!
//! Mirrors `accesskit_sdl.c` / `accesskit_sdl.h` from the C source.
//!
//! Platform dispatch:
//! * Linux   — [`accesskit_unix::Adapter`] (AT-SPI2)
//! * Windows — [`accesskit_windows::SubclassingAdapter`] (UI Automation)
//! * macOS   — [`accesskit_macos::SubclassingAdapter`] (NSAccessibility)
//!
//! Linux and Windows share one tree ([`build_tree`]); macOS needs a different
//! one ([`build_tree_macos`]) because NSAccessibility ignores the mechanisms
//! the shared tree speaks through.  See the comment above `build_tree_macos`.
//!
//! Exposes two public operations:
//!
//! * [`AccessKitAdapter::new`] — create the adapter from the SDL3 window.
//! * [`AccessKitAdapter::update_if_active`] — rebuild the accessibility tree
//!   from the current [`AppRenderer`] state, but only when an assistive
//!   technology is actually listening (zero overhead otherwise).

use crate::app_state::{AppRenderer, Coordinate};
use accesskit::{Live, Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate};

// ---------------------------------------------------------------------------
// Node-ID convention
//
// 0 = root window node
// 1..=N = list items (1-based to avoid NodeId(0) where 0 is reserved)
// ---------------------------------------------------------------------------

const ROOT_ID: NodeId = NodeId(0);
/// Single placeholder list-item node.  Its label is updated in place on every
/// navigation step; Orca therefore only ever speaks the current item (mirrors
/// `ELEMENT_ID` in the C `render.c`).
const ELEMENT_ID: NodeId = NodeId(1);
/// Reserved ID for the polite live-region node used for mode-change announcements.
const ANNOUNCEMENT_ID: NodeId = NodeId(u64::MAX);

// ---------------------------------------------------------------------------
// AccessKitAdapter
// ---------------------------------------------------------------------------

pub struct AccessKitAdapter {
    #[cfg(target_os = "linux")]
    adapter: accesskit_unix::Adapter,
    /// Shared with `ActivationHandlerImpl`; set to `true` once the AT-SPI
    /// background thread calls `request_initial_tree` (tree is registered).
    #[cfg(target_os = "linux")]
    registered: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// True when the window was shown before any screen reader had asked for
    /// the tree: the one that arrives later needs a focus event to start
    /// speaking. See [`take_late_registration`](Self::take_late_registration).
    #[cfg(target_os = "linux")]
    awaiting_late_registration: bool,
    /// Which node the focused row is. See [`ElementIds`].
    #[cfg(target_os = "linux")]
    element_ids: ElementIds,
    /// When the screen reader was last asked what it says of typed keys.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    asked_echo: std::time::Instant,
    #[cfg(target_os = "windows")]
    adapter: accesskit_windows::SubclassingAdapter,
    #[cfg(target_os = "macos")]
    adapter: accesskit_macos::SubclassingAdapter,
    /// Tracks what has already been spoken, so the single macOS live region
    /// announces each item or message exactly once.  See [`SpeechChannel`].
    #[cfg(target_os = "macos")]
    channel: SpeechChannel,
}

/// The parity sentinel the `speak_*` producers append so that two identical
/// consecutive announcements still differ (see `AppRenderer::speak_mode_change`).
/// Screen readers ignore it; the comparisons here have to.
#[cfg(target_os = "macos")]
const PARITY_SENTINEL: char = '\u{200B}';

/// What was last published to the macOS live region.
#[cfg(target_os = "macos")]
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Spoken {
    /// Exactly the value put on the node, parity sentinel included.  Republished
    /// verbatim when there is nothing new, so no event fires.
    value: String,
    /// BCP-47 tag for `value`.  Empty means "use the UI locale".
    lang: String,
}

#[cfg(target_os = "macos")]
impl Spoken {
    /// `value` without the parity sentinel — what was actually *said*.
    fn text(&self) -> &str {
        self.value.trim_end_matches(PARITY_SENTINEL)
    }
}

/// Picks what the single macOS live region should carry each frame.
///
/// It carries the app's own messages only (`pending_announcement`: a typed
/// character, a caret move, a mode change, a search landing on a row). The row
/// itself is not put there: VoiceOver reads the focused anchor again when its
/// title changes, so a row published here as well would be said twice.
///
/// 1. a `pending_announcement` we have not published yet is published;
/// 2. otherwise the previous value is republished verbatim, so nothing fires.
///
/// `pending_announcement` is never cleared by its producers, which is why it is
/// compared against the last one published rather than merely tested for
/// presence.
#[cfg(target_os = "macos")]
#[derive(Clone, Default, Debug)]
struct SpeechChannel {
    last_announcement: Option<String>,
    published: Spoken,
}

#[cfg(target_os = "macos")]
impl SpeechChannel {
    /// The state that *would* follow from `renderer`.  Pure: the caller commits
    /// it only once the adapter has accepted the tree, so nothing is consumed
    /// while the adapter is still inactive.
    fn next(&self, renderer: &AppRenderer) -> Self {
        let announcement = renderer.pending_announcement.clone();

        // 1. A new announcement. App-generated, so tagged with the UI locale.
        if let Some(text) = &announcement
            && !text.is_empty()
            && announcement != self.last_announcement
        {
            return Self {
                last_announcement: announcement.clone(),
                published: Spoken {
                    value: text.clone(),
                    lang: sicompass_sdk::localize::current_locale(),
                },
            };
        }

        // 2. Nothing new to say.
        Self {
            last_announcement: announcement,
            published: self.published.clone(),
        }
    }
}

/// Whether `SICOMPASS_A11Y_DEBUG` is set, for tracing the macOS adapter.
#[cfg(target_os = "macos")]
fn a11y_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SICOMPASS_A11Y_DEBUG").is_some())
}

impl AccessKitAdapter {
    /// Create the adapter.
    ///
    /// Returns `None` if the native window handle cannot be obtained or if the
    /// platform is not supported.  The caller should treat `None` as
    /// "accessibility disabled" and skip all subsequent calls.
    #[allow(unused_variables)]
    pub fn new(window: &sdl3::video::Window, renderer: &AppRenderer) -> Option<Self> {
        renderer
            .typing_echo
            .start(&renderer.keys_heard_by_screen_reader);

        // ---- Linux (AT-SPI2) ------------------------------------------------
        #[cfg(target_os = "linux")]
        {
            let registered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let initial_tree = build_tree(renderer);
            let adapter = accesskit_unix::Adapter::new(
                ActivationHandlerImpl {
                    initial_tree: Some(initial_tree),
                    registered: std::sync::Arc::clone(&registered),
                },
                ActivateHandler,
                NoopDeactivationHandler,
            );
            return Some(AccessKitAdapter {
                adapter,
                registered,
                awaiting_late_registration: false,
                element_ids: ElementIds::default(),
                asked_echo: std::time::Instant::now(),
            });
        }

        // ---- Windows (UI Automation) ----------------------------------------
        #[cfg(target_os = "windows")]
        {
            use sdl3::sys::properties::SDL_GetPointerProperty;
            use sdl3::sys::video::{SDL_GetWindowProperties, SDL_PROP_WINDOW_WIN32_HWND_POINTER};
            use windows::Win32::Foundation::HWND;

            let props = unsafe { SDL_GetWindowProperties(window.raw()) };
            let hwnd_ptr = unsafe {
                SDL_GetPointerProperty(
                    props,
                    SDL_PROP_WINDOW_WIN32_HWND_POINTER,
                    std::ptr::null_mut(),
                )
            };
            if hwnd_ptr.is_null() {
                return None;
            }
            let initial_tree = build_tree(renderer);
            let adapter = accesskit_windows::SubclassingAdapter::new(
                HWND(hwnd_ptr),
                ActivationHandlerImpl {
                    initial_tree: Some(initial_tree),
                },
                ActivateHandler,
            );
            return Some(AccessKitAdapter {
                adapter,
                asked_echo: std::time::Instant::now(),
            });
        }

        // ---- macOS (NSAccessibility) ----------------------------------------
        #[cfg(target_os = "macos")]
        {
            use sdl3::sys::properties::SDL_GetPointerProperty;
            use sdl3::sys::video::{SDL_GetWindowProperties, SDL_PROP_WINDOW_COCOA_WINDOW_POINTER};

            let props = unsafe { SDL_GetWindowProperties(window.raw()) };
            // SDL3 exposes the NSWindow pointer here (not NSView); we pass it
            // to `for_window` which subclasses the content view automatically,
            // mirroring the C code's `is_view=false` path.
            let ns_window = unsafe {
                SDL_GetPointerProperty(
                    props,
                    SDL_PROP_WINDOW_COCOA_WINDOW_POINTER,
                    std::ptr::null_mut(),
                )
            };
            if ns_window.is_null() {
                if a11y_debug() {
                    eprintln!("[a11y] macos: no NSWindow pointer; accessibility disabled");
                }
                return None;
            }
            let channel = SpeechChannel::default();
            // No initial tree: VoiceOver first gets AccessKit's placeholder, and
            // the first real tree (the next frame) comes with a focus event for
            // the anchor, which is what makes VoiceOver say the row the app opens
            // on. Handed a tree at once, it took it in silence and said the row
            // only after the first move.
            let adapter = unsafe {
                accesskit_macos::SubclassingAdapter::for_window(
                    ns_window,
                    ActivationHandlerImpl { initial_tree: None },
                    ActivateHandler,
                )
            };
            if a11y_debug() {
                eprintln!("[a11y] macos: subclassed content view of NSWindow {ns_window:?}");
            }
            return Some(AccessKitAdapter { adapter, channel });
        }

        // ---- Unsupported platform -------------------------------------------
        #[allow(unreachable_code)]
        None
    }

    /// Rebuild the accessibility tree from `renderer` and push it to the
    /// platform adapter — but only when an AT is actively listening.
    #[allow(unused_variables)]
    pub fn update_if_active(&mut self, renderer: &AppRenderer) {
        #[cfg(target_os = "linux")]
        {
            // Only while a screen reader listens, so a computer without one does not
            // work out the spoken label every frame.
            let element_ids = &mut self.element_ids;
            let asked_echo = &mut self.asked_echo;
            self.adapter.update_if_active(|| {
                follow_typing_echo(renderer, asked_echo);
                let element = element_ids.for_row(renderer);
                build_tree_with_element(renderer, element)
            });
        }

        #[cfg(target_os = "windows")]
        {
            let asked_echo = &mut self.asked_echo;
            let events = self.adapter.update_if_active(|| {
                follow_typing_echo(renderer, asked_echo);
                build_tree(renderer)
            });
            if let Some(events) = events {
                events.raise();
            }
        }

        // macOS: choose the live-region text *before* borrowing `self.adapter`
        // mutably (the update closure could not borrow `self` at the same
        // time), and commit the channel state only if the adapter took the
        // update — while it is still inactive the closure is never called, and
        // consuming an announcement there would lose it.
        #[cfg(target_os = "macos")]
        {
            let next = self.channel.next(renderer);
            let spoken = next.published.clone();
            let result = self
                .adapter
                .update_if_active(|| build_tree_macos(renderer, &spoken.value, &spoken.lang));
            if let Some(events) = result {
                let changed = next.published != self.channel.published;
                self.channel = next;
                if a11y_debug() && changed {
                    eprintln!(
                        "[a11y] macos: announce {:?} (lang {})",
                        self.channel.published.text(),
                        self.channel.published.lang
                    );
                }
                events.raise();
            } else if a11y_debug() {
                // Sampled: this is the steady state until VoiceOver first
                // queries the view, and would otherwise print every frame.
                static WARNED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    eprintln!(
                        "[a11y] macos: adapter still inactive (VoiceOver has not queried the view)"
                    );
                }
            }
        }
    }

    /// Where the window's drawing area is on the screen, in pixels, so AT-SPI can
    /// turn the focused node's bounds into screen coordinates for a magnifier.
    /// Only X11 can say: a Wayland client never learns where its window is.
    /// Windows and macOS find the window themselves.
    #[allow(unused_variables)]
    pub fn set_window_bounds(&mut self, x: f64, y: f64, w: f64, h: f64) {
        #[cfg(target_os = "linux")]
        {
            let rect = accesskit::Rect {
                x0: x,
                y0: y,
                x1: x + w,
                y1: y + h,
            };
            self.adapter.set_root_window_bounds(rect, rect);
        }
    }

    /// Notify the adapter that the window gained or lost keyboard focus.
    #[allow(unused_variables)]
    pub fn update_window_focus(&mut self, focused: bool) {
        #[cfg(target_os = "linux")]
        self.adapter.update_window_focus_state(focused);

        // Windows: the subclassing adapter handles focus internally; no call
        // needed (same as the C source).
        #[cfg(target_os = "windows")]
        let _ = focused;

        #[cfg(target_os = "macos")]
        if let Some(events) = self.adapter.update_view_focus_state(focused) {
            events.raise();
        }
    }

    /// Block (with a timeout) until the AT-SPI background thread has called
    /// `request_initial_tree`, meaning AT-SPI is registered and the
    /// accessibility tree is live.  Call this before `window.show()` so that
    /// the window becomes visible only after Orca already knows about it —
    /// eliminating the gap where Orca would otherwise keep reading the terminal.
    ///
    /// On non-Linux platforms this is a no-op (Windows/macOS adapters register
    /// synchronously via window subclassing).
    #[allow(unused_variables)]
    pub fn wait_for_registration(&mut self, timeout: std::time::Duration) {
        #[cfg(target_os = "linux")]
        {
            let deadline = std::time::Instant::now() + timeout;
            while !self.registered.load(std::sync::atomic::Ordering::Acquire) {
                if std::time::Instant::now() >= deadline {
                    self.awaiting_late_registration = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    /// True exactly once: the first time a screen reader asks for the tree
    /// after [`wait_for_registration`](Self::wait_for_registration) gave up.
    ///
    /// That happens when the screen reader starts after the window does, the
    /// way the greeter starts Orca, or a user starts one by hand. It attaches
    /// to the tree but has seen no focus change, so it says nothing until the
    /// first key press. The caller re-asserts window focus when this fires.
    pub fn take_late_registration(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        if self.awaiting_late_registration
            && self.registered.load(std::sync::atomic::Ordering::Acquire)
        {
            self.awaiting_late_registration = false;
            return true;
        }
        false
    }
}

/// Ask the screen reader again what it says of typed keys, once a second at most: the user
/// can change it while the window is open.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn follow_typing_echo(renderer: &AppRenderer, asked: &mut std::time::Instant) {
    if asked.elapsed() >= std::time::Duration::from_secs(1) {
        *asked = std::time::Instant::now();
        renderer.typing_echo.look_again();
    }
}

// ---------------------------------------------------------------------------
// Label-to-speech helpers (mirrors listPrefixToWord / labelToSpeech in render.c)
// ---------------------------------------------------------------------------

/// What is said for a list prefix: its letters. The arrow right of a `+` is `ra`
/// in front of them ("ra l"), and the dash of a `-` is not said ("l"), so it is empty
/// for a bare `-`. A sign leads every row, and whole words for it were tiring to hear
/// and took up a braille display. `None` for what is not a prefix.
///
/// Not `r`, which is a radio choice, nor `ar`, which an English voice says like `r`.
/// The space is there because a voice reads "rap" and "rab" as words.
fn list_prefix_to_word(prefix: &str) -> Option<std::borrow::Cow<'_, str>> {
    if let Some(word) = positioner_to_word(prefix) {
        return Some(word.into());
    }
    let known = crate::list::is_toggle_prefix(prefix)
        || matches!(
            prefix,
            "-" | "-p"
                | "-v"
                | "-l"
                | "-lv"
                | "-pv"
                | "-b"
                | "-i"
                | "+"
                | "+p"
                | "+v"
                | "+l"
                | "+lv"
                | "+pv"
                | "+b"
                | "+i"
                | "+R"
        );
    if !known {
        return None;
    }
    let letters = crate::list::letters_shown(prefix);
    Some(match prefix.starts_with('+') {
        true if letters.is_empty() => "ra".into(),
        true => format!("ra {letters}").into(),
        false => letters,
    })
}

/// Timeline-view positioners, which follow the `-` list prefix (e.g. "- > x" →
/// "current x"). HEAD is the next ctrl-Z target; redo-branch entries have already
/// been undone. Without these mappings the marker is silently stripped, leaving
/// screenreader users with no way to distinguish current / undone / older entries in
/// the history.
fn positioner_to_word(marker: &str) -> Option<&'static str> {
    match marker {
        ">" => Some("current"),
        "\u{00B7}" => Some("undone"), // ·
        _ => None,
    }
}

pub(crate) fn label_to_speech(label: &str) -> String {
    let Some((prefix, content)) = label.split_once(' ') else {
        return label.to_string();
    };
    let Some(word) = list_prefix_to_word(prefix) else {
        return content.to_string();
    };
    // A list prefix may be followed by a timeline positioner marker ("- > x" /
    // "- · x"); announce that too. Only that: a row's own text may start with "-v".
    let content = match content.split_once(' ') {
        Some((marker, rest)) if word.is_empty() && positioner_to_word(marker).is_some() => {
            format!("{} {rest}", positioner_to_word(marker).unwrap_or_default())
        }
        _ => content.to_owned(),
    };
    if !word.is_empty() {
        return format!("{word} {content}");
    }
    // A bare dash is not said, so an empty row would be silence.
    if content.trim().is_empty() {
        return crate::handlers::localized("speech-blank-line", "blank");
    }
    content
}

// ---------------------------------------------------------------------------
// Per-item language detection (so the screen reader speaks each item in its
// own language instead of always the default voice)
// ---------------------------------------------------------------------------

/// The spoken *content* of a list label with the FFON list prefix stripped.
/// Language detection runs on this so the English prefix words ("i",
/// "current", …) don't bias the result.
fn speech_content(label: &str) -> &str {
    // Peel every leading known prefix, including a timeline positioner that
    // follows the list prefix ("- > x" → "x"), so detection sees only content.
    let mut s = label;
    while let Some((prefix, content)) = s.split_once(' ') {
        if list_prefix_to_word(prefix).is_some() {
            s = content;
        } else {
            break;
        }
    }
    s
}

/// Best-effort BCP-47 language tag for `content`, or `None` when detection is
/// not trustworthy (too short, low confidence, or a language we don't map).
/// The caller falls back to the active UI locale in that case.
///
/// `whatlang` is statistical and unreliable on short fragments (file names,
/// single words, numeric lists), so we require a minimum amount of signal and
/// a confidence floor before trusting it. This means short items keep the UI
/// locale's voice by design.
///
/// The floor is deliberately well below `Info::is_reliable()`'s 0.9 (which
/// rejects most ordinary one-line sentences); the length guard already filters
/// out the genuinely ambiguous fragments.
fn detect_language(content: &str) -> Option<String> {
    const MIN_CONFIDENCE: f64 = 0.5;
    let text = content.trim_end_matches('\u{200B}').trim();
    if text.chars().count() < 12 || text.split_whitespace().count() < 3 {
        return None;
    }
    let info = whatlang::detect(text)?;
    if info.confidence() < MIN_CONFIDENCE {
        return None;
    }
    // Map the languages we expect to the ISO 639-1 subtags screen readers use.
    // Unmapped languages return None so the caller falls back to the UI locale.
    let tag = match info.lang() {
        whatlang::Lang::Eng => "en",
        whatlang::Lang::Nld => "nl",
        whatlang::Lang::Fra => "fr",
        whatlang::Lang::Deu => "de",
        whatlang::Lang::Spa => "es",
        whatlang::Lang::Ita => "it",
        whatlang::Lang::Por => "pt",
        _ => return None,
    };
    Some(tag.to_owned())
}

// ---------------------------------------------------------------------------
// Build the accessibility tree
// ---------------------------------------------------------------------------

/// The currently selected list item as `(spoken label, raw content)`.
///
/// The spoken label has the FFON list prefix expanded to words
/// ([`label_to_speech`]); the raw content has it stripped entirely
/// ([`speech_content`]) and is what language detection runs on.
///
/// Both are empty when the list is empty.
/// Whether a password is being typed.
///
/// A screen reader that hears the keyboard (Orca, through a compositor's
/// `org.freedesktop.a11y.KeyboardMonitor`) echoes typed keys by default, and
/// the only thing that stops it is the focused object having the password-text
/// role. Without that, typing a password would speak it aloud, letter by
/// letter.
///
/// Only while editing, not while the cursor merely rests on a `<password>`
/// row: Orca says the role's name ("password text") after the row, which the
/// row's own "i Password:" already makes redundant. Nothing can be typed
/// into the field outside Insert mode (it is entered with `i`/`a`, through
/// `populate_input_buffer`, which sets `input_is_password`), and the role
/// change reaches Orca as `object:property-change:accessible-role` a frame
/// later, well before a first character can follow.
///
/// Not while the embedder has revealed the password (`password_revealed`):
/// then it is shown, so it is echoed like any other field being typed into.
fn focus_is_password(renderer: &AppRenderer) -> bool {
    renderer.masks_input()
}

pub(crate) fn current_element(renderer: &AppRenderer) -> (String, String) {
    // A canvas is one picture: the screen reader finds what the game says is on it.
    if let Some(run) = renderer.canvas.as_ref()
        && renderer.coordinate == crate::app_state::Coordinate::Dashboard
    {
        return (run.description.clone(), run.description.clone());
    }
    if renderer.search_found_nothing() {
        // A walk still looking may yet find one.
        let none = if crate::live_search::status(renderer)
            == Some(crate::live_search::WalkStatus::Searching)
        {
            sicompass_sdk::localize::t("search-no-matches-yet")
        } else {
            sicompass_sdk::localize::t("search-no-matches")
        };
        let spoken = match &renderer.typed_speech {
            Some(typed) => format!("{typed}, {none}"),
            None => none,
        };
        return (spoken.clone(), spoken);
    }
    if renderer.total_list.is_empty() {
        return (String::new(), String::new());
    }
    let raw_idx = if renderer.filtered_list_indices.is_empty() {
        renderer.list_index.min(renderer.total_list.len() - 1)
    } else {
        renderer
            .filtered_list_indices
            .get(renderer.list_index)
            .copied()
            .unwrap_or(0)
            .min(renderer.total_list.len() - 1)
    };
    let item = &renderer.total_list[raw_idx];
    let raw_label = &item.label;
    let line = crate::list::shown_line_number(renderer, item, renderer.list_index)
        .map(|number| format!("{number} "))
        .unwrap_or_default();
    let mut spoken = match &renderer.typed_speech {
        Some(typed) => format!("{typed}, {line}{}", label_to_speech(raw_label)),
        None => format!("{line}{}", label_to_speech(raw_label)),
    };
    let counts = focused_row_counts(renderer, item);
    if counts.total() > 0 {
        spoken.push_str(", ");
        spoken.push_str(&crate::in_element::counts_phrase(counts));
    }
    (spoken, speech_content(raw_label).to_owned())
}

/// How many images, links and buttons a row in the tree holds. Only the lists built
/// from the tree: a meta or timeline row's id means something else.
fn focused_row_counts(
    renderer: &AppRenderer,
    item: &crate::app_state::RenderListItem,
) -> sicompass_sdk::tags::TargetCounts {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    let from_tree = matches!(
        renderer.coordinate.base(),
        Coordinate::General
            | Coordinate::InElement
            | Coordinate::SimpleSearch
            | Coordinate::VisualList
            | Coordinate::ExtendedSearch
    );
    if !from_tree {
        return Default::default();
    }
    item.id
        .last()
        .and_then(|i| get_ffon_at_id(&renderer.ffon, &item.id)?.get(i))
        .map(|e| {
            let text = match e {
                FfonElement::Str(s) => s,
                FfonElement::Obj(o) => &o.key,
            };
            if renderer.sheets.markup_here() {
                sicompass_sdk::markup::target_counts(text)
            } else {
                sicompass_sdk::tags::target_counts(text)
            }
        })
        .unwrap_or_default()
}

/// Convert the current AppRenderer visible list into a flat AccessKit tree.
///
/// Build the accessibility tree from current renderer state.
///
/// Layout (mirrors the C `render.c` single-element pattern):
/// - `ROOT_ID` (`Role::Window`): the sicompass application window.
/// - `ELEMENT_ID` (`Role::ListItem`): **one** placeholder whose label is the
///   currently selected item, so Orca only ever reads the current item, not an
///   enumeration of all items.  On Linux a move to another row replaces it with a
///   fresh id, see [`ElementIds`].  On Windows it is updated in place.
/// - `ANNOUNCEMENT_ID` (`Role::ListItem`, `Live::Polite`): always-present
///   live-region.  Its name is `pending_announcement` when an announcement is
///   queued, `""` otherwise.  Keeping the node permanently in the tree (rather
///   than adding/removing it) ensures AccessKit fires `LiveRegionChanged` on
///   every content change — which NVDA and Orca monitor — rather than the less
///   reliable `NodeAdded` event.
///
/// Focus is that element when `total_list` is non-empty, `ROOT_ID` otherwise.
///
/// macOS builds its own tree ([`build_tree_macos`]) because NSAccessibility
/// honours neither the label-mutation nor the label-only live region above;
/// this stays compiled under `cfg(test)` there so the tests keep pinning the
/// AT-SPI / UIA shape.
#[cfg(any(not(target_os = "macos"), test))]
fn build_tree(renderer: &AppRenderer) -> TreeUpdate {
    build_tree_with_element(renderer, ELEMENT_ID)
}

/// Picks the node the focused row is, so that moving between rows with similar names is
/// spoken.
///
/// Orca skips a name change at least 85% similar to the last one on that node
/// (`_strings_are_redundant`), so `photo-01.jpg` to `photo-02.jpg` said nothing when one
/// node's label was changed. A focus move to another node has no such filter, and it must
/// be a new id each time: alternating between two ids was tried, and does not work.
///
/// Only a move to another row with other text gets one. Typing changes the label on the
/// same row, and a fresh node would read the whole line back at every key. Output arriving
/// in a terminal changes the row number under the same text, and that must stay silent.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct ElementIds {
    /// The row last seen: where it is, and what it says.
    last: Option<(sicompass_sdk::ffon::IdArray, usize, String)>,
    /// The key typed into a search that was last spoken.
    typed_seq: u64,
    /// How many fresh ids have been given out.
    moves: u64,
}

#[cfg(any(target_os = "linux", test))]
impl ElementIds {
    fn for_row(&mut self, renderer: &AppRenderer) -> NodeId {
        let (label, _) = current_element(renderer);
        let moved = self.last.as_ref().is_some_and(|(id, index, last_label)| {
            (*id != renderer.current_id || *index != renderer.list_index) && *last_label != label
        });
        // A key typed into a search is spoken with the row, and must be heard even when the
        // row stays and the same letter comes twice.
        let typed = renderer.typed_speech.is_some() && renderer.typed_speech_seq != self.typed_seq;
        self.typed_seq = renderer.typed_speech_seq;
        if moved || typed {
            self.moves += 1;
        }
        self.last = Some((renderer.current_id.clone(), renderer.list_index, label));
        // Counting up from ELEMENT_ID, and so never ROOT_ID or ANNOUNCEMENT_ID.
        NodeId(ELEMENT_ID.0 + self.moves)
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn build_tree_with_element(renderer: &AppRenderer, element_id: NodeId) -> TreeUpdate {
    let mut nodes: Vec<(NodeId, accesskit::Node)> = Vec::with_capacity(3);

    // Active UI locale (e.g. "nl-BE"); used as the language fallback for any
    // node whose content can't be reliably auto-detected, and directly for the
    // app-generated announcement / root nodes.
    let ui_locale = sicompass_sdk::localize::current_locale();

    // ---- The field being edited, where the screen reader reads it ----------
    if renderer.screen_reader_reads_field() {
        push_field(renderer, element_id, &ui_locale, &mut nodes);
        return finish_tree(renderer, ui_locale, nodes, field_id(element_id));
    }

    // ---- Single focused element node (mirrors C's ELEMENT_ID) --------------
    let (element_label, element_content) = current_element(renderer);
    // A password row is a password field to the screen reader, so that it does
    // not echo the keys typed into it. See `focus_is_password`.
    let role = if focus_is_password(renderer) {
        Role::PasswordInput
    } else {
        Role::ListItem
    };
    let mut elem = Node::new(role);
    elem.set_label(Box::<str>::from(element_label.as_str()));
    // A screen reader's or voice control's "activate": what a click on the row does.
    elem.add_action(accesskit::Action::Click);
    // Where it is drawn, so a screen magnifier follows the selection and the caret.
    if let Some(rect) = focus_bounds(renderer) {
        elem.set_bounds(rect);
    }
    // Speak each item in its own language: auto-detect from the content, fall
    // back to the UI locale when detection isn't reliable. The screen reader
    // only honours this when its automatic language switching is enabled and a
    // voice for the language is installed.
    let elem_lang = detect_language(&element_content).unwrap_or_else(|| ui_locale.clone());
    elem.set_language(elem_lang);
    nodes.push((element_id, elem));

    let focus = if renderer.total_list.is_empty() && !renderer.search_found_nothing() {
        ROOT_ID
    } else {
        element_id
    };
    finish_tree(renderer, ui_locale, nodes, focus)
}

/// The text field's node for the row `element`. It stays one node while the row is edited,
/// which is what lets the adapter report what changed in it.
fn field_id(element: NodeId) -> NodeId {
    NodeId((1 << 62) + element.0)
}

/// The most characters in one text run: word starts are counted in a byte.
const RUN_CHARS: usize = 255;

/// The field being edited as a text field: its text in runs, one for each line on screen,
/// and the caret and selection in it.
fn push_field(
    renderer: &AppRenderer,
    element_id: NodeId,
    ui_locale: &str,
    nodes: &mut Vec<(NodeId, accesskit::Node)>,
) {
    let text = renderer.input_buffer.as_str();

    // Where each run starts. A line takes what follows it up to the next one, its line
    // break or the space it wrapped at included, so the runs together are the text.
    let mut line_starts: Vec<usize> = crate::handlers::insert_visual_lines(renderer)
        .iter()
        .map(|line| line.start)
        .filter(|&at| at > 0 && at <= text.len() && text.is_char_boundary(at))
        .collect();
    line_starts.insert(0, 0);
    line_starts.dedup();

    // (start byte, end byte, goes on from the run before)
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    for (i, &start) in line_starts.iter().enumerate() {
        let end = line_starts.get(i + 1).copied().unwrap_or(text.len());
        let mut from = start;
        for (count, (at, _)) in text[start..end].char_indices().enumerate() {
            if count > 0 && count % RUN_CHARS == 0 {
                runs.push((from, start + at, from > start));
                from = start + at;
            }
        }
        runs.push((from, end, from > start));
    }

    // Ids of their own for each field, so a run never moves from one field to another.
    let run_id = |i: usize| NodeId((1 << 63) + (element_id.0 << 24) + i as u64);
    let position = |byte: usize| {
        let mut byte = byte.min(text.len());
        while !text.is_char_boundary(byte) {
            byte -= 1;
        }
        // Between two runs is the start of the second.
        let i = runs
            .iter()
            .rposition(|&(start, ..)| start <= byte)
            .unwrap_or(0);
        accesskit::TextPosition {
            node: run_id(i),
            character_index: text[runs[i].0..byte].chars().count(),
        }
    };

    for (i, &(start, end, goes_on)) in runs.iter().enumerate() {
        let value = &text[start..end];
        let mut run = Node::new(Role::TextRun);
        run.set_value(value);
        run.set_character_lengths(
            value
                .chars()
                .map(|c| c.len_utf8() as u8)
                .collect::<Vec<u8>>(),
        );
        let mut after_space = text[..start]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        let mut word_starts = Vec::new();
        for (index, c) in value.chars().enumerate() {
            if after_space && !c.is_whitespace() {
                word_starts.push(index as u8);
            }
            after_space = c.is_whitespace();
        }
        run.set_word_starts(word_starts);
        if goes_on {
            run.set_previous_on_line(run_id(i - 1));
        }
        if runs.get(i + 1).is_some_and(|next| next.2) {
            run.set_next_on_line(run_id(i + 1));
        }
        nodes.push((run_id(i), run));
    }

    let mut field = Node::new(Role::MultilineTextInput);
    // No name: it would be said, and shown in braille, in front of the text. The row was
    // read before it was opened, and only what is in the field is being edited.
    field.set_language(detect_language(text).unwrap_or_else(|| ui_locale.to_owned()));
    field.set_children((0..runs.len()).map(run_id).collect::<Vec<_>>());
    let caret = position(renderer.cursor_position);
    field.set_text_selection(accesskit::TextSelection {
        anchor: renderer.selection_anchor.map_or(caret, position),
        focus: caret,
    });
    if let Some(rect) = focus_bounds(renderer) {
        field.set_bounds(rect);
    }
    nodes.push((field_id(element_id), field));
}

/// The announcement node and the window round what [`build_tree_with_element`] put in
/// `nodes`, whose last node is the window's child that has the focus.
#[cfg(any(not(target_os = "macos"), test))]
fn finish_tree(
    renderer: &AppRenderer,
    ui_locale: String,
    mut nodes: Vec<(NodeId, accesskit::Node)>,
    focus: NodeId,
) -> TreeUpdate {
    let child = nodes.last().map_or(ROOT_ID, |(id, _)| *id);

    // ---- Announcement live-region node (always present) --------------------
    // Announcements (mode changes, errors, tab switches) are app-generated in
    // the active locale and usually too short to detect, so tag them with the
    // UI locale directly.
    let ann_text = renderer.pending_announcement.as_deref().unwrap_or("");
    let mut ann = Node::new(Role::ListItem);
    ann.set_label(Box::<str>::from(ann_text));
    ann.set_language(ui_locale.clone());
    ann.set_live(Live::Polite);
    nodes.push((ANNOUNCEMENT_ID, ann));

    // ---- Root window node --------------------------------------------------
    let mut root_builder = Node::new(Role::Window);
    root_builder.set_label(Box::<str>::from(renderer.a11y_name.as_str()));
    root_builder.set_language(ui_locale.clone());
    root_builder.set_children(vec![child, ANNOUNCEMENT_ID]);
    nodes.insert(0, (ROOT_ID, root_builder));

    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(ROOT_ID)),
        tree_id: TreeId::ROOT,
        focus,
    }
}

// ---------------------------------------------------------------------------
// macOS (NSAccessibility) tree
// ---------------------------------------------------------------------------
//
// sicompass exposes no accessibility tree: it tells the screen reader what to
// say rather than publishing a navigable structure.  On AT-SPI and UIA that
// works by mutating one pinned node's *label*, which Orca and NVDA speak.
// On macOS:
//
// * The row is the focused anchor's label. A change of it posts
//   `NSAccessibilityTitleChanged`, and VoiceOver reads the focused anchor
//   again, so moving between rows is spoken by that alone.
// * Everything else the app says (a typed character, a caret move, a mode
//   change) goes through one live region. Since accesskit_macos 0.27 a live
//   region is announced by its label, which for `Role::Label` is its `value`
//   (`NodeWrapper::label`), so the live region is a `Role::Label` whose value
//   becomes `NSAccessibilityAnnouncementRequested`.
// * The edited field stays that same anchor (`typing_echo` never says on macOS
//   that VoiceOver hears the keys): VoiceOver says nothing of the caret in a
//   text field of ours, so the app says the keys and the moves itself.
//
// `accesskit_macos` stays in `State::Inactive`, generating no events at all,
// until VoiceOver first queries the subclassed view, so there has to be
// something focusable for it to find. The anchor deliberately carries no
// `value`: that would post an extra `NSAccessibilityValueChanged` for the
// focused node on top of the announcement, and VoiceOver may speak both.

/// Build the macOS accessibility tree.
///
/// `spoken` is the text the live region should carry this frame, chosen by
/// [`AccessKitAdapter::next_spoken`].  An empty `spoken` leaves the node's
/// value unset, so `Node::value()` stays `None` and no announcement is posted.
#[cfg(target_os = "macos")]
fn build_tree_macos(renderer: &AppRenderer, spoken: &str, spoken_lang: &str) -> TreeUpdate {
    let ui_locale = sicompass_sdk::localize::current_locale();
    let mut nodes: Vec<(NodeId, accesskit::Node)> = Vec::with_capacity(3);

    // ---- Root window node --------------------------------------------------
    let mut root = Node::new(Role::Window);
    root.set_label(Box::<str>::from(renderer.a11y_name.as_str()));
    root.set_language(ui_locale.clone());
    let reads_field = renderer.screen_reader_reads_field();
    let focus = if reads_field {
        field_id(ELEMENT_ID)
    } else {
        ELEMENT_ID
    };
    root.set_children(vec![focus, ANNOUNCEMENT_ID]);
    nodes.push((ROOT_ID, root));

    // ---- Focusable anchor --------------------------------------------------
    // Label only, so exploring the app with the VoiceOver cursor still reads
    // the current item. Speech itself comes from the live region below.
    // While a field is edited it is the field itself, a text field to VoiceOver.
    if reads_field {
        push_field(renderer, ELEMENT_ID, &ui_locale, &mut nodes);
    } else {
        let (element_label, element_content) = current_element(renderer);
        let mut elem = Node::new(Role::ListItem);
        elem.add_action(accesskit::Action::Click);
        if let Some(rect) = focus_bounds(renderer) {
            elem.set_bounds(rect);
        }
        elem.set_label(Box::<str>::from(element_label.as_str()));
        elem.set_language(detect_language(&element_content).unwrap_or_else(|| ui_locale.clone()));
        nodes.push((ELEMENT_ID, elem));
    }

    // ---- The one announcement channel --------------------------------------
    // A label, whose value is what accesskit_macos announces of it.
    let mut ann = Node::new(Role::Label);
    ann.set_live(Live::Polite);
    ann.set_language(if spoken_lang.is_empty() {
        ui_locale
    } else {
        spoken_lang.to_owned()
    });
    if !spoken.is_empty() {
        ann.set_value(Box::<str>::from(spoken));
    }
    nodes.push((ANNOUNCEMENT_ID, ann));

    // Focus the anchor unconditionally: `Role::Window` is excluded by
    // `accesskit_macos::node::can_be_focused`, so focusing the root instead
    // would leave `accessibilityFocusedUIElement` nil and give VoiceOver
    // nothing to engage with when the list is empty.
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(ROOT_ID)),
        tree_id: TreeId::ROOT,
        focus,
    }
}

// ---------------------------------------------------------------------------
// Handler implementations
// ---------------------------------------------------------------------------

/// Provides the initial tree to the platform adapter when an AT connects.
struct ActivationHandlerImpl {
    initial_tree: Option<TreeUpdate>,
    /// Shared flag set to `true` when AT-SPI calls `request_initial_tree`,
    /// signalling the main thread that D-Bus registration is complete.
    #[cfg(target_os = "linux")]
    registered: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl accesskit::ActivationHandler for ActivationHandlerImpl {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        #[cfg(target_os = "linux")]
        self.registered
            .store(true, std::sync::atomic::Ordering::Release);
        self.initial_tree.take()
    }
}

/// The focused node's bounds: where the selection or the caret is drawn
/// ([`crate::pointer::focus_rect`]), in the window's physical pixels.
fn focus_bounds(renderer: &AppRenderer) -> Option<accesskit::Rect> {
    crate::pointer::focus_rect(renderer).map(|r| accesskit::Rect {
        x0: f64::from(r.x),
        y0: f64::from(r.y),
        x1: f64::from(r.x + r.w),
        y1: f64::from(r.y + r.h),
    })
}

/// How many "activate" requests a screen reader or voice control sent for the
/// focused row since the main loop last took them. AccessKit calls the handler
/// on a thread of its own, so the loop drains this between frames
/// ([`take_activations`]) and runs each as a click on the selected row.
static ACTIVATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The activations asked for since the last call, now cleared.
pub fn take_activations() -> usize {
    ACTIVATIONS.swap(0, std::sync::atomic::Ordering::AcqRel)
}

/// Counts a Click (the default action) on the focused row. Anything else, and a
/// Click on the window or the announcement node, is ignored: focus is the app's.
struct ActivateHandler;

impl accesskit::ActionHandler for ActivateHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        if request.action == accesskit::Action::Click
            && request.target_node != ROOT_ID
            && request.target_node != ANNOUNCEMENT_ID
        {
            ACTIVATIONS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
}

/// No-op deactivation handler (AT-SPI2 / Unix only).
#[cfg(target_os = "linux")]
struct NoopDeactivationHandler;

#[cfg(target_os = "linux")]
impl accesskit::DeactivationHandler for NoopDeactivationHandler {
    fn deactivate_accessibility(&mut self) {}
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::{AppRenderer, RenderListItem};
    use sicompass_sdk::ffon::IdArray;

    /// Strip the parity sentinel (U+200B) appended by `speak_mode_change` and
    /// `announce_char` to force AccessKit tree diffs on consecutive identical
    /// announcements. Tests use this to assert the logical text without caring
    /// about parity cycle state.
    fn announced_text(r: &AppRenderer) -> Option<String> {
        r.pending_announcement
            .as_deref()
            .map(|s| s.trim_end_matches('\u{200B}').to_string())
    }

    // ---- The text field the screen reader reads ---------------------------

    fn field_renderer(text: &str, caret: usize) -> AppRenderer {
        let mut r = make_renderer_with_list(&["- <input>x</input>"]);
        r.coordinate = Coordinate::Insert;
        r.input_buffer = text.to_owned();
        r.cursor_position = caret;
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        r
    }

    /// The text of the focused field, its lines, and the caret and anchor counted in
    /// characters from the start, as the adapter would hand them to the screen reader.
    fn read_field(r: &AppRenderer) -> (String, Vec<String>, usize, usize) {
        let tree = accesskit_consumer::Tree::new(build_tree(r), true);
        let state = tree.state();
        let field = state.focus().expect("a focused node");
        assert_eq!(field.role(), Role::MultilineTextInput);
        assert!(field.supports_text_ranges());
        let selection = field.raw_text_selection().expect("a caret");
        let update = build_tree(r);
        let runs: Vec<String> = update
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::TextRun)
            .map(|(_, n)| n.value().unwrap().to_owned())
            .collect();
        assert_eq!(runs.len(), field.data().children().len());
        let global = |p: accesskit::TextPosition| {
            let run = update
                .nodes
                .iter()
                .filter(|(_, n)| n.role() == Role::TextRun)
                .position(|(id, _)| *id == p.node)
                .expect("a position in a run");
            runs[..run].iter().map(|s| s.chars().count()).sum::<usize>() + p.character_index
        };
        (
            field.document_range().text(),
            runs.clone(),
            global(selection.focus),
            global(selection.anchor),
        )
    }

    #[test]
    fn an_edited_field_is_a_text_field_with_lines_and_a_caret() {
        let r = field_renderer("héllo wörld\nsecond\n", "héllo wö".len());
        let (text, lines, caret, anchor) = read_field(&r);
        assert_eq!(text, "héllo wörld\nsecond\n");
        assert_eq!(lines, ["héllo wörld\n", "second\n", ""]);
        assert_eq!((caret, anchor), (8, 8));
    }

    #[test]
    fn the_field_carries_the_selection() {
        let mut r = field_renderer("one two", 7);
        r.selection_anchor = Some(4);
        let (_, _, caret, anchor) = read_field(&r);
        assert_eq!((caret, anchor), (7, 4));
    }

    #[test]
    fn an_empty_field_still_has_a_caret() {
        let (text, lines, caret, _) = read_field(&field_renderer("", 0));
        assert_eq!((text.as_str(), lines.len(), caret), ("", 1, 0));
    }

    /// Word starts are counted in a byte, so a long line is cut into runs.
    #[test]
    fn a_long_line_is_cut_into_runs_that_stay_one_line() {
        let long = "ab ".repeat(200);
        let r = field_renderer(&long, long.len());
        let (text, runs, caret, _) = read_field(&r);
        assert_eq!(text, long);
        assert_eq!(runs.len(), 3);
        assert_eq!(caret, 600);
        let update = build_tree(&r);
        let joined = update
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::TextRun && n.previous_on_line().is_some())
            .count();
        assert_eq!(joined, 2);
    }

    /// The lines are the ones on screen, and the space a line wrapped at is still there.
    #[test]
    fn a_wrapped_field_has_the_lines_on_screen() {
        use sicompass_sdk::input::InputLine;
        let mut r = field_renderer("one two three", 8);
        r.insert_lines = [(0, 7), (8, 13)]
            .map(|(start, end)| InputLine {
                start,
                end,
                indent_cols: 0,
            })
            .to_vec();
        r.insert_lines_text = r.input_buffer.clone();
        let (text, lines, caret, _) = read_field(&r);
        assert_eq!(text, "one two three");
        assert_eq!(lines, ["one two ", "three"]);
        assert_eq!(caret, 8);
    }

    /// The name would be said before the text. Only the input is, when it is opened.
    #[test]
    fn the_field_has_no_name() {
        for (prefix, suffix) in [("<id>7</id>First name: ", ""), ("", " km"), ("i ", "")] {
            let mut r = field_renderer("abc", 0);
            r.input_prefix = prefix.to_owned();
            r.input_suffix = suffix.to_owned();
            let update = build_tree(&r);
            let field = update.nodes.iter().find(|(id, _)| *id == update.focus);
            assert_eq!(field.unwrap().1.label(), None, "{prefix:?} {suffix:?}");
        }
    }

    /// The screen reader reads the field as it gets the focus, so the text is not said
    /// with the mode as well.
    #[test]
    fn entering_a_field_that_is_read_says_the_mode_only() {
        let mut r = field_renderer("hello", 0);
        r.speak_mode_change(Some("hello".to_owned()));
        let said = r.pending_announcement.clone().unwrap();
        assert!(!said.contains("hello"), "{said}");
        r.input_is_password = true;
        r.speak_mode_change(Some("hello".to_owned()));
        let said = r.pending_announcement.clone().unwrap();
        assert!(said.contains("*****") && !said.contains("hello"), "{said}");
    }

    #[test]
    fn leaving_the_field_puts_the_focus_back_on_the_row() {
        let mut r = field_renderer("abc", 0);
        assert_ne!(build_tree(&r).focus, ELEMENT_ID);
        r.coordinate = Coordinate::General;
        let update = build_tree(&r);
        assert_eq!(update.focus, ELEMENT_ID);
        assert!(update.nodes.iter().all(|(_, n)| n.role() != Role::TextRun));
    }

    #[test]
    fn typing_keeps_the_fields_node() {
        let mut r = field_renderer("a", 1);
        let mut ids = ElementIds::default();
        let mut focus = |r: &AppRenderer| build_tree_with_element(r, ids.for_row(r)).focus;
        let first = focus(&r);
        r.input_buffer.push('b');
        r.cursor_position = 2;
        assert_eq!(focus(&r), first);
    }

    #[test]
    fn without_a_screen_reader_that_hears_the_keyboard_the_row_stays_a_row() {
        let r = field_renderer("abc", 0);
        r.keys_heard_by_screen_reader
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let update = build_tree(&r);
        assert!(update.nodes.iter().all(|(_, n)| n.role() != Role::TextRun));
        assert_eq!(update.focus, ELEMENT_ID);
    }

    #[test]
    fn a_hidden_password_is_never_given_as_text() {
        let mut r = field_renderer("s3cret", 6);
        r.input_is_password = true;
        let update = build_tree(&r);
        assert!(update.nodes.iter().all(|(_, n)| n.role() != Role::TextRun));
        assert!(update.nodes.iter().all(|(_, n)| n.value().is_none()));
    }

    fn make_renderer_with_list(labels: &[&str]) -> AppRenderer {
        let mut r = AppRenderer::new();
        for &label in labels {
            r.total_list.push(RenderListItem {
                id: IdArray::new(),
                label: label.to_string(),
                data: None,
                nav_path: None,
                ext_prefix: None,
            });
        }
        r
    }

    /// The screen reader hears the number too, and only when the user asked for numbers.
    #[test]
    fn a_line_number_is_spoken_before_the_line() {
        use crate::app_state::LineNumbers;
        use sicompass_sdk::ffon::FfonElement;
        use sicompass_sdk::tags;
        let mut root = FfonElement::new_obj("root");
        for (n, line) in ["alpha", "beta", "gamma"].iter().enumerate() {
            let row = tags::format_input(&format!("{}{line}", tags::format_src(n)));
            root.as_obj_mut().unwrap().push(FfonElement::new_str(row));
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        let mut id = IdArray::new();
        id.push(0);
        id.push(2);
        r.current_id = id;
        crate::list::create_list_current_layer(&mut r);

        assert!(
            current_element(&r).0.starts_with("gamma"),
            "{}",
            current_element(&r).0
        );
        r.line_numbers = LineNumbers::Absolute;
        assert!(
            current_element(&r).0.starts_with("3 gamma"),
            "{}",
            current_element(&r).0
        );
        r.line_numbers = LineNumbers::Relative;
        r.list_index = 0;
        assert!(
            current_element(&r).0.starts_with("1 alpha"),
            "the cursor's own line"
        );
    }

    #[test]
    fn a_move_between_similar_rows_gets_a_fresh_node_so_orca_speaks_it() {
        let mut r =
            make_renderer_with_list(&["-p photo-01.jpg", "-p photo-02.jpg", "-p photo-03.jpg"]);
        let mut ids = ElementIds::default();
        let first = ids.for_row(&r);
        assert_eq!(
            first, ELEMENT_ID,
            "the first row is the node the initial tree has"
        );

        r.list_index = 1;
        let second = ids.for_row(&r);
        assert_ne!(second, first);

        // Going back is a new node too: alternating two ids does not get past Orca.
        r.list_index = 0;
        let third = ids.for_row(&r);
        assert_ne!(third, first);
        assert_ne!(third, second);

        // And the tree says so: focus is on it, and it is the root's child.
        let tree = build_tree_with_element(&r, third);
        assert_eq!(tree.focus, third);
        assert_eq!(tree.nodes[1].0, third);
        assert_eq!(tree.nodes[0].1.children(), &[third, ANNOUNCEMENT_ID]);
    }

    /// A search key is spoken with the row it lands on, on a fresh node, so nothing cuts it
    /// off and Orca's similarity filter does not swallow it. Even when the row stays and the
    /// same letter comes again.
    #[test]
    fn a_key_typed_into_a_search_is_said_in_front_of_the_row_every_time() {
        let mut r = make_renderer_with_list(&["-p photo.jpg"]);
        let mut ids = ElementIds::default();
        let before = ids.for_row(&r);

        r.speak_typed_then_element("p");
        let first = ids.for_row(&r);
        assert_ne!(first, before);
        assert_eq!(current_element(&r).0, "p, p photo.jpg");
        assert!(r.pending_announcement.is_none(), "one message, not two");

        r.speak_typed_then_element("p");
        let second = ids.for_row(&r);
        assert_ne!(second, first, "the same letter again");

        // Frames in between do not repeat it.
        assert_eq!(ids.for_row(&r), second);
    }

    /// A word the list does not hold finds nothing, and is said to: not a row of the whole
    /// list as if it had matched.
    #[test]
    fn a_search_that_matches_nothing_says_so_and_shows_no_rows() {
        for mode in [Coordinate::SimpleSearch, Coordinate::ExtendedSearch] {
            let mut r = make_renderer_with_list(&["-p photo.jpg", "-p other.jpg"]);
            r.coordinate = mode;
            r.search_string = "zzz".to_owned();
            r.input_buffer = "zzz".to_owned();
            crate::list::populate_list_current_layer(&mut r, "zzz");
            assert!(r.search_found_nothing(), "{mode:?}");
            assert_eq!(r.active_list_len(), 0, "{mode:?}");
            assert!(
                r.header_text().ends_with("list: 0/0"),
                "{mode:?}: {}",
                r.header_text()
            );
            assert!(r.current_list_item().is_none(), "{mode:?}");

            let mut ids = ElementIds::default();
            let before = ids.for_row(&r);
            r.speak_typed_then_element("z");
            let (spoken, _) = current_element(&r);
            let none = sicompass_sdk::localize::t("search-no-matches");
            assert_eq!(spoken, format!("z, {none}"), "{mode:?}");
            assert!(!spoken.contains("photo"), "{mode:?}: {spoken}");
            let after = ids.for_row(&r);
            assert_ne!(after, before, "{mode:?}: it is spoken");
            assert_eq!(build_tree_with_element(&r, after).focus, after, "{mode:?}");
        }
    }

    /// Clearing the word, or a word that matches, brings the rows back.
    #[test]
    fn a_search_that_matches_again_shows_its_rows() {
        let mut r = make_renderer_with_list(&["-p photo.jpg", "-p other.jpg"]);
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "zzz".to_owned();
        crate::list::populate_list_current_layer(&mut r, "zzz");
        assert!(r.search_found_nothing());

        r.search_string = "other".to_owned();
        crate::list::populate_list_current_layer(&mut r, "other");
        assert!(!r.search_found_nothing());
        assert_eq!(r.active_list_len(), 1);

        r.search_string.clear();
        crate::list::populate_list_current_layer(&mut r, "");
        assert!(!r.search_found_nothing());
        assert_eq!(r.active_list_len(), 2);
    }

    /// Palettes keep their own meaning: nothing typed there is decided by them.
    #[test]
    fn only_a_search_treats_an_empty_filter_as_nothing_found() {
        let mut r = make_renderer_with_list(&["-p photo.jpg"]);
        r.coordinate = Coordinate::Command;
        r.input_buffer = "zzz".to_owned();
        r.search_string = "zzz".to_owned();
        assert!(!r.search_found_nothing());
        assert_eq!(r.active_list_len(), 1);
    }

    #[test]
    fn a_move_takes_the_typed_key_out_of_the_speech() {
        let mut r = make_renderer_with_list(&["-p photo.jpg", "-p other.jpg"]);
        r.coordinate = Coordinate::SimpleSearch;
        r.speak_typed_then_element("p");
        assert!(current_element(&r).0.starts_with("p, "));
        crate::events::dispatch_key(
            &mut r,
            Some(sdl3::keyboard::Keycode::Down),
            sdl3::keyboard::Mod::NOMOD,
        );
        assert!(r.typed_speech.is_none());
        assert!(
            !current_element(&r).0.starts_with("p, "),
            "{}",
            current_element(&r).0
        );
    }

    /// A search with no row leaves the key alone: the screen reader says it, with nothing to
    /// cut it off, or the app does where none can hear the keyboard.
    #[test]
    fn a_search_with_no_row_says_only_the_key() {
        let mut r = AppRenderer::new();
        r.speak_typed_then_element("q");
        assert_eq!(r.typed_speech, None);
        assert_eq!(
            r.pending_announcement
                .as_deref()
                .map(|s| s.trim_end_matches('\u{200B}')),
            Some("q")
        );

        let mut r = AppRenderer::new();
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        r.speak_typed_then_element("q");
        assert_eq!(r.pending_announcement, None);
    }

    /// The same row with other text is typing, and a new node would read it all back.
    #[test]
    fn typing_in_a_row_keeps_its_node() {
        let mut r = make_renderer_with_list(&["-i a"]);
        let mut ids = ElementIds::default();
        let before = ids.for_row(&r);
        r.total_list[0].label = "-i ab".to_owned();
        assert_eq!(ids.for_row(&r), before);
    }

    /// Output arriving in a terminal moves the input row down under the same text.
    #[test]
    fn a_row_that_moves_with_the_same_text_keeps_its_node() {
        let mut r = make_renderer_with_list(&["-i prompt", "-i prompt"]);
        let mut ids = ElementIds::default();
        let before = ids.for_row(&r);
        r.list_index = 1;
        assert_eq!(ids.for_row(&r), before);
    }

    #[test]
    fn a_frame_with_nothing_new_keeps_its_node() {
        let mut r = make_renderer_with_list(&["-p a.jpg", "-p b.jpg"]);
        let mut ids = ElementIds::default();
        ids.for_row(&r);
        r.list_index = 1;
        let moved = ids.for_row(&r);
        assert_eq!(ids.for_row(&r), moved);
        assert_eq!(ids.for_row(&r), moved);
    }

    #[test]
    fn fresh_nodes_never_take_a_reserved_id() {
        let mut r = make_renderer_with_list(&["-p a.jpg", "-p b.jpg"]);
        let mut ids = ElementIds::default();
        for step in 0..1000 {
            r.list_index = step % 2;
            let id = ids.for_row(&r);
            assert!(id != ROOT_ID && id != ANNOUNCEMENT_ID);
        }
    }

    #[test]
    fn build_tree_empty_list() {
        let r = AppRenderer::new();
        let tree = build_tree(&r);
        // root + single element placeholder + announcement node
        assert_eq!(tree.nodes.len(), 3, "root + element + announcement node");
        assert_eq!(tree.nodes[0].0, ROOT_ID);
        assert_eq!(tree.focus, ROOT_ID);
        assert!(tree.tree.is_some());
    }

    #[test]
    fn build_tree_with_items() {
        let r = make_renderer_with_list(&["Files", "Tutorial", "Settings"]);
        let tree = build_tree(&r);
        // always: root + single element + announcement (regardless of list size)
        assert_eq!(tree.nodes.len(), 3);
        assert_eq!(tree.nodes[0].0, ROOT_ID);
        assert_eq!(tree.nodes[1].0, ELEMENT_ID);
        assert_eq!(tree.nodes[2].0, ANNOUNCEMENT_ID);
    }

    #[test]
    fn build_tree_focus_tracks_list_index() {
        let mut r = make_renderer_with_list(&["a", "b", "c"]);
        r.list_index = 2;
        let tree = build_tree(&r);
        // Focus always lands on ELEMENT_ID; the label reflects the selected item.
        assert_eq!(tree.focus, ELEMENT_ID);
        assert_eq!(tree.nodes[1].1.label(), Some("c"));
    }

    #[test]
    fn build_tree_focus_clamps_to_last_item() {
        let mut r = make_renderer_with_list(&["only"]);
        r.list_index = 99; // out of bounds
        let tree = build_tree(&r);
        assert_eq!(tree.focus, ELEMENT_ID);
        assert_eq!(tree.nodes[1].1.label(), Some("only"));
    }

    #[test]
    fn build_tree_item_role_is_list_item() {
        let r = make_renderer_with_list(&["x"]);
        let tree = build_tree(&r);
        let (_, item_node) = &tree.nodes[1];
        assert_eq!(item_node.role(), Role::ListItem);
    }

    #[test]
    fn build_tree_root_role_is_window() {
        let r = AppRenderer::new();
        let tree = build_tree(&r);
        let (_, root_node) = &tree.nodes[0];
        assert_eq!(root_node.role(), Role::Window);
    }

    // --- label_to_speech ---

    #[test]
    fn label_to_speech_no_space_returns_raw() {
        assert_eq!(label_to_speech("Files"), "Files");
    }

    // --- detect_language ---
    //
    // whatlang only classifies Latin-script text confidently once there's a
    // sentence or two of signal (short fragments get a low score and fall back
    // by design), so these use realistic message-length passages.

    const NL_PASSAGE: &str = "Goedemorgen, dit is een belangrijk bericht over de vergadering van volgende week. Laat ons alstublieft weten of u aanwezig kunt zijn want wij moeten de zaal op tijd reserveren.";
    const EN_PASSAGE: &str = "Good morning, this is an important message about next week's meeting. Please let us know whether you will be able to attend because we need to reserve the room in time.";
    const FR_PASSAGE: &str =
        "Bonjour, ceci est un message important concernant la réunion de la semaine prochaine.";
    const DE_PASSAGE: &str =
        "Guten Morgen, dies ist eine wichtige Nachricht über das Treffen der nächsten Woche.";

    #[test]
    fn detect_language_dutch_passage() {
        assert_eq!(detect_language(NL_PASSAGE).as_deref(), Some("nl"));
    }

    #[test]
    fn detect_language_french_passage() {
        assert_eq!(detect_language(FR_PASSAGE).as_deref(), Some("fr"));
    }

    #[test]
    fn detect_language_german_passage() {
        assert_eq!(detect_language(DE_PASSAGE).as_deref(), Some("de"));
    }

    #[test]
    fn detect_language_english_passage() {
        assert_eq!(detect_language(EN_PASSAGE).as_deref(), Some("en"));
    }

    #[test]
    fn detect_language_short_single_word_is_none() {
        // Too few words to classify — fall back to the UI locale.
        assert_eq!(detect_language("newfile.txt"), None);
    }

    #[test]
    fn detect_language_too_short_is_none() {
        // Under the minimum character threshold.
        assert_eq!(detect_language("a b c"), None);
    }

    #[test]
    fn detect_language_ignores_parity_sentinel() {
        // The trailing U+200B announcement-parity marker must not break detection.
        let with_sentinel = format!("{FR_PASSAGE}\u{200B}");
        assert_eq!(detect_language(&with_sentinel).as_deref(), Some("fr"));
    }

    #[test]
    fn label_to_speech_minus_v() {
        assert_eq!(label_to_speech("-v trip.mp4"), "v trip.mp4");
        assert_eq!(label_to_speech("-l first page"), "l first page");
        assert_eq!(label_to_speech("-pv a.jpg b.mp4"), "pv a.jpg b.mp4");
    }

    #[test]
    fn label_to_speech_minus_i() {
        assert_eq!(label_to_speech("-i newfile.txt"), "i newfile.txt");
    }

    #[test]
    fn label_to_speech_bare_minus() {
        assert_eq!(label_to_speech("- something"), "something");
        // The row's own text is not a second prefix.
        assert_eq!(label_to_speech("- -v verbose"), "-v verbose");
    }

    /// The dash is not said, so a row with nothing in it says it is blank.
    #[test]
    fn label_to_speech_empty_row_is_blank() {
        assert_eq!(
            label_to_speech("- "),
            crate::handlers::localized("speech-blank-line", "blank")
        );
    }

    #[test]
    fn label_to_speech_plus_l() {
        assert_eq!(label_to_speech("+l foo"), "ra l foo");
        assert_eq!(label_to_speech("+ foo"), "ra foo");
        assert_eq!(label_to_speech("+R foo"), "ra R foo");
        assert_eq!(label_to_speech("-c foo"), "c foo");
        assert_eq!(label_to_speech("-cl foo"), "cl foo");
        assert_eq!(label_to_speech("+cc foo"), "ra cc foo");
        assert_eq!(label_to_speech("-rcb foo"), "rcb foo");
        // A choice and a row with more inside are told apart.
        assert_eq!(label_to_speech("-r foo"), "r foo");
    }

    #[test]
    fn label_to_speech_unknown_prefix_drops_prefix() {
        // Matches C render.c:220-221: unknown prefix → speak only the content.
        assert_eq!(label_to_speech("-z thing"), "thing");
    }

    #[test]
    fn label_to_speech_timeline_head_arrow_says_current() {
        assert_eq!(
            label_to_speech("> nav ArrowRight /home/nico"),
            "current nav ArrowRight /home/nico",
        );
    }

    #[test]
    fn label_to_speech_timeline_redo_branch_dot_says_undone() {
        assert_eq!(
            label_to_speech("\u{00B7} nav ArrowRight /home/nico"),
            "undone nav ArrowRight /home/nico",
        );
    }

    #[test]
    fn label_to_speech_timeline_head_minus_arrow_says_minus_current() {
        assert_eq!(
            label_to_speech("- > nav ArrowRight /home/nico"),
            "current nav ArrowRight /home/nico",
        );
    }

    #[test]
    fn label_to_speech_timeline_redo_minus_dot_says_minus_undone() {
        assert_eq!(
            label_to_speech("- \u{00B7} nav ArrowRight /home/nico"),
            "undone nav ArrowRight /home/nico",
        );
    }

    #[test]
    fn build_tree_translates_list_item_names() {
        // First item (index 0)
        let r = make_renderer_with_list(&["-i newfile.txt", "+l dir"]);
        let tree = build_tree(&r);
        assert_eq!(tree.nodes[1].1.label(), Some("i newfile.txt"));
        // Second item (index 1)
        let mut r2 = make_renderer_with_list(&["-i newfile.txt", "+l dir"]);
        r2.list_index = 1;
        let tree2 = build_tree(&r2);
        assert_eq!(tree2.nodes[1].1.label(), Some("ra l dir"));
    }

    #[test]
    fn build_tree_item_labels_match() {
        // First item (index 0)
        let r = make_renderer_with_list(&["Files", "Tutorial"]);
        let tree = build_tree(&r);
        assert_eq!(tree.nodes[1].1.label(), Some("Files"));
        // Second item (index 1)
        let mut r2 = make_renderer_with_list(&["Files", "Tutorial"]);
        r2.list_index = 1;
        let tree2 = build_tree(&r2);
        assert_eq!(tree2.nodes[1].1.label(), Some("Tutorial"));
    }

    // --- per-item language tagging ---

    #[test]
    fn build_tree_element_language_detected_from_content() {
        // A Dutch item is tagged "nl" regardless of the UI locale. The "-"
        // FFON prefix is stripped before detection by `speech_content`.
        let label = format!("- {NL_PASSAGE}");
        let r = make_renderer_with_list(&[label.as_str()]);
        let tree = build_tree(&r);
        assert_eq!(tree.nodes[1].1.language(), Some("nl"));
    }

    #[test]
    fn build_tree_element_language_falls_back_to_ui_locale() {
        // Short, undetectable content keeps the active UI locale's voice.
        let r = make_renderer_with_list(&["-i newfile.txt"]);
        let tree = build_tree(&r);
        let ui = sicompass_sdk::localize::current_locale();
        assert_eq!(tree.nodes[1].1.language(), Some(ui.as_str()));
    }

    #[test]
    fn build_tree_announcement_language_is_ui_locale() {
        let mut r = AppRenderer::new();
        r.pending_announcement = Some("search".to_string());
        let tree = build_tree(&r);
        let ui = sicompass_sdk::localize::current_locale();
        let ann = tree
            .nodes
            .iter()
            .find(|(id, _)| *id == ANNOUNCEMENT_ID)
            .unwrap();
        assert_eq!(ann.1.language(), Some(ui.as_str()));
    }

    /// The login screen is not sicompass, and the screen reader must not call
    /// it that.
    #[test]
    fn build_tree_root_name_is_the_embedders() {
        let mut r = AppRenderer::new();
        r.a11y_name = "loginsicompass".to_owned();
        let tree = build_tree(&r);
        assert_eq!(tree.nodes[0].1.label(), Some("loginsicompass"));
    }

    #[test]
    fn build_tree_root_name_is_sicompass() {
        let r = AppRenderer::new();
        let tree = build_tree(&r);
        assert_eq!(tree.nodes[0].1.label(), Some("sicompass"));
    }

    #[test]
    fn build_tree_has_correct_tree() {
        let r = AppRenderer::new();
        let tree = build_tree(&r);
        assert!(tree.tree.is_some());
        assert_eq!(tree.tree.unwrap().root, ROOT_ID);
    }

    // --- announcement live-region ---

    #[test]
    fn build_tree_includes_announcement_node_always() {
        // The announcement node is always present; when pending it carries the text.
        let mut r = AppRenderer::new();
        r.pending_announcement = Some("search".to_string());
        let tree = build_tree(&r);
        let ann = tree.nodes.iter().find(|(id, _)| *id == ANNOUNCEMENT_ID);
        assert!(ann.is_some(), "announcement node should always be present");
        let (_, node) = ann.unwrap();
        assert_eq!(node.label().unwrap(), "search");
        assert_eq!(node.live(), Some(accesskit::Live::Polite));
    }

    #[test]
    fn build_tree_announcement_node_empty_when_no_pending() {
        // The announcement node is still in the tree but with empty name when idle.
        let r = AppRenderer::new();
        let tree = build_tree(&r);
        let ann = tree.nodes.iter().find(|(id, _)| *id == ANNOUNCEMENT_ID);
        assert!(ann.is_some(), "announcement node should always be present");
        let (_, node) = ann.unwrap();
        assert_eq!(node.label().unwrap_or(""), "");
        assert_eq!(node.live(), Some(accesskit::Live::Polite));
    }

    // --- AppRenderer::speak_mode_change ---

    #[test]
    fn speak_mode_change_simple_search_no_context() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::SimpleSearch;
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("search mode"));
    }

    #[test]
    fn speak_mode_change_with_context() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Insert;
        r.speak_mode_change(Some("filename.txt".to_string()));
        assert_eq!(
            announced_text(&r).as_deref(),
            Some("insert mode - filename.txt")
        );
    }

    fn element_role(tree: &TreeUpdate) -> Role {
        tree.nodes
            .iter()
            .find(|(id, _)| *id == ELEMENT_ID)
            .map(|(_, n)| n.role())
            .expect("element node")
    }

    /// Orca echoes typed keys unless the focused object is password text, so a
    /// password being typed must be one. Resting on the row it is a plain row:
    /// otherwise Orca adds "password text" to what the row already says.
    #[test]
    fn a_password_row_is_a_password_field_only_while_typed_into() {
        use sicompass_sdk::ffon::FfonElement;
        use sicompass_sdk::tags;

        let mut r = make_renderer_with_list(&["+R User", "-i Password:", "-b Suspend"]);
        let mut root = FfonElement::new_obj("login".to_owned());
        let o = root.as_obj_mut().unwrap();
        o.push(FfonElement::Str("User".to_owned()));
        o.push(FfonElement::Str(format!(
            "Password: {}",
            tags::format_password("")
        )));
        o.push(FfonElement::Str(
            "<button>suspend</button>Suspend".to_owned(),
        ));
        r.ffon = vec![root];
        r.current_id = IdArray::new();
        r.current_id.push(0);

        r.current_id.push(1);
        r.list_index = 1;
        assert_eq!(
            element_role(&build_tree(&r)),
            Role::ListItem,
            "resting on the password row, no role name to speak"
        );

        // Insert mode on it, as `populate_input_buffer` sets up.
        r.input_is_password = true;
        assert_eq!(element_role(&build_tree(&r)), Role::PasswordInput);

        r.input_is_password = false;
        r.current_id.set_last(2);
        r.list_index = 2;
        assert_eq!(element_role(&build_tree(&r)), Role::ListItem);
    }

    #[test]
    fn a_password_being_edited_is_a_password_field_wherever_the_cursor_is() {
        let mut r = make_renderer_with_list(&["-i Password:"]);
        assert_eq!(element_role(&build_tree(&r)), Role::ListItem);
        r.input_is_password = true;
        assert_eq!(element_role(&build_tree(&r)), Role::PasswordInput);
    }

    /// Revealed by the embedder, the password is shown, so the screen reader
    /// may echo it like any other field being typed into.
    #[test]
    fn a_revealed_password_being_edited_is_not_a_password_field() {
        let mut r = make_renderer_with_list(&["-i Password:"]);
        r.input_is_password = true;
        r.password_revealed = true;
        assert_eq!(element_role(&build_tree(&r)), Role::ListItem);
        r.password_revealed = false;
        assert_eq!(element_role(&build_tree(&r)), Role::PasswordInput);
    }

    #[test]
    fn speak_mode_change_speaks_a_revealed_password() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Insert;
        r.input_is_password = true;
        r.password_revealed = true;
        r.speak_mode_change(Some("s3cr3t".to_string()));
        assert_eq!(announced_text(&r).as_deref(), Some("insert mode - s3cr3t"));
    }

    #[test]
    fn speak_mode_change_masks_password_context() {
        let _g = crate::app_state::locale_test_lock();
        // A password field's value must never be spoken: the context is masked
        // to one asterisk per character.
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Insert;
        r.input_is_password = true;
        r.speak_mode_change(Some("s3cr3t".to_string()));
        assert_eq!(announced_text(&r).as_deref(), Some("insert mode - ******"));
    }

    #[test]
    fn announce_char_masks_password() {
        let _g = crate::app_state::locale_test_lock();
        // Each typed/cursored character is echoed as `*` while editing a
        // password, not the real character.
        let mut r = AppRenderer::new();
        r.input_is_password = true;
        crate::handlers::announce_char(&mut r, 'k');
        assert_eq!(announced_text(&r).as_deref(), Some("*"));
        // Non-password edits announce the real character.
        r.input_is_password = false;
        crate::handlers::announce_char(&mut r, 'k');
        assert_eq!(announced_text(&r).as_deref(), Some("k"));
    }

    #[test]
    fn speak_mode_change_empty_context_gives_mode_only() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Command;
        r.speak_mode_change(Some(String::new()));
        assert_eq!(announced_text(&r).as_deref(), Some("command mode"));
    }

    #[test]
    fn speak_mode_change_controls_palette_reads_controls() {
        let _g = crate::app_state::locale_test_lock();
        // The `c` window-controls palette reuses Coordinate::Command but is
        // distinguished by CommandPhase::Controls; it must announce "controls",
        // not "command".
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Command;
        r.current_command = crate::app_state::CommandPhase::Controls;
        r.speak_mode_change(Some(String::new()));
        assert_eq!(announced_text(&r).as_deref(), Some("controls mode"));
    }

    #[test]
    fn speak_mode_change_names_each_colon_layer() {
        let _g = crate::app_state::locale_test_lock();
        // One name per colon layer, so the screen reader says which one answered.
        for (coord, want) in [
            (crate::app_state::Coordinate::Command, "command mode"),
            (
                crate::app_state::Coordinate::SessionFirstCommand,
                "first command mode",
            ),
            (
                crate::app_state::Coordinate::SecondCommand,
                "second command mode",
            ),
        ] {
            let mut r = AppRenderer::new();
            r.coordinate = coord;
            r.speak_mode_change(Some(String::new()));
            assert_eq!(announced_text(&r).as_deref(), Some(want), "{coord:?}");
        }
    }

    #[test]
    fn the_second_layer_is_no_longer_a_homophone_of_insert_mode() {
        // It used to announce through `mode-insert-palette`, whose value was
        // byte-identical to `mode-insert` in every bundle — so by ear the skills
        // palette and real Insert mode were the same mode.
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::SecondCommand;
        r.speak_mode_change(None);
        let second = announced_text(&r);

        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Insert;
        r.speak_mode_change(None);
        assert_ne!(second, announced_text(&r));
    }

    #[test]
    fn speak_mode_change_general() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new(); // default is General
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("general mode"));
    }

    #[test]
    fn speak_mode_change_insert_with_context() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Insert;
        r.speak_mode_change(Some("Documents".to_string()));
        assert_eq!(
            announced_text(&r).as_deref(),
            Some("insert mode - Documents")
        );
    }

    #[test]
    fn speak_mode_change_normal() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Normal;
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("normal mode"));
    }

    #[test]
    fn speak_mode_change_visual() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Visual;
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("visual mode"));
    }

    #[test]
    fn speak_mode_change_extended_search() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::ExtendedSearch;
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("extended search mode"));
    }

    #[test]
    fn speak_mode_change_scroll() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Scroll;
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("scroll mode"));
    }

    #[test]
    fn speak_mode_change_dashboard() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::Dashboard;
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("dashboard mode"));
    }

    #[test]
    fn speak_mode_change_input_search() {
        let _g = crate::app_state::locale_test_lock();
        let mut r = AppRenderer::new();
        r.coordinate = crate::app_state::Coordinate::InputSearch;
        r.speak_mode_change(None);
        assert_eq!(announced_text(&r).as_deref(), Some("input search mode"));
    }

    // -----------------------------------------------------------------------
    // macOS: the single announcement channel
    // -----------------------------------------------------------------------

    #[cfg(target_os = "macos")]
    mod macos {
        use super::*;

        /// Advance the channel the way `update_if_active` does, and return what
        /// the live region would carry.
        fn publish(channel: &mut SpeechChannel, r: &AppRenderer) -> String {
            *channel = channel.next(r);
            channel.published.value.clone()
        }

        fn announcement_value(tree: &TreeUpdate) -> Option<String> {
            let (id, node) = tree.nodes.last().expect("announcement node");
            assert_eq!(*id, ANNOUNCEMENT_ID);
            node.value().map(|v| v.to_string())
        }

        #[test]
        fn tree_shape_is_root_anchor_announcement() {
            let r = make_renderer_with_list(&["a"]);
            let tree = build_tree_macos(&r, "hello", "en");
            assert_eq!(tree.nodes.len(), 3);
            assert_eq!(tree.nodes[0].0, ROOT_ID);
            assert_eq!(tree.nodes[1].0, ELEMENT_ID);
            assert_eq!(tree.nodes[2].0, ANNOUNCEMENT_ID);
        }

        #[test]
        fn announcement_node_carries_value_and_anchor_does_not() {
            let r = make_renderer_with_list(&["a"]);
            let tree = build_tree_macos(&r, "hello", "en");
            // accesskit_macos announces a live region by its label, and a
            // `Role::Label`'s label is its value.
            assert_eq!(announcement_value(&tree).as_deref(), Some("hello"));
            assert_eq!(tree.nodes[2].1.role(), Role::Label);
            assert_eq!(tree.nodes[2].1.live(), Some(Live::Polite));
            // The anchor stays label-only: a value there would post an extra
            // NSAccessibilityValueChanged for the focused node.
            assert_eq!(tree.nodes[1].1.label(), Some("a"));
            assert!(tree.nodes[1].1.value().is_none());
        }

        #[test]
        fn empty_spoken_leaves_value_unset() {
            let r = make_renderer_with_list(&["a"]);
            let tree = build_tree_macos(&r, "", "");
            // None, not Some(""), so no announcement is posted at startup.
            assert!(announcement_value(&tree).is_none());
        }

        #[test]
        fn focus_is_the_anchor_even_when_list_is_empty() {
            // Role::Window is excluded by can_be_focused, so focusing the root
            // would leave accessibilityFocusedUIElement nil.
            let tree = build_tree_macos(&AppRenderer::new(), "", "");
            assert_eq!(tree.focus, ELEMENT_ID);
            let tree = build_tree_macos(&make_renderer_with_list(&["a"]), "", "");
            assert_eq!(tree.focus, ELEMENT_ID);
        }

        #[test]
        fn an_edited_field_is_the_focus_and_the_announcement_stays() {
            let tree = build_tree_macos(&field_renderer("abc", 3), "c", "en");
            assert_eq!(tree.focus, field_id(ELEMENT_ID));
            assert_eq!(announcement_value(&tree).as_deref(), Some("c"));
            let tree = accesskit_consumer::Tree::new(tree, true);
            let field = tree.state().focus().expect("a focused node");
            assert_eq!(field.role(), Role::MultilineTextInput);
            assert_eq!(field.document_range().text(), "abc");
        }

        #[test]
        fn announcement_wins_over_element_label() {
            let mut r = make_renderer_with_list(&["item"]);
            r.speak_mode_change(None);
            let expected = r.pending_announcement.clone().unwrap();
            let mut channel = SpeechChannel::default();
            assert_eq!(publish(&mut channel, &r), expected);
        }

        /// VoiceOver reads the row from the anchor's title change: the live
        /// region saying it too would say every row twice.
        #[test]
        fn a_row_move_puts_nothing_in_the_live_region() {
            let mut r = make_renderer_with_list(&["first", "second"]);
            let mut channel = SpeechChannel::default();
            assert_eq!(publish(&mut channel, &r), "");
            r.list_index = 1;
            assert_eq!(publish(&mut channel, &r), "");
            let tree = build_tree_macos(&r, "", "");
            assert_eq!(tree.nodes[1].1.label(), Some("second"));
        }

        /// What VoiceOver gets is what accesskit_macos 0.27 announces: the
        /// live region's label, as the consumer works it out.
        #[test]
        fn the_live_region_is_announced_by_what_it_carries() {
            let r = make_renderer_with_list(&["a"]);
            let tree = accesskit_consumer::Tree::new(build_tree_macos(&r, "hello", "en"), true);
            let state = tree.state();
            let ann = state
                .root()
                .children()
                .find(|n| n.live() != Live::Off)
                .expect("the live region");
            assert!(ann.label_comes_from_value());
            assert_eq!(ann.value().as_deref(), Some("hello"));
        }

        #[test]
        fn unchanged_state_republishes_verbatim() {
            let r = make_renderer_with_list(&["only"]);
            let mut channel = SpeechChannel::default();
            let first = publish(&mut channel, &r);
            // Identical value => no tree diff => no repeated announcement.
            assert_eq!(publish(&mut channel, &r), first);
            assert_eq!(publish(&mut channel, &r), first);
        }

        #[test]
        fn repeated_identical_announcement_still_changes_the_value() {
            let mut r = AppRenderer::new();
            r.speak_mode_change(None);
            let mut channel = SpeechChannel::default();
            let first = publish(&mut channel, &r);
            // Same text, opposite parity sentinel: the value must differ or
            // accesskit_macos suppresses the second announcement.
            r.speak_mode_change(None);
            let second = publish(&mut channel, &r);
            assert_ne!(first, second);
            assert_eq!(
                first.trim_end_matches(PARITY_SENTINEL),
                second.trim_end_matches(PARITY_SENTINEL)
            );
        }

        #[test]
        fn filter_mode_item_is_not_spoken_twice() {
            // speak_current_element pushes the selected item through
            // pending_announcement *with* a parity sentinel. The next frame
            // must not re-publish the same item as a bare element label.
            let mut r = make_renderer_with_list(&["alpha", "beta"]);
            r.list_index = 1;
            r.speak_current_element();
            let mut channel = SpeechChannel::default();
            let announced = publish(&mut channel, &r);
            assert_eq!(announced.trim_end_matches(PARITY_SENTINEL), "beta");
            assert_eq!(publish(&mut channel, &r), announced, "spoken twice");
        }

        /// An announcement must not be followed by a re-read of the unchanged
        /// element label.  VoiceOver replaces a queued medium-priority
        /// announcement with the next one, so a spurious follow-up one frame
        /// later (~16 ms) swallows whatever was just said.
        #[test]
        fn announcement_is_not_followed_by_an_element_re_read() {
            // Single token: `label_to_speech` treats a leading word as a list
            // prefix and drops it, which would obscure what this test checks.
            let mut r = make_renderer_with_list(&["alpha"]);
            let mut channel = SpeechChannel::default();
            // Settle first, as normal-mode navigation does.
            assert_eq!(publish(&mut channel, &r), "");

            r.speak_mode_change(None);
            let spoken = publish(&mut channel, &r);
            assert_ne!(spoken, "alpha");
            assert!(!spoken.is_empty());
            // The next frames must republish it verbatim, not the list item.
            assert_eq!(publish(&mut channel, &r), spoken);
            assert_eq!(publish(&mut channel, &r), spoken);
        }

        /// Ctrl+W (whereami): the position must survive, not be
        /// replaced by the list item one frame later.
        #[test]
        fn whereami_survives_the_next_frame() {
            let mut r = make_renderer_with_list(&["alpha", "beta"]);
            let mut channel = SpeechChannel::default();
            publish(&mut channel, &r);
            r.speak_focus_position();
            let position = publish(&mut channel, &r);
            assert_eq!(publish(&mut channel, &r), position, "clobbered by re-read");
        }

        /// Typing in Insert mode echoes one character per keystroke; each echo
        /// must be the last thing published until the next keystroke.
        #[test]
        fn typed_characters_are_echoed_one_per_keystroke() {
            let mut r = make_renderer_with_list(&["alpha"]);
            let mut channel = SpeechChannel::default();
            publish(&mut channel, &r);

            for ch in ['a', 'b', 'c'] {
                crate::handlers::announce_char(&mut r, ch);
                let echoed = publish(&mut channel, &r);
                assert_eq!(
                    echoed.trim_end_matches(PARITY_SENTINEL),
                    ch.to_string(),
                    "keystroke not echoed"
                );
                // Idle frame between keystrokes: nothing new may be published.
                assert_eq!(publish(&mut channel, &r), echoed);
            }
        }

        /// Entering Insert mode speaks the mode plus the existing text, and that
        /// must not be clobbered either.
        #[test]
        fn insert_mode_entry_announces_the_existing_text() {
            let mut r = make_renderer_with_list(&["alpha"]);
            r.coordinate = crate::app_state::Coordinate::Insert;
            let mut channel = SpeechChannel::default();
            publish(&mut channel, &r);

            r.speak_mode_change(Some("existing".to_string()));
            let spoken = publish(&mut channel, &r);
            assert!(spoken.contains("existing"), "existing text not spoken");
            assert_eq!(publish(&mut channel, &r), spoken);
        }

        #[test]
        fn stale_announcement_does_not_resurface_after_navigation() {
            // pending_announcement is never cleared, so after a move it must
            // stay what was already published: the same value posts nothing.
            let mut r = make_renderer_with_list(&["alpha", "beta"]);
            r.speak_mode_change(None);
            let mut channel = SpeechChannel::default();
            let mode = publish(&mut channel, &r);
            r.list_index = 1;
            assert_eq!(publish(&mut channel, &r), mode);
            assert_eq!(publish(&mut channel, &r), mode);
        }

        /// VoiceOver says nothing of the caret in a text field of ours, so on
        /// macOS the field stays the anchor and the app says the moves.
        #[test]
        fn the_app_says_the_keys_and_the_moves_in_a_field() {
            let mut r = make_renderer_with_list(&["- <input>x</input>"]);
            r.coordinate = Coordinate::Insert;
            r.input_buffer = "ab".to_owned();
            r.cursor_position = 2;
            let echo = std::sync::Arc::new(crate::typing_echo::TypingEcho::default());
            echo.start(&r.keys_heard_by_screen_reader);
            assert!(!r.screen_reader_reads_field());
            assert_eq!(build_tree_macos(&r, "", "").focus, ELEMENT_ID);

            let mut channel = SpeechChannel::default();
            publish(&mut channel, &r);
            crate::handlers::announce_typed_text(&mut r, "c");
            assert_eq!(
                publish(&mut channel, &r).trim_end_matches(PARITY_SENTINEL),
                "c"
            );
            crate::handlers::handle_text_cursor_left(&mut r);
            assert_eq!(
                publish(&mut channel, &r).trim_end_matches(PARITY_SENTINEL),
                "b"
            );
        }
    }
}

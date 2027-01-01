//! The levels below the current list that scroll mode shows and the user has not opened.
//!
//! Most providers hand a folder, room or note over as an `Obj` with no children and fill
//! it on Right (`navigate_right_raw`). Scroll mode only shows what is in the tree, so it
//! has them loaded ([`SubtreeWalk`]). The app waits on every provider call, so scroll
//! mode opens at once with what a first moment loads, and the rest comes a few calls per
//! frame ([`drain`]). What is being read stays where it is when rows come in above it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};
use sicompass_sdk::tags;

use crate::app_state::{AppRenderer, Coordinate};
use crate::handlers::{active_path_is_filesystem, in_session_view, sdl_ticks};
use crate::list;
use crate::provider::{LevelTexts, RowSegment};

/// How far scroll mode's prefetch walks below the current list, in levels.
pub(crate) const SCROLL_PREFETCH_MAX_DEPTH: usize = 4;
/// The prefetch stops fetching once the tree under the current list holds
/// this many elements.
pub(crate) const SCROLL_PREFETCH_MAX_ELEMENTS: usize = 5000;
/// Budget for the prefetch, in time spent on it. Checked before each fetch: the app
/// waits on every provider call, so one slow call can still overrun it.
const SCROLL_PREFETCH_BUDGET: Duration = Duration::from_millis(500);
/// How much of it goes into one frame. The tests of what is loaded look right after the
/// key, so there it is all of it.
const FRAME_SHARE: Duration = if cfg!(test) {
    SCROLL_PREFETCH_BUDGET
} else {
    Duration::from_millis(8)
};
/// How often the page is built again while rows come in.
const SHOW_EVERY_MS: u64 = 100;

/// Load the levels under the current list that the user has not opened yet, all at once,
/// so Ctrl+F can find them when the provider has no walk of its own
/// ([`crate::live_search`]).
pub(crate) fn prefetch_subtree(r: &mut AppRenderer) {
    if let Some(mut walk) = SubtreeWalk::new(r) {
        walk.go_on(r, SCROLL_PREFETCH_BUDGET);
    }
}

/// A walk over the levels under a list that loads the ones the user has not opened yet.
///
/// Each empty `Obj` is fetched the way Right does it (`push_path`, `fetch`, `pop_path`)
/// and the result grafted on, breadth first, so the levels nearest the cursor fill before
/// the caps above stop the walk.
///
/// Skipped where a fetch would not be a plain read of that level: a provider
/// that opts out (`allows_scroll_prefetch`), one whose `fetch` ignores the path
/// (`fetch_ignores_path`), a session view (its `fetch` returns the whole
/// conversation at any depth, and a session row opens a view rather than a
/// level), `<link>` objects (a web fetch) and `meta`.
/// An `Obj` that comes back empty stays empty, without Right's `i`
/// placeholder, so scroll mode does not list it; Right still fetches it.
struct SubtreeWalk {
    provider_idx: usize,
    use_input_name: bool,
    /// The `Obj`s still to visit: the id of each and the segments from the list the walk
    /// started on down to it.
    queue: VecDeque<(IdArray, Vec<RowSegment>)>,
    elements: usize,
    spent: Duration,
    /// Something was grafted on since this was last cleared.
    added: bool,
}

/// An `Obj` worth visiting.
fn worth_a_visit(key: &str) -> bool {
    !tags::has_link(key) && !tags::has_meta(key)
}

impl SubtreeWalk {
    /// The walk under the current list, `None` when it has nothing to load.
    fn new(r: &AppRenderer) -> Option<Self> {
        let provider_idx =
            crate::provider::active_provider_index(r).filter(|&i| i < r.providers.len())?;
        let provider = r.providers[provider_idx].as_ref();
        if r.current_id.depth() < 2
            || !provider.allows_scroll_prefetch()
            || crate::provider::fetch_ignores_path(provider)
            || in_session_view(r)
        {
            return None;
        }
        let rows = get_ffon_at_id(&r.ffon, &r.current_id)?;
        if rows.len() >= SCROLL_PREFETCH_MAX_ELEMENTS {
            return None;
        }
        let use_input_name = active_path_is_filesystem(r);
        let texts = LevelTexts::of(rows, use_input_name);
        let mut queue = VecDeque::new();
        for (i, elem) in rows.iter().enumerate() {
            if let FfonElement::Obj(o) = elem
                && worth_a_visit(&o.key)
            {
                let mut id = r.current_id.clone();
                id.set_last(i);
                queue.push_back((id, vec![texts.segment(&o.key)]));
            }
        }
        Some(SubtreeWalk {
            provider_idx,
            use_input_name,
            queue,
            elements: rows.len(),
            spent: Duration::ZERO,
            added: false,
        })
    }

    /// Walk on for `share`, at least one fetch. Returns whether the walk is over.
    fn go_on(&mut self, r: &mut AppRenderer, share: Duration) -> bool {
        let started = Instant::now();
        let path_before = crate::provider::current_path(r).to_owned();
        let over = self.walk(r, started, share);
        self.spent += started.elapsed();
        // Every push in the walk was popped, but a provider whose `pop_path` does not
        // undo its `push_path` exactly would leave the user somewhere else.
        if crate::provider::current_path(r) != path_before {
            crate::provider::set_provider_path(r, &path_before);
        }
        over
    }

    fn walk(&mut self, r: &mut AppRenderer, started: Instant, share: Duration) -> bool {
        let mut fetched = false;
        while let Some((id, segments)) = self.queue.pop_front() {
            let last = id.last().unwrap_or(0);
            let loaded = matches!(
                get_ffon_at_id(&r.ffon, &id).and_then(|s| s.get(last)),
                Some(FfonElement::Obj(o)) if !o.children.is_empty()
            );
            if !loaded {
                if self.elements >= SCROLL_PREFETCH_MAX_ELEMENTS
                    || self.spent + started.elapsed() >= SCROLL_PREFETCH_BUDGET
                {
                    return true;
                }
                if fetched && started.elapsed() >= share {
                    self.queue.push_front((id, segments));
                    return false;
                }
                fetched = true;
                for segment in &segments {
                    crate::provider::push_row(r, segment);
                }
                let children = r.providers[self.provider_idx].fetch();
                let _ = r.providers[self.provider_idx].take_error();
                for _ in &segments {
                    crate::provider::pop_path(r);
                }
                if children.is_empty() {
                    continue;
                }
                if let Some(siblings) = crate::provider::get_ffon_at_id_mut(&mut r.ffon, &id)
                    && let Some(FfonElement::Obj(obj)) = siblings.get_mut(last)
                {
                    obj.children = children;
                    self.added = true;
                }
            }
            let Some(FfonElement::Obj(obj)) =
                get_ffon_at_id(&r.ffon, &id).and_then(|s| s.get(last))
            else {
                continue;
            };
            if !loaded {
                self.elements += obj.children.len();
            }
            if segments.len() >= SCROLL_PREFETCH_MAX_DEPTH {
                continue;
            }
            let texts = LevelTexts::of(&obj.children, self.use_input_name);
            for (i, child) in obj.children.iter().enumerate() {
                if let FfonElement::Obj(o) = child
                    && worth_a_visit(&o.key)
                {
                    let mut child_id = id.clone();
                    child_id.push(i);
                    let mut child_segments = segments.clone();
                    child_segments.push(texts.segment(&o.key));
                    self.queue.push_back((child_id, child_segments));
                }
            }
        }
        true
    }
}

/// Scroll mode is open, and the walk for it is not over.
pub(crate) struct ScrollFill {
    walk: SubtreeWalk,
    base_id: IdArray,
    /// The list as the walk last had it built. Another one is somebody else's.
    revision: u64,
    shown_at: u64,
}

/// Scroll mode opens: load what one frame has room for, and leave the rest to [`drain`].
pub(crate) fn start(r: &mut AppRenderer) {
    start_for(r, FRAME_SHARE);
}

pub(crate) fn start_for(r: &mut AppRenderer, share: Duration) {
    r.scroll_fill = None;
    let Some(mut walk) = SubtreeWalk::new(r) else {
        return;
    };
    if !walk.go_on(r, share) {
        walk.added = false;
        r.scroll_fill = Some(ScrollFill {
            walk,
            base_id: r.current_id.clone(),
            revision: 0,
            shown_at: 0,
        });
    }
}

/// The page was built with what is loaded so far.
pub(crate) fn shown(r: &mut AppRenderer) {
    if let Some(fill) = r.scroll_fill.as_mut() {
        fill.revision = r.list_revision;
        fill.shown_at = sdl_ticks();
    }
}

/// Every frame: load a little more of the page, and show it every now and then.
pub fn drain(r: &mut AppRenderer) {
    drain_for(r, FRAME_SHARE);
}

pub(crate) fn drain_for(r: &mut AppRenderer, share: Duration) {
    let Some(mut fill) = r.scroll_fill.take() else {
        return;
    };
    // The user left, or the list was built again: from a tree that may be another one.
    if !matches!(r.coordinate, Coordinate::Scroll | Coordinate::ScrollSearch)
        || fill.revision != r.list_revision
        || fill.base_id != r.current_id
    {
        return;
    }
    let over = fill.walk.go_on(r, share);
    let due = over || sdl_ticks().saturating_sub(fill.shown_at) >= SHOW_EVERY_MS;
    if due && std::mem::take(&mut fill.walk.added) {
        r.scroll_anchor = crate::view::scroll_anchor(r);
        let level = r.level_aside.take();
        let error = std::mem::take(&mut r.error_message);
        list::create_list_current_layer(r);
        r.error_message = error;
        r.level_aside = level;
        fill.revision = r.list_revision;
        fill.shown_at = sdl_ticks();
    }
    // Keeps the frames coming while there is more to load.
    r.needs_redraw = true;
    if !over {
        r.scroll_fill = Some(fill);
    }
}

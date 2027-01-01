//! Provider registry helpers — equivalent to `provider.c` (app-level glue).
//!
//! These functions operate on `AppRenderer` and delegate to the SDK `Provider` trait.

use crate::app_state::AppRenderer;
use sicompass_sdk::provider::Provider;

// ---------------------------------------------------------------------------
// Active provider
// ---------------------------------------------------------------------------

/// Return the index of the active provider (from `current_id.ids[0]`).
pub fn active_provider_index(renderer: &AppRenderer) -> Option<usize> {
    renderer.current_id.get(0)
}

/// Mutable reference to the currently active provider.
pub fn get_active_provider(renderer: &mut AppRenderer) -> Option<&mut Box<dyn Provider>> {
    let idx = renderer.current_id.get(0)?;
    renderer.providers.get_mut(idx)
}

/// Immutable reference to the currently active provider.
pub fn get_active_provider_ref(renderer: &AppRenderer) -> Option<&dyn Provider> {
    let idx = renderer.current_id.get(0)?;
    renderer.providers.get(idx).map(|p| p.as_ref())
}

// ---------------------------------------------------------------------------
// Path management
// ---------------------------------------------------------------------------

/// Push a path segment to the active provider (called when navigating right
/// into a provider-managed level that uses lazy fetching).
pub fn push_path(renderer: &mut AppRenderer, segment: &str) {
    if let Some(p) = get_active_provider(renderer) {
        p.push_path(segment);
    }
}

/// The id a provider gave a row, `<id>5</id>` in front of its `<input>`. Only there:
/// what is inside the field is the user's own text, which may look like one.
pub(crate) fn row_id(raw: &str) -> Option<String> {
    let prefix = raw.split("<input>").next().unwrap_or(raw);
    sicompass_sdk::tags::extract_id(prefix)
}

/// What tells a row apart from another that says the same: its id, or that it is the meta of
/// its list, which has none.
fn row_identity(raw: &str) -> Option<String> {
    if sicompass_sdk::tags::has_meta(raw) {
        return Some(raw.to_owned());
    }
    row_id(raw)
}

/// A row the cursor goes into, as a provider is told of it by [`push_row`].
#[derive(Clone, Debug)]
pub(crate) struct RowSegment {
    /// What the row says (`handlers::nav_segment`), which is what a provider goes by.
    text: String,
    /// The row itself, where it has an id or is a meta and another row on its level says
    /// the same.
    raw: Option<String>,
}

/// How often each text stands on a level, to know which rows [`push_row`] must tell
/// apart. Empty where no row has an id, since there is nothing to tell them apart by.
pub(crate) struct LevelTexts {
    counts: std::collections::HashMap<String, usize>,
    use_input_name: bool,
}

impl LevelTexts {
    pub(crate) fn of(rows: &[sicompass_sdk::ffon::FfonElement], use_input_name: bool) -> Self {
        let mut counts = std::collections::HashMap::new();
        if rows.iter().any(|e| row_id(elem_raw(e)).is_some()) {
            for row in rows {
                *counts
                    .entry(crate::handlers::nav_segment(elem_raw(row), use_input_name))
                    .or_insert(0) += 1;
            }
        }
        LevelTexts {
            counts,
            use_input_name,
        }
    }

    pub(crate) fn segment(&self, key: &str) -> RowSegment {
        let text = crate::handlers::nav_segment(key, self.use_input_name);
        let shared = self.counts.get(&text).is_some_and(|n| *n > 1);
        RowSegment {
            raw: (shared && row_identity(key).is_some()).then(|| key.to_owned()),
            text,
        }
    }
}

/// Tell the active provider which row the cursor goes into.
///
/// Providers go by the row's text. Where another row says the same, the provider is
/// asked which one it opened ([`Provider::fetch_subtree_parent_key`]), and if that has
/// another id it is told again with the whole row, id and all. A provider that does not
/// answer with an id, or does not know its own row by it, is left with the text.
pub(crate) fn push_row(renderer: &mut AppRenderer, row: &RowSegment) {
    let Some(p) = get_active_provider(renderer) else {
        return;
    };
    let Some(raw) = &row.raw else {
        p.push_path(&row.text);
        return;
    };
    let want = row_identity(raw);
    let start = p.current_path().to_owned();
    p.push_path(&row.text);
    let opened = p
        .fetch_subtree_parent_key()
        .and_then(|key| row_identity(&key));
    if opened.is_none() || opened == want {
        return;
    }
    if p.current_path() != start {
        p.pop_path();
    }
    p.push_path(raw);
    if p.fetch_subtree_parent_key()
        .and_then(|key| row_identity(&key))
        != want
    {
        if p.current_path() != start {
            p.pop_path();
        }
        p.push_path(&row.text);
    }
}

/// Pop the last path segment from the active provider.
pub fn pop_path(renderer: &mut AppRenderer) {
    if let Some(p) = get_active_provider(renderer) {
        p.pop_path();
    }
}

/// Return the current path of the active provider.
pub fn current_path(renderer: &AppRenderer) -> &str {
    get_active_provider_ref(renderer)
        .map(|p| p.current_path())
        .unwrap_or("/")
}

/// Set the current path of the active provider directly (used by undo/redo).
pub fn set_provider_path(renderer: &mut AppRenderer, path: &str) {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    if let Some(p) = renderer.providers.get_mut(idx) {
        p.set_current_path(path);
    }
}

/// Rebuild a non-filesystem provider's `current_path` from the FFON ancestor
/// keys of the focused element, so the provider path matches `current_id`.
///
/// Normal navigation keeps the two in lock-step (`navigate_right` pushes a
/// segment as it descends). Ctrl+F search bypasses that: it jumps `current_id`
/// straight to a match deep in the in-memory tree, leaving `current_path` at the
/// layer where search was opened. A later path-dependent op then misfires — a
/// button press calls `refresh_current_directory`, which re-fetches that stale
/// layer and grafts it over the current view, snapping focus back up a level.
/// Re-deriving the path here keeps the provider in sync with the cursor.
///
/// Filesystem providers (filebrowser/editor) are skipped: their `current_path`
/// is an absolute OS path that can't be rebuilt from display keys, and their
/// search results never leave the current directory anyway.
pub fn sync_inmemory_provider_path_to_cursor(renderer: &mut AppRenderer) {
    use sicompass_sdk::ffon::{IdArray, get_ffon_at_id};
    use sicompass_sdk::tags;

    let Some(idx) = renderer.current_id.get(0) else {
        return;
    };
    let is_fs = renderer
        .providers
        .get(idx)
        .map(|p| p.path_is_filesystem())
        .unwrap_or(false);
    if is_fs {
        return;
    }

    // Container ancestors sit at levels 1..depth-1: level 0 is the provider root
    // and level depth-1 is the focused element itself, neither of which is a path
    // segment.
    let depth = renderer.current_id.depth();
    let mut anc = IdArray::new();
    anc.push(idx);
    let mut segs: Vec<String> = Vec::new();
    // The same rows for `push_row`, for when a text alone does not name one.
    let mut rows: Vec<RowSegment> = Vec::new();
    let mut deepest_id = None;
    for level in 1..depth.saturating_sub(1) {
        let i = renderer.current_id.get(level).unwrap_or(0);
        anc.push(i);
        let slice = get_ffon_at_id(&renderer.ffon, &anc).unwrap_or(&[]);
        let key = slice.get(i).map(elem_raw).unwrap_or("");
        segs.push(tags::strip_display(key).to_string());
        rows.push(LevelTexts::of(slice, false).segment(key));
        deepest_id = row_id(key);
    }
    let path = if segs.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", segs.join("/"))
    };
    let Some(p) = renderer.providers.get_mut(idx) else {
        return;
    };
    p.set_current_path(&path);
    // The path is made of texts, and one of them stands on its level more than once:
    // walk down row by row instead, where the provider can say which row it opened.
    if rows.iter().any(|row| row.raw.is_some())
        && p.fetch_subtree_parent_key()
            .is_some_and(|key| row_id(&key).is_some())
    {
        p.set_current_path("/");
        for row in &rows {
            push_row(renderer, row);
        }
        let p = &mut renderer.providers[idx];
        let arrived = p.fetch_subtree_parent_key().and_then(|key| row_id(&key));
        if deepest_id.is_some() && arrived != deepest_id {
            p.set_current_path(&path);
        }
    }
}

// ---------------------------------------------------------------------------
// Refresh / re-fetch
// ---------------------------------------------------------------------------

/// Update every provider's root Obj key in `renderer.ffon` to match the
/// current `display_name()`. Used when locale changes — provider names are
/// shown in the root list and must flip even for providers that aren't
/// active. Cheap: walks N top-level Objs and rewrites one `String` each.
pub fn refresh_all_provider_root_keys(renderer: &mut AppRenderer) {
    for (i, provider) in renderer.providers.iter().enumerate() {
        if let Some(obj) = renderer.ffon.get_mut(i).and_then(|e| e.as_obj_mut()) {
            obj.key = provider.display_name();
        }
    }
    // Each inactive tab owns its own provider instances + ffon roots (the swap
    // on tab-switch preserves them verbatim), so re-key those too. Otherwise a
    // locale change would leave parked tabs showing the previous language's
    // program names until their providers happened to re-fetch.
    for tab in &mut renderer.tabs {
        for (i, provider) in tab.providers.iter().enumerate() {
            if let Some(obj) = tab.ffon.get_mut(i).and_then(|e| e.as_obj_mut()) {
                obj.key = provider.display_name();
            }
        }
    }
}

/// Whether nobody went into the program at `idx` in the list yet (or it has nothing to
/// show): its row is empty.
pub(crate) fn has_no_rows(renderer: &AppRenderer, idx: usize) -> bool {
    renderer
        .ffon
        .get(idx)
        .and_then(|e| e.as_obj())
        .is_some_and(|o| o.children.is_empty())
}

/// Fetch the rows of the program at `idx` in the list when it has none yet.
///
/// The app leaves a plugin's row empty until the user goes into it, because fetching is
/// what starts the plugin. What goes into a program without the Right key, or looks in all
/// of them, comes here first. A fetch that fails leaves the row empty. Why it failed stays
/// with the provider (`take_error`).
pub(crate) fn fetch_empty_program(renderer: &mut AppRenderer, idx: usize) {
    if !has_no_rows(renderer, idx) {
        return;
    }
    let Some(provider) = renderer.providers.get_mut(idx) else {
        return;
    };
    let children = provider.fetch();
    if let Some(row) = renderer.ffon.get_mut(idx).and_then(|e| e.as_obj_mut()) {
        row.children = children;
    }
}

/// Seed the `i` insert placeholder into an empty level, so every path that
/// materializes a container agrees on what "no children" looks like.
///
/// A level with no rows at all is unreachable by ear: nothing is announced and
/// nothing is on screen. The placeholder is the app's standing answer to that,
/// and it is offered even where the provider refuses creates (the terminal's
/// read-only folder tree), because being able to *stand* in an empty directory
/// is what makes it usable as a working directory.
///
/// A level with nothing in it but its meta is as empty: the row goes under the meta,
/// whether that is on screen or not, so `m` never moves what is in the tree.
pub(crate) fn seed_insert_placeholder(children: &mut Vec<sicompass_sdk::ffon::FfonElement>) {
    if crate::meta::holds_nothing(children) {
        children.push(sicompass_sdk::ffon::FfonElement::Str(
            sicompass_sdk::placeholders::I_PLACEHOLDER.to_owned(),
        ));
    }
}

/// [`seed_insert_placeholder`] for the level the cursor is in.
pub(crate) fn seed_insert_placeholder_here(renderer: &mut AppRenderer) {
    if renderer.current_id.depth() < 2 {
        return;
    }
    let id = renderer.current_id.clone();
    if let Some(rows) = get_ffon_at_id_mut(&mut renderer.ffon, &id) {
        seed_insert_placeholder(rows);
    }
}

/// Whether the provider's `fetch()` returns its whole navigable tree rather
/// than the children of the current sub-path. Grafting such a fetch onto a
/// deep container nests the entire tree inside one of its own descendants and
/// derails navigation.
///
/// - settings: its in-memory tree is canonical and pre-built, so a fetch
///   grafted onto a section would nest every section inside that one.
/// - webbrowser: `fetch()` always returns the URL bar (with the loaded page
///   as its children) plus the recall history, whatever `current_path()`
///   says. Grafting that into the page — which F5 does, from anywhere the
///   user is reading — buried a second URL bar and a copy of the history at
///   depth 3, where neither the history rows nor the "enter the page"
///   descent work, because both are anchored to the provider's own top level.
pub(crate) fn fetch_ignores_path(provider: &dyn Provider) -> bool {
    matches!(provider.name(), "settings" | "webbrowser")
}

/// Explicitly re-fetch the active provider and graft the result onto the
/// container Obj currently in view (the level whose children form the visible
/// list). Used by F5 / `needs_refresh`.
///
/// The navigation tree is held in `r.ffon` at full depth, so this replaces
/// only the current level — ancestor Objs (and their keys) stay intact, and a
/// deep `current_id` keeps resolving.
pub fn refresh_current_directory(renderer: &mut AppRenderer) {
    use sicompass_sdk::ffon::FfonElement;

    // Reading inside a session's own rows — a message's lines, a tool call, the
    // header holding the working directory. The provider's `fetch()` would hand
    // back the whole conversation, and replacing this level with it buries a
    // copy of the list the row came from inside that row. Streaming output has
    // nowhere useful to go while the user is a level down anyway; the next
    // refresh after they step back up picks it all up.
    if crate::handlers::below_session_level(renderer) {
        return;
    }

    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    if idx >= renderer.providers.len() || idx >= renderer.ffon.len() {
        return;
    }

    let mut children = renderer.providers[idx].fetch();
    if let Some(err) = renderer.providers[idx].take_error() {
        renderer.error_message = err;
    }
    // Empty container → seed the `i` insert placeholder, matching navigate-right.
    seed_insert_placeholder(&mut children);

    // A whole-tree provider (`fetch_ignores_path`) must always rebuild the
    // provider root. Path-scoped providers (filebrowser, …) fetch only the
    // current level and graft it in place.
    let whole_tree = fetch_ignores_path(renderer.providers[idx].as_ref());

    if renderer.current_id.depth() >= 2 && !whole_tree {
        // Replace the children vec backing the current list, in place.
        if let Some(slice) = get_ffon_at_id_mut(&mut renderer.ffon, &renderer.current_id) {
            *slice = children;
        }
    } else {
        // At the provider-selection root, or a whole-tree provider — rebuild
        // the provider root Obj.
        let root_key = renderer.providers[idx].display_name().to_owned();
        let mut root = FfonElement::new_obj(&root_key);
        for child in children {
            root.as_obj_mut().unwrap().push(child);
        }
        renderer.ffon[idx] = root;
        clamp_cursor_into_rebuilt_tree(renderer, idx);
    }
}

/// Re-read the row the cursor is inside, which the header shows above the list, from a
/// provider that says how it reads now ([`Provider::fetch_subtree_parent_key`]). The
/// Store's rows carry their state ("notes, not installed"), so an install makes the one
/// above the entry wrong while the user is in it.
///
/// Only where each segment of the path is a level, so the provider means that same row.
pub fn refresh_parent_row(renderer: &mut AppRenderer) {
    let depth = renderer.current_id.depth();
    let Some(provider) = get_active_provider(renderer) else {
        return;
    };
    let path = provider.current_path();
    let segments = path.split('/').filter(|s| !s.is_empty()).count();
    if depth < 3 || provider.path_is_filesystem() || segments + 2 != depth {
        return;
    }
    let Some(key) = provider.fetch_subtree_parent_key() else {
        return;
    };
    let mut parent = renderer.current_id.clone();
    parent.pop();
    let row = parent.last().unwrap_or(0);
    if let Some(sicompass_sdk::ffon::FfonElement::Obj(obj)) =
        get_ffon_at_id_mut(&mut renderer.ffon, &parent).and_then(|rows| rows.get_mut(row))
    {
        obj.key = key;
    }
}

/// Re-fetch the active provider and replace only the `<button>` rows trailing
/// its root, keeping child 0 and its whole subtree verbatim. Never moves the
/// cursor.
///
/// For providers laid out as "one navigable document, then a block of
/// regenerated sibling rows" — the web browser's URL bar followed by its recall
/// history. [`refresh_current_directory`] rebuilds such a root wholesale from
/// `fetch()`, which is built from the provider's own cache; every subtree the
/// *app* grafted under a followed `<link>` (see `resolve_link_to_elements`)
/// lives only in `renderer.ffon` and would be discarded, throwing the reader out
/// of the page they were in. So a change that only re-labels the rows — marking
/// one as bookmarked — must not go through it.
///
/// Only the fetched `Str`s carrying a `<button>` tag are spliced in, which also
/// keeps a "Loading…" status line from landing where a row belongs. Child 0 is
/// kept rather than replaced because the caller is not navigating: whatever the
/// URL bar says now is still current.
pub fn refresh_provider_root_rows(renderer: &mut AppRenderer) {
    use sicompass_sdk::ffon::FfonElement;

    let Some(idx) = renderer.current_id.get(0) else {
        return;
    };
    if idx >= renderer.providers.len() || idx >= renderer.ffon.len() {
        return;
    }
    let rows: Vec<FfonElement> = renderer.providers[idx]
        .fetch()
        .into_iter()
        .skip(1)
        .filter(|e| e.as_str().is_some_and(sicompass_sdk::tags::has_button))
        .collect();
    if let Some(err) = renderer.providers[idx].take_error() {
        renderer.error_message = err;
    }
    let Some(root) = renderer.ffon[idx].as_obj_mut() else {
        return;
    };
    if root.children.is_empty() {
        return;
    }
    root.children.truncate(1);
    root.children.extend(rows);
}

/// After a whole-tree rebuild, pull the cursor back to the deepest level that
/// still exists.
///
/// A rebuilt root can be shallower than the one the cursor was standing in: the
/// web browser's URL bar is a childless `Str` while a load is in flight, so a
/// cursor inside the previous page has nothing left to resolve against and the
/// list renders blank. Mirrors the clamp `AppRenderer::load_active_tab` applies
/// to a restored cursor, including resetting the provider path once the cursor
/// is back on the provider's own listing — a stale path would make the next URL
/// bar commit look like a form field to `commit_edit`.
fn clamp_cursor_into_rebuilt_tree(renderer: &mut AppRenderer, idx: usize) {
    let before = renderer.current_id.depth();
    while renderer.current_id.depth() > 2
        && sicompass_sdk::ffon::get_ffon_at_id(&renderer.ffon, &renderer.current_id)
            .is_none_or(|slice| slice.is_empty())
    {
        renderer.current_id.pop();
    }
    if renderer.current_id.depth() < before
        && renderer.current_id.depth() <= 2
        && let Some(p) = renderer.providers.get_mut(idx)
        && !p.path_is_filesystem()
    {
        p.set_current_path("/");
    }
    // Keep the index inside the row count the rebuilt level actually has.
    if let Some(slice) = sicompass_sdk::ffon::get_ffon_at_id(&renderer.ffon, &renderer.current_id) {
        let last = renderer.current_id.last().unwrap_or(0);
        let max = slice.len().saturating_sub(1);
        if last > max {
            renderer.current_id.set_last(max);
        }
    }
}

/// After a locale change, collapse every *inactive*, non-filesystem provider in
/// the active tab back to a lazy (empty-children) root, so its subtree re-fetches
/// in the new language the next time it is entered.
///
/// Why this is needed: navigation is in-memory. Once a provider's subtree has
/// been expanded (e.g. the tutorial), re-entering it just walks the cached FFON
/// and never re-resolves the now-stale translations. `refresh_all_provider_root_keys`
/// only re-keys the root Obj, and `refresh_current_directory` only re-fetches the
/// *active* provider, so a sibling like the tutorial keeps the previous language
/// until forced to re-fetch. Dropping the cached children does exactly that.
///
/// Filesystem providers (filebrowser, texteditor) are skipped: their content
/// (file and directory names) is locale-independent and their root is an absolute
/// path, not `"/"`, so resetting them to `"/"` would derail navigation. The active
/// provider is left to `refresh_current_directory`, which preserves its cursor.
pub fn collapse_inactive_for_relocalize(renderer: &mut AppRenderer) {
    use sicompass_sdk::ffon::FfonElement;

    let active = renderer.current_id.get(0);
    let count = renderer.providers.len().min(renderer.ffon.len());
    for i in 0..count {
        if Some(i) == active {
            continue;
        }
        if renderer.providers[i].path_is_filesystem() {
            continue;
        }
        // Reset to the provider root and drop the stale expanded subtree; the
        // empty-children Obj re-fetches lazily on the next navigate-right.
        renderer.providers[i].set_current_path("/");
        let key = renderer.providers[i].display_name();
        renderer.ffon[i] = FfonElement::new_obj(&key);
    }
}

/// Raw, untagged backing text of an element (the `Str` payload or the `Obj`
/// key) — the string from which display tags are derived.
fn elem_raw(e: &sicompass_sdk::ffon::FfonElement) -> &str {
    match e {
        sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
        sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
    }
}

/// The navigable / editable identity of an element: the `<input>` content when
/// present, otherwise the display-stripped text.
///
/// A filebrowser entry rendered with "show properties" on looks like
/// `drwxr-xr-x … <input>Downloads</input>` — the properties prefix sits
/// *outside* the `<input>` tag, and `strip_display` keeps it, so a plain
/// `strip_display` would yield `drwxr-xr-x … Downloads` and corrupt the path
/// segment / target name. The `<input>` content is the element's true name, so
/// prefer it whenever the tag is present.
pub(crate) fn element_nav_name(raw: &str) -> String {
    if sicompass_sdk::tags::has_input(raw) {
        sicompass_sdk::tags::extract_input(raw)
            .map(|name| crate::handlers::unescaped(&name))
            .unwrap_or_else(|| sicompass_sdk::tags::strip_display(raw))
    } else {
        sicompass_sdk::tags::strip_display(raw)
    }
}

/// A row to find again after its list was read anew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowMark {
    id: Option<String>,
    name: String,
    at: usize,
}

impl RowMark {
    /// The row reading `raw`, now at `at` in its list.
    pub(crate) fn of(raw: &str, at: usize) -> Self {
        RowMark {
            id: row_id(raw),
            name: element_nav_name(raw),
            at,
        }
    }

    /// Where it is in `rows`: the row with its id, whatever it says now. For a row
    /// without one, or whose id is gone, the row of its name. Of several, the one
    /// nearest to where it was.
    pub(crate) fn find(&self, rows: &[sicompass_sdk::ffon::FfonElement]) -> Option<usize> {
        let nearest = |is_it: &dyn Fn(&str) -> bool| {
            (0..rows.len())
                .filter(|i| is_it(elem_raw(&rows[*i])))
                .min_by_key(|i| i.abs_diff(self.at))
        };
        self.id
            .as_ref()
            .and_then(|id| nearest(&|raw| row_id(raw).as_ref() == Some(id)))
            .or_else(|| nearest(&|raw| element_nav_name(raw) == self.name))
    }
}

/// Index of the first child at `id`'s level whose navigable name equals `name`.
fn locate_child_by_name(
    ffon: &[sicompass_sdk::ffon::FfonElement],
    id: &sicompass_sdk::ffon::IdArray,
    name: &str,
) -> Option<usize> {
    sicompass_sdk::ffon::get_ffon_at_id(ffon, id).and_then(|slice| {
        slice
            .iter()
            .position(|e| element_nav_name(elem_raw(e)) == name)
    })
}

/// Rebuild a filesystem provider's tree from the filesystem root down to its
/// `current_path()`, leaving the cursor *inside* that directory, on the first
/// row of its own listing.
///
/// Where [`refresh_visible_path`] re-walks the path the cursor already took,
/// this walks to a path the user never browsed. The terminal needs it when the
/// shell closes: a `cd` typed at the prompt moves the working directory
/// somewhere else entirely, so every level has to be re-read for the breadcrumb
/// above the cursor to describe where the user now is.
///
/// Landing inside rather than on the directory is what keeps `:` idempotent:
/// the shell runs in the folder being listed, so coming back to that folder's
/// own listing means the next `:` reopens the shell exactly where the last one
/// was, instead of one level up.
///
/// A path with no components (the filesystem root itself) leaves the cursor at
/// the top of the provider's own listing.
///
/// Returns `false` when a level cannot be walked, e.g. a directory removed while
/// the shell was open. The tree is not rolled back: every level rebuilt so far
/// is a real listing of a real directory, and the cursor is left at the deepest
/// one reached, which is a better place to land than an unrelated stale tree.
pub(crate) fn rebuild_path_from_root(renderer: &mut AppRenderer) -> bool {
    use sicompass_sdk::ffon::{FfonElement, IdArray};
    use std::path::Component;

    let Some(idx) = renderer.current_id.get(0) else {
        return false;
    };
    if idx >= renderer.providers.len() || idx >= renderer.ffon.len() {
        return false;
    }

    let target = std::path::PathBuf::from(renderer.providers[idx].current_path());
    // Components below the filesystem root — every one of them a level to
    // descend through, the last included: the cursor comes to rest inside the
    // target, not on it.
    let names: Vec<String> = target
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();

    // Level 2: the provider root's children are the filesystem root's folders.
    // Walk from the *target's own* root so a Windows path keeps its drive
    // (`C:\`) rather than being rebuilt against whatever `/` currently means.
    let root: std::path::PathBuf = target
        .components()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .collect();
    let root = if root.as_os_str().is_empty() {
        "/".to_owned()
    } else {
        root.to_string_lossy().into_owned()
    };
    renderer.providers[idx].set_current_path(&root);
    let mut children = renderer.providers[idx].fetch();
    seed_insert_placeholder(&mut children);
    let key = renderer.providers[idx].display_name();
    let mut root = FfonElement::new_obj(&key);
    root.as_obj_mut().unwrap().children = children;
    renderer.ffon[idx] = root;

    let mut id = IdArray::new();
    id.push(idx);
    id.push(0);

    for name in &names {
        let Some(pos) = locate_child_by_name(&renderer.ffon, &id, name) else {
            renderer.current_id = id;
            return false;
        };
        id.set_last(pos);
        renderer.providers[idx].push_path(name);
        let mut kids = renderer.providers[idx].fetch();
        seed_insert_placeholder(&mut kids);
        let last = id.last().unwrap_or(0);
        if let Some(slice) = get_ffon_at_id_mut(&mut renderer.ffon, &id)
            && let Some(obj) = slice.get_mut(last).and_then(|e| e.as_obj_mut())
        {
            obj.children = kids;
        }
        id.push(0);
    }

    renderer.current_id = id;
    true
}

/// Re-fetch every materialized directory level along the current navigation
/// path so a provider-state toggle (show/hide properties, sort order) is
/// reflected at *every* depth, and the cursor stays in the directory the user
/// is viewing instead of unwinding to the provider root.
///
/// Only meaningful for path-backed providers whose `fetch()` returns the
/// current level (filebrowser, editor). The active provider's `current_path`
/// tracks the deepest level on entry; this walks the path from the root down,
/// re-fetching and re-grafting each level, then leaves the cursor and provider
/// path back at the deepest level.
///
/// Off-path levels materialized earlier are discarded (each level's slice is
/// replaced by freshly fetched, childless Objs), so they re-fetch with the new
/// state the next time the user navigates into them — the toggle is fully
/// persistent across the whole subtree, not just the level in view.
pub fn refresh_visible_path(renderer: &mut AppRenderer) {
    use sicompass_sdk::ffon::{FfonElement, IdArray};

    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    if idx >= renderer.providers.len() || idx >= renderer.ffon.len() {
        return;
    }

    if crate::trash::here(renderer) {
        crate::trash::refresh(renderer);
        return;
    }

    let depth = renderer.current_id.depth();
    if depth < 2 {
        // At the provider-selection root — nothing path-scoped to walk.
        refresh_current_directory(renderer);
        return;
    }

    // Names of the directories descended into along the current path. `segments[k-2]`
    // is the folder entered at level `k` to reach level `k+1` (k = 2 … depth-1).
    // Captured before any re-fetch — via the `<input>` identity so a properties
    // prefix doesn't leak in, and by name so a reordering (sort) toggle can't
    // lose our place. A row's id, where it has one, comes before its name.
    let old_id = renderer.current_id.clone();
    let cursor_at = |k: usize| old_id.get(k - 1).unwrap_or(0);
    let mark_at = |renderer: &AppRenderer, k: usize| -> RowMark {
        let mut level_id = renderer.current_id.clone();
        while level_id.depth() > k {
            level_id.pop();
        }
        let cursor = level_id.last().unwrap_or(0);
        sicompass_sdk::ffon::get_ffon_at_id(&renderer.ffon, &level_id)
            .and_then(|s| s.get(cursor))
            .map(|e| RowMark::of(elem_raw(e), cursor))
            .unwrap_or_else(|| RowMark::of("", cursor))
    };
    // The last is the deepest-level selection, so the cursor lands on the same entry
    // even if a sort toggle reordered the listing.
    let marks: Vec<RowMark> = (2..=depth).map(|k| mark_at(renderer, k)).collect();

    // Remember the deepest path so it can be restored after walking up. The
    // provider's root path is *not* assumed to be "/" — we only ever pop the
    // segments we descended through, so a provider rooted elsewhere is handled.
    let deepest_path = renderer.providers[idx].current_path().to_owned();

    // Pass 1 — re-fetch each level, deepest first, popping the provider path up
    // one directory per level. Replacing a level's listing would discard the
    // child we descended through (and its freshly rebuilt subtree), so snapshot
    // that subtree first and re-attach it to the matching entry in the fresh
    // listing. Off-path siblings are intentionally dropped — they re-fetch with
    // the new state when next entered.
    for k in (2..=depth).rev() {
        let mut level_id = renderer.current_id.clone();
        while level_id.depth() > k {
            level_id.pop();
        }

        // The descended child's (already-refreshed) subtree, if this isn't the leaf.
        let preserved: Option<Vec<FfonElement>> = if k < depth {
            sicompass_sdk::ffon::get_ffon_at_id(&renderer.ffon, &level_id)
                .and_then(|slice| slice.get(cursor_at(k)))
                .and_then(|e| e.as_obj())
                .map(|o| o.children.clone())
        } else {
            None
        };

        let mut children = renderer.providers[idx].fetch();
        if let Some(err) = renderer.providers[idx].take_error() {
            renderer.error_message = err;
        }
        // Empty container → seed the `i` insert placeholder, matching navigate-right.
        seed_insert_placeholder(&mut children);
        if let Some(kids) = preserved
            && let Some(at) = marks[k - 2].find(&children)
            && let Some(obj) = children[at].as_obj_mut()
        {
            obj.children = kids;
        }

        if let Some(slice) = get_ffon_at_id_mut(&mut renderer.ffon, &level_id) {
            *slice = children;
        }

        // Move the provider path up to the parent directory for the next
        // (shallower) level; stop at the root level so we never pop past it.
        if k > 2 {
            renderer.providers[idx].pop_path();
        }
    }

    // Restore the provider path to the directory the user is viewing.
    renderer.providers[idx].set_current_path(&deepest_path);

    // Pass 2 — rebuild the cursor top-down, locating each descended folder (and
    // the leaf selection) by name in the now-refreshed listings.
    let mut new_id = IdArray::new();
    new_id.push(idx);
    for k in 2..=depth {
        new_id.push(0);
        let pos = sicompass_sdk::ffon::get_ffon_at_id(&renderer.ffon, &new_id)
            .and_then(|rows| marks[k - 2].find(rows))
            .unwrap_or(0);
        new_id.set_last(pos);
    }
    renderer.current_id = new_id;
}

/// Ask the active provider for children at the **current sub-path** and update
/// only the parent Obj's children in the FFON tree (without rebuilding the root).
///
/// Returns `true` if the provider supplied sub-tree children and the FFON was
/// updated in-place.  Returns `false` when the provider returns `None` (caller
/// should fall back to `refresh_current_directory`).
///
/// This is used by the `*` placeholder commit path when the cursor is deep
/// inside a nested Obj (e.g. email compose Body:).  `refresh_current_directory`
/// rebuilds the entire provider root, which is wrong at that depth.
pub fn refresh_subtree_parent(renderer: &mut AppRenderer) -> bool {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    let (children, new_key) = match renderer.providers.get_mut(idx) {
        Some(p) => match p.fetch_subtree_children() {
            Some(c) => {
                let k = p.fetch_subtree_parent_key();
                (c, k)
            }
            None => return false,
        },
        None => return false,
    };

    // Navigate to the slice that CONTAINS the parent Obj (one level up from current).
    let mut parent_id = renderer.current_id.clone();
    parent_id.pop(); // drop the child index; parent_id now points at the parent Obj
    let parent_obj_idx = parent_id.last().unwrap_or(0);

    // Only report success when the graft actually lands on a parent Obj.
    // At depth 1 the parent id is empty and resolves to no Obj — the caller
    // must then fall back to `refresh_current_directory`.
    let mut grafted = false;
    if let Some(arr) = crate::state::navigate_to_slice_pub(&mut renderer.ffon, &parent_id)
        && let Some(sicompass_sdk::ffon::FfonElement::Obj(obj)) = arr.get_mut(parent_obj_idx)
    {
        obj.children = children;
        if let Some(key) = new_key {
            obj.key = key;
        }
        grafted = true;
    }
    grafted
}

/// If the active provider exposes a `"refresh"` command, dispatch it.
///
/// Used by F5 to trigger provider-side cache invalidation / hard reload before
/// the FFON tree is rebuilt by `refresh_current_directory`. Providers without
/// `"refresh"` in `commands()` are no-ops (F5 stays a pure re-render for them).
pub fn dispatch_refresh_command(renderer: &mut AppRenderer) {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    let has_refresh = renderer
        .providers
        .get(idx)
        .map(|p| p.commands().iter().any(|c| c == "refresh"))
        .unwrap_or(false);
    if !has_refresh {
        return;
    }
    let _ = handle_command(renderer, "refresh", "", 0);
}

/// Re-fetch only if the active provider requests it (`needs_refresh()`).
pub fn refresh_if_needed(renderer: &mut AppRenderer) {
    let needs = renderer
        .providers
        .get(renderer.current_id.get(0).unwrap_or(usize::MAX))
        .map(|p| p.needs_refresh())
        .unwrap_or(false);
    if needs {
        refresh_current_directory(renderer);
    }
}

// ---------------------------------------------------------------------------
// Editing
// ---------------------------------------------------------------------------

/// Commit an inline edit to the active provider.
pub fn commit_edit(renderer: &mut AppRenderer, old: &str, new: &str) -> bool {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    let ok = if let Some(p) = renderer.providers.get_mut(idx) {
        let ok = p.commit_edit(old, new);
        if !ok && let Some(err) = p.take_error() {
            renderer.error_message = err;
        }
        ok
    } else {
        false
    };
    if ok {
        push_provider_entries_if_present(renderer, idx);
    }
    ok
}

/// Delete a file or directory by name via the active provider.
pub fn delete_item_by_name(renderer: &mut AppRenderer, name: &str) -> bool {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    let ok = if let Some(p) = renderer.providers.get_mut(idx) {
        let ok = p.delete_item(name);
        if !ok && let Some(err) = p.take_error() {
            renderer.error_message = err;
        }
        ok
    } else {
        false
    };
    if ok {
        push_provider_entries_if_present(renderer, idx);
    }
    ok
}

/// Copy an item via the active provider.
///
/// Parameters mirror C `providerCopyItem`: source dir, source name, dest dir, dest name.
pub fn copy_item(
    renderer: &mut AppRenderer,
    src_dir: &str,
    src_name: &str,
    dest_dir: &str,
    dest_name: &str,
) -> bool {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    if let Some(p) = renderer.providers.get_mut(idx) {
        let ok = p.copy_item(src_dir, src_name, dest_dir, dest_name);
        if !ok && let Some(err) = p.take_error() {
            renderer.error_message = err;
        }
        ok
    } else {
        false
    }
}

/// Create a file via the active provider.
pub fn create_file(renderer: &mut AppRenderer, name: &str) -> bool {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    if let Some(p) = renderer.providers.get_mut(idx) {
        let ok = p.create_file(name);
        if !ok && let Some(err) = p.take_error() {
            renderer.error_message = err;
        }
        ok
    } else {
        false
    }
}

/// Create a directory via the active provider.
pub fn create_directory(renderer: &mut AppRenderer, name: &str) -> bool {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    if let Some(p) = renderer.providers.get_mut(idx) {
        let ok = p.create_directory(name);
        if !ok && let Some(err) = p.take_error() {
            renderer.error_message = err;
        }
        ok
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Get available commands for the active element from the active provider.
pub fn get_commands(renderer: &AppRenderer) -> Vec<String> {
    get_active_provider_ref(renderer)
        .map(|p| p.commands())
        .unwrap_or_default()
}

/// Get meta/shortcut hints for the currently rendered list.
///
/// Delegates to [`crate::shortcuts::hints_for`] which derives hints from the
/// central SHORTCUTS table based on current state (mode, provider, FFON context).
pub fn get_meta(renderer: &AppRenderer) -> Vec<String> {
    crate::shortcuts::hints_for(renderer)
}

/// Handle a command invocation (`:command`). Returns optional result element.
pub fn handle_command(
    renderer: &mut AppRenderer,
    command: &str,
    element_key: &str,
    element_type: i32,
) -> Option<sicompass_sdk::ffon::FfonElement> {
    let idx = renderer.current_id.get(0)?;
    let mut error = String::new();
    let result = renderer.providers.get_mut(idx)?.handle_command(
        command,
        element_key,
        element_type,
        &mut error,
    );
    if !error.is_empty() {
        renderer.error_message = error;
    } else {
        push_provider_descriptor_if_present(renderer, idx);
    }
    result
}

/// Get the items for a command's secondary selection list (e.g. "open with" app list).
pub fn command_list_items(
    renderer: &mut AppRenderer,
    command: &str,
) -> Vec<sicompass_sdk::provider::ListItem> {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return Vec::new(),
    };
    renderer
        .providers
        .get_mut(idx)
        .map(|p| p.command_list_items(command))
        .unwrap_or_default()
}

/// What a line can be written from in second command mode (see
/// [`crate::app_state::CommandPhase::Compose`]), asked of the active provider.
pub fn completions(renderer: &mut AppRenderer) -> sicompass_sdk::provider::Completions {
    let Some(idx) = renderer.current_id.get(0) else {
        return Default::default();
    };
    renderer
        .providers
        .get_mut(idx)
        .map(|p| p.completions())
        .unwrap_or_default()
}

/// What the active provider can do with the field being edited and its
/// selection, listed first when Ctrl+: opens the field's list.
pub fn field_actions(
    renderer: &mut AppRenderer,
    field: &sicompass_sdk::input::FieldContext,
) -> Vec<sicompass_sdk::provider::ListItem> {
    let Some(idx) = renderer.current_id.get(0) else {
        return Vec::new();
    };
    renderer
        .providers
        .get_mut(idx)
        .map(|p| p.field_actions(field))
        .unwrap_or_default()
}

/// The field as the active provider's action `data` leaves it, or `None`.
pub fn apply_field_action(
    renderer: &mut AppRenderer,
    data: &str,
    field: &sicompass_sdk::input::FieldContext,
) -> Option<sicompass_sdk::input::Edited> {
    let idx = renderer.current_id.get(0)?;
    renderer
        .providers
        .get_mut(idx)
        .and_then(|p| p.apply_field_action(data, field))
}

/// Execute a command with the selected list item.
pub fn execute_command(renderer: &mut AppRenderer, command: &str, selected_item: &str) -> bool {
    let idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    let ok = renderer
        .providers
        .get_mut(idx)
        .map(|p| p.execute_command(command, selected_item))
        .unwrap_or(false);
    if ok {
        push_provider_descriptor_if_present(renderer, idx);
    } else if let Some(err) = renderer.providers.get_mut(idx).and_then(|p| p.take_error()) {
        // Why it failed ("the application could not be started"), for the
        // header. Without it the second step of a command fails in silence.
        renderer.error_message = err;
    }
    ok
}

/// Compatibility wrapper that just drains the provider's timeline entries.
///
/// `provider_idx` is the originator's index — always use the provider that ran
/// the command, not `renderer.current_id.get(0)`, which may differ after a
/// navigation or context switch.
pub(crate) fn push_provider_descriptor_if_present(renderer: &mut AppRenderer, provider_idx: usize) {
    push_provider_entries_if_present(renderer, provider_idx);
}

/// Drain a provider's `take_timeline_entries` queue and push each entry onto
/// the active tab's timeline. Patches `provider_idx` and the leading id
/// component so providers can emit without knowing the renderer's state.
///
/// Returns the number of entries actually pushed; callers can use this to
/// decide whether to record an FFON-level fallback entry (e.g. checkbox /
/// radio toggles where the provider didn't emit anything of its own).
/// `before_override`, when set, replaces the `before` element of any emitted
/// `FsOp` — the app captures the *actual* FFON element the user acted on, which
/// is a faithful copy (correct type, tags, rendered prefix) that a provider
/// cannot always reconstruct from a bare name. See [`delete_item`].
pub(crate) fn drain_provider_entries(
    renderer: &mut AppRenderer,
    provider_idx: usize,
    before_override: Option<sicompass_sdk::ffon::FfonElement>,
) -> usize {
    let entries = match renderer.providers.get_mut(provider_idx) {
        Some(p) => p.take_timeline_entries(),
        None => return 0,
    };
    if entries.is_empty() {
        return 0;
    }
    // Provider-emitted entries (e.g. the filebrowser's `FsOp::Delete`) leave
    // their `id` empty — the provider acts by name and doesn't know the FFON
    // path. Patch in the full navigation path of the element the user acted
    // on (`current_id`) so undo/redo lands back in the right directory; using
    // only `[provider_idx]` made an undo of a delete jump to the provider list
    // ("root of sicompass") and re-create the item there. Fall back to the
    // bare provider id when `current_id` belongs to a different provider.
    let originator_id = if renderer.current_id.get(0) == Some(provider_idx) {
        renderer.current_id.clone()
    } else {
        let mut id = sicompass_sdk::ffon::IdArray::new();
        id.push(provider_idx);
        id
    };
    let n = entries.len();
    for entry in entries {
        let patched = patch_provider_entry(
            entry,
            provider_idx,
            &originator_id,
            before_override.as_ref(),
        );
        crate::state::record_entry(renderer, patched);
    }
    n
}

pub(crate) fn push_provider_entries_if_present(renderer: &mut AppRenderer, provider_idx: usize) {
    let _ = drain_provider_entries(renderer, provider_idx, None);
}

pub(crate) fn patch_provider_entry(
    entry: sicompass_sdk::timeline::TimelineEntry,
    target_provider_idx: usize,
    target_id: &sicompass_sdk::ffon::IdArray,
    before_override: Option<&sicompass_sdk::ffon::FfonElement>,
) -> sicompass_sdk::timeline::TimelineEntry {
    use sicompass_sdk::timeline::TimelineEntry;
    match entry {
        TimelineEntry::ProviderOp {
            command,
            payload,
            label,
            ..
        } => TimelineEntry::ProviderOp {
            provider_idx: target_provider_idx,
            command,
            payload,
            label,
        },
        TimelineEntry::ImapOp { op, id, .. } => TimelineEntry::ImapOp {
            provider_idx: target_provider_idx,
            id: if id.depth() == 0 {
                target_id.clone()
            } else {
                id
            },
            op,
        },
        TimelineEntry::ChatOp { op, id, .. } => TimelineEntry::ChatOp {
            provider_idx: target_provider_idx,
            id: if id.depth() == 0 {
                target_id.clone()
            } else {
                id
            },
            op,
        },
        TimelineEntry::FsOp {
            op,
            id,
            before,
            after,
            side_effect,
            ..
        } => TimelineEntry::FsOp {
            provider_idx: target_provider_idx,
            id: if id.depth() == 0 {
                target_id.clone()
            } else {
                id
            },
            op,
            // Prefer the app-captured element (an exact copy of what the user
            // deleted) over the provider's reconstructed `before`, which can
            // lose the element's type, tags, or rendered prefix.
            before: before_override.cloned().or(before),
            after,
            side_effect,
        },
        // Navigate/TextChunk/Structural are app-emitted, not provider-emitted —
        // but pass through unchanged in case a provider ever wants to emit them
        // (e.g. lib_emailclient flagging body edits as TextChunks).
        other => other,
    }
}

/// Delete the currently selected item via the active provider.
pub fn delete_item(renderer: &mut AppRenderer) -> bool {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};

    // Capture the actual element the user is deleting, before mutating the
    // tree. Its raw key (not stripped) is passed to the provider so providers
    // that embed annotations (e.g. <src=N>) can decode them. The whole element
    // is handed to `drain_provider_entries` so an undo restores an exact copy
    // — type, tags and rendered prefix intact — rather than whatever bare
    // `before` the provider reconstructed.
    let deleted_elem: Option<FfonElement> = {
        let arr = get_ffon_at_id(&renderer.ffon, &renderer.current_id);
        let idx = renderer.current_id.last().unwrap_or(0);
        arr.and_then(|a| a.get(idx)).cloned()
    };
    let name = deleted_elem
        .as_ref()
        .map(|e| match e {
            FfonElement::Str(s) => s.clone(),
            FfonElement::Obj(o) => o.key.clone(),
        })
        .unwrap_or_default();

    let provider_idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };
    let ok = match renderer.providers.get_mut(provider_idx) {
        Some(p) => {
            let ok = p.delete_item(&name);
            if !ok && let Some(err) = p.take_error() {
                renderer.error_message = err;
            }
            ok
        }
        None => false,
    };

    if ok {
        drain_provider_entries(renderer, provider_idx, deleted_elem);
        refresh_current_directory(renderer);
    }
    ok
}

/// Return true when the active provider's current path is inside an email compose body.
///
/// Works for both top-level compose (`/compose/Body: …`) and compose entered from a
/// message (`/INBOX/msg/reply/Body: …`) by checking all path segments rather than
/// only the first one.
pub fn is_in_email_compose_body(renderer: &AppRenderer) -> bool {
    let path = current_path(renderer);
    let compose_roots = ["compose", "reply", "reply all", "forward"];
    let has_compose = path
        .trim_matches('/')
        .split('/')
        .any(|s| compose_roots.contains(&s));
    has_compose && path.split('/').any(|s| s.starts_with("Body:"))
}

/// Get the input content of the currently focused FFON element (for provider operations).
///
/// For `Str` elements with an `<input>` tag: returns the content inside the tag.
/// For `Obj` elements: returns the object key.
pub fn current_element_old_content(renderer: &AppRenderer) -> String {
    use sicompass_sdk::ffon::get_ffon_at_id;
    use sicompass_sdk::tags;
    let arr = match get_ffon_at_id(&renderer.ffon, &renderer.current_id) {
        Some(a) => a,
        None => return String::new(),
    };
    let idx = renderer.current_id.last().unwrap_or(0);
    match arr.get(idx) {
        Some(sicompass_sdk::ffon::FfonElement::Str(s)) => {
            tags::extract_input(s).unwrap_or_default()
        }
        Some(sicompass_sdk::ffon::FfonElement::Obj(o)) => o.key.clone(),
        None => String::new(),
    }
}

/// Notify the active provider that a checkbox changed state.
///
/// Extracts the label and new checked state from the FFON element, then calls
/// `on_checkbox_change` on the provider (e.g. settings saves the config).
/// If the provider didn't emit any timeline entries of its own, records a
/// fallback `TextChunk` so the FFON mutation is undoable.
pub fn notify_checkbox_changed(
    renderer: &mut AppRenderer,
    before: sicompass_sdk::ffon::FfonElement,
    new_elem_text: &str,
) {
    use sicompass_sdk::ffon::get_ffon_at_id;
    use sicompass_sdk::tags;
    use sicompass_sdk::timeline::TimelineEntry;

    let (label, checked) = if tags::has_checkbox_checked(new_elem_text) {
        (
            tags::extract_checkbox_checked(new_elem_text).unwrap_or_default(),
            true,
        )
    } else if tags::has_checkbox(new_elem_text) {
        (
            tags::extract_checkbox(new_elem_text).unwrap_or_default(),
            false,
        )
    } else {
        return;
    };

    if let Some(p) = get_active_provider(renderer) {
        p.on_checkbox_change(&label, checked);
    }
    let pi = match renderer.current_id.get(0) {
        Some(pi) => pi,
        None => return,
    };
    let drained = drain_provider_entries(renderer, pi, None);
    if drained > 0 {
        return;
    }

    let after = {
        let idx = renderer.current_id.last().unwrap_or(0);
        match get_ffon_at_id(&renderer.ffon, &renderer.current_id).and_then(|a| a.get(idx).cloned())
        {
            Some(e) => e,
            None => return,
        }
    };
    let entry = TimelineEntry::TextChunk {
        id: renderer.current_id.clone(),
        before,
        after,
        chunk_seq: 0,
    };
    renderer.active_timeline_mut().coalesce_break = true;
    crate::state::record_entry(renderer, entry);
}

// ---------------------------------------------------------------------------
// Auth registry — maps URL origins to Bearer API keys
// ---------------------------------------------------------------------------

use std::sync::Mutex;

static AUTH_REGISTRY: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Register a URL origin → API key mapping for Bearer auth.
/// Equivalent to `providerRegisterAuth` in the C code.
pub fn register_auth(origin: &str, api_key: &str) {
    AUTH_REGISTRY
        .lock()
        .unwrap()
        .push((origin.to_owned(), api_key.to_owned()));
}

/// Find an API key for a URL by prefix match.
/// Equivalent to `findApiKeyForUrl` in the C code.
pub fn find_api_key_for_url(url: &str) -> Option<String> {
    let registry = AUTH_REGISTRY.lock().unwrap();
    registry
        .iter()
        .find(|(origin, _)| url.starts_with(origin.as_str()))
        .map(|(_, key)| key.clone())
}

/// Clear the auth registry (for tests only).
#[cfg(test)]
fn clear_auth_registry() {
    AUTH_REGISTRY.lock().unwrap().clear();
}

/// Notify the active provider that a radio button changed value.
///
/// Equivalent to `providerNotifyRadioChanged` in the C code. Extracts the
/// selected value from the FFON tree and fires `on_radio_change` on the provider.
///
/// `parent_before` is the radio-group parent Obj snapshot taken *before* the
/// caller mutated the children slice. `parent_id` points at the parent's slot
/// in its own parent (i.e. `r.current_id` with the trailing child index popped).
/// If the provider didn't emit any timeline entries of its own, records a
/// fallback `Structural::Replace` covering the parent's full children slice
/// so the toggle is undoable in one atomic step.
pub fn notify_radio_changed(
    renderer: &mut AppRenderer,
    parent_before: sicompass_sdk::ffon::FfonElement,
    parent_id: sicompass_sdk::ffon::IdArray,
) {
    use sicompass_sdk::ffon::get_ffon_at_id;
    use sicompass_sdk::tags;
    use sicompass_sdk::timeline::{StructuralOp, StructuralPayload, TimelineEntry};

    // Find the radio group key (group name). The element AT parent_id is the
    // radio-group Obj; `get_ffon_at_id(&ffon, &parent_id)` returns the array
    // containing it at index `parent_id.last()`.
    let group_key = {
        let idx = parent_id.last().unwrap_or(0);
        let arr = get_ffon_at_id(&renderer.ffon, &parent_id);
        arr.and_then(|a| a.get(idx))
            .and_then(|e| e.as_obj())
            .map(|o| tags::strip_display(&o.key).to_string())
            .unwrap_or_default()
    };

    // Find the checked child value
    let selected_value = {
        let arr = get_ffon_at_id(&renderer.ffon, &renderer.current_id);
        arr.and_then(crate::list::checked_choice)
            .unwrap_or_default()
    };

    if let Some(p) = get_active_provider(renderer) {
        p.on_radio_change(&group_key, &selected_value);
    }
    let pi = match renderer.current_id.get(0) {
        Some(pi) => pi,
        None => return,
    };
    let drained = drain_provider_entries(renderer, pi, None);
    if drained > 0 {
        return;
    }

    // Provider didn't record anything; capture the parent's post-toggle
    // snapshot and emit a Structural::Replace at the parent id.
    let parent_after = {
        let idx = parent_id.last().unwrap_or(0);
        match get_ffon_at_id(&renderer.ffon, &parent_id).and_then(|a| a.get(idx).cloned()) {
            Some(e) => e,
            None => return,
        }
    };
    let entry = TimelineEntry::Structural {
        id: parent_id,
        op: StructuralOp::Replace,
        payload: StructuralPayload::Replaced {
            before: parent_before,
            after: parent_after,
        },
    };
    renderer.active_timeline_mut().coalesce_break = true;
    crate::state::record_entry(renderer, entry);
}

/// Notify the active provider that a button was pressed.
///
/// Handles the "Add element:" section protocol: if a button inside an
/// "Add element:" object is pressed, calls `create_element` on the provider
/// and inserts the returned element before that section. Otherwise calls
/// `on_button_press` and refreshes the current directory.
///
/// Mirrors C `providerNotifyButtonPressed` in `provider.c`.
pub fn notify_button_pressed(renderer: &mut AppRenderer) {
    use sicompass_sdk::ffon::get_ffon_at_id;
    use sicompass_sdk::tags;

    // Extract button function name from the current string element.
    let function_name: String = {
        let arr = get_ffon_at_id(&renderer.ffon, &renderer.current_id);
        let idx = renderer.current_id.last().unwrap_or(0);
        let text = match arr.and_then(|a| a.get(idx)).and_then(|e| e.as_str()) {
            Some(s) => s.to_owned(),
            None => return,
        };
        match tags::extract_button_function_name(&text) {
            Some(n) => n,
            None => return,
        }
    };
    notify_button_function(renderer, &function_name);
}

/// Press the button with this function on the focused row, which can hold several.
pub fn notify_button_function(renderer: &mut AppRenderer, function_name: &str) {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    use sicompass_sdk::tags;

    let current_id = renderer.current_id.clone();
    let depth = current_id.depth();
    let provider_idx = match current_id.get(0) {
        Some(i) => i,
        None => return,
    };

    let mut handled = false;

    // Check for "Add element:" section (requires depth >= 3: root / grandparent / "Add element:" / button).
    if depth >= 3 {
        let mut parent_id = current_id.clone();
        parent_id.pop();
        let parent_idx = parent_id.last().unwrap_or(0);

        // Is the parent an "Add element:" object?
        let parent_is_add_elem = {
            get_ffon_at_id(&renderer.ffon, &parent_id)
                .and_then(|a| a.get(parent_idx))
                .and_then(|e| e.as_obj())
                .map(|o| o.key.as_str() == "Add element:")
                .unwrap_or(false)
        };

        if parent_is_add_elem {
            let mut grand_id = parent_id.clone();
            grand_id.pop();
            // insert_idx = position of "Add element:" inside grandparent's children
            let insert_idx = parent_idx;
            let grand_idx = grand_id.last().unwrap_or(0);

            let grand_is_obj = {
                get_ffon_at_id(&renderer.ffon, &grand_id)
                    .and_then(|a| a.get(grand_idx))
                    .map(|e| matches!(e, FfonElement::Obj(_)))
                    .unwrap_or(false)
            };

            if grand_is_obj {
                // Pop "Add element:" from the provider path before calling create_element.
                // navigate_right_raw now pushes the path even for in-place navigation
                // (depth >= 2), so "Add element:" is on the path. Popping it first means
                // create_element sees the grandparent path (e.g. /ahu) and can construct
                // the correct child fetch path (e.g. /ahu/supply).
                if let Some(p) = renderer.providers.get_mut(provider_idx) {
                    p.pop_path();
                }

                let new_elem = renderer
                    .providers
                    .get_mut(provider_idx)
                    .and_then(|p| p.create_element(function_name));

                if let Some(new_elem) = new_elem {
                    // Insert new_elem before "Add element:" in grandparent's children.
                    {
                        if let Some(slice) = get_ffon_at_id_mut(&mut renderer.ffon, &grand_id)
                            && let Some(obj) = slice.get_mut(grand_idx).and_then(|e| e.as_obj_mut())
                        {
                            obj.children
                                .insert(insert_idx.min(obj.children.len()), new_elem);
                        }
                    }

                    // Move cursor to the newly inserted element.
                    renderer.current_id = grand_id.clone();
                    renderer.current_id.push(insert_idx);

                    handled = true;

                    let add_elem_pos = insert_idx + 1;
                    let is_one_opt = function_name.starts_with("one-opt:");

                    let grand_child_count = {
                        get_ffon_at_id(&renderer.ffon, &grand_id)
                            .and_then(|a| a.get(grand_idx))
                            .and_then(|e| e.as_obj())
                            .map(|o| o.children.len())
                            .unwrap_or(0)
                    };

                    if add_elem_pos < grand_child_count.saturating_sub(1) {
                        // Clone "Add element:": remove the clone at add_elem_pos.
                        {
                            if let Some(slice) = get_ffon_at_id_mut(&mut renderer.ffon, &grand_id)
                                && let Some(obj) =
                                    slice.get_mut(grand_idx).and_then(|e| e.as_obj_mut())
                                && add_elem_pos < obj.children.len()
                            {
                                obj.children.remove(add_elem_pos);
                            }
                        }
                        // Remove matching one-opt button from the original "Add element:" (last child).
                        if is_one_opt {
                            let last_idx = {
                                get_ffon_at_id(&renderer.ffon, &grand_id)
                                    .and_then(|a| a.get(grand_idx))
                                    .and_then(|e| e.as_obj())
                                    .map(|o| o.children.len().saturating_sub(1))
                                    .unwrap_or(0)
                            };
                            remove_one_opt_button_and_maybe_section(
                                &mut renderer.ffon,
                                &grand_id,
                                grand_idx,
                                last_idx,
                                function_name,
                            );
                        }
                    } else if is_one_opt {
                        // Original "Add element:": remove button and section if empty.
                        let removed_all = remove_one_opt_button_and_maybe_section(
                            &mut renderer.ffon,
                            &grand_id,
                            grand_idx,
                            add_elem_pos,
                            function_name,
                        );
                        if removed_all
                            && let Some(slice) = get_ffon_at_id_mut(&mut renderer.ffon, &grand_id)
                            && let Some(obj) = slice.get_mut(grand_idx).and_then(|e| e.as_obj_mut())
                            && add_elem_pos < obj.children.len()
                        {
                            obj.children.remove(add_elem_pos);
                        }
                    }
                }
            }
        }
    }

    if !handled {
        if let Some(p) = renderer.providers.get_mut(provider_idx) {
            p.on_button_press(function_name);
            if let Some(err) = p.take_error() {
                renderer.error_message = err;
            }
        }
        refresh_current_directory(renderer);
    }
}

/// Remove the button matching `function_name` from the "Add element:" child at
/// `add_elem_idx` inside the grandparent object. Returns `true` if that child
/// is now empty (so the caller can remove the "Add element:" section).
fn remove_one_opt_button_and_maybe_section(
    ffon: &mut Vec<sicompass_sdk::ffon::FfonElement>,
    grand_id: &sicompass_sdk::ffon::IdArray,
    grand_idx: usize,
    add_elem_idx: usize,
    function_name: &str,
) -> bool {
    use sicompass_sdk::tags;

    let Some(slice) = get_ffon_at_id_mut(ffon, grand_id) else {
        return false;
    };
    let Some(grand_obj) = slice.get_mut(grand_idx).and_then(|e| e.as_obj_mut()) else {
        return false;
    };
    let Some(add_elem_obj) = grand_obj
        .children
        .get_mut(add_elem_idx)
        .and_then(|e| e.as_obj_mut())
    else {
        return false;
    };

    if let Some(btn_idx) = add_elem_obj.children.iter().position(|e| {
        e.as_str()
            .and_then(tags::extract_button_function_name)
            .as_deref()
            == Some(function_name)
    }) {
        add_elem_obj.children.remove(btn_idx);
    }
    add_elem_obj.children.is_empty()
}

/// Whether `path` is a Windows absolute path: a drive (`C:\`, `C:/`) or UNC
/// (`\\server\share`). [`navigate_to_path`] jumps straight to one, and
/// `handlers::split_nav_path` splits one on `\` as well as `/`.
pub fn is_windows_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && (b[1] == b':' || (b[0] == b'\\' && b[1] == b'\\'))
}

/// Navigate a specific provider to an absolute directory path.
///
/// Resets the provider to `/`, refetches, then walks each path component
/// by matching display-stripped element names.  Sets `renderer.current_id`
/// so that the depth-2 slot points inside `absolute_dir`.
///
/// If `target_filename` is non-empty, the cursor is moved to that entry;
/// otherwise the cursor stays at 0.  Returns `true` on success.
///
/// Mirrors C `providerNavigateToPath`.
pub fn navigate_to_path(
    renderer: &mut AppRenderer,
    root_idx: usize,
    absolute_dir: &str,
    target_filename: &str,
) -> bool {
    use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};

    if root_idx >= renderer.providers.len() {
        return false;
    }

    // On Windows, absolute paths start with a drive letter ("C:\...") or UNC
    // ("\\...").  Walking component-by-component from the "/" sentinel root
    // doesn't work for these because the root shows drive entries ("C:\"), not
    // individual directory segments.  Jump directly to the target directory
    // instead, mirroring C's providerNavigateToPath (provider.c:735-769).
    #[cfg(windows)]
    {
        if is_windows_absolute(absolute_dir) {
            renderer.providers[root_idx].set_current_path(absolute_dir);
            let children = renderer.providers[root_idx].fetch();
            if let Some(FfonElement::Obj(root_obj)) = renderer.ffon.get_mut(root_idx) {
                root_obj.children = children;
            } else {
                return false;
            }
            let mut nav_id = IdArray::new();
            nav_id.push(root_idx);
            nav_id.push(0);
            renderer.current_id = nav_id;
            if !target_filename.is_empty() {
                let found =
                    get_ffon_at_id(&renderer.ffon, &renderer.current_id).and_then(|slice| {
                        slice.iter().enumerate().find_map(|(i, e)| {
                            if element_nav_name(elem_raw(e)) == target_filename {
                                Some(i)
                            } else {
                                None
                            }
                        })
                    });
                if let Some(i) = found {
                    renderer.current_id.set_last(i);
                }
            }
            return true;
        }
    }

    // Reset provider to root and re-fetch
    renderer.providers[root_idx].set_current_path("/");
    let root_children = renderer.providers[root_idx].fetch();
    if let Some(FfonElement::Obj(root_obj)) = renderer.ffon.get_mut(root_idx) {
        root_obj.children = root_children;
    } else {
        return false;
    }

    // Start cursor at depth=2 inside this provider's root
    let mut nav_id = IdArray::new();
    nav_id.push(root_idx);
    nav_id.push(0);
    renderer.current_id = nav_id;

    // Walk each component of the absolute path (skip leading '/').
    // Split on both '/' and '\' to match C's strtok_r(start, "/\\").
    let path_stripped = absolute_dir.trim_start_matches('/');
    for component in path_stripped.split(['/', '\\']) {
        if component.is_empty() {
            continue;
        }

        // Find component in current level
        let found_idx = {
            let arr = get_ffon_at_id(&renderer.ffon, &renderer.current_id);
            arr.and_then(|slice| {
                slice.iter().enumerate().find_map(|(i, e)| {
                    if element_nav_name(elem_raw(e)) == component {
                        Some(i)
                    } else {
                        None
                    }
                })
            })
        };

        let Some(idx) = found_idx else {
            return false;
        };
        renderer.current_id.set_last(idx);

        // Navigate right into this component (lazy-fetch child level)
        if !navigate_right(renderer) {
            return false;
        }
    }

    // If target_filename specified, find and select it
    if !target_filename.is_empty() {
        let found = {
            let arr = get_ffon_at_id(&renderer.ffon, &renderer.current_id);
            arr.and_then(|slice| {
                slice.iter().enumerate().find_map(|(i, e)| {
                    if element_nav_name(elem_raw(e)) == target_filename {
                        Some(i)
                    } else {
                        None
                    }
                })
            })
        };
        if let Some(i) = found {
            renderer.current_id.set_last(i);
        }
    }

    true
}

/// Navigate right into the currently selected element (enter a directory).
///
/// Pushes the element name to the provider, fetches children, appends them
/// to the FFON tree, and advances `current_id` by one depth level.
/// Returns `false` if the selected element is not an `Obj` (not a directory).
///
/// Mirrors C `providerNavigateRight`.
pub fn navigate_right(renderer: &mut AppRenderer) -> bool {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    use sicompass_sdk::tags;

    let idx = renderer.current_id.last().unwrap_or(0);
    let root_idx = match renderer.current_id.get(0) {
        Some(i) => i,
        None => return false,
    };

    // Get the element name (must be an Obj to navigate into)
    let (segment, is_obj) = {
        let arr = match get_ffon_at_id(&renderer.ffon, &renderer.current_id) {
            Some(a) => a,
            None => return false,
        };
        match arr.get(idx) {
            Some(FfonElement::Obj(o)) => (tags::strip_display(&o.key).to_string(), true),
            _ => return false,
        }
    };
    if !is_obj {
        return false;
    }

    // Push path to provider and fetch children
    if let Some(p) = renderer.providers.get_mut(root_idx) {
        p.push_path(&segment);
    }
    let children = if let Some(p) = renderer.providers.get_mut(root_idx) {
        p.fetch()
    } else {
        return false;
    };

    // Attach children to the selected Obj element
    {
        let arr = match get_ffon_at_id_mut(&mut renderer.ffon, &renderer.current_id) {
            Some(a) => a,
            None => return false,
        };
        if let Some(FfonElement::Obj(obj)) = arr.get_mut(idx) {
            obj.children = children;
        }
    }

    // Advance current_id one level deeper
    renderer.current_id.push(0);
    true
}

/// Mutable equivalent of `get_ffon_at_id` — walk to the parent level of `id`.
///
/// Returns a mutable slice of siblings at depth `id.depth - 1`.
pub(crate) fn get_ffon_at_id_mut<'a>(
    ffon: &'a mut Vec<sicompass_sdk::ffon::FfonElement>,
    id: &sicompass_sdk::ffon::IdArray,
) -> Option<&'a mut Vec<sicompass_sdk::ffon::FfonElement>> {
    use sicompass_sdk::ffon::FfonElement;
    let depth = id.depth();
    if depth == 0 {
        return None;
    }
    if depth == 1 {
        return Some(ffon);
    }
    // Walk down to depth-1 level
    let mut current: &mut Vec<FfonElement> = ffon;
    for level in 0..depth - 1 {
        let idx = id.get(level)?;
        // Need to go into children of the element at `idx`
        let elem = current.get_mut(idx)?;
        current = match elem {
            FfonElement::Obj(o) => &mut o.children,
            FfonElement::Str(_) => return None,
        };
    }
    Some(current)
}

/// Hand the active provider's interactive dashboard the mouse events the pointer
/// gathered (`crate::pointer`), in order. Dropped outside the dashboard.
pub fn forward_dashboard_mouse(r: &mut AppRenderer) {
    if r.pointer.dashboard.is_empty() {
        return;
    }
    let events = std::mem::take(&mut r.pointer.dashboard);
    if !crate::pointer::dashboard_takes_mouse(r) {
        return;
    }
    use crate::pointer::{Button, DashboardMouseKind as K};
    use sicompass_sdk::{DashboardMouseButton as B, DashboardMouseKind as SK};
    let kind_of = |kind: K| match kind {
        K::Press => SK::Press,
        K::Release => SK::Release,
        K::Motion => SK::Motion,
        K::WheelUp => SK::WheelUp,
        K::WheelDown => SK::WheelDown,
    };
    let button_of = |button: Option<Button>| match button {
        Some(Button::Left) => Some(B::Left),
        Some(Button::Middle) => Some(B::Middle),
        _ => None,
    };
    // A canvas's grid is one pixel a cell from the top of the window, so a cell is
    // where the pointer was. The canvas places it in its own units.
    if let Some(run) = r.canvas.as_mut() {
        for (kind, button, col, row) in events {
            run.mouse(
                kind_of(kind),
                button_of(button),
                col as f32 + 0.5,
                row as f32 + 0.5,
            );
        }
        return;
    }
    let (ctrl, shift, alt) = crate::pointer::modifiers_held();
    let Some(p) = get_active_provider(r) else {
        return;
    };
    let mut used = false;
    for (kind, button, col, row) in events {
        let event = sicompass_sdk::DashboardMouse {
            kind: kind_of(kind),
            button: button_of(button),
            col,
            row,
            ctrl,
            shift,
            alt,
        };
        used |= p.dashboard_mouse(event);
    }
    if used {
        r.needs_redraw = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sicompass_sdk::ffon::{FfonElement, IdArray};
    use sicompass_sdk::provider::Provider;

    /// Serialises the tests that use `AUTH_REGISTRY`.
    ///
    /// The registry is process-global and cargo runs tests in parallel, so one
    /// test's `clear_auth_registry` would land between another's `register_auth`
    /// and its assertion, which then read back `None`. Each test holds this for
    /// its whole body and starts from an empty registry.
    static AUTH_REGISTRY_LOCK: Mutex<()> = Mutex::new(());

    /// Take the auth-registry lock and hand back an empty registry.
    fn auth_registry_guard() -> std::sync::MutexGuard<'static, ()> {
        // A test that panicked while holding this poisoned it, which says
        // nothing about the registry — take it regardless.
        let guard = AUTH_REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_auth_registry();
        guard
    }

    /// Minimal provider for testing.
    struct MockProvider {
        name: String,
        path: String,
        items: Vec<FfonElement>,
        commit_ok: bool,
        create_dir_ok: bool,
        create_file_ok: bool,
        delete_ok: bool,
        execute_ok: bool,
        cmds: Vec<String>,
        last_commit: Option<(String, String)>,
        last_create_dir: Option<String>,
        last_create_file: Option<String>,
        last_delete: Option<String>,
        last_execute: Option<(String, String)>,
        last_command: Option<String>,
        fs: bool,
        /// Why the last call failed, for `take_error`.
        error: Option<String>,
        /// How the row the user is inside reads now.
        parent_key: Option<String>,
    }

    impl MockProvider {
        fn new(name: &str, items: Vec<FfonElement>) -> Self {
            MockProvider {
                name: name.to_owned(),
                path: "/".to_owned(),
                items,
                commit_ok: true,
                create_dir_ok: true,
                create_file_ok: true,
                delete_ok: true,
                execute_ok: true,
                cmds: vec![],
                last_commit: None,
                last_create_dir: None,
                last_create_file: None,
                last_delete: None,
                last_execute: None,
                last_command: None,
                fs: false,
                error: None,
                parent_key: None,
            }
        }
    }

    impl Provider for MockProvider {
        fn name(&self) -> &str {
            &self.name
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            self.items.clone()
        }
        fn path_is_filesystem(&self) -> bool {
            self.fs
        }
        fn set_current_path(&mut self, path: &str) {
            self.path = path.to_owned();
        }
        fn push_path(&mut self, seg: &str) {
            if self.path == "/" {
                self.path = format!("/{seg}");
            } else {
                self.path.push('/');
                self.path.push_str(seg);
            }
        }
        fn pop_path(&mut self) {
            if let Some(s) = self.path.rfind('/') {
                if s == 0 {
                    self.path = "/".to_owned();
                } else {
                    self.path.truncate(s);
                }
            }
        }
        fn current_path(&self) -> &str {
            &self.path
        }
        fn commit_edit(&mut self, old: &str, new: &str) -> bool {
            self.last_commit = Some((old.to_owned(), new.to_owned()));
            self.commit_ok
        }
        fn create_directory(&mut self, name: &str) -> bool {
            self.last_create_dir = Some(name.to_owned());
            self.create_dir_ok
        }
        fn create_file(&mut self, name: &str) -> bool {
            self.last_create_file = Some(name.to_owned());
            self.create_file_ok
        }
        fn delete_item(&mut self, name: &str) -> bool {
            self.last_delete = Some(name.to_owned());
            self.delete_ok
        }
        fn take_error(&mut self) -> Option<String> {
            self.error.take()
        }
        fn fetch_subtree_parent_key(&mut self) -> Option<String> {
            self.parent_key.clone()
        }
        fn commands(&self) -> Vec<String> {
            self.cmds.clone()
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _key: &str,
            _ty: i32,
            _err: &mut String,
        ) -> Option<FfonElement> {
            self.last_command = Some(cmd.to_owned());
            None
        }
        fn execute_command(&mut self, cmd: &str, sel: &str) -> bool {
            self.last_execute = Some((cmd.to_owned(), sel.to_owned()));
            self.execute_ok
        }
    }

    fn make_renderer_with_provider(p: MockProvider) -> AppRenderer {
        let mut r = AppRenderer::new();
        // Build a minimal FFON tree mirroring what filebrowser would set up
        let mut root = FfonElement::new_obj(p.name().to_owned());
        for item in p.items.iter() {
            root.as_obj_mut().unwrap().push(item.clone());
        }
        r.ffon = vec![root];
        r.providers = vec![Box::new(p)];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        r
    }

    // --- active_provider_index ---

    #[test]
    fn active_provider_index_returns_first_id() {
        let p = MockProvider::new("test", vec![]);
        let r = make_renderer_with_provider(p);
        assert_eq!(active_provider_index(&r), Some(0));
    }

    #[test]
    fn active_provider_index_second_provider() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        // Manually set id to point to index 0 — already done by make_renderer_with_provider
        assert_eq!(active_provider_index(&r), Some(0));
        // Change to index 1 (even if no provider there)
        r.current_id.set_last(1);
        assert_eq!(active_provider_index(&r), Some(1));
    }

    // --- refresh_parent_row ---

    /// The key of `list`'s one row, after a refresh with the cursor inside it, at `path`.
    fn parent_row_after(path: &str, fs: bool, now: Option<&str>) -> String {
        let mut row = FfonElement::new_obj("notes, not installed");
        row.as_obj_mut().unwrap().push(FfonElement::new_str("x"));
        let mut list = FfonElement::new_obj("programs");
        list.as_obj_mut().unwrap().push(row);
        let mut p = MockProvider::new("store", vec![list]);
        p.path = path.to_owned();
        p.fs = fs;
        p.parent_key = now.map(str::to_owned);
        let mut r = make_renderer_with_provider(p);
        for i in [0, 0, 0] {
            r.current_id.push(i);
        }
        refresh_parent_row(&mut r);
        let programs = &r.ffon[0].as_obj().unwrap().children[0].as_obj().unwrap();
        assert_eq!(programs.key, "programs", "only the row itself");
        let row = programs.children[0].as_obj().unwrap();
        assert_eq!(row.children.len(), 1, "its rows stay");
        row.key.clone()
    }

    #[test]
    fn the_row_the_user_is_inside_follows_its_provider() {
        let old = "notes, not installed";
        let new = "notes, installed";
        let inside = "/programs/notes, not installed";
        assert_eq!(parent_row_after(inside, false, Some(new)), new);
        // A provider that does not say keeps the row as it is.
        assert_eq!(parent_row_after(inside, false, None), old);
        // So does a path that is not at the cursor's level, and a folder's.
        assert_eq!(parent_row_after("/programs", false, Some(new)), old);
        assert_eq!(parent_row_after(inside, true, Some(new)), old);
    }

    // --- get_active_provider_ref ---

    #[test]
    fn get_active_provider_ref_returns_name() {
        let p = MockProvider::new("myprovider", vec![]);
        let r = make_renderer_with_provider(p);
        let name = get_active_provider_ref(&r).map(|p| p.name().to_owned());
        assert_eq!(name, Some("myprovider".to_owned()));
    }

    #[test]
    fn get_active_provider_ref_none_when_no_providers() {
        let mut r = AppRenderer::new();
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        assert!(get_active_provider_ref(&r).is_none());
    }

    // --- push_path / pop_path / current_path ---

    #[test]
    fn push_path_updates_provider_path() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        push_path(&mut r, "subdir");
        assert_eq!(current_path(&r), "/subdir");
    }

    #[test]
    fn pop_path_restores_root() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        push_path(&mut r, "subdir");
        pop_path(&mut r);
        assert_eq!(current_path(&r), "/");
    }

    #[test]
    fn current_path_default_is_slash() {
        let p = MockProvider::new("test", vec![]);
        let r = make_renderer_with_provider(p);
        assert_eq!(current_path(&r), "/");
    }

    // --- push_row: which of several rows that read the same ---

    /// Opens rows by what they say, the last of several like a map of labels does, and
    /// by the whole row if `knows_rows`. Says which one it opened if `says_which`.
    struct TwinProvider {
        path: Vec<String>,
        rendered: String,
        knows_rows: bool,
        says_which: bool,
    }

    const TWINS: [&str; 3] = [
        "<id>1</id><input>same</input>",
        "<id>2</id><input>other</input>",
        "<id>3</id><input>same</input>",
    ];

    impl Provider for TwinProvider {
        fn name(&self) -> &str {
            "twins"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            TWINS.map(|row| FfonElement::new_obj(row)).to_vec()
        }
        fn push_path(&mut self, segment: &str) {
            let row = TWINS
                .iter()
                .rev()
                .find(|row| {
                    (self.knows_rows && **row == segment) || element_nav_name(row) == segment
                })
                .map(|row| row_id(row).unwrap());
            if let Some(id) = row {
                self.path.push(id);
            }
            self.rendered = format!("/{}", self.path.join("/"));
        }
        fn pop_path(&mut self) {
            self.path.pop();
            self.rendered = format!("/{}", self.path.join("/"));
        }
        fn current_path(&self) -> &str {
            &self.rendered
        }
        fn fetch_subtree_parent_key(&mut self) -> Option<String> {
            let id = self.path.last().filter(|_| self.says_which)?;
            TWINS
                .iter()
                .find(|row| row_id(row).as_ref() == Some(id))
                .map(|row| (*row).to_owned())
        }
    }

    /// The path after going into `TWINS[row]`, and 1 if the whole row was there to tell.
    fn go_into_twin(row: usize, knows_rows: bool, says_which: bool) -> (String, usize) {
        let mut p = TwinProvider {
            path: Vec::new(),
            rendered: "/".to_owned(),
            knows_rows,
            says_which,
        };
        let rows = p.fetch();
        let segment = LevelTexts::of(&rows, false).segment(TWINS[row]);
        let mut r = AppRenderer::new();
        r.providers.push(Box::new(p));
        r.current_id = IdArray::new();
        r.current_id.push(0);
        r.current_id.push(row);
        push_row(&mut r, &segment);
        let path = current_path(&r).to_owned();
        (path, segment.raw.iter().count())
    }

    #[test]
    fn a_row_that_reads_like_another_is_opened_by_its_id() {
        assert_eq!(go_into_twin(0, true, true), ("/1".to_owned(), 1));
        assert_eq!(go_into_twin(2, true, true), ("/3".to_owned(), 1));
        // Nothing else says this, so its text is enough.
        assert_eq!(go_into_twin(1, true, true), ("/2".to_owned(), 0));
    }

    /// One that does not know its rows by id gets what it always got, one level down.
    #[test]
    fn a_provider_that_goes_by_text_alone_is_left_with_the_text() {
        assert_eq!(go_into_twin(0, false, true), ("/3".to_owned(), 1));
        assert_eq!(go_into_twin(0, false, false), ("/3".to_owned(), 1));
        assert_eq!(go_into_twin(0, true, false), ("/3".to_owned(), 1));
    }

    #[test]
    fn rows_without_ids_are_told_by_their_text() {
        let rows = vec![FfonElement::new_obj("same"), FfonElement::new_obj("same")];
        assert!(LevelTexts::of(&rows, false).segment("same").raw.is_none());
    }

    /// An id in what the user typed is text, not the row's.
    #[test]
    fn a_row_id_is_read_only_in_front_of_the_field() {
        assert_eq!(row_id("<id>4</id><input>x</input>").as_deref(), Some("4"));
        assert_eq!(row_id("<input><id>4</id>x</input>"), None);
    }

    #[test]
    fn a_row_is_found_again_by_its_id_then_by_its_name() {
        let rows: Vec<_> = TWINS.map(|row| FfonElement::new_obj(row)).to_vec();
        // Its id, although it moved and says something else now.
        let mark = RowMark::of("<id>1</id><input>old words</input>", 2);
        assert_eq!(mark.find(&rows), Some(0));
        // No id: the name, nearest to where it was.
        assert_eq!(RowMark::of("<input>same</input>", 2).find(&rows), Some(2));
        assert_eq!(RowMark::of("<input>same</input>", 0).find(&rows), Some(0));
        assert_eq!(RowMark::of("<input>gone</input>", 0).find(&rows), None);
    }

    // --- sync_inmemory_provider_path_to_cursor (Ctrl+F search desync) ---

    #[test]
    fn sync_inmemory_path_rebuilds_from_deep_cursor() {
        // Tree: root "test" → Obj "Interactive playground" → Str button. Search
        // opened at root, so the provider path is still "/".
        let mut p = MockProvider::new("test", vec![]);
        p.path = "/".to_owned();
        let mut r = AppRenderer::new();
        let mut root = FfonElement::new_obj("test");
        let mut playground = FfonElement::new_obj("Interactive playground");
        playground
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("<button>demo</button>activate me"));
        root.as_obj_mut().unwrap().push(playground);
        r.ffon = vec![root];
        r.providers = vec![Box::new(p)];
        // Cursor jumped (via search) to the button: provider 0 / playground 0 / button 0.
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id.push(0);
            id
        };

        sync_inmemory_provider_path_to_cursor(&mut r);
        assert_eq!(current_path(&r), "/Interactive playground");
    }

    #[test]
    fn sync_inmemory_path_skips_filesystem_providers() {
        // Filesystem providers track an absolute OS path that cannot be rebuilt
        // from display keys, so the sync must leave it alone.
        let mut p = MockProvider::new("files", vec![]);
        p.fs = true;
        p.path = "/home/nico".to_owned();
        let mut r = AppRenderer::new();
        let mut root = FfonElement::new_obj("files");
        let mut dir = FfonElement::new_obj("Downloads");
        dir.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("file.txt"));
        root.as_obj_mut().unwrap().push(dir);
        r.ffon = vec![root];
        r.providers = vec![Box::new(p)];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id.push(0);
            id
        };

        sync_inmemory_provider_path_to_cursor(&mut r);
        assert_eq!(current_path(&r), "/home/nico");
    }

    #[test]
    fn current_path_returns_slash_when_no_provider() {
        let r = AppRenderer::new();
        assert_eq!(current_path(&r), "/");
    }

    // --- commit_edit dispatch ---

    #[test]
    fn commit_edit_dispatches_to_provider() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        // MockProvider.commit_ok defaults to true
        let ok = commit_edit(&mut r, "old", "new value");
        assert!(ok);
    }

    #[test]
    fn commit_edit_returns_false_when_no_provider() {
        let mut r = AppRenderer::new();
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        assert!(!commit_edit(&mut r, "old", "new"));
    }

    // --- create_directory dispatch ---

    #[test]
    fn create_directory_dispatches_to_provider() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        let ok = create_directory(&mut r, "newdir");
        assert!(ok);
    }

    #[test]
    fn create_directory_returns_false_when_no_provider() {
        let mut r = AppRenderer::new();
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        assert!(!create_directory(&mut r, "dir"));
    }

    // --- navigate_left (pop_path equivalent) ---

    #[test]
    fn pop_path_at_root_stays_at_root() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        // Already at root "/"
        pop_path(&mut r);
        assert_eq!(current_path(&r), "/");
    }

    #[test]
    fn pop_path_after_push_restores_parent() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        push_path(&mut r, "inbox");
        push_path(&mut r, "subfolder");
        pop_path(&mut r);
        assert_eq!(current_path(&r), "/inbox");
    }

    // --- multiple providers ---

    #[test]
    fn get_active_provider_selects_correct_index() {
        let p0 = MockProvider::new("alpha", vec![]);
        let p1 = MockProvider::new("beta", vec![]);
        let mut r = AppRenderer::new();
        r.ffon = vec![FfonElement::new_obj("alpha"), FfonElement::new_obj("beta")];
        r.providers = vec![Box::new(p0), Box::new(p1)];
        // Select provider at index 1
        r.current_id = {
            let mut id = IdArray::new();
            id.push(1);
            id
        };
        let name = get_active_provider_ref(&r).map(|p| p.name().to_owned());
        assert_eq!(name, Some("beta".to_owned()));
    }

    #[test]
    fn get_active_provider_out_of_bounds_returns_none() {
        let p = MockProvider::new("only", vec![]);
        let mut r = make_renderer_with_provider(p);
        r.current_id.set_last(99); // out of bounds
        assert!(get_active_provider_ref(&r).is_none());
    }

    // --- create_file dispatch ---

    #[test]
    fn create_file_dispatches_to_provider() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        assert!(create_file(&mut r, "newfile.txt"));
    }

    #[test]
    fn create_file_returns_false_when_no_provider() {
        let mut r = AppRenderer::new();
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        assert!(!create_file(&mut r, "f.txt"));
    }

    // --- delete_item_by_name dispatch ---

    #[test]
    fn delete_item_by_name_dispatches_to_provider() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        assert!(delete_item_by_name(&mut r, "old.txt"));
    }

    #[test]
    fn delete_item_by_name_returns_false_when_no_provider() {
        let mut r = AppRenderer::new();
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        assert!(!delete_item_by_name(&mut r, "f.txt"));
    }

    /// A file in a folder that needs sudo: the delete is refused, the file
    /// stays, and the provider's reason reaches the header.
    #[test]
    fn a_refused_delete_says_why() {
        let mut p = MockProvider::new("test", vec![FfonElement::new_str("<input>a</input>")]);
        p.delete_ok = false;
        p.error = Some("could not delete a: permission denied".to_owned());
        let mut r = make_renderer_with_provider(p);
        r.current_id.push(0);
        crate::list::create_list_current_layer(&mut r);
        crate::handlers::handle_file_delete(&mut r);
        assert_eq!(r.error_message, "could not delete a: permission denied");
        let root = r.ffon[0].as_obj().unwrap();
        assert_eq!(root.children.len(), 1, "the file is still listed");
    }

    /// A provider that refuses without a reason still gets the refusal heard.
    #[test]
    fn a_refused_delete_without_a_reason_is_still_told() {
        let mut p = MockProvider::new("test", vec![FfonElement::new_str("<input>a</input>")]);
        p.delete_ok = false;
        let mut r = make_renderer_with_provider(p);
        r.current_id.push(0);
        crate::list::create_list_current_layer(&mut r);
        crate::handlers::handle_file_delete(&mut r);
        assert_eq!(r.error_message, "cannot delete this element");
    }

    // --- get_commands dispatch ---

    #[test]
    fn get_commands_dispatches_to_provider() {
        let mut p = MockProvider::new("test", vec![]);
        p.cmds = vec!["open".to_string(), "rename".to_string()];
        let r = make_renderer_with_provider(p);
        let cmds = get_commands(&r);
        assert_eq!(cmds, vec!["open", "rename"]);
    }

    #[test]
    fn get_commands_returns_empty_when_no_provider() {
        let r = AppRenderer::new();
        assert!(get_commands(&r).is_empty());
    }

    // --- execute_command dispatch ---

    #[test]
    fn execute_command_dispatches_to_provider() {
        let p = MockProvider::new("test", vec![]);
        let mut r = make_renderer_with_provider(p);
        assert!(execute_command(&mut r, "open", "file.txt"));
    }

    #[test]
    fn execute_command_returns_false_when_no_provider() {
        let mut r = AppRenderer::new();
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        assert!(!execute_command(&mut r, "open", "f"));
    }

    // --- auth registry ---

    #[test]
    fn register_auth_and_find() {
        let _registry = auth_registry_guard();
        register_auth("https://example.com", "secret123");
        let key = find_api_key_for_url("https://example.com/api/data");
        assert_eq!(key.as_deref(), Some("secret123"));
    }

    #[test]
    fn find_api_key_no_match() {
        let _registry = auth_registry_guard();
        register_auth("https://example.com", "secret");
        assert!(find_api_key_for_url("https://other.com/foo").is_none());
    }

    #[test]
    fn register_auth_multiple() {
        let _registry = auth_registry_guard();
        register_auth("https://a.com", "key_a");
        register_auth("https://b.com", "key_b");
        assert_eq!(
            find_api_key_for_url("https://a.com/path").as_deref(),
            Some("key_a")
        );
        assert_eq!(
            find_api_key_for_url("https://b.com/path").as_deref(),
            Some("key_b")
        );
    }

    #[test]
    fn register_auth_prefix_match() {
        let _registry = auth_registry_guard();
        register_auth("https://api.example.com", "bearer_token");
        assert!(find_api_key_for_url("https://api.example.com/v1/data").is_some());
        assert!(find_api_key_for_url("https://example.com/v1/data").is_none());
    }

    // --- dispatch_refresh_command ---

    struct RefreshTrackingProvider {
        cmds: Vec<String>,
        last_command: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    }

    impl RefreshTrackingProvider {
        fn new(cmds: Vec<String>) -> (Self, std::sync::Arc<std::sync::Mutex<Option<String>>>) {
            let last_command = std::sync::Arc::new(std::sync::Mutex::new(None));
            (
                RefreshTrackingProvider {
                    cmds,
                    last_command: last_command.clone(),
                },
                last_command,
            )
        }
    }

    impl Provider for RefreshTrackingProvider {
        fn name(&self) -> &str {
            "tracking"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            vec![FfonElement::new_str("item")]
        }
        fn commands(&self) -> Vec<String> {
            self.cmds.clone()
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _: &str,
            _: i32,
            _: &mut String,
        ) -> Option<FfonElement> {
            *self.last_command.lock().unwrap() = Some(cmd.to_owned());
            None
        }
    }

    fn make_renderer_with_tracking(p: RefreshTrackingProvider) -> AppRenderer {
        let mut r = AppRenderer::new();
        let mut root = FfonElement::new_obj("tracking");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("item"));
        r.ffon = vec![root];
        r.providers = vec![Box::new(p)];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        r
    }

    #[test]
    fn dispatch_refresh_command_invokes_refresh_when_exposed() {
        let (p, last_cmd) = RefreshTrackingProvider::new(vec!["refresh".to_owned()]);
        let mut r = make_renderer_with_tracking(p);
        dispatch_refresh_command(&mut r);
        assert_eq!(*last_cmd.lock().unwrap(), Some("refresh".to_owned()));
    }

    #[test]
    fn dispatch_refresh_command_no_op_without_refresh_command() {
        let (p, last_cmd) = RefreshTrackingProvider::new(vec!["open".to_owned()]);
        let mut r = make_renderer_with_tracking(p);
        dispatch_refresh_command(&mut r);
        assert_eq!(*last_cmd.lock().unwrap(), None);
    }
}

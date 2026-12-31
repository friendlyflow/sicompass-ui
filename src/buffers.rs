//! The cut and copy buffers: the last [`MAX`] things cut or copied, listed by
//! Ctrl+Shift+V (`Coordinate::Paste`).
//!
//! Ctrl+V keeps pasting from where it always did: the system clipboard in a field, and
//! [`AppRenderer::clipboard`] or `file_clipboard_path` in a list. A buffer remembers what
//! one Ctrl+C or Ctrl+X put in all of them, and [`make_current`] puts it back, so picking
//! an older one is the same as having just copied it.
//!
//! They are the application's: a launcher's window and a single page (the login screen)
//! record nothing. They are kept on disk where the embedder names a folder
//! (`HostHooks::buffers_dir`), so a password never goes in.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sicompass_sdk::ffon::FfonElement;
use sicompass_sdk::tags;

use crate::app_state::{AppRenderer, Coordinate};

/// How many are kept.
pub const MAX: usize = 32;

/// A buffer larger than this, as JSON, is only kept while the program runs.
const MAX_SAVED_BYTES: usize = 1024 * 1024;

/// What one cut or copy took.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Buffer {
    /// What it puts on the system clipboard, and in a field.
    pub text: String,
    /// The row, for a paste in a list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<FfonElement>,
    /// The file, for a paste in the file browser. For a cut, the copy of it that the cut
    /// kept (see [`new_cut_folder`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Where the file was, which is what the list shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default)]
    pub cut: bool,
    /// Several rows or files taken at once, one buffer each. This one then has the text of
    /// all of them, and neither an element nor a file of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Buffer>,
}

impl Buffer {
    /// Whether a new cut or copy took the same thing, so the older one goes.
    fn same_as(&self, other: &Buffer) -> bool {
        self.text == other.text
            && self.element == other.element
            && self.file == other.file
            && self.parts.len() == other.parts.len()
            && self
                .parts
                .iter()
                .zip(&other.parts)
                .all(|(a, b)| a.same_as(b))
    }

    /// It, or the ones it is made of.
    fn each(&self) -> &[Buffer] {
        if self.parts.is_empty() {
            std::slice::from_ref(self)
        } else {
            &self.parts
        }
    }

    fn files(&self) -> Vec<String> {
        self.each().iter().filter_map(|b| b.file.clone()).collect()
    }

    fn elements(&self) -> Vec<FfonElement> {
        self.each()
            .iter()
            .filter_map(|b| b.element.clone())
            .collect()
    }

    /// The row in the list: a button with everything there is to read, so a search finds
    /// any word in it.
    pub fn label(&self) -> String {
        let mut label = if self.parts.is_empty() {
            let shown = self.origin.as_deref().unwrap_or(&self.text);
            format!("-b {}", shown.replace("\r\n", "\n"))
        } else {
            let names: Vec<String> = self.parts.iter().map(|b| b.text.clone()).collect();
            format!("-b {}", crate::visual::rows_text(&names))
        };
        if self.cut {
            label.push(' ');
            label.push_str(&crate::handlers::localized("buffers-cut", "(cut)"));
        }
        label
    }
}

/// The buffers, newest first.
#[derive(Debug, Default)]
pub struct Buffers {
    pub list: Vec<Buffer>,
    /// Whether what was saved has been read. Done at the first use.
    loaded: bool,
}

/// Whether this program has the buffers at all.
pub fn available(r: &AppRenderer) -> bool {
    !r.launcher_window && !r.launcher_mode && !r.single_page
}

/// Whether the text being edited is a password, which is never recorded.
fn editing_password(r: &AppRenderer) -> bool {
    r.input_is_password
        && !matches!(
            r.coordinate.base(),
            Coordinate::SimpleSearch | Coordinate::ExtendedSearch | Coordinate::Command
        )
}

fn holds_password(elem: &FfonElement) -> bool {
    match elem {
        FfonElement::Str(s) => tags::has_password(s),
        FfonElement::Obj(o) => tags::has_password(&o.key) || o.children.iter().any(holds_password),
    }
}

/// Text cut or copied: a selection, a line, the value behind a row.
pub fn record_text(r: &mut AppRenderer, text: &str, cut: bool) {
    if editing_password(r) {
        return;
    }
    record(
        r,
        Buffer {
            text: text.to_owned(),
            element: None,
            file: None,
            origin: None,
            cut,
            parts: Vec::new(),
        },
    );
}

/// A row cut or copied. A program in the list of programs is its name only: the row holds
/// everything the program has loaded.
pub fn record_row(r: &mut AppRenderer, elem: &FfonElement, cut: bool) {
    let raw = match elem {
        FfonElement::Str(s) => s,
        FfonElement::Obj(o) => &o.key,
    };
    if tags::has_password(raw) {
        return;
    }
    let text = crate::handlers::copy_display_text(raw);
    if r.current_id.depth() <= 1 {
        record_text(r, &text, cut);
        return;
    }
    if holds_password(elem) {
        return;
    }
    record(
        r,
        Buffer {
            text,
            element: Some(elem.clone()),
            file: None,
            origin: None,
            cut,
            parts: Vec::new(),
        },
    );
}

/// A file cut or copied: its `name`, where it was, and where to paste it from.
pub fn record_file(r: &mut AppRenderer, name: &str, origin: &str, file: &str, cut: bool) {
    record(
        r,
        Buffer {
            text: name.to_owned(),
            element: None,
            file: Some(file.to_owned()),
            origin: Some(origin.to_owned()),
            cut,
            parts: Vec::new(),
        },
    );
}

// ---------------------------------------------------------------------------
// What Ctrl+V pastes in a list
// ---------------------------------------------------------------------------

/// The rows Ctrl+V pastes in a list, in order.
pub(crate) fn copied_rows(r: &AppRenderer) -> Vec<FfonElement> {
    r.clipboard
        .iter()
        .chain(&r.clipboard_more)
        .cloned()
        .collect()
}

/// The files Ctrl+V pastes in a folder, in order.
pub(crate) fn copied_files(r: &AppRenderer) -> Vec<String> {
    if r.file_clipboard_path.is_empty() {
        return Vec::new();
    }
    std::iter::once(&r.file_clipboard_path)
        .chain(&r.file_clipboard_more)
        .cloned()
        .collect()
}

pub(crate) fn set_copied_rows(r: &mut AppRenderer, rows: Vec<FfonElement>) {
    let mut rows = rows.into_iter();
    r.clipboard = rows.next();
    r.clipboard_more = rows.collect();
}

pub(crate) fn set_copied_files(r: &mut AppRenderer, files: Vec<String>, cut: bool) {
    let mut files = files.into_iter();
    r.file_clipboard_path = files.next().unwrap_or_default();
    r.file_clipboard_is_cut = cut && !r.file_clipboard_path.is_empty();
    r.file_clipboard_more = files.collect();
}

/// Rows cut or copied together: what Ctrl+V pastes, and one buffer.
pub(crate) fn take_rows(r: &mut AppRenderer, rows: Vec<FfonElement>, cut: bool) {
    if let [one] = rows.as_slice() {
        record_row(r, one, cut);
    } else if !rows.iter().any(holds_password) {
        let parts = rows
            .iter()
            .map(|e| Buffer {
                text: crate::handlers::copy_display_text(crate::visual::raw(e)),
                element: Some(e.clone()),
                file: None,
                origin: None,
                cut,
                parts: Vec::new(),
            })
            .collect();
        record_parts(r, parts, cut);
    }
    set_copied_rows(r, rows);
}

/// Files copied together: what Ctrl+V pastes, and one buffer.
pub(crate) fn copy_files(r: &mut AppRenderer, files: &[String]) {
    take_files(r, files, files, false);
}

/// Files copied out of the trash, where they are kept under other names than they had.
pub(crate) fn copy_files_called(r: &mut AppRenderer, names: &[String], files: &[String]) {
    take_files(r, names, files, false);
}

/// What a copied file is called where it is pasted: the name it was copied under, which
/// is not that of `file` itself when it is in the trash.
pub(crate) fn copied_name(r: &AppRenderer, file: &str) -> String {
    let origin = r
        .buffers
        .list
        .iter()
        .flat_map(Buffer::each)
        .find(|b| b.file.as_deref() == Some(file))
        .and_then(|b| b.origin.as_deref());
    Path::new(origin.unwrap_or(file))
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Files cut together, which are on their way to `kept`.
pub(crate) fn cut_files_to(r: &mut AppRenderer, files: &[String], kept: &[String]) {
    take_files(r, files, kept, true);
}

fn take_files(r: &mut AppRenderer, origins: &[String], files: &[String], cut: bool) {
    set_copied_files(r, files.to_vec(), cut);
    let mut parts: Vec<Buffer> = origins
        .iter()
        .zip(files)
        .map(|(origin, file)| Buffer {
            text: Path::new(origin)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            element: None,
            file: Some(file.clone()),
            origin: Some(origin.clone()),
            cut,
            parts: Vec::new(),
        })
        .collect();
    if parts.len() == 1 {
        record(r, parts.remove(0));
    } else {
        record_parts(r, parts, cut);
    }
}

fn record_parts(r: &mut AppRenderer, parts: Vec<Buffer>, cut: bool) {
    let lines: Vec<&str> = parts.iter().map(|b| b.text.as_str()).collect();
    record(
        r,
        Buffer {
            text: lines.join("\n"),
            element: None,
            file: None,
            origin: None,
            cut,
            parts,
        },
    );
}

/// These files were not cut after all: they are not there to paste.
pub(crate) fn forget_files(r: &mut AppRenderer, files: &[String]) {
    if files.is_empty() {
        return;
    }
    let mut now = copied_files(r);
    now.retain(|f| !files.contains(f));
    let cut = r.file_clipboard_is_cut;
    set_copied_files(r, now, cut);
    let gone = |b: &Buffer| b.file.as_ref().is_some_and(|f| files.contains(f));
    let mut changed = false;
    r.buffers.list.retain_mut(|b| {
        if gone(b) {
            changed = true;
            return false;
        }
        if !b.parts.iter().any(gone) {
            return true;
        }
        changed = true;
        b.parts.retain(|part| !gone(part));
        if b.parts.len() == 1 {
            *b = b.parts.remove(0);
            return true;
        }
        let lines: Vec<&str> = b.parts.iter().map(|part| part.text.as_str()).collect();
        b.text = lines.join("\n");
        !b.parts.is_empty()
    });
    if changed {
        save(r);
    }
}

fn record(r: &mut AppRenderer, buffer: Buffer) {
    if !available(r) || buffer.text.trim().is_empty() {
        return;
    }
    load(r);
    r.buffers.list.retain(|b| !b.same_as(&buffer));
    r.buffers.list.insert(0, buffer);
    let dropped = r.buffers.list.split_off(MAX.min(r.buffers.list.len()));
    for old in &dropped {
        discard(r, old);
    }
    save(r);
}

/// Take buffer `idx` out of the list for good. When it is what Ctrl+V would paste in a
/// list, that goes too.
pub fn remove(r: &mut AppRenderer, idx: usize) {
    if idx >= r.buffers.list.len() {
        return;
    }
    let old = r.buffers.list.remove(idx);
    let rows = old.elements();
    if !rows.is_empty() && copied_rows(r) == rows {
        set_copied_rows(r, Vec::new());
    }
    let files = old.files();
    if !files.is_empty() && copied_files(r) == files {
        set_copied_files(r, Vec::new(), false);
    }
    discard(r, &old);
    save(r);
}

/// Make buffer `idx` what Ctrl+V pastes, everywhere, and the newest one. What it does not
/// have is cleared: a text picked in a list must not paste the row copied before it.
pub fn make_current(r: &mut AppRenderer, idx: usize) -> Option<Buffer> {
    if idx >= r.buffers.list.len() {
        return None;
    }
    let buffer = r.buffers.list.remove(idx);
    r.buffers.list.insert(0, buffer.clone());
    if idx != 0 {
        save(r);
    }
    match &buffer.element {
        // The row itself, so a picture is a picture again.
        Some(FfonElement::Str(raw)) => crate::handlers::put_row_on_clipboard(r, raw),
        Some(FfonElement::Obj(o)) => crate::handlers::put_row_on_clipboard(r, &o.key),
        None => crate::handlers::sdl_set_clipboard(&buffer.text),
    }
    set_copied_rows(r, buffer.elements());
    set_copied_files(r, buffer.files(), buffer.cut);
    Some(buffer)
}

// ---------------------------------------------------------------------------
// On disk
// ---------------------------------------------------------------------------

/// The embedder's folder, there and closed to other users.
fn folder(r: &AppRenderer) -> Option<PathBuf> {
    let dir = r.hooks.buffers_dir()?;
    sicompass_sdk::platform::make_dirs(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Some(dir)
}

fn saved_path(dir: &Path) -> PathBuf {
    dir.join("buffers.json")
}

/// Read what an earlier run saved, once. A file that is missing or cannot be read is an
/// empty list.
pub fn load(r: &mut AppRenderer) {
    if std::mem::replace(&mut r.buffers.loaded, true) || !available(r) {
        return;
    }
    let Some(dir) = folder(r) else {
        return;
    };
    let saved: Vec<Buffer> = std::fs::read_to_string(saved_path(&dir))
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    r.buffers.list.extend(saved);
    r.buffers.list.truncate(MAX);
}

fn save(r: &AppRenderer) {
    let Some(dir) = folder(r) else {
        return;
    };
    let rows: Vec<String> = r
        .buffers
        .list
        .iter()
        .filter_map(|b| serde_json::to_string(b).ok())
        .filter(|json| json.len() <= MAX_SAVED_BYTES)
        .collect();
    let json = format!("[{}]", rows.join(",\n"));
    if !sicompass_sdk::platform::atomic_write(&saved_path(&dir), &json) {
        eprintln!(
            "the cut and copy buffers could not be saved in {}",
            dir.display()
        );
    }
}

/// Where the files that were cut wait to be pasted.
fn cut_files(r: &AppRenderer) -> PathBuf {
    match folder(r) {
        Some(dir) => dir.join("files"),
        // `temp_dir()` rather than a literal "/tmp": that path does not exist on Windows,
        // and a fixed fallback would be shared by every instance.
        None => sicompass_sdk::platform::app_cache_dir()
            .unwrap_or_else(|| std::env::temp_dir().join(sicompass_sdk::platform::app_dir_name()))
            .join("clipboard"),
    }
}

/// A new folder for one cut file. Each has its own, so two files of the same name are both
/// kept, and its name is never used again: an undone paste is redone from it.
pub fn new_cut_folder(r: &AppRenderer) -> Option<PathBuf> {
    let root = cut_files(r);
    std::fs::create_dir_all(&root).ok()?;
    let mut n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros());
    loop {
        let dir = root.join(n.to_string());
        match std::fs::create_dir(&dir) {
            Ok(()) => return Some(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(_) => return None,
        }
    }
}

/// The copy of a cut file goes with its buffer. The original is in the system's trash.
/// Only ever a folder of [`new_cut_folder`], whatever the saved list says.
fn discard(r: &mut AppRenderer, old: &Buffer) {
    let files = old.files();
    // Files cut together are in one folder.
    let Some(file) = files.first().filter(|_| old.cut) else {
        return;
    };
    if copied_files(r) == files {
        set_copied_files(r, Vec::new(), false);
    }
    if let Some(dir) = Path::new(file).parent()
        && dir.parent() == Some(cut_files(r).as_path())
        && dir.file_name().is_some()
    {
        let _ = std::fs::remove_dir_all(dir);
    }
}

//! The tests that switch the language.
//!
//! `localize::set_locale` holds for the whole process, and cargo runs the tests of one
//! binary in parallel threads of one process. Among the unit tests, a switch to Dutch was
//! seen by any test that happened to read a text at that moment, and that one failed now
//! and then. Here is a process of their own, where each waits for the one before it.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use sicompass_sdk::localize::set_locale;
use sicompass_ui::app_state::{AppRenderer, Coordinate};
use sicompass_ui::list;
use sicompass_ui::shortcuts::{manual_line, register_translations};

/// Every test here takes this first. A test that failed while it held it says nothing
/// about the language, so it is taken regardless.
fn language_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    register_translations();
    guard
}

/// The unit tests read their texts in English, all at once, so none of them may switch the
/// language. The renderer itself never does, the program around it sets it.
#[test]
fn only_this_file_switches_the_language() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut read = 0;
    for entry in std::fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        read += 1;
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            let switches = line.contains("set_locale(") && !line.contains("set_locale(\"en-US\")");
            assert!(
                !switches || line.trim_start().starts_with("//"),
                "{}:{}: a test that switches the language belongs in tests/languages.rs",
                path.display(),
                n + 1
            );
        }
    }
    assert!(read > 20, "only {read} files read");
}

#[test]
fn coordinate_display_label_translates_to_belgian_locales() {
    let _language = language_lock();

    set_locale("nl-BE");
    assert_eq!(Coordinate::General.display_label(), "algemene modus");
    assert_eq!(Coordinate::Insert.display_label(), "invoegmodus");

    set_locale("fr-BE");
    assert_eq!(Coordinate::General.display_label(), "mode général");
    assert_eq!(Coordinate::Insert.display_label(), "mode insertion");

    set_locale("de-BE");
    assert_eq!(Coordinate::General.display_label(), "allgemeiner Modus");
    assert_eq!(Coordinate::Insert.display_label(), "Einfügemodus");

    set_locale("en-US");
}

#[test]
fn speak_tab_change_uses_translated_template() {
    let _language = language_lock();
    let mut r = AppRenderer::new();
    set_locale("nl-BE");
    r.speak_tab_change("bestandsverkenner");
    // Strip parity sentinel (zero-width space) before asserting.
    let ann = r.pending_announcement.as_ref().expect("ann set");
    let ann = ann.trim_end_matches('\u{200B}');
    assert!(
        ann.starts_with("tabblad ") && ann.contains(": bestandsverkenner"),
        "nl-BE tab announcement should use 'tabblad' template, got: {ann:?}"
    );
    set_locale("en-US");
}

#[test]
fn every_mode_has_a_translation_in_every_bundle() {
    let _language = language_lock();
    register_translations();
    for locale in ["en-US", "nl-BE", "fr-BE", "de-BE"] {
        set_locale(locale);
        for c in Coordinate::ALL {
            let label = c.display_label();
            // `display_label` falls back to the English `as_str` literal
            // when the key is missing, so compare against the fallback: a
            // non-English bundle that still returns it has no entry.
            if locale != "en-US" {
                assert_ne!(
                    label,
                    c.as_str(),
                    "{c:?} has no {locale} translation (add the mode-* key \
                     to all four bundles)"
                );
            }
            assert!(!label.is_empty(), "{c:?} in {locale}");
        }
    }
    set_locale("en-US");
}

#[test]
fn close_prompt_buttons_and_new_tab_row_follow_the_locale() {
    let _language = language_lock();
    let mut r = AppRenderer::new();
    r.tab_mru.clear(); // only the new-tab row
    for (locale, busy_marker, kill, cancel, new_tab) in [
        (
            "en-US",
            "RUNNING PROGRAM",
            "Close tab and kill process",
            "Cancel",
            "new tab",
        ),
        (
            "nl-BE",
            "PROGRAMMA ACTIEF",
            "Sluit tabblad en stop proces",
            "Annuleren",
            "nieuw tabblad",
        ),
        (
            "fr-BE",
            "PROGRAMME EN COURS",
            "Fermer l'onglet et arrêter le processus",
            "Annuler",
            "nouvel onglet",
        ),
        (
            "de-BE",
            "LAUFENDES PROGRAMM",
            "Reiter schließen und Prozess beenden",
            "Abbrechen",
            "neuer Reiter",
        ),
    ] {
        set_locale(locale);

        r.pending_close_busy = true;
        let prompt = list::confirm_close_tab_prompt(&r);
        assert!(prompt.starts_with(busy_marker), "{locale}: {prompt:?}");
        r.coordinate = Coordinate::ConfirmCloseTab;
        list::create_list_current_layer(&mut r);
        assert!(r.total_list[0].label.contains(kill), "{locale}");
        assert!(r.total_list[1].label.contains(cancel), "{locale}");

        r.pending_close_busy = false;
        let prompt = list::confirm_close_tab_prompt(&r);
        assert!(
            !prompt.contains(busy_marker) && !prompt.starts_with("confirm-close-tab"),
            "{locale}: {prompt:?}"
        );

        r.coordinate = Coordinate::TabSwitcher;
        list::create_list_current_layer(&mut r);
        assert!(r.total_list[0].label.contains(new_tab), "{locale}");
    }
    set_locale("en-US");
}

/// Every line of the manual is written in every language.
#[test]
fn the_manual_has_every_line_in_every_language() {
    let _language = language_lock();
    register_translations();
    let mut seen = std::collections::HashSet::new();
    for locale in ["en-US", "nl-BE", "fr-BE", "de-BE"] {
        set_locale(locale);
        for n in 1..=list::MANUAL_LINES {
            let line = manual_line(n);
            assert!(!line.is_empty(), "{locale} manual-{n:02} is missing");
            assert!(seen.insert(line), "{locale} manual-{n:02} repeats a line");
        }
    }
    set_locale("en-US");
}

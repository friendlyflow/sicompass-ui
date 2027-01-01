//! Which typed keys the screen reader says itself.
//!
//! A key typed in insert mode is heard once. The screen reader says it when its own
//! settings tell it to (Orca's key echo, NVDA's "speak typed characters"), and the app
//! says it when they do not. So the app has to know those settings:
//!
//! * Linux: Orca answers on the session bus, and the key it leaves out is spoken through it
//!   without going to braille, where the field with its caret stays on the line.
//! * Windows: NVDA has no way to ask, so its `nvda.ini` is read. NVDA writes a change made
//!   with a key (NVDA+2) there when its configuration is saved, which is at its exit unless
//!   the user does it sooner, and a configuration profile or a portable copy is not looked at.
//!   With "speak typed characters" off, the user wants no key said, so the app stays quiet
//!   too (`TypingEcho::quiet`).
//! * macOS: VoiceOver's setting is private to it, and it says nothing of what is typed into
//!   or moved over in a text field of ours. So the field is no text field to it, and the app
//!   says every character and every move, as for a screen reader that does not hear the keys.
//!
//! The asking happens on a thread of its own, so a stuck screen reader never holds up a key.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

/// Which characters the screen reader says as they are typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Said(u8);

impl Said {
    const LETTERS: u8 = 1;
    const DIGITS: u8 = 2;
    const PUNCTUATION: u8 = 4;
    const SPACE: u8 = 8;
    /// Every character, but only in a text field.
    const IN_FIELD: u8 = 16;

    pub(crate) const NOTHING: Self = Self(0);
    /// What a screen reader that has not told us is taken to do, which is what Orca does
    /// until it is set otherwise.
    pub(crate) const EVERY_KEY: Self =
        Self(Self::LETTERS | Self::DIGITS | Self::PUNCTUATION | Self::SPACE);
    #[cfg(any(target_os = "windows", test))]
    pub(crate) const ONLY_IN_FIELDS: Self = Self(Self::IN_FIELD);

    /// Orca's settings, by the names it gives them on the bus. Its rule for a key is
    /// `should_echo_keyboard_event`: the kind of key counts only while key echo is on, and
    /// echo by character says what lands in a text field, whatever the key.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn by_orca(setting: impl Fn(&str) -> Option<bool>) -> Self {
        let on = |name: &str| setting(name).unwrap_or(true);
        let by_character = setting("CharacterEchoEnabled").unwrap_or(false);
        let mut said = 0;
        if by_character {
            said |= Self::IN_FIELD;
        }
        if on("KeyEchoEnabled") {
            for (name, kind) in [
                ("AlphabeticKeysEnabled", Self::LETTERS),
                ("NumericKeysEnabled", Self::DIGITS),
                ("PunctuationKeysEnabled", Self::PUNCTUATION),
            ] {
                if on(name) {
                    said |= kind;
                }
            }
            if on("SpaceEnabled") || by_character {
                said |= Self::SPACE;
            }
        }
        Self(said)
    }

    /// NVDA's `nvda.ini`: 0 is off, 1 only in edit controls (what it is until set
    /// otherwise), 2 always. Before 2025 it was a yes or no.
    #[cfg(any(target_os = "windows", test))]
    pub(crate) fn by_nvda(ini: &str) -> Self {
        let mut in_keyboard = false;
        for line in ini.lines().map(str::trim) {
            if line.starts_with('[') {
                in_keyboard = line == "[keyboard]";
            } else if in_keyboard
                && let Some((name, value)) = line.split_once('=')
                && name.trim() == "speakTypedCharacters"
            {
                let value = value.trim().trim_matches(['"', '\'']);
                return match value.to_ascii_lowercase().as_str() {
                    "0" | "false" => Self::NOTHING,
                    "2" => Self(Self::EVERY_KEY.0 | Self::IN_FIELD),
                    _ => Self::ONLY_IN_FIELDS,
                };
            }
        }
        Self::ONLY_IN_FIELDS
    }

    fn says(self, typed: char, in_field: bool) -> bool {
        let kind = if typed == ' ' {
            Self::SPACE
        } else if typed.is_alphabetic() {
            Self::LETTERS
        } else if typed.is_numeric() {
            Self::DIGITS
        } else {
            Self::PUNCTUATION
        };
        self.0 & kind != 0 || (in_field && self.0 & Self::IN_FIELD != 0)
    }
}

/// What the thread that talks to the screen reader is asked.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    /// Look at the settings again.
    Settings,
    /// Say this, without showing it in braille.
    Speak(String),
}

#[derive(Debug)]
pub struct TypingEcho {
    said: AtomicU8,
    /// The screen reader can be handed text to speak that leaves braille alone.
    speaks: AtomicBool,
    /// The screen reader's echo is turned off, and the app says no key either.
    quiet: AtomicBool,
    asks: OnceLock<mpsc::Sender<Ask>>,
}

impl Default for TypingEcho {
    fn default() -> Self {
        Self {
            said: AtomicU8::new(Said::EVERY_KEY.0),
            speaks: AtomicBool::new(false),
            quiet: AtomicBool::new(false),
            asks: OnceLock::new(),
        }
    }
}

impl TypingEcho {
    /// Whether the screen reader says this character itself as it is typed.
    pub(crate) fn says(&self, typed: char, in_field: bool) -> bool {
        Said(self.said.load(Ordering::Relaxed)).says(typed, in_field)
    }

    /// Whether the user turned the screen reader's echo off, so that no typed key is said,
    /// by it or by the app. Only NVDA's "speak typed characters" set to off is taken so.
    pub(crate) fn quiet(&self) -> bool {
        self.quiet.load(Ordering::Relaxed)
    }

    pub(crate) fn set_quiet(&self, quiet: bool) {
        self.quiet.store(quiet, Ordering::Relaxed);
    }

    /// Have the screen reader speak `text` and leave braille as it is. `false` when it
    /// cannot, and then nothing was said.
    pub(crate) fn speak(&self, text: &str) -> bool {
        self.speaks.load(Ordering::Relaxed) && self.ask(Ask::Speak(text.to_owned()))
    }

    fn ask(&self, ask: Ask) -> bool {
        self.asks.get().is_some_and(|asks| asks.send(ask).is_ok())
    }

    /// Look at the screen reader's settings again, which the user may have changed.
    pub(crate) fn look_again(&self) {
        self.ask(Ask::Settings);
    }

    pub(crate) fn set(&self, said: Said, speaks: bool) {
        self.said.store(said.0, Ordering::Relaxed);
        self.speaks.store(speaks, Ordering::Relaxed);
    }

    /// The far end of what this asks, for whoever answers: the thread, or a test.
    pub(crate) fn listen(&self) -> mpsc::Receiver<Ask> {
        let (asks, asked) = mpsc::channel();
        let _ = self.asks.set(asks);
        asked
    }

    /// Start the thread that asks the screen reader. `keys_heard` is
    /// `AppRenderer::keys_heard_by_screen_reader`, which it keeps true to what it finds.
    #[allow(unused_variables)]
    pub(crate) fn start(self: &Arc<Self>, keys_heard: &Arc<AtomicBool>) {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            let asked = self.listen();
            // Weak, so the thread ends with the window it answers.
            let echo = Arc::downgrade(self);
            let keys_heard = Arc::clone(keys_heard);
            std::thread::spawn(move || reader::answer(&asked, &echo, &keys_heard));
        }
        // VoiceOver is not told the keys are heard: the app says them, and the moves.
        #[cfg(target_os = "macos")]
        {
            self.set(Said::NOTHING, false);
            keys_heard.store(false, Ordering::Relaxed);
        }
    }
}

#[cfg(target_os = "linux")]
mod reader {
    use super::{Ask, Said, TypingEcho};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Weak, mpsc};
    use zbus::blocking::{Connection, fdo::DBusProxy};
    use zbus::zvariant::OwnedValue;

    const ORCA: &str = "org.gnome.Orca1.Service";
    const ORCA_PATH: &str = "/org/gnome/Orca1/Service";
    const ECHO_PATH: &str = "/org/gnome/Orca1/Service/TypingEchoPresenter";
    const ECHO: &str = "org.gnome.Orca1.TypingEchoPresenter";

    pub(super) fn answer(
        asked: &mpsc::Receiver<Ask>,
        echo: &Weak<TypingEcho>,
        keys_heard: &AtomicBool,
    ) {
        let Ok(connection) = Connection::session() else {
            return;
        };
        let Ok(bus) = DBusProxy::new(&connection) else {
            return;
        };
        keys_heard.store(
            has_owner(&bus, "org.freedesktop.a11y.Manager"),
            Ordering::Relaxed,
        );
        look(&connection, &bus, echo);
        while let Ok(ask) = asked.recv() {
            match ask {
                Ask::Settings => look(&connection, &bus, echo),
                Ask::Speak(text) => {
                    let _ = connection.call_method(
                        Some(ORCA),
                        ORCA_PATH,
                        Some(ORCA),
                        "SpeakMessage",
                        &(text.as_str(),),
                    );
                }
            }
        }
    }

    fn has_owner(bus: &DBusProxy<'_>, name: &str) -> bool {
        zbus::names::BusName::try_from(name)
            .is_ok_and(|name| bus.name_has_owner(name).unwrap_or(false))
    }

    /// An Orca too old to answer, or none, is taken to say every key.
    fn look(connection: &Connection, bus: &DBusProxy<'_>, echo: &Weak<TypingEcho>) {
        let settings = has_owner(bus, ORCA)
            .then(|| orca_settings(connection))
            .flatten();
        let Some(echo) = echo.upgrade() else {
            return;
        };
        match settings {
            Some(settings) => echo.set(
                Said::by_orca(|name| settings.get(name).and_then(|v| bool::try_from(v).ok())),
                true,
            ),
            None => echo.set(Said::EVERY_KEY, false),
        }
    }

    fn orca_settings(connection: &Connection) -> Option<HashMap<String, OwnedValue>> {
        connection
            .call_method(
                Some(ORCA),
                ECHO_PATH,
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &(ECHO,),
            )
            .ok()?
            .body()
            .deserialize()
            .ok()
    }
}

#[cfg(target_os = "windows")]
mod reader {
    use super::{Ask, Said, TypingEcho};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Weak, mpsc};
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows::core::w;

    pub(super) fn answer(
        asked: &mpsc::Receiver<Ask>,
        echo: &Weak<TypingEcho>,
        keys_heard: &AtomicBool,
    ) {
        look(echo, keys_heard);
        while let Ok(ask) = asked.recv() {
            // Nothing is ever given to speak: `TypingEcho::speaks` stays false.
            if ask == Ask::Settings {
                look(echo, keys_heard);
            }
        }
    }

    /// Another screen reader than NVDA keeps the row, and the app saying every key.
    fn look(echo: &Weak<TypingEcho>, keys_heard: &AtomicBool) {
        // The window NVDA tells other programs to look for to know that it runs.
        let nvda = unsafe { FindWindowW(w!("wxWindowClassNR"), w!("NVDA")) }.is_ok();
        let said = if nvda {
            Said::by_nvda(&nvda_ini().unwrap_or_default())
        } else {
            Said::NOTHING
        };
        let Some(echo) = echo.upgrade() else {
            return;
        };
        echo.set(said, false);
        echo.set_quiet(nvda && said == Said::NOTHING);
        keys_heard.store(nvda, Ordering::Relaxed);
    }

    fn nvda_ini() -> Option<String> {
        ["APPDATA", "LOCALAPPDATA"].iter().find_map(|folder| {
            let folder = PathBuf::from(std::env::var_os(folder)?);
            std::fs::read_to_string(folder.join("nvda").join("nvda.ini")).ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orca(set: &[(&str, bool)]) -> Said {
        Said::by_orca(|name| set.iter().find(|(n, _)| *n == name).map(|(_, on)| *on))
    }

    #[test]
    fn orca_with_key_echo_off_says_nothing() {
        let said = orca(&[("KeyEchoEnabled", false), ("AlphabeticKeysEnabled", true)]);
        for typed in ['a', '1', ',', ' '] {
            assert!(!said.says(typed, true), "{typed:?}");
        }
    }

    #[test]
    fn orca_says_the_kinds_of_key_it_is_set_to() {
        let said = orca(&[("KeyEchoEnabled", true), ("PunctuationKeysEnabled", false)]);
        assert!(said.says('é', true) && said.says('1', false) && said.says(' ', true));
        assert!(!said.says(',', true));
    }

    #[test]
    fn orcas_echo_by_character_is_for_text_fields() {
        let said = orca(&[("KeyEchoEnabled", false), ("CharacterEchoEnabled", true)]);
        assert!(said.says('a', true) && said.says(',', true));
        assert!(!said.says('a', false), "a search is no text field");
    }

    #[test]
    fn nvda_says_what_its_configuration_tells_it_to() {
        let ini = |value: &str| {
            Said::by_nvda(&format!(
                "schemaVersion = 25\r\n[speech]\r\n\tspeakTypedCharacters = 9\r\n\
                 [keyboard]\r\n\tspeakTypedCharacters = {value}\r\n[mouse]\r\n"
            ))
        };
        for off in ["0", "False"] {
            assert_eq!(ini(off), Said::NOTHING, "{off}");
        }
        for in_fields in ["1", "True"] {
            assert_eq!(ini(in_fields), Said::ONLY_IN_FIELDS, "{in_fields}");
        }
        assert!(ini("2").says('a', false) && ini("2").says('a', true));
        // NVDA has nothing written down until something is changed.
        assert_eq!(Said::by_nvda(""), Said::ONLY_IN_FIELDS);
        assert_eq!(Said::by_nvda("[keyboard]\n[mouse]\n"), Said::ONLY_IN_FIELDS);
    }

    #[test]
    fn only_a_screen_reader_that_takes_speech_is_given_it() {
        let echo = TypingEcho::default();
        let asked = echo.listen();
        assert!(!echo.speak("a"));
        echo.set(Said::NOTHING, true);
        assert!(echo.speak("a"));
        assert_eq!(asked.try_recv(), Ok(Ask::Speak("a".to_owned())));
        assert!(asked.try_recv().is_err());
    }
}

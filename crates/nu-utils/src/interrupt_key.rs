//! The key that interrupts, as the terminal is set up to send it.
//!
//! A terminal in its normal mode turns its interrupt character (`stty intr`, Ctrl+C unless
//! someone changed it) into `SIGINT`. Line editors and prompts that read keys in raw mode see that
//! character as a plain key press instead, so they have to look up which key it is. This module
//! does that, so they can treat the configured key as the interrupt rather than always Ctrl+C.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The key the terminal is set up to interrupt with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptKey {
    /// A key press. Ctrl+C is the usual one.
    Key(KeyModifiers, KeyCode),
    /// The terminal has no interrupt character (`stty intr undef`).
    Disabled,
}

impl Default for InterruptKey {
    /// Ctrl+C, the usual interrupt key.
    fn default() -> Self {
        InterruptKey::CTRL_C
    }
}

impl InterruptKey {
    /// Ctrl+C, the interrupt key when the terminal says nothing else.
    pub const CTRL_C: InterruptKey = InterruptKey::Key(KeyModifiers::CONTROL, KeyCode::Char('c'));

    /// The interrupt key of the terminal on standard input, or of the controlling terminal
    /// (`/dev/tty`) when standard input isn't one, as when a viewer reads piped data.
    ///
    /// Falls back to Ctrl+C when neither can be read, and on platforms without terminal
    /// settings, such as Windows.
    pub fn from_terminal() -> InterruptKey {
        #[cfg(unix)]
        {
            use nix::sys::termios::{SpecialCharacterIndices, Termios, tcgetattr};
            let from = |termios: Termios| {
                InterruptKey::from_byte(
                    termios.control_chars[SpecialCharacterIndices::VINTR as usize],
                )
            };
            if let Ok(termios) = tcgetattr(std::io::stdin()) {
                return from(termios);
            }
            if let Ok(tty) = std::fs::File::open("/dev/tty")
                && let Ok(termios) = tcgetattr(&tty)
            {
                return from(termios);
            }
        }
        InterruptKey::CTRL_C
    }

    /// The key a terminal sends for the interrupt character `byte`, as crossterm reports it.
    ///
    /// `0x00` and `0xff` mean "no interrupt character" (`_POSIX_VDISABLE` on Linux and the BSDs).
    pub fn from_byte(byte: u8) -> InterruptKey {
        match byte {
            0x00 | 0xff => InterruptKey::Disabled,
            0x08 => InterruptKey::Key(KeyModifiers::NONE, KeyCode::Backspace),
            0x09 => InterruptKey::Key(KeyModifiers::NONE, KeyCode::Tab),
            0x0a | 0x0d => InterruptKey::Key(KeyModifiers::NONE, KeyCode::Enter),
            0x1b => InterruptKey::Key(KeyModifiers::NONE, KeyCode::Esc),
            // Ctrl+A to Ctrl+Z.
            0x01..=0x1a => InterruptKey::Key(
                KeyModifiers::CONTROL,
                KeyCode::Char((b'a' + byte - 1) as char),
            ),
            // Ctrl+\, Ctrl+], Ctrl+^ and Ctrl+_: crossterm reports these as Ctrl+4 to Ctrl+7.
            0x1c..=0x1f => InterruptKey::Key(
                KeyModifiers::CONTROL,
                KeyCode::Char((b'4' + byte - 0x1c) as char),
            ),
            0x7f => InterruptKey::Key(KeyModifiers::NONE, KeyCode::Backspace),
            byte if byte.is_ascii() => {
                InterruptKey::Key(KeyModifiers::NONE, KeyCode::Char(byte as char))
            }
            // A byte above 0x7f is only the first byte of a character in UTF-8, which a
            // terminal can't send as one key. Keep the usual key rather than none.
            _ => InterruptKey::CTRL_C,
        }
    }

    /// Whether `event` is a press of this key.
    ///
    /// Only the Control modifier is compared for control keys, so Ctrl+Shift+C still interrupts
    /// when the interrupt key is Ctrl+C, as it did before.
    pub fn matches(&self, event: &KeyEvent) -> bool {
        match self {
            InterruptKey::Disabled => false,
            InterruptKey::Key(modifiers, code) => {
                if event.code != *code {
                    return false;
                }
                if modifiers.contains(KeyModifiers::CONTROL) {
                    event.modifiers.contains(KeyModifiers::CONTROL)
                } else {
                    !event.modifiers.contains(KeyModifiers::CONTROL)
                        && !event.modifiers.contains(KeyModifiers::ALT)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(modifiers: KeyModifiers, code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn default_interrupt_is_ctrl_c() {
        assert_eq!(InterruptKey::from_byte(0x03), InterruptKey::CTRL_C);
    }

    #[test]
    fn control_letters_map_to_ctrl_keys() {
        assert_eq!(
            InterruptKey::from_byte(0x0b),
            InterruptKey::Key(KeyModifiers::CONTROL, KeyCode::Char('k'))
        );
        assert_eq!(
            InterruptKey::from_byte(0x11),
            InterruptKey::Key(KeyModifiers::CONTROL, KeyCode::Char('q'))
        );
        assert_eq!(
            InterruptKey::from_byte(0x1a),
            InterruptKey::Key(KeyModifiers::CONTROL, KeyCode::Char('z'))
        );
    }

    #[test]
    fn control_punctuation_maps_like_crossterm() {
        assert_eq!(
            InterruptKey::from_byte(0x1c),
            InterruptKey::Key(KeyModifiers::CONTROL, KeyCode::Char('4'))
        );
        assert_eq!(
            InterruptKey::from_byte(0x1f),
            InterruptKey::Key(KeyModifiers::CONTROL, KeyCode::Char('7'))
        );
    }

    #[test]
    fn special_bytes_map_to_their_keys() {
        assert_eq!(
            InterruptKey::from_byte(0x7f),
            InterruptKey::Key(KeyModifiers::NONE, KeyCode::Backspace)
        );
        assert_eq!(
            InterruptKey::from_byte(0x1b),
            InterruptKey::Key(KeyModifiers::NONE, KeyCode::Esc)
        );
        assert_eq!(
            InterruptKey::from_byte(b'q'),
            InterruptKey::Key(KeyModifiers::NONE, KeyCode::Char('q'))
        );
    }

    #[test]
    fn undefined_interrupt_is_disabled() {
        assert_eq!(InterruptKey::from_byte(0x00), InterruptKey::Disabled);
        assert_eq!(InterruptKey::from_byte(0xff), InterruptKey::Disabled);
        assert!(!InterruptKey::Disabled.matches(&key(KeyModifiers::CONTROL, KeyCode::Char('c'))));
    }

    #[test]
    fn matches_only_the_configured_key() {
        let ctrl_k = InterruptKey::from_byte(0x0b);
        assert!(ctrl_k.matches(&key(KeyModifiers::CONTROL, KeyCode::Char('k'))));
        assert!(!ctrl_k.matches(&key(KeyModifiers::CONTROL, KeyCode::Char('c'))));
        assert!(!ctrl_k.matches(&key(KeyModifiers::NONE, KeyCode::Char('k'))));
        assert!(InterruptKey::CTRL_C.matches(&key(
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            KeyCode::Char('c')
        )));
    }

    #[cfg(unix)]
    #[test]
    fn reads_the_interrupt_character_of_a_terminal() {
        use nix::pty::openpty;
        use nix::sys::termios::{SetArg, SpecialCharacterIndices, tcgetattr, tcsetattr};

        let pty = openpty(None, None).expect("opening a pseudo-terminal");
        let mut termios = tcgetattr(&pty.slave).expect("reading the terminal mode");
        termios.control_chars[SpecialCharacterIndices::VINTR as usize] = 0x0b;
        tcsetattr(&pty.slave, SetArg::TCSANOW, &termios).expect("setting intr");
        let termios = tcgetattr(&pty.slave).expect("reading the terminal mode");
        assert_eq!(
            InterruptKey::from_byte(termios.control_chars[SpecialCharacterIndices::VINTR as usize]),
            InterruptKey::Key(KeyModifiers::CONTROL, KeyCode::Char('k'))
        );
    }
}

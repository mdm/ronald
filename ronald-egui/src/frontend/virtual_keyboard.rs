//! Translates text coming from a virtual (on-screen) keyboard into guest key strokes.
//!
//! Virtual keyboards on mobile browsers don't produce usable key events: printable keys arrive
//! as `keydown` with `keyCode` 229 / `key == "Unidentified"`, which eframe drops. The typed text
//! is delivered through eframe's hidden text agent instead, as [`egui::Event::Text`] or as IME
//! composition events ([`egui::ImeEvent`]). Because the host never tells us how long a key was
//! held, we synthesize a press and release with fixed timings so the guest firmware picks up
//! every key stroke.

use std::collections::VecDeque;

use eframe::egui;
use ronald_core::Driver;
use web_time::{Duration, Instant};

/// How long a synthesized key is held down. The CPC firmware scans the keyboard every 1/50 s, so
/// this covers several scans.
const HOLD: Duration = Duration::from_millis(60);
/// Pause after releasing a key, so that repeated characters register as separate strokes.
const GAP: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stroke {
    key: &'static str,
    shift: bool,
}

impl Stroke {
    const fn plain(key: &'static str) -> Self {
        Self { key, shift: false }
    }

    const fn shifted(key: &'static str) -> Self {
        Self { key, shift: true }
    }

    /// Map a character to the key stroke producing it on the CPC's (UK) keyboard.
    fn from_char(c: char) -> Option<Self> {
        const LETTERS: [&str; 26] = [
            "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q",
            "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
        ];
        const DIGITS: [&str; 10] = [
            "Key0", "Key1", "Key2", "Key3", "Key4", "Key5", "Key6", "Key7", "Key8", "Key9",
        ];

        let stroke = match c {
            'a'..='z' => Self::plain(LETTERS[(c as u8 - b'a') as usize]),
            'A'..='Z' => Self::shifted(LETTERS[(c as u8 - b'A') as usize]),
            '0'..='9' => Self::plain(DIGITS[(c as u8 - b'0') as usize]),
            '!' => Self::shifted("Key1"),
            '"' => Self::shifted("Key2"),
            '#' => Self::shifted("Key3"),
            '$' => Self::shifted("Key4"),
            '%' => Self::shifted("Key5"),
            '&' => Self::shifted("Key6"),
            '\'' => Self::shifted("Key7"),
            '(' => Self::shifted("Key8"),
            ')' => Self::shifted("Key9"),
            '_' => Self::shifted("Key0"),
            '-' => Self::plain("Minus"),
            '=' => Self::shifted("Minus"),
            '^' => Self::plain("Caret"),
            '£' => Self::shifted("Caret"),
            '@' => Self::plain("At"),
            '|' => Self::shifted("At"),
            '[' => Self::plain("BracketLeft"),
            '{' => Self::shifted("BracketLeft"),
            ']' => Self::plain("BracketRight"),
            '}' => Self::shifted("BracketRight"),
            ':' => Self::plain("Colon"),
            '*' => Self::shifted("Colon"),
            ';' => Self::plain("Semicolon"),
            '+' => Self::shifted("Semicolon"),
            ',' => Self::plain("Comma"),
            '<' => Self::shifted("Comma"),
            '.' => Self::plain("Period"),
            '>' => Self::shifted("Period"),
            '/' => Self::plain("Slash"),
            '?' => Self::shifted("Slash"),
            '\\' => Self::plain("Backslash"),
            '`' => Self::shifted("Backslash"),
            ' ' => Self::plain("Space"),
            '\n' | '\r' => Self::plain("Enter"),
            _ => return None,
        };

        Some(stroke)
    }

    fn press(self, driver: &mut Driver) {
        if self.shift {
            driver.press_key("Shift");
        }
        driver.press_key(self.key);
    }

    fn release(self, driver: &mut Driver) {
        driver.release_key(self.key);
        if self.shift {
            driver.release_key("Shift");
        }
    }
}

enum Phase {
    Down(Stroke),
    Gap,
}

#[derive(Default)]
pub struct TextInput {
    queue: VecDeque<Stroke>,
    current: Option<(Phase, Instant)>,
    /// Text of the IME composition in progress, which has already been typed into the guest.
    preedit: String,
    /// Backspace key presses seen in the current frame's events.
    key_deletes: u32,
}

impl TextInput {
    pub fn handle_event(&mut self, event: &egui::Event) {
        match event {
            egui::Event::Text(text) => self.type_text(text),
            egui::Event::Ime(egui::ImeEvent::Preedit(text)) => {
                self.replace_preedit(text);
            }
            egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                self.replace_preedit(text);
                self.preedit.clear();
            }
            egui::Event::Ime(egui::ImeEvent::Enabled | egui::ImeEvent::Disabled) => {
                self.preedit.clear();
            }
            egui::Event::Key {
                key, pressed: true, ..
            } if Self::claims(event) => match key {
                egui::Key::Enter => self.queue.push_back(Stroke::plain("Enter")),
                egui::Key::Backspace => self.key_deletes += 1,
                _ => {}
            },
            _ => {}
        }
    }

    /// Key events handled here rather than by the key mapper. Virtual keyboards press and
    /// release keys instantly, often within one frame, so the key mapper would lose them.
    pub fn claims(event: &egui::Event) -> bool {
        matches!(
            event,
            egui::Event::Key {
                key: egui::Key::Enter | egui::Key::Backspace,
                ..
            }
        )
    }

    /// Call after [`Self::handle_event`] has seen all events of a frame.
    ///
    /// `dom_deletes` counts the deletions reported by `beforeinput` events. Depending on the
    /// keyboard, a backspace shows up as a key event, as a `beforeinput` event, or as both, so
    /// the larger of the two counts is used.
    pub fn end_frame(&mut self, dom_deletes: u32) {
        let deletes = self.key_deletes.max(dom_deletes);
        self.queue.extend(std::iter::repeat_n(
            Stroke::plain("Delete"),
            deletes as usize,
        ));
        self.key_deletes = 0;
    }

    /// Advance the synthesized key strokes. Call once per frame while the emulation is running.
    pub fn update(&mut self, driver: &mut Driver) {
        let now = Instant::now();

        match self.current {
            Some((Phase::Down(stroke), since)) if now - since >= HOLD => {
                stroke.release(driver);
                self.current = Some((Phase::Gap, now));
            }
            Some((Phase::Gap, since)) if now - since >= GAP => {
                self.current = None;
            }
            _ => {}
        }

        if self.current.is_none()
            && let Some(stroke) = self.queue.pop_front()
        {
            stroke.press(driver);
            self.current = Some((Phase::Down(stroke), now));
        }
    }

    fn type_text(&mut self, text: &str) {
        self.queue.extend(text.chars().filter_map(|c| {
            let stroke = Stroke::from_char(c);
            if stroke.is_none() {
                log::debug!("No CPC key for character {c:?}");
            }
            stroke
        }));
    }

    /// Bring the guest from the current preedit text to `text`, by deleting the characters that
    /// differ and typing the new ones.
    fn replace_preedit(&mut self, text: &str) {
        let common = self
            .preedit
            .chars()
            .zip(text.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let removed = self.preedit.chars().count() - common;
        let added: String = text.chars().skip(common).collect();

        self.queue
            .extend(std::iter::repeat_n(Stroke::plain("Delete"), removed));
        self.type_text(&added);
        self.preedit = text.to_owned();
    }
}

/// Watches eframe's text agent (the hidden `<input>` receiving virtual keyboard input) for
/// backspaces.
///
/// Gboard and other virtual keyboards often report backspace as `keydown` with `keyCode` 229,
/// which eframe discards. And since the text agent is always empty, no `input` event follows
/// either. A `beforeinput` event with `inputType` `deleteContentBackward` is still emitted.
#[cfg(target_arch = "wasm32")]
pub struct DeleteListener {
    deletes: std::rc::Rc<std::cell::Cell<u32>>,
    target: web_sys::EventTarget,
    callback: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::InputEvent)>,
}

#[cfg(target_arch = "wasm32")]
impl DeleteListener {
    /// Returns `None` if the text agent can't be found (yet).
    pub fn attach() -> Option<Self> {
        use wasm_bindgen::JsCast;

        // eframe's text agent is the only `<input>` on the page.
        let target: web_sys::EventTarget = web_sys::window()?
            .document()?
            .query_selector("input")
            .ok()??
            .into();

        let deletes = std::rc::Rc::new(std::cell::Cell::new(0));
        let callback = wasm_bindgen::closure::Closure::<dyn FnMut(_)>::new({
            let deletes = deletes.clone();
            move |event: web_sys::InputEvent| {
                // While composing, deletions show up as IME preedit updates instead.
                if event.input_type() == "deleteContentBackward" && !event.is_composing() {
                    deletes.set(deletes.get() + 1);
                }
            }
        });

        target
            .add_event_listener_with_callback("beforeinput", callback.as_ref().unchecked_ref())
            .ok()?;

        Some(Self {
            deletes,
            target,
            callback,
        })
    }

    /// Deletions seen since the last call.
    pub fn take(&self) -> u32 {
        self.deletes.take()
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for DeleteListener {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;

        let _ = self.target.remove_event_listener_with_callback(
            "beforeinput",
            self.callback.as_ref().unchecked_ref(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(input: &TextInput) -> Vec<(&'static str, bool)> {
        input.queue.iter().map(|s| (s.key, s.shift)).collect()
    }

    #[test]
    fn text_maps_to_cpc_keys() {
        let mut input = TextInput::default();
        input.handle_event(&egui::Event::Text("aB1\"".into()));
        assert_eq!(
            keys(&input),
            vec![("A", false), ("B", true), ("Key1", false), ("Key2", true)]
        );
    }

    #[test]
    fn preedit_is_typed_incrementally() {
        let mut input = TextInput::default();
        input.handle_event(&egui::Event::Ime(egui::ImeEvent::Preedit("ru".into())));
        input.handle_event(&egui::Event::Ime(egui::ImeEvent::Preedit("run".into())));
        // Autocorrect replaces the last character.
        input.handle_event(&egui::Event::Ime(egui::ImeEvent::Commit("rum".into())));
        assert_eq!(
            keys(&input),
            vec![
                ("R", false),
                ("U", false),
                ("N", false),
                ("Delete", false),
                ("M", false)
            ]
        );
        assert!(input.preedit.is_empty());
    }

    fn key_press(key: egui::Key, physical_key: Option<egui::Key>) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn virtual_enter_and_backspace() {
        let mut input = TextInput::default();
        input.handle_event(&key_press(egui::Key::Enter, None));
        input.handle_event(&key_press(egui::Key::Backspace, Some(egui::Key::Backspace)));
        input.end_frame(0);
        assert_eq!(keys(&input), vec![("Enter", false), ("Delete", false)]);
    }

    #[test]
    fn backspace_from_dom_only() {
        let mut input = TextInput::default();
        input.end_frame(2);
        assert_eq!(keys(&input), vec![("Delete", false), ("Delete", false)]);
    }

    #[test]
    fn backspace_reported_twice_is_deleted_once() {
        let mut input = TextInput::default();
        input.handle_event(&key_press(egui::Key::Backspace, None));
        input.end_frame(1);
        assert_eq!(keys(&input), vec![("Delete", false)]);
        // The count doesn't carry over into the next frame.
        input.end_frame(0);
        assert_eq!(keys(&input), vec![("Delete", false)]);
    }
}

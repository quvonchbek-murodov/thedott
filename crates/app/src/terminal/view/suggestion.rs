use gpui_kit::*;

use super::super::emulator::typed_input;
use super::TerminalView;
use super::input::without_controls;
use crate::settings::Settings;

/// Offers to finish the command being typed with one that was run before.
impl TerminalView {
    /// What would follow the typed text, and how many columns are free to show it.
    pub(in crate::terminal) fn suggestion(&self, cx: &App) -> Option<(String, usize)> {
        if !Settings::get(cx).suggests_commands || self.awaits_echo || !self.composing.is_empty() {
            return None;
        }
        let (typed, free) = typed_input(&self.emulator.as_ref()?.term.lock())?;
        let (place, directory) = &self.place;
        let command = self.history.read(cx).suggestion(&typed, place, directory)?;
        Some((command[typed.len()..].into(), free))
    }

    /// Takes the suggestion if this key asks for it: Right or End for all of it, Option-Right for a word.
    pub(super) fn accept_suggestion(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let modifiers = keystroke.modifiers;
        let is_word = match (keystroke.key.as_str(), modifiers.number_of_modifiers()) {
            ("right" | "end", 0) => false,
            ("e", 1) if modifiers.control => false,
            ("right", 1) if modifiers.platform => false,
            ("right", 1) if modifiers.alt => true,
            _ => return false,
        };
        let Some((rest, _)) = self.suggestion(cx) else { return false };
        let word_start = rest.find(|character: char| !character.is_whitespace()).unwrap_or(0);
        let word_end = rest[word_start..].find([' ', '/']).map_or(rest.len(), |index| word_start + index + 1);
        self.write(without_controls(if is_word { &rest[..word_end] } else { &rest }), cx);
        true
    }
}

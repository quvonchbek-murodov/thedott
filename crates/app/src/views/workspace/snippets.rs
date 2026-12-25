use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::Snippet;

use super::Workspace;
use crate::actions::ShowSnippets;
use crate::prompt;
use crate::views::snippet_dialog::{SnippetDialog, SnippetDialogEvent};
use crate::views::snippet_editor::SnippetEditor;
use crate::views::snippet_search::{SnippetSearch, SnippetSearchEvent};

/// The commands and messages the user has kept.
impl Workspace {
    pub(super) fn show_snippets(&mut self, _: &ShowSnippets, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<SnippetSearch>(window, cx) {
            return;
        }
        let snippets = self.stores.snippets.read(cx).snippets().to_vec();
        let search = cx.new(|cx| SnippetSearch::new(snippets, window, cx));
        cx.subscribe_in(&search, window, |this, _, event: &SnippetSearchEvent, window, cx| {
            if !matches!(event, SnippetSearchEvent::Place { .. }) {
                this.dismiss(window, cx);
            }
            match event {
                SnippetSearchEvent::Use(snippet) => this.use_snippet(snippet.clone(), window, cx),
                SnippetSearchEvent::Edit(snippet) => {
                    this.edit_snippet(snippet.clone(), Snippet::default(), window, cx);
                }
                SnippetSearchEvent::Place { snippet, target } => {
                    let placed = this.stores.snippets.update(cx, |store, _| store.place(snippet, target));
                    if let Err(error) = placed {
                        prompt::show_error("The order couldn’t be saved", &error.to_string(), window, cx);
                    }
                }
                SnippetSearchEvent::Dismiss => {}
            }
        })
        .detach();
        self.show_dialog(search, cx);
    }

    /// Changes `old`, or adds one that starts from `draft`.
    pub(super) fn edit_snippet(
        &mut self,
        old: Option<Snippet>,
        draft: Snippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = cx.new(|cx| SnippetEditor::new(old, draft, self.stores.snippets.clone(), window, cx));
        self.show_closing_dialog(editor, window, cx);
    }

    /// Asks for what is missing first.
    pub(super) fn use_snippet(&mut self, snippet: Snippet, window: &mut Window, cx: &mut Context<Self>) {
        if snippet.blanks().is_empty() {
            return self.place_snippet(snippet.is_message, snippet.text, window, cx);
        }
        let is_message = snippet.is_message;
        let dialog = cx.new(|cx| SnippetDialog::new(snippet, window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &SnippetDialogEvent, window, cx| {
            this.dismiss(window, cx);
            if let SnippetDialogEvent::Use(text) = event {
                this.place_snippet(is_message, text.clone(), window, cx);
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    /// Nothing is run or sent, so the user can still change it.
    fn place_snippet(&mut self, is_message: bool, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session().cloned() else { return };
        if is_message {
            self.send_to_agent(&session, text, None, window, cx);
        } else {
            self.propose_command(text, window, cx);
        }
    }
}

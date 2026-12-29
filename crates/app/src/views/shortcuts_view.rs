use gpui_kit::base::input::Search;
use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::actions::*;
use crate::theme;
use crate::ui;

type Shortcut = (&'static str, Box<dyn Action>);

/// Lists what can be done from the keyboard. The keys come from the bindings themselves.
pub struct ShortcutsView {
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for ShortcutsView {}

fn terminals() -> Vec<Shortcut> {
    vec![
        ("New terminal", Box::new(NewTerminal)),
        ("New window", Box::new(NewWindow)),
        ("Split terminal", Box::new(SplitTerminal)),
        ("Separate terminals", Box::new(SeparateTerminals)),
        ("Previous terminal", Box::new(PreviousTerminal)),
        ("Next terminal", Box::new(NextTerminal)),
        ("Go to the first terminal", Box::new(GoToTerminal(0))),
        ("Go to terminal on this Mac", Box::new(GoToLocalShell)),
        ("Overview", Box::new(ToggleOverview)),
        ("Close", Box::new(Close)),
    ]
}

fn commands() -> Vec<Shortcut> {
    vec![
        ("Search commands", Box::new(SearchCommands)),
        ("Saved commands and messages", Box::new(ShowSnippets)),
        ("Run on several hosts", Box::new(RunOnHosts)),
        ("Previous command", Box::new(PreviousCommand)),
        ("Next command", Box::new(NextCommand)),
        ("Latest output", Box::new(GoToLatestOutput)),
        ("Copy last output", Box::new(CopyLastOutput)),
        ("Pick from the screen", Box::new(PickFromScreen)),
        ("Filter output", Box::new(FilterOutput)),
        ("Clear", Box::new(ClearTerminal)),
    ]
}

fn agents() -> Vec<Shortcut> {
    vec![
        ("New agent task", Box::new(NewAgentTask)),
        ("Resume session", Box::new(ResumeSession)),
        ("Recap of this session", Box::new(ShowRecap)),
        ("Search this conversation", Box::new(SearchConversation)),
        ("Copy last answer", Box::new(CopyLastAnswer)),
        ("Go to waiting terminal", Box::new(GoToWaiting)),
        ("Review changes", Box::new(ReviewChanges)),
        ("Mark file as read", Box::new(MarkAsRead)),
        ("Send to agent", Box::new(SendToAgent)),
        ("Next messages", Box::new(QueueMessage)),
    ]
}

fn files() -> Vec<Shortcut> {
    vec![
        ("Quick open", Box::new(ShowQuickOpen)),
        ("Find", Box::new(Search)),
        ("Find next", Box::new(FindNext)),
        ("Find previous", Box::new(FindPrevious)),
        ("Find in folder", Box::new(SearchFiles)),
        ("Bookmark this folder", Box::new(ToggleBookmark)),
        ("Save", Box::new(Save)),
    ]
}

fn window() -> Vec<Shortcut> {
    vec![
        ("Toggle sidebar", Box::new(ToggleSidebar)),
        ("Toggle files", Box::new(ToggleFiles)),
        ("Toggle hidden files", Box::new(ToggleHiddenFiles)),
        ("Show editor", Box::new(ShowEditor)),
        ("Show terminal", Box::new(ShowTerminal)),
        ("Go to files", Box::new(ShowFiles)),
        ("Bigger text", Box::new(BiggerText)),
        ("Smaller text", Box::new(SmallerText)),
        ("Default text size", Box::new(DefaultTextSize)),
        ("Settings", Box::new(ShowSettings)),
    ]
}

impl ShortcutsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self { focus }
    }

    fn group(title: &'static str, shortcuts: Vec<Shortcut>, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let rows = shortcuts.into_iter().filter_map(|(label, action)| {
            let keys = ui::shortcut(&*action, window)?;
            Some(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py_1()
                    .child(label)
                    .child(div().text_color(muted).child(keys)),
            )
        });
        div()
            .flex()
            .flex_col()
            .child(div().pb_1().text_size(theme::SMALL_TEXT).text_color(muted).child(title))
            .children(rows)
    }
}

impl Render for ShortcutsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let column = || div().flex_1().min_w_0().flex().flex_col().gap_5();
        let left = column().child(Self::group("Terminals", terminals(), window, cx)).child(Self::group(
            "Commands",
            commands(),
            window,
            cx,
        ));
        let right = column()
            .child(Self::group("Agents", agents(), window, cx))
            .child(Self::group("Files", files(), window, cx))
            .child(Self::group("Window", self::window(), window, cx));
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(div().flex().gap_8().child(left).child(right));
        let header = ui::dialog_header("Keyboard shortcuts", cx.listener(|_, _, _, cx| cx.emit(DismissEvent)));
        ui::dialog_with_header(px(600.0), header, content, cx)
    }
}

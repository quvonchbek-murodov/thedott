use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::file_name;
use thedott_core::services::agent_sessions::background::{self, BackgroundSession, BackgroundState, ListedSession};
use thedott_core::services::agent_sessions::retention::{self, Leaving};
use thedott_core::services::agent_sessions::{self, AgentSession};
use thedott_core::services::{app_paths, quick_match};

use super::monitor_pane::action;
use super::palette::{self, SelectNext, SelectPrevious};
use crate::{theme, ui};

/// How many conversations are looked at.
const RECENT: usize = 200;
const SHOWN: usize = 50;
/// Shorter words are in almost every conversation.
const SHORTEST_READ: usize = 3;
const TYPING_PAUSE: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub enum SessionSearchEvent {
    Resume(AgentSession),
    /// To put a command at the prompt of a terminal in this folder.
    Propose {
        directory: String,
        command: String,
    },
    /// To change a setting of an agent in this file.
    OpenSettings(String),
    Dismiss,
}

struct Match {
    /// The place in `sessions`.
    index: usize,
    /// What was said, if the title doesn’t match.
    said: Option<String>,
}

/// Finds a conversation with an agent on this Mac, from any folder, and what Claude Code does in the background.
pub struct SessionSearch {
    sessions: Option<Vec<ListedSession>>,
    /// Whether there are sessions with more than one agent, so that it matters which.
    names_agents: bool,
    input: Entity<InputState>,
    matches: Vec<Match>,
    selected: usize,
    scroll: ScrollHandle,
    /// What Claude Code is about to delete.
    leaving: Option<Leaving>,
    is_cancelled: Arc<AtomicBool>,
    _loading: Task<()>,
    /// Looks through what was said, which takes longer than the titles.
    reading: Option<Task<()>>,
}

impl EventEmitter<SessionSearchEvent> for SessionSearch {}

impl SessionSearch {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search titles, folders and what was said"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.update_matches(cx),
            InputEvent::PressEnter { .. } => this.choose(this.selected, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.on_release(|this, _| this.is_cancelled.store(true, Ordering::Relaxed)).detach();
        let is_cancelled = Arc::<AtomicBool>::default();
        let asked = is_cancelled.clone();
        // Claude Code takes a while to start, and the rest of the list doesn’t wait for it.
        let asking = cx.background_executor().spawn(async move { background::sessions(&asked) });
        let loading = cx.spawn(async move |this, cx| {
            let sessions = cx.background_executor().spawn(async { agent_sessions::recent(RECENT) }).await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.list(background::listed(sessions, Vec::new()), cx);
            });
            let leaving = cx.background_executor().spawn(async { retention::leaving() }).await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.leaving = leaving;
                cx.notify();
            });
            let background = asking.await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| this.add_background(background, cx));
        });
        Self {
            sessions: None,
            names_agents: false,
            input,
            matches: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            leaving: None,
            is_cancelled,
            _loading: loading,
            reading: None,
        }
    }

    fn list(&mut self, sessions: Vec<ListedSession>, cx: &mut Context<Self>) {
        self.names_agents = sessions.iter().any(|session| session.agent() != sessions[0].agent());
        self.sessions = Some(sessions);
        self.update_matches(cx);
    }

    /// What was selected stays so, because the user may be about to press Return.
    fn add_background(&mut self, background: Vec<BackgroundSession>, cx: &mut Context<Self>) {
        if background.is_empty() {
            return;
        }
        let selected = self.session(self.selected).cloned();
        let said = self.matches.iter().filter_map(|found| Some((found.index, found.said.clone()?)));
        let said: Vec<_> =
            said.filter_map(|(index, said)| Some((self.sessions.as_ref()?.get(index)?.clone(), said))).collect();
        let sessions = self.sessions.take().unwrap_or_default();
        let conversations = sessions.iter().filter_map(ListedSession::conversation).cloned().collect();
        self.list(background::listed(conversations, background), cx);
        // Finding these again takes a while.
        for (session, said) in said {
            let place = self.sessions.iter().flatten().position(|listed| listed.is_same(&session));
            if let Some(index) = place.filter(|index| !self.is_listed(*index)) {
                self.matches.push(Match { index, said: Some(said) });
            }
        }
        let is_selected = |session: &ListedSession| selected.as_ref().is_some_and(|selected| selected.is_same(session));
        let place = (0..self.matches.len()).find(|index| self.session(*index).is_some_and(is_selected));
        self.select(place.unwrap_or(0), cx);
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_lowercase();
        let rank = |session: &ListedSession| {
            let branch = session.conversation().and_then(|conversation| conversation.branch.as_deref());
            let status = session.background().map(BackgroundSession::status).unwrap_or_default();
            let (branch, directory, agent) = (branch.unwrap_or_default(), session.directory(), session.agent());
            let place = format!("{directory} {branch} {agent} {status}").to_lowercase();
            quick_match::rank_text(&query, &session.title().to_lowercase(), &place)
        };
        let sessions = self.sessions.iter().flatten().enumerate();
        let mut matches: Vec<_> = sessions.filter_map(|(index, session)| Some((rank(session)?, index))).collect();
        if !query.trim().is_empty() {
            matches.sort_unstable();
        }
        self.matches = matches.into_iter().map(|(_, index)| Match { index, said: None }).take(SHOWN).collect();
        self.select(0, cx);
        self.read(&query, cx);
    }

    fn is_listed(&self, index: usize) -> bool {
        self.matches.iter().any(|listed| listed.index == index)
    }

    /// Adds the conversations in which this was said, the latest first.
    fn read(&mut self, query: &str, cx: &mut Context<Self>) {
        self.reading = None;
        if query.trim().chars().count() < SHORTEST_READ {
            return;
        }
        let words: Vec<_> = query.split_whitespace().map(String::from).collect();
        let sessions = self.sessions.iter().flatten().enumerate();
        let unlisted = sessions.filter(|(index, _)| !self.is_listed(*index));
        let sessions: Vec<_> =
            unlisted.filter_map(|(index, session)| Some((index, session.conversation()?.clone()))).collect();
        self.reading = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            for (index, session) in sessions {
                let words = words.clone();
                let said = cx.background_executor().spawn(async move { session.find_said(&words) }).await;
                let Some(said) = said else { continue };
                let added = this.update(cx, |this, cx| {
                    if !this.is_listed(index) {
                        this.matches.push(Match { index, said: Some(said) });
                    }
                    cx.notify();
                    this.matches.len() < SHOWN
                });
                // An error means that the list has closed.
                if !added.unwrap_or(false) {
                    return;
                }
            }
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                cx.notify();
            });
        }));
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn session(&self, index: usize) -> Option<&ListedSession> {
        self.sessions.as_ref()?.get(self.matches.get(index)?.index)
    }

    fn choose(&self, index: usize, cx: &mut Context<Self>) {
        match self.session(index) {
            Some(ListedSession::Conversation(session)) => cx.emit(SessionSearchEvent::Resume(session.clone())),
            Some(ListedSession::Background(session)) => cx.emit(propose(session, session.attach_command())),
            None => {}
        }
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.session(index)?;
        if let ListedSession::Background(background) = session {
            return Some(self.background_row(index, session, background, cx));
        }
        let said = self.matches[index].said.clone();
        let detail =
            |text: String| div().flex_none().max_w(px(180.0)).truncate().text_size(theme::SMALL_TEXT).child(text);
        let muted = cx.theme().muted_foreground;
        let row = palette::row(index, index == self.selected, cx)
            .child(match &said {
                None => div().flex_1().min_w_0().truncate().child(session.title().to_string()),
                Some(_) => div().flex_none().max_w(px(180.0)).truncate().child(session.title().to_string()),
            })
            .children(said.map(|said| {
                div().flex_1().min_w_0().truncate().text_size(theme::SMALL_TEXT).text_color(muted).child(said)
            }))
            .when(self.names_agents, |row| row.child(detail(session.agent().into()).text_color(muted)))
            .child(detail(file_name(session.directory()).into()).text_color(muted))
            .child(detail(ui::age(session.used())).w(px(64.0)).text_right().text_color(muted))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)));
        Some(row.into_any_element())
    }

    /// It has a second line for what the session is doing.
    fn background_row(
        &self,
        index: usize,
        session: &ListedSession,
        background: &BackgroundSession,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let color = match background.state {
            BackgroundState::Blocked => theme::host_color(HostColor::Orange, cx),
            BackgroundState::Working => theme.link,
            BackgroundState::Done => theme::host_color(HostColor::Green, cx),
            BackgroundState::Failed => theme.danger,
            BackgroundState::Stopped | BackgroundState::Unknown => theme.muted_foreground,
        };
        let detail = self.matches[index].said.clone().unwrap_or_else(|| file_name(&background.directory).into());
        let status = ui::small(cx)
            .flex()
            .gap_2()
            .child(div().flex_none().text_color(color).child(background.status()))
            .children(self.names_agents.then(|| div().flex_none().child(session.agent())))
            .child(div().min_w_0().truncate().child(detail));
        let command_button = |label, id, command: String| {
            let event = propose(background, command.clone());
            action(label, (id, index)).tooltip(format!("Puts “{command}” at the prompt")).on_click(cx.listener(
                move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(event.clone());
                },
            ))
        };
        let buttons = background.is_running.then(|| {
            let buttons = div().flex_none().flex().opacity(0.0).group_hover("row", |style| style.opacity(1.0));
            buttons.child(command_button("Output", "output", background.logs_command())).child(command_button(
                "Stop",
                "stop",
                background.stop_command(),
            ))
        });
        let title = div().truncate().child(session.title().to_string());
        palette::row(index, index == self.selected, cx)
            .group("row")
            .h(px(48.0))
            .child(div().flex_1().min_w_0().child(title).child(status))
            .children(buttons)
            .child(ui::small(cx).flex_none().w(px(64.0)).text_right().child(ui::age(session.used())))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
            .into_any_element()
    }

    /// Says that conversations will be gone soon, and where to change that.
    fn notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let leaving = self.leaving.as_ref()?;
        let conversations = match leaving.count {
            1 => "1 conversation".into(),
            count => format!("{count} conversations"),
        };
        let file = leaving.settings.to_string_lossy().into_owned();
        let shown = app_paths::abbreviate_home(&file);
        let place = if leaving.has_settings { String::new() } else { format!(" in {shown}") };
        let text = format!(
            "Claude Code may delete {conversations} within 7 days. To keep them, raise cleanupPeriodDays (now {}){place}.",
            leaving.kept_days
        );
        let open = leaving.has_settings.then(|| {
            Button::new("open-settings")
                .xsmall()
                .ghost()
                .label("Open settings")
                .tooltip(format!("Opens {shown}. Settings of a project or your organization count more."))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(SessionSearchEvent::OpenSettings(file.clone()))))
        });
        let notice = ui::small(cx).flex_none().pl_4().pr_2().py_1p5().border_t_1().border_color(cx.theme().border);
        Some(notice.flex().items_center().gap_2().child(div().flex_1().min_w_0().child(text)).children(open))
    }
}

impl Render for SessionSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<_> = (0..self.matches.len()).filter_map(|index| self.row(index, cx)).collect();
        if rows.is_empty() {
            let text = match &self.sessions {
                None => "Looking for conversations…",
                Some(sessions) if sessions.is_empty() => {
                    "No conversations yet. Start a coding agent on this Mac, and they appear here"
                }
                Some(_) if self.reading.is_some() => "Looking through what was said…",
                Some(_) => "Nothing matches",
            };
            rows.push(palette::empty(text, cx));
        }
        let hint = match self.session(self.selected) {
            Some(ListedSession::Background(_)) => Some("↩ Put the command to attach at the prompt, in its folder"),
            Some(_) => Some("↩ Resume in its folder"),
            None => None,
        };
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(SessionSearchEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().saturating_sub(1)), cx);
            }))
            .child(palette::panel(&self.input, palette::list(&self.scroll, rows), hint, cx).children(self.notice(cx)))
    }
}

fn propose(session: &BackgroundSession, command: String) -> SessionSearchEvent {
    SessionSearchEvent::Propose { directory: session.directory.clone(), command }
}

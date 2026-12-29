use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::Bookmark;
use thedott_core::services::coding_agents;
use thedott_core::services::command_history::is_private;
use thedott_core::services::lent_server::{self, LentRights};
use thedott_core::services::secrets;

use super::{Workspace, tag};
use crate::actions::{NewAgentTask, QueueMessage, SendToAgent, ShowAgentSetup, ShowLentLog, ShowTimeline};
use crate::prompt;
use crate::session::{Review, Session};
use crate::settings::Settings;
use crate::views::agent_dialog::{AgentDialog, AgentDialogEvent, Place, Purpose};
use crate::views::agent_setup_dialog::{AgentSetupDialog, AgentSetupDialogEvent};
use crate::views::queue_dialog::{QueueDialog, QueueDialogEvent};
use crate::views::timeline::{DismissTimeline, Timeline, Who};

/// What has to do with coding agents in the terminals.
impl Workspace {
    /// Passes on what a program says while the user is in another app. In this one, the sidebar shows it.
    pub(super) fn tell_user(&self, session: &Entity<Session>, text: String, window: &Window, cx: &mut Context<Self>) {
        if window.is_window_active() || !Settings::get(cx).notifies {
            return;
        }
        // Notifications stay on screen and may show while the Mac is locked.
        let body = if is_private(&text) { "Wants your attention".into() } else { text };
        cx.show_system_notification(SystemNotification {
            tag: tag(session),
            title: session.read(cx).title().into(),
            body: body.into(),
            actions: Vec::new(),
        });
    }

    /// Goes to the next terminal in which a program waits for the user or has finished.
    pub(super) fn show_next_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.sessions.len();
        let others = (1..count).map(|step| (self.active + step) % count);
        if let Some(index) = others.into_iter().find(|index| self.sessions[*index].read(cx).needs_user(cx)) {
            self.show(index, window, cx);
        }
    }

    /// Puts text into the agent’s input, where the user can add to it before sending it. Asks first if it seems to hold
    /// a password or key. The comments of the review are cleared if the text was made of them.
    pub(super) fn send_to_agent(
        &mut self,
        from: &Entity<Session>,
        text: String,
        review: Option<Entity<Review>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(place) = secrets::first_place(&text) else {
            return self.pass_to_agent(from, &text, review, window, cx);
        };
        let detail = format!("{place}\n\nMost agents send what they read to the company behind them.");
        let answers =
            [PromptButton::new("Hide it and send"), PromptButton::cancel("Cancel"), PromptButton::new("Send all")];
        let question = "This seems to hold a password or key";
        let answer = window.prompt(PromptLevel::Warning, question, Some(&detail), &answers, cx);
        let from = from.clone();
        cx.spawn_in(window, async move |this, cx| {
            let text = match answer.await {
                Ok(0) => secrets::hide(&text),
                Ok(2) => text,
                _ => return,
            };
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| this.pass_to_agent(&from, &text, review, window, cx));
        })
        .detach();
    }

    fn pass_to_agent(
        &mut self,
        from: &Entity<Session>,
        text: &str,
        review: Option<Entity<Review>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The nearest one: this terminal, the one beside it, then any other.
        let near = std::iter::once(from).chain(self.partner(from)).chain(&self.sessions);
        let agent = near.into_iter().find(|session| session.read(cx).runs_agent(cx)).cloned();
        let Some(index) = agent.and_then(|agent| self.sessions.iter().position(|open| *open == agent)) else {
            return self.offer_agent(from, text.into(), window, cx);
        };
        if self.type_for_agent(index, text, window, cx)
            && let Some(review) = review
        {
            review.update(cx, |review, cx| review.clear_comments(cx));
        }
    }

    /// There is no agent for this text yet.
    fn offer_agent(&mut self, from: &Entity<Session>, text: String, window: &mut Window, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        if from.read(cx).directory().is_none() {
            let detail = "The text was copied instead, so that you can paste it wherever you like.";
            return prompt::show_error("No agent is running in this window", detail, window, cx);
        }
        let detail =
            "The text was copied, so that you can paste it wherever you like. You can also start an agent with it.";
        let answers = [PromptButton::new("Start an agent…"), PromptButton::cancel("OK")];
        let question = "No agent is running in this window";
        let answer = window.prompt(PromptLevel::Warning, question, Some(detail), &answers, cx);
        let from = from.clone();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(index) = this.sessions.iter().position(|open| *open == from) {
                    this.show(index, window, cx);
                    this.ask_agent(Purpose::Sent(text), window, cx);
                }
            });
        })
        .detach();
    }

    /// Returns whether the text is there.
    pub(super) fn type_for_agent(
        &mut self,
        index: usize,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.show(index, window, cx);
        // A letter in the text could be taken as the answer.
        if self.sessions[index].read(cx).is_asking(cx) {
            let detail = "Answer its question first, so that this text isn’t taken as the answer.";
            prompt::show_error("The agent is waiting for an answer", detail, window, cx);
            return false;
        }
        self.with_terminal(cx, |terminal, cx| terminal.paste_text(text, cx));
        true
    }

    /// Tells an agent on this Mac how to run commands on a server through the login that is open here.
    pub fn lend_server(&mut self, server: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = server.read(cx).connection().cloned() else {
            return prompt::show_disconnected(window, cx);
        };
        let near = self.partner(server).into_iter().chain(&self.sessions);
        let mut agents = near.filter(|session| session.read(cx).host().is_none() && session.read(cx).runs_agent(cx));
        let Some(agent) = agents.next().cloned() else {
            let detail = "Start Claude Code or another agent in a terminal on this Mac in this window, and try again.";
            return prompt::show_error("No agent is running on this Mac", detail, window, cx);
        };
        let question = format!("Let the agent run commands on {}?", connection.host.display_name());
        let detail = "Commands that surely only read, such as ls or systemctl status, run at once. It can read all \
                      files that you can.\n\n\
                      With “Ask me”, you are asked here about each other command. With “Only look”, they are refused. \
                      With “Allow everything”, whether it asks you is up to the agent.\n\n\
                      This ends with the login. Agent › What Agents Did on Servers lists what was run.";
        let answers = [
            PromptButton::new("Ask me"),
            PromptButton::new("Only look"),
            PromptButton::new("Allow everything"),
            PromptButton::cancel("Cancel"),
        ];
        let answer = window.prompt(PromptLevel::Warning, &question, Some(detail), &answers, cx);
        cx.spawn_in(window, async move |this, cx| {
            let rights = match answer.await {
                Ok(0) => LentRights::Ask,
                Ok(1) => LentRights::Look,
                Ok(2) => LentRights::Everything,
                _ => return,
            };
            let name = connection.host.display_name().to_string();
            let lending = cx.background_spawn(async move { lent_server::lend(&connection, rights) });
            let lent = lending.await;
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                let command = match lent {
                    Ok(command) => command,
                    Err(error) => {
                        return prompt::show_error("The server couldn’t be shared", &error.to_string(), window, cx);
                    }
                };
                let rule = match rights {
                    LentRights::Ask => {
                        "Commands that only read run at once. Others wait until I have allowed them in the terminal \
                         app, so give them a time limit of 10 minutes, and run one thing at a time."
                    }
                    LentRights::Look => {
                        "This only lets you look: commands that could change something are refused. If something has \
                         to be changed, tell me the command."
                    }
                    LentRights::Everything => "Ask me before you change anything there.",
                };
                let message = format!(
                    "You can run commands on the server {name} through my open login. Put the command in place of \
                     COMMAND:\n\n{command} 'COMMAND'\n\n{rule}\n"
                );
                if let Some(index) = this.sessions.iter().position(|open| *open == agent)
                    && agent.read(cx).runs_agent(cx)
                {
                    this.type_for_agent(index, &message, window, cx);
                }
            });
        })
        .detach();
    }

    /// Lists what agents ran on the servers they were allowed to use.
    pub(super) fn show_lent_log(&mut self, _: &ShowLentLog, window: &mut Window, cx: &mut Context<Self>) {
        self.open_timeline(Who::Agents, window, cx);
    }

    pub(super) fn show_timeline(&mut self, _: &ShowTimeline, window: &mut Window, cx: &mut Context<Self>) {
        self.open_timeline(Who::Everybody, window, cx);
    }

    fn open_timeline(&mut self, who: Who, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<Timeline>(window, cx) {
            return;
        }
        let timeline = cx.new(|cx| Timeline::new(who, &self.stores.hosts, window, cx));
        cx.subscribe_in(&timeline, window, |this, _, _: &DismissTimeline, window, cx| this.dismiss(window, cx))
            .detach();
        self.show_dialog(timeline, cx);
    }

    pub(super) fn send_comments(&mut self, from: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = from.read(cx).review().cloned() else { return };
        let message = review.read(cx).message();
        self.send_to_agent(from, message, Some(review), window, cx);
    }

    /// Passes on what is selected in the editor or the terminal, or else the last command and its output.
    pub(super) fn send_selection(&mut self, _: &SendToAgent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session().cloned() else { return };
        let current = session.read(cx);
        let document = current.active_document().map(|document| document.read(cx));
        let document = document.filter(|document| document.editor.focus_handle(cx).contains_focused(window, cx));
        let text = match document {
            Some(document) => Some(document.excerpt(cx)),
            None => {
                let terminal = current.terminal.read(cx);
                terminal.selected_text().or_else(|| terminal.last_output())
            }
        };
        if let Some(text) = text {
            self.send_to_agent(&session, text, None, window, cx);
        }
    }

    /// Shows the messages that the agent in front gets once it is done, and takes more.
    pub(super) fn show_queue(&mut self, _: &QueueMessage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<QueueDialog>(window, cx) {
            return;
        }
        let Some(session) = self.session().cloned() else { return };
        let dialog = cx.new(|cx| QueueDialog::new(session.clone(), window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &QueueDialogEvent, window, cx| {
            this.dismiss(window, cx);
            let QueueDialogEvent::Type { index: place, message } = event else { return };
            let index = this.sessions.iter().position(|open| *open == session);
            if !index.is_some_and(|index| this.type_for_agent(index, message, window, cx)) {
                session.update(cx, |session, cx| session.put_back(*place, message.clone(), cx));
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    /// Shows what tells agents how to work in the folder of the terminal in front.
    pub(super) fn show_agent_setup(&mut self, _: &ShowAgentSetup, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<AgentSetupDialog>(window, cx) {
            return;
        }
        let Some(session) = self.session().cloned() else { return };
        let current = session.read(cx);
        let (connection, environment) = (current.connection().cloned(), current.environment().clone());
        let Some(directory) = current.directory().map(String::from) else { return };
        let Some(files) = current.files().cloned() else {
            return prompt::show_disconnected(window, cx);
        };
        let place = current.bookmark(directory.clone());
        let dialog = cx.new(|cx| AgentSetupDialog::new(files, connection, directory, environment, window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &AgentSetupDialogEvent, window, cx| {
            this.dismiss(window, cx);
            match event {
                AgentSetupDialogEvent::Close => {}
                AgentSetupDialogEvent::Open(path, line) => {
                    session.update(cx, |session, cx| session.open(path.clone(), *line, window, cx));
                }
                AgentSetupDialogEvent::Propose(command) => {
                    this.propose_in(&session, &place, command.clone(), window, cx);
                }
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    /// Asks what an agent should do in the folder of the terminal in front.
    pub(super) fn new_agent_task(&mut self, _: &NewAgentTask, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_agent(Purpose::Task(self.unsent_task.clone()), window, cx);
    }

    /// Offers to have another agent look at the changes that are shown.
    pub(super) fn ask_second_opinion(
        &mut self,
        session: &Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = session.read(cx).review().map(|review| review.read(cx).second_opinion());
        if let Some(request) = request {
            self.ask_agent(Purpose::Review(request), window, cx);
        }
    }

    pub(super) fn ask_agent(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<AgentDialog>(window, cx) {
            return;
        }
        let Some(session) = self.session().map(|session| session.read(cx)) else { return };
        let Some(directory) = session.directory().map(String::from) else { return };
        let (connection, host) = (session.connection().cloned(), session.host().cloned());
        if host.is_some() && connection.is_none() {
            return prompt::show_disconnected(window, cx);
        }
        let running = session.terminal.read(cx).running_command().and_then(coding_agents::agent_in);
        let place = Place { connection, directory, project: session.project(), running };
        let is_task = matches!(purpose, Purpose::Task(_));
        let dialog = cx.new(|cx| AgentDialog::new(place, purpose, window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &AgentDialogEvent, window, cx| {
            if let AgentDialogEvent::Write(task) = event {
                this.unsent_task.clone_from(task);
                return;
            }
            this.dismiss(window, cx);
            let AgentDialogEvent::Start(agents) = event else { return };
            if is_task {
                this.unsent_task.clear();
            }
            for agent in agents {
                let place = Bookmark { host: host.clone(), path: agent.directory.clone() };
                let session = this.open_last(place, Some(agent.command.clone()), window, cx);
                session.update(cx, |session, cx| {
                    session.set_attempt(agent.attempt.clone());
                    if let Some(name) = &agent.name {
                        session.rename(Some(name.clone()), cx);
                    }
                });
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }
}

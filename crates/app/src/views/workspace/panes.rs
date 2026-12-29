use gpui_kit::component::ActiveTheme;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::Workspace;
use crate::prompt;
use crate::session::{Session, SessionKind};
use crate::settings::Settings;
use crate::ui::{self, card};
use crate::views::cluster_pane::ClusterPane;
use crate::views::docker_pane::DockerPane;
use crate::views::editor_pane::EditorPane;
use crate::views::files_panel::{DraggedFile, transfer_row};
use crate::views::log_pane::LogPane;
use crate::views::monitor_pane::MonitorPane;
use crate::views::review_pane::ReviewPane;
use crate::views::sidebar::DraggedTerminal;

/// The middle of the window: one terminal or two side by side, below the file being edited.
impl Workspace {
    pub(super) fn center(&self, active: &Entity<Session>, window_height: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let terminals = match self.pair(active).cloned() {
            None => self.terminal_card(active, false, cx),
            Some([left, right]) => {
                let (left_card, right_card) =
                    (self.terminal_card(&left, left == *active, cx), self.terminal_card(&right, right == *active, cx));
                let panel = || resizable_panel().size_range(px(160.0)..Pixels::MAX);
                h_resizable(("pair", left.entity_id()))
                    .with_handle_appearance(ui::resize_line())
                    .child(panel().child(div().size_full().pr_1().child(left_card)))
                    .child(panel().child(div().size_full().pl_1().child(right_card)))
                    .into_any_element()
            }
        };
        let above = if let Some(review) = active.read(cx).review().cloned() {
            card(cx).child(ReviewPane::new(active.clone(), review))
        } else if let Some(monitor) = active.read(cx).monitor().cloned() {
            card(cx).child(MonitorPane::new(active.clone(), monitor, self.sessions.clone(), cx.weak_entity()))
        } else if let Some(log) = active.read(cx).log().cloned() {
            card(cx).child(LogPane::new(active.clone(), log))
        } else if let Some(cluster) = active.read(cx).cluster().cloned() {
            card(cx).child(ClusterPane::new(active.clone(), cluster))
        } else if let Some(docker) = active.read(cx).docker().cloned() {
            card(cx).child(DockerPane::new(active.clone(), docker))
        } else if let Some(document) = active.read(cx).active_document().cloned() {
            card(cx).child(EditorPane::new(active.clone(), document))
        } else {
            return terminals;
        };
        let state = active.read(cx);
        // What they show is from before the server stopped answering.
        let is_stale =
            state.is_silent() && (state.monitor().is_some() || state.docker().is_some() || state.cluster().is_some());
        let above = above.when(is_stale, |above| above.opacity(0.5));
        v_resizable("center")
            .with_handle_appearance(ui::resize_line())
            .child(resizable_panel().size_range(px(120.0)..Pixels::MAX).child(div().size_full().pb_1().child(above)))
            .child(
                resizable_panel()
                    // In a low window, both can still be read.
                    .size(px(280.0).min(window_height * 0.4))
                    .size_range(px(80.0)..Pixels::MAX)
                    .child(div().size_full().pt_1().child(terminals)),
            )
            .into_any_element()
    }

    /// `stands_out` marks the terminal that has the keyboard when there are two.
    fn terminal_card(&self, session: &Entity<Session>, stands_out: bool, cx: &mut Context<Self>) -> AnyElement {
        let notice = self.notice(session, cx);
        let terminal = session.read(cx).terminal.clone();
        let highlight = cx.theme().link;
        // The file panel shows them while it is open, but only for the terminal in front.
        let is_in_panel = Settings::get(cx).shows_files && self.session() == Some(session);
        let transfers: Vec<_> = session
            .read(cx)
            .transfers()
            .iter()
            .filter(|_| !is_in_panel)
            .map(|transfer| transfer_row(session, transfer, cx))
            .collect();
        card(cx)
            .drag_over::<DraggedTerminal>(move |style, _, _, _| style.border_color(highlight))
            .on_drop(cx.listener(|this, dragged: &DraggedTerminal, window, cx| {
                this.put_beside(&dragged.0, window, cx);
            }))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(highlight))
            .on_drop({
                let session = session.clone();
                move |paths: &ExternalPaths, window, cx| {
                    session.update(cx, |session, cx| session.receive_dropped(paths.paths(), window, cx));
                }
            })
            .drag_over::<DraggedFile>(move |style, _, _, _| style.border_color(highlight))
            .on_drop({
                let session = session.clone();
                move |dragged: &DraggedFile, window, cx| {
                    if !dragged.is_on(session.read(cx).host()) {
                        let detail = "Its path would name another file here.";
                        return prompt::show_error("The file is on another computer", detail, window, cx);
                    }
                    session.update(cx, |session, cx| {
                        session.terminal.update(cx, |terminal, cx| terminal.insert_paths([dragged.path.clone()], cx));
                        session.focus_terminal(window, cx);
                    });
                }
            })
            .when(stands_out, |card| card.border_color(cx.theme().foreground.opacity(0.3)))
            .children(notice)
            .child(div().flex_1().min_h_0().child(terminal))
            .children(transfers)
            .into_any_element()
    }

    pub(super) fn pair(&self, session: &Entity<Session>) -> Option<&[Entity<Session>; 2]> {
        self.pairs.iter().find(|pair| pair.contains(session))
    }

    /// The terminal shown beside this one.
    pub(super) fn partner(&self, session: &Entity<Session>) -> Option<&Entity<Session>> {
        self.pair(session)?.iter().find(|other| *other != session)
    }

    /// The terminals on screen.
    pub(super) fn visible(&self) -> Vec<Entity<Session>> {
        let Some(active) = self.session() else { return Vec::new() };
        self.pair(active).map_or_else(|| vec![active.clone()], |pair| pair.to_vec())
    }

    pub(in crate::views) fn shows(&self, session: &Entity<Session>) -> bool {
        self.visible().contains(session)
    }

    /// Opens a terminal beside the one in front, in the same folder. If there are two already, goes to the other one.
    pub(super) fn split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.session().cloned() else { return };
        let index = match self.partner(&active) {
            Some(partner) => self.sessions.iter().position(|open| open == partner),
            None => {
                let session = active.read(cx);
                let place = session.bookmark(session.directory().unwrap_or_default().into());
                let index = self.active + 1;
                self.open_at(place, index, window, cx);
                self.pairs.push([active, self.sessions[index].clone()]);
                Some(index)
            }
        };
        if let Some(index) = index {
            self.show(index, window, cx);
        }
    }

    /// Puts a command at the prompt of the terminal in front, or of one beside it while that one is busy.
    pub(super) fn propose_command(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.session().cloned() else { return };
        let is_free = |session: &&Entity<Session>| session.read(cx).is_at_prompt(cx);
        let directory = active.read(cx).directory().unwrap_or_default().to_string();
        // Folders on two servers can have the same path.
        let place = active.read(cx).bookmark(directory.clone());
        let beside = self.partner(&active).filter(|partner| {
            let partner = partner.read(cx);
            partner.directory().is_some_and(|directory| partner.bookmark(directory.into()) == place)
        });
        let free = [Some(&active), beside].into_iter().flatten().find(is_free).cloned();
        if let Some(free) = free {
            if let Some(index) = self.sessions.iter().position(|open| *open == free) {
                self.show(index, window, cx);
            }
            return free.update(cx, |session, cx| session.suggest(&command, window, cx));
        }
        let index = self.active + 1;
        self.open_at(place, index, window, cx);
        self.sessions[index].update(cx, |session, _| session.propose_at_start(command));
        if self.partner(&active).is_none() {
            self.pairs.push([active, self.sessions[index].clone()]);
        }
        self.show(index, window, cx);
    }

    /// Puts a command at a prompt on this Mac.
    pub(super) fn propose_on_this_mac(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let is_free = |session: &Entity<Session>| {
            let session = session.read(cx);
            session.is_on_this_mac() && session.is_at_prompt(cx)
        };
        let active = self.session().filter(|session| is_free(session)).map(|_| self.active);
        match active.or_else(|| self.sessions.iter().rposition(is_free)) {
            Some(index) => {
                self.show(index, window, cx);
                self.sessions[index].clone().update(cx, |session, cx| session.suggest(&command, window, cx));
            }
            None => {
                self.open(SessionKind::Local, window, cx);
                self.sessions[self.active].update(cx, |session, _| session.propose_at_start(command));
            }
        }
    }

    /// Shows a terminal beside the one in front.
    pub(in crate::views) fn put_beside(
        &mut self,
        session: &Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.session().cloned().filter(|active| active != session) else { return };
        // It may have ended while it was dragged.
        let Some(index) = self.sessions.iter().position(|open| open == session) else { return };
        self.pairs.retain(|pair| !pair.contains(session) && !pair.contains(&active));
        self.pairs.push([active, session.clone()]);
        self.show(index, window, cx);
    }

    /// Moves a terminal in the list to where another one is.
    pub(in crate::views) fn move_terminal(&mut self, moved: &Entity<Session>, index: usize, cx: &mut Context<Self>) {
        let Some(from) = self.sessions.iter().position(|open| open == moved) else { return };
        let active = self.session().cloned();
        let session = self.sessions.remove(from);
        self.sessions.insert(index.min(self.sessions.len()), session);
        self.active = self.sessions.iter().position(|open| Some(open) == active.as_ref()).unwrap_or(0);
        cx.notify();
    }

    /// Opens another terminal in the same place.
    pub(in crate::views) fn duplicate(
        &mut self,
        session: &Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.sessions.iter().position(|open| open == session) else { return };
        let session = session.read(cx);
        let place = session.bookmark(session.directory().unwrap_or_default().into());
        self.open_at(place, index + 1, window, cx);
        self.show(index + 1, window, cx);
    }

    /// Shows the two terminals one at a time again.
    pub(super) fn separate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.session().cloned() {
            self.pairs.retain(|pair| !pair.contains(&active));
            // The keyboard may be in the one that goes out of sight.
            self.show(self.active, window, cx);
        }
    }
}

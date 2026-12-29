use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::open_requests::{self, Need, OpenRequest, OpenRequests};
use thedott_core::services::quick_match;
use thedott_core::services::user_tool::Problem;

use super::monitor_pane::action;
use super::palette::{self, SelectNext, SelectPrevious};
use super::problem_notice::problem_notice;
use crate::{theme, ui};

pub enum RequestSearchEvent {
    /// Puts a command at a prompt on this Mac.
    Propose(String),
    Dismiss,
}

/// Lists the user’s open pull requests in all repositories, those that need something first. It stays open when one is
/// shown in the browser, so that the user can go through them. Nothing is asked before this is opened.
pub struct RequestSearch {
    /// Missing until the first answer.
    found: Option<Result<OpenRequests, Problem>>,
    /// Why what is shown isn’t up to date.
    refresh_error: Option<String>,
    is_loading: bool,
    input: Entity<InputState>,
    /// Places in the list of what was found.
    matches: Vec<usize>,
    selected: usize,
    scroll: ScrollHandle,
    /// Stops the program that is asked.
    is_cancelled: Arc<AtomicBool>,
    _loading: Task<()>,
}

impl EventEmitter<RequestSearchEvent> for RequestSearch {}

impl RequestSearch {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search your pull requests"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.update_matches(cx);
                this.select(0, cx);
            }
            InputEvent::PressEnter { .. } => this.choose(this.selected, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.on_release(|this, _| this.is_cancelled.store(true, Ordering::Relaxed)).detach();
        let mut this = Self {
            found: None,
            refresh_error: None,
            is_loading: false,
            input,
            matches: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            is_cancelled: Arc::default(),
            _loading: Task::ready(()),
        };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.is_loading = true;
        cx.notify();
        let is_cancelled = self.is_cancelled.clone();
        let asking = cx.background_executor().spawn(async move { open_requests::look_up(&is_cancelled) });
        self._loading = cx.spawn(async move |this, cx| {
            let found = asking.await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| this.set(found, cx));
        });
    }

    /// What was selected stays so, because the user may be about to press Return.
    fn set(&mut self, found: Result<OpenRequests, Problem>, cx: &mut Context<Self>) {
        self.is_loading = false;
        self.refresh_error = None;
        let selected = self.request(self.selected).map(|request| request.url.clone());
        match (found, &self.found) {
            // What was found before is still worth more than an error.
            (Err(problem), Some(Ok(_))) => self.refresh_error = Some(format!("Not refreshed: {}", problem.title)),
            (found, _) => self.found = Some(found),
        }
        self.update_matches(cx);
        let is_selected = |index: &usize| self.request(*index).map(|request| &request.url) == selected.as_ref();
        let place = (0..self.matches.len()).find(is_selected);
        self.select(place.unwrap_or(0), cx);
    }

    fn requests(&self) -> &[OpenRequest] {
        match &self.found {
            Some(Ok(found)) => &found.requests,
            _ => &[],
        }
    }

    fn request(&self, index: usize) -> Option<&OpenRequest> {
        self.requests().get(*self.matches.get(index)?)
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_lowercase();
        let is_match = |request: &OpenRequest| {
            let OpenRequest { repository, number, status, author, .. } = request;
            let place = format!("{repository}#{number} {status} {}", author.as_deref().unwrap_or_default());
            quick_match::rank_text(&query, &request.title.to_lowercase(), &place.to_lowercase()).is_some()
        };
        // They stay in the order of what they need.
        let requests = self.requests().iter().enumerate();
        self.matches = requests.filter(|(_, request)| is_match(request)).map(|(index, _)| index).collect();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(url) = self.request(index).map(|request| request.url.clone()) {
            self.select(index, cx);
            cx.open_url(&url);
        }
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let request = self.request(index)?;
        let color = match request.need {
            Need::FailedChecks | Need::RequestedChanges | Need::Conflict => cx.theme().danger,
            Need::OwnReview | Need::Update | Need::Unblocking => theme::host_color(HostColor::Orange, cx),
            Need::Merge => theme::host_color(HostColor::Green, cx),
            Need::RunningChecks | Need::Queue | Need::Review | Need::Maintainer | Need::Unknown | Need::Draft => {
                cx.theme().muted_foreground
            }
        };
        let author = request.author.as_ref().map(|author| format!(" by {author}")).unwrap_or_default();
        let place = format!("{}#{}{author}", request.repository, request.number);
        let detail = ui::small(cx)
            .flex()
            .gap_2()
            .child(div().flex_none().text_color(color).child(request.status.clone()))
            .child(div().min_w_0().truncate().child(place));
        let checks = (request.need == Need::FailedChecks).then(|| {
            let url = request.checks_url();
            action("Checks", ("checks", index)).tooltip("Opens the checks in your browser").on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.open_url(&url);
            })
        });
        let row = palette::row(index, index == self.selected, cx)
            .h(px(48.0))
            .child(div().flex_1().min_w_0().child(div().truncate().child(request.title.clone())).child(detail))
            .children(checks)
            .child(ui::small(cx).flex_none().w(px(64.0)).text_right().child(ui::age(request.updated)))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)));
        Some(row.into_any_element())
    }

    /// What is shown if there are no rows.
    fn empty(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.found {
            None => palette::empty("Asking GitHub…", cx),
            Some(Err(problem)) => {
                let this = cx.weak_entity();
                let propose = move |command: &str, _: &mut Window, cx: &mut App| {
                    // Fails only if the list has closed.
                    let _ = this.update(cx, |_, cx| cx.emit(RequestSearchEvent::Propose(command.into())));
                };
                div().px_2().py_1p5().child(problem_notice(problem, propose, cx)).into_any_element()
            }
            // The notes below say why.
            Some(Ok(found)) if found.requests.is_empty() && !found.notes.is_empty() => {
                palette::empty("There is nothing to show", cx)
            }
            Some(Ok(found)) if found.requests.is_empty() => {
                palette::empty("You have no open pull requests, and nobody waits for your review", cx)
            }
            Some(Ok(_)) => palette::empty("Nothing matches", cx),
        }
    }

    /// What the list lacks, and the button that asks again.
    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let notes = match &self.found {
            Some(Ok(found)) => &*found.notes,
            _ => &[],
        };
        let notes = self.refresh_error.iter().chain(notes).map(|note| div().child(note.clone()));
        let refresh = action(if self.is_loading { "Refreshing…" } else { "Refresh" }, "refresh-requests")
            .disabled(self.is_loading)
            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));
        ui::small(cx)
            .flex_none()
            .pl_4()
            .pr_2()
            .py_1p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().children(notes))
            .child(refresh)
    }
}

impl Render for RequestSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<_> = (0..self.matches.len()).filter_map(|index| self.row(index, cx)).collect();
        if rows.is_empty() {
            rows.push(self.empty(cx));
        }
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(RequestSearchEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().saturating_sub(1)), cx);
            }))
            .child(
                palette::panel(
                    &self.input,
                    palette::list(&self.scroll, rows),
                    (!self.matches.is_empty()).then_some("↩ Open in the browser"),
                    cx,
                )
                .child(self.footer(cx)),
            )
    }
}

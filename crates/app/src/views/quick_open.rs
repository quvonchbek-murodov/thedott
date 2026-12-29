use std::sync::Arc;

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::{file_name, parent};
use thedott_core::models::{Bookmark, Snippet, SshHost};
use thedott_core::services::file_finder::find_files;
use thedott_core::services::{FileService, app_paths, project_commands, quick_match};

use super::palette::{self, SelectNext, SelectPrevious};
use crate::actions::*;
use crate::session::Session;
use crate::settings::Settings;
use crate::{theme, ui};

const SHOWN: usize = 50;
const RECENT_COMMANDS: usize = 5;

pub enum Choice {
    Terminal(Entity<Session>),
    Host(SshHost),
    /// With the line to go to, counted from 1.
    File(String, Option<usize>),
    /// A line in the file that is open already.
    Line(usize),
    Bookmark(Bookmark),
    /// Something the menus offer too.
    Command(Box<dyn Action>),
    /// Something the project in the folder can do, such as `make test`.
    ProjectCommand(String),
    Snippet(Snippet),
}

pub enum QuickOpenEvent {
    Choose(Box<Choice>),
    Dismiss,
}

/// Something that can be opened, and the lower-case text it is found by.
struct Candidate {
    choice: Choice,
    icon: IconName,
    name: String,
    detail: String,
    name_key: String,
    path_key: String,
}

impl Candidate {
    fn new(choice: Choice, icon: IconName, name: String, detail: String, path: &str) -> Self {
        Self { choice, icon, name_key: name.to_lowercase(), path_key: path.to_lowercase(), name, detail }
    }
}

/// Jumps to an open terminal, a known host or a file by typing part of its name.
pub struct QuickOpen {
    input: Entity<InputState>,
    /// Terminals, then bookmarks, hosts, commands used lately, recent folders, other commands and files.
    candidates: Vec<Candidate>,
    matches: Vec<usize>,
    selected: usize,
    is_searching: bool,
    scroll: ScrollHandle,
    _search: Option<Task<()>>,
    _commands: Option<Task<()>>,
}

/// What else people may call something that a command does.
fn other_words(name: &str) -> &'static str {
    match name {
        "Pull request and CI" => "pipeline checks github gitlab actions workflow merge request",
        "What agents did on servers" => "log audit history ssh commands lent shared",
        "Your pull requests" => "open prs github review requested merge checks failed list",
        "Review Terraform plan" => "tofu opentofu infrastructure apply",
        "Docker" => "podman containers images volumes compose",
        "Cluster" => "kubernetes kubectl pods k8s",
        "Overview" => {
            "docker containers processes ports services monitor disk memory server status tmux certificates cron timers"
        }
        "What agents get here" => {
            "instructions skills hooks permissions mcp servers claude.md agents.md gemini.md memory rules tools plugins allowed"
        }
        "Agent usage" => "tokens cost statistics limits plan",
        "Recap of this session" => "summary hand over another agent",
        "Search this conversation" => "find messages said chat transcript scrollback",
        "Copy last answer" => "agent reply response message markdown",
        "Saved commands and messages" => "snippets prompts templates aliases",
        "Resume session" => "continue conversation history",
        "Compare attempts" => "parallel agents",
        "What takes up space" => "disk full usage size du ncdu clean up node_modules target cache delete",
        "Worktrees" => "branches merged clean up delete agents",
        "Review changes" => "diff git",
        "Mark file as read" => "review changes viewed next",
        "Search commands" => "history",
        "What has changed here" => {
            "recent changes server incident updates packages upgraded logins config restarted drift"
        }
        "Check an address" => "curl http url dns tls ssl certificate latency ping website down reachable redirect",
        "Timeline" => "incident report postmortem log when commands ran history audit",
        "Pick from the screen" => "copy hint select keyboard url path hash quick",
        "Filter output" => "read output log errors search",
        "Find in folder" => "search files grep",
        "New agent task" => "claude codex gemini worktree start",
        "Run on several hosts" => "servers ssh parallel",
        "Settings" => "preferences theme font",
        "New terminal" => "tab shell",
        "Split terminal" => "pane side by side",
        "Next messages for the agent" => "queue prompts later after",
        "Check after each turn" => "tests lint verify command",
        "Go to waiting terminal" => "question blocked permission next agent",
        "Copy commands as runbook" => "document steps markdown",
        "Toggle files" => "explorer tree sftp",
        "Bigger text" | "Smaller text" => "zoom font size",
        "Clear terminal" => "empty reset screen",
        _ => "",
    }
}

fn commands() -> Vec<(&'static str, Box<dyn Action>)> {
    vec![
        ("New terminal", Box::new(NewTerminal)),
        ("New window", Box::new(NewWindow)),
        ("Split terminal", Box::new(SplitTerminal)),
        ("Separate terminals", Box::new(SeparateTerminals)),
        ("Go to terminal on this Mac", Box::new(GoToLocalShell)),
        ("New agent task", Box::new(NewAgentTask)),
        ("Compare attempts", Box::new(CompareAttempts)),
        ("Worktrees", Box::new(ShowWorktrees)),
        ("What takes up space", Box::new(ShowUsedSpace)),
        ("Resume session", Box::new(ResumeSession)),
        ("Recap of this session", Box::new(ShowRecap)),
        ("Search this conversation", Box::new(SearchConversation)),
        ("Agent usage", Box::new(ShowUsage)),
        ("What agents get here", Box::new(ShowAgentSetup)),
        ("Go to waiting terminal", Box::new(GoToWaiting)),
        ("Review changes", Box::new(ReviewChanges)),
        ("Mark file as read", Box::new(MarkAsRead)),
        ("Check after each turn", Box::new(ShowCheck)),
        ("Pull request and CI", Box::new(ShowPipeline)),
        ("Your pull requests", Box::new(ShowOpenRequests)),
        ("What agents did on servers", Box::new(ShowLentLog)),
        ("Review Terraform plan", Box::new(ReviewPlan)),
        ("Send to agent", Box::new(SendToAgent)),
        ("Next messages for the agent", Box::new(QueueMessage)),
        ("Overview", Box::new(ToggleOverview)),
        ("Docker", Box::new(ShowDocker)),
        ("Cluster", Box::new(ShowCluster)),
        ("Run on several hosts", Box::new(RunOnHosts)),
        ("Check an address", Box::new(CheckAddress)),
        ("What has changed here", Box::new(ShowRecentChanges)),
        ("Search commands", Box::new(SearchCommands)),
        ("Timeline", Box::new(ShowTimeline)),
        ("Saved commands and messages", Box::new(ShowSnippets)),
        ("Find in folder", Box::new(SearchFiles)),
        ("Bookmark this folder", Box::new(ToggleBookmark)),
        ("Copy last output", Box::new(CopyLastOutput)),
        ("Latest output", Box::new(GoToLatestOutput)),
        ("Pick from the screen", Box::new(PickFromScreen)),
        ("Copy last answer", Box::new(CopyLastAnswer)),
        ("Filter output", Box::new(FilterOutput)),
        ("Copy commands as runbook", Box::new(CopyRunbook)),
        ("Clear terminal", Box::new(ClearTerminal)),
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
        ("Keyboard shortcuts", Box::new(ShowShortcuts)),
    ]
}

fn is_only_searched(choice: &Choice) -> bool {
    matches!(choice, Choice::File(..) | Choice::ProjectCommand(_) | Choice::Snippet(_))
}

/// Splits `main.rs:42`, as compilers and agents write it, into the name and the line. A column after that is left out.
fn split_line(query: &str) -> (&str, Option<usize>) {
    match query.split_once(':') {
        Some((name, place)) if place.chars().all(|character| character.is_ascii_digit() || character == ':') => {
            (name, place.split(':').next().and_then(|line| line.parse().ok()))
        }
        _ => (query, None),
    }
}

impl EventEmitter<QuickOpenEvent> for QuickOpen {}

impl QuickOpen {
    pub fn new(
        terminals: Vec<Entity<Session>>,
        hosts: Vec<SshHost>,
        bookmarks: Vec<Bookmark>,
        recent: Vec<Bookmark>,
        folder: Option<(Arc<dyn FileService>, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Go to a file, folder, terminal or host, or run a command")
        });
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.selected = 0;
                this.update_matches(cx);
            }
            InputEvent::PressEnter { .. } => this.choose(this.selected, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));

        let terminals = terminals.into_iter().map(|session| {
            let current = session.read(cx);
            let icon = if current.is_on_this_mac() { IconName::Laptop } else { IconName::Server };
            let (name, detail) = (current.label(cx), current.subtitle());
            let path = format!("{name} {detail}");
            Candidate::new(Choice::Terminal(session), icon, name, detail, &path)
        });
        let hosts = hosts.into_iter().map(|host| {
            let name = host.display_name().to_string();
            let path = format!("{name} {}", host.summary());
            Candidate::new(Choice::Host(host), IconName::Plug, name, "Connect".into(), &path)
        });
        let folder_candidate = |bookmark: Bookmark, icon: IconName| {
            let place = bookmark.host.as_ref().map(|host| host.display_name().to_string());
            let detail = match &place {
                Some(place) => format!("{place}  {}", bookmark.path),
                None => app_paths::abbreviate_home(&bookmark.path),
            };
            let name = file_name(&bookmark.path).to_string();
            Candidate::new(Choice::Bookmark(bookmark), icon, name, detail.clone(), &detail)
        };
        let bookmarks = bookmarks.into_iter().map(|bookmark| folder_candidate(bookmark, IconName::Bookmark));
        let recent = recent.into_iter().map(|folder| folder_candidate(folder, IconName::FolderClock));
        let last_used = &Settings::get(cx).recent_commands;
        let age = |name: &str| last_used.iter().position(|used| used == name).unwrap_or(RECENT_COMMANDS);
        let mut commands = commands();
        commands.sort_by_key(|(name, _)| age(name));
        let other = commands.split_off(commands.iter().filter(|(name, _)| age(name) < RECENT_COMMANDS).count());
        let command_candidate = |(name, action): (&'static str, Box<dyn Action>)| {
            let detail = ui::shortcut(&*action, window).unwrap_or_default();
            let words = format!("{name} {}", other_words(name));
            Candidate::new(Choice::Command(action), IconName::Command, name.into(), detail, &words)
        };
        let (used, other) = (commands.into_iter().map(command_candidate), other.into_iter().map(command_candidate));
        let mut this = Self {
            input,
            candidates: terminals.chain(bookmarks).chain(hosts).chain(used).chain(recent).chain(other).collect(),
            matches: Vec::new(),
            selected: 0,
            is_searching: false,
            scroll: ScrollHandle::new(),
            _search: None,
            _commands: None,
        };
        if let Some((files, root)) = folder {
            this.search(files, root, cx);
        }
        this.update_matches(cx);
        this
    }

    /// Lets the user go to a line of the file that is open.
    pub fn add_open_file(&mut self, name: &str) {
        let detail = format!("In {name}");
        self.candidates.push(Candidate::new(Choice::Line(1), IconName::File, "Go to line".into(), detail, ""));
    }

    /// Adds the commands and messages the user has kept.
    pub fn add_snippets(&mut self, snippets: &[Snippet], cx: &mut Context<Self>) {
        self.candidates.extend(snippets.iter().map(|snippet| {
            let icon = if snippet.is_message { IconName::Bot } else { IconName::SquareTerminal };
            let (name, detail) = (snippet.name.clone(), snippet.text.replace('\n', " "));
            Candidate::new(Choice::Snippet(snippet.clone()), icon, name.clone(), detail, &name)
        }));
        self.update_matches(cx);
    }

    /// Adds what the project in this folder can do.
    pub fn find_project_commands(&mut self, files: Arc<dyn FileService>, folder: String, cx: &mut Context<Self>) {
        let finding = cx.background_executor().spawn(async move { project_commands::find(&*files, &folder) });
        self._commands = Some(cx.spawn(async move |this, cx| {
            let found = finding.await;
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.candidates.extend(found.into_iter().map(|found| {
                    let name = found.command.clone();
                    Candidate::new(
                        Choice::ProjectCommand(found.command),
                        IconName::Play,
                        name.clone(),
                        found.detail,
                        &name,
                    )
                }));
                this.update_matches(cx);
            });
        }));
    }

    /// Adds the folder's files as they are found. The search ends when this view goes away.
    fn search(&mut self, files: Arc<dyn FileService>, root: String, cx: &mut Context<Self>) {
        let (sender, batches) = unbounded();
        let folder = root.clone();
        let searching = cx.background_executor().spawn(async move {
            find_files(&*files, folder, |paths| sender.unbounded_send(paths).is_ok());
        });
        searching.detach();
        self.is_searching = true;
        self._search = Some(cx.spawn(async move |this, cx| {
            let prefix = format!("{}/", root.trim_end_matches('/'));
            let mut batches = batches.ready_chunks(256);
            while let Some(paths) = batches.next().await {
                let added = this.update(cx, |this, cx| {
                    this.candidates.extend(paths.into_iter().flatten().map(|path| {
                        let relative = path.strip_prefix(&prefix).unwrap_or(&path).to_string();
                        let name = file_name(&path).to_string();
                        let detail = if relative.contains('/') { parent(&relative).to_string() } else { String::new() };
                        Candidate::new(Choice::File(path, None), IconName::File, name, detail, &relative)
                    }));
                    this.update_matches(cx);
                });
                if added.is_err() {
                    return;
                }
            }
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.is_searching = false;
                cx.notify();
            });
        }));
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_lowercase();
        let whole = query.trim();
        let (query, line) = split_line(whole);
        let chosen = self.matches.get(self.selected).copied();
        let mut ranked: Vec<_> = self
            .candidates
            .iter()
            .enumerate()
            // These are only worth listing once there is something to look for.
            .filter(|(_, candidate)| match (&candidate.choice, line) {
                (Choice::Line(_), line) => line.is_some() && query.is_empty(),
                (Choice::File(..), Some(_)) => !query.is_empty(),
                // Hosts have ports, which look the same.
                (_, Some(_)) => !query.is_empty(),
                (choice, None) => !query.is_empty() || !is_only_searched(choice),
            })
            .filter_map(|(index, candidate)| {
                let (name, path) = (&candidate.name_key, &candidate.path_key);
                let query = if matches!(candidate.choice, Choice::File(..) | Choice::Line(_)) { query } else { whole };
                let rank = match candidate.choice {
                    // The path is a list of words here.
                    Choice::Command(_) | Choice::ProjectCommand(_) | Choice::Snippet(_) => {
                        quick_match::rank_text(query, name, path).or_else(|| quick_match::rank(query, name, ""))?
                    }
                    _ => quick_match::rank(query, name, path)?,
                };
                let is_file = matches!(candidate.choice, Choice::File(..));
                Some((rank, is_file, if is_file { candidate.path_key.len() } else { 0 }, index))
            })
            .collect();
        ranked.sort_unstable();
        self.matches = ranked.into_iter().take(SHOWN).map(|(.., index)| index).collect();
        // Files that arrive later must not move the choice to something else.
        if self.selected > 0 {
            self.selected = self.matches.iter().position(|index| Some(*index) == chosen).unwrap_or(0);
        }
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(index) = self.matches.get(index) {
            let (_, line) = split_line(self.input.read(cx).value().trim());
            let candidate = &self.candidates[*index];
            if let Choice::Command(_) = &candidate.choice {
                let name = candidate.name.clone();
                Settings::update(cx, |settings| {
                    settings.recent_commands.retain(|used| *used != name);
                    settings.recent_commands.insert(0, name);
                    settings.recent_commands.truncate(RECENT_COMMANDS);
                });
            }
            let choice = match &self.candidates[*index].choice {
                Choice::Terminal(session) => Choice::Terminal(session.clone()),
                Choice::Host(host) => Choice::Host(host.clone()),
                Choice::File(path, _) => Choice::File(path.clone(), line),
                Choice::Line(first) => Choice::Line(line.unwrap_or(*first)),
                Choice::Bookmark(bookmark) => Choice::Bookmark(bookmark.clone()),
                Choice::Command(action) => Choice::Command(action.boxed_clone()),
                Choice::ProjectCommand(command) => Choice::ProjectCommand(command.clone()),
                Choice::Snippet(snippet) => Choice::Snippet(snippet.clone()),
            };
            cx.emit(QuickOpenEvent::Choose(Box::new(choice)));
        }
    }

    fn row(&self, index: usize, candidate: &Candidate, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        palette::row(index, index == self.selected, cx)
            .child(Icon::new(candidate.icon).size_4().flex_none().text_color(muted))
            .child(div().flex_none().max_w(px(320.0)).truncate().child(candidate.name.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(muted)
                    .child(candidate.detail.clone()),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
    }
}

impl Render for QuickOpen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<_> = self
            .matches
            .iter()
            .enumerate()
            .map(|(index, candidate)| self.row(index, &self.candidates[*candidate], cx).into_any_element())
            .collect();
        if rows.is_empty() {
            rows.push(palette::empty(if self.is_searching { "Searching…" } else { "Nothing matches" }, cx));
        }
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(QuickOpenEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().saturating_sub(1)), cx);
            }))
            .child(palette::panel(
                &self.input,
                palette::list(&self.scroll, rows),
                (!self.matches.is_empty()).then_some("↩ Open"),
                cx,
            ))
    }
}

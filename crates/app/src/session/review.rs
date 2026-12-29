mod reading;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::services::code_changes::{Base, ChangeKind, ChangedFile, ChangedLine, Changes, Discarded, LineKind};
use thedott_core::services::commit_history::Commit;
use thedott_core::services::read_marks::ReadState;
use thedott_core::services::{FileError, ReadMarks, Repository, secrets};

use reading::Reading;

/// Longer changes start folded, because they are rarely written by hand.
const LONG: usize = 600;
/// Looking at all other worktrees takes longer than reading the changes, which happens often while agents work.
const ELSEWHERE_PAUSE: Duration = Duration::from_secs(10);
/// So many commits are shown at first, and added each time the user asks for more.
const COMMITS: usize = 100;
/// The files that a reviewer is told about.
const MOST_REVIEWED: usize = 30;
/// More names than this are only counted.
const MOST_NAMES: usize = 3;
/// Written by tools, and long.
const GENERATED: [&str; 9] = [
    "Cargo.lock",
    "composer.lock",
    "Gemfile.lock",
    "go.sum",
    "package-lock.json",
    "pnpm-lock.yaml",
    "poetry.lock",
    "uv.lock",
    "yarn.lock",
];

/// A line of a changed file, also after other lines have changed around it.
#[derive(Clone, PartialEq, Eq)]
pub struct Place {
    path: String,
    old_number: Option<usize>,
    new_number: Option<usize>,
}

impl Place {
    fn new(file: &ChangedFile, line: &ChangedLine) -> Self {
        Self { path: file.path.clone(), old_number: line.old_number, new_number: line.new_number }
    }
}

pub struct Comment {
    place: Place,
    /// The line it is about.
    code: String,
    pub text: String,
}

impl Comment {
    pub fn location(&self) -> String {
        match (self.place.new_number, self.place.old_number) {
            (Some(number), _) => format!("{}:{number}", self.place.path),
            (None, Some(number)) => format!("{}:{number} (removed line)", self.place.path),
            (None, None) => self.place.path.clone(),
        }
    }
}

/// What the list shows, from top to bottom. The numbers are places in `changes`, `lines` and `comments`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Row {
    File(usize),
    /// Says why there are no lines, or no more.
    NoLines(usize),
    Line(usize, usize),
    Comment(usize),
    Draft,
    /// Says how many files aren’t in the list.
    MoreFiles(usize),
    /// Says which files are left out for their size.
    TooLarge,
}

/// What must not be lost when the changes are closed: remarks that haven’t been sent, and what can be brought back.
pub struct Kept {
    /// The server of the repository, or `None` for this Mac.
    server: Option<String>,
    /// The folder of the repository.
    directory: String,
    comments: Vec<Comment>,
    /// The place of the comment that was being written, the line there, and the text.
    draft: Option<(Place, String, String)>,
    /// Discarded changes with what the user is told about them, the latest last. They are gone with the repository’s
    /// copies.
    pub discarded: Vec<(Discarded, String)>,
    /// What was written about a commit.
    message: String,
}

impl Kept {
    pub fn is_of(&self, repository: &Repository) -> bool {
        self.server == repository.server() && self.directory == repository.directory()
    }

    pub fn is_empty(&self) -> bool {
        self.comments.is_empty() && self.draft.is_none() && self.discarded.is_empty() && self.message.is_empty()
    }
}

/// A time at which the agent started to work.
#[derive(Clone)]
pub struct Turn {
    /// The name of the state that the files were in.
    pub state: String,
    pub began: SystemTime,
    /// What the agent called it. Empty if it didn’t, and as long as it is the last one.
    pub task: String,
}

/// The commits of the branch, while the user looks at them.
pub struct History {
    /// `None` until they have been read.
    pub commits: Option<Vec<Commit>>,
    count: usize,
    /// The one whose changes are shown.
    pub open: Option<Commit>,
    pub scroll: UniformListScrollHandle,
}

impl History {
    /// Whether there may be older ones.
    pub fn has_more(&self) -> bool {
        self.commits.as_ref().is_some_and(|commits| commits.len() == self.count)
    }
}

/// The changes in the files around a terminal, and what the user has to say about them.
pub struct Review {
    repository: Arc<Repository>,
    /// How the files were when the agent last started to work.
    turn: Option<String>,
    turns: Vec<Turn>,
    base: Base,
    history: Option<History>,
    changes: Option<Changes>,
    problem: Option<String>,
    loading: Option<Task<()>>,
    /// Files that other worktrees have changed too, with the names of these.
    elsewhere: HashMap<String, Vec<String>>,
    /// Whether something may have changed since the files are being read.
    is_outdated: bool,
    looking_elsewhere: Option<Task<()>>,
    looked_elsewhere: Option<Instant>,
    /// Files are being discarded or brought back.
    changing: Option<Task<()>>,
    rows: Vec<Row>,
    pub list: ListState,
    pub file_scroll: UniformListScrollHandle,
    marks: Entity<ReadMarks>,
    reading: Reading,
    folded: HashSet<String>,
    /// Files that were in the list before, so that opening a folded one lasts.
    known: HashSet<String>,
    comments: Vec<Comment>,
    draft: Option<(Place, String)>,
    pub input: Entity<InputState>,
    discarded: Vec<(Discarded, String)>,
    /// What to say about the changes in the commit.
    pub message: Entity<InputState>,
    is_describing: bool,
    /// The files that have been in the list since the user began to describe the commit. `None` before there is one.
    described: Option<HashSet<String>>,
    /// Files that the user doesn’t want in the commit.
    left_out: HashSet<String>,
    outcome: Option<Outcome>,
}

/// How the last commit or change went.
pub enum Outcome {
    Committed(String),
    Failed(String),
    /// Why files couldn't be discarded or put back.
    NotChanged(String),
    /// Why it can’t be shown what is new in a file.
    NotCompared(String),
}

/// The user has finished the message of a commit.
pub struct CommitRequested;

impl EventEmitter<CommitRequested> for Review {}

impl Review {
    pub fn new(
        repository: Arc<Repository>,
        turn: Option<String>,
        turns: Vec<Turn>,
        kept: Option<Kept>,
        marks: Entity<ReadMarks>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("What should be different here?"));
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add_comment(window, cx);
            }
        })
        .detach();
        let message = cx.new(|cx| InputState::new(window, cx).placeholder("What do these changes do?"));
        cx.subscribe_in(&message, window, |_, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                cx.emit(CommitRequested);
            }
        })
        .detach();
        // Another window may show the same files.
        cx.observe(&marks, |this, _, cx| {
            this.update_read(cx);
            cx.notify();
        })
        .detach();
        let list = ListState::new(0, ListAlignment::Top, px(600.0));
        let this = cx.weak_entity();
        list.set_scroll_handler(move |event, _, cx| {
            let rows = event.visible_range.clone();
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| this.scrolled_to(rows, cx));
        });
        let base = if turn.is_some() { Base::Snapshot(turn.clone().unwrap_or_default()) } else { Base::LastCommit };
        let mut this = Self {
            repository,
            turn,
            turns,
            base,
            history: None,
            changes: None,
            problem: None,
            loading: None,
            elsewhere: HashMap::new(),
            is_outdated: false,
            looking_elsewhere: None,
            looked_elsewhere: None,
            changing: None,
            rows: Vec::new(),
            list,
            file_scroll: UniformListScrollHandle::new(),
            marks,
            reading: Reading::default(),
            folded: HashSet::new(),
            known: HashSet::new(),
            comments: Vec::new(),
            draft: None,
            input,
            discarded: Vec::new(),
            message,
            is_describing: false,
            described: None,
            left_out: HashSet::new(),
            outcome: None,
        };
        if let Some(kept) = kept {
            this.comments = kept.comments;
            this.discarded = kept.discarded;
            this.message.update(cx, |input, cx| input.set_value(kept.message, window, cx));
            this.draft = kept.draft.map(|(place, code, text)| {
                this.input.update(cx, |input, cx| input.set_value(text, window, cx));
                (place, code)
            });
        }
        this.refresh(cx);
        this
    }

    /// Hands over what must not be lost, for when the changes are shown again.
    pub fn take_kept(&mut self, cx: &App) -> Kept {
        let text = self.input.read(cx).value().to_string();
        let draft = self.draft.take().filter(|_| !text.is_empty());
        Kept {
            server: self.repository.server(),
            directory: self.repository.directory().into(),
            comments: std::mem::take(&mut self.comments),
            draft: draft.map(|(place, code)| (place, code, text)),
            discarded: std::mem::take(&mut self.discarded),
            message: self.message.read(cx).value().trim().to_string(),
        }
    }

    pub fn base(&self) -> &Base {
        &self.base
    }

    /// Asks another agent to look at the changes that are shown.
    pub fn second_opinion(&self) -> String {
        let what = match &self.base {
            Base::LastCommit => {
                "Review the changes in this repository that aren’t committed yet, with `git status` and `git diff HEAD`."
                    .to_string()
            }
            Base::Branch => "Review what this branch changes since it left the main branch, and what isn’t committed yet."
                .to_string(),
            Base::Commit(name) => format!("Review what the commit {name} changed, with `git show {name}`."),
            // The state before the turn is only kept by this app, so git can’t show the difference to an agent.
            Base::Snapshot(_) => {
                let names: Vec<_> = self.files().iter().take(MOST_REVIEWED).map(|file| file.path.as_str()).collect();
                let more = if self.files().len() > MOST_REVIEWED { " and others" } else { "" };
                format!(
                    "Review the latest changes in this repository, with `git status` and `git diff HEAD`. They are in {}{more}.",
                    names.join(", ")
                )
            }
        };
        format!(
            "{what} Read new files too. Don’t change anything. Look for mistakes, cases that were forgotten, and risks \
             for security. List what you find with file and line, the most important first, or say that there is nothing."
        )
    }

    pub fn turn(&self) -> Option<&String> {
        self.turn.as_ref()
    }

    /// The turns before the last one, the latest first.
    pub fn earlier_turns(&self) -> impl Iterator<Item = &Turn> {
        self.turns.iter().rev().filter(|turn| Some(&turn.state) != self.turn.as_ref())
    }

    pub fn changes(&self) -> Option<&Changes> {
        self.changes.as_ref()
    }

    pub fn files(&self) -> &[ChangedFile] {
        self.changes.as_ref().map_or(&[], |changes| &changes.files)
    }

    /// How many files have changed besides those in the list.
    pub fn more_files(&self) -> usize {
        self.changes.as_ref().map_or(0, |changes| changes.more)
    }

    /// The new files that a commit would leave out, or the first of them.
    pub fn too_large(&self) -> &[String] {
        let changes = self.changes.as_ref().filter(|_| self.base == Base::LastCommit);
        changes.map_or(&[], |changes| &changes.too_large)
    }

    pub fn problem(&self) -> Option<&String> {
        self.problem.as_ref()
    }

    pub fn is_loading(&self) -> bool {
        self.loading.is_some() || self.changing.is_some()
    }

    /// Whether files are being discarded or brought back.
    pub fn is_changing(&self) -> bool {
        self.changing.is_some()
    }

    pub fn row(&self, index: usize) -> Option<Row> {
        self.rows.get(index).copied()
    }

    pub fn comments(&self) -> &[Comment] {
        &self.comments
    }

    /// What the user is told about the changes that were discarded last.
    pub fn discarded(&self) -> Option<&str> {
        self.discarded.last().map(|(_, label)| label.as_str())
    }

    pub fn is_folded(&self, path: &str) -> bool {
        self.folded.contains(path)
    }

    /// What to know about a file before reading it.
    pub fn notice(&self, file: &ChangedFile) -> Option<String> {
        // An old commit can’t collide with what others do now.
        let elsewhere = if self.history.is_none() { self.changed_elsewhere(file) } else { None };
        let parts: Vec<_> = file.hints.iter().cloned().chain(elsewhere).collect();
        (!parts.is_empty()).then(|| parts.join(". "))
    }

    /// Says which other worktrees have changed a file too, since these changes may not fit together later.
    fn changed_elsewhere(&self, file: &ChangedFile) -> Option<String> {
        let mut names: Vec<&str> = Vec::new();
        for name in
            std::iter::once(&file.path).chain(&file.old_path).filter_map(|path| self.elsewhere.get(path)).flatten()
        {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        let shown = names.len().min(MOST_NAMES);
        let names = match (&names[..shown], names.len() - shown) {
            ([], _) => return None,
            ([name], _) => name.to_string(),
            ([first @ .., last], 0) => format!("{} and {last}", first.join(", ")),
            (first, more) => format!("{} and {more} more", first.join(", ")),
        };
        Some(format!("Also changed in {names}"))
    }

    /// The absolute path of a changed file.
    pub fn full_path(&self, path: &str) -> String {
        format!("{}/{path}", self.changes.as_ref().map_or("", |changes| changes.root.trim_end_matches('/')))
    }

    pub fn set_base(&mut self, base: Base, cx: &mut Context<Self>) {
        self.history = None;
        self.compare_with(base, cx);
    }

    pub fn history(&self) -> Option<&History> {
        self.history.as_ref()
    }

    /// Lists the commits, also to go back to the list from one of them.
    pub fn show_history(&mut self, cx: &mut Context<Self>) {
        let history = self.history.get_or_insert_with(|| History {
            commits: None,
            count: COMMITS,
            open: None,
            scroll: UniformListScrollHandle::new(),
        });
        history.open = None;
        self.compare_with(Base::LastCommit, cx);
    }

    pub fn show_more_commits(&mut self, cx: &mut Context<Self>) {
        if let Some(history) = &mut self.history {
            history.count += COMMITS;
            self.refresh(cx);
        }
    }

    pub fn open_commit(&mut self, commit: Commit, cx: &mut Context<Self>) {
        if let Some(history) = &mut self.history {
            let name = commit.name.clone();
            history.open = Some(commit);
            self.compare_with(Base::Commit(name), cx);
        }
    }

    fn compare_with(&mut self, base: Base, cx: &mut Context<Self>) {
        self.base = base;
        self.loading = None;
        self.is_describing = false;
        self.changes = None;
        self.problem = None;
        self.update_read(cx);
        self.update_rows();
        self.refresh(cx);
    }

    /// The agent has started to work again.
    pub fn set_turns(&mut self, turns: Vec<Turn>, cx: &mut Context<Self>) {
        let turn = turns.last().map(|turn| turn.state.clone());
        // An earlier turn that the user has chosen stays, unless it is no longer kept.
        let is_kept = |state: &String| turns.iter().any(|turn| turn.state == *state);
        if let (Base::Snapshot(state), Some(turn)) = (&self.base, &turn)
            && (Some(state) == self.turn.as_ref() || !is_kept(state))
        {
            self.base = Base::Snapshot(turn.clone());
            self.loading = None;
        }
        (self.turn, self.turns) = (turn, turns);
        self.refresh(cx);
    }

    /// Reads the files again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        // That ends with reading them.
        if self.changing.is_some() {
            return;
        }
        // What has begun can’t be stopped, so another one at the same time would only make both slower.
        self.is_outdated = self.loading.is_some();
        if self.is_outdated {
            return;
        }
        self.looking_elsewhere = None;
        if let Some(history) = &self.history {
            if history.open.is_none() {
                return self.read_history(history.count, cx);
            }
            // A commit stays as it is.
            if self.changes.is_some() {
                return;
            }
        }
        let (repository, base) = (self.repository.clone(), self.base.clone());
        self.loading = Some(cx.spawn(async move |this, cx| {
            let loaded = cx.background_executor().spawn(async move { repository.changes(&base) }).await;
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                match loaded {
                    Ok(changes) => {
                        this.problem = None;
                        this.leave_out_new(&changes);
                        let is_same = this.changes.as_ref().is_some_and(|current| {
                            current.more == changes.more
                                && current.files == changes.files
                                && current.too_large == changes.too_large
                        });
                        let is_first = this.changes.is_none();
                        this.changes = Some(changes);
                        if !is_same {
                            this.update_read(cx);
                            this.fold_files(is_first);
                            this.update_rows();
                            this.find_current(is_first, cx);
                        }
                        if this.history.is_none() {
                            this.look_elsewhere(cx);
                        }
                    }
                    Err(error) => {
                        this.problem = Some(error.to_string());
                        this.changes = None;
                        this.update_read(cx);
                        this.update_rows();
                    }
                }
                if this.is_outdated {
                    this.refresh(cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn read_history(&mut self, count: usize, cx: &mut Context<Self>) {
        let repository = self.repository.clone();
        self.loading = Some(cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move { repository.history(count) }).await;
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                match (read, &mut this.history) {
                    (Ok(commits), Some(history)) => {
                        this.problem = None;
                        history.commits = Some(commits);
                    }
                    (Err(error), _) => this.problem = Some(error.to_string()),
                    (Ok(_), None) => {}
                }
                if this.is_outdated {
                    this.refresh(cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Finds out which files other worktrees have changed too. The marks from before stay until then.
    fn look_elsewhere(&mut self, cx: &mut Context<Self>) {
        if self.files().is_empty() {
            return;
        }
        let pause = self.looked_elsewhere.map_or(Duration::ZERO, |at| ELSEWHERE_PAUSE.saturating_sub(at.elapsed()));
        let repository = self.repository.clone();
        self.looking_elsewhere = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(pause).await;
            if this.update(cx, |this, _| this.looked_elsewhere = Some(Instant::now())).is_err() {
                return;
            }
            let found = cx.background_executor().spawn(async move { repository.changed_elsewhere() }).await;
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.looking_elsewhere = None;
                if let Some(found) = found.filter(|found| *found != this.elsewhere) {
                    this.elsewhere = found;
                    cx.notify();
                }
            });
        }));
    }

    /// Folds long files that are new in the list, and those that were read if the list `is_first` shown.
    fn fold_files(&mut self, is_first: bool) {
        for (index, file) in self.changes.iter().flat_map(|changes| &changes.files).enumerate() {
            let is_new = self.known.insert(file.path.clone());
            let is_long = file.lines.len() > LONG || GENERATED.contains(&file_name(&file.path));
            if is_new && is_long || is_first && *self.read_state(index) == ReadState::Read {
                self.folded.insert(file.path.clone());
            }
        }
    }

    /// Lists everything again, and keeps the place that was scrolled to.
    fn update_rows(&mut self) {
        let mut rows = Vec::new();
        let mut is_placed = vec![false; self.comments.len()];
        let mut is_draft_placed = false;
        for (file_index, file) in self.changes.iter().flat_map(|changes| &changes.files).enumerate() {
            rows.push(Row::File(file_index));
            let file = self.shown(file_index).unwrap_or(file);
            if self.folded.contains(&file.path) {
                continue;
            }
            let has_remarks = self.comments.iter().any(|comment| comment.place.path == file.path)
                || self.draft.as_ref().is_some_and(|(place, _)| place.path == file.path);
            for (line_index, line) in file.lines.iter().enumerate() {
                // Nothing is left out above the first line of a file.
                let is_top = |next: &ChangedLine| next.old_number.or(next.new_number) == Some(1);
                if line_index == 0 && line.kind == LineKind::Section && file.lines.get(1).is_some_and(is_top) {
                    continue;
                }
                rows.push(Row::Line(file_index, line_index));
                if !has_remarks || line.kind == LineKind::Section {
                    continue;
                }
                let place = Place::new(file, line);
                for (index, comment) in self.comments.iter().enumerate() {
                    if comment.place == place && !is_placed[index] {
                        is_placed[index] = true;
                        rows.push(Row::Comment(index));
                    }
                }
                if self.draft.as_ref().is_some_and(|(drafted, _)| *drafted == place) {
                    is_draft_placed = true;
                    rows.push(Row::Draft);
                }
            }
            if file.lines.is_empty() || file.is_cut {
                rows.push(Row::NoLines(file_index));
            }
        }
        if self.more_files() > 0 {
            rows.push(Row::MoreFiles(self.more_files()));
        }
        if !self.too_large().is_empty() {
            rows.insert(0, Row::TooLarge);
        }
        // The lines of these are gone or folded, but the comments may still matter.
        let lost = (0..self.comments.len()).filter(|index| !is_placed[*index]).map(Row::Comment);
        let lost: Vec<_> = lost.chain((self.draft.is_some() && !is_draft_placed).then_some(Row::Draft)).collect();
        rows.splice(0..0, lost);
        if rows == self.rows {
            return self.list.remeasure();
        }
        let top = self.list.logical_scroll_top();
        self.list.reset(rows.len());
        self.rows = rows;
        if top.item_ix < self.rows.len() {
            self.list.scroll_to(top);
        }
    }

    pub fn toggle_folded(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.folded.remove(path) {
            self.folded.insert(path.into());
        }
        self.update_rows();
        cx.notify();
    }

    // Comments

    pub fn start_comment(&mut self, file: usize, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.shown(file) else { return };
        let Some(line) = file.lines.get(line).filter(|line| line.old_number.or(line.new_number).is_some()) else {
            return;
        };
        let draft = (Place::new(file, line), line.text.trim().to_string());
        // What was typed for another line moves here, so that it isn’t lost.
        self.draft = Some(draft);
        self.update_rows();
        self.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn cancel_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = None;
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.update_rows();
        cx.notify();
    }

    pub fn add_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if let Some((place, code)) = self.draft.clone().filter(|_| !text.is_empty()) {
            self.comments.push(Comment { place, code, text });
            self.cancel_comment(window, cx);
        }
    }

    pub fn remove_comment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.comments.len() {
            self.comments.remove(index);
            self.update_rows();
            cx.notify();
        }
    }

    pub fn clear_comments(&mut self, cx: &mut Context<Self>) {
        self.comments.clear();
        self.update_rows();
        cx.notify();
    }

    /// All comments as one message for the agent.
    pub fn message(&self) -> String {
        let comments = self.comments.iter().map(|comment| {
            let code: String = comment.code.chars().take(200).collect();
            format!("{}\n> {code}\n{}", comment.location(), comment.text)
        });
        format!("Please address these review comments:\n\n{}", comments.collect::<Vec<_>>().join("\n\n"))
    }

    // Committing

    pub fn is_describing(&self) -> bool {
        self.is_describing
    }

    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    /// Asks for the message of the commit, and suggests one.
    pub fn start_commit(&mut self, suggestion: &str, window: &mut Window, cx: &mut Context<Self>) {
        // The list has to show all that the commit will hold, also from before the last turn.
        if self.base != Base::LastCommit {
            self.set_base(Base::LastCommit, cx);
        }
        self.is_describing = true;
        let paths = |changes: &Changes| changes.files.iter().map(|file| file.path.clone()).collect();
        self.described = self.changes.as_ref().map(paths);
        self.left_out.clear();
        self.outcome = None;
        self.message.update(cx, |input, cx| {
            if input.value().trim().is_empty() {
                input.set_value(suggestion.to_string(), window, cx);
                // Typing replaces it.
                input.select_all(window, cx);
            }
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub fn cancel_commit(&mut self, cx: &mut Context<Self>) {
        self.is_describing = false;
        cx.notify();
    }

    /// A file that comes up while the user describes the commit may go unnoticed.
    fn leave_out_new(&mut self, changes: &Changes) {
        if !self.is_describing {
            return;
        }
        let described = self.described.get_or_insert_with(|| changes.files.iter().map(|it| it.path.clone()).collect());
        let is_shown = |path: &String| described.contains(path);
        let new =
            changes.files.iter().filter(|file| !is_shown(&file.path) && !file.old_path.as_ref().is_some_and(is_shown));
        self.left_out.extend(new.map(|file| file.path.clone()));
        described.extend(changes.files.iter().map(|file| file.path.clone()));
    }

    pub fn is_chosen(&self, file: &ChangedFile) -> bool {
        // It may have got a new name since it was left out.
        !self.left_out.contains(&file.path) && !file.old_path.as_ref().is_some_and(|path| self.left_out.contains(path))
    }

    pub fn toggle_chosen(&mut self, file: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files().get(file) else { return };
        let (is_chosen, path, old_path) = (self.is_chosen(file), file.path.clone(), file.old_path.clone());
        if is_chosen {
            self.left_out.insert(path);
        } else {
            self.left_out.retain(|left_out| *left_out != path && Some(left_out) != old_path.as_ref());
        }
        cx.notify();
    }

    /// The files that a commit would hold.
    pub fn chosen(&self) -> impl Iterator<Item = &ChangedFile> {
        self.files().iter().filter(|file| self.is_chosen(file))
    }

    /// The first added line that seems to hold a password or key, with its file.
    pub fn exposed_secret(&self) -> Option<(String, String)> {
        self.chosen().find_map(|file| {
            let added = file.lines.iter().filter(|line| line.kind == LineKind::Added).map(|line| line.text.as_str());
            let place = secrets::first_place(&added.collect::<Vec<_>>().join("\n")).or(file.cut_secret.clone())?;
            Some((file.path.clone(), place))
        })
    }

    /// The chosen files with added lines that aren’t here, and so can’t be searched for passwords.
    pub fn unsearched(&self) -> impl Iterator<Item = &ChangedFile> {
        self.chosen().filter(|file| file.is_cut && file.kind != ChangeKind::Deleted)
    }

    /// Commits the chosen files as they are shown.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message.read(cx).value().trim().to_string();
        let (mut gone, mut kept) = (Vec::new(), Vec::new());
        for file in self.chosen() {
            gone.extend(file.old_path.clone());
            if file.kind == ChangeKind::Deleted { &mut gone } else { &mut kept }.push(file.path.clone());
        }
        let Some(changes) = self.changes.clone().filter(|_| !gone.is_empty() || !kept.is_empty()) else { return };
        if self.changing.is_some() || message.is_empty() {
            return;
        }
        let repository = self.repository.clone();
        self.loading = None;
        self.outcome = None;
        self.changing = Some(cx.spawn_in(window, async move |this, cx| {
            let committed = cx.background_executor().spawn(async move {
                let gone: Vec<_> = gone.iter().map(String::as_str).collect();
                let kept: Vec<_> = kept.iter().map(String::as_str).collect();
                repository.commit(&changes, &gone, &kept, &message)
            });
            let committed = committed.await;
            // Fails only if this view has gone away.
            let _ = this.update_in(cx, |this, window, cx| {
                this.changing = None;
                match committed {
                    Ok(name) => {
                        this.is_describing = false;
                        this.outcome = Some(Outcome::Committed(name));
                        this.message.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    Err(error) => this.outcome = Some(Outcome::Failed(error.to_string())),
                }
                this.refresh(cx);
            });
        }));
        cx.notify();
    }

    // Discarding

    /// Puts a file back to how it was, or all of them.
    pub fn discard(&mut self, file: Option<usize>, cx: &mut Context<Self>) {
        let (paths, label) = match file {
            Some(file) => {
                let Some(file) = self.files().get(file) else { return };
                let paths = std::iter::once(file.path.clone()).chain(file.old_path.clone()).collect();
                (paths, format!("Discarded the changes in {}", file_name(&file.path)))
            }
            None => (Vec::new(), "Discarded all changes".into()),
        };
        self.outcome = None;
        let (repository, base) = (self.repository.clone(), self.base.clone());
        self.change_files(cx, None, move || {
            let paths: Vec<_> = paths.iter().map(String::as_str).collect();
            let discarded = repository.discard(&base, &paths)?;
            let label = match &discarded.problem {
                Some(problem) => format!("Discarded only some of the changes: {problem}"),
                None if discarded.is_unstaged => {
                    format!("{label}. Nothing in these files is staged any more, which Undo brings back.")
                }
                None => label,
            };
            Ok(Some((discarded, label)))
        });
    }

    /// Brings back what was discarded last.
    pub fn undo_discard(&mut self, cx: &mut Context<Self>) {
        // Otherwise it would be gone without having been brought back.
        if self.changing.is_some() {
            return;
        }
        let (Some(kept), repository) = (self.discarded.pop(), self.repository.clone()) else { return };
        let discarded = kept.0.clone();
        self.change_files(cx, Some(kept), move || repository.restore(&discarded).map(|()| None));
    }

    /// If it fails, `otherwise` can still be brought back.
    fn change_files(
        &mut self,
        cx: &mut Context<Self>,
        otherwise: Option<(Discarded, String)>,
        change: impl FnOnce() -> Result<Option<(Discarded, String)>, FileError> + Send + 'static,
    ) {
        if self.changing.is_some() {
            return;
        }
        // It may have read the files before the change.
        self.loading = None;
        self.changing = Some(cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { change() }).await;
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.changing = None;
                match result {
                    Ok(discarded) => {
                        this.discarded.extend(discarded);
                        this.refresh(cx);
                    }
                    Err(error) => {
                        this.discarded.extend(otherwise);
                        this.outcome = Some(Outcome::NotChanged(error.to_string()));
                        this.refresh(cx);
                    }
                }
            });
        }));
        cx.notify();
    }
}

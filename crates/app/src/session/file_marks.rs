use std::time::{Duration, Instant};

use gpui_kit::{Context, Task};
use thedott_core::services::changed_files::{self, ChangedFiles};

use super::Session;
use crate::settings::Settings;

/// Several things often happen at once, such as a prompt in another folder.
const PAUSE: Duration = Duration::from_millis(200);
/// How often to look while an agent works.
const INTERVAL: Duration = Duration::from_secs(10);
/// How many times longer than a look the rest after it is, so that a large project doesn’t keep the computer busy.
const REST: u32 = 10;

/// Which files the file panel marks as changed.
#[derive(Default)]
pub(super) struct FileMarks {
    root: Option<String>,
    changed: ChangedFiles,
    looking: Option<Task<()>>,
    /// Something may have changed since the look that is running has begun.
    is_outdated: bool,
    /// Git took too long, and on a server it may still be at it.
    is_too_slow: bool,
    /// When the last look ended, and how long it took.
    last: Option<(Instant, Duration)>,
}

impl Session {
    pub fn changed_files(&self) -> &ChangedFiles {
        &self.file_marks.changed
    }

    /// Asks git which files have changed, if they are on screen.
    pub fn mark_changed_files(&mut self, cx: &mut Context<Self>) {
        let root = self.checkout.as_ref().map(|checkout| checkout.root.clone());
        if self.file_marks.root != root {
            self.file_marks = FileMarks { root: root.clone(), ..FileMarks::default() };
            cx.notify();
        }
        let Some(root) = root.filter(|_| Settings::get(cx).shows_files && self.is_reachable()) else { return };
        if self.file_marks.is_too_slow {
            return;
        }
        if self.file_marks.looking.is_some() {
            self.file_marks.is_outdated = true;
            return;
        }
        let connection = self.connection().cloned();
        let rest = self.file_marks.last.map(|(end, duration)| (duration * REST).saturating_sub(end.elapsed()));
        self.file_marks.looking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest.unwrap_or_default().max(PAUSE)).await;
            // Fails only if the terminal has closed, here and below.
            let _ = this.update(cx, |this, _| this.file_marks.is_outdated = false);
            let start = Instant::now();
            let looking =
                cx.background_executor().spawn(async move { changed_files::list(connection.as_deref(), &root) });
            // Without git, there is nothing to mark.
            let changed = looking.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                let marks = &mut this.file_marks;
                marks.looking = None;
                marks.is_too_slow = start.elapsed() >= changed_files::PATIENCE;
                marks.last = Some((Instant::now(), start.elapsed()));
                if marks.changed != changed {
                    marks.changed = changed;
                    cx.notify();
                }
                if marks.is_outdated {
                    this.mark_changed_files(cx);
                }
            });
        }));
    }

    /// Lets the user try again after git took too long.
    pub fn retry_file_marks(&mut self) {
        self.file_marks.is_too_slow = false;
    }

    /// Keeps the marks up to date while an agent works. At its end they are looked at anyway.
    pub(super) fn follow_changed_files(&mut self, cx: &mut Context<Self>) {
        if self.is_in_turn && self.file_marks.last.is_none_or(|(end, _)| end.elapsed() >= INTERVAL) {
            self.mark_changed_files(cx);
        }
    }
}

use std::time::Duration;

use gpui_kit::Context;
use thedott_core::services::git_branch::{self, Checkout, Unfinished};

use super::Session;

/// The prompt and its folder are reported one after the other, so this waits for both.
const PAUSE: Duration = Duration::from_millis(100);

/// Keeps the name of the git branch in the shell's folder.
impl Session {
    pub fn branch(&self) -> Option<&str> {
        self.checkout.as_ref().map(|checkout| checkout.branch.as_str())
    }

    /// What git has begun there and waits to go on with.
    pub fn unfinished_git(&self) -> Option<Unfinished> {
        self.checkout.as_ref()?.unfinished
    }

    /// The top folder, if the shell is in an additional worktree of a repository.
    pub fn worktree(&self) -> Option<&str> {
        self.checkout.as_ref().filter(|checkout| checkout.is_worktree).map(|checkout| checkout.root.as_str())
    }

    /// A name for the repository around the shell's folder that is the same in all its worktrees.
    pub fn project(&self) -> Option<String> {
        let repository = &self.checkout.as_ref()?.repository;
        Some(self.host().map_or_else(|| repository.clone(), |host| format!("{}:{repository}", host.summary())))
    }

    /// What was found out about the last turn says nothing about another project.
    fn leave_project(&mut self) {
        self.turn_changes = None;
        self.counting = None;
        self.check = None;
    }

    pub(super) fn update_branch(&mut self, cx: &mut Context<Self>) {
        let place = self.files.clone().zip(self.directory().map(String::from));
        let Some((files, directory)) = place else {
            self.checkout = None;
            self.leave_project();
            self.mark_changed_files(cx);
            return;
        };
        // A newer look replaces one that is still running.
        self.finding_branch = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let checkout =
                cx.background_executor().spawn(async move { git_branch::checkout(&*files, &directory) }).await;
            // Fails only if the tab has been closed.
            let _ = this.update(cx, |this, cx| {
                if this.checkout != checkout {
                    let root = |checkout: &Option<Checkout>| checkout.as_ref().map(|checkout| checkout.root.clone());
                    if root(&this.checkout) != root(&checkout) {
                        this.leave_project();
                    }
                    this.checkout = checkout;
                    cx.notify();
                }
                this.mark_changed_files(cx);
            });
        }));
    }
}

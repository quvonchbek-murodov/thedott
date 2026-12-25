use std::time::Duration;

use gpui_kit::*;

use super::TerminalView;

const PHASE: Duration = Duration::from_millis(500);
/// Each hides the cursor and shows it again. Blinking for longer would only use power.
const BLINKS: usize = 10;

/// A cursor that blinks, or has stopped doing so because nothing was typed.
pub(super) struct Blinking {
    is_hidden: bool,
    _timer: Task<()>,
}

impl TerminalView {
    pub(in crate::terminal) fn is_cursor_hidden(&self) -> bool {
        self.blinking.as_ref().is_some_and(|blinking| blinking.is_hidden)
    }

    /// Call for each frame. `blinks` is whether the program wants it and the user can see it.
    pub(in crate::terminal) fn set_blinking(&mut self, blinks: bool, cx: &mut Context<Self>) {
        if !blinks {
            self.blinking = None;
        } else if self.blinking.is_none() {
            self.blinking = Some(Blinking { is_hidden: false, _timer: Self::blink(cx) });
        }
    }

    fn blink(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            for is_hidden in [true, false].repeat(BLINKS) {
                cx.background_executor().timer(PHASE).await;
                let updated = this.update(cx, |this, cx| {
                    if let Some(blinking) = &mut this.blinking {
                        blinking.is_hidden = is_hidden;
                        cx.notify();
                    }
                });
                // An error means that the terminal has closed.
                if updated.is_err() {
                    return;
                }
            }
        })
    }
}

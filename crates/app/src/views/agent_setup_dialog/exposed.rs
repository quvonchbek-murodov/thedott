use thedott_core::services::agent_setup::exposed::{Exposed, Tracking};

use super::*;

/// The first are the ones to look at.
const SHOWN: usize = 5;

/// Passwords and keys in the settings of agents, which everybody gets once git takes the file along.
impl AgentSetupDialog {
    pub(super) fn exposed(&self, found: &[Exposed], cx: &mut Context<Self>) -> Option<Div> {
        let rows: Vec<_> =
            found.iter().take(SHOWN).enumerate().map(|(index, exposed)| self.exposed_row(index, exposed, cx)).collect();
        let more = found.len().saturating_sub(SHOWN);
        let more = (more > 0).then(|| ui::small(cx).px_2().py_1().child(format!("{more} more.")));
        let advice = "Take them out of the files. If git has ever tracked one, also replace the secret itself, because \
                      it stays in the history.";
        (!rows.is_empty()).then(|| {
            agent_list("Passwords or keys in settings")
                .children(rows)
                .children(more)
                .child(ui::small(cx).px_2().py_1().child(advice))
        })
    }

    fn exposed_row(&self, index: usize, exposed: &Exposed, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hover = cx.theme().list_hover;
        let (state, is_urgent) = match exposed.tracking {
            Tracking::Tracked => ("Tracked by git", true),
            Tracking::New => ("Not ignored by git", true),
            Tracking::Apart => ("Not in git", false),
            Tracking::Unknown => ("Git can’t tell", false),
        };
        let (path, line) = (exposed.path.clone(), exposed.line);
        let place = match line {
            Some(line) => format!("{}:{line}", self.short(&path)),
            None => self.short(&path),
        };
        let whole = format!("{} in {place}: {}", exposed.kind, exposed.text);
        let untrack = exposed.untrack_command.clone().map(|command| {
            Button::new(("untrack", index))
                .xsmall()
                .label("Stop tracking…")
                .tooltip(format!("Puts “{command}” at the prompt. The file itself stays."))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(AgentSetupDialogEvent::Propose(command.clone()));
                }))
        });
        div()
            .id(("exposed", index))
            .tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
            .h_7()
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(theme::CONTROL_RADIUS)
            .hover(|style| style.bg(hover))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(exposed.text.clone()),
            )
            .child(ui::small(cx).flex_none().max_w(px(220.0)).truncate().child(place))
            .child(
                ui::small(cx)
                    .flex_none()
                    .when(is_urgent, |state| state.text_color(theme::host_color(HostColor::Orange, cx)))
                    .child(state),
            )
            .children(untrack)
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AgentSetupDialogEvent::Open(path.clone(), line))))
    }
}

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Editor, EditorState, Enter};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;

use crate::session::{Document, Session};
use crate::theme;
use crate::views::runbook::Runbook;
use crate::views::sidebar::dragged_row;

/// Longer names would leave no room for other tabs.
const MAX_NAME_WIDTH: Pixels = px(200.0);

/// An open file while its tab is dragged to another place.
struct DraggedTab(Entity<Document>);

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dragged_row(self.0.read(cx).name().to_string(), cx)
    }
}

/// The open files as tabs, with the editor for the one in front.
#[derive(IntoElement)]
pub struct EditorPane {
    session: Entity<Session>,
    document: Entity<Document>,
}

impl EditorPane {
    pub fn new(session: Entity<Session>, document: Entity<Document>) -> Self {
        Self { session, document }
    }

    fn tab(&self, index: usize, document: Entity<Document>, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let is_active = document == self.document;
        let is_dirty = document.read(cx).is_dirty();
        let is_deleted = document.read(cx).is_deleted;
        let (name, location) = (document.read(cx).name().to_string(), document.read(cx).location());
        let mark = |is_shown: bool, icon: AnyElement| {
            let mark = div().absolute().inset_0().flex().items_center().justify_center().child(icon);
            if is_shown { mark } else { mark.invisible() }
        };
        let hover = theme.list_hover;
        div()
            .id(("document", index))
            .group("tab")
            .flex_none()
            .h_7()
            .pl_1p5()
            .pr_3()
            .flex()
            .items_center()
            .gap_1()
            .rounded(theme::CONTROL_RADIUS)
            .text_color(if is_active { theme.foreground } else { theme.muted_foreground })
            .when(is_active, |tab| tab.bg(theme.sidebar_accent))
            .when(!is_active, |tab| tab.hover(|style| style.bg(hover)))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(location.clone()).build(window, cx))
            .child(
                div()
                    .id(("close-document", index))
                    .relative()
                    .size_5()
                    .rounded(px(5.0))
                    .hover(|style| style.bg(hover))
                    // An unsaved file shows a dot until the pointer is over it.
                    .child(
                        mark(is_dirty, div().size_2().rounded_full().bg(theme.muted_foreground).into_any_element())
                            .group_hover("tab", |style| style.invisible()),
                    )
                    .child(
                        mark(is_active && !is_dirty, Icon::new(IconName::X).size_3().into_any_element())
                            .group_hover("tab", |style| style.visible()),
                    )
                    .on_click({
                        let (session, document) = (self.session.clone(), document.clone());
                        move |_, window, cx| {
                            cx.stop_propagation();
                            let document = document.clone();
                            session.update(cx, |session, cx| session.close(document, window, cx));
                        }
                    }),
            )
            .child(div().max_w(MAX_NAME_WIDTH).truncate().when(is_deleted, |name| name.line_through()).child(name))
            .on_drag(DraggedTab(document.clone()), |dragged, _, _, cx| cx.new(|_| DraggedTab(dragged.0.clone())))
            .drag_over::<DraggedTab>(move |style, _, _, _| style.bg(hover))
            .on_drop({
                let session = self.session.clone();
                move |dragged: &DraggedTab, _, cx| {
                    session.update(cx, |session, cx| session.move_document(&dragged.0, index, cx));
                }
            })
            .on_click({
                let session = self.session.clone();
                move |_, window, cx| {
                    session.update(cx, |session, cx| session.activate(document.clone(), None, window, cx));
                }
            })
    }
}

impl RenderOnce for EditorPane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let documents = self.session.read(cx).documents().to_vec();
        let tabs: Vec<_> = documents.into_iter().enumerate().map(|(index, open)| self.tab(index, open, cx)).collect();
        let document = self.document.read(cx);
        let editor =
            |state: &Entity<EditorState>| Editor::new(state).h(relative(1.0)).appearance(false).bordered(false);
        let document_editor = document.editor.clone();
        let content = match (document.picture.clone(), &document.changes, &document.reading) {
            (Some(picture), ..) => {
                let muted = cx.theme().muted_foreground;
                let unreadable = move || {
                    div()
                        .text_color(muted)
                        .child("This picture can’t be shown. The file may be damaged.")
                        .into_any_element()
                };
                div()
                    .size_full()
                    .p_4()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        img(picture)
                            // Needed for pictures that move.
                            .id("picture")
                            .max_w_full()
                            .max_h_full()
                            .object_fit(ObjectFit::ScaleDown)
                            .with_fallback(unreadable),
                    )
                    .into_any_element()
            }
            // Stands in for the editor, so that the keyboard still belongs to this file.
            (None, Some(changes), _) => div()
                .track_focus(&document.editor.focus_handle(cx))
                .size_full()
                .child(editor(changes).readonly(true))
                .into_any_element(),
            (None, None, Some(reading)) => div()
                .track_focus(&document.editor.focus_handle(cx))
                .size_full()
                .child(Runbook::new(self.session.clone(), reading.clone()))
                .into_any_element(),
            (None, None, None) => {
                let document = self.document.clone();
                div()
                    .size_full()
                    .capture_action(move |key: &Enter, window, cx| {
                        if !key.secondary && document.update(cx, |document, cx| document.break_line(window, cx)) {
                            cx.stop_propagation();
                        }
                    })
                    .child(editor(&document_editor))
                    .into_any_element()
            }
        };
        let position = match document.picture {
            Some(_) => format!("{} KB", document.info.size.div_ceil(1024)),
            None => {
                let cursor = document.editor.read(cx).cursor_position();
                format!("Line {}, column {}", cursor.line + 1, cursor.character + 1)
            }
        };
        let read = document.can_be_read(cx).then(|| {
            let label = if document.reading.is_some() { "Edit" } else { "Read" };
            let is_checking = document.is_checking();
            let document = self.document.clone();
            Button::new("read").flex_none().small().ghost().label(label).disabled(is_checking).on_click(
                move |_, window, cx| {
                    document.update(cx, |document, cx| document.toggle_reading(window, cx));
                },
            )
        });
        let show_changes = document.is_dirty().then(|| {
            let label = if document.changes.is_some() { "Back to editing" } else { "Show changes" };
            let document = self.document.clone();
            Button::new("show-changes").flex_none().small().ghost().label(label).on_click(move |_, window, cx| {
                document.update(cx, |document, cx| document.toggle_changes(window, cx));
            })
        });
        // A file of this Mac may be open beside the terminal of a server.
        let is_same_place = self.session.read(cx).is_beside(document);
        let next_step = document.next_step.clone().filter(|_| !document.is_dirty() && is_same_place).map(|step| {
            let session = self.session.clone();
            Button::new("next-step")
                .flex_none()
                .small()
                .ghost()
                .label(step.label)
                .tooltip(format!("Puts “{}” at the prompt", step.command))
                .on_click(move |_, window, cx| {
                    session.update(cx, |session, cx| session.suggest(&step.command, window, cx));
                })
        });
        let done = (!document.waiting.is_empty()).then(|| {
            let (session, document) = (self.session.clone(), self.document.clone());
            Button::new("done")
                .flex_none()
                .small()
                .primary()
                .label("Done")
                .tooltip("Saves and closes the file. The program that opened it waits for that.")
                .on_click(move |_, window, cx| {
                    session.update(cx, |session, cx| session.finish(document.clone(), window, cx));
                })
        });
        let deleted = document.is_deleted.then(|| {
            div()
                .flex_none()
                .text_color(theme::host_color(HostColor::Orange, cx))
                .child("This file was deleted. Saving puts it back.")
        });
        let theme = cx.theme();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().id("documents").flex_1().min_w_0().flex().gap_1().overflow_x_scroll().children(tabs))
                    .children(read)
                    .children(show_changes)
                    .children(next_step)
                    .children(done),
            )
            .child(div().flex_1().min_h_0().child(content))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap_4()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(theme::SMALL_TEXT)
                    .text_color(theme.muted_foreground)
                    .child(div().flex_1().min_w_0().truncate().text_ellipsis_start().child(document.location()))
                    .children(deleted)
                    .child(position)
                    .child(document.language_name),
            )
    }
}

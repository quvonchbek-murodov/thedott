use std::sync::Arc;

use gpui_kit::base::text::CodeBlock;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::text::{MarkdownExtensions, TextView, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::plain_text::is_hidden;
use thedott_core::services::runbook;

use crate::session::{Reading, Session};
use crate::theme;

const CODE_PADDING: Pixels = px(12.0);
const BUTTON_HEIGHT: Pixels = px(20.0);
/// The room for the buttons at the right of a code block.
const BUTTONS_WIDTH: Pixels = px(120.0);
/// How far the text view moves the buttons in from the corner of a code block.
const CORNER: Pixels = px(8.0);

/// A Markdown file to read, with buttons that put its commands at the prompt. The text can come from anywhere, so
/// nothing in it runs or loads by itself.
#[derive(IntoElement)]
pub struct Runbook {
    session: Entity<Session>,
    reading: Reading,
}

impl Runbook {
    pub fn new(session: Entity<Session>, reading: Reading) -> Self {
        Self { session, reading }
    }
}

impl RenderOnce for Runbook {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let size = cx.theme().mono_font_size;
        // Lines don’t wrap, so that each button is beside its command.
        let line_height = (size * 1.6).round().max(BUTTON_HEIGHT);
        let mut code = StyleRefinement::default()
            .py(CODE_PADDING)
            .pl(CODE_PADDING)
            .pr(BUTTONS_WIDTH)
            .text_size(size)
            .line_height(line_height)
            .whitespace_nowrap();
        code.overflow.x = Some(Overflow::Scroll);
        let session = self.session;
        let Reading { text, view } = self.reading;
        let content = TextView::new(&view)
            // HTML stays as it is written, and so do placeholders such as `<name>`.
            .markdown_extensions(MarkdownExtensions::default().raw_html(false))
            .style(TextViewStyle::default().code_block(code))
            .selectable(true)
            .scrollable(true)
            .p_4()
            .text_size(theme::TEXT)
            // Shows the description instead.
            .image_source(|_| {
                ImageSource::Custom(Arc::new(|_, _| Some(Err(ImageCacheError::Asset("Pictures aren’t loaded".into())))))
            })
            .link(|link, _| is_web(&link.url).then(|| link.clone()))
            .link_tooltip(|url, window, cx| Tooltip::new(url.clone()).build(window, cx))
            .code_block_actions(move |block, _, cx| buttons(&session, block, line_height, cx));
        // The view learns to leave HTML alone only when it is laid out, so it gets the text after that.
        let fill = canvas(
            move |_, window, cx| window.defer(cx, move |_, cx| view.update(cx, |view, cx| view.set_text(&text, cx))),
            |_, _, _, _| {},
        );
        div().size_full().child(content).child(fill.absolute().size_0())
    }
}

fn is_web(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn buttons(session: &Entity<Session>, block: &CodeBlock, line_height: Pixels, cx: &App) -> Div {
    let code = block.code();
    let commands = runbook::commands(block.lang().as_deref(), &code);
    let is_whole = commands.as_ref().is_some_and(Vec::is_empty);
    let place = |line: usize, button: Button| {
        let top = CODE_PADDING + line_height * line as f32 + (line_height - BUTTON_HEIGHT) / 2.0;
        // Long lines pass below the button.
        let background = cx.theme().muted;
        div().absolute().right_0().top(top - CORNER).bg(background).child(button.xsmall().ghost())
    };
    let commands = commands.into_iter().flatten().map(|command| {
        let (session, text) = (session.clone(), command.text);
        let button = Button::new(("command", command.line))
            .label("Put at the prompt")
            .tooltip(format!("Puts “{text}” at the prompt"))
            .on_click(move |_, window, cx| session.update(cx, |session, cx| session.suggest(&text, window, cx)));
        place(command.line, button)
    });
    div().w(BUTTONS_WIDTH).h_0().children(commands).when(is_whole, |buttons| {
        buttons.child(place(
            0,
            Button::new("copy").label("Copy").on_click(move |_, _, cx| {
                // What can’t be seen shouldn’t be copied either.
                let text = code.replace(is_hidden, "");
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }),
        ))
    })
}

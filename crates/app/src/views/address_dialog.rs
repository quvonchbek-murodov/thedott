use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::SshConnection;
use thedott_core::services::address_check::{self, Answer};

use crate::{theme, ui};

/// What the time goes into until the download, which is gray.
const STEP_COLORS: [(&str, HostColor); 4] = [
    ("Name lookup", HostColor::Purple),
    ("Connection", HostColor::Blue),
    ("TLS", HostColor::Orange),
    ("Answer", HostColor::Green),
];

/// A computer to ask from.
struct Place {
    name: String,
    connection: Option<Arc<SshConnection>>,
    /// Missing until something was asked.
    result: Option<Outcome>,
}

enum Outcome {
    Waiting,
    Answered(Answer),
    Failed(String),
}

/// Tells how an address answers, from this Mac and from the server of the terminal in front.
pub struct AddressDialog {
    input: Entity<InputState>,
    places: Vec<Place>,
    error: Option<&'static str>,
    is_cancelled: Arc<AtomicBool>,
    checks: Vec<Task<()>>,
}

impl EventEmitter<DismissEvent> for AddressDialog {}

impl AddressDialog {
    pub fn new(connection: Option<Arc<SshConnection>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("example.com/health"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.check(cx);
            }
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.on_release(|this, _| this.is_cancelled.store(true, Ordering::Relaxed)).detach();
        let mac = Place { name: "From this Mac".into(), connection: None, result: None };
        let server = connection.map(|connection| Place {
            name: format!("From {}", connection.host.display_name()),
            connection: Some(connection),
            result: None,
        });
        let places = std::iter::once(mac).chain(server).collect();
        Self { input, places, error: None, is_cancelled: Arc::default(), checks: Vec::new() }
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let address = match address_check::address(&self.input.read(cx).value()) {
            Ok(address) => address,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        self.error = None;
        self.is_cancelled.store(true, Ordering::Relaxed);
        self.is_cancelled = Arc::default();
        let checks = self.places.iter_mut().enumerate().map(|(index, place)| {
            place.result = Some(Outcome::Waiting);
            let (connection, address) = (place.connection.clone(), address.clone());
            let is_cancelled = self.is_cancelled.clone();
            let asking = cx
                .background_executor()
                .spawn(async move { address_check::check(connection.as_deref(), &address, &is_cancelled) });
            cx.spawn(async move |this, cx| {
                let outcome = match asking.await {
                    Ok(Some(answer)) => Outcome::Answered(answer),
                    Ok(None) => Outcome::Failed("It took too long.".into()),
                    Err(error) => Outcome::Failed(error.to_string()),
                };
                // Fails only if the dialog has closed.
                let _ = this.update(cx, |this, cx| {
                    this.places[index].result = Some(outcome);
                    cx.notify();
                });
            })
        });
        self.checks = checks.collect();
    }

    fn is_waiting(&self) -> bool {
        self.places.iter().any(|place| matches!(place.result, Some(Outcome::Waiting)))
    }
}

impl Render for AddressDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let check = Button::new("check-address")
            .primary()
            .label("Check")
            .disabled(self.is_waiting())
            .on_click(cx.listener(|this, _, _, cx| this.check(cx)));
        let results = self.places.iter().filter_map(|place| {
            let content = match place.result.as_ref()? {
                Outcome::Waiting => ui::small(cx).child("Asking…").into_any_element(),
                Outcome::Failed(error) => div().text_color(cx.theme().danger).child(error.clone()).into_any_element(),
                Outcome::Answered(answer) => answer_view(answer, cx).into_any_element(),
            };
            let title = div().font_weight(FontWeight::MEDIUM).child(place.name.clone());
            Some(div().flex().flex_col().gap_2().child(title).child(content))
        });
        let results: Vec<_> = results.collect();
        let hint = results.is_empty().then(|| {
            let text = match self.places.len() {
                1 => "Shows how it answers, how long that takes and until when the certificate is valid. In the terminal \
                      of a server, it is asked from there too.",
                _ => "Shows how it answers this Mac and the server, how long that takes and until when the certificate \
                      is valid.",
            };
            ui::small(cx).child(text)
        });
        let content = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header("Check an address", cx.listener(|_, _, _, cx| cx.emit(DismissEvent))))
            .child(div().flex().gap_2().child(div().flex_1().child(Input::new(&self.input))).child(check))
            .children(self.error.map(|error| div().text_color(cx.theme().danger).child(error)))
            .children(hint)
            .children(results);
        ui::dialog(px(620.0), content, cx)
    }
}

fn answer_view(answer: &Answer, cx: &App) -> Div {
    let (danger, orange) = (cx.theme().danger, theme::host_color(HostColor::Orange, cx));
    let green = theme::host_color(HostColor::Green, cx);
    let (color, text) = match (&answer.problem, answer.status) {
        (Some(problem), _) => (danger, problem.clone()),
        (None, Some(status)) => {
            let color = match status {
                500.. => danger,
                400.. => orange,
                _ => green,
            };
            (color, format!("Status {status}"))
        }
        (None, None) => (danger, "There was no answer.".into()),
    };
    let version = (!answer.http_version.is_empty() && answer.http_version != "0")
        .then(|| format!("HTTP/{}", answer.http_version));
    let ip = (!answer.ip.is_empty()).then(|| answer.ip.clone());
    let total = (answer.total > 0.0).then(|| milliseconds(answer.total));
    let details = [ip, version, total].into_iter().flatten().map(|detail| ui::small(cx).flex_none().child(detail));
    let redirects = answer.redirects.iter().map(|redirect| ui::small(cx).truncate().child(redirect.clone()));
    let certificate = answer.certificate.as_ref().map(|certificate| {
        let text = format!("Certificate for {} by {}. {}", certificate.name, certificate.issuer, certificate.expiry);
        ui::small(cx).when(certificate.needs_a_look, |text| text.text_color(orange)).child(text)
    });
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .gap_2()
                        .child(div().mt(px(7.0)).size_1p5().flex_none().rounded_full().bg(color))
                        .child(div().min_w_0().child(text)),
                )
                .children(details.collect::<Vec<_>>()),
        )
        .children(redirects.collect::<Vec<_>>())
        .children((!answer.steps.is_empty()).then(|| steps_view(answer, cx)))
        .children(certificate)
}

/// A bar of what the time went into, and what the colors stand for.
fn steps_view(answer: &Answer, cx: &App) -> Div {
    let color = |name: &str| {
        let known = STEP_COLORS.iter().find(|(step, _)| *step == name);
        known.map_or(cx.theme().muted_foreground, |(_, color)| theme::host_color(*color, cx))
    };
    let all: f64 = answer.steps.iter().map(|(_, time)| time).sum();
    let parts = answer
        .steps
        .iter()
        .map(|(name, time)| div().h_full().min_w(px(2.0)).w(relative((time / all) as f32)).bg(color(name)));
    let names = answer.steps.iter().map(|(name, time)| {
        ui::small(cx)
            .flex()
            .items_center()
            .gap_1p5()
            .child(div().size_1p5().flex_none().rounded_full().bg(color(name)))
            .child(format!("{name} {}", milliseconds(*time)))
    });
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(div().h(px(4.0)).flex().gap(px(1.0)).rounded_full().overflow_hidden().children(parts))
        .child(div().flex().flex_wrap().gap_x_4().gap_y_1().children(names))
}

fn milliseconds(seconds: f64) -> String {
    match seconds * 1000.0 {
        time if time < 0.1 => "under 0.1 ms".into(),
        time if time < 10.0 => format!("{time:.1} ms"),
        time if time < 1000.0 => format!("{time:.0} ms"),
        _ => format!("{seconds:.1} s"),
    }
}

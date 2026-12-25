use gpui_kit::*;
use serde::{Deserialize, Serialize};

pub const DEFAULT_SIZE: Size<Pixels> = size(px(1240.0), px(760.0));
pub const MIN_SIZE: Size<Pixels> = size(px(640.0), px(360.0));
/// How far a new window is moved, so that the one below stays visible.
const STEP: f32 = 28.0;

/// Where a window is and how large, in points from the top left corner of its display. In full screen, that is what it
/// goes back to.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowFrame {
    display: String,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl WindowFrame {
    /// `None` as long as the window isn’t on a display, which is so until it is shown.
    pub fn of(window: &Window, cx: &App) -> Option<Self> {
        let display = window.display(cx)?.uuid().ok()?.to_string();
        let Bounds { origin, size } = window.window_bounds().get_bounds();
        let [x, y, width, height] = [origin.x, origin.y, size.width, size.height].map(f32::from);
        Some(Self { display, x, y, width, height })
    }

    pub fn moved(self) -> Self {
        Self { x: self.x + STEP, y: self.y + STEP, ..self }
    }

    /// Where to open a window. It is all on screen, also if the display is smaller now or has been taken away.
    pub fn place(&self, cx: &App) -> (Option<DisplayId>, Bounds<Pixels>) {
        let is_same =
            |display: &std::rc::Rc<dyn PlatformDisplay>| display.uuid().is_ok_and(|id| id.to_string() == self.display);
        let mut bounds = Bounds::new(point(px(self.x), px(self.y)), size(px(self.width), px(self.height)));
        let Some(display) = cx.displays().into_iter().find(is_same).or_else(|| cx.primary_display()) else {
            return (None, bounds);
        };
        let screen = display.visible_bounds();
        bounds.size = bounds.size.min(&screen.size).max(&MIN_SIZE);
        let farthest = point(screen.right() - bounds.size.width, screen.bottom() - bounds.size.height);
        bounds.origin = bounds.origin.min(&farthest).max(&screen.origin);
        (Some(display.id()), bounds)
    }
}

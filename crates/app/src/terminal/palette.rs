use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use gpui_kit::component::ActiveTheme;
use gpui_kit::{App, Hsla, Rgba, rgb};

/// What the guidelines ask for at least, for large text. More would change colors that people know.
const READABLE: f32 = 3.0;
/// What they ask for normal text.
const WELL_READABLE: f32 = 4.5;
/// For lines, which are often meant to be faint.
pub const VISIBLE: f32 = 1.4;
const STEPS: usize = 10;

pub struct Palette {
    pub foreground: Hsla,
    pub background: Hsla,
    named: &'static [u32; 16],
    fills: &'static [u32; 16],
}

const LIGHT: [u32; 16] = [
    0x1F1F1E, 0xB53333, 0x3B6D11, 0x8A5A0B, 0x185FA5, 0x7F4FA8, 0x0F6E6E, 0x8A8984, //
    0x5F5E5A, 0xC94A4A, 0x4C8418, 0xA36C12, 0x2A76C4, 0x9562BF, 0x178686, 0x3D3D3A,
];
const DARK: [u32; 16] = [
    0x4A4A47, 0xF09595, 0xA3CC72, 0xE8B95C, 0x85B7EB, 0xC9A5EA, 0x7FD0CB, 0xD3D1C7, //
    0x8A8984, 0xF7B4B4, 0xBFE08F, 0xF5CF82, 0xA9CDF3, 0xDDC3F3, 0xA3E2DD, 0xFFFFFF,
];
/// The dark look's colors as backgrounds. Its text colors are light, and programs that fill the screen with them, such as
/// mc, put light text on top. Green, yellow and cyan are lighter than the others because they mostly carry black text.
const DARK_FILLS: [u32; 16] = [
    0x4A4A47, 0xA33A3A, 0x6E9E3C, 0xB58A2E, 0x24507F, 0x74489C, 0x3F9C98, 0xD3D1C7, //
    0x6B6A66, 0xBF4F4F, 0x86B752, 0xCDA144, 0x336BA6, 0x8D5FB5, 0x57B5B0, 0xFFFFFF,
];

impl Palette {
    pub fn new(cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            foreground: theme.foreground,
            background: theme.background,
            named: if theme.is_dark() { &DARK } else { &LIGHT },
            fills: if theme.is_dark() { &DARK_FILLS } else { &LIGHT },
        }
    }

    pub fn is_dark(&self) -> bool {
        self.background.l < 0.5
    }

    pub fn resolve(&self, color: Color, overrides: &Colors) -> Hsla {
        match color {
            Color::Spec(color) => hsla_of(color),
            Color::Indexed(index) => self.at(index as usize, overrides),
            Color::Named(name) => match name {
                NamedColor::BrightForeground => self.foreground,
                NamedColor::DimForeground => self.foreground.opacity(0.6),
                // The dim colors follow the same order as the first eight.
                name if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&(name as usize)) => {
                    self.at(name as usize - NamedColor::DimBlack as usize, overrides).opacity(0.6)
                }
                name => self.at(name as usize, overrides),
            },
        }
    }

    /// The color of an area, which text may be on.
    pub fn resolve_fill(&self, color: Color, overrides: &Colors) -> Hsla {
        let index = match color {
            Color::Named(name) => name as usize,
            Color::Indexed(index) => index as usize,
            Color::Spec(_) => return self.resolve(color, overrides),
        };
        match self.fills.get(index) {
            Some(fill) if overrides[index].is_none() => rgb(*fill).into(),
            _ => self.resolve(color, overrides),
        }
    }

    /// The contrast that text needs on this background. The basic colors are this app's own choice, so programs can't
    /// know how their text looks on them.
    pub fn needed_contrast(background: Color) -> f32 {
        match background {
            Color::Named(name) if (name as usize) < 16 => WELL_READABLE,
            Color::Indexed(0..16) => WELL_READABLE,
            _ => READABLE,
        }
    }

    pub fn at(&self, index: usize, overrides: &Colors) -> Hsla {
        if let Some(color) = overrides[index] {
            return hsla_of(color);
        }
        match index {
            0..16 => rgb(self.named[index]).into(),
            16..232 => {
                let index = index - 16;
                let level = |step: usize| if step == 0 { 0 } else { (step * 40 + 55) as u8 };
                hsla_of(Rgb { r: level(index / 36), g: level(index / 6 % 6), b: level(index % 6) })
            }
            232..256 => {
                let level = ((index - 232) * 10 + 8) as u8;
                hsla_of(Rgb { r: level, g: level, b: level })
            }
            index if index == NamedColor::Background as usize => self.background,
            _ => self.foreground,
        }
    }
}

/// The color of text, made lighter or darker if it could hardly be read. Programs choose their colors for a dark
/// background or a light one, and can’t know which it is.
pub fn readable(text: Hsla, background: Hsla, needed: f32) -> Hsla {
    if contrast(text, background) >= needed {
        return text;
    }
    let is_better_light = contrast(gpui_kit::white(), background) > contrast(gpui_kit::black(), background);
    let steps = (1..=STEPS).map(|step| {
        let part = step as f32 / STEPS as f32;
        let end = if is_better_light { 1.0 } else { 0.0 };
        Hsla { l: text.l + (end - text.l) * part, ..text }
    });
    let mut last = text;
    steps.inspect(|color| last = *color).find(|color| contrast(*color, background) >= needed).unwrap_or(last)
}

/// As the accessibility guidelines for the web define it, from 1 to 21.
fn contrast(one: Hsla, other: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let color = Rgba::from(color);
        let linear = |value: f32| if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

fn hsla_of(color: Rgb) -> Hsla {
    rgb((color.r as u32) << 16 | (color.g as u32) << 8 | color.b as u32).into()
}

pub fn rgb_of(color: Hsla) -> Rgb {
    let color = Rgba::from(color);
    let byte = |value: f32| (value * 255.0).round() as u8;
    Rgb { r: byte(color.r), g: byte(color.g), b: byte(color.b) }
}

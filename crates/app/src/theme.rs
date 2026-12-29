use std::rc::Rc;

use gpui_kit::component::highlighter::LanguageRegistry;
use gpui_kit::component::{ActiveTheme, Theme, ThemeConfig, ThemeMode};
use gpui_kit::{App, Hsla, Pixels, SharedString, Window, font, px, rgb};
use serde::Deserialize;
use thedott_core::models::HostColor;

use crate::settings::{Appearance, Settings};

pub const CONTROL_RADIUS: Pixels = px(8.0);
pub const CARD_RADIUS: Pixels = px(12.0);
pub const DIALOG_RADIUS: Pixels = px(16.0);
/// The size of text in lists and controls.
pub const TEXT: Pixels = px(13.0);
pub const SMALL_TEXT: Pixels = px(12.0);
pub const SWITCH_ON: u32 = 0x2a76c4;

#[derive(Deserialize)]
struct Themes {
    light: ThemeConfig,
    dark: ThemeConfig,
}

pub fn init(cx: &mut App) {
    let themes: Themes =
        serde_json::from_str(include_str!("../resources/themes.json")).expect("the built-in themes are valid");
    Theme::update(cx, |theme| {
        theme.light_theme = Rc::new(themes.light);
        theme.dark_theme = Rc::new(themes.dark);
    });
    color_removed_lines();
    sync(None, cx);
}

/// The built-in rules give them the color of keywords. No language uses the name “variant”, so it stands for red.
fn color_removed_lines() {
    let languages = LanguageRegistry::singleton();
    if let Some(mut diff) = languages.language("diff") {
        diff.highlights =
            "[(addition) (new_file)] @string [(deletion) (old_file)] @variant (location) @attribute".into();
        languages.register("diff", &diff);
    }
}

/// Applies the chosen appearance, font and text size.
pub fn sync(window: Option<&mut Window>, cx: &mut App) {
    match Settings::get(cx).appearance {
        Appearance::System => Theme::sync_system_appearance(window, cx),
        Appearance::Light => Theme::change(ThemeMode::Light, window, cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, window, cx),
    }
    let size = px(Settings::get(cx).font_size);
    let family = mono_font_family(cx);
    Theme::update(cx, |theme| {
        theme.mono_font_size = size;
        theme.mono_font_family = family;
    });
}

pub fn host_color(color: HostColor, cx: &App) -> Hsla {
    let (light, dark) = match color {
        HostColor::Red => (0xc94a4a, 0xf07b7b),
        HostColor::Orange => (0xb87514, 0xe8b95c),
        HostColor::Green => (0x4c8418, 0xa3cc72),
        HostColor::Blue => (0x2a76c4, 0x85b7eb),
        HostColor::Purple => (0x9562bf, 0xc9a5ea),
    };
    rgb(if cx.theme().is_dark() { dark } else { light }).into()
}

/// Warns when little is left of a limit, of which this many percent are used.
pub fn limit_color(percent: u16, cx: &App) -> Option<Hsla> {
    match percent {
        ..80 => None,
        80..95 => Some(host_color(HostColor::Orange, cx)),
        _ => Some(host_color(HostColor::Red, cx)),
    }
}

fn mono_font_family(cx: &App) -> SharedString {
    // Listing all fonts takes long, and this is needed before the first window. A missing one is replaced by a standard one.
    let id = |family: &str| cx.text_system().resolve_font(&font(SharedString::from(family.to_owned())));
    let is_installed = |family: &str| id(family) != id("No such font");
    // The chosen font may have been removed since.
    let chosen = Settings::get(cx).font_family.clone().filter(|family| is_installed(family));
    // The Mac's own code font is only there for apps when it has been installed.
    let standard = if is_installed("SF Mono") { "SF Mono" } else { "Menlo" };
    chosen.map_or_else(|| standard.into(), SharedString::from)
}

/// Installed fonts in which every character is equally wide.
pub fn mono_font_families(cx: &App) -> Vec<String> {
    const OTHERS: [&str; 6] = ["Menlo", "Monaco", "Courier New", "Hack", "Consolas", "Iosevka"];
    let text = cx.text_system();
    let mut names = text.all_font_names();
    // Measuring every font would load all of them.
    names.retain(|name| {
        !name.starts_with('.')
            && (["Mono", "Code", "Nerd Font"].iter().any(|part| name.contains(part)) || OTHERS.contains(&&**name))
    });
    names.sort();
    names.dedup();
    names.retain(|name| {
        let font = text.resolve_font(&font(name.clone()));
        let width = |character| text.advance(font, TEXT, character).ok().map(|advance| advance.width);
        width('i').is_some() && width('i') == width('W')
    });
    names
}

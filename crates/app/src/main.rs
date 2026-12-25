mod actions;
mod app;
mod global_shortcut;
mod login_item;
mod menus;
mod prompt;
mod saved_state;
mod session;
mod settings;
mod stores;
mod terminal;
mod theme;
mod ui;
mod views;

use thedott_core::services::host_follow;

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).map(|it| it.to_string_lossy().into_owned()).collect();
    if let Some((first, rest)) = arguments.split_first()
        && first == host_follow::ARGUMENT
    {
        std::process::exit(host_follow::run(rest));
    }
    app::run();
}

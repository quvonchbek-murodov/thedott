mod actions;
mod app;
mod global_shortcut;
mod login_item;
mod menus;
mod prompt;
mod quit_request;
mod saved_state;
mod session;
mod settings;
mod stores;
mod terminal;
mod theme;
mod ui;
mod views;
mod window_frame;

use thedott_core::services::{file_to_edit, host_follow, lent_server, program_keeper};

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).map(|it| it.to_string_lossy().into_owned()).collect();
    if let Some((first, rest)) = arguments.split_first() {
        match first.as_str() {
            host_follow::ARGUMENT => std::process::exit(host_follow::run(rest)),
            file_to_edit::ARGUMENT => std::process::exit(file_to_edit::run(rest)),
            lent_server::ARGUMENT => std::process::exit(lent_server::run(rest)),
            program_keeper::ARGUMENT => std::process::exit(program_keeper::run(rest)),
            _ => {}
        }
    }
    app::run();
}

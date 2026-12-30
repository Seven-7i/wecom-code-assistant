#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assistant;
mod attachments;
mod bridge;
mod codex;
mod config;
mod instructions;
mod issues;
mod projects;
mod startup;
mod ui;
mod updates;

fn main() {
    if let Err(error) = ui::run() {
        if std::env::var_os("WCA_UPDATE_READY").is_some_and(|name| !name.is_empty()) {
            std::process::exit(1);
        }
        native_windows_gui::error_message("企微代码助手", &error.to_string());
    }
}

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod codex;
mod config;
mod issues;
mod projects;
mod ui;

fn main() {
    if let Err(error) = ui::run() {
        native_windows_gui::error_message("企微代码助手", &error.to_string());
    }
}

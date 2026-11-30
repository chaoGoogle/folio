#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// 桌面端应用程序主入口，负责启动 Tauri 运行时。
fn main() {
    folio_desktop_lib::run()
}

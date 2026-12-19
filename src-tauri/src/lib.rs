//! Minimal optional Tauri desktop shell wrapper for StratHub v3.
//!
//! All trading, simulation, backtesting, and live paper-trading logic lives
//! in the headless `strathub-engine` daemon; the UI communicates over HTTP/WS.

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_log::Builder::new().build())
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

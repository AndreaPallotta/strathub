//! Hosts the installed dashboard and its paper engine on one loopback origin.

use std::error::Error;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};

use strathub_engine::{EngineConfig, EngineHandle};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};

const DESKTOP_PORT: u16 = 8766;

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn Error>> {
    let mut window = app.config().app.windows[0].clone();
    if tauri::is_dev() {
        WebviewWindowBuilder::from_config(app, &window)?.build()?;
        return Ok(());
    }

    let ui_dir = app
        .path()
        .resolve("dashboard", tauri::path::BaseDirectory::Resource)?;
    if !ui_dir.join("index.html").is_file() {
        return Err(format!("Dashboard assets missing at {}", ui_dir.display()).into());
    }

    let dataset_dir = app.path().app_data_dir()?.join("datasets");
    fs::create_dir_all(&dataset_dir)?;
    let engine = EngineHandle::with_default_strategies(EngineConfig {
        dataset_dir,
        ..EngineConfig::default()
    })?;
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, DESKTOP_PORT);
    let listener = tauri::async_runtime::block_on(tokio::net::TcpListener::bind(address))
        .map_err(|err| format!("Could not start StratHub's paper engine on {address}: {err}"))?;
    let url: tauri::Url = format!("http://{address}").parse()?;
    let origin = url.origin();
    window.url = WebviewUrl::External(url);

    let task = tauri::async_runtime::spawn(async move {
        if let Err(err) = strathub_engine::serve_desktop_on_listener(listener, engine, ui_dir).await
        {
            log::error!("Desktop paper engine stopped: {err}");
        }
    });
    app.manage(task);
    log::info!("Desktop paper engine ready on {address}");

    WebviewWindowBuilder::from_config(app, &window)?
        .on_navigation(move |target| target.origin() == origin)
        .build()?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_log::Builder::new().build())
        .setup(|app| setup(app).inspect_err(|err| log::error!("Desktop startup failed: {err}")))
        .build(tauri::generate_context!())
        .expect("error while starting StratHub");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some(task) = handle.try_state::<tauri::async_runtime::JoinHandle<()>>() {
                task.abort();
            }
        }
    });
}

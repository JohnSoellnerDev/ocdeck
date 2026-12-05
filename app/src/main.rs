//! ocdeck als eigenes Fenster mit Icon in der Menüleiste.
//!
//! Die Hülle enthält keine eigene Logik. Sie startet den Kern im selben Prozess (oder hängt
//! sich an ein schon laufendes ocdeck), zeigt dessen Oberfläche in einem Fenster und bietet
//! in der Menüleiste die Profile zum An- und Ausschalten an. Alles läuft über dieselbe
//! lokale Schnittstelle wie im Browser.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{path::PathBuf, sync::Mutex, time::Duration};

use ocdeck::runtime::{self, Runtime};
use serde_json::Value;
use tauri::{
    image::Image,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry,
};

struct Core {
    runtime: Runtime,
    /// Der Kern, falls ihn diese Hülle selbst gestartet hat. Ein fremdes ocdeck läuft beim Beenden weiter.
    own: Mutex<Option<ocdeck::Instance>>,
    tokio: tokio::runtime::Handle,
}

/// Je Profil: Kennung, Name und ob es läuft. Daraus entsteht das Menü.
type Entries = Vec<(String, String, bool)>;

async fn entries(rt: &Runtime) -> Option<Entries> {
    let (_, profiles) = runtime::request(rt, "GET", "/api/profiles").await.ok()?;
    let (_, forwards) = runtime::request(rt, "GET", "/api/forwards").await.ok()?;
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let running = |id: &str| {
        forwards.get("forwards").and_then(Value::as_array).into_iter().flatten().any(|f| {
            text(f, "profile_id") == id && !matches!(text(f, "state").as_str(), "stopped" | "failed")
        })
    };
    Some(
        profiles
            .get("profiles")?
            .as_array()?
            .iter()
            .map(|p| (text(p, "id"), text(p, "name"), running(&text(p, "id"))))
            .collect(),
    )
}

fn build_menu(app: &AppHandle, entries: &Entries) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::new(app)?;
    for (id, name, running) in entries {
        menu.append(&CheckMenuItem::with_id(app, format!("profile:{id}"), name, true, *running, None::<&str>)?)?;
    }
    if !entries.is_empty() {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }
    menu.append(&MenuItem::with_id(app, "open", "ocdeck öffnen", true, None::<&str>)?)?;
    menu.append(&MenuItem::with_id(app, "quit", "Beenden", true, None::<&str>)?)?;
    Ok(menu)
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "open" => show_window(app),
        "quit" => app.exit(0),
        other => {
            let Some(profile) = other.strip_prefix("profile:").map(str::to_string) else { return };
            let core = app.state::<Core>();
            let rt = core.runtime.clone();
            core.tokio.spawn(async move {
                let running = entries(&rt).await.into_iter().flatten().any(|e| e.0 == profile && e.2);
                let action = if running { "stop" } else { "start" };
                let _ = runtime::request(&rt, "POST", &format!("/api/profiles/{profile}/{action}")).await;
            });
        }
    }
}

/// Programme, die aus dem Finder starten, erben den PATH der Shell nicht. Die üblichen Orte für `oc` kommen dazu.
fn extend_path() {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let extra = ["/usr/local/bin", "/opt/homebrew/bin"].map(PathBuf::from).into_iter().chain(
        home.iter().flat_map(|h| [h.join("bin"), h.join(".local/bin"), h.join(".crc/bin/oc")]),
    );
    for dir in extra {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if let Ok(joined) = std::env::join_paths(dirs) {
        std::env::set_var("PATH", joined);
    }
}

fn main() {
    extend_path();
    let tokio = tokio::runtime::Runtime::new().expect("Die Laufzeit lässt sich nicht starten");
    let dir = std::env::var_os("OCDECK_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(ocdeck::default_config_dir)
        .expect("Kein Ordner für die Einstellungen gefunden");

    let started = tokio.block_on(async {
        // Läuft schon ein ocdeck (etwa durch `ocdeck up`), zeigt das Fenster einfach dieses.
        if let Some(rt) = runtime::read(&dir) {
            if runtime::alive(&rt).await {
                return Ok((rt, None));
            }
        }
        let options = ocdeck::Options {
            port: std::env::var("OCDECK_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(4780),
            oc: std::env::var("OCDECK_OC").unwrap_or_else(|_| "oc".into()),
            config_dir: dir.clone(),
        };
        let instance = ocdeck::launch(options).await?;
        let rt = runtime::read(&dir).ok_or_else(|| ocdeck::Error::io("Die Laufzeit-Datei fehlt"))?;
        Ok::<_, ocdeck::Error>((rt, Some(instance)))
    });
    let (rt, own) = match started {
        Ok(v) => v,
        Err(e) => {
            eprintln!("ocdeck: {e}");
            std::process::exit(1);
        }
    };
    let core = Core { runtime: rt.clone(), own: Mutex::new(own), tokio: tokio.handle().clone() };

    let app = tauri::Builder::default()
        .manage(core)
        .setup(move |app| {
            // `shell=app` sagt der Oberfläche, dass Links über ocdeck geöffnet werden müssen.
            let url = format!("{}&shell=app", rt.url());
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse().expect("gültige Adresse")))
                .title("ocdeck")
                .inner_size(1240.0, 800.0)
                .min_inner_size(860.0, 560.0)
                .build()?;
            // Schließen blendet das Fenster nur aus; die Forwards laufen weiter, das Icon bleibt.
            let hidden = window.clone();
            window.on_window_event(move |event| {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = hidden.hide();
                }
            });

            let handle = app.handle().clone();
            TrayIconBuilder::with_id("main")
                .icon(Image::from_bytes(include_bytes!("../icons/tray.png"))?)
                .icon_as_template(true)
                .tooltip("ocdeck")
                .menu(&build_menu(&handle, &Vec::new())?)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
                .build(app)?;

            // Das Menü folgt dem Zustand: neue Profile erscheinen, laufende bekommen ihren Haken.
            let watched = rt.clone();
            app.state::<Core>().tokio.spawn(async move {
                let mut shown: Option<Entries> = None;
                loop {
                    if let Some(now) = entries(&watched).await {
                        if shown.as_ref() != Some(&now) {
                            let (app, list) = (handle.clone(), now.clone());
                            let _ = handle.run_on_main_thread(move || {
                                if let (Ok(menu), Some(tray)) = (build_menu(&app, &list), app.tray_by_id("main")) {
                                    let _ = tray.set_menu(Some(menu));
                                }
                            });
                            shown = Some(now);
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Das Fenster lässt sich nicht öffnen");

    app.run(|app, event| match event {
        RunEvent::Exit => {
            let core = app.state::<Core>();
            let own = core.own.lock().unwrap().take();
            if let Some(instance) = own {
                core.tokio.block_on(instance.shutdown());
            }
        }
        // Klick auf das Dock-Icon holt das ausgeblendete Fenster zurück.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_window(app),
        _ => {}
    });
}

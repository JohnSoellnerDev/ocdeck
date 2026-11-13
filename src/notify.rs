//! Benachrichtigungen des Betriebssystems.
//!
//! macOS: über `osascript`. Linux: über `notify-send`, falls vorhanden.
//! `OCDECK_NOTIFY_CMD` ersetzt beides durch ein eigenes Programm (Titel und Text als Argumente).

use std::process::Stdio;

use tokio::process::Command;

pub fn send(title: &str, body: &str) {
    let mut cmd = match std::env::var("OCDECK_NOTIFY_CMD").ok().filter(|c| !c.is_empty()) {
        Some(custom) => {
            let mut c = Command::new(custom);
            c.args([title, body]);
            c
        }
        None if cfg!(target_os = "macos") => {
            // Titel und Text kommen als Argumente an, nicht als Teil des Skripts: so kann kein Text das Skript verändern.
            let mut c = Command::new("osascript");
            c.args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
                title,
                body,
            ]);
            c
        }
        None => {
            let mut c = Command::new("notify-send");
            c.args(["--app-name=ocdeck", title, body]);
            c
        }
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Ok(mut child) = cmd.spawn() {
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
}

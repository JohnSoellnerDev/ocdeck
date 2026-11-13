//! Terminal in einem Pod: `oc exec -it` an einem Pseudo-Terminal, verbunden über einen WebSocket.
//!
//! Vom Browser kommen JSON-Nachrichten (`{"t":"i","d":"..."}` für Eingaben,
//! `{"t":"r","c":80,"r":24}` für die Fenstergröße), zurück gehen die rohen Ausgabe-Bytes.

use std::{sync::Arc, time::Instant};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::oc::Oc;

/// Startet bash, wenn der Container eine hat, sonst sh.
const LOGIN: &str = "TERM=xterm-256color; export TERM; if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi";

#[derive(Deserialize)]
#[serde(tag = "t")]
enum Input {
    #[serde(rename = "i")]
    Data { d: String },
    #[serde(rename = "r")]
    Resize { c: u16, r: u16 },
}

pub fn exec_args(context: &str, namespace: &str, pod: &str, container: Option<&str>) -> Vec<String> {
    let ns = format!("--namespace={namespace}");
    let target = format!("pod/{pod}");
    let container = container.map(|c| format!("--container={c}"));
    let mut args = vec!["exec", "--stdin", "--tty", &ns, &target];
    if let Some(c) = &container {
        args.push(c);
    }
    args.extend_from_slice(&["--", "sh", "-c", LOGIN]);
    Oc::full_args(Some(context), &args)
}

pub async fn session(mut socket: WebSocket, oc: Arc<Oc>, args: Vec<String>) {
    let log_id = oc.log_start(&args);
    let started = Instant::now();
    let opened = pty_process::open().and_then(|(pty, pts)| {
        pty.resize(pty_process::Size::new(24, 80))?;
        let child = pty_process::Command::new(oc.bin()).args(&args).kill_on_drop(true).spawn(pts)?;
        Ok((pty, child))
    });
    let (pty, mut child) = match opened {
        Ok(v) => v,
        Err(e) => {
            let message = format!("Das Terminal ließ sich nicht öffnen: {e}");
            oc.log_finish(log_id, None, started.elapsed(), Some(message.clone()));
            let _ = socket.send(Message::Text(message.into())).await;
            return;
        }
    };
    let (mut reader, mut writer) = pty.into_split();
    let (mut to_browser, mut from_browser) = socket.split();
    let mut buffer = [0u8; 8192];
    loop {
        tokio::select! {
            read = reader.read(&mut buffer) => match read {
                // Linux meldet das Ende des Terminals als Fehler, macOS als 0 Bytes.
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to_browser.send(Message::Binary(buffer[..n].to_vec().into())).await.is_err() {
                        break;
                    }
                }
            },
            message = from_browser.next() => match message {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Input>(&text) {
                    Ok(Input::Data { d }) => {
                        if writer.write_all(d.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Ok(Input::Resize { c, r }) => {
                        let _ = writer.resize(pty_process::Size::new(r.clamp(2, 500), c.clamp(2, 1000)));
                    }
                    Err(_) => {}
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            _ = child.wait() => break,
        }
    }
    let _ = child.kill().await;
    oc.log_finish(log_id, None, started.elapsed(), None);
    let _ = to_browser.send(Message::Close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exec_command_targets_one_container() {
        let args = exec_args("dev", "payments-dev", "payment-api-1", Some("app"));
        assert_eq!(&args[..7], ["--context=dev", "exec", "--stdin", "--tty", "--namespace=payments-dev", "pod/payment-api-1", "--container=app"]);
        assert_eq!(&args[7..10], ["--", "sh", "-c"]);
        let plain = exec_args("dev", "payments-dev", "payment-api-1", None);
        assert_eq!(plain[6], "--");
    }

    #[test]
    fn browser_messages_are_understood() {
        assert!(matches!(serde_json::from_str::<Input>(r#"{"t":"i","d":"ls\r"}"#), Ok(Input::Data { d }) if d == "ls\r"));
        assert!(matches!(serde_json::from_str::<Input>(r#"{"t":"r","c":120,"r":40}"#), Ok(Input::Resize { c: 120, r: 40 })));
        assert!(serde_json::from_str::<Input>(r#"{"t":"x"}"#).is_err());
    }
}

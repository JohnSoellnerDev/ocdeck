//! Terminal in einem Pod: `oc exec -it` an einem Pseudo-Terminal, verbunden über einen WebSocket.
//!
//! Vom Browser kommen JSON-Nachrichten (`{"t":"i","d":"..."}` für Eingaben,
//! `{"t":"r","c":80,"r":24}` für die Fenstergröße), zurück gehen die rohen Ausgabe-Bytes.
//!
//! Das Pseudo-Terminal kommt auf Unix von `pty-process` und läuft direkt mit tokio. Auf Windows
//! ist es ConPTY über `portable-pty`; dort blockieren Lesen, Schreiben und Warten, deshalb laufen
//! sie in eigenen Threads. Nach außen sehen beide gleich aus.

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::oc::Oc;

#[cfg(unix)]
use unix_pty as pty;
#[cfg(windows)]
use threaded_pty as pty;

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
    let mut entry = oc.log_start(&args);
    let (mut reader, mut writer, mut child) = match pty::open(oc.bin(), &args) {
        Ok(v) => v,
        Err(e) => {
            let message = format!("Das Terminal ließ sich nicht öffnen: {e}");
            entry.finish(None, Some(message.clone()));
            let _ = socket.send(Message::Text(message.into())).await;
            return;
        }
    };
    let (mut to_browser, mut from_browser) = socket.split();
    loop {
        tokio::select! {
            output = reader.next() => match output {
                Some(bytes) => {
                    if to_browser.send(Message::Binary(bytes.into())).await.is_err() {
                        break;
                    }
                }
                None => break,
            },
            message = from_browser.next() => match message {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Input>(&text) {
                    Ok(Input::Data { d }) => {
                        if writer.write(d.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    // Die Größe kommt vom Browser; mehr Zeilen oder Spalten hat kein echtes Fenster.
                    Ok(Input::Resize { c, r }) => writer.resize(r.clamp(2, 500), c.clamp(2, 1000)),
                    Err(_) => {}
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            _ = child.wait() => break,
        }
    }
    child.kill().await;
    entry.finish(None, None);
    let _ = to_browser.send(Message::Close(None)).await;
}

#[cfg(unix)]
mod unix_pty {
    use std::io;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub struct Reader {
        pty: pty_process::OwnedReadPty,
        buffer: Box<[u8; 8192]>,
    }

    pub struct Writer(pty_process::OwnedWritePty);

    pub struct Child(tokio::process::Child);

    /// Startet das Programm an einem neuen Pseudo-Terminal mit 80×24 Zeichen.
    pub fn open(bin: &str, args: &[String]) -> Result<(Reader, Writer, Child), String> {
        let start = || -> pty_process::Result<_> {
            let (pty, pts) = pty_process::open()?;
            pty.resize(pty_process::Size::new(24, 80))?;
            let child = pty_process::Command::new(bin).args(args).kill_on_drop(true).spawn(pts)?;
            Ok((pty, child))
        };
        let (pty, child) = start().map_err(|e| e.to_string())?;
        let (reader, writer) = pty.into_split();
        Ok((Reader { pty: reader, buffer: Box::new([0; 8192]) }, Writer(writer), Child(child)))
    }

    impl Reader {
        /// Die nächste Ausgabe; `None`, sobald das Terminal zu ist.
        pub async fn next(&mut self) -> Option<Vec<u8>> {
            match self.pty.read(&mut self.buffer[..]).await {
                // Linux meldet das Ende des Terminals als Fehler, macOS als 0 Bytes.
                Ok(0) | Err(_) => None,
                Ok(n) => Some(self.buffer[..n].to_vec()),
            }
        }
    }

    impl Writer {
        pub async fn write(&mut self, data: &[u8]) -> io::Result<()> {
            self.0.write_all(data).await
        }

        pub fn resize(&self, rows: u16, cols: u16) {
            let _ = self.0.resize(pty_process::Size::new(rows, cols));
        }
    }

    impl Child {
        pub async fn wait(&mut self) {
            let _ = self.0.wait().await;
        }

        pub async fn kill(&mut self) {
            let _ = self.0.kill().await;
        }
    }
}

/// Windows: ConPTY über `portable-pty`. Lesen, Schreiben und Warten blockieren, also bekommt jedes
/// einen eigenen Thread, der über Kanäle mit tokio spricht. Es sind bewusst einfache Threads und
/// nicht `spawn_blocking`: tokio wartet beim Beenden auf seine blockierenden Aufgaben, und ein
/// hängendes Lesen soll das Programmende nicht aufhalten.
///
/// Auf Unix wird dieser Weg nur für die Tests gebaut, mit dem Unix-Terminal von `portable-pty`.
#[cfg(any(windows, test))]
mod threaded_pty {
    use std::{
        io::{self, Read, Write},
        thread,
    };

    use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
    use tokio::sync::{mpsc, oneshot};

    pub struct Reader(mpsc::Receiver<Vec<u8>>);

    pub struct Writer {
        input: mpsc::UnboundedSender<Vec<u8>>,
        /// Die Pseudo-Konsole, für die Größe; `Option`, damit `Drop` sie in einem eigenen Thread
        /// schließen kann.
        master: Option<Box<dyn MasterPty + Send>>,
    }

    pub struct Child {
        killer: Box<dyn ChildKiller + Send + Sync>,
        /// Meldet sich, sobald das Programm beendet ist; danach `None`.
        exited: Option<oneshot::Receiver<()>>,
    }

    fn size(rows: u16, cols: u16) -> PtySize {
        PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
    }

    /// Fehler von portable-pty samt ihren Ursachen.
    fn text(e: impl std::fmt::Display) -> String {
        format!("{e:#}")
    }

    /// Startet das Programm an einem neuen Pseudo-Terminal mit 80×24 Zeichen.
    pub fn open(bin: &str, args: &[String]) -> Result<(Reader, Writer, Child), String> {
        let pair = native_pty_system().openpty(size(24, 80)).map_err(text)?;
        let mut cmd = CommandBuilder::new(bin);
        cmd.args(args);
        let mut child = pair.slave.spawn_command(cmd).map_err(text)?;
        // Das Programm hat seine Seite jetzt; die eigene Kopie hielte die Konsole sonst offen.
        drop(pair.slave);
        let killer = child.clone_killer();
        let source = pair.master.try_clone_reader().map_err(text)?;
        let sink = pair.master.take_writer().map_err(text)?;

        let (output, received) = mpsc::channel(64);
        thread::spawn(move || read_all(source, output));
        let (input, to_write) = mpsc::unbounded_channel();
        thread::spawn(move || write_all(sink, to_write));
        let (exit, exited) = oneshot::channel();
        thread::spawn(move || {
            let _ = child.wait();
            let _ = exit.send(());
        });
        Ok((Reader(received), Writer { input, master: Some(pair.master) }, Child { killer, exited: Some(exited) }))
    }

    fn read_all(mut source: Box<dyn Read + Send>, output: mpsc::Sender<Vec<u8>>) {
        let mut buffer = [0u8; 8192];
        let mut output = Some(output);
        loop {
            match source.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    // Hört niemand mehr zu, wird trotzdem bis zum Ende gelesen: ConPTY schließt erst,
                    // wenn seine Ausgabe abgeholt ist.
                    if output.as_ref().is_some_and(|o| o.blocking_send(buffer[..n].to_vec()).is_err()) {
                        output = None;
                    }
                }
            }
        }
    }

    fn write_all(mut sink: Box<dyn Write + Send>, mut to_write: mpsc::UnboundedReceiver<Vec<u8>>) {
        while let Some(data) = to_write.blocking_recv() {
            if sink.write_all(&data).and_then(|()| sink.flush()).is_err() {
                return;
            }
        }
    }

    impl Reader {
        /// Die nächste Ausgabe; `None`, sobald das Terminal zu ist.
        pub async fn next(&mut self) -> Option<Vec<u8>> {
            self.0.recv().await
        }
    }

    impl Writer {
        pub async fn write(&mut self, data: &[u8]) -> io::Result<()> {
            self.input.send(data.to_vec()).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Terminal ist geschlossen"))
        }

        pub fn resize(&self, rows: u16, cols: u16) {
            if let Some(master) = &self.master {
                let _ = master.resize(size(rows, cols));
            }
        }
    }

    impl Drop for Writer {
        fn drop(&mut self) {
            // Schließt die Pseudo-Konsole. Das kann warten, bis ihre letzte Ausgabe gelesen ist,
            // deshalb nicht hier im Thread von tokio.
            if let Some(master) = self.master.take() {
                thread::spawn(move || drop(master));
            }
        }
    }

    impl Child {
        pub async fn wait(&mut self) {
            if let Some(exited) = &mut self.exited {
                let _ = exited.await;
                self.exited = None;
            }
        }

        pub async fn kill(&mut self) {
            self.kill_if_running();
        }

        fn kill_if_running(&mut self) {
            let running = match &mut self.exited {
                Some(exited) => matches!(exited.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
                None => false,
            };
            if running {
                let _ = self.killer.kill();
            } else {
                self.exited = None;
            }
        }
    }

    impl Drop for Child {
        /// Wie `kill_on_drop` auf Unix: Endet die Sitzung unerwartet, endet auch `oc`.
        fn drop(&mut self) {
            self.kill_if_running();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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

    /// Liest, bis `wanted` in der Ausgabe steht. Fragt das Terminal nach der Cursorposition (ConPTY
    /// tut das beim Start), antwortet der Test darauf wie xterm.js im Browser.
    async fn read_until(reader: &mut threaded_pty::Reader, writer: &mut threaded_pty::Writer, wanted: &str) {
        let mut seen = String::new();
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(bytes) = reader.next().await {
                let chunk = String::from_utf8_lossy(&bytes);
                for _ in 0..chunk.matches("\x1b[6n").count() {
                    writer.write(b"\x1b[1;1R").await.unwrap();
                }
                seen.push_str(&chunk);
                if seen.contains(wanted) {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(found, Ok(true), "„{wanted}“ kam nicht, nur: {seen:?}");
    }

    /// Eine Shell für den Test und eine Eingabe, deren Ausgabe sich vom Echo der Eingabe unterscheidet.
    struct Probe {
        program: &'static str,
        args: &'static [&'static str],
        input: &'static [u8],
        output: &'static str,
    }

    // Unix: das Unix-Terminal von portable-pty mit `sh`. Windows: derselbe Ablauf mit ConPTY und `cmd`.
    #[cfg(unix)]
    const PROBE: Probe = Probe { program: "sh", args: &[], input: b"echo ocdeck-$((6*7))\r", output: "ocdeck-42" };
    #[cfg(windows)]
    const PROBE: Probe = Probe { program: "cmd.exe", args: &["/D"], input: b"echo ocdeck-%OS%\r", output: "ocdeck-Windows_NT" };

    /// Ein Programm, das läuft, bis es beendet wird. Auf Unix beendet portable-pty nur mit SIGHUP,
    /// und eine Shell an der Eingabe verpasst das, wenn es sie auf dem Weg dorthin trifft. Deshalb
    /// läuft dort ein Programm, das Signale nicht selbst behandelt.
    #[cfg(unix)]
    const RUNNING: Probe = Probe { program: "sh", args: &["-c", "echo ocdeck-$((6*7)); exec sleep 60"], input: b"", output: "ocdeck-42" };
    #[cfg(windows)]
    const RUNNING: Probe = PROBE;

    fn start(probe: &Probe) -> (threaded_pty::Reader, threaded_pty::Writer, threaded_pty::Child) {
        let args: Vec<String> = probe.args.iter().map(|a| a.to_string()).collect();
        threaded_pty::open(probe.program, &args).expect("Terminal öffnet sich")
    }

    #[tokio::test]
    async fn the_threaded_terminal_carries_input_output_and_its_end() {
        let (mut reader, mut writer, mut child) = start(&PROBE);
        writer.resize(30, 100);
        writer.write(PROBE.input).await.unwrap();
        read_until(&mut reader, &mut writer, PROBE.output).await;
        writer.write(b"exit\r").await.unwrap();
        tokio::time::timeout(Duration::from_secs(20), child.wait()).await.expect("die Shell endet nach exit");
        // Spätestens mit dem Schließen des Terminals endet die Ausgabe (ConPTY hält sie bis dahin offen).
        drop(writer);
        let ended = tokio::time::timeout(Duration::from_secs(20), async { while reader.next().await.is_some() {} }).await;
        assert!(ended.is_ok(), "die Ausgabe endet, wenn das Terminal geschlossen ist");
    }

    #[tokio::test]
    async fn the_threaded_terminal_stops_a_running_program() {
        let (mut reader, mut writer, mut child) = start(&RUNNING);
        writer.write(RUNNING.input).await.unwrap();
        read_until(&mut reader, &mut writer, RUNNING.output).await;
        child.kill().await;
        tokio::time::timeout(Duration::from_secs(20), child.wait()).await.expect("das Programm endet nach kill");
    }
}

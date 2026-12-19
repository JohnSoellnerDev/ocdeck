use std::time::Duration;

use super::*;

#[test]
fn browser_messages_are_understood() {
    assert!(matches!(serde_json::from_str::<Input>(r#"{"t":"i","d":"ls\r"}"#), Ok(Input::Data { d }) if d == "ls\r"));
    assert!(matches!(serde_json::from_str::<Input>(r#"{"t":"r","c":120,"r":40}"#), Ok(Input::Resize { c: 120, r: 40 })));
    assert!(serde_json::from_str::<Input>(r#"{"t":"x"}"#).is_err());
}

/// Reads until `wanted` is in the output. If the terminal asks for the cursor position (ConPTY
/// does that on start), the test answers like xterm.js in the browser.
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
    assert_eq!(found, Ok(true), "“{wanted}” did not come, only {seen:?}");
}

/// A shell for the test and an input whose output differs from the echo of the input.
struct Probe {
    program: &'static str,
    args: &'static [&'static str],
    input: &'static [u8],
    output: &'static str,
}

// Unix uses the Unix terminal of portable-pty with `sh`. Windows runs the same steps with ConPTY and `cmd`.
#[cfg(unix)]
const PROBE: Probe = Probe { program: "sh", args: &[], input: b"echo ocdeck-$((6*7))\r", output: "ocdeck-42" };
#[cfg(windows)]
const PROBE: Probe = Probe { program: "cmd.exe", args: &["/D"], input: b"echo ocdeck-%OS%\r", output: "ocdeck-Windows_NT" };

/// A program that runs until it is stopped. On Unix, portable-pty only stops with SIGHUP, and a
/// shell at the prompt misses it if it arrives on the way there. So a program runs there that
/// doesn't handle signals itself.
#[cfg(unix)]
const RUNNING: Probe = Probe { program: "sh", args: &["-c", "echo ocdeck-$((6*7)); exec sleep 60"], input: b"", output: "ocdeck-42" };
#[cfg(windows)]
const RUNNING: Probe = PROBE;

fn start(probe: &Probe) -> (threaded_pty::Reader, threaded_pty::Writer, threaded_pty::Child) {
    let args: Vec<String> = probe.args.iter().map(|a| a.to_string()).collect();
    threaded_pty::open(probe.program, &args).expect("terminal opens")
}

#[tokio::test]
async fn the_threaded_terminal_carries_input_output_and_its_end() {
    let (mut reader, mut writer, mut child) = start(&PROBE);
    writer.resize(30, 100);
    writer.write(PROBE.input).await.unwrap();
    read_until(&mut reader, &mut writer, PROBE.output).await;
    writer.write(b"exit\r").await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), child.wait()).await.expect("the shell ends after exit");
    // The output ends at the latest when the terminal closes (ConPTY keeps it open until then).
    drop(writer);
    let ended = tokio::time::timeout(Duration::from_secs(20), async { while reader.next().await.is_some() {} }).await;
    assert!(ended.is_ok(), "the output ends when the terminal is closed");
}

#[tokio::test]
async fn the_threaded_terminal_stops_a_running_program() {
    let (mut reader, mut writer, mut child) = start(&RUNNING);
    writer.write(RUNNING.input).await.unwrap();
    read_until(&mut reader, &mut writer, RUNNING.output).await;
    child.kill().await;
    tokio::time::timeout(Duration::from_secs(20), child.wait()).await.expect("the program ends after kill");
}

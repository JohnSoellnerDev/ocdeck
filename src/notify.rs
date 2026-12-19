//! Notifications of the operating system.
//!
//! macOS uses `osascript`. Linux uses `notify-send` if it is there. Windows shows a toast through
//! PowerShell, which appears under the name “Windows PowerShell”. If PowerShell is blocked, no
//! notification comes, without an error.
//! `OCDECK_NOTIFY_CMD` replaces all that with a program of your own (title and text as arguments).

use std::process::Stdio;

use tokio::process::Command;

/// Shows a toast. Title and text come in through environment variables and are only inserted as
/// text, so no text can change the script.
#[cfg(windows)]
const TOAST: &str = r#"$ErrorActionPreference = 'Stop'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
$xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$text = $xml.GetElementsByTagName('text')
[void]$text.Item(0).AppendChild($xml.CreateTextNode($env:OCDECK_NOTIFY_TITLE))
[void]$text.Item(1).AppendChild($xml.CreateTextNode($env:OCDECK_NOTIFY_BODY))
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($xml))
"#;

#[expect(clippy::disallowed_methods, reason = "starts the notification command the user set")]
pub fn send(title: &str, body: &str) {
    let mut cmd = match std::env::var("OCDECK_NOTIFY_CMD").ok().filter(|c| !c.is_empty()) {
        Some(custom) => {
            let mut c = Command::new(custom);
            c.args([title, body]);
            c
        }
        None => system_command(title, body),
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    crate::oc::hide_window(&mut cmd);
    if let Ok(mut child) = cmd.spawn() {
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
}

#[cfg(target_os = "macos")]
#[expect(clippy::disallowed_methods, reason = "starts the system's notification tool")]
fn system_command(title: &str, body: &str) -> Command {
    // Title and text arrive as arguments, not as part of the script, so no text can change the script.
    let mut c = Command::new("osascript");
    c.args(["-e", "on run argv", "-e", "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run", title, body]);
    c
}

#[cfg(windows)]
#[expect(clippy::disallowed_methods, reason = "starts the system's notification tool")]
fn system_command(title: &str, body: &str) -> Command {
    let mut c = Command::new("powershell.exe");
    c.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded(TOAST)])
        .env("OCDECK_NOTIFY_TITLE", title)
        .env("OCDECK_NOTIFY_BODY", body);
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
#[expect(clippy::disallowed_methods, reason = "starts the system's notification tool")]
fn system_command(title: &str, body: &str) -> Command {
    let mut c = Command::new("notify-send");
    c.args(["--app-name=ocdeck", title, body]);
    c
}

/// A script for `powershell -EncodedCommand`, as UTF-16LE and then Base64. That way it arrives
/// unchanged, whatever quotes are in it.
#[cfg(any(windows, test))]
fn encoded(script: &str) -> String {
    use base64::Engine;
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_for_powershell_are_utf16_and_base64() {
        // PowerShell computes the same with [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('dir "ä"'))
        assert_eq!(encoded("dir \"ä\""), "ZABpAHIAIAAiAOQAIgA=");
    }
}

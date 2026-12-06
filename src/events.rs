//! Ereignisse, die der Kern an die Oberfläche meldet (per Server-Sent Events).

use serde::Serialize;

use crate::{forward::ForwardStatus, oc::CommandRecord};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// Ein `oc`-Befehl wurde gestartet oder ist fertig.
    Command(CommandRecord),
    /// Der Zustand eines Port-Forwards hat sich geändert.
    Forward(ForwardStatus),
    /// Profile wurden geändert; die Oberfläche lädt sie neu.
    Profiles,
    /// Einstellungen wurden geändert.
    Settings,
    /// Eine Debug-Sitzung hat sich geändert, etwa weil sich die IDE verbunden hat.
    Debug,
    /// Ein lokaler Start hat sich geändert, etwa weil die App auf dem Rechner jetzt antwortet.
    Local,
    /// Kurzer Hinweis für den Nutzer, z. B. dass ein Forward dauerhaft unterbrochen ist.
    Notice { text: String, problem: bool },
    /// Die Oberfläche war zu langsam und hat Ereignisse verpasst; sie lädt alles neu. Das geht nicht
    /// an alle, sondern nur an die eine Verbindung, die zurückgefallen ist (siehe `server`).
    Resync,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_without_data_carry_only_their_type() {
        assert_eq!(serde_json::to_string(&Event::Resync).unwrap(), r#"{"type":"resync"}"#);
    }
}

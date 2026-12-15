//! Events the core reports to the UI (through server-sent events).

use serde::Serialize;

use crate::{forward::ForwardStatus, oc::CommandRecord};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// An `oc` command started or finished.
    Command(CommandRecord),
    /// The state of a port forward changed.
    Forward(ForwardStatus),
    /// Profiles changed. The UI reloads them.
    Profiles,
    /// Settings changed.
    Settings,
    /// A debug session changed, for example because the IDE connected.
    Debug,
    /// A local run changed, for example because the app on the machine now answers.
    Local,
    /// A problem the user should hear about, for example that a forward is down for good.
    Notice { text: String },
    /// The UI was too slow and missed events, so it reloads everything. This goes only to the one
    /// connection that fell behind, not to all (see `server`).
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

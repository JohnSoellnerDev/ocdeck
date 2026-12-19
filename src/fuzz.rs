//! Entry points for the fuzz targets in `fuzz/`. Each one feeds bytes into the code that reads what
//! comes from outside: answers from pods, output of commands in pods, and JSON and annotations from
//! the cluster. None of it may panic, whatever it gets.
//!
//! The module is part of the normal build so that clippy and the tests see it. The test at the end
//! runs every input in `fuzz/seeds/` and `fuzz/regressions/` through its target, so an input that once
//! broke the code stays a test.

use serde_json::Value;

use crate::{
    actuator, cluster, debug, files, forward, http, intellij,
    kube::WorkloadKind,
    logs,
    rework::{self, Remembered},
    takeover,
};

/// The targets by name. The name is also the file name in `fuzz/fuzz_targets/` and the folder in
/// `fuzz/seeds/`.
pub const TARGETS: [(&str, fn(&[u8])); 5] = [
    ("http_response", http_response),
    ("pod_files", pod_files),
    ("pod_output", pod_output),
    ("cluster_json", cluster_json),
    ("annotations", annotations),
];

/// An HTTP answer from a pod, through a port forward.
pub fn http_response(data: &[u8]) {
    let _ = http::parse_response(data);
}

/// The output of the scripts that list and read files in a container.
pub fn pod_files(data: &[u8]) {
    let content = files::parse_content("/x", data);
    assert!(content.text.is_none() || !(content.binary || content.too_large), "{content:?}");
    let text = String::from_utf8_lossy(data);
    let _ = files::parse_listing(&text);
    for line in text.lines() {
        let _ = files::parse_stat(line);
        let _ = files::parse_plain(line);
        let _ = files::split_stat(line);
    }
}

/// Text from commands and endpoints in a pod, and from programs on this machine.
pub fn pod_output(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let _ = forward::supervisor::outside::parse_probe(&text);
    let _ = actuator::parse_loggers(&text);
    let _ = actuator::parse_exposure(&text);
    let _ = intellij::parse_recent(&text, "/home/u");
    #[cfg(not(windows))]
    let _ = crate::ports::parse_lsof(&text);
    for line in text.lines() {
        let _ = logs::parse_line(line, "pod");
    }
}

/// JSON that `oc get` returns, read as each kind of object.
pub fn cluster_json(data: &[u8]) {
    let Ok(v) = serde_json::from_slice::<Value>(data) else { return };
    let _ = cluster::parse_contexts(&v);
    let _ = cluster::parse_namespaces(&v);
    for kind in WorkloadKind::ALL {
        let _ = cluster::parse_workloads(&v, kind);
    }
    let _ = cluster::pods::parse_pods(&v);
    let events = cluster::pods::parse_events(&v);
    let _ = cluster::config::parse_configmaps(&v);
    let _ = cluster::config::parse_secrets(&v);
    let _ = cluster::network::parse_services(&v);
    let _ = cluster::network::parse_routes(&v);
    // The same input as one object, and each entry of its list.
    let entries = v.get("items").and_then(Value::as_array).into_iter().flatten();
    for object in std::iter::once(&v).chain(entries) {
        let _ = cluster::pods::pod_detail(object);
        let _ = cluster::diagnose::pod(object, &events);
        let _ = cluster::diagnose::workload(object);
        let _ = rework::redirect_owner(object);
        let _ = debug::is_active(object);
        let _ = actuator::exposed(object);
        let _ = takeover::Before::of(object);
    }
}

/// The text of ocdeck's annotations on a workload. Others can change it, so it can be anything.
/// What ocdeck reads from it, it writes back the same way.
pub fn annotations(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else { return };
    reads_back::<actuator::Before>(text);
    reads_back::<debug::Before>(text);
    reads_back::<takeover::Before>(text);
}

fn reads_back<T: Remembered + PartialEq + std::fmt::Debug>(text: &str) {
    if let Some(state) = T::decode(text) {
        assert_eq!(T::decode(&state.encode()), Some(state), "{text:?}");
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::TARGETS;

    /// Every committed input still goes through its target. A target without inputs is a mistake.
    #[test]
    fn committed_inputs_pass() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz");
        for (name, target) in TARGETS {
            assert!(root.join("fuzz_targets").join(format!("{name}.rs")).is_file(), "fuzz/fuzz_targets/{name}.rs is missing");
            let mut count = 0;
            for folder in ["seeds", "regressions"] {
                let Ok(entries) = std::fs::read_dir(root.join(folder).join(name)) else { continue };
                for entry in entries {
                    let path = entry.unwrap().path();
                    let data = std::fs::read(&path).unwrap();
                    let outcome = std::panic::catch_unwind(|| target(&data));
                    assert!(outcome.is_ok(), "{} breaks the target {name}", path.display());
                    count += 1;
                }
            }
            assert!(count > 0, "fuzz/seeds/{name}/ has no inputs");
        }
    }
}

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

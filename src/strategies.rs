//! Input generators for the property tests in tests/property/. They generate text, shell characters,
//! paths with unusual components and JSON.

use proptest::{prelude::*, test_runner::FileFailurePersistence};
use serde_json::Value;

/// The default looks for lib.rs above the test file. Our tests live outside src/, so give
/// each module a fixed regression file and keep the case count from PROPTEST_CASES.
pub fn config(regressions: &'static str) -> ProptestConfig {
    ProptestConfig::with_failure_persistence(FileFailurePersistence::Direct(regressions))
}

/// Characters with a meaning in a POSIX shell, and white space. A value that goes into a command
/// line or a script must not contain them.
pub const SHELL_SPECIAL: &str = " \t\n\r\"'`$\\;&|<>(){}[]*?!~#";

/// Any text, weighted toward what matters for names, paths and commands.
pub fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<String>(),
        // Printable ASCII and line breaks.
        "[ -~\t\n]{0,40}",
        // The characters of names, hosts and paths.
        "[a-zA-Z0-9.:/_-]{0,40}",
        // Looks like an option.
        "-[a-z0-9.=-]{0,20}",
    ]
}

/// Paths built from parts that are easy to get wrong: empty parts, `.`, `..` and odd characters.
pub fn path() -> impl Strategy<Value = String> {
    let part = prop_oneof!["[a-z]{1,5}", Just(String::new()), Just(".".to_string()), Just("..".to_string()), "[ -~]{1,5}", any::<String>()];
    prop_oneof![prop::collection::vec(part, 0..5).prop_map(|parts| format!("/{}", parts.join("/"))), text()]
}

/// JSON a few levels deep. Numbers are whole, because only those come back exactly.
pub fn json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<String>().prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map("[a-zA-Z$]{1,8}", inner, 0..4).prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

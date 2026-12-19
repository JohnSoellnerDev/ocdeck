use proptest::prelude::*;

use super::*;

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/logs.txt"))]

    #[test]
    fn any_line_can_be_read(raw in any::<String>()) {
        let _ = parse_line(&raw, "pod");
    }

    /// A line of `oc logs --prefix --timestamps` splits into pod, container, time and text.
    #[test]
    fn prefixed_lines_split_into_their_parts(pod in "[a-z0-9-]{1,20}", container in "[a-z0-9-]{1,20}", text in "[^\n]{0,40}") {
        let time = "2026-11-13T11:40:57.392192312Z";
        let line = parse_line(&format!("[pod/{pod}/{container}] {time} {text}"), "other");
        prop_assert_eq!((line.pod, line.container, line.time.as_deref(), line.text), (pod, container, Some(time), text));
    }
}

use proptest::prelude::*;

use super::*;
use crate::strategies::{text, SHELL_SPECIAL};

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/kube/names.txt"))]

    /// An accepted name stays one plain word for `oc` and for a shell. It can't turn into an
    /// option, a second argument or a path.
    #[test]
    fn accepted_names_are_plain_words(s in text()) {
        for valid in [valid_resource_name, valid_namespace] {
            if valid(&s) {
                prop_assert!(!s.is_empty() && !s.starts_with('-') && s != "." && s != "..", "{s:?}");
                prop_assert!(!s.contains(|c: char| SHELL_SPECIAL.contains(c) || c == '/' || c.is_control()), "{s:?}");
                prop_assert!(s.is_ascii() && s == s.to_ascii_lowercase(), "{s:?}");
            }
        }
        if valid_namespace(&s) {
            prop_assert!(s.len() <= 63 && !s.contains('.'), "{s:?}");
        }
    }

    /// Context names can hold almost anything, but never become an option or two words.
    #[test]
    fn accepted_contexts_are_one_argument(s in text()) {
        if valid_context(&s) {
            prop_assert!(!s.is_empty() && !s.starts_with('-'), "{s:?}");
            prop_assert!(!s.contains(|c: char| c.is_whitespace() || c.is_control()), "{s:?}");
        }
    }

    /// Every name the cluster hands out is accepted.
    #[test]
    fn names_from_the_cluster_are_accepted(
        label in "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?",
        dotted in "[a-z0-9]([a-z0-9.-]{0,200}[a-z0-9])?",
    ) {
        prop_assert!(valid_namespace(&label) && valid_resource_name(&label) && valid_context(&label), "{label}");
        prop_assert!(valid_resource_name(&dotted), "{dotted}");
    }

    /// A forward target carries a name only if it is valid, whatever the text was.
    #[test]
    fn forward_targets_carry_valid_names(
        kind in "(svc|service|pod|deploy|deployment|sts|statefulset|dc|deploymentconfig|secret|x)",
        name in text(),
    ) {
        let target = format!("{kind}/{name}");
        match ForwardTarget::parse(&target) {
            Some(ForwardTarget::Service(n) | ForwardTarget::Pod(n) | ForwardTarget::Workload(_, n)) => {
                prop_assert!(valid_resource_name(n) && n == name, "{target:?}");
            }
            None => prop_assert!(!valid_resource_name(&name) || kind == "secret" || kind == "x", "{target:?}"),
        }
    }
}

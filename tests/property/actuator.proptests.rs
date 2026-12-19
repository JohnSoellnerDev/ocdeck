use proptest::prelude::*;

use super::*;
use crate::strategies::text;

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/actuator.txt"))]

    /// The logger name becomes one segment of the URL path `/loggers/NAME`. An accepted name
    /// can't leave that segment or start a query.
    #[test]
    fn accepted_loggers_stay_one_path_segment(s in text()) {
        if valid_logger(&s) {
            prop_assert!(!s.is_empty(), "{s:?}");
            prop_assert!(!s.contains(|c: char| "/?#%\\".contains(c) || c.is_whitespace() || c.is_control() || !c.is_ascii()), "{s:?}");
        }
    }

    /// Java class and package names are accepted, also with `$` for nested classes.
    #[test]
    fn java_names_are_accepted(name in "[A-Za-z_$][A-Za-z0-9_$]{0,12}(\\.[A-Za-z_$][A-Za-z0-9_$]{0,12}){0,5}") {
        prop_assert!(valid_logger(&name), "{name}");
    }

    /// The variable from before the exposure reads back the same from its annotation.
    #[test]
    fn the_remembered_variable_reads_back_the_same(value in proptest::option::of(".+")) {
        let before = Before(value);
        prop_assert_eq!(Before::decode(&before.encode()), Some(before));
    }
}

use proptest::prelude::*;

use super::*;
use crate::strategies::json;

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/debug/debug.txt"))]

    /// The state from before debugging reads back the same from its annotation.
    #[test]
    fn the_remembered_state_reads_back_the_same(
        container in "[a-z0-9-]{1,20}",
        replicas in proptest::option::of(any::<u64>()),
        probes in prop::collection::btree_map(prop::sample::select(PROBES.to_vec()).prop_map(String::from), json(), 0..3),
    ) {
        let before = Before { container, replicas, probes };
        prop_assert_eq!(Before::decode(&before.encode()), Some(before));
    }
}

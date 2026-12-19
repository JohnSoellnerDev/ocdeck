use proptest::prelude::*;

use super::*;
use crate::strategies::json;

prop_compose! {
    fn relay()(
        ports in prop::collection::vec(any::<u16>(), 0..4),
        ready in any::<u16>(),
        tunnel in any::<u16>(),
        health in any::<u16>(),
        env in prop::collection::vec(json(), 0..3),
        replaced in prop::collection::btree_map(prop::sample::select(REPLACED.to_vec()).prop_map(String::from), json(), 0..3),
    ) -> Relay {
        Relay { ports, ready, tunnel, health, env, replaced }
    }
}

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/takeover/takeover.txt"))]

    /// The state from before the redirect reads back the same from its annotation. A relay
    /// without ports reads back as none, which every version of ocdeck does.
    #[test]
    fn the_remembered_state_reads_back_the_same(
        container in "[a-z0-9-]{1,20}",
        user in any::<String>(),
        since in any::<u64>(),
        replicas in proptest::option::of(any::<u64>()),
        relay in proptest::option::of(relay()),
    ) {
        let before = Before { container, user, since, replicas, relay };
        let expected = Before { relay: before.relay.clone().filter(|r| !r.ports.is_empty()), ..before.clone() };
        prop_assert_eq!(Before::decode(&before.encode()), Some(expected));
    }
}

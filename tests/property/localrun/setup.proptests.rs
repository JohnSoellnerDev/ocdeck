use std::path::{Component, Path};

use proptest::prelude::*;

use super::*;
use crate::strategies::{text, SHELL_SPECIAL};

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/localrun/setup.txt"))]

    /// The ID becomes a file name, a folder name and part of a run configuration. An accepted ID
    /// is one plain name.
    #[test]
    fn accepted_ids_are_one_file_name(id in text()) {
        if valid_id(&id) {
            let mut parts = Path::new(&id).components();
            prop_assert!(matches!(parts.next(), Some(Component::Normal(n)) if n == id.as_str()), "{id:?}");
            prop_assert!(parts.next().is_none(), "{id:?}");
            prop_assert!(!id.contains(|c: char| SHELL_SPECIAL.contains(c) || "<>&\"".contains(c)), "{id:?}");
        }
    }

    /// Every workload gets an ID that ocdeck accepts, however long its name is.
    #[test]
    fn every_workload_gets_a_valid_id(
        name in "[a-z0-9]([a-z0-9.-]{0,250}[a-z0-9])?",
        namespace in "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?",
        taken in prop::collection::vec(0..3usize, 0..3),
    ) {
        let w = WorkloadRef::new("dev", &namespace, &format!("deployment/{name}")).unwrap();
        let mut setups = BTreeMap::new();
        for _ in taken {
            let id = new_id(&setups, &w);
            prop_assert!(valid_id(&id), "{id:?} for {name:?}");
            let other = WorkloadRef::new("other", &namespace, &format!("deployment/{name}")).unwrap();
            setups.insert(id, tests::setup(other));
        }
        let id = new_id(&setups, &w);
        prop_assert!(valid_id(&id), "{id:?} for {name:?}");
        prop_assert!(!setups.contains_key(&id), "{id:?} is taken");
    }
}

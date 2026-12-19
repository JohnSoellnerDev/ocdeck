use proptest::prelude::*;

use super::*;
use crate::strategies::path;

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/local/paths.txt"))]

    /// A file copied from the pod lands inside the files folder of the local run, never next to
    /// it or above it. `\` and `:` stay out, so this also holds on Windows.
    #[cfg(unix)]
    #[test]
    fn safe_paths_stay_in_the_folder(p in path()) {
        use std::path::{Component, Path, PathBuf};
        if safe_path(&p) {
            let inner = Path::new(&p[1..]);
            prop_assert!(inner.components().all(|c| matches!(c, Component::Normal(_))), "{p:?}");
            let normal: PathBuf = inner.components().collect();
            prop_assert!(normal.to_str() == Some(&p[1..]), "{p:?}");
            prop_assert!(!p.contains(['\\', ':']), "{p:?}");
            let joined = Path::new("/base").join(inner);
            prop_assert!(joined.starts_with("/base") && joined != Path::new("/base"), "{p:?}");
        }
    }
}

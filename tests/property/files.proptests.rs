use proptest::prelude::*;

use super::*;
use crate::strategies::path;

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/files.txt"))]

    /// Paths go into the scripts as arguments. A line break would break up the scripts' output.
    #[test]
    fn accepted_paths_are_absolute_and_on_one_line(p in path()) {
        if valid_path(&p) {
            prop_assert!(p.starts_with('/') && !p.contains(['\n', '\r', '\0']), "{p:?}");
        }
    }

    /// A path to change names exactly one file below the root, written the one way it can be.
    #[cfg(unix)]
    #[test]
    fn changeable_paths_name_one_file(p in path()) {
        use std::path::{Component, Path, PathBuf};
        if changeable_path(&p) {
            let path = Path::new(&p);
            prop_assert!(path.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_))), "{p:?}");
            let normal: PathBuf = path.components().collect();
            prop_assert!(normal.to_str() == Some(p.as_str()) && p != "/", "{p:?}");
            prop_assert!(valid_path(&p), "{p:?}");
        }
    }

    /// What comes back from the pod can be anything. Reading it never panics.
    #[test]
    fn any_output_from_the_pod_can_be_read(out in any::<Vec<u8>>(), listing in any::<String>()) {
        let _ = parse_content("/x", &out);
        let _ = parse_listing(&listing);
    }
}

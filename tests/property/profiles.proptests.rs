use proptest::prelude::*;

use super::*;
use crate::strategies::{text, SHELL_SPECIAL};

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/profiles.txt"))]

    /// The host goes into a shell script in the pod (`forward/supervisor/outside.rs`). An
    /// accepted host has no character with a meaning to the shell and can't become an option.
    #[test]
    fn accepted_hosts_are_safe_in_a_shell(s in text()) {
        if valid_host(&s) {
            prop_assert!(!s.is_empty() && !s.starts_with('-') && !s.starts_with('.'), "{s:?}");
            prop_assert!(!s.contains(|c: char| SHELL_SPECIAL.contains(c) || c.is_control() || !c.is_ascii()), "{s:?}");
        }
    }

    #[test]
    fn ip_addresses_and_host_names_are_accepted(
        ip in any::<[u8; 4]>(),
        host in "[a-zA-Z0-9]([a-zA-Z0-9-]{0,20}[a-zA-Z0-9])?(\\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,20}[a-zA-Z0-9])?){0,4}",
    ) {
        let ip = std::net::Ipv4Addr::from(ip).to_string();
        prop_assert!(valid_host(&ip), "{ip}");
        prop_assert!(valid_host(&host), "{host}");
    }
}

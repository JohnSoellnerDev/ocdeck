use super::*;

#[test]
fn backoff_grows_and_is_capped() {
    let secs: Vec<u64> = (1..=7).map(|a| backoff(a).as_secs()).collect();
    assert_eq!(secs, vec![1, 2, 4, 8, 15, 15, 15]);
}

#[test]
fn expired_logins_are_not_retried() {
    assert!(is_hopeless(classify("error: You must be logged in to the server (Unauthorized)")));
    assert!(!is_hopeless(classify("error: lost connection to pod")));
    assert!(!is_hopeless(classify("Error from server (NotFound): services \"x\" not found")));
}

#[test]
fn the_watcher_recognises_a_pod_that_is_going_away() {
    assert!(!pod_is_gone("ADDED||Running", false));
    assert!(!pod_is_gone("MODIFIED||Running\n", false));
    assert!(pod_is_gone("MODIFIED|2026-11-13T11:41:29Z|Running", false));
    assert!(pod_is_gone("DELETED|2026-11-13T11:41:29Z|Failed", false));
    assert!(pod_is_gone("MODIFIED||Failed", false));
    assert!(pod_is_gone("MODIFIED||Succeeded", false));
    // To the end. A pod that is being terminated still gets requests.
    assert!(!pod_is_gone("MODIFIED|2026-11-13T11:41:29Z|Running", true));
    assert!(pod_is_gone("DELETED|2026-11-13T11:41:29Z|Running", true));
}

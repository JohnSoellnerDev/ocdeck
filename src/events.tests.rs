use super::*;

#[test]
fn events_without_data_carry_only_their_type() {
    assert_eq!(serde_json::to_string(&Event::Resync).unwrap(), r#"{"type":"resync"}"#);
}

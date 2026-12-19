use super::*;
use serde_json::json;

#[test]
fn config_lists_hide_cluster_internals_and_secret_values() {
    let cms = json!({"items": [
        {"metadata": {"name": "kube-root-ca.crt"}, "data": {"ca.crt": "..."}},
        {"metadata": {"name": "payment-api-config"}, "data": {"LOG_LEVEL": "INFO"}, "binaryData": {"logo.png": "AAAA"}}
    ]});
    let c = parse_configmaps(&cms);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].data["LOG_LEVEL"], "INFO");
    assert_eq!(c[0].data["logo.png"], "(binary)");

    let secrets = json!({"items": [
        {"metadata": {"name": "default-token-abc"}, "type": "kubernetes.io/service-account-token", "data": {"token": "eA=="}},
        {"metadata": {"name": "postgres-credentials"}, "type": "Opaque", "data": {"password": "czNjcjN0", "username": "YXBw"}}
    ]});
    let s = parse_secrets(&secrets);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].keys, vec!["password", "username"]);
    assert!(!serde_json::to_string(&s).unwrap().contains("czNjcjN0"));

    let one = json!({"data": {"password": "czNjcjN0", "keystore": "//79/A=="}});
    assert_eq!(secret_value(&one, "password").unwrap(), SecretValue { text: Some("s3cr3t".into()), bytes: 6 });
    assert_eq!(secret_value(&one, "keystore").unwrap(), SecretValue { text: None, bytes: 4 });
    assert!(secret_value(&one, "missing").is_err());
}

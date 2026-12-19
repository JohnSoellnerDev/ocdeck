use super::*;
use crate::disk::TempDir;
use serde_json::json;

#[test]
fn placeholders_are_found_and_malformed_ones_rejected() {
    let found = lookups("a={secret:pg-credentials/password}&b={configmap:app.config/LOG_LEVEL}&p={port}").unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!((found[0].source, found[0].name.as_str(), found[0].key.as_str()), (Source::Secret, "pg-credentials", "password"));
    assert_eq!(found[1].token, "{configmap:app.config/LOG_LEVEL}");
    assert!(lookups("x={port} and {anything}").unwrap().is_empty());
    assert!(lookups("x={secret:no-key}").is_err());
    assert!(lookups("x={secret:Name/k}").is_err());
    assert!(lookups("x={secret:a/b").is_err());
    assert!(lookups("x={secret:a/b c}").is_err());
}

#[test]
fn secrets_are_decoded_and_binary_values_skipped() {
    let json = json!({"data": {"password": "czNjcjN0Cg==", "keystore": "//79/A=="}});
    let data = object_data(&json, Source::Secret);
    assert_eq!(data.get("password").map(String::as_str), Some("s3cr3t\n"));
    assert!(!data.contains_key("keystore"));
    let cm = object_data(&json!({"data": {"LOG_LEVEL": "INFO"}}), Source::ConfigMap);
    assert_eq!(cm["LOG_LEVEL"], "INFO");
}

#[test]
fn only_files_written_by_ocdeck_are_replaced() {
    let dir = TempDir::new("props");
    let own = dir.join("application-local.properties");
    let own_path = own.to_str().unwrap();
    write_file(own_path, "SIT", "a=1", false).unwrap();
    write_file(own_path, "SIT", "a=2", true).unwrap();
    let text = fs::read_to_string(&own).unwrap();
    assert!(text.starts_with("# ocdeck:") && text.ends_with("a=2\n"), "{text}");

    let foreign = dir.join("application.properties");
    fs::write(&foreign, "spring.application.name=payments\n").unwrap();
    let refused = write_file(foreign.to_str().unwrap(), "SIT", "a=1", false).unwrap_err();
    assert!(refused.message.contains("not written by ocdeck"), "{refused}");
    assert_eq!(fs::read_to_string(&foreign).unwrap(), "spring.application.name=payments\n");

    assert!(write_file("relative/path.properties", "SIT", "a=1", false).is_err());
    assert!(write_file(dir.join("does/not/exist.properties").to_str().unwrap(), "SIT", "a=1", false).is_err());
}

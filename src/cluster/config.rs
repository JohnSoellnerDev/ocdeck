//! ConfigMaps und Secrets eines Namespace.

use std::collections::BTreeMap;

use base64::Engine;
use serde::Serialize;
use serde_json::Value;

use crate::{
    kube::{self, items, text},
    oc::Oc,
    Error,
};

#[derive(Debug, PartialEq, Serialize)]
pub struct ConfigMapInfo {
    pub name: String,
    pub data: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SecretInfo {
    pub name: String,
    pub kind: String,
    pub keys: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SecretValue {
    /// Der Wert als Text; `None`, wenn er binär ist.
    pub text: Option<String>,
    pub bytes: usize,
}

/// ConfigMaps ohne die vom Cluster selbst eingespielten Zertifikatsbündel.
fn parse_configmaps(v: &Value) -> Vec<ConfigMapInfo> {
    let mut out: Vec<ConfigMapInfo> = items(v)
        .filter_map(|c| {
            let name = text(c, "/metadata/name")?;
            if name == "kube-root-ca.crt" || name == "openshift-service-ca.crt" {
                return None;
            }
            let mut data: BTreeMap<String, String> = c
                .get("data")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect();
            for key in c.get("binaryData").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k) {
                data.insert(key.clone(), "(binär)".into());
            }
            Some(ConfigMapInfo { name, data })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Secrets nur mit Namen und Schlüsseln, ohne Werte. Vom Cluster erzeugte Konto-Tokens bleiben draußen.
fn parse_secrets(v: &Value) -> Vec<SecretInfo> {
    let mut out: Vec<SecretInfo> = items(v)
        .filter_map(|s| {
            let kind = text(s, "/type").unwrap_or_else(|| "Opaque".into());
            if kind == "kubernetes.io/service-account-token" || kind == "kubernetes.io/dockercfg" {
                return None;
            }
            Some(SecretInfo {
                name: text(s, "/metadata/name")?,
                kind,
                keys: s.get("data").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k.clone()).collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Einzelner Wert aus `oc get secret NAME -o json`.
fn secret_value(secret: &Value, key: &str) -> Result<SecretValue, Error> {
    let raw = secret
        .get("data")
        .and_then(|d| d.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| Error::other(format!("Der Schlüssel „{key}“ fehlt in diesem Secret.")))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| Error::other("Der Wert ist nicht lesbar kodiert."))?;
    let size = bytes.len();
    Ok(SecretValue { text: String::from_utf8(bytes).ok(), bytes: size })
}

pub async fn configmaps(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<ConfigMapInfo>, Error> {
    Ok(parse_configmaps(&kube::get_json(oc, context, namespace, &["configmaps"]).await?))
}

pub async fn secrets(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<SecretInfo>, Error> {
    Ok(parse_secrets(&kube::get_json(oc, context, namespace, &["secrets"]).await?))
}

pub async fn secret(oc: &Oc, context: &str, namespace: &str, name: &str, key: &str) -> Result<SecretValue, Error> {
    secret_value(&kube::get_json(oc, context, namespace, &["secret", name]).await?, key)
}

#[cfg(test)]
mod tests {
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
        assert_eq!(c[0].data["logo.png"], "(binär)");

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
        assert!(secret_value(&one, "fehlt").is_err());
    }
}

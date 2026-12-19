use std::collections::{BTreeMap, HashMap};

use serde_json::json;

use super::*;
use crate::local::{
    tests::{assert_secrets_hidden, b64, fixture, plan_of, run, skipped, value, var, with_env},
    Origin,
};

#[test]
fn java_options_keep_only_system_properties_and_arguments_go_to_spring() {
    let p = run(&fixture(), &BTreeMap::new());
    assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "\"-Dfrom.tool=a b\" -Dfrom.command=1");
    // The value in the pod is next to it, with everything that only applies there.
    let tool = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
    assert!(tool.changed && tool.origin == Origin::Workload, "{tool:?}");
    assert_eq!(tool.pod_value.as_deref(), Some("-Xmx400m -Dfrom.tool=\"a b\" -javaagent:/agent.jar"));
    assert_eq!(skipped(&p, "JAVA_TOOL_OPTIONS"), None);
    let json: Value = serde_json::from_str(value(&p, "SPRING_APPLICATION_JSON")).unwrap();
    assert_eq!(json, json!({"spring.profiles.active": "dev"}));
}

#[test]
fn java_tool_options_keep_their_origin_and_stay_secret() {
    let mut workload = with_env(json!([{"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"secretKeyRef": {"name": "jvm", "key": "options"}}}]));
    let container = &mut workload["spec"]["template"]["spec"]["containers"][0];
    container["command"] = json!(["java", "-Dplain=1", "-jar", "app.jar"]);
    container["args"] = json!(["--server.port=8081"]);
    let secrets = HashMap::from([("jvm".to_string(), json!({"data": {"options": b64("-Xmx1g")}}))]);
    let p = plan_of(&workload, &secrets);
    let tool = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
    assert_eq!((tool.value.as_str(), tool.pod_value.as_deref()), ("-Dplain=1", Some("-Xmx1g")));
    assert_eq!(tool.origin, Origin::Secret { name: "jvm".into() });
    assert_secrets_hidden(&p, &secrets);
    // What doesn't come from the secret stays visible.
    assert!(!var(&p, "SPRING_APPLICATION_JSON").unwrap().secret);
}

#[test]
fn an_option_from_a_secret_that_is_left_out_hides_nothing() {
    // The file behind the path from the secret can't be read. The options with it are dropped.
    let mut workload = with_env(json!([{"name": "STORE", "valueFrom": {"secretKeyRef": {"name": "env", "key": "store"}}}]));
    let spec = &mut workload["spec"]["template"]["spec"];
    spec["containers"][0]["command"] = json!(["java", "-Dstore=$(STORE)", "-Dplain=1", "-jar", "app.jar"]);
    spec["containers"][0]["args"] = json!(["--server.ssl.key-store=$(STORE)", "--server.port=8443"]);
    spec["containers"][0]["volumeMounts"] = json!([{"name": "tls", "mountPath": "/etc/tls"}]);
    spec["volumes"] = json!([{"name": "tls", "secret": {"secretName": "unreadable"}}]);
    let secrets = HashMap::from([("env".to_string(), json!({"data": {"store": b64("/etc/tls/secret.jks")}}))]);
    let p = plan_of(&workload, &secrets);
    assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dplain=1");
    assert_eq!(value(&p, "SPRING_APPLICATION_JSON"), r#"{"server.port":"8443"}"#);
    assert!(!var(&p, "JAVA_TOOL_OPTIONS").unwrap().secret && !var(&p, "SPRING_APPLICATION_JSON").unwrap().secret);
    assert_secrets_hidden(&p, &secrets);
}

#[test]
fn other_java_option_variables_say_where_their_options_went() {
    let env = json!([
        {"name": "_JAVA_OPTIONS", "value": "-Xmx1g -Dfrom.opts=1"},
        {"name": "JDK_JAVA_OPTIONS", "value": "-Xss1m"}
    ]);
    let p = plan_of(&with_env(env), &HashMap::new());
    assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dfrom.opts=1");
    let built = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
    assert!(built.changed && built.pod_value.is_none(), "the pod had no JAVA_TOOL_OPTIONS: {built:?}");
    assert_eq!(skipped(&p, "_JAVA_OPTIONS"), Some("the -D options moved to JAVA_TOOL_OPTIONS and the rest only applies in the pod"));
    assert_eq!(skipped(&p, "JDK_JAVA_OPTIONS"), Some("JVM options only apply in the pod"));
}

#[test]
fn spring_json_that_does_not_parse_stays_as_it_is() {
    // The path is under a mount. `var_paths` would rewrite it.
    let raw = r#"{"ssl.key": "/certs/key.pem""#;
    let mut workload = with_env(json!([{"name": "SPRING_APPLICATION_JSON", "value": raw}]));
    workload["spec"]["template"]["spec"]["containers"][0]["volumeMounts"] = json!([{"name": "certs", "mountPath": "/certs"}]);
    workload["spec"]["template"]["spec"]["volumes"] = json!([{"name": "certs", "secret": {"secretName": "certs"}}]);
    let secrets = HashMap::from([("certs".to_string(), json!({"data": {"key.pem": b64("KEY")}}))]);
    let p = plan_of(&workload, &secrets);
    let json = var(&p, "SPRING_APPLICATION_JSON").unwrap();
    assert_eq!(json.value, raw);
    assert!(!json.changed);
}

#[test]
fn java_options_are_quoted_the_way_the_jvm_reads_them() {
    assert_eq!(quote_word("-Da=b").as_deref(), Some("-Da=b"));
    assert_eq!(quote_word("-Dname=O'Brien").as_deref(), Some("\"-Dname=O'Brien\""));
    assert_eq!(quote_word("-Dx=\"y z\"").as_deref(), Some("'-Dx=\"y z\"'"));
    assert_eq!(quote_word("-Dx=\"'"), None);
}

#[test]
fn words_respect_quotes() {
    assert_eq!(split_words(r#"java -Da="x y" -Db='q' --c=d"#), vec!["java", "-Da=x y", "-Db=q", "--c=d"]);
    assert_eq!(spring_arg("--server.port=8081"), Some(("server.port".into(), "8081".into())));
    assert_eq!(spring_arg("--add-opens=java.base/java.lang=ALL-UNNAMED"), None);
}

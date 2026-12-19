use super::*;
use crate::oc::FakeReply;

#[test]
fn the_logger_list_puts_root_first_and_groups_last() {
    let body = r#"{"levels":["OFF","ERROR","WARN","INFO","DEBUG","TRACE"],
            "loggers":{"com.example":{"effectiveLevel":"INFO"},"ROOT":{"configuredLevel":"INFO","effectiveLevel":"INFO"},
                "com.example.payment":{"configuredLevel":"DEBUG","effectiveLevel":"DEBUG"},"org.hibernate.SQL":{"configuredLevel":null,"effectiveLevel":"INFO"}},
            "groups":{"web":{"configuredLevel":null,"members":["org.springframework.web"]}}}"#;
    let l = parse_loggers(body).unwrap();
    assert_eq!(l.levels.len(), 6);
    let names: Vec<&str> = l.loggers.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["ROOT", "com.example", "com.example.payment", "org.hibernate.SQL", "web"]);
    assert_eq!(l.loggers[2].configured.as_deref(), Some("DEBUG"));
    assert_eq!(l.loggers[3].configured, None);
    assert!(l.loggers[4].group);
    assert!(parse_loggers(r#"{"status":"UP"}"#).is_none());
}

#[test]
fn candidates_follow_names_and_spring_settings() {
    let pod = json!({"spec": {"containers": [{"name": "app",
        "ports": [{"name": "http", "containerPort": 8080}, {"name": "management", "containerPort": 8081},
                  {"name": "jdwp", "containerPort": 5005}, {"containerPort": 7000, "protocol": "UDP"}],
        "env": [{"name": "SERVER_SERVLET_CONTEXT_PATH", "value": "/api/"}]}]}});
    let c = candidates(&pod);
    let ports: Vec<u16> = c.iter().map(|c| c.port).collect();
    assert_eq!(ports, [8081, 8080, 9090], "without the debug agent, UDP and duplicate ports");
    assert_eq!(c[0].bases, ["/api/actuator", "/actuator"]);

    let own_port = json!({"spec": {"containers": [{"name": "app", "env": [
        {"name": "MANAGEMENT_SERVER_PORT", "value": "9000"}, {"name": "SERVER_SERVLET_CONTEXT_PATH", "value": "/api"},
        {"name": "MANAGEMENT_ENDPOINTS_WEB_BASE_PATH", "value": "/manage"}]}]}});
    let c = candidates(&own_port);
    assert_eq!(c[0], Candidate { port: 9000, bases: vec!["/manage".into()] });
    assert_eq!(c[1], Candidate { port: 8080, bases: vec!["/api/manage".into(), "/manage".into()] });

    let odd = json!({"spec": {"containers": [{"name": "app", "env": [
        {"name": "MANAGEMENT_ENDPOINTS_WEB_BASE_PATH", "value": "/a b\r\nX: 1"}]}]}});
    assert!(candidates(&odd).iter().all(|c| c.bases == ["/actuator"]));
}

#[test]
fn loggers_win_and_otherwise_the_likeliest_port() {
    let ports = |ports: &[u16]| ports.iter().map(|&port| Candidate { port, bases: vec!["/actuator".into()] }).collect::<Vec<_>>();
    let three = ports(&[8081, 8080, 9090]);
    let hidden = |port| Probe::Answer(Actuator::Hidden { port, exposed: vec!["health".into()] });
    let endpoint = Endpoint { port: 9090, base: "/actuator".into() };
    let loggers = Probe::Answer(Actuator::Loggers(endpoint, Loggers { levels: Vec::new(), loggers: Vec::new() }));
    assert!(matches!(judge(vec![hidden(8081), Probe::Nothing, loggers], &three), Ok(Actuator::Loggers(e, _)) if e.port == 9090));
    assert!(matches!(judge(vec![Probe::Locked, hidden(8080), hidden(9090)], &three), Ok(Actuator::Hidden { port: 8080, .. })));

    // If no forward could be set up, that is the error. Otherwise the actuator is missing.
    let failed = |why: &str| Probe::Failed(Error::other(why));
    let two = ports(&[8080, 9090]);
    assert_eq!(judge(vec![failed("first"), failed("second")], &two).err().unwrap().message, "first");
    let missing = judge(vec![failed("first"), Probe::Nothing], &two).err().unwrap();
    assert_eq!(missing.message, "No Spring Boot Actuator found (ports 8080, 9090).");
}

#[test]
fn the_exposure_keeps_what_is_there_and_adds_loggers() {
    let body = r#"{"_links":{"self":{"href":"http://localhost:8081/actuator","templated":false},
            "health":{"href":"http://localhost:8081/actuator/health","templated":false},
            "health-path":{"href":"http://localhost:8081/actuator/health/{*path}","templated":true},
            "info":{"href":"http://localhost:8081/actuator/info"},"prometheus":{"href":"/actuator/prometheus","templated":false}}}"#;
    let exposed = parse_exposure(body).unwrap();
    assert_eq!(exposed, ["health", "info", "prometheus"]);
    assert_eq!(exposure_with_loggers(&exposed), "health,info,prometheus,loggers");
    assert_eq!(exposure_with_loggers(&["loggers".into(), "health".into()]), "health,loggers");
    assert!(parse_exposure(r#"{"status":"UP"}"#).is_none());
}

#[test]
fn the_previous_value_and_new_pods_are_recognized() {
    let workload = |before: &str| json!({"metadata": {"annotations": {Before::KEY: before}}});
    assert_eq!(Before::of(&workload("")), Some(Before(None)));
    assert_eq!(Before::of(&workload("health,info")), Some(Before(Some("health,info".into()))));
    assert_eq!(Before::of(&json!({"metadata": {}})), None);

    let container = |env: Value| json!({"name": "app", "env": env});
    assert_eq!(exposure_var(&container(json!([]))), Ok(None));
    assert_eq!(exposure_var(&container(json!([{"name": EXPOSURE_VAR, "value": "health"}]))), Ok(Some("health".into())));
    assert!(exposure_var(&container(json!([{"name": EXPOSURE_VAR, "valueFrom": {"configMapKeyRef": {"name": "m", "key": "k"}}}]))).is_err());

    let pod = |value: &str| json!({"spec": {"containers": [{"name": "app", "env": [{"name": EXPOSURE_VAR, "value": value}]}]}});
    assert!(pod_exposes(&pod("health,loggers")) && pod_exposes(&pod("*")));
    assert!(!pod_exposes(&pod("health,info")) && !pod_exposes(&json!({"spec": {"containers": [{"name": "app"}]}})));

    // The annotation without the variable (after `oc rollout undo`, for example) doesn't count as an exposure.
    let workload = |env: Value| {
        json!({"metadata": {"annotations": {Before::KEY: ""}}, "spec": {"template": {"spec": {"containers": [
        {"name": "proxy", "ports": [{"containerPort": 15000}]},
        {"name": "app", "ports": [{"containerPort": 8080}], "env": env}]}}}})
    };
    let on = workload(json!([{"name": EXPOSURE_VAR, "value": "health,loggers"}]));
    assert!(exposed(&on) && !exposed(&workload(json!([]))));
    // The variable goes to the container with the actuator's port.
    assert_eq!(str_at(container_for(&on, 8080).unwrap(), "/name"), Some("app"));
    assert_eq!(str_at(container_for(&on, 9999).unwrap(), "/name"), Some("proxy"));
}

/// Variable and annotation go in with one patch and out with one. Nothing can be left half written
/// in between.
#[test]
fn exposing_and_concealing_are_one_patch_each() {
    let containers = |c: Value| json!({"spec": {"template": {"spec": {"containers": [c]}}}});
    let app = json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health"}]});
    let mut expose = containers(json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health,info,loggers", "valueFrom": null}]}));
    expose["metadata"] = json!({"annotations": {Before::KEY: "health"}});
    assert_eq!(expose_patch(&app, &["health".into(), "info".into()]).unwrap(), expose);
    let unset = expose_patch(&json!({"name": "app"}), &[]).unwrap();
    assert_eq!(unset["metadata"]["annotations"][Before::KEY], "");
    let from_map = json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "valueFrom": {"configMapKeyRef": {"name": "m", "key": "k"}}}]});
    assert!(expose_patch(&from_map, &[]).is_err());

    // Back. The exposing container gets the previous value, or loses the variable if there was none,
    // and the annotation goes.
    let exposing = |before: &str| {
        json!({"metadata": {"annotations": {Before::KEY: before}}, "spec": {"template": {"spec": {"containers": [
        {"name": "proxy"}, {"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health,loggers"}]}]}}}})
    };
    let mut back = containers(json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health", "valueFrom": null}]}));
    back["metadata"] = json!({"annotations": {Before::KEY: null}});
    assert_eq!(conceal_patch(&exposing("health")), Some(back));
    let unset = conceal_patch(&exposing("")).unwrap();
    assert_eq!(unset["spec"]["template"]["spec"]["containers"][0]["env"], json!([{"name": EXPOSURE_VAR, "$patch": "delete"}]));
    // If no container exposes anymore, only the annotation goes. Without the annotation there is nothing to do.
    let undone = json!({"metadata": {"annotations": {Before::KEY: ""}}, "spec": {"template": {"spec": {"containers": [{"name": "app"}]}}}});
    assert_eq!(conceal_patch(&undone), Some(json!({"metadata": {"annotations": {Before::KEY: null}}})));
    assert_eq!(conceal_patch(&containers(json!({"name": "app"}))), None);
}

#[test]
fn the_view_names_its_state_as_the_interface_expects() {
    let ready = View::Ready { exposed: false, pods: 2, levels: vec!["INFO".into()], loggers: Vec::new() };
    assert_eq!(
        serde_json::to_value(ready).unwrap(),
        json!({"state": "ready", "exposed": false, "pods": 2, "levels": ["INFO"], "loggers": []})
    );
    assert_eq!(serde_json::to_value(View::Starting { exposed: true }).unwrap(), json!({"state": "starting", "exposed": true}));
    let hidden = View::Hidden { exposed: false, outside: vec!["Route shop".into()] };
    assert_eq!(serde_json::to_value(hidden).unwrap(), json!({"state": "hidden", "exposed": false, "outside": ["Route shop"]}));
    let error = View::Error { exposed: true, message: "broken".into() };
    assert_eq!(serde_json::to_value(error).unwrap(), json!({"state": "error", "exposed": true, "message": "broken"}));
}

#[test]
fn names_and_levels_are_checked() {
    assert!(valid_logger("ROOT") && valid_logger("com.example.Foo$Bar") && valid_logger("web"));
    assert!(!valid_logger("") && !valid_logger("a/b") && !valid_logger("a b") && !valid_logger("x?y=1"));
    assert!(valid_level("DEBUG") && valid_level("FATAL") && !valid_level("debug") && !valid_level("VERBOSE"));
    assert_eq!(forwarded_port("Forwarding from 127.0.0.1:41234 -> 8080"), Some(41234));
    assert_eq!(forwarded_port("Forwarding from [::1]:41234 -> 8080"), None);
}

/// A workload with exposed loggers. If `redirect` is given, it is there as a redirect too.
fn exposed_workload(redirect: Option<&str>) -> Value {
    let mut annotations = json!({Before::KEY: "health"});
    if let Some(r) = redirect {
        annotations[rework::REDIRECT] = json!(r);
    }
    json!({"metadata": {"name": "orders-api", "annotations": annotations}, "spec": {"replicas": 1,
        "selector": {"matchLabels": {"app": "orders-api"}},
        "template": {"spec": {"containers": [{"name": "app", "ports": [{"containerPort": 8080}],
            "env": [{"name": EXPOSURE_VAR, "value": "health,loggers"}]}]}}}})
}

/// An `oc` with `workload`, one ready pod and `me` as the logged-in user, along with what it ran.
fn cluster(workload: Value, me: &'static str) -> (Oc, std::sync::Arc<Mutex<Vec<Vec<String>>>>) {
    let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let oc = Oc::fake(tokio::sync::broadcast::channel(64).0, move |args| {
        seen.lock().unwrap().push(args.to_vec());
        let has = |a: &str| args.iter().any(|x| x == a);
        if has("whoami") {
            FakeReply::ok(format!("{me}\n"))
        } else if has("get") && has("deployment/orders-api") {
            FakeReply::json(&workload)
        } else if has("get") && has("pods") {
            let pod = json!({"metadata": {"name": "orders-api-1"}, "spec": {"containers": [{"name": "app", "ports": [{"containerPort": 8080}]}]},
                "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}});
            FakeReply::json(&json!({"items": [pod]}))
        } else {
            FakeReply::ok("")
        }
    });
    (oc, calls)
}

fn orders() -> WorkloadRef {
    WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
}

/// The commands in the history, also those that `oc.start` never started (`port-forward`).
fn commands(oc: &Oc) -> Vec<String> {
    oc.history().into_iter().map(|r| r.command).collect()
}

fn ran(oc: &Oc, word: &str) -> bool {
    commands(oc).iter().any(|c| c.split(' ').any(|w| w == word))
}

#[tokio::test]
async fn the_loggers_of_someone_elses_redirect_stay_as_they_are() {
    let bens = r#"{"container":"app","user":"ben","since":1}"#;
    for redirect in [bens, "{broken"] {
        let (oc, _) = cluster(exposed_workload(Some(redirect)), "anna");
        let e = expose(&oc, &orders()).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        let e = conceal(&oc, &orders()).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        let e = set_level(&oc, &Endpoints::default(), &orders(), "ROOT", Some("DEBUG")).await.err().expect("refused");
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        if redirect == bens {
            assert!(e.message.contains("Only ben may"), "{}", e.message);
        } else {
            assert!(e.message.contains("can't be changed at the moment"), "{}", e.message);
            assert!(!ran(&oc, "whoami"), "without a readable user there is nobody to compare with");
        }
        assert!(!ran(&oc, "patch") && !ran(&oc, "port-forward") && !ran(&oc, "pods"), "{:?}", commands(&oc));
    }
}

#[tokio::test]
async fn whoever_redirected_may_conceal_the_loggers() {
    let annas = r#"{"container":"app","user":"anna","since":1}"#;
    let (oc, calls) = cluster(exposed_workload(Some(annas)), "anna");
    conceal(&oc, &orders()).await.unwrap();
    assert!(ran(&oc, "whoami"));
    let calls = calls.lock().unwrap();
    let patches: Vec<&Vec<String>> = calls.iter().filter(|a| a.iter().any(|x| x == "patch")).collect();
    assert_eq!(patches.len(), 1);
    let patch: Value = serde_json::from_str(patches[0].last().unwrap()).unwrap();
    assert_eq!(Some(patch.clone()), conceal_patch(&exposed_workload(Some(annas))));
    assert!(patch["metadata"]["annotations"].get(rework::REDIRECT).is_none(), "the redirect stays: {patch}");
}

#[tokio::test]
async fn concealing_without_a_redirect_does_not_ask_who_is_logged_in() {
    let (oc, _) = cluster(exposed_workload(None), "anna");
    conceal(&oc, &orders()).await.unwrap();
    assert!(!ran(&oc, "whoami"), "{:?}", commands(&oc));
    assert!(ran(&oc, "patch"));
}

/// Exposure and redirect remember their state in separate annotations and fields. The loggers'
/// patches touch nothing of the redirect.
#[test]
fn the_patches_of_the_loggers_leave_the_redirect_alone() {
    let annas = r#"{"container":"app","user":"anna","since":1,"ports":[8080],"ready":8080,"tunnel":47990,"health":47991}"#;
    let w = exposed_workload(Some(annas));
    let container = &w["spec"]["template"]["spec"]["containers"][0];
    let expose = expose_patch(container, &["health".into()]).unwrap();
    let back = conceal_patch(&w).unwrap();
    for patch in [&expose, &back] {
        assert_eq!(patch["metadata"]["annotations"].as_object().unwrap().keys().collect::<Vec<_>>(), [Before::KEY]);
        let spec = &patch["spec"];
        assert_eq!(spec.as_object().unwrap().keys().collect::<Vec<_>>(), ["template"], "no pod count: {patch}");
        assert_eq!(spec["template"]["spec"].as_object().unwrap().keys().collect::<Vec<_>>(), ["containers"], "no volume: {patch}");
        let c = &spec["template"]["spec"]["containers"][0];
        let mut keys: Vec<&String> = c.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["env", "name"], "no command, no probe: {patch}");
        let names: Vec<&str> = list(c, "/env").filter_map(|e| str_at(e, "/name")).collect();
        assert_eq!(names, [EXPOSURE_VAR]);
    }
}

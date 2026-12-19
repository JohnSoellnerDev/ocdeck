use super::*;
use crate::disk::TempDir;
use std::collections::BTreeMap;

fn put(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

#[test]
fn finds_the_spring_boot_class_and_its_maven_module() {
    let root = TempDir::new("ij");
    put(&root, "pom.xml", "<project><artifactId>shop-parent</artifactId><modules><module>orders-api</module></modules></project>");
    put(
        &root,
        "orders-api/pom.xml",
        "<project><!-- <artifactId>alt</artifactId> --><parent><artifactId>shop-parent</artifactId></parent><artifactId>orders-api</artifactId></project>",
    );
    put(
        &root,
        "orders-api/src/main/java/com/example/orders/OrdersApplication.java",
        "package com.example.orders;\n\n@SpringBootApplication\npublic class OrdersApplication {}\n",
    );
    put(
        &root,
        "orders-api/src/main/java/com/example/orders/Tool.java",
        "package com.example.orders;\nclass Tool { public static void main(String[] a) {} }\n",
    );
    put(&root, "billing/pom.xml", "<project><artifactId>billing</artifactId></project>");
    put(
        &root,
        "billing/src/main/kotlin/com/example/billing/Billing.kt",
        "package com.example.billing\n\n@SpringBootApplication\nclass Billing\n\nfun main(args: Array<String>) {}\n",
    );
    put(&root, "orders-api/target/classes/Copy.java", "@SpringBootApplication");

    let found = scan(&root, "orders-api").unwrap();
    assert_eq!(found.main_class, "com.example.orders.OrdersApplication");
    assert_eq!(found.module, "orders-api");
    // Without a matching name it goes alphabetically.
    assert_eq!(scan(&root, "does-not-exist").unwrap().main_class, "com.example.billing.BillingKt");
    // If there are classes with Spring, one with a plain `main` doesn't count.
    assert_eq!(scan(&root, "tool").unwrap().main_class, "com.example.billing.BillingKt");
}

#[test]
fn modules_xml_names_the_module() {
    let root = TempDir::new("ij");
    put(
        &root,
        ".idea/modules.xml",
        r#"<modules><module fileurl="file://$PROJECT_DIR$/svc/svc-renamed.iml" filepath="$PROJECT_DIR$/svc/svc-renamed.iml" /></modules>"#,
    );
    put(&root, "svc/pom.xml", "<project><artifactId>svc</artifactId></project>");
    put(&root, "svc/src/main/java/a/App.java", "package a;\n@SpringBootApplication class App {}");
    assert_eq!(scan(&root, "").unwrap().module, "svc-renamed");
}

#[test]
fn writes_configurations_and_keeps_them_out_of_git() {
    let root = TempDir::new("ij");
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/exclude"), "*.log").unwrap();
    let config = RunConfig {
        id: "orders-api",
        main_class: "com.example.App",
        module: "orders-api",
        env_file: "/Users/me/Library/Application Support/ocdeck/local/orders-api.env",
        prepare: "'/Users/me/.cargo/bin/ocdeck' local 'orders-api'",
    };
    let paths = write(&root, &config).unwrap();
    let app = fs::read_to_string(&paths[0]).unwrap();
    assert!(app.contains(r#"<option name="envFilePaths">"#));
    assert!(app.contains(r#"<option value="/Users/me/Library/Application Support/ocdeck/local/orders-api.env" />"#));
    assert!(app.contains(r#"run_configuration_name="ocdeck: prepare orders-api" run_configuration_type="ShConfigurationType""#));
    let prepare = fs::read_to_string(&paths[1]).unwrap();
    assert!(prepare.contains(r#"<option name="SCRIPT_TEXT" value="'/Users/me/.cargo/bin/ocdeck' local 'orders-api'" />"#));
    assert!(prepare.contains(r#"<option name="EXECUTE_IN_TERMINAL" value="false" />"#));
    write(&root, &config).unwrap();
    let exclude = fs::read_to_string(root.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.matches(EXCLUDE).count(), 1);
    assert!(exclude.starts_with("*.log\n"));
    remove(&root, "orders-api");
    assert!(!paths[0].exists() && !paths[1].exists());
}

#[test]
fn write_and_remove_delete_the_old_german_prepare_configuration() {
    let root = TempDir::new("ij");
    let old = root.join(".run/ocdeck-orders-api-vorbereiten.run.xml");
    put(&root, ".run/ocdeck-orders-api-vorbereiten.run.xml", "<component />");
    let config = RunConfig {
        id: "orders-api",
        main_class: "com.example.App",
        module: "orders-api",
        env_file: "/tmp/orders-api.env",
        prepare: "ocdeck local 'orders-api'",
    };
    let paths = write(&root, &config).unwrap();
    assert!(!old.exists());
    assert!(paths[1].ends_with(".run/ocdeck-orders-api-prepare.run.xml") && paths[1].exists());
    put(&root, ".run/ocdeck-orders-api-vorbereiten.run.xml", "<component />");
    remove(&root, "orders-api");
    assert!(!old.exists());
}

/// Reads an env file the way IntelliJ does.
fn parse_env_file(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        let v = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v);
        map.insert(k.trim().to_string(), v.to_string());
    }
    map
}

#[test]
fn the_env_file_reads_back_like_intellij_reads_it() {
    let vars = [("A", "x # y"), ("B", "\"quoted\""), ("C", ""), ("D", "two\nlines"), ("E F", "1")];
    let text = env_file("ocdeck: a=b\nsecond line", vars);
    assert!(text.starts_with("# ocdeck: a:b\n# second line\n"));
    let back = parse_env_file(&text);
    assert_eq!(back.get("A").map(String::as_str), Some("x # y"));
    assert_eq!(back.get("B").map(String::as_str), Some("\"quoted\""));
    assert_eq!(back.get("C").map(String::as_str), Some(""));
    assert_eq!(back.keys().collect::<Vec<_>>(), vec!["A", "B", "C"]);
}

#[test]
fn special_characters_are_escaped() {
    assert_eq!(xml(r#"a&b<"c">"#), "a&amp;b&lt;&quot;c&quot;&gt;");
    assert_eq!(shell_word("it's"), r"'it'\''s'");
}

#[test]
fn recent_projects_come_newest_first() {
    let text = r#"<application><component name="RecentProjectsManager"><option name="additionalInfo"><map>
          <entry key="$USER_HOME$/projects/old"><value><RecentProjectMetaInfo><option name="activationTimestamp" value="100" /></RecentProjectMetaInfo></value></entry>
          <entry key="$USER_HOME$/projects/new &amp; more"><value><RecentProjectMetaInfo><option name="activationTimestamp" value="200" /></RecentProjectMetaInfo></value></entry>
        </map></option></component></application>"#;
    let mut found = parse_recent(text, "/home/me");
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    assert_eq!(found, vec![(200, "/home/me/projects/new & more".to_string()), (100, "/home/me/projects/old".to_string())]);
}

#[cfg(unix)]
#[test]
fn a_given_program_keeps_its_links() {
    let dir = TempDir::new("program");
    std::fs::create_dir_all(dir.join("Cellar/1.0")).unwrap();
    std::fs::write(dir.join("Cellar/1.0/oc"), "").unwrap();
    std::os::unix::fs::symlink(dir.join("Cellar/1.0/oc"), dir.join("oc")).unwrap();
    let linked = dir.join("oc");
    let found = resolve_program(&linked.display().to_string());
    let missing = resolve_program(&dir.join("no-oc").display().to_string());
    assert_eq!(found, Some(linked));
    assert_eq!(missing, None);
}

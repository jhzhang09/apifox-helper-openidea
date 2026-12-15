//! 模块映射回归：Apifox 模块列表协议、路径前缀校验、分批上传与配置持久化。
use apifox_helper_openidea::{
    apifox::{self, Config, ModuleTarget},
    plugin::{ApifoxHelper, load_config, scan, upload_batches},
};
use openidea_plugin::views::{ViewEvent, Views};
use openidea_plugin::{HttpResponse, host, mock::MockHost};
use serde_json::{Value, json};

fn view_message(plugin: &mut ApifoxHelper, h: &MockHost, mut value: Value) -> Value {
    value["projectRoot"] = json!(h.invocation().project().unwrap().root().unwrap());
    plugin
        .handle(
            "apifox",
            ViewEvent::Message(value.to_string()),
            &h.invocation(),
        )
        .unwrap();
    serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap()
}

fn multi_module_host() -> MockHost {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.add_file(
        "svc-a/src/main/java/A.java",
        r#"package a; @RestController class A { @GetMapping("/users") public UserA users(){return null;} } class UserA { private String name; }"#,
    );
    h.add_file(
        "svc-b/src/main/java/B.java",
        r#"package b; @RestController class B { @GetMapping("/orders") public OrderB orders(){return null;} } class OrderB { private int count; }"#,
    );
    h
}

fn mapped_config() -> Config {
    let mut config = Config {
        project_id: "123".into(),
        ..Default::default()
    };
    config.module_settings.insert(
        "svc-a".into(),
        ModuleTarget {
            apifox_module: Some(11),
            prefix: "/gw-a".into(),
        },
    );
    config.module_settings.insert(
        "svc-b".into(),
        ModuleTarget {
            apifox_module: Some(22),
            prefix: String::new(),
        },
    );
    config
}

#[test]
fn module_list_request_matches_private_protocol_and_validates_project_id() {
    let config = Config {
        project_id: "42".into(),
        ..Default::default()
    };
    let r = apifox::module_list_request(&config).unwrap();
    assert_eq!(r.method, "GET");
    assert!(r.body.is_none());
    assert_eq!(
        r.url,
        "https://api.apifox.com/api/v1/projects/42/modules?locale=zh-CN"
    );
    assert!(!r.url.contains("secret"));
    assert!(
        r.headers
            .contains(&("X-Apifox-Api-Version".into(), "2024-03-28".into()))
    );
    assert!(r.headers.contains(&(
        "Authorization".into(),
        "Bearer {{secret:apifox_token}}".into()
    )));
    assert_eq!(r.timeout_ms, Some(30000));
    let private = Config {
        private_api_url: "https://internal.example:8443/gateway/".into(),
        ..config.clone()
    };
    let r = apifox::module_list_request(&private).unwrap();
    assert_eq!(
        r.url,
        "https://internal.example:8443/gateway/api/v1/projects/42/modules?locale=zh-CN"
    );
    assert!(r.headers.contains(&(
        "Authorization".into(),
        "Bearer {{secret:apifox_private_token}}".into()
    )));
    for invalid in ["", "abc", "42x"] {
        let bad = Config {
            project_id: invalid.into(),
            ..Default::default()
        };
        assert!(apifox::module_list_request(&bad).is_err(), "{invalid}");
    }
}

#[test]
fn module_parser_handles_numeric_string_ids_deduplicates_and_rejects_bad_data() {
    let rows = json!({"data":[{"id":22,"name":"订单"},{"id":"12","name":"用户"},{"id":12,"name":"用户"},{"id":"9007199254740993","name":"大 ID"}]});
    let modules = apifox::parse_modules(200, &rows.to_string()).unwrap();
    assert_eq!(modules.len(), 3);
    assert_eq!(modules[0].name, "大 ID");
    assert_eq!(modules[0].id, "9007199254740993");
    assert!(
        apifox::parse_modules(200, r#"{"data":[]}"#)
            .unwrap()
            .is_empty()
    );
    for (status, body) in [
        (401, "{}"),
        (403, "{}"),
        (429, "{}"),
        (500, "{}"),
        (200, "not-json"),
        (200, "{}"),
        (200, r#"{"success":false,"data":[]}"#),
        (200, r#"{"data":[{"id":"bad-id","name":"a"}]}"#),
        (200, r#"{"data":[{"id":1,"name":" "}]}"#),
        (200, r#"{"data":[{"id":1,"name":"a"},{"id":1,"name":"b"}]}"#),
    ] {
        assert!(
            apifox::parse_modules(status, body).is_err(),
            "{status} {body}"
        );
    }
}

#[test]
fn normalize_prefix_adds_slash_and_rejects_injection() {
    for (raw, expected) in [
        ("", ""),
        ("   ", ""),
        ("/", ""),
        (" /api/ ", "/api"),
        ("api/v1/", "/api/v1"),
        ("/gw-a", "/gw-a"),
    ] {
        assert_eq!(apifox::normalize_prefix(raw).unwrap(), expected, "{raw}");
    }
    for invalid in [
        "a b",
        "/a?x=1",
        "/a#f",
        "\\a",
        "/a\"b",
        "/<x>",
        "/{{secret:apifox_token}}",
        "/a\nb",
    ] {
        assert!(apifox::normalize_prefix(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn switching_remote_project_clears_module_ids_but_keeps_local_prefixes() {
    let mut config = mapped_config();
    config.set_project_id("123");
    assert_eq!(config.module_settings["svc-a"].apifox_module, Some(11));
    config.set_project_id("999");
    assert_eq!(config.module_settings["svc-a"].apifox_module, None);
    assert_eq!(config.module_settings["svc-a"].prefix, "/gw-a");
    assert!(!config.module_settings.contains_key("svc-b"));
}

#[test]
fn legacy_config_without_module_settings_still_loads_and_validates() {
    let legacy: Config = serde_json::from_str(r#"{"project_id":"123","module":44}"#).unwrap();
    assert!(legacy.module_settings.is_empty());
    legacy.validate().unwrap();
}

#[test]
fn upload_batches_keep_single_request_without_mapping_or_prefix() {
    let h = multi_module_host();
    let export = scan(&h.invocation(), "project").unwrap();
    let config = Config {
        project_id: "123".into(),
        module: Some(44),
        ..Default::default()
    };
    let batches = upload_batches(&config, &export).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].document, export.document);
    assert_eq!(batches[0].config.module, Some(44));
    assert_eq!(batches[0].endpoint_count, 2);
    assert!(batches[0].prefixes.is_empty());
}

#[test]
fn upload_batches_group_by_target_module_apply_prefix_and_prune_schemas() {
    let h = multi_module_host();
    let export = scan(&h.invocation(), "project").unwrap();
    let batches = upload_batches(&mapped_config(), &export).unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].config.module, Some(11));
    assert_eq!(batches[0].prefixes, vec!["/gw-a"]);
    assert_eq!(
        batches[0].document["paths"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["/gw-a/users"]
    );
    let schemas = batches[0].document["components"]["schemas"]
        .as_object()
        .unwrap();
    assert!(schemas.contains_key("UserA"));
    assert!(!schemas.contains_key("OrderB"));
    assert_eq!(batches[1].config.module, Some(22));
    assert!(batches[1].prefixes.is_empty());
    assert!(batches[1].document["paths"].get("/orders").is_some());
    assert!(batches[1].document["paths"].get("/gw-a/users").is_none());
    let schemas = batches[1].document["components"]["schemas"]
        .as_object()
        .unwrap();
    assert!(schemas.contains_key("OrderB"));
    assert!(!schemas.contains_key("UserA"));
    assert!(batches[0].label.contains("Apifox 模块 11"));
    assert!(batches[1].label.contains("Apifox 模块 22"));
}

#[test]
fn upload_batches_merge_modules_sharing_target_and_support_prefix_only() {
    let h = multi_module_host();
    let export = scan(&h.invocation(), "project").unwrap();
    let mut config = Config {
        project_id: "123".into(),
        ..Default::default()
    };
    for path in ["svc-a", "svc-b"] {
        config.module_settings.insert(
            path.into(),
            ModuleTarget {
                apifox_module: Some(11),
                prefix: String::new(),
            },
        );
    }
    let batches = upload_batches(&config, &export).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].config.module, Some(11));
    assert_eq!(batches[0].endpoint_count, 2);
    assert!(batches[0].label.contains("、"));

    config.module_settings.clear();
    config.module_settings.insert(
        "svc-a".into(),
        ModuleTarget {
            apifox_module: None,
            prefix: "/gw-a".into(),
        },
    );
    let batches = upload_batches(&config, &export).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].config.module, None);
    assert!(batches[0].document["paths"].get("/gw-a/users").is_some());
    assert!(batches[0].document["paths"].get("/orders").is_some());
    assert_eq!(batches[0].prefixes, vec!["/gw-a"]);
}

#[test]
fn panel_lists_modules_for_unsaved_project_id_without_mutating_config() {
    let h = MockHost::install().with_capabilities(&[
        "storage",
        "project.read",
        "secrets",
        "net:api.apifox.com",
    ]);
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "123".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let mut p = ApifoxHelper;
    let missing = view_message(&mut p, &h, json!({"op":"list-modules","project_id":"777"}));
    assert_eq!(missing["op"], "error");
    assert!(h.requests().is_empty());

    h.set_secret("apifox_token", "mock-secret-only");
    h.on_fetch(|r| {
        assert_eq!(r.method, "GET");
        assert!(r.url.ends_with("/api/v1/projects/777/modules?locale=zh-CN"));
        assert!(
            r.headers
                .contains(&("Authorization".into(), "Bearer mock-secret-only".into()))
        );
        Ok(HttpResponse {
            status: 200,
            body: r#"{"data":[{"id":22,"name":"订单"},{"id":11,"name":"用户"}]}"#
                .as_bytes()
                .to_vec(),
            ..Default::default()
        })
    });
    let reply = view_message(&mut p, &h, json!({"op":"list-modules","project_id":"777"}));
    assert_eq!(reply["op"], "modules");
    assert_eq!(reply["modules"][0]["name"], "用户");
    assert_eq!(reply["modules"][1]["id"], "22");
    assert!(!reply.to_string().contains("mock-secret-only"));
    assert_eq!(load_config(&h.invocation()).unwrap().project_id, "123");
}

#[test]
fn panel_save_module_settings_normalizes_validates_and_survives_save_config() {
    let h = MockHost::install().with_capabilities(&["storage", "project.read"]);
    let mut p = ApifoxHelper;
    view_message(
        &mut p,
        &h,
        json!({"op":"save-config","config":{"project_id":"123"}}),
    );
    let saved = view_message(
        &mut p,
        &h,
        json!({"op":"save-module-settings","moduleSettings":{
            "svc-a":{"apifoxModule":11,"prefix":"gw-a/"},
            "svc-b":{"apifoxModule":null,"prefix":""},
            "svc-c":{"apifoxModule":null,"prefix":"/gw-c"}
        }}),
    );
    assert_eq!(saved["op"], "module-settings-saved", "{saved}");
    let settings = &saved["module_settings"];
    assert_eq!(settings["svc-a"]["apifox_module"], 11);
    assert_eq!(settings["svc-a"]["prefix"], "/gw-a");
    assert!(settings.get("svc-b").is_none());
    assert_eq!(settings["svc-c"]["prefix"], "/gw-c");
    let stored = load_config(&h.invocation()).unwrap();
    assert_eq!(stored.module_settings.len(), 2);

    for invalid in [
        json!({"svc-a":{"apifoxModule":"11","prefix":""}}),
        json!({"svc-a":{"apifoxModule":-1,"prefix":""}}),
        json!({"svc-a":{"apifoxModule":1.5,"prefix":""}}),
        json!({"svc-a":{"apifoxModule":null,"prefix":"/{{secret:apifox_token}}"}}),
        json!({"svc-a":{"apifoxModule":null,"prefix":"/a b"}}),
    ] {
        let reply = view_message(
            &mut p,
            &h,
            json!({"op":"save-module-settings","moduleSettings":invalid}),
        );
        assert_eq!(reply["op"], "error", "{invalid}");
        assert_eq!(
            load_config(&h.invocation()).unwrap().module_settings.len(),
            2
        );
    }

    let saved = view_message(
        &mut p,
        &h,
        json!({"op":"save-config","config":{"project_id":"123","title":"新标题"}}),
    );
    assert_eq!(
        saved["config"]["module_settings"]["svc-a"]["prefix"],
        "/gw-a"
    );
}

#[test]
fn panel_upload_splits_batches_by_module_and_prefixes_paths() {
    let h = multi_module_host();
    h.set_secret("apifox_token", "test-token-only");
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&mapped_config()).unwrap(),
    )
    .unwrap();
    let export = scan(&h.invocation(), "project").unwrap();
    let ids: Vec<Value> = export
        .endpoints
        .iter()
        .map(|ep| ep.operation["operationId"].clone())
        .collect();
    h.on_fetch(|r| {
        assert!(
            r.headers
                .contains(&("Authorization".into(), "Bearer test-token-only".into()))
        );
        let envelope: Value = serde_json::from_slice(r.body.as_ref().unwrap()).unwrap();
        let doc: Value = serde_json::from_str(envelope["input"].as_str().unwrap()).unwrap();
        match envelope["options"]["moduleId"].as_u64() {
            Some(11) => {
                assert!(doc["paths"].get("/gw-a/users").is_some());
                assert!(doc["paths"].get("/orders").is_none());
                assert!(doc["components"]["schemas"].get("UserA").is_some());
                assert!(doc["components"]["schemas"].get("OrderB").is_none());
            }
            Some(22) => {
                assert!(doc["paths"].get("/orders").is_some());
                assert!(doc["paths"].get("/gw-a/users").is_none());
                assert!(doc["components"]["schemas"].get("OrderB").is_some());
                assert!(doc["components"]["schemas"].get("UserA").is_none());
            }
            other => panic!("unexpected moduleId: {other:?}"),
        }
        Ok(HttpResponse {
            status: 200,
            body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"schemaCreated":1}}}"#.to_vec(),
            ..Default::default()
        })
    });
    h.answer_next_prompt(Some(&["yes"]));
    let reply = view_message(
        &mut ApifoxHelper,
        &h,
        json!({"op":"upload","scope":"project","selected":ids}),
    );
    assert_eq!(reply["op"], "notice", "{reply}");
    let msg = reply["message"].as_str().unwrap();
    assert!(msg.contains("Apifox 模块 11"), "{msg}");
    assert!(msg.contains("Apifox 模块 22"), "{msg}");
    assert_eq!(h.requests().len(), 2);
}

#[test]
fn panel_upload_batch_failure_reports_completed_batches() {
    let h = multi_module_host();
    h.set_secret("apifox_token", "test-token-only");
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&mapped_config()).unwrap(),
    )
    .unwrap();
    let export = scan(&h.invocation(), "project").unwrap();
    let ids: Vec<Value> = export
        .endpoints
        .iter()
        .map(|ep| ep.operation["operationId"].clone())
        .collect();
    h.on_fetch(|r| {
        let envelope: Value = serde_json::from_slice(r.body.as_ref().unwrap()).unwrap();
        if envelope["options"]["moduleId"].as_u64() == Some(11) {
            Ok(HttpResponse {
                status: 200,
                body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"schemaCreated":1}}}"#.to_vec(),
                ..Default::default()
            })
        } else {
            Ok(HttpResponse {
                status: 401,
                ..Default::default()
            })
        }
    });
    h.answer_next_prompt(Some(&["yes"]));
    let reply = view_message(
        &mut ApifoxHelper,
        &h,
        json!({"op":"upload","scope":"project","selected":ids}),
    );
    assert_eq!(reply["op"], "error", "{reply}");
    let msg = reply["message"].as_str().unwrap();
    assert!(msg.contains("已完成"), "{msg}");
    assert!(msg.contains("第 2/2 批"), "{msg}");
    assert!(msg.contains("Apifox 模块 22"), "{msg}");
    assert_eq!(h.requests().len(), 2);
}

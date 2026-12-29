//! 模块映射回归：Apifox 模块列表协议、前缀归一化、子模块 .apifox-helper.properties、分批上传与冲突检测。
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
            apifox_module: Some("11".into()),
            prefix: "/gw-a".into(),
        },
    );
    config.module_settings.insert(
        "svc-b".into(),
        ModuleTarget {
            apifox_module: Some("22".into()),
            prefix: String::new(),
        },
    );
    config
}

#[test]
fn module_list_request_matches_official_protocol_and_validates_project_id() {
    let config = Config {
        project_id: "42".into(),
        ..Default::default()
    };
    let r = apifox::module_list_request(&config).unwrap();
    assert_eq!(r.method, "GET");
    assert!(r.body.is_none());
    assert_eq!(r.url, "https://api.apifox.com/api/v1/projects/42/modules");
    assert!(!r.url.contains("secret"));
    assert!(r.headers.contains(&("X-Project-Id".into(), "42".into())));
    assert!(
        r.headers
            .contains(&("X-Client-Version".into(), "2.7.17".into()))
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
        "https://internal.example:8443/gateway/api/v1/projects/42/modules"
    );
    assert!(r.headers.contains(&(
        "Authorization".into(),
        format!(
            "Bearer {{{{secret:{}}}}}",
            apifox::private_token_secret_name("https://internal.example:8443/gateway")
        )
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
fn module_parser_handles_default_sorting_large_ids_and_module_errors() {
    let rows = json!({
        "data": [
            {"id": 22, "name": "订单", "type": "NORMAL"},
            {"id": "12", "name": "用户", "type": "DEFAULT"},
            {"id": 12, "name": "用户", "type": "DEFAULT"},
            {"id": "9007199254740993", "name": "大 ID"}
        ]
    });
    let modules = apifox::parse_modules(200, &rows.to_string()).unwrap();
    assert_eq!(modules.len(), 3);
    assert_eq!(modules[0].id, "12");
    assert!(modules[0].is_default);
    assert_eq!(modules[1].id, "9007199254740993");
    assert!(!modules[1].is_default);
    assert_eq!(modules[2].id, "22");

    assert!(
        apifox::parse_modules(200, r#"{"data":[]}"#)
            .unwrap()
            .is_empty()
    );

    let err_404 = apifox::parse_modules(404, "{}").unwrap_err().to_string();
    assert!(err_404.contains("模块"), "{err_404}");
    assert!(err_404.contains("手动填写模块 ID"), "{err_404}");
    assert!(!err_404.contains("手动填写项目 ID"), "{err_404}");

    for (status, body) in [
        (401, "{}"),
        (403, "{}"),
        (404, "{}"),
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
fn normalize_prefix_adds_slash_and_rejects_injection_and_templates() {
    for (raw, expected) in [
        ("", ""),
        ("   ", ""),
        ("/", ""),
        ("///", ""),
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
        "/${server.servlet.context-path}",
        "/#{expr}",
        "/a//b",
        "/a\nb",
    ] {
        assert!(apifox::normalize_prefix(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn switching_project_or_server_clears_remote_module_ids_and_keeps_prefixes() {
    let mut config = mapped_config();
    config.set_project_id("123");
    assert_eq!(
        config.module_settings["svc-a"].apifox_module.as_deref(),
        Some("11")
    );
    config.set_project_id("999");
    assert_eq!(config.module_settings["svc-a"].apifox_module, None);
    assert_eq!(config.module_settings["svc-a"].prefix, "/gw-a");
    assert!(!config.module_settings.contains_key("svc-b"));

    let h = MockHost::install().with_capabilities(&["storage", "project.read"]);
    let mut p = ApifoxHelper;
    view_message(
        &mut p,
        &h,
        json!({
            "op": "save-config",
            "config": {
                "project_id": "123",
                "module_settings": {
                    "svc-a": {"apifox_module": "9007199254740993", "prefix": "gw-a/"},
                    "svc-b": {"apifox_module": "22", "prefix": ""}
                }
            }
        }),
    );
    let stored = load_config(&h.invocation()).unwrap();
    assert_eq!(
        stored.module_settings["svc-a"].apifox_module.as_deref(),
        Some("9007199254740993")
    );
    assert_eq!(stored.module_settings["svc-a"].prefix, "/gw-a");

    // 不带 module_settings 切换项目时清空远端模块 ID，保留本地前缀
    view_message(
        &mut p,
        &h,
        json!({"op": "save-config", "config": {"project_id": "456"}}),
    );
    let after_project_switch = load_config(&h.invocation()).unwrap();
    assert_eq!(
        after_project_switch.module_settings["svc-a"].apifox_module,
        None
    );
    assert_eq!(
        after_project_switch.module_settings["svc-a"].prefix,
        "/gw-a"
    );
    assert!(!after_project_switch.module_settings.contains_key("svc-b"));

    // 同一保存请求同时切项目并提交新 module_settings 时，直接保存新映射
    let saved = view_message(
        &mut p,
        &h,
        json!({
            "op": "save-config",
            "config": {
                "project_id": "789",
                "module_settings": {
                    "svc-a": {"apifox_module": "33", "prefix": "/shop"}
                }
            }
        }),
    );
    assert_eq!(saved["saved"], true);
    let after_atomic = load_config(&h.invocation()).unwrap();
    assert_eq!(after_atomic.project_id, "789");
    assert_eq!(
        after_atomic.module_settings["svc-a"]
            .apifox_module
            .as_deref(),
        Some("33")
    );
    assert_eq!(after_atomic.module_settings["svc-a"].prefix, "/shop");
}

#[test]
fn legacy_config_and_integer_module_id_still_load_and_validate() {
    let legacy: Config = serde_json::from_str(r#"{"project_id":"123","module":44}"#).unwrap();
    assert!(legacy.module_settings.is_empty());
    legacy.validate().unwrap();

    let with_int: Config = serde_json::from_str(
        r#"{"project_id":"123","module_settings":{"svc-a":{"apifox_module":11,"prefix":"/shop"}}}"#,
    )
    .unwrap();
    assert_eq!(
        with_int.module_settings["svc-a"].apifox_module.as_deref(),
        Some("11")
    );
    with_int.validate().unwrap();
}

#[test]
fn submodule_properties_static_class_prefix_path_and_sidebar_override() {
    let h = multi_module_host();
    h.add_file(".apifox-helper.properties", "class.prefix.path=root-gw");
    h.add_file(
        "svc-a/.apifox-helper.properties",
        "class.prefix.path=shop\nfield.ignore=@a.Hidden",
    );
    h.add_file(
        "svc-b/.apifox-helper.properties",
        "class.prefix.path=${server.servlet.context-path}",
    );

    let export = scan(&h.invocation(), "project").unwrap();
    assert_eq!(
        export.rule_prefixes.get("").map(String::as_str),
        Some("/root-gw")
    );
    assert_eq!(
        export.rule_prefixes.get("svc-a").map(String::as_str),
        Some("/shop")
    );
    assert!(!export.rule_prefixes.contains_key("svc-b"));
    assert!(
        export
            .warnings
            .iter()
            .any(|w| w.contains("svc-b/.apifox-helper.properties")
                && w.contains("class.prefix.path"))
    );

    // 侧栏未填前缀时沿用 .apifox-helper.properties；svc-b 回退到根目录规则；svc-a 如填侧栏前缀则覆盖而非叠加
    let mut cfg = Config {
        project_id: "123".into(),
        ..Default::default()
    };
    let batches = upload_batches(&cfg, &export).unwrap();
    assert_eq!(batches.len(), 1);
    assert!(batches[0].document["paths"].get("/shop/users").is_some());
    assert!(
        batches[0].document["paths"]
            .get("/root-gw/orders")
            .is_some()
    );

    cfg.module_settings.insert(
        "svc-a".into(),
        ModuleTarget {
            apifox_module: None,
            prefix: "/custom".into(),
        },
    );
    let overridden = upload_batches(&cfg, &export).unwrap();
    assert!(
        overridden[0].document["paths"]
            .get("/custom/users")
            .is_some()
    );
    assert!(
        overridden[0].document["paths"]
            .get("/custom/shop/users")
            .is_none()
    );
}

#[test]
fn upload_batches_handle_root_path_pruning_and_route_collisions() {
    let h = MockHost::install().with_capabilities(&["project.read", "storage"]);
    h.add_file(
        "svc-a/src/main/java/A.java",
        r#"package a; @RestController class A { @GetMapping("/") public UserA root(){return null;} } class UserA { private String name; }"#,
    );
    h.add_file(
        "svc-b/src/main/java/B.java",
        r#"package b; @RestController class B { @GetMapping("/shop") public OrderB shop(){return null;} } class OrderB { private int count; }"#,
    );
    let export = scan(&h.invocation(), "project").unwrap();

    // 根路径 "/" 加上 "/shop" 前缀应生成 "/shop"，不产生 "/shop/"
    let mut no_collision = Config {
        project_id: "123".into(),
        ..Default::default()
    };
    no_collision.module_settings.insert(
        "svc-a".into(),
        ModuleTarget {
            apifox_module: Some("11".into()),
            prefix: "/shop".into(),
        },
    );
    no_collision.module_settings.insert(
        "svc-b".into(),
        ModuleTarget {
            apifox_module: Some("22".into()),
            prefix: String::new(),
        },
    );
    let batches = upload_batches(&no_collision, &export).unwrap();
    assert_eq!(batches.len(), 2);
    assert!(batches[0].document["paths"].get("/shop").is_some());
    assert!(batches[0].document["paths"].get("/shop/").is_none());
    let schemas0 = batches[0].document["components"]["schemas"]
        .as_object()
        .unwrap();
    assert!(schemas0.contains_key("UserA"));
    assert!(!schemas0.contains_key("OrderB"));

    // 两个模块映射到同一 Apifox 模块且拼接前缀后碰撞，必须阻止上传
    no_collision
        .module_settings
        .get_mut("svc-b")
        .unwrap()
        .apifox_module = Some("11".into());
    let err = upload_batches(&no_collision, &export)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("路由冲突"), "{err}");
    assert!(err.contains("GET /shop"), "{err}");
}

#[test]
fn same_route_in_different_modules_uploads_when_targets_or_prefixes_differ() {
    let h = MockHost::install().with_capabilities(&["project.read", "storage"]);
    let controller = |pkg, dto| {
        format!(
            "package {pkg}; @RestController class C {{ @GetMapping(\"/comment/commentDetail\") public {dto} detail(){{return null;}} }} class {dto} {{ public int id; }}"
        )
    };
    h.add_file(
        "video/video-web/src/main/java/VideoCommentController.java",
        &controller("video.web", "WebDetail"),
    );
    h.add_file(
        "video/video-app/src/main/java/AppCommentController.java",
        &controller("video.app", "AppDetail"),
    );
    let export = scan(&h.invocation(), "project").unwrap();
    assert_eq!(export.endpoints.len(), 2);

    let ids: Vec<_> = export
        .endpoints
        .iter()
        .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
        .collect();
    let export = apifox_helper_openidea::plugin::filter_export(export, &ids).unwrap();
    assert_eq!(
        export.document["paths"]["/comment/commentDetail"]["get"]["operationId"],
        ids[0]
    );
    let check = |doc: &Value, prefix: &str, dto: &str| {
        let path = format!("{prefix}/comment/commentDetail");
        let reference =
            doc["paths"][path]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
                ["$ref"]
                .as_str()
                .unwrap();
        assert_eq!(reference, format!("#/components/schemas/{dto}"));
        assert_eq!(
            doc.pointer(&reference[1..]).unwrap()["properties"]["id"]["type"],
            "integer"
        );
    };

    let blocked = Config {
        project_id: "123".into(),
        ..Default::default()
    };
    let err = upload_batches(&blocked, &export).err().unwrap().to_string();
    assert!(err.contains("路由冲突"), "{err}");
    assert!(err.contains("GET /comment/commentDetail"), "{err}");

    let mut split = blocked.clone();
    split.module_settings.insert(
        "video/video-web".into(),
        ModuleTarget {
            apifox_module: Some("11".into()),
            prefix: String::new(),
        },
    );
    split.module_settings.insert(
        "video/video-app".into(),
        ModuleTarget {
            apifox_module: Some("22".into()),
            prefix: String::new(),
        },
    );
    let batches = upload_batches(&split, &export).unwrap();
    assert_eq!(batches.len(), 2);
    check(&batches[0].document, "", "WebDetail");
    check(&batches[1].document, "", "AppDetail");
    for batch in &batches {
        assert_eq!(
            batch.document["components"]["schemas"]
                .as_object()
                .unwrap()
                .len(),
            1
        );
    }

    let mut prefixed = blocked.clone();
    prefixed.module_settings.insert(
        "video/video-web".into(),
        ModuleTarget {
            apifox_module: Some("11".into()),
            prefix: "/web".into(),
        },
    );
    prefixed.module_settings.insert(
        "video/video-app".into(),
        ModuleTarget {
            apifox_module: Some("11".into()),
            prefix: "/app".into(),
        },
    );
    let batches = upload_batches(&prefixed, &export).unwrap();
    assert_eq!(batches.len(), 1);
    check(&batches[0].document, "/web", "WebDetail");
    check(&batches[0].document, "/app", "AppDetail");
}

#[test]
fn panel_lists_modules_and_executes_batch_upload_and_failure_reporting() {
    let h = multi_module_host();
    h.set_secret("apifox_token", "test-token-only");
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&mapped_config()).unwrap(),
    )
    .unwrap();
    let mut p = ApifoxHelper;

    h.on_fetch(|r| {
        assert_eq!(r.method, "GET");
        assert_eq!(r.url, "https://api.apifox.com/api/v1/projects/777/modules");
        assert!(r.headers.contains(&("X-Project-Id".into(), "777".into())));
        assert!(
            r.headers
                .contains(&("X-Client-Version".into(), "2.7.17".into()))
        );
        assert!(
            r.headers
                .contains(&("Authorization".into(), "Bearer test-token-only".into()))
        );
        Ok(HttpResponse {
            status: 200,
            body: r#"{"data":[{"id":22,"name":"订单","type":"NORMAL"},{"id":11,"name":"用户","type":"DEFAULT"}]}"#
                .as_bytes()
                .to_vec(),
            ..Default::default()
        })
    });
    let reply = view_message(&mut p, &h, json!({"op":"list-modules","project_id":"777"}));
    assert_eq!(reply["op"], "modules");
    assert_eq!(reply["project_id"], "777");
    assert_eq!(reply["private_api_url"], "");
    assert_eq!(reply["modules"][0]["name"], "用户");
    assert_eq!(reply["modules"][0]["is_default"], true);
    assert_eq!(reply["modules"][1]["id"], "22");
    assert!(!reply.to_string().contains("test-token-only"));
    assert_eq!(load_config(&h.invocation()).unwrap().project_id, "123");

    let export = scan(&h.invocation(), "project").unwrap();
    let ids: Vec<Value> = export
        .endpoints
        .iter()
        .map(|ep| ep.operation["operationId"].clone())
        .collect();
    h.on_fetch(|r| {
        let envelope: Value = serde_json::from_slice(r.body.as_ref().unwrap()).unwrap();
        let doc: Value = serde_json::from_str(envelope["input"].as_str().unwrap()).unwrap();
        if envelope["options"]["moduleId"].as_u64() == Some(11) {
            assert!(doc["paths"].get("/gw-a/users").is_some());
            assert!(doc["paths"].get("/orders").is_none());
            Ok(HttpResponse {
                status: 200,
                body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"schemaCreated":1}}}"#.to_vec(),
                ..Default::default()
            })
        } else {
            assert_eq!(envelope["options"]["moduleId"].as_u64(), Some(22));
            Ok(HttpResponse {
                status: 401,
                ..Default::default()
            })
        }
    });
    h.answer_next_prompt(Some(&["yes"]));
    let reply = view_message(
        &mut p,
        &h,
        json!({"op":"upload","scope":"project","selected":ids}),
    );
    assert_eq!(reply["op"], "error", "{reply}");
    let msg = reply["message"].as_str().unwrap();
    assert!(msg.contains("已完成"), "{msg}");
    assert!(msg.contains("第 2/2 批"), "{msg}");
    assert!(msg.contains("Apifox 模块 22"), "{msg}");
}

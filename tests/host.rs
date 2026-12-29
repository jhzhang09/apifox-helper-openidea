use apifox_helper_openidea::{
    apifox::{self, Config},
    plugin::{ApifoxHelper, debug_request, filter_export, scan},
};
use openidea_plugin::views::{Body, ViewEvent, Views};
use openidea_plugin::{Error, Plugin, host, mock::MockHost};
use serde_json::{Value, json};
const API: &str = r#"package demo; @RestController class Api { @GetMapping("/first") public User first(){return null;} @GetMapping("/second") public User second(){return null;} } class User { private Address address; } class Address { private String city; }"#;
#[test]
fn auto_debug_base_is_project_wide_and_manual_overrides_remain_module_scoped() {
    let h = MockHost::install();
    h.add_file("app/src/main/java/Api.java", API);
    h.add_file(
        "app/src/main/resources/application.yml",
        "server:\n  address: 127.0.0.2\n  port: ${PORT:9091}",
    );
    h.add_file(
        "other/src/main/java/Other.java",
        "@RestController class Other { @GetMapping(\"/other\") String other(){return null;} }",
    );
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(export.endpoints.iter().any(|ep| ep.module_path == "other"));
    assert_eq!(export.detected_url, "http://127.0.0.2:9091");
    assert_eq!(
        scan(&h.invocation(), "project").unwrap().detected_url,
        export.detected_url
    );
    h.add_file(
        "app/src/main/resources/application.yml",
        "server:\n  port: 9898",
    );
    assert_eq!(
        scan(&h.invocation(), "project").unwrap().detected_url,
        "http://localhost:9898"
    );
    let mut plugin = ApifoxHelper;
    let saved = view_message(
        &mut plugin,
        &h,
        json!({"op":"save-debug","modulePath":"app","baseUrl":"https://localhost:9443","headers":"{}"}),
    );
    assert_eq!(saved["module_urls"]["app"], "https://localhost:9443");
    let saved = view_message(
        &mut plugin,
        &h,
        json!({"op":"save-config","config":{"project_id":"123"}}),
    );
    assert_eq!(
        saved["config"]["module_urls"]["app"],
        "https://localhost:9443"
    );
    let cleared = view_message(
        &mut plugin,
        &h,
        json!({"op":"save-debug","modulePath":"app","baseUrl":"","headers":""}),
    );
    assert_eq!(cleared["module_urls"]["app"], "");
}

#[test]
fn scans_project_selected_directory_and_unsaved_buffers() {
    let h = MockHost::install();
    h.add_file("src/Api.java", API);
    h.select_paths(&["/project/src"]);
    let export = scan(&h.invocation(), "selection").unwrap();
    assert_eq!(export.endpoints.len(), 2);
    h.open_editor(
        "/project/src/Api.java",
        "java",
        &API.replace("/first", "/edited"),
        &[(0, 0, 0, 0)],
    );
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(export.document["paths"].get("/edited").is_some());
    assert!(export.document["paths"].get("/first").is_none());
}
#[test]
fn denied_project_access_does_not_produce_success() {
    let h = MockHost::install().with_capabilities(&[]);
    h.add_file("Api.java", API);
    assert!(matches!(
        scan(&h.invocation(), "project"),
        Err(Error::Denied(_))
    ));
}
#[test]
fn partial_export_keeps_project_rule_warnings() {
    let host = MockHost::install();
    host.add_file("Api.java", API);
    host.add_file(".apifox-helper.properties", "field.ignore=invalid");
    let full = scan(&host.invocation(), "project").unwrap();
    let id = full.endpoints[0].operation["operationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let filtered = filter_export(full, &[id]).unwrap();
    assert!(
        filtered
            .warnings
            .iter()
            .any(|msg| msg.contains("field.ignore"))
    );
}

#[test]
fn stable_ids_filter_selection_and_reject_disappeared_endpoints() {
    let h = MockHost::install();
    h.add_file("Api.java", API);
    let all = scan(&h.invocation(), "project").unwrap();
    let id = all.endpoints[1].operation["operationId"]
        .as_str()
        .unwrap()
        .to_string();
    let part = filter_export(all.clone(), &[id]).unwrap();
    assert_eq!(part.endpoints.len(), 1);
    assert_eq!(part.document["paths"].as_object().unwrap().len(), 1);
    assert!(filter_export(all, &["stale-id".into()]).is_err());
}
#[test]
fn import_payload_uses_official_contract_and_secret_placeholder() {
    let c = Config {
        project_id: "12345".into(),
        endpoint_folder: Some(76),
        schema_folder: Some(60),
        ..Default::default()
    };
    let request = apifox::import_request(&c, &json!({"openapi":"3.0.3"})).unwrap();
    assert_eq!(request.method, "POST");
    assert!(
        request
            .url
            .starts_with("https://api.apifox.com/v1/projects/12345/import-openapi")
    );
    assert!(request.headers.contains(&(
        "Authorization".into(),
        "Bearer {{secret:apifox_token}}".into()
    )));
    let v: Value = serde_json::from_slice(request.body.as_ref().unwrap()).unwrap();
    assert!(v["input"].is_string());
    assert_eq!(v["options"]["deleteUnmatchedResources"], false);
    assert_eq!(v["options"]["targetSchemaFolderId"], 60);
    assert_eq!(v["options"]["targetEndpointFolderId"], 76);
}
#[test]
fn import_errors_and_partial_failures_never_report_success() {
    for (status, body) in [
        (401, "{}"),
        (200, "{}"),
        (
            200,
            r#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"schemaFailed":1}}}"#,
        ),
        (
            200,
            r#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0},"errors":[{"message":"bad schema"}]}}"#,
        ),
    ] {
        assert!(apifox::outcome(status, body).is_err(), "{body}");
    }
    assert!(
        apifox::outcome(
            200,
            r#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0}}}"#
        )
        .unwrap()
        .contains("新增 1")
    );
}
#[test]
fn debug_rejects_other_protocols_header_injection_and_sync_secret() {
    for v in [
        json!({"url":"file:///etc/passwd"}),
        json!({"url":"http://user:password@localhost/"}),
        json!({"url":"http://localhost/","headers":[["x","a\r\nb"]]}),
        json!({"url":"https://example.com/","headers":[["Authorization","Bearer {{secret:apifox_token}}"]]}),
    ] {
        assert!(debug_request(&v).is_err());
    }
    assert_eq!(
        debug_request(&json!({"url":"http://localhost:8080/api","method":"POST","body":"{}"}))
            .unwrap()
            .timeout_ms,
        Some(30000)
    );
}
#[test]
fn renders_panel_and_routes_errors_to_the_page() {
    let h = MockHost::install();
    let mut plugin = ApifoxHelper;
    let view = plugin.render("apifox", None, &h.invocation()).unwrap();
    assert!(matches!(view.body,Body::Html(page) if page.contains("响应模型")));
    plugin
        .handle(
            "apifox",
            ViewEvent::Message(json!({"op":"init"}).to_string()),
            &h.invocation(),
        )
        .unwrap();
    let messages = h.view_messages();
    let v: Value = serde_json::from_str(&messages.last().unwrap().1).unwrap();
    assert_eq!(v["op"], "config");
    plugin
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({"op":"scan","scope":"project","projectRoot":"/project"}).to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
    let v: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(v["op"], "error");
    assert!(
        plugin
            .run_command("not-found", &h.invocation(), None)
            .is_err()
    );
}
#[test]
fn manifest_has_matching_commands_views_and_secret() {
    let manifest: toml::Value = toml::from_str(include_str!("../plugin.toml")).unwrap();
    assert_eq!(manifest["id"].as_str(), Some("jhzhang.apifox-helper"));
    assert_eq!(
        manifest["contributes"]["commands"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(
        manifest["contributes"]["views"][0]["id"].as_str(),
        Some("apifox")
    );
    assert_eq!(manifest["engines"]["openidea"].as_str(), Some("^1.26"));
    let secrets = manifest["contributes"]["secrets"].as_array().unwrap();
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0]["name"].as_str(), Some("apifox_token"));
    let secret_groups = manifest["contributes"]["secretGroups"].as_array().unwrap();
    assert_eq!(secret_groups.len(), 1);
    assert_eq!(
        secret_groups[0]["name"].as_str(),
        Some("apifox_private_token")
    );
    let _ = host::storage::keys;
}
#[test]
fn upload_requires_confirmation_and_host_replaces_secret_without_uploading_source() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.add_file("Api.java", API);
    h.select_paths(&["Api.java"]);
    h.set_secret("apifox_token", "test-token-only");
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "123".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    h.on_fetch(|req|{assert!(req.headers.contains(&("Authorization".into(),"Bearer test-token-only".into())));let v:Value=serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();let d:Value=serde_json::from_str(v["input"].as_str().unwrap()).unwrap();assert!(d["components"]["schemas"].is_object());assert!(!v["input"].as_str().unwrap().contains("return null"));Ok(openidea_plugin::HttpResponse{status:200,body:br#"{"data":{"counters":{"endpointCreated":2,"endpointUpdated":0,"schemaCreated":2}}}"#.to_vec(),..Default::default()})});
    let mut plugin = ApifoxHelper;
    assert!(
        plugin
            .run_command("upload", &h.invocation(), None)
            .unwrap()
            .is_none()
    );
    assert!(h.requests().is_empty());
    h.answer_next_prompt(Some(&["yes"]));
    assert!(
        plugin
            .run_command("upload", &h.invocation(), None)
            .unwrap()
            .unwrap()
            .contains("新增 2")
    );
    assert_eq!(h.requests().len(), 1);
}
#[test]
fn upload_uses_bound_enum_values_and_unambiguous_static_routes() {
    for (imports, ambiguous) in [
        (
            "import static wrong.Routes.*; import static good.Routes.PATH;",
            false,
        ),
        (
            "import static good.Routes.PATH; import static wrong.Routes.*;",
            false,
        ),
        (
            "import static good.Routes.*; import static wrong.Routes.*;",
            true,
        ),
    ] {
        for (ty, args, expected, getter) in [
            ("String", "\"A_CODE\"", json!(["A_CODE"]), false),
            ("int", "10", json!([10]), true),
            ("int", "10", Value::Null, false),
        ] {
            let h = MockHost::install().with_capabilities(&[
                "project.read",
                "storage",
                "editor.read",
                "secrets",
                "net:api.apifox.com",
            ]);
            for (pkg, path) in [("good", "right"), ("wrong", "wrong")] {
                h.add_file(&format!("{pkg}/Routes.java"), &format!("package {pkg}; public class Routes {{ public static final String PATH = \"/{path}\"; }}"));
            }
            let marker = if getter { "" } else { "@JsonValue" };
            let accessor = if getter {
                "@JsonValue public int value(){ return this.code; }"
            } else {
                ""
            };
            let rhs = if expected.is_null() { "arg + 1" } else { "arg" };
            h.add_file("State.java",&format!("enum State {{ A({args}, \"Alpha\"); final String label; {marker} final {ty} code; State({ty} arg,String description) {{ this.code={rhs}; this.label=description; }} {accessor} }}"));
            h.add_file("Api.java",&format!("{imports} @RestController class Api {{ @GetMapping(PATH) public State route() {{ return null; }} }}"));
            h.select_paths(&["Api.java"]);
            h.set_secret("apifox_token", "mock");
            host::storage::set("config:/project", r#"{"project_id":"123"}"#).unwrap();
            h.answer_next_prompt(Some(&["yes"]));
            let blocked = ambiguous || expected.is_null();
            h.on_fetch(move |request| {
                let envelope: Value =
                    serde_json::from_slice(request.body.as_ref().unwrap()).unwrap();
                let doc: Value = serde_json::from_str(envelope["input"].as_str().unwrap()).unwrap();
                assert_eq!(
                    doc["paths"].as_object().unwrap().keys().collect::<Vec<_>>(),
                    ["/right"]
                );
                assert!(
                    doc["components"]["schemas"]
                        .as_object()
                        .unwrap()
                        .values()
                        .any(|schema| schema["enum"] == expected)
                );
                Ok(openidea_plugin::HttpResponse {
                    status: 200,
                    body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"schemaCreated":1}}}"#.to_vec(),
                    ..Default::default()
                })
            });
            let outcome = ApifoxHelper.run_command("upload", &h.invocation(), None);
            assert_eq!(outcome.is_err(), blocked, "{outcome:?}");
            assert_eq!(h.requests().len(), usize::from(!blocked));
        }
    }
}
#[test]
fn malformed_sources_and_unsupported_legacy_rules_are_visible() {
    let h = MockHost::install();
    h.add_file("Api.java", "class Api {");
    assert!(
        scan(&h.invocation(), "project")
            .unwrap_err()
            .to_string()
            .contains("未闭合")
    );
    h.add_file("Api.java", API);
    h.add_file(".apifox-helper.properties","param.ignore=@org.springframework.web.bind.annotation.RequestAttribute\nfield.doc=groovy:someScript\n");
    let r = scan(&h.invocation(), "project").unwrap();
    assert!(r.warnings.iter().any(|w| w.contains("field.doc")));
}
#[test]
fn selected_endpoints_only_include_reachable_models() {
    let h = MockHost::install();
    h.add_file("Api.java",r#"@RestController class Api { @GetMapping("/u") public User user(){return null;} @GetMapping("/o") public Other other(){return null;} } class User { private Address address; } class Address { private User owner; } class Other { private int count; }"#);
    let all = scan(&h.invocation(), "project").unwrap();
    let id = all
        .endpoints
        .iter()
        .find(|e| e.path == "/u")
        .unwrap()
        .operation["operationId"]
        .as_str()
        .unwrap()
        .to_string();
    let part = filter_export(all, &[id]).unwrap();
    let schemas = part.document["components"]["schemas"].as_object().unwrap();
    assert_eq!(schemas.len(), 2);
    assert!(schemas.contains_key("User"));
    assert!(schemas.contains_key("Address"));
    assert!(!schemas.contains_key("Other"));
}

#[test]
fn structure_notices_do_not_block_explicitly_confirmed_sync() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.add_file("Api.java",r#"@RestController class Api{ @GetMapping("/raw") public R raw(){return null;} } class R<T>{private T data;}"#);
    h.select_paths(&["Api.java"]);
    h.set_secret("apifox_token", "test-only");
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "123".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let export = scan(&h.invocation(), "selection").unwrap();
    assert!(export.warnings.is_empty());
    assert_eq!(export.notices.len(), 1);
    h.on_fetch(|_| {
        Ok(openidea_plugin::HttpResponse {
            status: 200,
            body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0}}}"#.to_vec(),
            ..Default::default()
        })
    });
    h.answer_next_prompt(Some(&["yes"]));
    assert!(
        ApifoxHelper
            .run_command("upload", &h.invocation(), None)
            .unwrap()
            .unwrap()
            .contains("新增 1")
    );
    assert_eq!(h.requests().len(), 1);
}

#[test]
fn navigation_metadata_uses_source_package_controller_and_maven_artifact() {
    let h = MockHost::install();
    h.add_file("sample-web/pom.xml",r#"<project><parent><artifactId>parent-name</artifactId></parent><!-- <artifactId>comment</artifactId> --><artifactId>sample-server</artifactId><dependencies><dependency><artifactId>dependency-name</artifactId></dependency></dependencies></project>"#);
    h.add_file("sample-web/src/main/java/demo/AdminController.java",r#"package demo.web; @Tag(name="用户管理") @RestController class AdminController { @GetMapping("/users") public void users(){} }"#);
    let export = scan(&h.invocation(), "project").unwrap();
    let e = &export.endpoints[0];
    assert_eq!(e.module, "sample-server");
    assert_eq!(e.module_path, "sample-web");
    assert_eq!(e.package, "demo.web");
    assert_eq!(e.controller, "AdminController");
    assert_eq!(e.controller_name, "用户管理");
    assert!(
        export.document["paths"]["/users"]["get"]
            .get("module")
            .is_none()
    );
}

#[test]
fn maven_module_name_falls_back_for_missing_or_unresolved_artifact() {
    use apifox_helper_openidea::navigation::pom_artifact_id;
    assert_eq!(
        pom_artifact_id("<project><parent><artifactId>parent</artifactId></parent></project>"),
        None
    );
    assert_eq!(
        pom_artifact_id("<project><artifactId>${custom.name}</artifactId></project>"),
        None
    );
    assert_eq!(
        pom_artifact_id(
            "<?xml version=\"1.0\"?><m:project><m:artifactId>module-a</m:artifactId></m:project>"
        ),
        Some("module-a".into())
    );
    let h = MockHost::install();
    h.add_file("services/web/src/main/java/Api.java", API);
    let export = scan(&h.invocation(), "project").unwrap();
    assert_eq!(export.endpoints[0].module, "web");
}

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
#[test]
fn context_exports_only_requested_interfaces_and_preserves_format_and_overwrite_checks() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
    ]);
    h.add_file("Api.java", API);
    let export = scan(&h.invocation(), "project").unwrap();
    let id = export.endpoints[1].operation["operationId"].clone();
    let mut p = ApifoxHelper;
    let request = json!({"op":"export","scope":"project","selected":[id],"format":"yaml"});
    assert_eq!(view_message(&mut p, &h, request.clone())["op"], "notice");
    let project = h.invocation().project().unwrap();
    let yaml = project.read_file("apifox-openapi.yaml").unwrap();
    assert!(yaml.starts_with("\"openapi\": \"3.0.3\""));
    assert!(yaml.contains("\"/second\":"));
    assert!(!yaml.contains("\"/first\":"));
    assert_eq!(view_message(&mut p, &h, request.clone())["op"], "error");
    assert_eq!(project.read_file("apifox-openapi.yaml").unwrap(), yaml);
    h.answer_next_prompt(Some(&["yes"]));
    assert_eq!(view_message(&mut p, &h, request)["op"], "notice");
    assert_eq!(
        view_message(
            &mut p,
            &h,
            json!({"op":"export","scope":"project","selected":[id],"format":"json"})
        )["op"],
        "notice"
    );
    let json: Value =
        serde_json::from_str(&project.read_file("apifox-openapi.json").unwrap()).unwrap();
    assert_eq!(json["paths"].as_object().unwrap().len(), 1);
    assert!(json["paths"].get("/second").is_some());
    assert_eq!(
        view_message(
            &mut p,
            &h,
            json!({"op":"export","scope":"project","selected":[id],"format":"xml"})
        )["op"],
        "error"
    );
}
#[test]
fn navigation_resolves_fresh_source_lines_and_rejects_unknown_interface_ids() {
    let h = MockHost::install();
    h.add_file("Api.java", API);
    let e = scan(&h.invocation(), "project").unwrap();
    let id = e.endpoints[0].operation["operationId"].clone();
    h.add_file("Api.java", &format!("\n\n\n{API}"));
    let mut p = ApifoxHelper;
    assert_eq!(
        view_message(&mut p, &h, json!({"op":"navigate","operationId":id}))["op"],
        "notice"
    );
    assert_eq!(
        h.opened_locations(),
        vec![("/project/Api.java".into(), 3, 0)]
    );
    assert_eq!(
        view_message(&mut p, &h, json!({"op":"navigate","operationId":"invalid"}))["op"],
        "error"
    );
    assert_eq!(h.opened_locations().len(), 1);
}
#[test]
fn project_scan_excludes_tests_before_parsing_and_type_lookup() {
    let h = MockHost::install();
    h.add_file("app/src/main/java/Api.java", API);
    h.add_file("app/src/test/java/Broken.java", "class Broken {");
    h.add_file(
        "app/src/test/java/User.java",
        "class User {private Missing onlyInTest;}",
    );
    h.add_file("app/src/test/resources/application.yml", "not: [valid");
    let r = scan(&h.invocation(), "project").unwrap();
    assert!(r.warnings.is_empty());
    assert_eq!(r.endpoints.len(), 2);
    assert!(!r.document.to_string().contains("onlyInTest"));
}
#[test]
fn default_panel_scan_is_project_wide_and_uses_application_config() {
    let h = MockHost::install();
    h.add_file("app/src/main/java/Api.java", API);
    h.add_file(
        "app/src/main/java/Sse.java",
        r#"@RestController class Sse{ @GetMapping("${sse.path}/close") public void close(){} }"#,
    );
    h.add_file(
        "app/src/main/resources/application.yml",
        "sse:\n  path: /resource/sse",
    );
    h.select_paths(&["app/src/main/java/Api.java"]);
    let r = view_message(&mut ApifoxHelper, &h, json!({"op":"scan"}));
    assert_eq!(r["op"], "scan");
    assert_eq!(r["export"]["endpoints"].as_array().unwrap().len(), 3);
    assert_eq!(r["export"]["warnings"], json!([]));
    assert!(
        r["export"]["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|ep| ep["path"] == "/resource/sse/close")
    );
    assert_eq!(r["export"]["document"]["paths"], json!({}));
}
#[test]
fn project_config_survives_new_plugin_instances_and_is_scoped_by_local_root() {
    let h = MockHost::install();
    let mut plugin = ApifoxHelper;
    let config = json!({"project_id":"12345","endpoint_folder":76,"schema_folder":60,"title":"测试项目","base_url":"http://localhost:9000"});
    let saved = view_message(&mut plugin, &h, json!({"op":"save-config","config":config}));
    assert_eq!(saved["op"], "config");
    assert_eq!(saved["message"], "配置已保存");
    assert_eq!(saved["projectRoot"], "/project");
    assert_eq!(saved["config"]["project_id"], "12345");
    let mut reopened = ApifoxHelper;
    let state = view_message(&mut reopened, &h, json!({"op":"init"}));
    assert_eq!(state["config"]["project_id"], "12345");
    assert_eq!(state["config"]["endpoint_folder"], 76);
    h.set_project_root(Some("/another-project"));
    assert_eq!(
        view_message(&mut reopened, &h, json!({"op":"init"}))["config"]["project_id"],
        ""
    );
    h.set_project_root(Some("/project"));
    assert_eq!(
        view_message(&mut reopened, &h, json!({"op":"init"}))["config"]["project_id"],
        "12345"
    );
}
#[test]
fn render_embeds_saved_config_without_exposing_secret_or_allowing_script_injection() {
    let h = MockHost::install().with_capabilities(&["project.read", "storage", "secrets"]);
    h.set_secret("apifox_token", "secret-test-token");
    let config = Config {
        project_id: "12345".into(),
        title: "</script><script>injected()</script>\u{2028}".into(),
        ..Default::default()
    };
    host::storage::set("config:/project", &serde_json::to_string(&config).unwrap()).unwrap();
    let view = ApifoxHelper
        .render("apifox", None, &h.invocation())
        .unwrap();
    let Body::Html(page) = view.body else {
        panic!("HTML 侧栏")
    };
    assert!(page.contains(r#""project_id":"12345""#));
    assert!(page.contains(r#""projectRoot":"/project""#));
    assert!(!page.contains("__APIFOX_CONFIG__"));
    assert!(!page.contains("secret-test-token"));
    assert!(!page.contains("</script><script>injected()"));
    assert!(page.contains("\\u003c/script>"));
}
#[test]
fn invalid_config_save_does_not_replace_existing_storage() {
    let h = MockHost::install();
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "12345".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let response = view_message(
        &mut ApifoxHelper,
        &h,
        json!({"op":"save-config","config":{"project_id":"invalid"}}),
    );
    assert_eq!(response["op"], "error");
    assert_eq!(
        apifox_helper_openidea::plugin::load_config(&h.invocation())
            .unwrap()
            .project_id,
        "12345"
    );
}

#[test]
fn filter_export_isolates_warnings_per_selected_endpoint() {
    let h = MockHost::install();
    h.add_file(
        "src/GoodController.java",
        r#"package demo;
import org.springframework.web.bind.annotation.*;
@RestController
@RequestMapping("/good")
public class GoodController {
    @GetMapping("/ok")
    public String ok() { return "ok"; }
}
"#,
    );
    h.add_file(
        "src/BadController.java",
        r#"package demo;
import org.springframework.web.bind.annotation.*;
@RestController
@RequestMapping("/bad")
public class BadController {
    @GetMapping("/bad")
    public MissingDto broken() { return null; }
}
"#,
    );

    let all = scan(&h.invocation(), "project").unwrap();
    assert!(
        !all.warnings.is_empty(),
        "expected warnings from BadController"
    );
    let good_id = all
        .endpoints
        .iter()
        .find(|e| e.path == "/good/ok")
        .expect("good endpoint")
        .operation["operationId"]
        .as_str()
        .unwrap()
        .to_string();

    let filtered = filter_export(all.clone(), &[good_id]).unwrap();
    assert_eq!(filtered.endpoints.len(), 1);
    assert!(
        filtered.warnings.is_empty(),
        "unrelated warnings leaked: {:?}",
        filtered.warnings
    );

    let bad_id = all
        .endpoints
        .iter()
        .find(|e| e.handler.contains("BadController"))
        .expect("bad endpoint")
        .operation["operationId"]
        .as_str()
        .unwrap()
        .to_string();
    let bad_filtered = filter_export(all, &[bad_id]).unwrap();
    assert!(
        !bad_filtered.warnings.is_empty(),
        "bad endpoint should keep its own warnings"
    );
}

#[test]
fn navigate_supports_snapshot_fast_path_and_file_target() {
    let h = MockHost::install();
    h.add_file(
        "src/UsersController.java",
        "package demo;\nimport org.springframework.web.bind.annotation.*;\n@RestController\npublic class UsersController {\n    @GetMapping(\"/users\")\n    public String list() { return \"\"; }\n}\n",
    );
    let mut plugin = ApifoxHelper;
    plugin
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({"op":"scan","scope":"project","projectRoot":"/project"}).to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
    let scan_msg: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    let op_id = scan_msg["export"]["endpoints"][0]["operation"]["operationId"]
        .as_str()
        .unwrap()
        .to_string();

    // Introduce a separate file that would trigger a warning/error if rescanned, then navigate via snapshot.
    h.add_file(
        "src/Broken.java",
        "package demo; class Broken { public void x( ",
    );
    plugin
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({"op":"navigate","operationId":op_id,"projectRoot":"/project"}).to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();

    // Direct navigation by diagnostic file link
    plugin
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({"op":"navigate","file":"src/UsersController.java","line":5,"projectRoot":"/project"})
                    .to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
}

#[test]
fn gradle_settings_and_build_scripts_extract_project_name() {
    use apifox_helper_openidea::navigation::gradle_project_name;

    assert_eq!(
        gradle_project_name("rootProject.name = \"billing-service\"\n"),
        Some("billing-service".to_string())
    );
    assert_eq!(
        gradle_project_name("rootProject.name = 'orders-api'\n"),
        Some("orders-api".to_string())
    );
    assert_eq!(
        gradle_project_name("archivesBaseName = \"legacy-app\""),
        Some("legacy-app".to_string())
    );
    assert_eq!(gradle_project_name("plugins { id(\"java\") }"), None);

    let h = MockHost::install();
    h.add_file("settings.gradle.kts", "rootProject.name = \"gradle-demo\"");
    h.add_file(
        "src/main/java/demo/PingController.java",
        "package demo;\n@RestController\nclass PingController {\n  @GetMapping(\"/ping\") String ping(){return \"ok\";}\n}\n",
    );
    let export = scan(&h.invocation(), "project").unwrap();
    assert_eq!(export.endpoints[0].module, "gradle-demo");
}

#[test]
fn inherited_host_location_points_to_parent_method() {
    use openidea_plugin::endpoints::EndpointsProvider;
    let host = MockHost::install();
    host.add_file(
        "src/Base.java",
        "package demo;\nclass Base {\n@GetMapping(\"/inherited\") String get(){return null;} }",
    );
    host.add_file(
        "src/Api.java",
        "package demo; @RestController class Api extends Base {}",
    );
    let endpoints = ApifoxHelper.endpoints(&host.invocation()).unwrap();
    assert_eq!(endpoints.len(), 1);
    assert_eq!(endpoints[0].location.path, "/project/src/Base.java");
    assert_eq!(endpoints[0].location.range.start.line, 2);
}

#[test]
fn endpoints_and_line_markers_providers_index_spring_methods() {
    use openidea_plugin::endpoints::EndpointsProvider;
    use openidea_plugin::providers::{Document, Providers};

    let h = MockHost::install();
    let code = "package demo;\nimport org.springframework.web.bind.annotation.*;\n@RestController\n@RequestMapping(\"/orders\")\npublic class OrderController {\n    /** 查询订单列表 */\n    @GetMapping(\"/list\")\n    public String list() { return \"\"; }\n}\n";
    h.add_file("src/OrderController.java", code);

    let mut plugin = ApifoxHelper;
    let eps = plugin.endpoints(&h.invocation()).unwrap();
    assert_eq!(eps.len(), 1);
    assert_eq!(eps[0].method.as_deref(), Some("GET"));
    assert_eq!(eps[0].path, "/orders/list");
    assert_eq!(eps[0].location.range.start.line, 6);

    let doc = Document {
        path: "/project/src/OrderController.java".into(),
        language: "java".into(),
        text: code.into(),
        version: 1,
    };
    let markers = plugin.line_markers(&doc);
    assert_eq!(markers.len(), 1);
    assert_eq!(markers[0].line, 6);
    assert!(markers[0].tooltip.contains("GET") && markers[0].tooltip.contains("/orders/list"));
}

#[test]
fn endpoints_and_line_markers_skip_multiline_javadoc_and_kdoc() {
    use openidea_plugin::endpoints::EndpointsProvider;
    use openidea_plugin::providers::{Document, Providers};

    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
    ]);
    let java_code = concat!(
        "package demo;\n",                                     // 0
        "import org.springframework.web.bind.annotation.*;\n", // 1
        "@RestController\n",                                   // 2
        "@RequestMapping(\"/orders\")\n",                      // 3
        "public class DemoController {\n",                     // 4
        "    /**\n",                                           // 5
        "     * 创建订单。\n",                                 // 6
        "     */\n",                                           // 7
        "    @Deprecated\n",                                   // 8
        "    @PostMapping(\"/create\")\n",                     // 9
        "    public String create() { return \"\"; }\n",       // 10
        "\n",                                                  // 11
        "    /// 健康检查\n",                                  // 12
        "    /// 第二行文档注释\n",                            // 13
        "    @GetMapping(\"/ping\")\n",                        // 14
        "    public String ping() { return \"ok\"; }\n",       // 15
        "\n",                                                  // 16
        "    /**\n",                                           // 17
        "     * 无注解辅助方法。\n",                           // 18
        "     */\n",                                           // 19
        "    public String helper() { return \"\"; }\n",       // 20
        "}\n",                                                 // 21
    );
    let kt_code = concat!(
        "package demo\n",                                     // 0
        "import org.springframework.web.bind.annotation.*\n", // 1
        "@RestController\n",                                  // 2
        "@RequestMapping(\"/items\")\n",                      // 3
        "class ItemController {\n",                           // 4
        "    /**\n",                                          // 5
        "     * 查询条目列表。\n",                            // 6
        "     */\n",                                          // 7
        "    @GetMapping(\"/list\")\n",                       // 8
        "    fun items(): String = \"\"\n",                   // 9
        "}\n",                                                // 10
    );
    h.add_file("src/DemoController.java", java_code);
    h.add_file("src/ItemController.kt", kt_code);

    let classes = apifox_helper_openidea::source::parse("src/DemoController.java", java_code);
    let helper = classes[0]
        .methods
        .iter()
        .find(|m| m.name == "helper")
        .expect("helper method");
    assert_eq!(helper.start_line, 17);
    assert_eq!(helper.line, 20);

    let mut plugin = ApifoxHelper;
    let eps = plugin.endpoints(&h.invocation()).unwrap();
    let create_ep = eps.iter().find(|e| e.path == "/orders/create").unwrap();
    let ping_ep = eps.iter().find(|e| e.path == "/orders/ping").unwrap();
    let items_ep = eps.iter().find(|e| e.path == "/items/list").unwrap();
    assert_eq!(create_ep.location.range.start.line, 8);
    assert_eq!(ping_ep.location.range.start.line, 14);
    assert_eq!(items_ep.location.range.start.line, 8);

    let java_markers = plugin.line_markers(&Document {
        path: "/project/src/DemoController.java".into(),
        language: "java".into(),
        text: java_code.into(),
        version: 1,
    });
    assert_eq!(java_markers.len(), 2);
    assert_eq!(java_markers[0].line, 8);
    assert_eq!(java_markers[1].line, 14);

    let kt_markers = plugin.line_markers(&Document {
        path: "/project/src/ItemController.kt".into(),
        language: "kotlin".into(),
        text: kt_code.into(),
        version: 1,
    });
    assert_eq!(kt_markers.len(), 1);
    assert_eq!(kt_markers[0].line, 8);

    // Placing the caret inside leading doc comments must still match the endpoint for cursor commands.
    h.open_editor(
        "/project/src/DemoController.java",
        "java",
        java_code,
        &[(6, 6, 6, 6)],
    );
    let summary = plugin
        .run_command("export-method", &h.invocation(), None)
        .unwrap();
    assert!(summary.is_some(), "export-method summary missing");
    let exported: Value = serde_json::from_str(
        &h.invocation()
            .project()
            .unwrap()
            .read_file("apifox-openapi.json")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exported["paths"].as_object().unwrap().len(), 1);
    assert!(exported["paths"]["/orders/create"]["post"].is_object());

    // `///` doc comments also resolve via `Method.start_line`.
    h.open_editor(
        "/project/src/DemoController.java",
        "java",
        java_code,
        &[(12, 4, 12, 4)],
    );
    plugin
        .run_command("open-panel", &h.invocation(), None)
        .unwrap();
    let focus_msg: Value = h
        .view_messages()
        .iter()
        .filter_map(|(_, raw)| serde_json::from_str::<Value>(raw).ok())
        .rfind(|v| v["op"] == "focus-endpoint")
        .expect("focus-endpoint on /// doc comment");
    assert!(
        focus_msg["operationId"]
            .as_str()
            .unwrap_or("")
            .contains("ping"),
        "focus_msg: {focus_msg}"
    );
}

#[test]
fn copy_handler_and_debug_duration_ms_work_as_expected() {
    use apifox_helper_openidea::plugin::schema_example;

    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "clipboard",
        "net:localhost",
    ]);
    h.on_fetch(|_| {
        Ok(openidea_plugin::HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: br#"{"ok":true}"#.to_vec(),
        })
    });
    let mut plugin = ApifoxHelper;

    plugin
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({"op":"copy","text":"curl http://localhost:8080/ping","label":"cURL","projectRoot":"/project"})
                    .to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
    let notice: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(notice["op"], "notice");

    plugin
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({"op":"debug","method":"GET","url":"http://localhost:8080/ping","headers":[],"body":"","projectRoot":"/project"})
                    .to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
    let resp: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(resp["op"], "response");
    assert!(
        resp["response"]["durationMs"].is_number(),
        "response: {resp}"
    );

    let ex = schema_example(
        &json!({}),
        &json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "example": "alice"},
                "count": {"type": "integer"}
            }
        }),
    );
    assert_eq!(ex["name"], "alice");
    assert_eq!(ex["count"], 0);
}

#[test]
fn open_panel_and_debug_commands_sync_cursor_endpoint_focus() {
    let h = MockHost::install();
    let code = "package demo;\nimport org.springframework.web.bind.annotation.*;\n@RestController\npublic class FocusController {\n    @GetMapping(\"/first\")\n    public String first() { return \"1\"; }\n    @PostMapping(\"/second\")\n    public String second() { return \"2\"; }\n}\n";
    h.add_file("src/FocusController.java", code);
    // Line 6 (0-based) or 7 -> inside `second()`
    h.open_editor(
        "/project/src/FocusController.java",
        "java",
        code,
        &[(6, 4, 6, 4)],
    );

    let mut plugin = ApifoxHelper;
    plugin.run_command("debug", &h.invocation(), None).unwrap();

    let focus_msg: Value = h
        .view_messages()
        .iter()
        .filter_map(|(_, raw)| serde_json::from_str::<Value>(raw).ok())
        .find(|v| v["op"] == "focus-endpoint")
        .expect("focus-endpoint push message");
    assert_eq!(focus_msg["tab"], "debug");
    assert!(
        focus_msg["operationId"]
            .as_str()
            .unwrap_or("")
            .contains("second"),
        "focus_msg: {focus_msg}"
    );

    // Next render consumes INITIAL focusOperationId / focusTab cleanly
    plugin
        .run_command("open-panel", &h.invocation(), None)
        .unwrap();
    let view = plugin.render("apifox", None, &h.invocation()).unwrap();
    if let Body::Html(html) = view.body {
        assert!(
            html.contains("focusOperationId"),
            "rendered HTML missing initial focus"
        );
    } else {
        panic!("expected HTML view");
    }
}

#[test]
fn endpoints_provider_resolves_routes_and_tolerates_unclosed_unrelated_files() {
    use openidea_plugin::endpoints::EndpointsProvider;

    let h = MockHost::install();
    h.add_file(
        "src/Routes.java",
        "package demo; public class Routes { public static final String PREFIX = \"/v1\"; }",
    );
    h.add_file(
        "src/Base.java",
        "package demo; class Base { @GetMapping(\"/inherited\") public String inherited() { return \"\"; } }",
    );
    h.add_file(
        "src/ApiController.java",
        "package demo;\nimport static demo.Routes.PREFIX;\n@RestController\n@RequestMapping(PREFIX)\npublic class ApiController extends Base {\n    @GetMapping(\"${api.path:/items}\")\n    public String items() { return \"\"; }\n    @Hidden\n    @GetMapping(\"/secret\")\n    public String secret() { return \"\"; }\n    @GetMapping(\"${api.path:/items}\")\n    public String dup() { return \"\"; }\n}\n",
    );
    h.add_file("src/Draft.java", "package demo; class Draft { void f(");
    h.add_file(
        "src/main/resources/application.yml",
        "api:\n  path: /items\n",
    );

    let mut plugin = ApifoxHelper;
    let eps = plugin.endpoints(&h.invocation()).unwrap();
    let paths: Vec<_> = eps.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["/v1/items", "/v1/inherited"]);
    assert_eq!(eps[0].location.path, "/project/src/ApiController.java");
    assert_eq!(eps[1].location.path, "/project/src/Base.java");

    // Full scan() isolates the unclosed syntax file as a file-scoped warning instead of failing globally.
    let export = scan(&h.invocation(), "project").expect("full scan should isolate broken files");
    assert!(!export.endpoints.is_empty());
    assert!(
        export.warnings.iter().any(|w| w.contains("src/Draft.java")),
        "expected syntax warning for Draft.java, got {:?}",
        export.warnings
    );
}

#[test]
fn schema_index_preserves_wildcard_generic_and_builtin_resolution() {
    let h = MockHost::install();
    h.add_file(
        "common/R.java",
        "package common; public class R<T> { public int code; public String msg; public T data; }",
    );
    h.add_file(
        "dto/UserDto.java",
        "package dto; public class UserDto { public Long id; public String name; }",
    );
    h.add_file(
        "api/UserController.java",
        "package api;\nimport common.*;\nimport dto.*;\n@RestController\npublic class UserController {\n    @GetMapping(\"/user\")\n    public R<UserDto> get() { return null; }\n}\n",
    );
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(export.warnings.is_empty(), "{:?}", export.warnings);
    let schemas = export.document["components"]["schemas"]
        .as_object()
        .unwrap();
    assert!(schemas.contains_key("RUserDto"));
    assert!(schemas.contains_key("UserDto"));
    assert_eq!(
        schemas["RUserDto"]["properties"]["data"]["allOf"][0]["$ref"],
        "#/components/schemas/UserDto"
    );
    assert_eq!(schemas["UserDto"]["properties"]["id"]["format"], "int64");
}

#[test]
fn upload_allows_confirmed_sync_for_unresolved_external_types_but_blocks_real_errors() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "storage",
        "editor.read",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.add_file(
        "src/ThirdPartyController.java",
        "package demo;\nimport ext.ThirdPartyDto;\n@RestController\npublic class ThirdPartyController {\n    @GetMapping(\"/ext\")\n    public ThirdPartyDto ext() { return null; }\n}\n",
    );
    h.select_paths(&["src/ThirdPartyController.java"]);
    h.set_secret("apifox_token", "mock");
    host::storage::set("config:/project", r#"{"project_id":"123"}"#).unwrap();
    h.on_fetch(|_| {
        Ok(openidea_plugin::HttpResponse {
            status: 200,
            body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"schemaCreated":0}}}"#.to_vec(),
            ..Default::default()
        })
    });

    // Cancelled confirmation should not upload
    assert!(
        ApifoxHelper
            .run_command("upload", &h.invocation(), None)
            .unwrap()
            .is_none()
    );
    assert!(h.requests().is_empty());

    // Confirmed upload succeeds even with unresolved external type warning
    h.answer_next_prompt(Some(&["yes"]));
    let msg = ApifoxHelper
        .run_command("upload", &h.invocation(), None)
        .unwrap()
        .unwrap();
    assert!(msg.contains("新增 1"), "{msg}");
    assert_eq!(h.requests().len(), 1);

    // Genuine blocking error (duplicate route) must still be hard-blocked
    h.add_file(
        "src/DupController.java",
        "package demo;\n@RestController\npublic class DupController {\n    @GetMapping(\"/dup\") public String a() { return \"\"; }\n    @GetMapping(\"/dup\") public String b() { return \"\"; }\n}\n",
    );
    h.select_paths(&["src/DupController.java"]);
    h.answer_next_prompt(Some(&["yes"]));
    let err = ApifoxHelper
        .run_command("upload", &h.invocation(), None)
        .unwrap_err();
    assert!(err.to_string().contains("已阻止上传"), "{err}");
    assert_eq!(h.requests().len(), 1);
}

#[test]
fn scan_keeps_single_task_open_across_phases() {
    let h = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
    h.add_file(
        "src/UserController.java",
        "package demo;\n@RestController\n@RequestMapping(\"/users\")\npublic class UserController {\n    @GetMapping(\"/{id}\") public String get(@PathVariable String id) { return id; }\n}\n",
    );

    let export = scan(&h.invocation(), "project").expect("scan succeeds");
    assert_eq!(export.endpoints.len(), 1);

    let tasks = h.tasks();
    assert_eq!(tasks.len(), 1);
    assert!(tasks[0].ended);
    assert_eq!(tasks[0].title, "解析 API 和数据模型");
    assert!(
        tasks[0]
            .reports
            .iter()
            .any(|(_, _, msg)| msg.as_deref() == Some("正在生成 OpenAPI 文档...")),
        "{:?}",
        tasks[0].reports
    );
}

#[test]
fn endpoints_provider_skips_unrelated_dtos_and_resolves_inherited_and_constant_routes() {
    use openidea_plugin::endpoints::EndpointsProvider;

    let h = MockHost::install();
    h.add_file(
        "src/Routes.java",
        "package demo;\npublic class Routes { public static final String PREFIX = \"/api\"; }\n",
    );
    h.add_file(
        "src/OwnerConsts.java",
        "package demo;\npublic class OwnerConsts { public static final String SUB = \"/items\"; }\n",
    );
    h.add_file(
        "src/BaseApi.java",
        "package demo;\npublic class BaseApi { @GetMapping(\"/health\") public String health() { return \"ok\"; } }\n",
    );
    // Unrelated DTO with intentionally unclosed brace must not be parsed or break endpoints().
    h.add_file(
        "src/UnrelatedBrokenDto.java",
        "package demo; class UnrelatedBrokenDto {",
    );
    h.add_file(
        "src/ItemController.java",
        "package demo;\nimport static demo.Routes.PREFIX;\n@RestController\n@RequestMapping(PREFIX)\npublic class ItemController extends BaseApi {\n    @GetMapping(OwnerConsts.SUB) public String list() { return \"\"; }\n}\n",
    );
    h.add_file(
        "src/main/resources/application.yml",
        "spring:\n  application:\n    name: demo\n",
    );

    let mut plugin = ApifoxHelper;
    let eps = plugin.endpoints(&h.invocation()).unwrap();
    let paths: Vec<_> = eps.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["/api/items", "/api/health"]);
}

#[test]
fn views_render_uses_lightweight_snapshot_exists_without_deserializing() {
    use openidea_plugin::views::{Body, Views};

    let h = MockHost::install().with_capabilities(&["project.read", "storage"]);
    h.add_file(
        "src/PingController.java",
        "package demo;\n@RestController\npublic class PingController { @GetMapping(\"/ping\") public String ping() { return \"ok\"; } }\n",
    );

    assert!(!apifox_helper_openidea::snapshot::exists("/project").unwrap());
    let export = scan(&h.invocation(), "project").unwrap();
    let snap = apifox_helper_openidea::snapshot::Snapshot::new("/project".into(), export).unwrap();
    snap.save().unwrap();
    assert!(apifox_helper_openidea::snapshot::exists("/project").unwrap());

    let view = ApifoxHelper
        .render("apifox", None, &h.invocation())
        .unwrap();
    let Body::Html(html) = view.body else {
        panic!("expected html body");
    };
    assert!(html.contains("\"snapshotAvailable\":true"));
}

#[test]
fn encode_view_messages_splits_oversized_payloads_at_utf8_boundaries() {
    use apifox_helper_openidea::plugin::{MAX_VIEW_MESSAGE_BYTES, encode_view_messages};

    let small = json!({
        "op": "notice",
        "clientId": "c1",
        "requestId": 1,
        "projectRoot": "/project",
        "message": "ok"
    });
    let small_frames = encode_view_messages(small.clone(), MAX_VIEW_MESSAGE_BYTES, 1024);
    assert_eq!(small_frames.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&small_frames[0]).unwrap(),
        small
    );

    // 构造包含多字节中文、引号与反斜杠的大负载，用较小的单帧阈值触发分片
    let unit = "中文\"引号\\反斜杠\n";
    let large = json!({
        "op": "scan",
        "clientId": "c2",
        "requestId": 42,
        "projectRoot": "/project",
        "payload": unit.repeat(200)
    });
    let frames = encode_view_messages(large.clone(), 512, 256);
    assert!(frames.len() > 1);
    let mut joined = String::new();
    for (i, frame) in frames.iter().enumerate() {
        assert!(frame.len() < 8_388_608);
        let v: Value = serde_json::from_str(frame).unwrap();
        assert_eq!(v["op"], "chunk");
        assert_eq!(v["clientId"], "c2");
        assert_eq!(v["requestId"], 42);
        assert_eq!(v["projectRoot"], "/project");
        assert_eq!(v["index"], i);
        assert_eq!(v["total"], frames.len());
        joined.push_str(v["data"].as_str().unwrap());
    }
    assert_eq!(serde_json::from_str::<Value>(&joined).unwrap(), large);
}

#[test]
fn large_scan_is_chunked_below_host_limit_when_exceeding_view_message_threshold() {
    use apifox_helper_openidea::plugin::MAX_VIEW_MESSAGE_BYTES;
    use openidea_plugin::views::{ViewEvent, Views};

    let h = MockHost::install().with_capabilities(&["project.read", "storage"]);
    // 生成足够多带长注释的接口，使序列化后的 scan 消息超过 MAX_VIEW_MESSAGE_BYTES (4 MiB)
    let big_doc = "说明".repeat(3000);
    for idx in 0..550 {
        h.add_file(
            &format!("src/C{idx}Controller.java"),
            &format!(
                "package demo;\nimport org.springframework.web.bind.annotation.*;\n@RestController\npublic class C{idx}Controller {{\n    /** {big_doc} */\n    @GetMapping(\"/api/v1/items/{idx}\")\n    public String get{idx}() {{ return \"\"; }}\n}}\n"
            ),
        );
    }

    ApifoxHelper
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({
                    "op": "scan",
                    "scope": "project",
                    "projectRoot": "/project",
                    "clientId": "big-scan",
                    "requestId": 9
                })
                .to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();

    let messages = h.view_messages();
    assert!(
        messages.len() > 1,
        "expected chunked view messages, got {}",
        messages.len()
    );
    let mut joined = String::new();
    for (i, (_, raw)) in messages.iter().enumerate() {
        assert!(
            raw.len() < 8_388_608,
            "frame {i} exceeded 8 MiB: {}",
            raw.len()
        );
        assert!(raw.len() <= MAX_VIEW_MESSAGE_BYTES);
        let frame: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(frame["op"], "chunk");
        assert_eq!(frame["index"], i);
        assert_eq!(frame["total"], messages.len());
        joined.push_str(frame["data"].as_str().unwrap());
    }
    let assembled: Value = serde_json::from_str(&joined).unwrap();
    assert_eq!(assembled["op"], "scan");
    assert_eq!(
        assembled["export"]["endpoints"].as_array().unwrap().len(),
        550
    );
    assert_eq!(assembled["export"]["document"]["paths"], json!({}));
}

#[test]
fn upload_keeps_single_task_alive_across_scan_confirm_and_fetch() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.add_file("Api.java", API);
    h.set_secret("apifox_token", "test-token-only");
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "123".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let export = scan(&h.invocation(), "project").unwrap();
    let id = export.endpoints[0].operation["operationId"].clone();
    let before_tasks = h.tasks().len();

    h.on_fetch(|_| {
        Ok(openidea_plugin::HttpResponse {
            status: 200,
            body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"schemaCreated":1}}}"#.to_vec(),
            ..Default::default()
        })
    });
    h.answer_next_prompt(Some(&["yes"]));

    let mut p = ApifoxHelper;
    let reply = view_message(
        &mut p,
        &h,
        json!({"op": "upload", "scope": "project", "selected": [id]}),
    );
    assert_eq!(reply["op"], "notice", "{reply}");

    let tasks = h.tasks();
    assert_eq!(tasks.len(), before_tasks + 1);
    let upload_task = tasks.last().unwrap();
    assert_eq!(upload_task.title, "同步到 Apifox");
    assert!(upload_task.ended);
    let messages: Vec<&str> = upload_task
        .reports
        .iter()
        .filter_map(|(_, _, m)| m.as_deref())
        .collect();
    let scan_idx = messages
        .iter()
        .position(|m| *m == "正在发现项目源码...")
        .unwrap();
    let confirm_idx = messages
        .iter()
        .position(|m| *m == "等待确认同步...")
        .unwrap();
    let upload_idx = messages
        .iter()
        .position(|m| *m == "正在上传到 Apifox...")
        .unwrap();
    assert!(scan_idx < confirm_idx && confirm_idx < upload_idx);
}

#[test]
fn upload_fetch_cancellation_reports_chinese_stage_error() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.add_file("Api.java", API);
    h.set_secret("apifox_token", "test-token-only");
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "123".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let export = scan(&h.invocation(), "project").unwrap();
    let id = export.endpoints[0].operation["operationId"].clone();

    h.on_fetch(|_| Err(openidea_plugin::Error::Cancelled));
    h.answer_next_prompt(Some(&["yes"]));

    let mut p = ApifoxHelper;
    let reply = view_message(
        &mut p,
        &h,
        json!({"op": "upload", "scope": "project", "selected": [id]}),
    );
    assert_eq!(reply["op"], "error", "{reply}");
    let msg = reply["message"].as_str().unwrap();
    assert_ne!(msg, "cancelled");
    assert!(msg.contains("上传 OpenAPI 到 Apifox"), "unexpected: {msg}");
}

#[test]
fn confirm_action_rejects_invalid_or_replayed_id_without_uploading() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "storage",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.set_secret("apifox_token", "test-token-only");
    let mut p = ApifoxHelper;

    let rejected = view_message(
        &mut p,
        &h,
        json!({"op": "confirm-action", "confirmId": "confirm-99999", "accepted": true}),
    );
    assert_eq!(rejected["op"], "error", "{rejected}");
    assert!(h.requests().is_empty());

    let cancelled = view_message(
        &mut p,
        &h,
        json!({"op": "confirm-action", "confirmId": "confirm-99999", "accepted": false}),
    );
    assert_eq!(cancelled["op"], "notice", "{cancelled}");
    assert!(h.requests().is_empty());
}

#[test]
fn ui_prefs_default_true_persist_globally_and_survive_project_switch_and_corrupt_storage() {
    let h = MockHost::install().with_capabilities(&["project.read", "storage"]);
    let mut p = ApifoxHelper;

    // 默认在 render 与 init 中均为 true
    let rendered = p.render("apifox", None, &h.invocation()).unwrap();
    let Body::Html(html) = rendered.body else {
        panic!("expected HTML view");
    };
    assert!(
        html.contains(r#""showDetailPanel":true"#),
        "missing default"
    );
    assert!(
        html.contains(r#""showErrorBanner":true"#),
        "missing default"
    );

    let init = view_message(&mut p, &h, json!({"op": "init"}));
    assert_eq!(
        init["uiPrefs"],
        json!({"showDetailPanel": true, "showErrorBanner": true})
    );

    // 部分更新只修改传入字段
    let saved = view_message(
        &mut p,
        &h,
        json!({"op": "save-ui-prefs", "uiPrefs": {"showDetailPanel": false}}),
    );
    assert_eq!(saved["op"], "ui-prefs");
    assert_eq!(
        saved["uiPrefs"],
        json!({"showDetailPanel": false, "showErrorBanner": true})
    );

    // save-config 不会覆盖 uiPrefs
    view_message(
        &mut p,
        &h,
        json!({"op": "save-config", "config": {"project_id": "123"}}),
    );
    let init = view_message(&mut p, &h, json!({"op": "init"}));
    assert_eq!(
        init["uiPrefs"],
        json!({"showDetailPanel": false, "showErrorBanner": true})
    );

    // 切换项目以及新建插件实例（模拟重启）后仍保留
    h.set_project_root(Some("/other-project"));
    let mut restarted = ApifoxHelper;
    let init_other = view_message(&mut restarted, &h, json!({"op": "init"}));
    assert_eq!(
        init_other["uiPrefs"],
        json!({"showDetailPanel": false, "showErrorBanner": true})
    );

    // 无项目打开时（projectRoot: null）仍可读取和保存界面显示偏好
    h.set_project_root(None);
    let rendered_none = restarted.render("apifox", None, &h.invocation()).unwrap();
    let Body::Html(html_none) = rendered_none.body else {
        panic!("expected HTML view");
    };
    assert!(html_none.contains(r#""showDetailPanel":false"#));
    restarted
        .handle(
            "apifox",
            ViewEvent::Message(
                json!({
                    "op": "save-ui-prefs",
                    "projectRoot": null,
                    "uiPrefs": {"showErrorBanner": false}
                })
                .to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
    let no_proj_reply: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(no_proj_reply["op"], "ui-prefs");
    assert_eq!(
        no_proj_reply["uiPrefs"],
        json!({"showDetailPanel": false, "showErrorBanner": false})
    );

    // 存储损坏时安全回退为默认 true
    host::storage::set("ui:prefs", "{not-json").unwrap();
    h.set_project_root(Some("/project"));
    let fallback = view_message(&mut restarted, &h, json!({"op": "init"}));
    assert_eq!(
        fallback["uiPrefs"],
        json!({"showDetailPanel": true, "showErrorBanner": true})
    );
}

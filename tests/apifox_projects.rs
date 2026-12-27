//! 官方插件兼容查询协议、错误处理、令牌隔离和持久化的回归。
use apifox_helper_openidea::{
    apifox::{self, Config},
    plugin::{ApifoxHelper, load_config},
};
use openidea_plugin::views::{ViewEvent, Views};
use openidea_plugin::{Error, HttpResponse, host, mock::MockHost};
use serde_json::{Value, json};
fn mock() -> MockHost {
    MockHost::install().with_capabilities(&[
        "storage",
        "project.read",
        "secrets",
        "net:api.apifox.com",
    ])
}
#[test]
fn project_requests_match_official_plugin_protocol_and_never_put_token_in_url() {
    for teams in [false, true] {
        let r = apifox::project_list_request(&Config::default(), teams).unwrap();
        assert_eq!(r.method, "GET");
        assert!(r.body.is_none());
        assert!(r.url.starts_with("https://api.apifox.com/api/v1/user-"));
        assert!(!r.url.contains("secret"));
        assert!(
            r.headers
                .contains(&("X-Apifox-Version".into(), "2024-03-28".into()))
        );
        assert!(r.headers.contains(&(
            "Authorization".into(),
            "Bearer {{secret:apifox_token}}".into()
        )));
        assert_eq!(r.timeout_ms, Some(30000));
    }
}
#[test]
fn project_parser_handles_numeric_string_ids_deduplicates_and_filters_non_http() {
    let rows = json!({"data":[{"id":12,"name":"同名项目","teamId":1,"type":"HTTP"},{"id":"12","name":"同名项目","teamId":"1","type":"HTTP"},{"id":"9007199254740993","name":"同名项目","teamId":"2","type":"HTTP"},{"id":44,"name":"RPC","teamId":1,"type":"GRPC"}]});
    let projects = apifox::parse_projects(200, &rows.to_string()).unwrap();
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[1].id, "9007199254740993");
    assert_ne!(projects[0].team_id, projects[1].team_id);
}

#[test]
fn private_server_routes_all_requests_with_separate_credentials() {
    let mut config = Config {
        private_api_url: "https://internal.example:8443/gateway/".into(),
        project_id: "42".into(),
        ..Default::default()
    };
    for (request, path) in [
        (
            apifox::project_list_request(&config, false).unwrap(),
            "/api/v1/user-projects",
        ),
        (
            apifox::project_list_request(&config, true).unwrap(),
            "/api/v1/user-teams?locale=zh-CN",
        ),
        (
            apifox::import_request(&config, &json!({})).unwrap(),
            "/v1/projects/42/import-openapi?locale=zh-CN",
        ),
    ] {
        assert_eq!(
            request.url,
            format!("https://internal.example:8443/gateway{path}")
        );
        assert!(request.headers.contains(&(
            "Authorization".into(),
            "Bearer {{secret:apifox_private_token}}".into()
        )));
    }
    for invalid in [
        "http://internal",
        "https://user:pass@internal",
        "https://internal?token=test",
        "https://internal/#fragment",
    ] {
        config.private_api_url = invalid.into();
        assert!(apifox::project_list_request(&config, false).is_err());
        assert!(apifox::import_request(&config, &json!({})).is_err());
    }
}
#[test]
fn failures_malformed_envelopes_and_conflicting_projects_are_not_empty_success() {
    for (status, body) in [
        (401, "{}"),
        (403, "{}"),
        (429, "{}"),
        (500, "{}"),
        (200, "not-json"),
        (200, "{}"),
        (200, r#"{"success":false,"data":[]}"#),
        (200, r#"{"errorCode":"500001","data":[]}"#),
        (
            200,
            r#"{"data":[{"id":1,"name":"missing type","teamId":1}]}"#,
        ),
        (
            200,
            r#"{"data":[{"id":"bad-id","name":"bad","teamId":1,"type":"HTTP"}]}"#,
        ),
        (
            200,
            r#"{"data":[{"id":1,"name":"a","teamId":1,"type":"HTTP"},{"id":1,"name":"b","teamId":1,"type":"HTTP"}]}"#,
        ),
    ] {
        assert!(
            apifox::parse_projects(status, body).is_err(),
            "{status} {body}"
        );
    }
    assert!(
        apifox::parse_projects(200, r#"{"data":[]}"#)
            .unwrap()
            .is_empty()
    );
}
#[test]
fn host_fetches_projects_and_teams_with_keychain_substitution_only() {
    let h = mock();
    h.set_secret("apifox_token", "mock-secret-only");
    h.on_fetch(|r| {
        assert_eq!(r.method, "GET");
        assert!(
            r.headers
                .contains(&("Authorization".into(), "Bearer mock-secret-only".into()))
        );
        let body = if r.url.ends_with("/user-projects") {
            json!({"data":[{"id":1,"name":"测试","teamId":8,"type":"HTTP"}]})
        } else {
            json!({"data":[{"id":8,"name":"团队 A"}]})
        };
        Ok(HttpResponse {
            status: 200,
            body: body.to_string().into_bytes(),
            ..Default::default()
        })
    });
    let response = apifox::list_projects(&Config::default()).unwrap();
    assert_eq!(h.requests().len(), 2);
    assert_eq!(response.projects[0].team_name, "团队 A");
    assert!(response.notices.is_empty());
    assert!(
        !serde_json::to_string(&response)
            .unwrap()
            .contains("mock-secret-only")
    );
    assert!(host::storage::keys("").unwrap().is_empty());
}
#[test]
fn missing_secret_denied_access_and_server_errors_do_not_mutate_config() {
    let h = mock();
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "123".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    assert!(apifox::list_projects(&Config::default()).is_err());
    assert!(h.requests().is_empty());
    h.set_secret("apifox_token", "test-only");
    h.on_fetch(|_| {
        Ok(HttpResponse {
            status: 401,
            ..Default::default()
        })
    });
    assert!(
        apifox::list_projects(&Config::default())
            .unwrap_err()
            .to_string()
            .contains("过期")
    );
    assert_eq!(h.requests().len(), 1);
    assert_eq!(load_config(&h.invocation()).unwrap().project_id, "123");
    let h = MockHost::install().with_capabilities(&["secrets"]);
    h.set_secret("apifox_token", "test-only");
    assert!(matches!(
        apifox::list_projects(&Config::default()),
        Err(Error::Denied(_))
    ));
}
#[test]
fn team_name_failure_preserves_usable_projects_with_visible_notice() {
    let h = mock();
    h.set_secret("apifox_token", "test-only");
    h.on_fetch(|r| {
        if r.url.ends_with("/user-projects") {
            Ok(HttpResponse {
                status: 200,
                body: br#"{"data":[{"id":1,"name":"test","teamId":8,"type":"HTTP"}]}"#.to_vec(),
                ..Default::default()
            })
        } else {
            Err(Error::Failed("temporary failure".into()))
        }
    });
    let r = apifox::list_projects(&Config::default()).unwrap();
    assert_eq!(r.projects[0].team_name, "团队 8");
    assert_eq!(r.notices.len(), 1);
}
#[test]
fn view_returns_picker_data_without_saving_and_project_names_roundtrip() {
    let h = mock();
    h.set_secret("apifox_token", "test-only");
    h.on_fetch(|r| {
        Ok(HttpResponse {
            status: 200,
            body: if r.url.ends_with("/user-projects") {
                br#"{"data":[]}"#.to_vec()
            } else {
                panic!("empty projects need no teams request")
            },
            ..Default::default()
        })
    });
    let mut p = ApifoxHelper;
    p.handle(
        "apifox",
        ViewEvent::Message(json!({"op":"list-projects","projectRoot":"/project"}).to_string()),
        &h.invocation(),
    )
    .unwrap();
    let state: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(state["op"], "projects");
    assert_eq!(state["projects"], json!([]));
    assert!(host::storage::keys("").unwrap().is_empty());
    p.handle("apifox",ViewEvent::Message(json!({"op":"save-config","projectRoot":"/project","config":{"project_id":"123","project_name":"项目 A","team_name":"团队 A"}}).to_string()),&h.invocation()).unwrap();
    assert_eq!(load_config(&h.invocation()).unwrap().project_name, "项目 A");
    let legacy: Config = serde_json::from_str(r#"{"project_id":"123"}"#).unwrap();
    assert!(legacy.project_name.is_empty());
}

#[test]
fn view_saves_and_deletes_tokens_without_exposing_or_persisting_plaintext() {
    let h = MockHost::install().with_capabilities(&["storage", "project.read", "secrets"]);
    h.declare_secret("apifox_token");
    h.declare_secret("apifox_private_token");
    let mut p = ApifoxHelper;

    // 1. 保存公网令牌（含首尾空白自动 trim）
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({
                "op": "save-token",
                "target": "public",
                "value": "  tok-public-123  ",
                "projectRoot": "/project",
                "clientId": "c1",
                "requestId": 1
            })
            .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let msg_raw = h.view_messages().last().unwrap().1.clone();
    assert!(!msg_raw.contains("tok-public-123"));
    let msg: Value = serde_json::from_str(&msg_raw).unwrap();
    assert_eq!(msg["op"], "token-updated");
    assert_eq!(msg["tokenSet"], true);
    assert_eq!(msg["privateTokenSet"], false);
    assert!(host::secret_is_set("apifox_token"));
    assert!(host::storage::keys("").unwrap().is_empty());

    // 2. 保存私有化令牌
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({
                "op": "save-token",
                "target": "private",
                "private_api_url": "https://apifox.internal",
                "value": "tok-private-456",
                "projectRoot": "/project",
                "clientId": "c1",
                "requestId": 2
            })
            .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let msg_raw = h.view_messages().last().unwrap().1.clone();
    assert!(!msg_raw.contains("tok-private-456"));
    let msg: Value = serde_json::from_str(&msg_raw).unwrap();
    assert_eq!(msg["tokenSet"], true);
    assert_eq!(msg["privateTokenSet"], true);
    assert_eq!(msg["privateTokenServer"], "https://apifox.internal");

    // 3. 清除公网令牌
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({
                "op": "delete-token",
                "target": "public",
                "projectRoot": "/project",
                "clientId": "c1",
                "requestId": 3
            })
            .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let msg: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(msg["op"], "token-updated");
    assert_eq!(msg["tokenSet"], false);
    assert_eq!(msg["privateTokenSet"], true);
    assert_eq!(msg["privateTokenServer"], "https://apifox.internal");
    assert!(!host::secret_is_set("apifox_token"));

    // 4. 非法输入校验
    for invalid in [
        json!({"op":"save-token","target":"public","value":"   ","projectRoot":"/project"}),
        json!({"op":"save-token","target":"public","value":"bad\nline","projectRoot":"/project"}),
        json!({"op":"save-token","target":"other","value":"abc","projectRoot":"/project"}),
    ] {
        p.handle(
            "apifox",
            ViewEvent::Message(invalid.to_string()),
            &h.invocation(),
        )
        .unwrap();
        let err: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
        assert_eq!(err["op"], "error", "{err}");
    }

    // 5. 缺少 secrets 权限时给出可操作指引
    let denied = MockHost::install().with_capabilities(&["storage", "project.read"]);
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({"op":"save-token","target":"public","value":"abc","projectRoot":"/project"})
                .to_string(),
        ),
        &denied.invocation(),
    )
    .unwrap();
    let err: Value = serde_json::from_str(&denied.view_messages().last().unwrap().1).unwrap();
    assert_eq!(err["op"], "error");
    let text = err["message"].as_str().unwrap();
    assert!(text.contains("Settings"), "{text}");
    assert!(text.contains("Secrets"), "{text}");
    assert!(text.contains("apifox_token"), "{text}");
}

#[test]
fn private_token_is_bound_to_server_and_blocked_across_instances() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let h = MockHost::install().with_capabilities(&[
        "storage",
        "project.read",
        "secrets",
        "net:priv-a.example",
        "net:priv-b.example",
    ]);
    h.declare_secret("apifox_token");
    h.declare_secret("apifox_private_token");
    let fetch_count = Arc::new(AtomicUsize::new(0));
    let count_clone = fetch_count.clone();
    h.on_fetch(move |req| {
        assert!(
            !req.url.contains("priv-b.example"),
            "私服 B 不应收到任何网络请求: {}",
            req.url
        );
        count_clone.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse {
            status: 200,
            body: br#"{"data":[]}"#.to_vec(),
            ..Default::default()
        })
    });
    let mut p = ApifoxHelper;

    // 1. 为私服 A 保存令牌
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({
                "op": "save-token",
                "target": "private",
                "private_api_url": "https://priv-a.example",
                "value": "tok-a",
                "projectRoot": "/project",
                "clientId": "c1",
                "requestId": 1
            })
            .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let msg: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(msg["op"], "token-updated");
    assert_eq!(msg["privateTokenServer"], "https://priv-a.example");
    assert_eq!(
        apifox::bound_private_token_server().as_deref(),
        Some("https://priv-a.example")
    );

    // 2. 向私服 B 发起 list-projects / list-modules / list-targets / upload 均在发包前被拦截
    for req in [
        json!({"op":"list-projects","private_api_url":"https://priv-b.example","projectRoot":"/project"}),
        json!({"op":"list-modules","private_api_url":"https://priv-b.example","project_id":"100","projectRoot":"/project"}),
        json!({"op":"list-targets","private_api_url":"https://priv-b.example","project_id":"100","projectRoot":"/project"}),
    ] {
        p.handle(
            "apifox",
            ViewEvent::Message(req.to_string()),
            &h.invocation(),
        )
        .unwrap();
        let err: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
        assert_eq!(err["op"], "error", "{err}");
        assert!(err["message"].as_str().unwrap().contains("不一致"), "{err}");
        assert_eq!(
            fetch_count.load(Ordering::SeqCst),
            0,
            "私服 B 不应收到任何网络请求"
        );
    }
    let cfg_b = Config {
        private_api_url: "https://priv-b.example".into(),
        project_id: "100".into(),
        ..Config::default()
    };
    let upload_err = apifox::upload(
        &cfg_b,
        &json!({"openapi":"3.0.3","info":{"title":"t","version":"1"},"paths":{}}),
    )
    .unwrap_err();
    assert!(upload_err.to_string().contains("不一致"), "{upload_err}");
    assert_eq!(fetch_count.load(Ordering::SeqCst), 0);

    // 3. 大小写和尾部斜杠归一化后仍允许访问私服 A
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({"op":"list-projects","private_api_url":"https://PRIV-A.EXAMPLE/","projectRoot":"/project"})
                .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let ok: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(ok["op"], "projects", "{ok}");
    assert_eq!(fetch_count.load(Ordering::SeqCst), 1);

    // 4. 删除私有化令牌同时清除绑定地址
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({"op":"delete-token","target":"private","projectRoot":"/project"}).to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let del: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(del["privateTokenSet"], false);
    assert_eq!(del["privateTokenServer"], "");
    assert_eq!(apifox::bound_private_token_server(), None);

    // 5. 升级遗留的未绑定私有化令牌在未重新绑定前阻止发包
    h.set_secret("apifox_private_token", "legacy-tok");
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({"op":"list-projects","private_api_url":"https://priv-b.example","projectRoot":"/project"})
                .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let unbound: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(unbound["op"], "error", "{unbound}");
    assert!(
        unbound["message"].as_str().unwrap().contains("尚未绑定"),
        "{unbound}"
    );
    assert_eq!(fetch_count.load(Ordering::SeqCst), 1);

    // 6. 空地址或公网地址保存私有化令牌应拒绝且不写入密钥
    host::secret_delete("apifox_private_token").unwrap();
    for bad_url in ["", "https://api.apifox.com"] {
        p.handle(
            "apifox",
            ViewEvent::Message(
                json!({
                    "op": "save-token",
                    "target": "private",
                    "private_api_url": bad_url,
                    "value": "should-not-save",
                    "projectRoot": "/project"
                })
                .to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
        let err: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
        assert_eq!(err["op"], "error", "{err}");
        assert!(!host::secret_is_set("apifox_private_token"));
    }
}

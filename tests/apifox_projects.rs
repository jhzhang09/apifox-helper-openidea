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
        let expected_secret =
            apifox::private_token_secret_name("https://internal.example:8443/gateway");
        assert!(request.headers.contains(&(
            "Authorization".into(),
            format!("Bearer {{{{secret:{expected_secret}}}}}")
        )));
    }
    let s1 = apifox::private_token_secret_name("https://internal.example:8443/gateway");
    let s2 = apifox::private_token_secret_name("https://internal.example:9443/gateway");
    let s3 = apifox::private_token_secret_name("https://internal.example:8443/other");
    assert_ne!(s1, s2);
    assert_ne!(s1, s3);
    assert_ne!(s2, s3);
    for full in [
        &s1,
        &s2,
        &s3,
        &apifox::private_token_secret_name(
            "https://very-long-internal-subdomain-name.example.company.internal:8443/proxy/api",
        ),
    ] {
        let (group, entry) = full.split_once('/').unwrap();
        assert_eq!(group, apifox::PRIVATE_TOKEN_GROUP);
        assert!(!entry.is_empty() && entry.len() <= 64, "{entry}");
        assert!(
            entry
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "{entry}"
        );
        assert!(
            entry.bytes().all(|b| b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'-' | b'_' | b'.')),
            "{entry}"
        );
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
    h.declare_secret_group("apifox_private_token");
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
                "private_api_url": "https://apifox.internal",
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
    assert!(host::secret_is_set(&apifox::private_token_secret_name(
        "https://apifox.internal"
    )));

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
fn private_tokens_are_isolated_per_server_via_secret_group() {
    use std::sync::{Arc, Mutex};

    let h = MockHost::install().with_capabilities(&[
        "storage",
        "project.read",
        "secrets",
        "net:priv-a.example",
        "net:priv-b.example",
        "net:priv-c.example",
    ]);
    h.declare_secret("apifox_token");
    h.declare_secret_group("apifox_private_token");
    let seen = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let seen_clone = seen.clone();
    h.on_fetch(move |req| {
        let auth = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .map(|(_, v)| v.clone());
        seen_clone.lock().unwrap().push((req.url.clone(), auth));
        let body = if req.url.contains("import-openapi") {
            br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0,"endpointIgnored":0,"schemaCreated":0,"schemaUpdated":0}}}"#.to_vec()
        } else {
            br#"{"data":[]}"#.to_vec()
        };
        Ok(HttpResponse {
            status: 200,
            body,
            ..Default::default()
        })
    });
    let mut p = ApifoxHelper;

    let key_a = apifox::private_token_secret_name("https://priv-a.example");
    let key_b = apifox::private_token_secret_name("https://priv-b.example");
    assert_ne!(key_a, key_b);

    // 1. 在私服 A 的侧栏保存 tok-a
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
    assert_eq!(msg["privateTokenSet"], true);
    assert_eq!(msg["privateTokenServer"], "https://priv-a.example");
    assert!(host::secret_is_set(&key_a));
    assert!(!host::secret_is_set(&key_b));

    // 2. 模拟在 IDE 设置里直接写入私服 B 的密钥以及遗留的共享密钥 apifox_private_token
    h.set_secret(&key_b, "tok-b");
    h.set_secret("apifox_private_token", "tok-legacy-b");

    // 3. 访问私服 A（含大小写与尾斜杠归一化）：必须严格携带 tok-a，绝不收到 tok-b 或 tok-legacy-b
    for req in [
        json!({"op":"list-projects","private_api_url":"https://PRIV-A.EXAMPLE/","projectRoot":"/project"}),
        json!({"op":"list-modules","private_api_url":"https://priv-a.example","project_id":"100","projectRoot":"/project"}),
        json!({"op":"list-targets","private_api_url":"https://priv-a.example","project_id":"100","projectRoot":"/project"}),
    ] {
        p.handle(
            "apifox",
            ViewEvent::Message(req.to_string()),
            &h.invocation(),
        )
        .unwrap();
        let reply: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
        assert_ne!(reply["op"], "error", "{reply}");
    }
    let cfg_a = Config {
        private_api_url: "https://PRIV-A.EXAMPLE/".into(),
        project_id: "100".into(),
        ..Config::default()
    };
    apifox::upload(
        &cfg_a,
        &json!({"openapi":"3.0.3","info":{"title":"t","version":"1"},"paths":{}}),
    )
    .unwrap();
    {
        let mut log = seen.lock().unwrap();
        assert!(!log.is_empty());
        for (url, auth) in log.iter() {
            assert!(url.starts_with("https://priv-a.example/"), "{url}");
            assert_eq!(auth.as_deref(), Some("Bearer tok-a"), "{url}");
        }
        log.clear();
    }

    // 4. 访问私服 B：携带 tok-b
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({"op":"list-projects","private_api_url":"https://priv-b.example","projectRoot":"/project"})
                .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let ok_b: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(ok_b["op"], "projects", "{ok_b}");
    {
        let mut log = seen.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].1.as_deref(), Some("Bearer tok-b"));
        log.clear();
    }

    // 5. 未配置的私服 C、不同端口、不同路径前缀均零发包阻断
    for other in [
        "https://priv-c.example",
        "https://priv-a.example:8443",
        "https://priv-a.example/sub",
    ] {
        p.handle(
            "apifox",
            ViewEvent::Message(
                json!({"op":"list-projects","private_api_url":other,"projectRoot":"/project"})
                    .to_string(),
            ),
            &h.invocation(),
        )
        .unwrap();
        let err: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
        assert_eq!(err["op"], "error", "{other}: {err}");
        let cfg_other = Config {
            private_api_url: other.into(),
            project_id: "100".into(),
            ..Config::default()
        };
        assert!(
            apifox::upload(
                &cfg_other,
                &json!({"openapi":"3.0.3","info":{"title":"t","version":"1"},"paths":{}})
            )
            .is_err()
        );
        assert!(seen.lock().unwrap().is_empty(), "{other} 不应发出网络请求");
    }

    // 6. 删除私服 A 的令牌不影响私服 B
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({
                "op": "delete-token",
                "target": "private",
                "private_api_url": "https://priv-a.example",
                "projectRoot": "/project"
            })
            .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let del: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(del["privateTokenSet"], false);
    assert_eq!(del["privateTokenServer"], "https://priv-a.example");
    assert!(!host::secret_is_set(&key_a));
    assert!(host::secret_is_set(&key_b));
    p.handle(
        "apifox",
        ViewEvent::Message(
            json!({"op":"list-projects","private_api_url":"https://priv-a.example","projectRoot":"/project"})
                .to_string(),
        ),
        &h.invocation(),
    )
    .unwrap();
    let err_a: Value = serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap();
    assert_eq!(err_a["op"], "error", "{err_a}");
    assert!(seen.lock().unwrap().is_empty());

    // 7. 空地址或公网地址保存/删除私有化令牌应拒绝
    for bad_url in ["", "https://api.apifox.com"] {
        for op in ["save-token", "delete-token"] {
            p.handle(
                "apifox",
                ViewEvent::Message(
                    json!({
                        "op": op,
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
            assert_eq!(err["op"], "error", "{op} {bad_url}: {err}");
        }
    }
}

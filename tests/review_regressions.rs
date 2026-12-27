//! 社区审核发现的名称绑定、路径规范化与项目切换问题，均走宿主生产入口。
use apifox_helper_openidea::{
    apifox::Config,
    plugin::{ApifoxHelper, load_config, scan},
};
use openidea_plugin::{Plugin, host, mock::MockHost};
use serde_json::Value;

fn response(export: &Value, path: &str) -> Value {
    let schema =
        &export["paths"][path]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
    let reference = schema["$ref"].as_str().unwrap();
    export
        .pointer(reference.strip_prefix('#').unwrap())
        .unwrap()
        .clone()
}

#[test]
fn explicit_import_wins_over_wildcards_in_both_orders() {
    for imports in [
        "import other.*; import correct.User;",
        "import correct.User; import other.*;",
    ] {
        let h = MockHost::install();
        h.add_file("Api.java", &format!("package api; {imports} @RestController class Api {{ @GetMapping(\"/user\") public User get(){{return null;}} }}"));
        h.add_file(
            "correct/User.java",
            "package correct; public class User { public String correct; }",
        );
        h.add_file(
            "other/User.java",
            "package other; public class User { public String wrong; }",
        );
        let export = scan(&h.invocation(), "project").unwrap();
        assert!(export.warnings.is_empty(), "{:?}", export.warnings);
        let model = response(&export.document, "/user");
        assert_eq!(model["properties"]["correct"]["type"], "string");
        assert!(model["properties"].get("wrong").is_none());
    }
}

#[test]
fn same_package_wins_over_wildcard_and_default_package() {
    let h = MockHost::install();
    h.add_file("own/Api.java", "package own; import other.*; @RestController class Api { @GetMapping(\"/user\") public User get(){return null;} }");
    h.add_file(
        "own/User.java",
        "package own; class User { String correct; }",
    );
    h.add_file(
        "other/User.java",
        "package other; class User { String wrong; }",
    );
    h.add_file("User.java", "class User { String defaultWrong; }");
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(export.warnings.is_empty(), "{:?}", export.warnings);
    let model = response(&export.document, "/user");
    assert_eq!(model["properties"]["correct"]["type"], "string");
    assert_eq!(model["properties"].as_object().unwrap().len(), 1);
}

#[test]
fn conflicting_wildcards_warn_instead_of_picking_the_first_dto() {
    for imports in ["import one.*; import two.*;", "import two.*; import one.*;"] {
        let h = MockHost::install();
        h.add_file("Api.java", &format!("package api; {imports} @RestController class Api {{ @GetMapping(\"/user\") public User get(){{return null;}} }}"));
        h.add_file("one/User.java", "package one; class User { String one; }");
        h.add_file("two/User.java", "package two; class User { String two; }");
        let export = scan(&h.invocation(), "project").unwrap();
        assert!(
            export
                .warnings
                .iter()
                .any(|w| w.contains("歧义") && w.contains("one.User") && w.contains("two.User")),
            "{:?}",
            export.warnings
        );
        assert!(
            export.document["components"]["schemas"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        h.select_paths(&["Api.java"]);
        assert!(
            ApifoxHelper
                .run_command("upload", &h.invocation(), None)
                .is_err()
        );
        assert!(h.requests().is_empty());
    }
}

#[test]
fn unresolved_explicit_import_does_not_fall_back_to_a_wildcard() {
    let h = MockHost::install();
    h.add_file("Api.java", "package api; import other.*; import missing.User; @RestController class Api { @GetMapping(\"/user\") public User get(){return null;} }");
    h.add_file(
        "other/User.java",
        "package other; class User { String wrong; }",
    );
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(!export.warnings.is_empty());
    assert!(
        export.document["components"]["schemas"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn explicit_import_also_wins_over_a_default_package_dto() {
    let h = MockHost::install();
    h.add_file("Api.java", "import correct.User; @RestController class Api { @GetMapping(\"/user\") public User get(){return null;} }");
    h.add_file("User.java", "class User { String wrong; }");
    h.add_file(
        "correct/User.java",
        "package correct; class User { String correct; }",
    );
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(export.warnings.is_empty(), "{:?}", export.warnings);
    assert_eq!(
        response(&export.document, "/user")["properties"]["correct"]["type"],
        "string"
    );
}

const COLLISION: &str = r#"@RestController class Api {
 @GetMapping("/users/{id:[0-9]+}") public String digits(@PathVariable("id") String id){return null;}
 @GetMapping("/users/{id:[a-z]+}") public String letters(@PathVariable("id") String id){return null;}
}"#;

#[test]
fn normalized_route_collision_is_visible_in_scan_and_export() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "project.write",
        "editor.read",
        "storage",
    ]);
    h.add_file("Api.java", COLLISION);
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(
        export
            .warnings
            .iter()
            .any(|w| w.contains("重复路由") && w.contains("/users/{id}"))
    );
    assert_eq!(export.endpoints.len(), 1);
    assert_eq!(export.endpoints[0].handler, "Api.digits");
    assert_eq!(
        export.document["paths"]["/users/{id}"]["get"]["summary"],
        "digits"
    );
    let message = ApifoxHelper
        .run_command("export-project", &h.invocation(), None)
        .unwrap()
        .unwrap();
    assert!(message.contains("1 条错误"), "{message}");
    let written: Value = serde_json::from_str(
        &h.invocation()
            .project()
            .unwrap()
            .read_file("apifox-openapi.json")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(written["paths"], export.document["paths"]);
}

#[test]
fn normalized_route_collision_blocks_the_actual_upload_command() {
    let h = MockHost::install();
    h.add_file("Api.java", COLLISION);
    h.select_paths(&["Api.java"]);
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&Config {
            project_id: "123".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    h.set_secret("apifox_token", "synthetic-token");
    h.answer_next_prompt(Some(&["yes"]));
    let error = ApifoxHelper
        .run_command("upload", &h.invocation(), None)
        .unwrap_err();
    assert!(error.to_string().contains("已阻止上传"));
    assert!(h.requests().is_empty());
}

#[test]
fn route_regex_quantifiers_classes_and_escapes_keep_only_the_variable_name() {
    for regex in [
        r"[0-9]{1,10}",
        r"[0-9]+",
        r"[{}]{1,2}",
        r"\\{[0-9]{1,2}\\}",
        r"[a-z&&[^x]]{2}",
    ] {
        let h = MockHost::install();
        h.add_file("Api.java", &format!(r#"@RestController class Api {{ @GetMapping("/users/{{id:{regex}}}/{{tail}}") public String get(@PathVariable("id") String id, @PathVariable("tail") String tail){{return null;}} }}"#));
        let export = scan(&h.invocation(), "project").unwrap();
        assert!(export.warnings.is_empty(), "{regex}: {:?}", export.warnings);
        assert_eq!(export.endpoints[0].path, "/users/{id}/{tail}", "{regex}");
        let names: Vec<_> = export.document["paths"]["/users/{id}/{tail}"]["get"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["id", "tail"]);
    }
}

#[test]
fn normalized_routes_keep_distinct_http_methods() {
    let h = MockHost::install();
    h.add_file("Api.java", r#"@RestController class Api {
        @GetMapping("/users/{id:[0-9]{1,10}}") public String get(@PathVariable("id") String id){return null;}
        @PostMapping("/users/{id:[a-z]{2}}") public String post(@PathVariable("id") String id){return null;}
    }"#);
    let export = scan(&h.invocation(), "project").unwrap();
    assert!(export.warnings.is_empty(), "{:?}", export.warnings);
    assert_eq!(export.endpoints.len(), 2);
    assert!(export.document["paths"]["/users/{id}"]["get"].is_object());
    assert!(export.document["paths"]["/users/{id}"]["post"].is_object());
}

#[test]
fn malformed_regex_route_is_reported_without_exporting_a_broken_path() {
    let h = MockHost::install();
    h.add_file("Api.java", r#"@RestController class Api {
        @GetMapping("/users/{id:[0-9]{1,10}") public String broken(@PathVariable("id") String id){return null;}
        @GetMapping("/ok") public String ok(){return null;}
    }"#);
    let export = scan(&h.invocation(), "project").unwrap();
    assert_eq!(export.endpoints.len(), 1);
    assert_eq!(export.endpoints[0].path, "/ok");
    assert!(
        export
            .warnings
            .iter()
            .any(|w| w.contains("路由") && w.contains("未闭合"))
    );
}

fn stored_config() -> Config {
    Config {
        project_id: "111".into(),
        project_name: "旧项目".into(),
        team_name: "旧团队".into(),
        endpoint_folder: Some(11),
        schema_folder: Some(22),
        branch: Some(33),
        module: Some(44),
        ..Default::default()
    }
}

#[test]
fn configure_command_clears_old_project_associations_and_uploads_the_new_target() {
    let h = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "secrets",
        "net:api.apifox.com",
    ]);
    h.add_file(
        "Api.java",
        "@RestController class Api { @GetMapping(\"/ok\") public String get(){return null;} }",
    );
    h.select_paths(&["Api.java"]);
    host::storage::set(
        "config:/project",
        &serde_json::to_string(&stored_config()).unwrap(),
    )
    .unwrap();
    h.answer_next_prompt(Some(&["222"]));
    h.answer_next_prompt(Some(&[""]));
    ApifoxHelper
        .run_command("configure", &h.invocation(), None)
        .unwrap();
    let config = load_config(&h.invocation()).unwrap();
    assert_eq!(config.project_id, "222");
    assert_eq!(
        (
            config.endpoint_folder,
            config.schema_folder,
            config.branch,
            config.module
        ),
        (None, None, None, None)
    );
    assert!(config.project_name.is_empty() && config.team_name.is_empty());
    h.set_secret("apifox_token", "synthetic-token");
    h.answer_next_prompt(Some(&["yes"]));
    h.on_fetch(|request| {
        assert!(request.url.contains("/projects/222/"));
        let body: Value = serde_json::from_slice(request.body.as_ref().unwrap()).unwrap();
        for key in [
            "targetEndpointFolderId",
            "targetSchemaFolderId",
            "targetBranchId",
            "moduleId",
        ] {
            assert!(body["options"].get(key).is_none(), "{body}");
        }
        Ok(openidea_plugin::HttpResponse {
            status: 200,
            body: br#"{"data":{"counters":{"endpointCreated":1,"endpointUpdated":0}}}"#.to_vec(),
            ..Default::default()
        })
    });
    ApifoxHelper
        .run_command("upload", &h.invocation(), None)
        .unwrap();
    assert_eq!(h.requests().len(), 1);
}

#[test]
fn configure_same_project_preserves_associations_and_cancel_does_not_save() {
    let h = MockHost::install();
    let initial = serde_json::to_string(&stored_config()).unwrap();
    host::storage::set("config:/project", &initial).unwrap();
    h.answer_next_prompt(Some(&[" 111 "]));
    h.answer_next_prompt(Some(&["11"]));
    ApifoxHelper
        .run_command("configure", &h.invocation(), None)
        .unwrap();
    assert_eq!(
        serde_json::to_value(load_config(&h.invocation()).unwrap()).unwrap(),
        serde_json::to_value(stored_config()).unwrap()
    );
    h.answer_next_prompt(Some(&["222"]));
    h.answer_next_prompt(None);
    ApifoxHelper
        .run_command("configure", &h.invocation(), None)
        .unwrap();
    assert_eq!(
        host::storage::get("config:/project").unwrap().unwrap(),
        initial
    );
}

#[test]
fn unresolved_or_conflicting_production_modules_do_not_choose_by_scan_order() {
    let h = MockHost::install();
    h.add_file("settings.gradle", "include ':app', ':a', ':z'");
    h.add_file("app/src/main/java/api/C.java", "package api;\n@RestController public class C { @GetMapping(\"/user\") public dto.User get() { return null; } }");
    for module in ["a", "z"] {
        h.add_file(
            &format!("{module}/src/main/java/dto/User.java"),
            &format!("package dto;\npublic class User {{ public String {module}; }}"),
        );
    }
    for deps in [
        "implementation(dynamicModel); testImplementation(project(\":a\"))",
        "api(project(\":a\")); implementation(project(\":z\"))",
    ] {
        h.add_file(
            "app/build.gradle.kts",
            &format!("dependencies {{ {deps} }}"),
        );
        let ex = scan(&h.invocation(), "project").unwrap();
        let id = ex.endpoints[0].operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let selected = apifox_helper_openidea::plugin::filter_export(ex, &[id]).unwrap();
        assert!(
            selected
                .warnings
                .iter()
                .any(|w| w.contains("歧义") && w.contains("a/src/") && w.contains("z/src/")),
            "{deps}: {:?}",
            selected.warnings
        );
        assert!(
            selected.document["components"]["schemas"]
                .as_object()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn ambiguous_parent_module_blocks_child_upload_without_losing_own_route() {
    let h = MockHost::install();
    h.add_file(
        "app/build.gradle",
        "dependencies { implementation project(':a'); api project(':b') }",
    );
    for m in ["a", "b"] {
        h.add_file(
            &format!("{m}/src/main/java/api/Base.java"),
            "package api; public class Base {}",
        );
    }
    h.add_file("app/src/main/java/api/C.java","package api;\n@RestController public class C extends Base { @GetMapping(\"/own\") public String own() { return null; } }");
    let ex = scan(&h.invocation(), "project").unwrap();
    assert_eq!(ex.endpoints[0].path, "/own");
    assert!(
        ex.endpoints[0]
            .warnings
            .iter()
            .any(|w| w.contains("Base") && w.contains("歧义")),
        "{:?}",
        ex.warnings
    );
}

#[test]
fn live_edit_balanced_parens_do_not_panic_and_empty_javadoc_is_ignored() {
    let java = "public class Demo { public () {} /**/\n public String name; }";
    let classes = apifox_helper_openidea::source::parse("Demo.java", java);
    assert_eq!(classes.len(), 1);
    if let Some(f) = classes[0].fields.iter().find(|f| f.name == "name") {
        assert_ne!(f.doc, "/");
    }
    let enum_src = "enum E { A { () }; }";
    let _ = apifox_helper_openidea::source::parse("E.java", enum_src);
}

#[test]
fn classfile_handles_overflow_offset_and_deep_nesting_without_panic() {
    // 最小 EOCD + CD，local_header_offset = 0xFFFF_FFF0（32 位回绕触发点）
    let mut zip = Vec::new();
    let cd_offset = 0u32;
    zip.extend_from_slice(b"PK\x01\x02");
    zip.extend_from_slice(&[0u8; 6]); // version made/needed, flags
    zip.extend_from_slice(&0u16.to_le_bytes()); // method=store
    zip.extend_from_slice(&[0u8; 8]); // time, date, crc
    zip.extend_from_slice(&0u32.to_le_bytes()); // compressed
    zip.extend_from_slice(&0u32.to_le_bytes()); // uncompressed
    zip.extend_from_slice(&5u16.to_le_bytes()); // name len
    zip.extend_from_slice(&0u16.to_le_bytes()); // extra len
    zip.extend_from_slice(&0u16.to_le_bytes()); // comment len
    zip.extend_from_slice(&[0u8; 8]); // disk, internal, external attrs
    zip.extend_from_slice(&0xFFFF_FFF0u32.to_le_bytes()); // local header offset
    zip.extend_from_slice(b"A.txt");
    let cd_size = zip.len() as u32;
    zip.extend_from_slice(b"PK\x05\x06");
    zip.extend_from_slice(&[0u8; 4]);
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_offset.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    let archive = apifox_helper_openidea::classfile::ZipIndex::parse(&zip).unwrap();
    assert!(archive.read_entry(&zip, "A.txt", 1024).is_none());

    // 畸形 class 常量池包含深层嵌套泛型签名（不应栈溢出）
    let mut cls = Vec::new();
    cls.extend_from_slice(&0xCAFE_BABEu32.to_be_bytes());
    cls.extend_from_slice(&[0, 0, 0, 52]); // Java 8
    cls.extend_from_slice(&3u16.to_be_bytes()); // cp count = 3
    cls.push(7); // Class -> #2
    cls.extend_from_slice(&2u16.to_be_bytes());
    let deep = format!(
        "{}Ljava/lang/Object;{}",
        "La<".repeat(120),
        ">;".repeat(120)
    );
    cls.push(1);
    cls.extend_from_slice(&(deep.len() as u16).to_be_bytes());
    cls.extend_from_slice(deep.as_bytes());
    let _ = apifox_helper_openidea::classfile::parse_classfile(&cls, "Deep.class");
}

#[test]
fn javap_parses_indent2_class_annotations_and_nongeneric_interface_extends() {
    let out = r#"
public interface com.acme.ChildView extends com.acme.ParentView, java.io.Serializable
  minor version: 0
  major version: 61
  flags: (0x0601) ACC_PUBLIC, ACC_INTERFACE, ACC_ABSTRACT
  this_class: #1                          // com/acme/ChildView
  super_class: #3                         // java/lang/Object
{
  public abstract java.lang.String getName();
    descriptor: ()Ljava/lang/String;
    flags: (0x0401) ACC_PUBLIC, ACC_ABSTRACT
}
RuntimeVisibleAnnotations:
  0: #10()
    java.lang.Deprecated()
  1: #11(#12=s#13)
    io.swagger.v3.oas.annotations.media.Schema(
      description="子视图"
    )
"#;
    let parsed = apifox_helper_openidea::classfile::parse_javap_verbose(out);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].bases, vec!["com.acme.ParentView"]);
    assert!(parsed[0].annotations.iter().any(|a| a.name == "Deprecated"));
    assert!(parsed[0].annotations.iter().any(|a| a.name == "Schema"));
}

#[test]
fn config_rejects_public_apifox_as_private_url_and_secret_in_header_key() {
    for url in [
        "https://api.apifox.com",
        "https://API.APIFOX.COM/",
        "https://api.apifox.com:443/proxy",
    ] {
        let cfg = Config {
            private_api_url: url.into(),
            ..Default::default()
        };
        assert!(cfg.server().is_err(), "{url} should be rejected");
    }
    let bad_hdr = Config {
        global_headers: r#"{"X-{{secret:apifox_token}}":"1"}"#.into(),
        ..Default::default()
    };
    assert!(bad_hdr.validate_headers().is_err());
    let dbg_req = apifox_helper_openidea::plugin::debug_request(&serde_json::json!({
        "url": "http://localhost:8080/ping",
        "method": "GET",
        "headers": [["X-{{secret:apifox_token}}", "1"]],
    }));
    assert!(dbg_req.is_err());
}

#[test]
fn selection_root_scans_all_and_debug_cancel_stops_without_sending() {
    let h = MockHost::install();
    h.add_file(
        "src/main/java/Api.java",
        "@RestController class Api { @PostMapping(\"/items\") String add(@RequestBody String body) { return body; } }",
    );
    let root = h.invocation().project().unwrap().root().unwrap();
    h.select_paths(&[&root]);
    let ex = scan(&h.invocation(), "selection").unwrap();
    assert_eq!(ex.endpoints.len(), 1);
    assert_eq!(ex.endpoints[0].path, "/items");

    // 取消请求体输入弹窗时直接结束，不继续发请求
    let mut plugin = ApifoxHelper;
    let res = plugin.run_command("debug", &h.invocation(), None).unwrap();
    assert_eq!(res, None);
}

#[test]
fn kotlin_nested_data_class_ctor_trailing_comma_nested_ann_and_multiline_body() {
    let h = MockHost::install();
    h.add_file(
        "src/main/kotlin/OrderController.kt",
        r#"package com.demo
@RestController
class OrderController @Autowired constructor(
    @Qualifier("main") private val svc: String
) {
    data class CreateReq(val id: Long, val name: String)

    @JsonIgnoreProperties("password", "secret")
    data class UserDto @JsonCreator constructor(val id: Long, val password: String, val secret: String)

    @Operation(
        summary = "创建订单",
        parameters = [Parameter(name = "X-Trace", description = "追踪ID", deprecated = true)],
        responses = [ApiResponse(responseCode = "200", description = "成功")]
    )
    @PostMapping("/orders",)
    fun create(@RequestHeader("X-Trace") trace: String, @RequestBody req: CreateReq): UserDto =
        svc.let {
            UserDto(
                id = req.id,
                password = "",
                secret = ""
            )
        }

    @GetMapping("/items")
    fun list(@RequestParam flag: Boolean = 1 < 2, @RequestParam keyword: String): List<out CreateReq> = emptyList()
}
"#,
    );
    let ex = scan(&h.invocation(), "project").unwrap();
    assert_eq!(ex.endpoints.len(), 2, "{:?}", ex.warnings);
    let create = ex.endpoints.iter().find(|e| e.path == "/orders").unwrap();
    assert!(create.end_line > create.line, "multiline body end_line");
    assert!(
        create.operation["parameters"]
            .as_array()
            .is_some_and(|ps| ps
                .iter()
                .any(|p| p["name"] == "X-Trace" && p["deprecated"] == true)),
        "{}",
        create.operation
    );
    assert!(
        create.operation["responses"]["200"]["description"] == "成功",
        "{}",
        create.operation
    );
    let dto_ref =
        create.operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"]
            .as_str()
            .unwrap();
    let dto = ex
        .document
        .pointer(dto_ref.strip_prefix('#').unwrap())
        .unwrap();
    assert!(dto["properties"]["password"].is_null());
    assert!(dto["properties"]["secret"].is_null());
    let list = ex.endpoints.iter().find(|e| e.path == "/items").unwrap();
    assert!(
        list.operation["parameters"]
            .as_array()
            .is_some_and(|ps| ps.iter().any(|p| p["name"] == "keyword")),
        "{}",
        list.operation
    );
    assert!(list.warnings.is_empty(), "{:?}", list.warnings);
}

#[test]
fn kotlin_interface_kdoc_not_swallowed_and_zero_arg_enum_ctor_resolves() {
    let h = MockHost::install();
    h.add_file(
        "src/main/kotlin/UserClient.kt",
        r#"package com.demo
@FeignClient("user")
interface UserClient {
    @GetMapping("/users")
    fun list(): List<String>

    /** 获取详情 */
    @GetMapping("/users/{id}")
    fun detail(@PathVariable id: Long): String
}
"#,
    );
    h.add_file(
        "src/main/java/Status.java",
        r#"package com.demo;
public enum Status {
    UNKNOWN,
    ACTIVE(1);
    private final int code;
    Status() { this.code = 0; }
    Status(int code) { this.code = code; }
    @JsonValue public int getCode() { return code; }
}
"#,
    );
    h.add_file(
        "src/main/java/StatusApi.java",
        r#"package com.demo;
@RestController
public class StatusApi {
    @GetMapping("/status")
    public Status status() { return Status.UNKNOWN; }
}
"#,
    );
    let ex = scan(&h.invocation(), "project").unwrap();
    assert!(ex.warnings.is_empty(), "{:?}", ex.warnings);
    assert!(
        ex.endpoints
            .iter()
            .any(|e| e.path == "/users/{id}" && e.operation["summary"] == "获取详情")
    );
}

#[test]
fn wildcards_method_key_cache_isolation_maps_raw_base_min_and_status() {
    let h = MockHost::install();
    h.add_file(
        "src/main/java/BaseApi.java",
        r#"package com.demo;
import java.util.List;
public interface BaseApi {
    @PostMapping("/save")
    void save(@RequestBody List<String> names);
}
"#,
    );
    h.add_file(
        "src/main/java/ImplApi.java",
        r#"package com.demo;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
class User { public String name; }
class ApiResp<T> { public T data; }
class BasePage<T> { public List<T> records; }
class RawPage extends BasePage { public int total; }
class Extra {
    @Min(1L) public Long amount;
    public ConcurrentHashMap<String, User> map;
}
@RestController
public class ImplApi implements BaseApi {
    @Override
    @PostMapping("/save")
    public void save(@RequestBody List<String> names) {}

    @ResponseStatus(HttpStatus.PARTIAL_CONTENT)
    @GetMapping("/wild")
    public ResponseEntity<?> wild() { return null; }

    @GetMapping("/type-use")
    public List<@NotNull User> typeUse() { return null; }

    @GetMapping("/non-null")
    public ApiResp<User> nonNull() { return null; }

    @GetMapping("/nullable")
    public ApiResp<User?> nullable() { return null; }

    @GetMapping("/raw")
    public RawPage raw() { return null; }

    @GetMapping("/extra")
    public Extra extra() { return null; }
}
"#,
    );
    let ex = scan(&h.invocation(), "project").unwrap();
    assert!(ex.warnings.is_empty(), "{:?}", ex.warnings);
    assert_eq!(
        ex.endpoints.iter().filter(|e| e.path == "/save").count(),
        1,
        "override must match across explicit vs wildcard imports"
    );
    let wild = ex.endpoints.iter().find(|e| e.path == "/wild").unwrap();
    assert!(wild.operation["responses"].get("206").is_some());
    assert_eq!(
        wild.operation["responses"]["206"]["content"]["application/json"]["schema"],
        serde_json::json!({})
    );
    let non_null_ref = ex
        .endpoints
        .iter()
        .find(|e| e.path == "/non-null")
        .unwrap()
        .operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"]
        .as_str()
        .unwrap();
    let nullable_ref = ex
        .endpoints
        .iter()
        .find(|e| e.path == "/nullable")
        .unwrap()
        .operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"]
        .as_str()
        .unwrap();
    assert_ne!(
        ex.document
            .pointer(non_null_ref.strip_prefix('#').unwrap())
            .unwrap()["properties"]["data"]["nullable"],
        ex.document
            .pointer(nullable_ref.strip_prefix('#').unwrap())
            .unwrap()["properties"]["data"]["nullable"]
    );
    let extra = response(&ex.document, "/extra");
    assert_eq!(
        extra["properties"]["amount"]["minimum"],
        serde_json::json!(1.0)
    );
    assert_eq!(extra["properties"]["map"]["type"], "object");
    assert!(
        extra["properties"]["map"]
            .get("additionalProperties")
            .is_some()
    );
}

#[test]
fn context_path_meta_annotations_json_format_and_validated_groups() {
    let h = MockHost::install();
    h.add_file(
        "src/main/resources/application.properties",
        "server.port=9090\nserver.servlet.context-path=/api\nspring.mvc.servlet.path=/v1\n",
    );
    h.add_file(
        "src/main/java/com/demo/ApiController.java",
        r#"package com.demo;
@RestController
@RequestMapping("/orders")
public @interface ApiController {}
"#,
    );
    h.add_file(
        "src/main/java/com/demo/OrderForm.java",
        r#"package com.demo;
public class OrderForm {
    public interface Create {}
    public interface Update {}
    @NotNull(groups = Update.class)
    public Long id;
    @NotBlank(groups = Create.class)
    public String title;
    @JsonFormat(pattern = "yyyy-MM-dd HH:mm:ss")
    public java.time.LocalDateTime createdAt;
}
"#,
    );
    h.add_file(
        "src/main/java/com/demo/OrderCtrl.java",
        r#"package com.demo;
@ApiController
public class OrderCtrl {
    @PostMapping
    public void create(@Validated(OrderForm.Create.class) @RequestBody OrderForm form) {}
}
"#,
    );
    let ex = scan(&h.invocation(), "project").unwrap();
    assert_eq!(ex.detected_url, "http://localhost:9090/api/v1");
    assert_eq!(ex.endpoints.len(), 1, "{:?}", ex.warnings);
    assert_eq!(ex.endpoints[0].path, "/orders");
    assert!(!ex.endpoints[0].fingerprint.is_empty());
    let req_ref = ex.endpoints[0].operation["requestBody"]["content"]["application/json"]["schema"]
        ["allOf"][0]["$ref"]
        .as_str()
        .unwrap();
    let schema = ex
        .document
        .pointer(req_ref.strip_prefix('#').unwrap())
        .unwrap();
    let req = schema["required"].as_array().unwrap();
    assert!(req.iter().any(|v| v == "title"), "{schema}");
    assert!(!req.iter().any(|v| v == "id"), "{schema}");
    assert_eq!(
        schema["properties"]["createdAt"]["example"],
        "2026-11-17 12:30:00"
    );
}

#[test]
fn apifox_branches_folders_and_export_http_md_ts_formats() {
    let branches = apifox_helper_openidea::apifox::parse_branches(
        200,
        r#"{"data":[{"id":2,"name":"dev","isMain":false},{"id":1,"name":"main","isMain":true}]}"#,
    )
    .unwrap();
    assert_eq!(branches[0].name, "main");
    assert!(branches[0].is_main);

    let folders = apifox_helper_openidea::apifox::parse_folders(
        200,
        r#"{"data":[
            {"id":10,"name":"订单","parentId":0},
            {"id":11,"name":"创建","parentId":10},
            {"id":20,"name":"循环A","parentId":21},
            {"id":21,"name":"循环B","parentId":20}
        ]}"#,
        false,
    )
    .unwrap();
    assert!(
        folders
            .iter()
            .any(|f| f.id == "11" && f.path == "订单 / 创建")
    );
    assert!(folders.iter().any(|f| f.id == "20"));

    let doc = serde_json::json!({
        "openapi": "3.0.3",
        "info": { "title": "演示", "version": "1.0.0" },
        "paths": {
            "/users": {
                "post": {
                    "summary": "创建用户",
                    "requestBody": {
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/User" } } }
                    },
                    "responses": { "200": { "description": "OK" } }
                }
            }
        },
        "components": {
            "schemas": {
                "User": {
                    "type": "object",
                    "required": ["name"],
                    "properties": { "name": { "type": "string", "description": "姓名" } }
                }
            }
        }
    });
    let http = apifox_helper_openidea::export::Format::parse("http")
        .unwrap()
        .render_with_base_url(&doc, "http://127.0.0.1:8080/api")
        .unwrap();
    assert!(http.contains("@baseUrl = http://127.0.0.1:8080/api"));
    assert!(http.contains("POST {{baseUrl}}/users"));

    let md = apifox_helper_openidea::export::Format::parse("md")
        .unwrap()
        .render(&doc)
        .unwrap();
    assert!(md.contains("## POST `/users`"));
    assert!(md.contains("`name`"));

    let ts = apifox_helper_openidea::export::Format::parse("ts")
        .unwrap()
        .render(&doc)
        .unwrap();
    assert!(ts.contains("export interface User"));
    assert!(ts.contains("name: string;"));

    let bad_env = Config {
        debug_envs: vec![apifox_helper_openidea::apifox::DebugEnv {
            name: "Dev".into(),
            base_url: "http://localhost:8080".into(),
            global_headers: r#"{"X-{{secret:apifox_token}}":"1"}"#.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(bad_env.validate_headers().is_err());
}

#[test]
fn debug_env_and_origin_credential_isolation() {
    use apifox_helper_openidea::apifox::DebugEnv;
    use apifox_helper_openidea::plugin::{
        debug_request, is_credential_header, resolve_debug_defaults, url_origin,
    };

    assert_eq!(
        url_origin("https://SVC-A.example/ping").as_deref(),
        Some("https://svc-a.example:443")
    );
    assert_eq!(
        url_origin("http://svc-a.example/ping").as_deref(),
        Some("http://svc-a.example:80")
    );
    assert_ne!(
        url_origin("https://svc-a.example:8443/ping"),
        url_origin("https://svc-a.example:9443/ping")
    );

    for name in [
        "Authorization",
        "Proxy-Authorization",
        "Cookie",
        "X-API-Key",
        "X-Auth-Token",
        "X-Access-Key",
        "X-Custom-Header",
        "X-Author",
    ] {
        assert!(
            is_credential_header(name),
            "expected origin-bound header: {name}"
        );
    }
    for name in [
        "Content-Type",
        "Accept",
        "Accept-Language",
        "Cache-Control",
        "X-Request-Id",
        "X-Trace-Id",
    ] {
        assert!(
            !is_credential_header(name),
            "unexpected origin-bound header: {name}"
        );
    }

    // Cross-origin credential headers rejected (scheme / host / port, incl. custom key headers)
    for (bad_url, header_name) in [
        ("http://svc-a.example:8443/ping", "Authorization"),
        ("https://svc-b.example:8443/ping", "Authorization"),
        ("https://svc-a.example:9443/ping", "Authorization"),
        ("https://svc-a.example:9443/ping", "X-Access-Key"),
    ] {
        let res = debug_request(&serde_json::json!({
            "method": "GET",
            "url": bad_url,
            "headers": [[header_name, "secret-a"]],
            "headersOrigin": "https://svc-a.example:8443",
        }));
        assert!(
            res.is_err(),
            "expected cross-origin block for {header_name} -> {bad_url}"
        );
    }

    // Same-origin credentials allowed
    assert!(
        debug_request(&serde_json::json!({
            "method": "GET",
            "url": "https://svc-a.example:443/ping",
            "headers": [["Authorization", "Bearer secret-a"]],
            "headersOrigin": "https://svc-a.example:443",
        }))
        .is_ok()
    );

    // Cross-origin non-credential header allowed
    assert!(
        debug_request(&serde_json::json!({
            "method": "GET",
            "url": "https://svc-b.example:9443/ping",
            "headers": [["X-Trace-Id", "trace-1"]],
            "headersOrigin": "https://svc-a.example:8443",
        }))
        .is_ok()
    );

    // Active debug env with empty headers does NOT fall back to config.global_headers
    let cfg = Config {
        global_headers: r#"{"Authorization":"Bearer default"}"#.into(),
        debug_envs: vec![
            DebugEnv {
                name: "EnvA".into(),
                base_url: "https://svc-a.example:8443".into(),
                global_headers: r#"{"Authorization":"Bearer a"}"#.into(),
                ..Default::default()
            },
            DebugEnv {
                name: "EnvB".into(),
                base_url: "https://svc-b.example:9443".into(),
                global_headers: String::new(),
                ..Default::default()
            },
        ],
        active_debug_env: "EnvB".into(),
        ..Default::default()
    };
    let (base, headers) = resolve_debug_defaults(&cfg, "", "http://localhost:8080");
    assert_eq!(base, "https://svc-b.example:9443");
    assert_eq!(headers, "");
}

#[test]
fn auto_detected_port_change_and_missing_origin_strip_credentials() {
    use apifox_helper_openidea::apifox::DebugEnv;
    use apifox_helper_openidea::plugin::{build_command_debug_headers, resolve_debug_defaults};

    // 1. Auto-mode env approved on 8080, branch switches to 9090
    let auto_env_cfg = Config {
        debug_envs: vec![DebugEnv {
            name: "AutoLocal".into(),
            base_url: String::new(),
            global_headers: r#"{"Authorization":"Bearer token-8080","X-Trace":"t1"}"#.into(),
            headers_origin: "http://localhost:8080".into(),
        }],
        active_debug_env: "AutoLocal".into(),
        ..Default::default()
    };
    let (base_9090, headers_9090) =
        resolve_debug_defaults(&auto_env_cfg, "", "http://localhost:9090");
    assert_eq!(base_9090, "http://localhost:9090");
    assert!(!headers_9090.contains("Authorization"));
    assert!(headers_9090.contains("X-Trace"));

    let cmd_9090 = build_command_debug_headers(
        &auto_env_cfg,
        "",
        "http://localhost:9090",
        "http://localhost:9090/ping",
    );
    assert!(!cmd_9090.iter().any(|[k, _]| k == "Authorization"));
    assert!(cmd_9090.iter().any(|[k, v]| k == "X-Trace" && v == "t1"));

    // Matching origin 8080 includes credential; editing submitted URL to 9090 strips it
    let cmd_8080 = build_command_debug_headers(
        &auto_env_cfg,
        "",
        "http://localhost:8080",
        "http://localhost:8080/ping",
    );
    assert!(
        cmd_8080
            .iter()
            .any(|[k, v]| k == "Authorization" && v == "Bearer token-8080")
    );
    let cmd_edited_9090 = build_command_debug_headers(
        &auto_env_cfg,
        "",
        "http://localhost:8080",
        "http://localhost:9090/ping",
    );
    assert!(!cmd_edited_9090.iter().any(|[k, _]| k == "Authorization"));

    // 2. Missing headers_origin in auto mode strips credentials even on 8080
    let missing_origin_cfg = Config {
        debug_envs: vec![DebugEnv {
            name: "LegacyAuto".into(),
            base_url: String::new(),
            global_headers: r#"{"Authorization":"Bearer legacy","X-Trace":"t2"}"#.into(),
            headers_origin: String::new(),
        }],
        active_debug_env: "LegacyAuto".into(),
        ..Default::default()
    };
    let (_, legacy_headers) =
        resolve_debug_defaults(&missing_origin_cfg, "", "http://localhost:8080");
    assert!(!legacy_headers.contains("Authorization"));
    assert!(legacy_headers.contains("X-Trace"));
    let legacy_cmd = build_command_debug_headers(
        &missing_origin_cfg,
        "",
        "http://localhost:8080",
        "http://localhost:8080/ping",
    );
    assert!(!legacy_cmd.iter().any(|[k, _]| k == "Authorization"));

    // 3. Module default global_headers + global_headers_origin behaves identically
    let mod_default_cfg = Config {
        global_headers: r#"{"Authorization":"Bearer mod-8080","X-Trace":"t3"}"#.into(),
        global_headers_origin: "http://localhost:8080".into(),
        ..Default::default()
    };
    let (_, mod_9090) = resolve_debug_defaults(&mod_default_cfg, "", "http://localhost:9090");
    assert!(!mod_9090.contains("Authorization"));
    assert!(mod_9090.contains("X-Trace"));
    let mod_cmd_9090 = build_command_debug_headers(
        &mod_default_cfg,
        "",
        "http://localhost:9090",
        "http://localhost:9090/ping",
    );
    assert!(!mod_cmd_9090.iter().any(|[k, _]| k == "Authorization"));
}

#[test]
fn multi_module_legacy_upgrade_and_custom_key_header_isolation() {
    use apifox_helper_openidea::apifox::DebugEnv;
    use apifox_helper_openidea::plugin::{build_command_debug_headers, resolve_debug_defaults};

    // 1. Exact 0.1.26 multi-module upgrade repro: mod-b=9090, mod-a=8080, shared headers w/o origin
    let mut module_urls = std::collections::BTreeMap::new();
    module_urls.insert("mod-a".into(), "http://localhost:8080".into());
    module_urls.insert("mod-b".into(), "http://localhost:9090".into());
    let mut legacy_cfg = Config {
        module_urls,
        global_headers: r#"{"Authorization":"Bearer a-only","X-Access-Key":"ak-a","X-Trace":"t1"}"#
            .into(),
        global_headers_origin: String::new(),
        ..Default::default()
    };

    let cmd_b = build_command_debug_headers(
        &legacy_cfg,
        "mod-b",
        "http://localhost:8080",
        "http://localhost:9090/ping",
    );
    assert!(!cmd_b.iter().any(|[k, _]| k == "Authorization"));
    assert!(!cmd_b.iter().any(|[k, _]| k == "X-Access-Key"));
    assert!(cmd_b.iter().any(|[k, v]| k == "X-Trace" && v == "t1"));

    let (_, resolved_b) = resolve_debug_defaults(&legacy_cfg, "mod-b", "http://localhost:8080");
    assert!(!resolved_b.contains("Authorization"));
    assert!(!resolved_b.contains("X-Access-Key"));

    // mod-a is also stripped until global_headers_origin is explicitly bound
    let cmd_a_before = build_command_debug_headers(
        &legacy_cfg,
        "mod-a",
        "http://localhost:8080",
        "http://localhost:8080/ping",
    );
    assert!(!cmd_a_before.iter().any(|[k, _]| k == "Authorization"));
    assert!(!cmd_a_before.iter().any(|[k, _]| k == "X-Access-Key"));

    // Once explicitly bound to 8080, only mod-a on 8080 gets them; mod-b on 9090 still strips both
    legacy_cfg.global_headers_origin = "http://localhost:8080".into();
    let cmd_a_after = build_command_debug_headers(
        &legacy_cfg,
        "mod-a",
        "http://localhost:8080",
        "http://localhost:8080/ping",
    );
    assert!(
        cmd_a_after
            .iter()
            .any(|[k, v]| k == "Authorization" && v == "Bearer a-only")
    );
    assert!(
        cmd_a_after
            .iter()
            .any(|[k, v]| k == "X-Access-Key" && v == "ak-a")
    );
    let cmd_b_after = build_command_debug_headers(
        &legacy_cfg,
        "mod-b",
        "http://localhost:8080",
        "http://localhost:9090/ping",
    );
    assert!(!cmd_b_after.iter().any(|[k, _]| k == "Authorization"));
    assert!(!cmd_b_after.iter().any(|[k, _]| k == "X-Access-Key"));

    // 2. Custom key header (X-Access-Key) bound to approved origin across command debug
    let env_cfg = Config {
        debug_envs: vec![DebugEnv {
            name: "Env8080".into(),
            base_url: "http://localhost:8080".into(),
            global_headers: r#"{"X-Access-Key":"ak-8080","Accept":"application/json"}"#.into(),
            headers_origin: "http://localhost:8080".into(),
        }],
        active_debug_env: "Env8080".into(),
        ..Default::default()
    };
    let cmd_cross = build_command_debug_headers(
        &env_cfg,
        "",
        "http://localhost:8080",
        "http://localhost:9090/ping",
    );
    assert!(!cmd_cross.iter().any(|[k, _]| k == "X-Access-Key"));
    assert!(
        cmd_cross
            .iter()
            .any(|[k, v]| k == "Accept" && v == "application/json")
    );
}

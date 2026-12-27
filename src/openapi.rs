//! 将源码契约转换为 OpenAPI，上传前保留解析告警，避免静默覆盖不完整模型。
use crate::{
    schema::{ClassIndex, ResolveOutcome, Schemas, Type, decorate, typed_value},
    source::{self, Class, Method, annotation, has},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Endpoint {
    pub method: String,
    pub path: String,
    pub handler: String,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declaration_file: Option<String>,
    pub line: u32,
    pub end_line: u32,
    pub operation: Value,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub module_path: String,
    #[serde(default)]
    pub package: String,
    #[serde(default)]
    pub controller: String,
    #[serde(default)]
    pub controller_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Export {
    #[serde(default)]
    pub detected_url: String,
    pub document: Value,
    pub endpoints: Vec<Endpoint>,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub notices: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rule_prefixes: BTreeMap<String, String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointLocation {
    pub method: String,
    pub path: String,
    pub handler: String,
    pub file: String,
    pub declaration_file: Option<String>,
    pub line: u32,
}
#[derive(Default)]
pub struct Scope {
    pub paths: Vec<String>,
    pub method_line: Option<(String, u32)>,
}
fn path_matches(target: &str, scope_path: &str) -> bool {
    let prefix = scope_path.trim_end_matches('/');
    if prefix.is_empty() {
        return true;
    }
    target == scope_path
        || (target.starts_with(prefix) && target.as_bytes().get(prefix.len()) == Some(&b'/'))
}
impl Scope {
    pub(crate) fn accepts_class(&self, c: &Class) -> bool {
        if let Some((path, _)) = &self.method_line {
            return &c.path == path;
        }
        self.paths.is_empty() || self.paths.iter().any(|p| path_matches(&c.path, p))
    }
    pub(crate) fn accepts(&self, c: &Class, m: &Method) -> bool {
        if let Some((path, line)) = &self.method_line {
            return &c.path == path && m.start_line <= *line && m.end_line >= *line;
        }
        self.paths.is_empty() || self.paths.iter().any(|p| path_matches(&c.path, p))
    }
    pub(crate) fn matches_path(&self, path: &str) -> bool {
        if let Some((target, _)) = &self.method_line {
            return path == target;
        }
        self.paths.is_empty() || self.paths.iter().any(|p| path_matches(path, p))
    }
    pub(crate) fn matches_rule_dir(&self, dir: &str) -> bool {
        if dir.is_empty() {
            return true;
        }
        if let Some((target, _)) = &self.method_line {
            return path_matches(target, dir);
        }
        self.paths.is_empty()
            || self
                .paths
                .iter()
                .any(|p| path_matches(p, dir) || path_matches(dir, p))
    }
}

fn mappings(anns: &[source::Annotation]) -> Option<(Vec<String>, Vec<String>)> {
    for a in anns {
        let methods = match a.name.as_str() {
            "GetMapping" | "GET" => vec!["GET".into()],
            "PostMapping" | "POST" => vec!["POST".into()],
            "PutMapping" | "PUT" => vec!["PUT".into()],
            "DeleteMapping" | "DELETE" => vec!["DELETE".into()],
            "PatchMapping" | "PATCH" => vec!["PATCH".into()],
            "HEAD" => vec!["HEAD".into()],
            "OPTIONS" => vec!["OPTIONS".into()],
            "RequestMapping" => {
                let m = a.values("method");
                if m.is_empty() {
                    vec!["GET".into()]
                } else {
                    m.iter()
                        .map(|s| s.rsplit('.').next().unwrap_or(s).to_string())
                        .collect()
                }
            }
            _ => continue,
        };
        let paths = route_values(a);
        return Some((methods, paths));
    }
    None
}
pub fn is_endpoint_method(m: &Method) -> bool {
    mappings(&m.annotations).is_some()
}
fn route_values(a: &source::Annotation) -> Vec<String> {
    let key = if a.values("path").is_empty() {
        "value"
    } else {
        "path"
    };
    let values = a.values(key);
    if values.is_empty() {
        return if a.expressions.contains(key) {
            vec!["!constant:".into()]
        } else {
            vec![String::new()]
        };
    }
    values
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            if a.is_expr_item(key, i) {
                format!("!constant:{v}")
            } else {
                v
            }
        })
        .collect()
}
fn path_of(anns: &[source::Annotation]) -> Vec<String> {
    mappings(anns)
        .map(|(_, p)| p)
        .or_else(|| annotation(anns, "Path").map(route_values))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![String::new()])
}
fn normalize_media_type(v: &str) -> String {
    let trimmed = v.trim();
    if let Some(rest) = trimmed.strip_prefix('!') {
        let inner = normalize_media_type(rest);
        return if inner.is_empty() {
            String::new()
        } else {
            format!("!{inner}")
        };
    }
    if let Some((_, tail)) = trimmed.rsplit_once(".MediaType.") {
        return normalize_media_type(tail);
    }
    match trimmed {
        "MediaType.APPLICATION_JSON_VALUE"
        | "MediaType.APPLICATION_JSON"
        | "MediaType.APPLICATION_JSON_UTF8_VALUE"
        | "MediaType.APPLICATION_JSON_UTF8"
        | "APPLICATION_JSON_VALUE"
        | "APPLICATION_JSON"
        | "APPLICATION_JSON_UTF8_VALUE"
        | "APPLICATION_JSON_UTF8" => "application/json".into(),
        "MediaType.APPLICATION_FORM_URLENCODED_VALUE"
        | "MediaType.APPLICATION_FORM_URLENCODED"
        | "APPLICATION_FORM_URLENCODED_VALUE"
        | "APPLICATION_FORM_URLENCODED" => "application/x-www-form-urlencoded".into(),
        "MediaType.MULTIPART_FORM_DATA_VALUE"
        | "MediaType.MULTIPART_FORM_DATA"
        | "MULTIPART_FORM_DATA_VALUE"
        | "MULTIPART_FORM_DATA" => "multipart/form-data".into(),
        "MediaType.TEXT_PLAIN_VALUE"
        | "MediaType.TEXT_PLAIN"
        | "TEXT_PLAIN_VALUE"
        | "TEXT_PLAIN" => "text/plain".into(),
        "MediaType.TEXT_EVENT_STREAM_VALUE"
        | "MediaType.TEXT_EVENT_STREAM"
        | "TEXT_EVENT_STREAM_VALUE"
        | "TEXT_EVENT_STREAM" => "text/event-stream".into(),
        "MediaType.APPLICATION_XML_VALUE"
        | "MediaType.APPLICATION_XML"
        | "APPLICATION_XML_VALUE"
        | "APPLICATION_XML" => "application/xml".into(),
        "MediaType.TEXT_XML_VALUE" | "MediaType.TEXT_XML" | "TEXT_XML_VALUE" | "TEXT_XML" => {
            "text/xml".into()
        }
        "MediaType.TEXT_HTML_VALUE" | "MediaType.TEXT_HTML" | "TEXT_HTML_VALUE" | "TEXT_HTML" => {
            "text/html".into()
        }
        "MediaType.APPLICATION_OCTET_STREAM_VALUE"
        | "MediaType.APPLICATION_OCTET_STREAM"
        | "APPLICATION_OCTET_STREAM_VALUE"
        | "APPLICATION_OCTET_STREAM" => "application/octet-stream".into(),
        "MediaType.APPLICATION_NDJSON_VALUE"
        | "MediaType.APPLICATION_NDJSON"
        | "APPLICATION_NDJSON_VALUE"
        | "APPLICATION_NDJSON" => "application/x-ndjson".into(),
        "MediaType.APPLICATION_PDF_VALUE"
        | "MediaType.APPLICATION_PDF"
        | "APPLICATION_PDF_VALUE"
        | "APPLICATION_PDF" => "application/pdf".into(),
        "MediaType.ALL_VALUE" | "MediaType.ALL" | "ALL_VALUE" | "ALL" => "*/*".into(),
        _ => trimmed
            .split(';')
            .next()
            .unwrap_or(trimmed)
            .trim()
            .to_string(),
    }
}
fn explicit_media(anns: &[source::Annotation], class: &Class, key: &str) -> Vec<String> {
    let ann_name = if key == "produces" {
        "Produces"
    } else {
        "Consumes"
    };
    let vals = anns
        .iter()
        .find_map(|a| {
            let v = a.values(key);
            if v.is_empty() { None } else { Some(v) }
        })
        .or_else(|| annotation(anns, ann_name).map(|a| a.values("value")))
        .or_else(|| {
            class.annotations.iter().find_map(|a| {
                let v = a.values(key);
                if v.is_empty() { None } else { Some(v) }
            })
        })
        .or_else(|| annotation(&class.annotations, ann_name).map(|a| a.values("value")))
        .unwrap_or_default();
    vals.into_iter()
        .map(|v| normalize_media_type(&v))
        .filter(|v| !v.is_empty())
        .collect()
}
fn media(anns: &[source::Annotation], class: &Class, key: &str, default: &str) -> Vec<String> {
    let vals: Vec<String> = explicit_media(anns, class, key)
        .into_iter()
        .filter(|v| !v.starts_with('!'))
        .collect();
    if vals.is_empty() {
        vec![default.into()]
    } else {
        vals
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RouteConditions {
    consumes: BTreeSet<String>,
    produces: BTreeSet<String>,
    params: BTreeSet<String>,
    headers: BTreeSet<String>,
}
struct CondOrigin {
    cond: RouteConditions,
    is_feign: bool,
}
struct RouteEntry {
    index: usize,
    conds: Vec<CondOrigin>,
    origin_is_feign: bool,
    has_controller: bool,
    contrib_ops: Vec<(bool, Value)>,
}
type ModuleRoutes = BTreeMap<String, RouteEntry>;
type RouteIndex = HashMap<(String, String), ModuleRoutes>;

/// 只有控制器覆盖了客户端的所有条件变体时，才能忽略整个跨模块 Feign 声明。
fn mirror_pairs(modules: &ModuleRoutes) -> impl Iterator<Item = (usize, usize)> + '_ {
    modules
        .values()
        .filter(|entry| !entry.has_controller)
        .filter_map(|client| {
            let controller = modules
                .values()
                .filter(|entry| entry.has_controller)
                .filter(|entry| {
                    client.conds.iter().all(|f| {
                        entry
                            .conds
                            .iter()
                            .any(|c| !c.is_feign && !f.cond.is_distinct_from(&c.cond))
                    })
                })
                .map(|entry| entry.index)
                .min()?;
            Some((client.index, controller))
        })
}

fn remove_mirrors<T>(items: &mut Vec<T>, mirrors: &HashSet<usize>) {
    if !mirrors.is_empty() {
        let mut index = 0;
        items.retain(|_| {
            let keep = !mirrors.contains(&index);
            index += 1;
            keep
        });
    }
}

fn update_endpoint_source(
    ep: &mut Endpoint,
    c: &Class,
    m: &Method,
    declaration: &Class,
    inherited: bool,
    controller_name: String,
) {
    ep.handler = format!("{}.{}", c.name, m.name);
    ep.file = c.path.clone();
    ep.declaration_file = inherited.then(|| declaration.path.clone());
    ep.line = m.line;
    ep.end_line = m.end_line;
    let module_path = source_module_path(&c.path);
    ep.module = module_path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("项目")
        .to_string();
    ep.module_path = module_path;
    ep.package = c.package.clone();
    ep.controller = c.name.clone();
    ep.controller_name = controller_name;
}
fn source_module_path(path: &str) -> String {
    path.rsplit_once("/src/")
        .map(|(prefix, _)| prefix.to_string())
        .unwrap_or_default()
}

/// 模块内条件合并完成后再生成文档，避免后续变体覆盖其他模块的首个声明。
pub(crate) fn merged_paths(endpoints: &[Endpoint]) -> Value {
    let mut paths = json!({});
    for ep in endpoints {
        let item = &mut paths[&ep.path];
        let method = ep.method.to_ascii_lowercase();
        if item[&method].is_null() {
            item[method] = ep.operation.clone();
        }
    }
    paths
}

fn normalize_condition_expr(raw: &str, lowercase_key: bool) -> String {
    let trimmed = raw.trim();
    if let Some((k, v)) = trimmed.split_once("!=") {
        let key = if lowercase_key {
            k.trim().to_ascii_lowercase()
        } else {
            k.trim().to_string()
        };
        format!("{key}!={}", v.trim())
    } else if let Some((k, v)) = trimmed.split_once('=') {
        let key = if lowercase_key {
            k.trim().to_ascii_lowercase()
        } else {
            k.trim().to_string()
        };
        format!("{key}={}", v.trim())
    } else if lowercase_key {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}
fn route_conditions(anns: &[source::Annotation], class: &Class) -> RouteConditions {
    let consumes = explicit_media(anns, class, "consumes")
        .into_iter()
        .map(|v| v.to_ascii_lowercase())
        .filter(|v| v != "*/*")
        .collect();
    let produces = explicit_media(anns, class, "produces")
        .into_iter()
        .map(|v| v.to_ascii_lowercase())
        .filter(|v| v != "*/*")
        .collect();
    let params = anns
        .iter()
        .chain(class.annotations.iter())
        .flat_map(|a| a.values("params"))
        .map(|v| normalize_condition_expr(&v, false))
        .filter(|v| !v.is_empty())
        .collect();
    let headers = anns
        .iter()
        .chain(class.annotations.iter())
        .flat_map(|a| a.values("headers"))
        .map(|v| normalize_condition_expr(&v, true))
        .filter(|v| !v.is_empty())
        .collect();
    RouteConditions {
        consumes,
        produces,
        params,
        headers,
    }
}
fn media_condition_distinguishes(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    if a == b {
        return false;
    }
    if a.is_empty() || b.is_empty() {
        return true;
    }
    let pos_a: BTreeSet<&str> = a
        .iter()
        .map(String::as_str)
        .filter(|v| !v.starts_with('!'))
        .collect();
    let pos_b: BTreeSet<&str> = b
        .iter()
        .map(String::as_str)
        .filter(|v| !v.starts_with('!'))
        .collect();
    pos_a.is_disjoint(&pos_b)
}
impl RouteConditions {
    fn distinguishing_reasons(&self, other: &Self) -> Vec<&'static str> {
        let mut reasons = Vec::new();
        if media_condition_distinguishes(&self.consumes, &other.consumes) {
            reasons.push("consumes");
        }
        if media_condition_distinguishes(&self.produces, &other.produces) {
            reasons.push("produces");
        }
        if self.params != other.params {
            reasons.push("params");
        }
        if self.headers != other.headers {
            reasons.push("headers");
        }
        reasons
    }
    fn is_distinct_from(&self, other: &Self) -> bool {
        !self.distinguishing_reasons(other).is_empty()
    }
}
fn is_multipart_type(ty: &Type, ctx: &Class, schemas: &mut Schemas) -> bool {
    if ty.is_type_var {
        return false;
    }
    let simple = ty.simple();
    if simple == "MultipartFile" {
        return true;
    }
    if matches!(simple, "FilePart" | "Part") && schemas.resolve_type(ty, ctx).is_none() {
        let external = Schemas::external_name(&ty.name, ctx);
        if matches!(
            external.as_str(),
            "org.springframework.http.codec.multipart.FilePart"
                | "org.springframework.http.codec.multipart.Part"
                | "jakarta.servlet.http.Part"
                | "javax.servlet.http.Part"
        ) {
            return true;
        }
    }
    ty.args
        .iter()
        .any(|arg| is_multipart_type(arg, ctx, schemas))
}
fn join_path(a: &str, b: &str) -> String {
    let p = format!("{}/{}", a.trim_matches('/'), b.trim_matches('/'));
    format!("/{}", p.trim_matches('/'))
}
fn operation(
    class: &Class,
    declaration: &Class,
    em: &EffectiveMethod,
    schemas: &mut Schemas,
    path: &str,
    verb: &str,
) -> Value {
    let m = &em.method;
    schemas.begin_operation_for(class);
    let title = crate::documentation::operation_title(m);
    let folder = crate::documentation::controller_title(class);
    let tags = crate::documentation::operation_tags(class, m);
    let description = crate::documentation::operation_description(m);
    let mut op = json!({"summary":title,"description":description,"tags":tags,"x-apifox-folder":folder,"parameters":[],"responses":{}});
    if crate::documentation::operation_deprecated(class, m) {
        op["deprecated"] = json!(true);
    }
    let mut params = Vec::new();
    let mut form = serde_json::Map::new();
    let mut form_required = Vec::new();
    let mut multipart = false;
    for (idx, p) in m.params.iter().enumerate() {
        if let Some(a) = annotation(&p.annotations, "PathVariable")
            && a.value("required").as_deref() == Some("false")
        {
            let name = a
                .value("name")
                .or_else(|| a.value("value"))
                .unwrap_or_else(|| p.name.clone());
            if !path.contains(&format!("{{{name}}}")) && !path.contains(&format!("{{{name}:")) {
                continue;
            }
        }
        let ty = em
            .param_types
            .get(idx)
            .cloned()
            .unwrap_or_else(|| Type::parse(&p.ty));
        if has(&p.annotations, "RequestAttribute")
            || has(&p.annotations, "Context")
            || annotation(&p.annotations, "Parameter")
                .and_then(|a| a.value("hidden"))
                .as_deref()
                == Some("true")
            || matches!(
                ty.simple(),
                "HttpServletRequest"
                    | "HttpServletResponse"
                    | "HttpSession"
                    | "ServletRequest"
                    | "ServletResponse"
                    | "NativeWebRequest"
                    | "ServerWebExchange"
                    | "ServerHttpRequest"
                    | "ServerHttpResponse"
                    | "RedirectAttributes"
                    | "SessionStatus"
                    | "UriComponentsBuilder"
                    | "ServletUriComponentsBuilder"
                    | "Principal"
                    | "Authentication"
                    | "BindingResult"
                    | "Errors"
                    | "Model"
                    | "ModelMap"
                    | "WebRequest"
                    | "Continuation"
            )
        {
            continue;
        }
        let v_groups = crate::schema::extract_validation_groups(&p.annotations);
        let pushed_groups = !v_groups.is_empty();
        if pushed_groups {
            schemas.push_validation_groups(v_groups);
        }
        let base = schemas.schema(&ty, declaration);
        if pushed_groups {
            schemas.pop_validation_groups();
        }
        let mut schema = if base.get("$ref").is_some() {
            json!({"allOf":[base]})
        } else {
            base
        };
        decorate(&mut schema, p);
        let desc = crate::documentation::parameter_description(p, m);
        if crate::documentation::spring_request_body(p).is_some()
            || has(&p.annotations, "Body")
            || (has(&class.annotations, "Path")
                && ![
                    "QueryParam",
                    "PathParam",
                    "HeaderParam",
                    "CookieParam",
                    "FormParam",
                    "BeanParam",
                ]
                .iter()
                .any(|a| has(&p.annotations, a)))
        {
            let required = crate::documentation::spring_request_body(p)
                .and_then(|a| a.value("required"))
                .as_deref()
                != Some("false");
            let mut content = serde_json::Map::new();
            for media in media(&m.annotations, class, "consumes", "application/json") {
                content.insert(media, json!({"schema":schema}));
            }
            let body_description = crate::documentation::request_body_description(p, m);
            op["requestBody"] =
                json!({"required":required,"description":body_description,"content":content});
            continue;
        }
        let ann = [
            ("PathVariable", "path"),
            ("PathParam", "path"),
            ("RequestHeader", "header"),
            ("HeaderParam", "header"),
            ("CookieValue", "cookie"),
            ("CookieParam", "cookie"),
            ("RequestParam", "query"),
            ("QueryParam", "query"),
            ("RequestPart", "form"),
            ("FormParam", "form"),
        ]
        .into_iter()
        .find_map(|(n, loc)| annotation(&p.annotations, n).map(|a| (a, loc)));
        let (name, loc, required, default) = if let Some((a, loc)) = ann {
            let default = a.value("defaultValue");
            (
                a.value("name")
                    .or_else(|| a.value("value"))
                    .unwrap_or_else(|| p.name.clone()),
                loc,
                loc == "path"
                    || (a.value("required").as_deref() != Some("false")
                        && default.is_none()
                        && !ty.nullable),
                default,
            )
        } else {
            let swagger_param = crate::documentation::parameter_annotation(p, m);
            let param_in = swagger_param
                .and_then(|a| a.value("in"))
                .and_then(|v| match v.rsplit('.').next().unwrap_or(&v) {
                    "HEADER" | "header" => Some("header"),
                    "PATH" | "path" => Some("path"),
                    "COOKIE" | "cookie" => Some("cookie"),
                    "QUERY" | "query" => Some("query"),
                    _ => None,
                })
                .unwrap_or("query");
            let req = param_in == "path"
                || has(&p.annotations, "NotNull")
                || swagger_param.and_then(|a| a.value("required")).as_deref() == Some("true");
            (
                swagger_param
                    .and_then(|a| a.text("name"))
                    .unwrap_or_else(|| p.name.clone()),
                param_in,
                req,
                None,
            )
        };
        if let Some(default) = default {
            schema["default"] = typed_value(&default, &schema);
        }
        let is_multipart = is_multipart_type(&ty, declaration, schemas);
        if loc == "form" || is_multipart {
            multipart |= is_multipart || has(&p.annotations, "RequestPart");
            if !desc.is_empty() {
                schema["description"] = json!(desc);
            }
            if crate::documentation::parameter_deprecated(p, m) {
                schema["deprecated"] = json!(true);
            }
            form.insert(name.clone(), schema);
            if required {
                form_required.push(name);
            }
            continue;
        }
        if ann.is_none() && loc == "query" && schemas.resolve_type(&ty, declaration).is_some() {
            let reference = schema
                .get("$ref")
                .or_else(|| schema.pointer("/allOf/0/$ref"))
                .unwrap_or(&Value::Null)
                .as_str()
                .and_then(|s| s.rsplit('/').next())
                .map(str::to_owned);
            if let Some(shape) = reference.and_then(|r| schemas.components.get(&r)).cloned()
                && let Some(fields) = shape["properties"].as_object()
            {
                let dto_deprecated = crate::documentation::parameter_deprecated(p, m)
                    || shape.get("deprecated") == Some(&json!(true));
                for (n, s) in fields {
                    let mut param = json!({
                        "name": n,
                        "in": "query",
                        "required": shape["required"].as_array().is_some_and(|v| v.contains(&json!(n))),
                        "schema": s
                    });
                    if let Some(d) = s
                        .get("description")
                        .and_then(Value::as_str)
                        .and_then(source::nonempty)
                    {
                        param["description"] = json!(d);
                    }
                    if dto_deprecated || s.get("deprecated") == Some(&json!(true)) {
                        param["deprecated"] = json!(true);
                    }
                    params.push(param);
                }
                continue;
            }
        }
        let mut param =
            json!({"name":name,"in":loc,"required":required,"description":desc,"schema":schema});
        if crate::documentation::parameter_deprecated(p, m) {
            param["deprecated"] = json!(true);
        }
        params.push(param);
    }
    if !form.is_empty() {
        let mut schema = json!({"type":"object","properties":form});
        if !form_required.is_empty() {
            schema["required"] = json!(form_required);
        }
        let content = if multipart {
            "multipart/form-data"
        } else {
            "application/x-www-form-urlencoded"
        };
        op["requestBody"] = json!({"required":true,"content":{content:{"schema":schema}}});
    }
    if op.get("requestBody").is_none() && matches!(verb, "POST" | "PUT" | "PATCH") {
        let consumes: Vec<String> = explicit_media(&m.annotations, class, "consumes")
            .into_iter()
            .filter(|v| !v.starts_with('!') && v != "*/*")
            .collect();
        if !consumes.is_empty() {
            let mut content = serde_json::Map::new();
            for media in consumes {
                let schema = if media.starts_with("text/") {
                    json!({"type": "string"})
                } else if media == "application/octet-stream" {
                    json!({"type": "string", "format": "binary"})
                } else {
                    json!({"type": "object"})
                };
                content.insert(media, json!({"schema": schema}));
            }
            op["requestBody"] = json!({"required": false, "content": content});
        }
    }
    op["parameters"] = json!(params);
    let mut response =
        json!({"description":source::tag(&m.doc,"return").unwrap_or_else(||"成功".into())});
    let ty = &em.return_type;
    let is_void = matches!(ty.simple(), "void" | "Void" | "Unit")
        || (matches!(ty.simple(), "ResponseEntity" | "Mono")
            && ty
                .args
                .first()
                .is_some_and(|t| matches!(t.simple(), "Void" | "Unit")));
    if !is_void {
        let schema = schemas.schema(ty, declaration);
        let mut content = serde_json::Map::new();
        for media in media(&m.annotations, class, "produces", "application/json") {
            content.insert(media, json!({"schema":schema}));
        }
        response["content"] = json!(content);
    }
    let status = annotation(&m.annotations, "ResponseStatus")
        .and_then(|a| a.value("code").or_else(|| a.value("value")))
        .map(|s| {
            let token = s.rsplit('.').next().unwrap_or(&s).trim();
            match token {
                "OK" => "200".into(),
                "CREATED" => "201".into(),
                "ACCEPTED" => "202".into(),
                "NO_CONTENT" => "204".into(),
                "PARTIAL_CONTENT" => "206".into(),
                "MOVED_PERMANENTLY" => "301".into(),
                "FOUND" => "302".into(),
                "SEE_OTHER" => "303".into(),
                "NOT_MODIFIED" => "304".into(),
                "TEMPORARY_REDIRECT" => "307".into(),
                "PERMANENT_REDIRECT" => "308".into(),
                "BAD_REQUEST" => "400".into(),
                "UNAUTHORIZED" => "401".into(),
                "FORBIDDEN" => "403".into(),
                "NOT_FOUND" => "404".into(),
                "METHOD_NOT_ALLOWED" => "405".into(),
                "CONFLICT" => "409".into(),
                "GONE" => "410".into(),
                "UNPROCESSABLE_ENTITY" => "422".into(),
                "TOO_MANY_REQUESTS" => "429".into(),
                "INTERNAL_SERVER_ERROR" => "500".into(),
                "NOT_IMPLEMENTED" => "501".into(),
                "BAD_GATEWAY" => "502".into(),
                "SERVICE_UNAVAILABLE" => "503".into(),
                "GATEWAY_TIMEOUT" => "504".into(),
                n if n.len() == 3
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && n.parse::<u16>().is_ok_and(|c| (100..=599).contains(&c)) =>
                {
                    n.to_string()
                }
                _ => "200".into(),
            }
        })
        .unwrap_or_else(|| "200".into());
    let descriptions = crate::documentation::response_descriptions(class, m);
    if let Some(Some(description)) = descriptions.get(&status) {
        response["description"] = json!(description);
    }
    op["responses"][&status] = response;
    for (code, description) in descriptions {
        if code != status {
            op["responses"][&code] =
                json!({"description":description.unwrap_or_else(||"响应".into())});
        }
    }
    op
}

/// Spring 正则可以包含量词、字符类和转义括号；只有变量最外层的括号进入 OpenAPI。
fn normalize_route(path: &str) -> Result<String, String> {
    let mut cleaned = String::new();
    let (mut variable, mut regex, mut escaped, mut catch_all) = (false, false, false, false);
    let (mut braces, mut classes, mut name_len) = (0usize, 0usize, 0usize);
    for ch in path.chars() {
        if regex {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                '[' => classes += 1,
                ']' if classes > 0 => classes -= 1,
                _ if classes > 0 => (),
                '{' => braces += 1,
                '}' if braces > 0 => braces -= 1,
                '}' => {
                    variable = false;
                    regex = false;
                    cleaned.push('}');
                }
                _ => (),
            }
        } else if variable {
            match ch {
                '*' if name_len == 0 && !catch_all => catch_all = true,
                '*' if name_len == 0 => return Err("变量名为空或包含嵌套括号".into()),
                ':' if name_len > 0 => regex = true,
                '}' if name_len > 0 => {
                    variable = false;
                    cleaned.push('}');
                }
                '{' | '}' | ':' => return Err("变量名为空或包含嵌套括号".into()),
                _ => {
                    name_len += 1;
                    cleaned.push(ch);
                }
            }
        } else {
            match ch {
                '{' => {
                    variable = true;
                    catch_all = false;
                    name_len = 0;
                    cleaned.push(ch);
                }
                '}' => return Err("存在多余的闭合括号".into()),
                _ => cleaned.push(ch),
            }
        }
    }
    if variable {
        return Err("路径变量或正则未闭合".into());
    }
    Ok(cleaned)
}

fn find_constant_in_hierarchy<'a>(
    name: &str,
    ctx: &'a Class,
    index: &ClassIndex<'a>,
    seen: &mut BTreeSet<String>,
    broken: &mut Option<String>,
) -> Option<(&'a Class, &'a str)> {
    if !seen.insert(ctx.qualified()) {
        return None;
    }
    if let Some(val) = ctx.constants.get(name) {
        return Some((ctx, val.as_str()));
    }
    let mut enclosing = ctx.name.as_str();
    while let Some((parent_name, _)) = enclosing.rsplit_once('.') {
        let candidate = if ctx.package.is_empty() {
            parent_name.to_string()
        } else {
            format!("{}.{parent_name}", ctx.package)
        };
        match index.resolve_qualified(&candidate, ctx) {
            ResolveOutcome::Found(parent) => {
                if let Some(found) = find_constant_in_hierarchy(name, parent, index, seen, broken) {
                    return Some(found);
                }
                if broken.is_some() {
                    return None;
                }
            }
            ResolveOutcome::Broken { warnings, .. } => {
                *broken = warnings.into_iter().next();
                return None;
            }
            ResolveOutcome::Ambiguous(_) | ResolveOutcome::Missing => {}
        }
        enclosing = parent_name;
    }
    for base in ctx.bases.iter().chain(ctx.interfaces.iter()) {
        let ty = Type::parse(base);
        match index.resolve(&ty.name, ctx, false) {
            ResolveOutcome::Found(parent) => {
                if let Some(found) = find_constant_in_hierarchy(name, parent, index, seen, broken) {
                    return Some(found);
                }
                if broken.is_some() {
                    return None;
                }
            }
            ResolveOutcome::Broken { warnings, .. } => {
                *broken = warnings.into_iter().next();
                return None;
            }
            ResolveOutcome::Ambiguous(_) | ResolveOutcome::Missing => {}
        }
    }
    None
}

fn find_constant<'a>(
    ident: &str,
    ctx: &'a Class,
    index: &ClassIndex<'a>,
    ambiguity: &mut Option<String>,
    broken: &mut Option<String>,
) -> Option<(&'a Class, String, &'a str)> {
    if let Some((holder, const_name)) = ident.rsplit_once('.') {
        let holder_class = match index.resolve(holder, ctx, false) {
            ResolveOutcome::Found(c) => c,
            ResolveOutcome::Broken { warnings, .. } => {
                *broken = warnings.into_iter().next();
                return None;
            }
            ResolveOutcome::Ambiguous(_) | ResolveOutcome::Missing => return None,
        };
        let (owner, val) = find_constant_in_hierarchy(
            const_name,
            holder_class,
            index,
            &mut BTreeSet::new(),
            broken,
        )?;
        return Some((owner, const_name.to_string(), val));
    }
    if let Some((owner, val)) =
        find_constant_in_hierarchy(ident, ctx, index, &mut BTreeSet::new(), broken)
    {
        return Some((owner, ident.to_string(), val));
    }
    if broken.is_some() {
        return None;
    }
    for suffix in [format!(".{ident}"), ".*".to_owned()] {
        let mut candidates = BTreeMap::new();
        let mut explicit = false;
        for holder_name in ctx
            .static_imports
            .iter()
            .chain(ctx.imports.iter())
            .filter_map(|imp| imp.strip_suffix(&suffix))
        {
            explicit |= suffix != ".*";
            match index.resolve_qualified(holder_name, ctx) {
                ResolveOutcome::Found(holder) => {
                    if let Some((owner, value)) = find_constant_in_hierarchy(
                        ident,
                        holder,
                        index,
                        &mut BTreeSet::new(),
                        broken,
                    ) {
                        candidates.insert(owner.qualified(), (owner, ident.to_string(), value));
                    } else if broken.is_some() {
                        return None;
                    }
                }
                ResolveOutcome::Broken { warnings, .. } => {
                    *broken = warnings.into_iter().next();
                    return None;
                }
                ResolveOutcome::Ambiguous(_) | ResolveOutcome::Missing => {}
            }
        }
        if candidates.len() > 1 {
            *ambiguity = Some(format!(
                "路由常量 {ident} 导入歧义：{}",
                candidates.keys().cloned().collect::<Vec<_>>().join("、")
            ));
            return None;
        }
        if explicit || !candidates.is_empty() {
            return if candidates.len() == 1 {
                candidates.into_values().next()
            } else {
                None
            };
        }
    }
    None
}

fn split_plus_outside_quotes(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '+' if !in_quotes => {
                parts.push(s[start..idx].trim());
                start = idx + 1;
            }
            _ => (),
        }
    }
    parts.push(s[start..].trim());
    parts
}

fn resolve_route_expr(
    expr: &str,
    ctx: &Class,
    index: &ClassIndex,
    visited: &mut BTreeSet<(String, String)>,
    depth: usize,
    ambiguity: &mut Option<String>,
    broken: &mut Option<String>,
) -> Option<String> {
    if depth > 16 || expr.is_empty() {
        return None;
    }
    let mut out = String::new();
    for part in split_plus_outside_quotes(expr) {
        if part.is_empty() {
            return None;
        }
        if part.starts_with('"') && part.ends_with('"') && part.len() >= 2 {
            out.push_str(&serde_json::from_str::<String>(part).ok()?);
        } else if part
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
            && part
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '$'))
            && !part.starts_with('.')
            && !part.ends_with('.')
        {
            let (owner, name, raw_val) = find_constant(part, ctx, index, ambiguity, broken)?;
            let key = (owner.qualified(), name);
            if !visited.insert(key.clone()) {
                return None;
            }
            let resolved =
                resolve_route_expr(raw_val, owner, index, visited, depth + 1, ambiguity, broken);
            visited.remove(&key);
            out.push_str(&resolved?);
        } else {
            return None;
        }
    }
    Some(out)
}

fn resolve_route_candidate(
    raw: &str,
    contexts: &[&Class],
    index: &ClassIndex,
    controller_path: &str,
) -> Result<String, String> {
    let Some(expr) = raw.strip_prefix("!constant:") else {
        return Ok(raw.to_string());
    };
    for ctx in contexts {
        let mut ambiguity = None;
        let mut broken = None;
        if let Some(resolved) = resolve_route_expr(
            expr,
            ctx,
            index,
            &mut BTreeSet::new(),
            0,
            &mut ambiguity,
            &mut broken,
        ) {
            return Ok(resolved);
        }
        if let Some(reason) = ambiguity {
            return Err(format!("{reason}（{controller_path}）"));
        }
        if let Some(reason) = broken {
            return Err(format!(
                "路由常量 {expr} 依赖未完成源码（{controller_path}）：{reason}"
            ));
        }
    }
    Err(format!("路由包含未解析的常量 {expr}（{controller_path}）"))
}

struct EffectiveMethod<'a> {
    method: Method,
    is_inherited: bool,
    owner: &'a Class,
    mapping_owner: &'a Class,
    return_type: Type,
    param_types: Vec<Type>,
}

fn substitute_with_type_vars(
    ty: &Type,
    ctx: &Class,
    index: &ClassIndex,
    bindings: &BTreeMap<String, Type>,
    class_params: &BTreeSet<String>,
    method_params: &BTreeSet<String>,
) -> Type {
    let matches_method_param = !ty.name.contains('.')
        && method_params
            .iter()
            .any(|g| crate::schema::same_type_param(g, &ty.name));
    if !matches_method_param
        && !index.has_own_member_type(&ty.name, ctx)
        && let Some(subst) = crate::schema::lookup_binding(bindings, &ty.name)
    {
        let mut t = subst.clone();
        t.array += ty.array;
        t.nullable |= ty.nullable;
        return t;
    }
    let matches_class_param = !ty.name.contains('.')
        && class_params
            .iter()
            .any(|g| crate::schema::same_type_param(g, &ty.name));
    Type {
        is_type_var: ty.is_type_var || matches_method_param || matches_class_param,
        args: ty
            .args
            .iter()
            .map(|a| {
                substitute_with_type_vars(a, ctx, index, bindings, class_params, method_params)
            })
            .collect(),
        ..ty.clone()
    }
}

fn bound_type(
    ty: &Type,
    ctx: &Class,
    index: &ClassIndex,
    bindings: &BTreeMap<String, Type>,
) -> Type {
    let mut ignored = BTreeSet::new();
    bound_type_with_broken(ty, ctx, index, bindings, &mut ignored, None)
}

fn bound_type_with_broken(
    ty: &Type,
    ctx: &Class,
    index: &ClassIndex,
    bindings: &BTreeMap<String, Type>,
    broken_warnings: &mut BTreeSet<String>,
    req_mod: Option<&str>,
) -> Type {
    if crate::schema::lookup_binding(bindings, &ty.name).is_some() {
        return ty.substitute(bindings);
    }
    if index.is_type_param(&ty.name, ctx) {
        return Type {
            name: ty.name.clone(),
            is_type_var: true,
            args: ty
                .args
                .iter()
                .map(|arg| {
                    bound_type_with_broken(arg, ctx, index, bindings, broken_warnings, req_mod)
                })
                .collect(),
            ..ty.clone()
        };
    }
    use crate::schema::TypeOrigin;
    let (name, origin) = match index.resolve_with_request_mod(&ty.name, ctx, true, req_mod) {
        ResolveOutcome::Found(c) => (
            c.qualified(),
            TypeOrigin::resolved(
                c,
                if ctx.is_external {
                    req_mod
                } else {
                    Some(crate::schema::source_module_path(&ctx.path))
                },
            ),
        ),
        ResolveOutcome::Broken {
            warnings,
            qualified,
        } => {
            broken_warnings.extend(warnings);
            (
                qualified.unwrap_or_else(|| Schemas::external_name(&ty.name, ctx)),
                TypeOrigin::Unbound,
            )
        }
        ResolveOutcome::Ambiguous(candidates) => {
            broken_warnings.insert(crate::schema::ambiguous_type_warning(
                &ty.name, ctx, candidates,
            ));
            (Schemas::external_name(&ty.name, ctx), TypeOrigin::Unbound)
        }
        ResolveOutcome::Missing => (Schemas::external_name(&ty.name, ctx), TypeOrigin::Unbound),
    };
    Type {
        name,
        origin,
        args: ty
            .args
            .iter()
            .map(|arg| bound_type_with_broken(arg, ctx, index, bindings, broken_warnings, req_mod))
            .collect(),
        ..ty.clone()
    }
}

fn normalize_method_key_type(ty: &Type) -> String {
    let base = match ty.name.as_str() {
        "int" | "java.lang.Integer" | "Integer" | "kotlin.Int" | "Int" => "int",
        "long" | "java.lang.Long" | "Long" | "kotlin.Long" => "long",
        "short" | "java.lang.Short" | "Short" | "kotlin.Short" => "short",
        "byte" | "java.lang.Byte" | "Byte" | "kotlin.Byte" => "byte",
        "boolean" | "java.lang.Boolean" | "Boolean" | "kotlin.Boolean" => "boolean",
        "float" | "java.lang.Float" | "Float" | "kotlin.Float" => "float",
        "double" | "java.lang.Double" | "Double" | "kotlin.Double" => "double",
        "char" | "java.lang.Character" | "Character" | "kotlin.Char" | "Char" => "char",
        "java.lang.String" | "kotlin.String" | "String" => "String",
        "java.lang.Object" | "kotlin.Any" | "Object" | "Any" => "Object",
        "java.math.BigDecimal" | "BigDecimal" => "BigDecimal",
        "java.math.BigInteger" | "BigInteger" => "BigInteger",
        "java.util.UUID" | "UUID" => "UUID",
        "java.util.Optional" | "Optional" => "Optional",
        "java.util.List"
        | "kotlin.collections.List"
        | "kotlin.collections.MutableList"
        | "List" => "List",
        "java.util.Set" | "kotlin.collections.Set" | "kotlin.collections.MutableSet" | "Set" => {
            "Set"
        }
        "java.util.Map" | "kotlin.collections.Map" | "kotlin.collections.MutableMap" | "Map" => {
            "Map"
        }
        "java.util.Collection"
        | "kotlin.collections.Collection"
        | "kotlin.collections.MutableCollection"
        | "Collection" => "Collection",
        other => other,
    };
    let args = if ty.args.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            ty.args
                .iter()
                .map(normalize_method_key_type)
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    format!("{base}{args}{}", "[]".repeat(ty.array as usize))
}

fn method_key(
    m: &Method,
    owner: &Class,
    index: &ClassIndex,
    bindings: &BTreeMap<String, Type>,
) -> (String, Vec<String>) {
    (
        m.name.clone(),
        m.params
            .iter()
            .map(|p| {
                let bound = bound_type(&Type::parse(&p.ty), owner, index, bindings);
                normalize_method_key_type(&bound)
            })
            .collect(),
    )
}

type AncestorBindings<'a> = Vec<(&'a Class, BTreeMap<String, Type>)>;

fn collect_ancestors_with_broken<'a>(
    c: &'a Class,
    index: &ClassIndex<'a>,
) -> (AncestorBindings<'a>, Vec<String>) {
    let root_req_mod = (!c.is_external).then(|| source_module_path(&c.path));
    let mut ancestors = Vec::new();
    let mut broken_warnings = BTreeSet::new();
    let mut seen = BTreeSet::new();
    seen.insert(c.qualified());
    let mut queue: std::collections::VecDeque<(&'a Class, BTreeMap<String, Type>)> =
        std::collections::VecDeque::new();
    queue.push_back((c, BTreeMap::new()));
    while let Some((curr, bindings)) = queue.pop_front() {
        for base in curr.bases.iter().chain(curr.interfaces.iter()) {
            let parsed = Type::parse(base);
            let (parent_name, prebound_args) =
                if let Some(subst) = crate::schema::lookup_binding(&bindings, &parsed.name) {
                    (subst.name.as_str(), Some(&subst.args))
                } else {
                    (parsed.name.as_str(), None)
                };
            match index.resolve_with_request_mod(parent_name, curr, false, root_req_mod.as_deref())
            {
                ResolveOutcome::Found(parent) => {
                    if seen.insert(parent.qualified()) {
                        let bound_args: Vec<Type> = if let Some(args) = prebound_args {
                            args.clone()
                        } else {
                            parsed
                                .args
                                .iter()
                                .map(|arg| {
                                    bound_type_with_broken(
                                        arg,
                                        curr,
                                        index,
                                        &bindings,
                                        &mut broken_warnings,
                                        root_req_mod.as_deref(),
                                    )
                                })
                                .collect()
                        };
                        let next_bindings: BTreeMap<String, Type> =
                            parent.generics.iter().cloned().zip(bound_args).collect();
                        ancestors.push((parent, next_bindings.clone()));
                        queue.push_back((parent, next_bindings));
                    }
                }
                ResolveOutcome::Broken { warnings, .. } => {
                    broken_warnings.extend(warnings);
                }
                ResolveOutcome::Ambiguous(candidates) => {
                    broken_warnings.insert(crate::schema::ambiguous_type_warning(
                        parent_name,
                        curr,
                        candidates,
                    ));
                }
                ResolveOutcome::Missing => {}
            }
        }
    }
    (ancestors, broken_warnings.into_iter().collect())
}

fn merge_param(param: &mut source::Field, parent_param: &source::Field) {
    for pa in &parent_param.annotations {
        if let Some(existing) = param.annotations.iter_mut().find(|a| a.name == pa.name) {
            if existing.args.is_empty() && !pa.args.is_empty() {
                existing.args = pa.args.clone();
                existing.expressions = pa.expressions.clone();
                existing.item_exprs = pa.item_exprs.clone();
                existing.nested = pa.nested.clone();
            }
        } else {
            param.annotations.push(pa.clone());
        }
    }
    if source::nonempty(&param.doc).is_none() {
        param.doc = parent_param.doc.clone();
    }
}

fn effective_controller<'a>(
    c: &'a Class,
    index: &ClassIndex<'a>,
) -> (Class, Vec<String>, Vec<&'a Class>, Vec<EffectiveMethod<'a>>) {
    let (effective_class, base_paths, base_contexts, methods, _, _) =
        effective_controller_with_broken(c, index);
    (effective_class, base_paths, base_contexts, methods)
}

#[allow(clippy::type_complexity)]
fn effective_controller_with_broken<'a>(
    c: &'a Class,
    index: &ClassIndex<'a>,
) -> (
    Class,
    Vec<String>,
    Vec<&'a Class>,
    Vec<EffectiveMethod<'a>>,
    Vec<String>,
    Vec<String>,
) {
    let (ancestors, broken_warnings) = collect_ancestors_with_broken(c, index);
    let ancestor_paths: Vec<String> = ancestors
        .iter()
        .filter(|(parent, _)| !parent.is_external && !parent.path.is_empty())
        .map(|(parent, _)| parent.path.clone())
        .collect();
    let mut effective_class = c.clone();
    let has_own_tag = has(&c.annotations, "Tag") || has(&c.annotations, "Api");
    for (parent, _) in &ancestors {
        for ann in &parent.annotations {
            if matches!(
                ann.name.as_str(),
                "Produces" | "Consumes" | "ApiResponses" | "ApiResponse"
            ) || (!has_own_tag && matches!(ann.name.as_str(), "Tag" | "Api"))
            {
                effective_class.annotations.push(ann.clone());
            }
        }
    }
    let (base_paths, base_contexts) =
        if mappings(&c.annotations).is_some() || annotation(&c.annotations, "Path").is_some() {
            (path_of(&c.annotations), vec![c])
        } else if let Some((parent, _)) = ancestors.iter().find(|(p, _)| {
            mappings(&p.annotations).is_some() || annotation(&p.annotations, "Path").is_some()
        }) {
            (path_of(&parent.annotations), vec![*parent, c])
        } else {
            (vec![String::new()], vec![c])
        };

    let mut methods = Vec::new();
    let mut signatures = BTreeSet::new();
    let own_type_params = index.collect_type_params(c);
    let empty_bindings = BTreeMap::new();
    for m in &c.methods {
        let method_type_params: BTreeSet<String> = m.generics.iter().cloned().collect();
        if ancestors.is_empty() {
            let return_type = substitute_with_type_vars(
                &Type::parse(&m.ty),
                c,
                index,
                &empty_bindings,
                &own_type_params,
                &method_type_params,
            );
            let param_types = m
                .params
                .iter()
                .map(|p| {
                    substitute_with_type_vars(
                        &Type::parse(&p.ty),
                        c,
                        index,
                        &empty_bindings,
                        &own_type_params,
                        &method_type_params,
                    )
                })
                .collect();
            methods.push(EffectiveMethod {
                method: m.clone(),
                is_inherited: false,
                owner: c,
                mapping_owner: c,
                return_type,
                param_types,
            });
            continue;
        }
        let has_own_mapping =
            mappings(&m.annotations).is_some() || annotation(&m.annotations, "Path").is_some();
        let mut merged = m.clone();
        let mut owner = c;
        let key = method_key(m, c, index, &BTreeMap::new());
        if let Some((parent, pm)) = ancestors.iter().find_map(|(parent, bindings)| {
            parent
                .methods
                .iter()
                .find(|pm| pm.name == m.name && method_key(pm, parent, index, bindings) == key)
                .map(|pm| (*parent, pm))
        }) {
            owner = parent;
            merged.annotations.extend(pm.annotations.iter().cloned());
            if source::nonempty(&merged.doc).is_none() {
                merged.doc = pm.doc.clone();
            }
            for (p, pp) in merged.params.iter_mut().zip(&pm.params) {
                merge_param(p, pp);
            }
        }
        signatures.insert(key);
        let return_type = substitute_with_type_vars(
            &Type::parse(&merged.ty),
            c,
            index,
            &empty_bindings,
            &own_type_params,
            &method_type_params,
        );
        let param_types = merged
            .params
            .iter()
            .map(|p| {
                substitute_with_type_vars(
                    &Type::parse(&p.ty),
                    c,
                    index,
                    &empty_bindings,
                    &own_type_params,
                    &method_type_params,
                )
            })
            .collect();
        methods.push(EffectiveMethod {
            method: merged,
            is_inherited: false,
            owner,
            mapping_owner: if has_own_mapping { c } else { owner },
            return_type,
            param_types,
        });
    }
    for (parent, bindings) in &ancestors {
        let parent_class_params = index.collect_type_params(parent);
        for pm in &parent.methods {
            if (mappings(&pm.annotations).is_none()
                && annotation(&pm.annotations, "Path").is_none())
                || !signatures.insert(method_key(pm, parent, index, bindings))
            {
                continue;
            }
            let parent_method_params: BTreeSet<String> = pm.generics.iter().cloned().collect();
            let return_type = substitute_with_type_vars(
                &Type::parse(&pm.ty),
                parent,
                index,
                bindings,
                &parent_class_params,
                &parent_method_params,
            );
            let param_types: Vec<Type> = pm
                .params
                .iter()
                .map(|p| {
                    substitute_with_type_vars(
                        &Type::parse(&p.ty),
                        parent,
                        index,
                        bindings,
                        &parent_class_params,
                        &parent_method_params,
                    )
                })
                .collect();
            let mut inherited = pm.clone();
            inherited.ty = return_type.signature();
            for (p, p_ty) in inherited.params.iter_mut().zip(&param_types) {
                p.ty = p_ty.signature();
            }
            methods.push(EffectiveMethod {
                method: inherited,
                is_inherited: true,
                owner: parent,
                mapping_owner: parent,
                return_type,
                param_types,
            });
        }
    }
    (
        effective_class,
        base_paths,
        base_contexts,
        methods,
        ancestor_paths,
        broken_warnings,
    )
}

fn collect_direct_refs<'v>(root: &'v Value, out: &mut Vec<&'v str>) {
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        match v {
            Value::Object(map) => {
                if let Some(name) = map
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|r| r.strip_prefix("#/components/schemas/"))
                {
                    out.push(name);
                }
                stack.extend(map.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => (),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_endpoint_route(
    raw_base: &str,
    raw_path: &str,
    verb: &str,
    base_contexts: &[&Class],
    method_contexts: &[&Class],
    index: &ClassIndex,
    project: &crate::project::ProjectContext,
    controller_path: &str,
) -> Result<(String, String, Option<String>), String> {
    let base = resolve_route_candidate(raw_base, base_contexts, index, controller_path)?;
    let path = resolve_route_candidate(raw_path, method_contexts, index, controller_path)?;
    let placeholders = base.contains("${") || path.contains("${");
    let (base, route) = project
        .route(&base)
        .and_then(|base| project.route(&path).map(|path| (base, path)))
        .map_err(|error| format!("未解析路由 {base}{path}（{controller_path}）：{error}"))?;
    let placeholder_notice = placeholders.then(|| {
        format!("路由占位符按项目基础配置解析（{controller_path}）；运行时 profile 和环境变量覆盖值需核对")
    });
    let path = join_path(&base, &route);
    if ![
        "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE",
    ]
    .contains(&verb)
    {
        return Err(format!("未解析 HTTP 方法 {verb}（{controller_path}）"));
    }
    if path.contains('$') || !path.starts_with('/') {
        return Err(format!("未解析路由 {path}（{controller_path}）"));
    }
    let cleaned = normalize_route(&path)
        .map_err(|error| format!("无法规范化路由 {path}（{controller_path}）：{error}"))?;
    Ok((path, cleaned, placeholder_notice))
}

/// 仅提取接口路由与源码位置，供宿主 EndpointsProvider 使用，不构建 OpenAPI 与模型。
pub fn list_endpoints(
    classes: &[Class],
    project: &crate::project::ProjectContext,
) -> Vec<EndpointLocation> {
    let index = ClassIndex::new(classes);
    let mut out = Vec::new();
    let mut routes = RouteIndex::new();
    for c in classes {
        if c.is_external
            || !["RestController", "Controller", "FeignClient", "Path"]
                .iter()
                .any(|a| has(&c.annotations, a))
        {
            continue;
        }
        let (effective_class, base_paths, base_contexts, effective_methods) =
            effective_controller(c, &index);
        let is_feign = has(&effective_class.annotations, "FeignClient");
        let module = source_module_path(&c.path);
        for em in &effective_methods {
            let m = &em.method;
            if has(&m.annotations, "Hidden")
                || annotation(&m.annotations, "Operation")
                    .and_then(|a| a.value("hidden"))
                    .as_deref()
                    == Some("true")
            {
                continue;
            }
            let Some((verbs, mut method_paths)) = mappings(&m.annotations) else {
                continue;
            };
            if let Some(p) = annotation(&m.annotations, "Path") {
                method_paths = route_values(p);
            }
            let method_contexts: Vec<&Class> = if std::ptr::eq(em.mapping_owner, c) {
                if std::ptr::eq(em.owner, c) {
                    vec![c]
                } else {
                    vec![c, em.owner]
                }
            } else {
                vec![em.mapping_owner, c]
            };
            let declaration = if em.is_inherited { em.owner } else { c };
            for raw_base in &base_paths {
                for raw_path in &method_paths {
                    for verb in &verbs {
                        let Ok((_, cleaned, _)) = resolve_endpoint_route(
                            raw_base,
                            raw_path,
                            verb,
                            &base_contexts,
                            &method_contexts,
                            &index,
                            project,
                            &c.path,
                        ) else {
                            continue;
                        };
                        let modules = routes
                            .entry((cleaned.clone(), verb.to_lowercase()))
                            .or_default();
                        let entry = modules.entry(module.clone()).or_insert_with(|| RouteEntry {
                            index: out.len(),
                            conds: Vec::new(),
                            origin_is_feign: is_feign,
                            has_controller: false,
                            contrib_ops: Vec::new(),
                        });
                        entry.conds.push(CondOrigin {
                            cond: route_conditions(&m.annotations, &effective_class),
                            is_feign,
                        });
                        if entry.has_controller || (entry.conds.len() > 1 && is_feign) {
                            continue;
                        }
                        entry.has_controller = !is_feign;
                        let location = EndpointLocation {
                            method: verb.clone(),
                            path: cleaned,
                            handler: format!("{}.{}", c.name, m.name),
                            file: c.path.clone(),
                            declaration_file: em.is_inherited.then(|| declaration.path.clone()),
                            line: m.line,
                        };
                        if entry.index == out.len() {
                            out.push(location);
                        } else {
                            out[entry.index] = location;
                        }
                    }
                }
            }
        }
    }
    let mirrors = routes
        .values()
        .filter(|m| m.len() > 1)
        .flat_map(mirror_pairs)
        .map(|(client, _)| client)
        .collect();
    remove_mirrors(&mut out, &mirrors);
    out
}

fn merge_operation(target: &mut Value, incoming: &Value) {
    if target["description"]
        .as_str()
        .unwrap_or("")
        .trim()
        .is_empty()
        && let Some(desc) = incoming["description"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
    {
        target["description"] = json!(desc);
    }
    if target.get("deprecated") == Some(&json!(true))
        && incoming.get("deprecated") != Some(&json!(true))
        && let Some(obj) = target.as_object_mut()
    {
        obj.remove("deprecated");
    }
    if let Some(incoming_params) = incoming.get("parameters").and_then(Value::as_array)
        && let Some(target_params) = target
            .as_object_mut()
            .and_then(|o| o.get_mut("parameters"))
            .and_then(Value::as_array_mut)
    {
        let mut seen: HashSet<(String, String)> = target_params
            .iter()
            .map(|p| {
                (
                    p["name"].as_str().unwrap_or("").to_string(),
                    p["in"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        for p in incoming_params {
            let name = p["name"].as_str().unwrap_or("").to_string();
            let loc = p["in"].as_str().unwrap_or("").to_string();
            if seen.insert((name, loc.clone())) {
                let mut cloned = p.clone();
                if loc != "path" {
                    cloned["required"] = json!(false);
                }
                target_params.push(cloned);
            }
        }
    }
    let incoming_has_content = incoming
        .pointer("/requestBody/content")
        .and_then(Value::as_object)
        .is_some_and(|c| !c.is_empty());
    if incoming_has_content {
        let incoming_body = &incoming["requestBody"];
        let target_has_content = target
            .pointer("/requestBody/content")
            .and_then(Value::as_object)
            .is_some();
        if target_has_content {
            if let (Some(tc), Some(ic)) = (
                target
                    .pointer_mut("/requestBody/content")
                    .and_then(Value::as_object_mut),
                incoming_body.get("content").and_then(Value::as_object),
            ) {
                for (media, val) in ic {
                    tc.entry(media.clone()).or_insert_with(|| val.clone());
                }
            }
            if incoming_body.get("required") == Some(&json!(false)) {
                target["requestBody"]["required"] = json!(false);
            }
        } else {
            let mut body = incoming_body.clone();
            body["required"] = json!(false);
            target["requestBody"] = body;
        }
    } else if target.get("requestBody").is_some_and(Value::is_object) {
        target["requestBody"]["required"] = json!(false);
    }
    if let (Some(t_resps), Some(i_resps)) = (
        target.get_mut("responses").and_then(Value::as_object_mut),
        incoming.get("responses").and_then(Value::as_object),
    ) {
        for (code, resp) in i_resps {
            if let Some(t_resp) = t_resps.get_mut(code) {
                if let Some(ic) = resp.get("content").and_then(Value::as_object) {
                    if let Some(tc) = t_resp.get_mut("content").and_then(Value::as_object_mut) {
                        for (media, val) in ic {
                            tc.entry(media.clone()).or_insert_with(|| val.clone());
                        }
                    } else if let Some(t_obj) = t_resp.as_object_mut() {
                        t_obj.insert("content".into(), json!(ic));
                    }
                }
            } else {
                t_resps.insert(code.clone(), resp.clone());
            }
        }
    }
}

pub fn generate(classes: &[Class], scope: &Scope, title: &str) -> Export {
    generate_with_project(
        classes,
        scope,
        title,
        &crate::project::ProjectContext::default(),
    )
}
pub fn generate_with_project(
    classes: &[Class],
    scope: &Scope,
    title: &str,
    project: &crate::project::ProjectContext,
) -> Export {
    generate_with_diagnostics(classes, scope, title, project, &[], &[])
}

pub fn generate_with_diagnostics(
    classes: &[Class],
    scope: &Scope,
    title: &str,
    project: &crate::project::ProjectContext,
    broken_sources: &[source::BrokenSource],
    rule_warnings: &[crate::rules::RuleWarning],
) -> Export {
    let meta_classes = collect_meta_annotations(classes);
    let expanded_classes: Vec<Class> = if meta_classes.is_empty() {
        Vec::new()
    } else {
        classes
            .iter()
            .map(|c| expand_class_meta_annotations(c, &meta_classes))
            .collect()
    };
    let effective_classes: &[Class] = if expanded_classes.is_empty() {
        classes
    } else {
        &expanded_classes
    };
    let mut schemas =
        Schemas::with_diagnostics(effective_classes, project, broken_sources, rule_warnings);
    let mut endpoints: Vec<Endpoint> = Vec::new();
    let mut endpoint_meta: Vec<(BTreeSet<String>, BTreeSet<String>, BTreeSet<String>)> = Vec::new();
    let mut operation_ids = BTreeSet::new();
    // 路由去重按本地模块分开。同一模块内的冲突和 Feign 镜像仍走原规则；
    // 不同模块的控制器都保留，合并文档只放先扫到的一条。
    let mut route_entries = RouteIndex::new();
    let mut unscoped_warnings: BTreeSet<String> = BTreeSet::new();
    for c in effective_classes {
        // 仅声明方法映射不会注册 Spring 控制器；注释掉的类和外部 JAR 类不能制造重复路由。
        if c.is_external
            || !scope.accepts_class(c)
            || !["RestController", "Controller", "FeignClient", "Path"]
                .iter()
                .any(|a| has(&c.annotations, a))
        {
            continue;
        }
        let (
            effective_class,
            base_paths,
            base_contexts,
            effective_methods,
            ancestor_paths,
            controller_broken_warnings,
        ) = effective_controller_with_broken(c, &schemas.index);
        let controller_rule_warnings: Vec<String> = rule_warnings
            .iter()
            .filter(|rw| {
                !rw.dir.is_empty()
                    && (crate::schema::path_in_dir(&c.path, &rw.dir)
                        || (!rw.message.contains("class.prefix.path")
                            && ancestor_paths
                                .iter()
                                .any(|path| crate::schema::path_in_dir(path, &rw.dir))))
            })
            .map(|rw| rw.message.clone())
            .collect();
        let mut produced_for_controller = false;
        for em in &effective_methods {
            let m = &em.method;
            if (em.is_inherited && scope.method_line.is_some())
                || !scope.accepts(c, m)
                || has(&m.annotations, "Hidden")
                || annotation(&m.annotations, "Operation")
                    .and_then(|a| a.value("hidden"))
                    .as_deref()
                    == Some("true")
            {
                continue;
            }
            let Some((verbs, mut method_paths)) = mappings(&m.annotations) else {
                continue;
            };
            if let Some(p) = annotation(&m.annotations, "Path") {
                method_paths = route_values(p);
            }
            let method_contexts: Vec<&Class> = if std::ptr::eq(em.mapping_owner, c) {
                if std::ptr::eq(em.owner, c) {
                    vec![c]
                } else {
                    vec![c, em.owner]
                }
            } else {
                vec![em.mapping_owner, c]
            };
            for raw_base in &base_paths {
                for raw_path in &method_paths {
                    for verb in &verbs {
                        let (path, cleaned, placeholder_notice) = match resolve_endpoint_route(
                            raw_base,
                            raw_path,
                            verb,
                            &base_contexts,
                            &method_contexts,
                            &schemas.index,
                            project,
                            &c.path,
                        ) {
                            Ok(v) => v,
                            Err(msg) => {
                                unscoped_warnings.insert(msg);
                                continue;
                            }
                        };
                        if let Some(msg) = &placeholder_notice {
                            schemas.notices.insert(msg.clone());
                        }
                        let declaration = if em.is_inherited { em.owner } else { c };
                        let mut op = operation(
                            &effective_class,
                            declaration,
                            em,
                            &mut schemas,
                            &cleaned,
                            verb,
                        );
                        schemas
                            .op_warnings
                            .extend(controller_broken_warnings.iter().cloned());
                        schemas
                            .op_warnings
                            .extend(controller_rule_warnings.iter().cloned());
                        produced_for_controller = true;
                        let cond = route_conditions(&m.annotations, &effective_class);
                        let verb_lower = verb.to_lowercase();
                        let current_is_feign = has(&effective_class.annotations, "FeignClient");
                        let module_path = source_module_path(&c.path);
                        let modules = route_entries
                            .entry((cleaned.clone(), verb_lower))
                            .or_default();
                        if let Some(RouteEntry {
                            index: idx,
                            conds: existing_conds,
                            origin_is_feign: existing_is_feign,
                            has_controller: existing_has_controller,
                            contrib_ops: existing_contrib_ops,
                        }) = modules.get_mut(&module_path)
                        {
                            if existing_conds
                                .iter()
                                .all(|prev| cond.is_distinct_from(&prev.cond))
                            {
                                // 已有控制器贡献时，后续 Feign 变体只是镜像，忽略它而不
                                // 并入控制器操作（与重复分支的忽略语义一致）。
                                if current_is_feign && *existing_has_controller {
                                    let msg = format!(
                                        "重复路由 {verb} {cleaned}：Feign 声明与控制器实现重复，已保留控制器声明（{}），忽略 Feign 声明（{}）",
                                        endpoints[*idx].file, c.path
                                    );
                                    schemas.notices.insert(msg.clone());
                                    endpoint_meta[*idx].1.insert(msg);
                                    continue;
                                }
                                let reasons: Vec<&'static str> =
                                    ["consumes", "produces", "params", "headers"]
                                        .into_iter()
                                        .filter(|dim| {
                                            existing_conds.iter().any(|prev| {
                                                cond.distinguishing_reasons(&prev.cond)
                                                    .contains(dim)
                                            })
                                        })
                                        .collect();
                                let transition = *existing_is_feign
                                    && !*existing_has_controller
                                    && !current_is_feign;
                                if transition {
                                    // 镜像条目首次并入控制器贡献：整条换成控制器操作
                                    // （保留 operationId），镜像侧独有字段/参数不保留，
                                    // 使结果不依赖扫描顺序（控制器先到时镜像不并入）。
                                    if let Some(old_id) =
                                        endpoints[*idx].operation.get("operationId").cloned()
                                    {
                                        op["operationId"] = old_id;
                                    }
                                    let controller_name = op["x-apifox-folder"]
                                        .as_str()
                                        .unwrap_or(&c.name)
                                        .to_string();
                                    endpoints[*idx].operation = op.clone();
                                    let mut ep_notices = schemas.op_notices.clone();
                                    if let Some(m) = &placeholder_notice {
                                        ep_notices.insert(m.clone());
                                    }
                                    endpoint_meta[*idx] = (
                                        schemas.op_warnings.clone(),
                                        ep_notices,
                                        schemas.op_touched.clone(),
                                    );
                                    *existing_contrib_ops = vec![(false, op)];
                                    update_endpoint_source(
                                        &mut endpoints[*idx],
                                        c,
                                        m,
                                        declaration,
                                        em.is_inherited,
                                        controller_name,
                                    );
                                    *existing_has_controller = true;
                                } else {
                                    merge_operation(&mut endpoints[*idx].operation, &op);
                                    endpoint_meta[*idx]
                                        .0
                                        .extend(schemas.op_warnings.iter().cloned());
                                    endpoint_meta[*idx]
                                        .1
                                        .extend(schemas.op_notices.iter().cloned());
                                    if let Some(msg) = placeholder_notice {
                                        endpoint_meta[*idx].1.insert(msg);
                                    }
                                    endpoint_meta[*idx]
                                        .2
                                        .extend(schemas.op_touched.iter().cloned());
                                    if !current_is_feign {
                                        *existing_has_controller = true;
                                    }
                                    existing_contrib_ops.push((current_is_feign, op.clone()));
                                }
                                let msg = format!(
                                    "同路由条件重载 {verb} {cleaned} 已按 {} 合并到同一 OpenAPI 操作（{}）",
                                    reasons.join("/"),
                                    c.path
                                );
                                schemas.notices.insert(msg.clone());
                                endpoint_meta[*idx].1.insert(msg);
                                existing_conds.push(CondOrigin {
                                    cond,
                                    is_feign: current_is_feign,
                                });
                                continue;
                            }
                            // Feign 接口常是下游控制器实现的镜像声明：同路由同方法又找到
                            // 控制器实现时，保留控制器声明并只记结构提示，不能升级为
                            // 阻断同步的重复路由错误。是否镜像重复取决于与当前声明
                            // 条件重叠的那条既有声明来源：重叠的是 Feign 时按镜像处理，
                            // 重叠的是控制器时是真冲突，必须保留错误级警告。扫描顺序
                            // 不定时，先到的是镜像且尚未并入任何控制器变体时，直接用
                            // 当前控制器声明整条替换（含来源信息）；已有控制器变体
                            // 并入时则以当前声明为底合并既有操作，只填缺失部分，避免
                            // 丢掉先并入的变体，并同步把来源切换到当前控制器声明。
                            let overlapping_is_feign = existing_conds
                                .iter()
                                .find(|prev| !cond.is_distinct_from(&prev.cond))
                                .map(|prev| prev.is_feign);
                            if overlapping_is_feign == Some(true)
                                && !*existing_has_controller
                                && !current_is_feign
                            {
                                if let Some(old_id) =
                                    endpoints[*idx].operation.get("operationId").cloned()
                                {
                                    op["operationId"] = old_id;
                                }
                                let controller_name = op["x-apifox-folder"]
                                    .as_str()
                                    .unwrap_or(&c.name)
                                    .to_string();
                                let msg = format!(
                                    "重复路由 {verb} {cleaned}：Feign 声明与控制器实现重复，已用控制器声明替换（{}）",
                                    c.path
                                );
                                schemas.notices.insert(msg.clone());
                                let mut ep_notices = schemas.op_notices.clone();
                                if let Some(m) = &placeholder_notice {
                                    ep_notices.insert(m.clone());
                                }
                                ep_notices.insert(msg);
                                endpoint_meta[*idx] = (
                                    schemas.op_warnings.clone(),
                                    ep_notices,
                                    schemas.op_touched.clone(),
                                );
                                let ep = &mut endpoints[*idx];
                                let ep_operation = op;
                                update_endpoint_source(
                                    ep,
                                    c,
                                    m,
                                    declaration,
                                    em.is_inherited,
                                    controller_name,
                                );
                                ep.operation = ep_operation;
                                ep.warnings = Vec::new();
                                ep.notices = Vec::new();
                                *existing_contrib_ops = vec![(false, ep.operation.clone())];
                                if let Some(prev) = existing_conds
                                    .iter_mut()
                                    .find(|prev| !cond.is_distinct_from(&prev.cond))
                                {
                                    prev.is_feign = false;
                                    prev.cond = cond.clone();
                                }
                                *existing_is_feign = false;
                                *existing_has_controller = true;
                                continue;
                            }
                            if overlapping_is_feign == Some(true)
                                && *existing_has_controller
                                && !current_is_feign
                            {
                                if let Some(old_id) =
                                    endpoints[*idx].operation.get("operationId").cloned()
                                {
                                    op["operationId"] = old_id;
                                }
                                let controller_name = op["x-apifox-folder"]
                                    .as_str()
                                    .unwrap_or(&c.name)
                                    .to_string();
                                let current_op = op.clone();
                                let mut merged = op;
                                // 只合并此前控制器声明的贡献，镜像侧独有参数/字段不带入，
                                // 使合同不依赖扫描顺序（控制器先到时镜像不并入）。
                                for (_, prev_op) in existing_contrib_ops
                                    .iter()
                                    .filter(|(is_feign, _)| !*is_feign)
                                {
                                    let prev_op = prev_op.clone();
                                    merge_operation(&mut merged, &prev_op);
                                }
                                let msg = format!(
                                    "重复路由 {verb} {cleaned}：Feign 声明与控制器实现重复，已用控制器声明替换同条件变体（{}）",
                                    c.path
                                );
                                schemas.notices.insert(msg.clone());
                                endpoint_meta[*idx]
                                    .0
                                    .extend(schemas.op_warnings.iter().cloned());
                                endpoint_meta[*idx]
                                    .1
                                    .extend(schemas.op_notices.iter().cloned());
                                if let Some(m) = &placeholder_notice {
                                    endpoint_meta[*idx].1.insert(m.clone());
                                }
                                endpoint_meta[*idx]
                                    .2
                                    .extend(schemas.op_touched.iter().cloned());
                                endpoint_meta[*idx].1.insert(msg);
                                endpoints[*idx].operation = merged;
                                update_endpoint_source(
                                    &mut endpoints[*idx],
                                    c,
                                    m,
                                    declaration,
                                    em.is_inherited,
                                    controller_name,
                                );
                                if let Some(prev) = existing_conds
                                    .iter_mut()
                                    .find(|prev| !cond.is_distinct_from(&prev.cond))
                                {
                                    prev.is_feign = false;
                                    prev.cond = cond.clone();
                                }
                                existing_contrib_ops.retain(|(is_feign, _)| !*is_feign);
                                existing_contrib_ops.push((false, current_op));
                                *existing_is_feign = false;
                                continue;
                            }
                            if *existing_has_controller && current_is_feign {
                                let msg = format!(
                                    "重复路由 {verb} {cleaned}：Feign 声明与控制器实现重复，已保留控制器声明（{}），忽略 Feign 声明（{}）",
                                    endpoints[*idx].file, c.path
                                );
                                schemas.notices.insert(msg.clone());
                                endpoint_meta[*idx].1.insert(msg);
                                continue;
                            }
                            let msg = format!(
                                "重复路由 {verb} {cleaned}（原始路由 {path}），保留首个声明（{}）",
                                c.path
                            );
                            schemas.warnings.insert(msg.clone());
                            endpoint_meta[*idx].0.insert(msg);
                            continue;
                        }
                        let base_id = crate::schema::component_key(&format!(
                            "{}_{}_{}_{}",
                            c.qualified(),
                            m.name,
                            verb,
                            path
                        ));
                        let mut id = base_id.clone();
                        let mut suffix = 2usize;
                        while !operation_ids.insert(id.clone()) {
                            id = format!("{base_id}_{suffix}");
                            suffix += 1;
                        }
                        op["operationId"] = json!(id);
                        let mut ep_notices = schemas.op_notices.clone();
                        if let Some(msg) = placeholder_notice {
                            ep_notices.insert(msg);
                        }
                        modules.insert(
                            module_path.clone(),
                            RouteEntry {
                                index: endpoints.len(),
                                conds: vec![CondOrigin {
                                    cond,
                                    is_feign: current_is_feign,
                                }],
                                origin_is_feign: current_is_feign,
                                has_controller: !current_is_feign,
                                contrib_ops: vec![(current_is_feign, op.clone())],
                            },
                        );
                        endpoints.push(Endpoint {
                            method: verb.clone(),
                            path: cleaned,
                            handler: format!("{}.{}", c.name, m.name),
                            file: c.path.clone(),
                            declaration_file: em.is_inherited.then(|| declaration.path.clone()),
                            line: m.line,
                            end_line: m.end_line,
                            module: module_path
                                .rsplit('/')
                                .next()
                                .filter(|name| !name.is_empty())
                                .unwrap_or("项目")
                                .to_string(),
                            module_path,
                            package: c.package.clone(),
                            controller: c.name.clone(),
                            controller_name: op["x-apifox-folder"]
                                .as_str()
                                .unwrap_or(&c.name)
                                .to_string(),
                            operation: op,
                            warnings: Vec::new(),
                            notices: Vec::new(),
                            fingerprint: String::new(),
                        });
                        endpoint_meta.push((
                            schemas.op_warnings.clone(),
                            ep_notices,
                            schemas.op_touched.clone(),
                        ));
                    }
                }
            }
        }
        if !produced_for_controller && !controller_broken_warnings.is_empty() {
            unscoped_warnings.extend(controller_broken_warnings);
        }
    }
    // 只在同路径同方法的模块间匹配镜像。等所有条件变体就绪后再判断，避免依赖扫描顺序。
    let mut mirrors = HashSet::new();
    for ((path, method), modules) in route_entries {
        if modules.len() < 2 {
            continue;
        }
        let verb = method.to_ascii_uppercase();
        for (client, controller) in mirror_pairs(&modules) {
            mirrors.insert(client);
            let msg = format!(
                "重复路由 {verb} {path}：Feign 声明与控制器实现重复，已保留控制器声明（{}），忽略 Feign 声明（{}）",
                endpoints[controller].file, endpoints[client].file
            );
            schemas.notices.insert(msg.clone());
            endpoint_meta[controller].1.insert(msg);
        }
        let mut kept = modules
            .values()
            .map(|entry| entry.index)
            .filter(|idx| !mirrors.contains(idx))
            .collect::<Vec<_>>();
        kept.sort_unstable();
        if let Some((&first, rest)) = kept.split_first() {
            for &idx in rest {
                let ep = &endpoints[idx];
                let module = if ep.module_path.is_empty() {
                    "根项目"
                } else {
                    &ep.module_path
                };
                let msg = format!(
                    "不同模块存在相同路由 {verb} {path}：合并文档保留先扫到的声明（{}），{} 仍保留在模块 {module}。同步到同一 Apifox 模块时，路径前缀拼接后仍相同会阻止上传",
                    endpoints[first].file, ep.file
                );
                schemas.notices.insert(msg.clone());
                endpoint_meta[idx].1.insert(msg);
            }
        }
    }
    remove_mirrors(&mut endpoints, &mirrors);
    remove_mirrors(&mut endpoint_meta, &mirrors);
    let names = schemas.export_names();
    for endpoint in &mut endpoints {
        crate::schema::rename_refs(&mut endpoint.operation, &names);
    }
    let paths = merged_paths(&endpoints);
    let mut components: BTreeMap<_, _> = schemas
        .components
        .into_iter()
        .map(|(key, mut value)| {
            crate::schema::rename_refs(&mut value, &names);
            let name = names[&key].clone();
            if value
                .get("title")
                .and_then(Value::as_str)
                .and_then(source::nonempty)
                .is_none()
            {
                value["title"] = json!(name);
            }
            (name, value)
        })
        .collect();
    let mut mapped_warnings: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (key, msgs) in schemas.component_warnings {
        let final_name = names.get(&key).cloned().unwrap_or(key);
        mapped_warnings.entry(final_name).or_default().extend(msgs);
    }
    let mut mapped_notices: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (key, msgs) in schemas.component_notices {
        let final_name = names.get(&key).cloned().unwrap_or(key);
        mapped_notices.entry(final_name).or_default().extend(msgs);
    }
    let mut warnings: BTreeSet<String> = unscoped_warnings;
    let mut notices: BTreeSet<String> = BTreeSet::new();
    let has_component_diagnostics = !mapped_warnings.is_empty() || !mapped_notices.is_empty();
    let schema_refs: HashMap<&str, Vec<&str>> = if has_component_diagnostics || !mirrors.is_empty()
    {
        components
            .iter()
            .map(|(name, schema)| {
                let mut refs = Vec::new();
                collect_direct_refs(schema, &mut refs);
                (name.as_str(), refs)
            })
            .collect()
    } else {
        HashMap::new()
    };
    for (ep, (mut ep_w, mut ep_n, touched)) in endpoints.iter_mut().zip(endpoint_meta) {
        for p in ep.operation["parameters"].as_array().into_iter().flatten() {
            if p["in"] == "path"
                && !ep
                    .path
                    .contains(&format!("{{{}}}", p["name"].as_str().unwrap_or("")))
            {
                let msg = format!("路径参数 {} 与路由 {} 不匹配", p["name"], ep.path);
                ep_w.insert(msg);
            }
        }
        if has_component_diagnostics {
            let seed: Vec<String> = touched
                .into_iter()
                .map(|k| names.get(&k).cloned().unwrap_or(k))
                .collect();
            let mut visited: HashSet<&str> = HashSet::new();
            let mut queue: Vec<&str> = Vec::new();
            for s in &seed {
                if visited.insert(s.as_str()) {
                    queue.push(s.as_str());
                }
            }
            let mut op_refs = Vec::new();
            collect_direct_refs(&ep.operation, &mut op_refs);
            for r in op_refs {
                if visited.insert(r) {
                    queue.push(r);
                }
            }
            while let Some(curr) = queue.pop() {
                if let Some(nexts) = schema_refs.get(curr) {
                    for &next in nexts {
                        if visited.insert(next) {
                            queue.push(next);
                        }
                    }
                }
            }
            for sname in visited {
                if let Some(msgs) = mapped_warnings.get(sname) {
                    ep_w.extend(msgs.iter().cloned());
                }
                if let Some(msgs) = mapped_notices.get(sname) {
                    ep_n.extend(msgs.iter().cloned());
                }
            }
        }
        warnings.extend(ep_w.iter().cloned());
        notices.extend(ep_n.iter().cloned());
        ep.warnings = ep_w.into_iter().collect();
        ep.notices = ep_n.into_iter().collect();
    }
    for ep in &mut endpoints {
        ep.fingerprint = compute_endpoint_fingerprint(ep, &components, &schema_refs);
    }
    if !mirrors.is_empty() {
        let referenced: HashSet<String> = {
            let mut visited: HashSet<&str> = HashSet::new();
            let mut queue: Vec<&str> = Vec::new();
            for ep in &endpoints {
                let mut refs = Vec::new();
                collect_direct_refs(&ep.operation, &mut refs);
                for r in refs {
                    if visited.insert(r) {
                        queue.push(r);
                    }
                }
            }
            while let Some(curr) = queue.pop() {
                if let Some(nexts) = schema_refs.get(curr) {
                    for &next in nexts {
                        if visited.insert(next) {
                            queue.push(next);
                        }
                    }
                }
            }
            visited.into_iter().map(str::to_owned).collect()
        };
        components.retain(|name, _| referenced.contains(name));
    }
    Export {
        detected_url: project.debug_url(),
        document: json!({"openapi":"3.0.3","info":{"title":title,"version":"1.0.0"},"paths":paths,"components":{"schemas":components}}),
        endpoints,
        warnings: warnings.into_iter().collect(),
        notices: notices.into_iter().collect(),
        rule_prefixes: BTreeMap::new(),
    }
}

struct MetaAnnotations {
    by_qualified: HashMap<String, Vec<source::Annotation>>,
    by_simple: HashMap<String, Vec<source::Annotation>>,
    ambiguous_simple: HashSet<String>,
}

impl MetaAnnotations {
    fn is_empty(&self) -> bool {
        self.by_qualified.is_empty()
    }
    fn lookup(&self, ann: &source::Annotation) -> Option<&[source::Annotation]> {
        if ann.full_name.contains('.')
            && let Some(list) = self.by_qualified.get(&ann.full_name)
        {
            return Some(list);
        }
        if !self.ambiguous_simple.contains(&ann.name) {
            return self.by_simple.get(&ann.name).map(Vec::as_slice);
        }
        None
    }
}

fn collect_meta_annotations(classes: &[Class]) -> MetaAnnotations {
    let mut by_qualified = HashMap::new();
    let mut by_simple = HashMap::new();
    let mut ambiguous_simple = HashSet::new();
    for c in classes {
        if !c.is_annotation || c.is_external || c.annotations.is_empty() {
            continue;
        }
        let useful: Vec<source::Annotation> = c
            .annotations
            .iter()
            .filter(|a| {
                !matches!(
                    a.name.as_str(),
                    "Target" | "Retention" | "Documented" | "Inherited" | "Repeatable"
                )
            })
            .cloned()
            .collect();
        if useful.is_empty() {
            continue;
        }
        let simple = c.name.rsplit('.').next().unwrap_or(&c.name).to_string();
        by_qualified.insert(c.qualified(), useful.clone());
        match by_simple.entry(simple) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                ambiguous_simple.insert(entry.key().clone());
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(useful);
            }
        }
    }
    MetaAnnotations {
        by_qualified,
        by_simple,
        ambiguous_simple,
    }
}

fn expand_meta_list(
    anns: &[source::Annotation],
    meta: &MetaAnnotations,
) -> Vec<source::Annotation> {
    let mut out = anns.to_vec();
    let present: HashSet<String> = anns.iter().map(|a| a.name.clone()).collect();
    let mut added: Vec<source::Annotation> = Vec::new();
    for ann in anns {
        let Some(expanded) = meta.lookup(ann) else {
            continue;
        };
        let forwarded_values = ann.values("value");
        let forwarded_paths = ann.values("path");
        for target in expanded {
            if present.contains(&target.name) || added.iter().any(|a| a.name == target.name) {
                continue;
            }
            let mut cloned = target.clone();
            if matches!(
                cloned.name.as_str(),
                "RequestMapping"
                    | "GetMapping"
                    | "PostMapping"
                    | "PutMapping"
                    | "DeleteMapping"
                    | "PatchMapping"
                    | "Path"
            ) {
                let has_explicit =
                    !cloned.values("value").is_empty() || !cloned.values("path").is_empty();
                if !has_explicit {
                    if !forwarded_values.is_empty() {
                        cloned.args.insert("value".into(), forwarded_values.clone());
                    } else if !forwarded_paths.is_empty() {
                        cloned.args.insert("path".into(), forwarded_paths.clone());
                    }
                }
            }
            added.push(cloned);
        }
    }
    out.extend(added);
    out
}

fn expand_class_meta_annotations(class: &Class, meta: &MetaAnnotations) -> Class {
    let mut c = class.clone();
    if c.is_annotation || c.is_external {
        return c;
    }
    c.annotations = expand_meta_list(&class.annotations, meta);
    for m in &mut c.methods {
        m.annotations = expand_meta_list(&m.annotations, meta);
    }
    c
}

fn fnv1a_bytes(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= b as u64;
        *hash = hash.wrapping_mul(0x100000001b3);
    }
}

fn compute_endpoint_fingerprint(
    ep: &Endpoint,
    components: &BTreeMap<String, Value>,
    schema_refs: &HashMap<&str, Vec<&str>>,
) -> String {
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut queue: Vec<&str> = Vec::new();
    let mut op_refs = Vec::new();
    collect_direct_refs(&ep.operation, &mut op_refs);
    for r in op_refs {
        if visited.insert(r) {
            queue.push(r);
        }
    }
    while let Some(curr) = queue.pop() {
        if let Some(nexts) = schema_refs.get(curr) {
            for &next in nexts {
                if visited.insert(next) {
                    queue.push(next);
                }
            }
        }
    }
    let mut h = 0xcbf29ce484222325u64;
    fnv1a_bytes(&mut h, ep.method.as_bytes());
    fnv1a_bytes(&mut h, b"\n");
    fnv1a_bytes(&mut h, ep.path.as_bytes());
    fnv1a_bytes(&mut h, b"\n");
    if let Ok(op_json) = serde_json::to_string(&ep.operation) {
        fnv1a_bytes(&mut h, op_json.as_bytes());
    }
    for sname in visited {
        if let Some(schema) = components.get(sname) {
            fnv1a_bytes(&mut h, b"\n");
            fnv1a_bytes(&mut h, sname.as_bytes());
            fnv1a_bytes(&mut h, b":");
            if let Ok(s_json) = serde_json::to_string(schema) {
                fnv1a_bytes(&mut h, s_json.as_bytes());
            }
        }
    }
    format!("{h:016x}")
}

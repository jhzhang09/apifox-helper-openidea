//! 将 OpenAPI 的 JSON 数据模型输出为 JSON、YAML、.http、Markdown 或 TypeScript，不改变字段类型及引用。
use openidea_plugin::Error;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub enum Format {
    Json,
    Yaml,
    Http,
    Markdown,
    TypeScript,
}
impl Format {
    pub fn parse(name: &str) -> Result<Self, Error> {
        match name {
            "json" => Ok(Self::Json),
            "yaml" => Ok(Self::Yaml),
            "http" => Ok(Self::Http),
            "markdown" | "md" => Ok(Self::Markdown),
            "typescript" | "ts" => Ok(Self::TypeScript),
            _ => Err("不支持的导出格式".into()),
        }
    }
    pub fn path(&self) -> &'static str {
        match self {
            Self::Json => "apifox-openapi.json",
            Self::Yaml => "apifox-openapi.yaml",
            Self::Http => "apifox-requests.http",
            Self::Markdown => "apifox-endpoints.md",
            Self::TypeScript => "apifox-types.d.ts",
        }
    }
    pub fn render(&self, document: &Value) -> Result<String, Error> {
        self.render_with_base_url(document, "http://localhost:8080")
    }
    pub fn render_with_base_url(&self, document: &Value, base_url: &str) -> Result<String, Error> {
        match self {
            Self::Json => {
                serde_json::to_string_pretty(document).map_err(|e| Error::Invalid(e.to_string()))
            }
            Self::Yaml => {
                let mut out = String::new();
                yaml(document, 0, &mut out);
                Ok(out)
            }
            Self::Http => Ok(render_http(document, base_url)),
            Self::Markdown => Ok(render_markdown(document)),
            Self::TypeScript => Ok(render_typescript(document)),
        }
    }
}

fn scalar(value: &Value) -> bool {
    match value {
        Value::Object(v) => v.is_empty(),
        Value::Array(v) => v.is_empty(),
        _ => true,
    }
}
fn atom(value: &Value) -> String {
    // YAML 会规范化这些 Unicode 换行符，必须转义才能保留原始字符串。
    value
        .to_string()
        .replace('\u{85}', "\\u0085")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
fn yaml(value: &Value, indent: usize, out: &mut String) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, value) in map {
                out.push_str(&" ".repeat(indent));
                // 所有键和值中的字符串都加 JSON 双引号，避免日期、数字、冒号等歧义。
                out.push_str(&atom(&Value::String(key.clone())));
                out.push(':');
                child(value, indent, out);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for value in items {
                out.push_str(&" ".repeat(indent));
                out.push('-');
                child(value, indent, out);
            }
        }
        _ => {
            out.push_str(&" ".repeat(indent));
            out.push_str(&atom(value));
            out.push('\n');
        }
    }
}
fn child(value: &Value, indent: usize, out: &mut String) {
    if scalar(value) {
        out.push(' ');
        out.push_str(&atom(value));
        out.push('\n');
    } else {
        out.push('\n');
        yaml(value, indent + 2, out);
    }
}

fn example_value(document: &Value, schema: &Value, seen: &mut BTreeSet<String>) -> Value {
    if let Some(ex) = schema.get("example") {
        return ex.clone();
    }
    if let Some(def) = schema.get("default") {
        return def.clone();
    }
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        let name = r.rsplit('/').next().unwrap_or(r).to_string();
        if !seen.insert(name.clone()) {
            return json!({});
        }
        let val = document
            .pointer("/components/schemas")
            .and_then(|m| m.get(&name))
            .map(|s| example_value(document, s, seen))
            .unwrap_or_else(|| json!({}));
        seen.remove(&name);
        return val;
    }
    if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        let mut merged = serde_json::Map::new();
        for item in all_of {
            if let Value::Object(map) = example_value(document, item, seen) {
                for (k, v) in map {
                    merged.insert(k, v);
                }
            } else if all_of.len() == 1 {
                return example_value(document, item, seen);
            }
        }
        return Value::Object(merged);
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array)
        && let Some(first) = values.first()
    {
        return first.clone();
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => match schema.get("format").and_then(Value::as_str) {
            Some("date") => json!("2026-11-17"),
            Some("date-time") => json!("2026-11-17T12:30:00Z"),
            Some("uuid") => json!("00000000-0000-0000-0000-000000000000"),
            _ => json!("string"),
        },
        Some("integer") => json!(0),
        Some("number") => json!(0.0),
        Some("boolean") => json!(false),
        Some("array") => {
            let item = schema
                .get("items")
                .map(|s| example_value(document, s, seen))
                .unwrap_or_else(|| json!({}));
            json!([item])
        }
        Some("object") | None => {
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                let mut obj = serde_json::Map::new();
                for (k, v) in props {
                    obj.insert(k.clone(), example_value(document, v, seen));
                }
                Value::Object(obj)
            } else {
                json!({})
            }
        }
        _ => Value::Null,
    }
}

pub fn render_http(document: &Value, base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let base = if base.is_empty() {
        "http://localhost:8080"
    } else {
        base
    };
    let mut out = format!("@baseUrl = {base}\n");
    let Some(paths) = document.get("paths").and_then(Value::as_object) else {
        return out;
    };
    for (path, methods) in paths {
        let Some(methods) = methods.as_object() else {
            continue;
        };
        for (method, op) in methods {
            let verb = method.to_uppercase();
            if !matches!(
                verb.as_str(),
                "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
            ) {
                continue;
            }
            let summary = op
                .get("summary")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(path.as_str());
            let mut query_parts = Vec::new();
            let mut header_lines = Vec::new();
            if let Some(params) = op.get("parameters").and_then(Value::as_array) {
                for p in params {
                    let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    match p.get("in").and_then(Value::as_str) {
                        Some("query") => query_parts.push(format!("{name}=")),
                        Some("header") => header_lines.push(format!("{name}: ")),
                        _ => (),
                    }
                }
            }
            let url_suffix = if query_parts.is_empty() {
                path.clone()
            } else {
                format!("{path}?{}", query_parts.join("&"))
            };
            out.push_str(&format!(
                "\n### {summary}\n{verb} {{{{baseUrl}}}}{url_suffix}\n"
            ));
            if let Some(content) = op
                .pointer("/requestBody/content")
                .and_then(Value::as_object)
                && let Some((media, media_obj)) = content.iter().next()
            {
                out.push_str(&format!("Content-Type: {media}\n"));
                for h in &header_lines {
                    out.push_str(&format!("{h}\n"));
                }
                if let Some(schema) = media_obj.get("schema") {
                    let mut seen = BTreeSet::new();
                    let sample = example_value(document, schema, &mut seen);
                    if let Ok(pretty) = serde_json::to_string_pretty(&sample) {
                        out.push('\n');
                        out.push_str(&pretty);
                        out.push('\n');
                    }
                }
            } else {
                for h in &header_lines {
                    out.push_str(&format!("{h}\n"));
                }
            }
        }
    }
    out
}

fn schema_type_text(schema: &Value) -> String {
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        return r.rsplit('/').next().unwrap_or(r).to_string();
    }
    if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        let parts: Vec<String> = all_of.iter().map(schema_type_text).collect();
        return parts.join(" & ");
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("array") => format!(
            "{}[]",
            schema
                .get("items")
                .map(schema_type_text)
                .unwrap_or_else(|| "any".into())
        ),
        Some("object") => {
            if let Some(add) = schema.get("additionalProperties").filter(|v| v.is_object()) {
                format!("Record<string, {}>", schema_type_text(add))
            } else {
                "object".into()
            }
        }
        Some(t) => t.into(),
        None => "any".into(),
    }
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

pub fn render_markdown(document: &Value) -> String {
    let title = document
        .pointer("/info/title")
        .and_then(Value::as_str)
        .unwrap_or("API 文档");
    let mut out = format!("# {title}\n");
    if let Some(paths) = document.get("paths").and_then(Value::as_object) {
        let mut overview = Vec::new();
        let mut details = String::new();
        for (path, methods) in paths {
            let Some(methods) = methods.as_object() else {
                continue;
            };
            for (method, op) in methods {
                let verb = method.to_uppercase();
                let summary = op.get("summary").and_then(Value::as_str).unwrap_or("");
                let dep = op.get("deprecated") == Some(&Value::Bool(true));
                overview.push(format!(
                    "| `{verb}` | `{path}` | {}{} |",
                    md_cell(summary),
                    if dep { "（已废弃）" } else { "" }
                ));
                details.push_str(&format!(
                    "\n## {verb} `{path}`{}\n",
                    if dep { " ~~已废弃~~" } else { "" }
                ));
                if !summary.is_empty() {
                    details.push_str(&format!("\n{summary}\n"));
                }
                if let Some(desc) = op
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    details.push_str(&format!("\n{desc}\n"));
                }
                if let Some(params) = op.get("parameters").and_then(Value::as_array)
                    && !params.is_empty()
                {
                    details.push_str(
                        "\n### 请求参数\n\n| 名称 | 位置 | 类型 | 必填 | 说明 |\n| --- | --- | --- | --- | --- |\n",
                    );
                    for p in params {
                        let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                        let loc = p.get("in").and_then(Value::as_str).unwrap_or("");
                        let req = if p.get("required") == Some(&Value::Bool(true)) {
                            "是"
                        } else {
                            "否"
                        };
                        let ty = p.get("schema").map(schema_type_text).unwrap_or_default();
                        let pdesc = p.get("description").and_then(Value::as_str).unwrap_or("");
                        details.push_str(&format!(
                            "| `{name}` | `{loc}` | `{ty}` | {req} | {} |\n",
                            md_cell(pdesc)
                        ));
                    }
                }
                if let Some(content) = op
                    .pointer("/requestBody/content")
                    .and_then(Value::as_object)
                    && let Some((media, media_obj)) = content.iter().next()
                    && let Some(schema) = media_obj.get("schema")
                {
                    details.push_str(&format!(
                        "\n### 请求体（`{media}`）\n\n类型：`{}`\n",
                        schema_type_text(schema)
                    ));
                }
                if let Some(responses) = op.get("responses").and_then(Value::as_object)
                    && !responses.is_empty()
                {
                    details.push_str("\n### 响应\n\n");
                    for (code, resp) in responses {
                        let rdesc = resp
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let ty = resp
                            .get("content")
                            .and_then(Value::as_object)
                            .and_then(|c| c.values().next())
                            .and_then(|m| m.get("schema"))
                            .map(schema_type_text);
                        match ty {
                            Some(t) => details.push_str(&format!("- `{code}` {rdesc}：`{t}`\n")),
                            None => details.push_str(&format!("- `{code}` {rdesc}\n")),
                        }
                    }
                }
            }
        }
        if !overview.is_empty() {
            out.push_str("\n| 方法 | 路径 | 说明 |\n| --- | --- | --- |\n");
            for line in overview {
                out.push_str(&line);
                out.push('\n');
            }
        }
        out.push_str(&details);
    }
    if let Some(schemas) = document
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        && !schemas.is_empty()
    {
        out.push_str("\n# 数据模型\n");
        for (name, schema) in schemas {
            out.push_str(&format!("\n## `{name}`\n"));
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                let req_list: BTreeSet<&str> = schema
                    .get("required")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                out.push_str("\n| 字段 | 类型 | 必填 | 说明 |\n| --- | --- | --- | --- |\n");
                for (fname, fschema) in props {
                    let req = if req_list.contains(fname.as_str()) {
                        "是"
                    } else {
                        "否"
                    };
                    let fdesc = fschema
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    out.push_str(&format!(
                        "| `{fname}` | `{}` | {req} | {} |\n",
                        schema_type_text(fschema),
                        md_cell(fdesc)
                    ));
                }
            }
        }
    }
    out
}

fn ts_ident(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '$' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s.as_bytes()[0].is_ascii_digit() {
        s.insert(0, '_');
    }
    s
}

fn ts_type(schema: &Value) -> String {
    let nullable = schema.get("nullable") == Some(&Value::Bool(true));
    let mut base = if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        ts_ident(r.rsplit('/').next().unwrap_or(r))
    } else if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        let parts: Vec<String> = all_of.iter().map(ts_type).collect();
        if parts.is_empty() {
            "unknown".into()
        } else {
            parts.join(" & ")
        }
    } else if let Some(values) = schema.get("enum").and_then(Value::as_array)
        && !values.is_empty()
    {
        values
            .iter()
            .map(|v| match v {
                Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" | ")
    } else {
        match schema.get("type").and_then(Value::as_str) {
            Some("string") => "string".into(),
            Some("integer" | "number") => "number".into(),
            Some("boolean") => "boolean".into(),
            Some("array") => {
                let inner = schema
                    .get("items")
                    .map(ts_type)
                    .unwrap_or_else(|| "unknown".into());
                if inner.contains('|') || inner.contains('&') {
                    format!("Array<{inner}>")
                } else {
                    format!("{inner}[]")
                }
            }
            Some("object") | None => {
                if let Some(add) = schema.get("additionalProperties").filter(|v| v.is_object()) {
                    format!("Record<string, {}>", ts_type(add))
                } else {
                    "Record<string, unknown>".into()
                }
            }
            _ => "unknown".into(),
        }
    };
    if nullable && !base.ends_with("| null") {
        base.push_str(" | null");
    }
    base
}

fn ts_prop_key(name: &str) -> String {
    let valid = !name.is_empty()
        && !name.as_bytes()[0].is_ascii_digit()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if valid {
        name.to_string()
    } else {
        serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""))
    }
}

pub fn render_typescript(document: &Value) -> String {
    let Some(schemas) = document
        .pointer("/components/schemas")
        .and_then(Value::as_object)
    else {
        return String::new();
    };
    let mut out = String::new();
    for (raw_name, schema) in schemas {
        let name = ts_ident(raw_name);
        if let Some(desc) = schema
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            out.push_str(&format!("/** {} */\n", desc.replace("*/", "* /")));
        }
        if schema.get("deprecated") == Some(&Value::Bool(true)) {
            out.push_str("/** @deprecated */\n");
        }
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            let req: BTreeSet<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            out.push_str(&format!("export interface {name} {{\n"));
            for (fname, fschema) in props {
                let mut comments = Vec::new();
                if let Some(d) = fschema
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    comments.push(d.replace("*/", "* /"));
                }
                if fschema.get("deprecated") == Some(&Value::Bool(true)) {
                    comments.push("@deprecated".into());
                }
                if !comments.is_empty() {
                    out.push_str(&format!("  /** {} */\n", comments.join(" ")));
                }
                let opt = if req.contains(fname.as_str()) {
                    ""
                } else {
                    "?"
                };
                out.push_str(&format!(
                    "  {}{opt}: {};\n",
                    ts_prop_key(fname),
                    ts_type(fschema)
                ));
            }
            out.push_str("}\n\n");
        } else {
            out.push_str(&format!("export type {name} = {};\n\n", ts_type(schema)));
        }
    }
    out
}

//! 本地源码解析：按词法边界处理注解、泛型和声明，不执行项目代码。
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Clone, Debug)]
pub struct Token {
    pub text: String,
    pub line: u32,
}
#[derive(Clone, Debug, Default)]
pub struct Annotation {
    pub name: String,
    pub full_name: String,
    pub args: BTreeMap<String, Vec<String>>,
    pub nested: BTreeMap<String, Vec<Annotation>>,
    pub expressions: BTreeSet<String>,
    pub item_exprs: BTreeMap<String, Vec<bool>>,
}
impl Annotation {
    pub fn values(&self, key: &str) -> Vec<String> {
        self.args.get(key).cloned().unwrap_or_default()
    }
    pub fn value(&self, key: &str) -> Option<String> {
        self.values(key).into_iter().next()
    }
    pub fn is_expr_item(&self, key: &str, index: usize) -> bool {
        self.item_exprs
            .get(key)
            .and_then(|flags| flags.get(index))
            .copied()
            .unwrap_or_else(|| self.expressions.contains(key))
    }
    /// 说明文字只接受非空字面值，尚未求值的常量不能替换有效文档。
    pub fn text(&self, key: &str) -> Option<String> {
        if self.expressions.contains(key) {
            return None;
        }
        self.value(key).and_then(|v| nonempty(&v))
    }
    pub fn children(&self, key: &str) -> &[Annotation] {
        self.nested.get(key).map(Vec::as_slice).unwrap_or_default()
    }
}
pub fn nonempty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}
/// 按调用方给定的优先级取说明，空白值继续回退。
pub fn annotation_text(annotations: &[Annotation], choices: &[(&str, &str)]) -> Option<String> {
    choices.iter().find_map(|(name, key)| {
        annotations
            .iter()
            .filter(|a| a.name == *name)
            .find_map(|a| a.text(key))
    })
}
#[derive(Clone, Debug, Default)]
pub struct Field {
    pub name: String,
    pub ty: String,
    pub annotations: Vec<Annotation>,
    pub doc: String,
    pub is_final: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnumReturnExpr {
    Field(String),
    Method(String),
    Name,
    NameLower,
    NameUpper,
    Ordinal,
}
#[derive(Clone, Debug, Default)]
pub struct Method {
    pub returned_field: Option<String>,
    pub returned_enum_expr: Option<EnumReturnExpr>,
    pub name: String,
    pub ty: String,
    pub annotations: Vec<Annotation>,
    pub generics: Vec<String>,
    pub params: Vec<Field>,
    pub doc: String,
    pub start_line: u32,
    pub line: u32,
    pub end_line: u32,
}
#[derive(Clone, Debug, Default)]
pub struct EnumVariant {
    pub name: String,
    pub doc: String,
    pub annotations: Vec<Annotation>,
    pub args: Vec<String>,
    pub arg_literals: Vec<bool>,
    pub arg_strings: Vec<bool>,
    pub method_returns: BTreeMap<String, (String, bool)>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnumConstructor {
    pub arity: usize,
    pub bindings: BTreeMap<String, usize>,
    pub const_bindings: BTreeMap<String, (String, bool)>,
}
#[derive(Clone, Debug, Default)]
pub struct Class {
    pub name: String,
    pub package: String,
    pub imports: Vec<String>,
    pub static_imports: Vec<String>,
    pub path: String,
    pub annotations: Vec<Annotation>,
    pub doc: String,
    pub generics: Vec<String>,
    pub bases: Vec<String>,
    pub interfaces: Vec<String>,
    pub constants: BTreeMap<String, String>,
    pub fields: Vec<Field>,
    pub methods: Vec<Method>,
    pub variants: Vec<String>,
    pub enum_items: Vec<EnumVariant>,
    pub enum_constructors: Vec<EnumConstructor>,
    pub is_interface: bool,
    pub is_annotation: bool,
    pub is_external: bool,
}
#[derive(Clone, Debug, Default)]
pub struct BrokenSource {
    pub path: String,
    pub warning: String,
    pub package: String,
    pub simple_names: BTreeSet<String>,
    pub qualified_names: BTreeSet<String>,
    pub hint_qualified_names: BTreeSet<String>,
    pub recovery_qualified_names: BTreeSet<String>,
}
impl Class {
    pub fn qualified(&self) -> String {
        if self.package.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.package, self.name)
        }
    }
}

pub fn annotation<'a>(a: &'a [Annotation], name: &str) -> Option<&'a Annotation> {
    a.iter().find(|a| a.name == name)
}
pub fn has(a: &[Annotation], name: &str) -> bool {
    annotation(a, name).is_some()
}

/// 扫描只收录业务源码；不按包名中的 test 字样排除正常生产接口。
pub fn ignored_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let parts: Vec<_> = path.split('/').collect();
    parts
        .iter()
        .any(|p| matches!(*p, "target" | "build" | ".git" | "node_modules" | ".gradle"))
        || parts.windows(2).any(|p| {
            p[0] == "src"
                && matches!(
                    p[1],
                    "test"
                        | "testFixtures"
                        | "integrationTest"
                        | "integration-test"
                        | "androidTest"
                        | "testIntegration"
                )
        })
        || matches!(parts.first(), Some(&"test" | &"tests"))
}
pub fn production_source(path: &str) -> bool {
    (path.ends_with(".java") || path.ends_with(".kt")) && !ignored_path(path)
}

pub fn lex(source: &str) -> Vec<Token> {
    lex_with_mode(source, false)
}

pub(crate) fn lex_with_mode(source: &str, kotlin: bool) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 0u32);
    while i < bytes.len() {
        let start = i;
        let at = line;
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            if b == b'\n' {
                line += 1;
            }
            i += 1;
            continue;
        }
        if b >= 0x80
            && let Some(ch) = source[i..].chars().next()
            && ch.is_whitespace()
        {
            i += ch.len_utf8();
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let doc = bytes.get(i + 2) == Some(&b'/');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            if doc {
                out.push(Token {
                    text: format!("/** {} */", &source[start + 3..i]),
                    line: at,
                });
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let doc = bytes.get(i + 2) == Some(&b'*') && bytes.get(i + 3) != Some(&b'/');
            i += 2;
            if kotlin {
                let mut depth = 1usize;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                }
            } else {
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            if doc {
                out.push(Token {
                    text: source[start..i].to_owned(),
                    line: at,
                });
            }
            continue;
        }
        if b == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
            i += 3;
            while i < bytes.len() {
                let cur = bytes[i];
                if cur == b'\n' {
                    line += 1;
                    i += 1;
                } else if !kotlin && cur == b'\\' {
                    i += 1;
                    if let Some(ch) = source[i..].chars().next() {
                        if ch == '\n' {
                            line += 1;
                        } else if ch == '\r' && bytes.get(i + 1) == Some(&b'\n') {
                            line += 1;
                            i += 1;
                        }
                        i += ch.len_utf8();
                    }
                } else if cur == b'"'
                    && bytes.get(i + 1) == Some(&b'"')
                    && bytes.get(i + 2) == Some(&b'"')
                {
                    if kotlin {
                        while bytes.get(i + 3) == Some(&b'"') {
                            i += 1;
                        }
                    }
                    i += 3;
                    break;
                } else if cur < 0x80 {
                    i += 1;
                } else {
                    i += source[i..].chars().next().unwrap().len_utf8();
                }
            }
        } else if matches!(b, b'"' | b'\'' | b'`') {
            let q = b;
            i += 1;
            while i < bytes.len() {
                let cur = bytes[i];
                if cur == b'\n' {
                    line += 1;
                    i += 1;
                } else if cur == b'\\' {
                    i += 1;
                    if let Some(ch) = source[i..].chars().next() {
                        if ch == '\n' {
                            line += 1;
                        }
                        i += ch.len_utf8();
                    }
                } else if cur == q {
                    i += 1;
                    break;
                } else if cur < 0x80 {
                    i += 1;
                } else {
                    i += source[i..].chars().next().unwrap().len_utf8();
                }
            }
        } else if b.is_ascii_alphanumeric()
            || b == b'_'
            || b == b'$'
            || (b >= 0x80 && source[i..].chars().next().unwrap().is_alphanumeric())
        {
            if b < 0x80 {
                i += 1;
            } else {
                i += source[i..].chars().next().unwrap().len_utf8();
            }
            while i < bytes.len() {
                let cur = bytes[i];
                if cur.is_ascii_alphanumeric() || cur == b'_' || cur == b'$' {
                    i += 1;
                } else if cur >= 0x80 {
                    let ch = source[i..].chars().next().unwrap();
                    if ch.is_alphanumeric() {
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        } else if b < 0x80 {
            i += 1;
        } else {
            i += source[i..].chars().next().unwrap().len_utf8();
        }
        out.push(Token {
            text: source[start..i].to_owned(),
            line: at,
        });
    }
    out
}
fn t(ts: &[Token], i: usize) -> &str {
    ts.get(i).map(|t| t.text.as_str()).unwrap_or("")
}
pub fn paired(ts: &[Token], start: usize) -> usize {
    let close = match t(ts, start) {
        "(" => ")",
        "{" => "}",
        "[" => "]",
        "<" => ">",
        _ => return start,
    };
    let mut depth = 0;
    for i in start..ts.len() {
        if t(ts, i) == t(ts, start) {
            depth += 1;
        }
        if t(ts, i) == close {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    ts.len()
}
fn looks_like_generic_args(ts: &[Token], open: usize, close: usize) -> bool {
    if close <= open + 1 || close >= ts.len() {
        return false;
    }
    let mut i = open + 1;
    while i < close {
        let tok = t(ts, i);
        if matches!(
            tok,
            "=" | ";" | "==" | "!=" | "<=" | ">=" | "&&" | "||" | "+" | "-" | "/" | "%" | "{" | "}"
        ) {
            return false;
        }
        if matches!(tok, "(" | "[") {
            let end = paired(ts, i);
            if end >= close {
                return false;
            }
            i = end + 1;
            continue;
        }
        i += 1;
    }
    true
}
pub fn split<'a>(ts: &'a [Token], delimiter: &str) -> Vec<&'a [Token]> {
    if ts.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < ts.len() {
        let tok = t(ts, i);
        if matches!(tok, "(" | "{" | "[") {
            i = paired(ts, i) + 1;
            continue;
        }
        if tok == "<" {
            let end = paired(ts, i);
            if end < ts.len() && looks_like_generic_args(ts, i, end) {
                i = end + 1;
                continue;
            }
            i += 1;
            continue;
        }
        if tok == delimiter {
            out.push(&ts[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    out.push(&ts[start..]);
    out
}
fn joined(ts: &[Token]) -> String {
    ts.iter().map(|x| x.text.as_str()).collect()
}
fn joined_type(ts: &[Token]) -> String {
    let clean = without_type_annotations(ts);
    let mut out = String::new();
    for (idx, tok) in clean.iter().enumerate() {
        let cur = tok.text.as_str();
        if idx > 0 {
            let prev = clean[idx - 1].text.as_str();
            let need_space = (matches!(prev, "out" | "in" | "extends" | "super")
                && cur
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_'))
                || (prev == "?" && matches!(cur, "extends" | "super"));
            if need_space {
                out.push(' ');
            }
        }
        out.push_str(cur);
    }
    out
}
fn without_type_annotations(ts: &[Token]) -> Vec<Token> {
    let mut clean = Vec::new();
    let mut i = 0;
    while i < ts.len() {
        if t(ts, i) == "@" {
            let (_, end) = parse_annotation(ts, i);
            i = end;
        } else {
            clean.push(ts[i].clone());
            i += 1;
        }
    }
    clean
}
fn unquote(s: &str) -> String {
    if let Some(inner) = s
        .strip_prefix("\"\"\"")
        .and_then(|s| s.strip_suffix("\"\"\""))
    {
        let trimmed_start = inner.trim_start_matches([' ', '\t']);
        let body = trimmed_start
            .strip_prefix("\r\n")
            .or_else(|| trimmed_start.strip_prefix('\n'))
            .unwrap_or(inner);
        let lines: Vec<&str> = body.lines().collect();
        let last_is_indent = body.ends_with('\n')
            || lines
                .last()
                .is_some_and(|l| l.chars().all(|c| c == ' ' || c == '\t'));
        let indent = lines
            .iter()
            .enumerate()
            .filter(|(idx, l)| {
                !l.trim().is_empty() || (last_is_indent && *idx + 1 == lines.len() && !l.is_empty())
            })
            .map(|(_, l)| l.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count())
            .min()
            .unwrap_or(0);
        let mut out: Vec<String> = lines
            .iter()
            .map(|l| {
                if l.trim().is_empty() {
                    String::new()
                } else {
                    l.get(indent..).unwrap_or(l).to_string()
                }
            })
            .collect();
        if last_is_indent && out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        return out.join("\n");
    }
    serde_json::from_str::<String>(s)
        .unwrap_or_else(|_| s.trim_matches(['"', '\'', '`']).to_string())
}
fn parse_annotation_elem(elem: &[Token]) -> (Option<String>, bool) {
    let mut inner = elem;
    if t(inner, 0) == "(" && paired(inner, 0) + 1 == inner.len() {
        inner = &inner[1..inner.len() - 1];
    }
    if inner.is_empty() {
        return (None, false);
    }
    let parts = split(inner, "+");
    let all_strings = parts.iter().all(|p| {
        p.len() == 1
            && (p[0].text.starts_with('"') || (parts.len() > 1 && p[0].text.starts_with('\'')))
    });
    if all_strings {
        let combined: String = parts.iter().map(|p| unquote(&p[0].text)).collect();
        return (Some(combined), false);
    }
    if parts.len() == 1 {
        let p = parts[0];
        if p.len() == 1 && (p[0].text.starts_with('"') || p[0].text.starts_with('\'')) {
            return (Some(unquote(&p[0].text)), false);
        }
        return (Some(joined(p)), true);
    }
    let mut expr_parts = Vec::with_capacity(parts.len());
    for p in parts {
        if p.len() == 1 && (p[0].text.starts_with('"') || p[0].text.starts_with('\'')) {
            let Ok(lit) = serde_json::to_string(&unquote(&p[0].text)) else {
                return (Some(joined(inner)), true);
            };
            expr_parts.push(lit);
        } else {
            expr_parts.push(joined(p));
        }
    }
    (Some(expr_parts.join("+")), true)
}

fn unwrap_array_values(values: &[Token]) -> &[Token] {
    if values.len() >= 2
        && matches!(t(values, 0), "{" | "[")
        && paired(values, 0) + 1 == values.len()
    {
        return &values[1..values.len() - 1];
    }
    if values.len() >= 3
        && t(values, 0) == "arrayOf"
        && t(values, 1) == "("
        && paired(values, 1) + 1 == values.len()
    {
        return &values[2..values.len() - 1];
    }
    values
}

fn parse_kotlin_nested_annotation(elem: &[Token]) -> Option<Annotation> {
    if elem.len() < 3 {
        return None;
    }
    let mut i = 0usize;
    let mut name = t(elem, i);
    if !name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
    {
        return None;
    }
    i += 1;
    while t(elem, i) == "." {
        let next = t(elem, i + 1);
        if !next
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        {
            return None;
        }
        name = next;
        i += 2;
    }
    if !name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        return None;
    }
    if t(elem, i) != "(" || paired(elem, i) + 1 != elem.len() {
        return None;
    }
    let mut synthetic = Vec::with_capacity(elem.len() + 1);
    synthetic.push(Token {
        text: "@".into(),
        line: elem[0].line,
    });
    synthetic.extend_from_slice(elem);
    let (child, child_end) = parse_annotation(&synthetic, 0);
    (child_end == synthetic.len()).then_some(child)
}

fn parse_annotation(ts: &[Token], start: usize) -> (Annotation, usize) {
    let mut i = start + 1;
    let mut name = t(ts, i).to_string();
    i += 1;
    // Kotlin 的 @field:Schema、@get:JsonProperty 使用同一个字段契约。
    if t(ts, i) == ":" {
        i += 1;
        name = t(ts, i).to_string();
        i += 1;
    }
    let mut full_name = name.clone();
    while t(ts, i) == "." {
        name = t(ts, i + 1).to_string();
        full_name.push('.');
        full_name.push_str(&name);
        i += 2;
    }
    let mut a = Annotation {
        name,
        full_name,
        args: BTreeMap::new(),
        nested: BTreeMap::new(),
        expressions: BTreeSet::new(),
        item_exprs: BTreeMap::new(),
    };
    if t(ts, i) == "(" {
        let end = paired(ts, i);
        for part in split(&ts[i + 1..end], ",") {
            if part.is_empty() {
                continue;
            }
            let mut eq = None;
            let mut p = 0;
            while p < part.len() {
                if t(part, p) == "=" {
                    eq = Some(p);
                    break;
                }
                if matches!(t(part, p), "(" | "{" | "[") {
                    p = paired(part, p) + 1;
                } else {
                    p += 1;
                }
            }
            let (key, values) = eq
                .map(|p| (joined(&part[..p]), &part[p + 1..]))
                .unwrap_or(("value".into(), part));
            let mut vals = Vec::new();
            let mut item_expr = Vec::new();
            let mut nested = Vec::new();
            let mut has_expr = false;
            for elem in split(unwrap_array_values(values), ",") {
                if elem.is_empty() {
                    continue;
                }
                if t(elem, 0) == "@" {
                    let mut n = 0;
                    while n < elem.len() {
                        if t(elem, n) == "@" {
                            let (child, child_end) = parse_annotation(elem, n);
                            nested.push(child);
                            n = child_end;
                        } else {
                            n += 1;
                        }
                    }
                    continue;
                }
                if let Some(child) = parse_kotlin_nested_annotation(elem) {
                    nested.push(child);
                    continue;
                }
                if let (Some(v), is_expr) = parse_annotation_elem(elem) {
                    vals.push(v);
                    item_expr.push(is_expr);
                    has_expr |= is_expr;
                }
            }
            if has_expr {
                a.expressions.insert(key.clone());
            }
            if !item_expr.is_empty() {
                a.item_exprs
                    .entry(key.clone())
                    .or_default()
                    .extend(item_expr);
            }
            if !nested.is_empty() {
                a.nested.entry(key.clone()).or_default().extend(nested);
            }
            a.args.entry(key).or_default().extend(vals);
        }
        i = end + 1;
    }
    (a, i)
}
fn doc(s: &str) -> String {
    let s = s.strip_prefix("/**").unwrap_or(s);
    let inner = s.strip_suffix("*/").unwrap_or(s);
    inner
        .lines()
        .map(|s| s.trim().trim_start_matches('*').trim())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}
fn parse_generic_param_name(tokens: &[Token], kotlin: bool) -> Option<String> {
    let mut i = 0;
    while i < tokens.len() {
        if t(tokens, i).starts_with("/**") {
            i += 1;
        } else if t(tokens, i) == "@" {
            let (_, next) = parse_annotation(tokens, i);
            i = next.max(i + 1);
        } else if kotlin
            && matches!(t(tokens, i), "in" | "out" | "reified")
            && !matches!(t(tokens, i + 1), "" | ":" | "," | ">")
        {
            i += 1;
        } else {
            break;
        }
    }
    let name = t(tokens, i);
    (!name.is_empty()).then(|| name.to_string())
}

fn prefix(ts: &[Token], mut i: usize) -> (Vec<Annotation>, String, usize) {
    let mut anns = Vec::new();
    let mut docs = Vec::new();
    while i < ts.len() {
        if t(ts, i).starts_with("/**") {
            docs.push(doc(t(ts, i)));
            i += 1;
        } else if t(ts, i) == "@" && t(ts, i + 1) != "interface" {
            let (a, n) = parse_annotation(ts, i);
            anns.push(a);
            i = n;
        } else if t(ts, i) == "non" && t(ts, i + 1) == "-" && t(ts, i + 2) == "sealed" {
            i += 3;
        } else if (t(ts, i) == "sealed" && matches!(t(ts, i + 1), "class" | "interface"))
            || (matches!(t(ts, i), "inner" | "value") && t(ts, i + 1) == "class")
            || (t(ts, i) == "fun" && t(ts, i + 1) == "interface")
            || (t(ts, i) == "data" && matches!(t(ts, i + 1), "class" | "object"))
            || matches!(
                t(ts, i),
                "public"
                    | "private"
                    | "protected"
                    | "internal"
                    | "static"
                    | "final"
                    | "abstract"
                    | "override"
                    | "open"
                    | "suspend"
                    | "inline"
                    | "lateinit"
                    | "transient"
                    | "volatile"
                    | "synchronized"
                    | "native"
                    | "default"
                    | "external"
                    | "actual"
                    | "expect"
                    | "const"
            )
        {
            i += 1;
        } else {
            break;
        }
    }
    (anns, docs.join("\n"), i)
}
fn field(ts: &[Token], kotlin: bool) -> Option<Field> {
    let (a, d, mut i) = prefix(ts, 0);
    let is_final = if kotlin {
        t(ts, i) == "val"
    } else {
        ts[..i].iter().any(|x| x.text == "final")
    };
    if matches!(t(ts, i), "val" | "var" | "vararg") {
        i += 1;
    }
    if i >= ts.len() {
        return None;
    }
    // 类型位置的注解不能参与变量名、默认值或泛型类型的识别。
    let clean = without_type_annotations(&ts[i..]);
    let rest = split(&clean, "=").into_iter().next()?;
    let (name, ty) = if kotlin {
        let colon = rest.iter().position(|x| x.text == ":")?;
        (
            t(rest, 0).trim_matches('`').to_string(),
            joined_type(&rest[colon + 1..]),
        )
    } else {
        let pos = rest.iter().rposition(|x| {
            x.text
                .chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
        })?;
        (
            t(rest, pos).to_string(),
            format!(
                "{}{}",
                joined_type(&rest[..pos]),
                joined_type(&rest[pos + 1..])
            ),
        )
    };
    Some(Field {
        name,
        ty,
        annotations: a,
        doc: d,
        is_final,
    })
}

pub fn parse(path: &str, source: &str) -> Vec<Class> {
    parse_checked(path, source).unwrap_or_default()
}

/// 词法扫描与语法检查合并为单次遍历，未闭合的编辑缓冲区返回具体行号问题。
pub fn parse_checked(path: &str, source: &str) -> Result<Vec<Class>, Vec<String>> {
    let ts = lex_with_mode(source, path.ends_with(".kt"));
    let issues = syntax_issues(&ts);
    if !issues.is_empty() {
        return Err(issues);
    }
    let mut classes = parse_tokens(path, &ts, "", &[], &[], "");
    for class in &mut classes {
        qualify_annotations(&mut class.annotations, &class.imports);
        for item in &mut class.enum_items {
            qualify_annotations(&mut item.annotations, &class.imports);
        }
        for field in &mut class.fields {
            qualify_annotations(&mut field.annotations, &class.imports);
        }
        for method in &mut class.methods {
            qualify_annotations(&mut method.annotations, &class.imports);
            for param in &mut method.params {
                qualify_annotations(&mut param.annotations, &class.imports);
            }
        }
    }
    Ok(classes)
}

fn qualify_annotations(annotations: &mut [Annotation], imports: &[String]) {
    for a in annotations {
        if !a.full_name.contains('.') {
            if let Some(import) = imports
                .iter()
                .find(|i| i.rsplit('.').next() == Some(a.name.as_str()))
            {
                a.full_name = import.clone();
            } else if a.name == "RequestBody" {
                let candidates: Vec<_> = [
                    "org.springframework.web.bind.annotation",
                    "io.swagger.v3.oas.annotations.parameters",
                ]
                .iter()
                .filter(|p| imports.iter().any(|i| i == &format!("{p}.*")))
                .collect();
                if candidates.len() == 1 {
                    a.full_name = format!("{}.RequestBody", candidates[0]);
                }
            }
        }
        for children in a.nested.values_mut() {
            qualify_annotations(children, imports);
        }
    }
}

fn eval_enum_arg(slice: &[Token]) -> (String, bool, bool) {
    let mut inner = slice;
    if t(inner, 0) == "(" && paired(inner, 0) + 1 == inner.len() {
        inner = &inner[1..inner.len() - 1];
    }
    if inner.is_empty() {
        return (String::new(), false, false);
    }
    let parts = split(inner, "+");
    if parts.iter().all(|p| {
        p.len() == 1
            && (p[0].text.starts_with('"') || (parts.len() > 1 && p[0].text.starts_with('\'')))
    }) {
        let combined: String = parts.iter().map(|p| unquote(&p[0].text)).collect();
        return (combined, true, true);
    }
    if inner.len() == 1 && matches!(inner[0].text.as_str(), "true" | "false") {
        return (inner[0].text.clone(), true, false);
    }
    if inner.len() == 1 && inner[0].text.starts_with('\'') {
        return (unquote(&inner[0].text), true, true);
    }
    let raw = joined(inner);
    let trimmed = raw.trim_end_matches(['L', 'l', 'F', 'f', 'D', 'd']);
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if digits.chars().next().is_some_and(|c| c.is_ascii_digit())
        && (trimmed.parse::<i64>().is_ok() || trimmed.parse::<f64>().is_ok())
    {
        return (trimmed.to_string(), true, false);
    }
    (String::new(), false, false)
}

fn extract_const_expr(ts: &[Token]) -> Option<String> {
    if ts.is_empty()
        || ts
            .iter()
            .any(|tok| matches!(tok.text.as_str(), ";" | "{" | "}" | "(" | ")"))
    {
        return None;
    }
    let parts = split(ts, "+");
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        if part.is_empty() {
            return None;
        }
        if part.len() == 1 && (part[0].text.starts_with('"') || part[0].text.starts_with('\'')) {
            out.push(serde_json::to_string(&unquote(&part[0].text)).ok()?);
        } else if part.first().is_some_and(|tok| {
            tok.text != "."
                && tok
                    .text
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        }) && part.last().is_some_and(|tok| tok.text != ".")
            && part.iter().all(|tok| {
                tok.text == "."
                    || tok
                        .text
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
            })
        {
            out.push(joined(part));
        } else {
            return None;
        }
    }
    Some(out.join("+"))
}

fn parse_kotlin_val_stmt(ts: &[Token], n: usize, limit: usize) -> usize {
    let mut e = n + 1;
    let mut paren = 0usize;
    while e < limit && t(ts, e) != ";" {
        if e > n + 1
            && paren == 0
            && ts[e].line > ts[e - 1].line
            && !matches!(t(ts, e - 1), "+" | "=")
            && t(ts, e) != "+"
        {
            break;
        }
        match t(ts, e) {
            "(" | "<" | "[" => paren += 1,
            ")" | ">" | "]" if paren > 0 => paren -= 1,
            _ => (),
        }
        e += 1;
    }
    e
}

fn extract_kotlin_constant(decl: &[Token], allow_plain: bool) -> Option<(String, String)> {
    if !allow_plain || decl.len() < 4 || t(decl, 0) != "val" {
        return None;
    }
    let name = t(decl, 1).trim_matches('`').to_string();
    if t(decl, 2) == "=" {
        return extract_const_expr(&decl[3..]).map(|expr| (name, expr));
    }
    if t(decl, 2) == ":"
        && let Some(eq) = decl[3..].iter().position(|tok| tok.text == "=")
    {
        let ty = joined(&without_type_annotations(&decl[3..3 + eq]));
        if ty.rsplit('.').next() == Some("String") || ty == "CharSequence" {
            return extract_const_expr(&decl[3 + eq + 1..]).map(|expr| (name, expr));
        }
    }
    None
}

fn parse_base_clauses(
    slice: &[Token],
    is_interface: bool,
    kotlin: bool,
    bases: &mut Vec<String>,
    interfaces: &mut Vec<String>,
) {
    if kotlin {
        let Some(colon) = slice.iter().position(|x| x.text == ":") else {
            return;
        };
        let mut end = slice.len();
        let mut p = colon + 1;
        while p < slice.len() {
            if matches!(t(slice, p), "(" | "<") {
                p = paired(slice, p) + 1;
                continue;
            }
            if t(slice, p) == "where" {
                end = p;
                break;
            }
            p += 1;
        }
        for v in split(&slice[colon + 1..end], ",") {
            let cut = v.iter().position(|x| x.text == "(").unwrap_or(v.len());
            if cut > 0 {
                let name = joined(&without_type_annotations(&v[..cut]));
                if !name.is_empty() {
                    if is_interface {
                        interfaces.push(name);
                    } else {
                        bases.push(name);
                    }
                }
            }
        }
        return;
    }
    let (mut ext, mut imp, mut permits) = (None, None, None);
    let mut p = 0;
    while p < slice.len() {
        if matches!(t(slice, p), "(" | "<") {
            p = paired(slice, p) + 1;
            continue;
        }
        match t(slice, p) {
            "extends" if ext.is_none() => ext = Some(p),
            "implements" if imp.is_none() => imp = Some(p),
            "permits" if permits.is_none() => permits = Some(p),
            _ => (),
        }
        p += 1;
    }
    if let Some(start) = ext {
        let end = imp.or(permits).unwrap_or(slice.len());
        if start + 1 < end {
            for v in split(&slice[start + 1..end], ",") {
                let name = joined(&without_type_annotations(v));
                if !name.is_empty() {
                    if is_interface {
                        interfaces.push(name);
                    } else {
                        bases.push(name);
                    }
                }
            }
        }
    }
    if let Some(start) = imp {
        let end = permits.unwrap_or(slice.len());
        if start + 1 < end {
            for v in split(&slice[start + 1..end], ",") {
                let name = joined(&without_type_annotations(v));
                if !name.is_empty() {
                    interfaces.push(name);
                }
            }
        }
    }
}

fn is_simple_ident(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        && !matches!(
            s,
            "return" | "this" | "super" | "null" | "true" | "false" | "new"
        )
}

fn parse_enum_return_expr(
    body: &[&str],
    eq_expr: Option<&[&str]>,
    kotlin: bool,
) -> Option<EnumReturnExpr> {
    let mut expr = if let Some(eq) = eq_expr {
        eq.strip_suffix(&[";"]).unwrap_or(eq)
    } else if body.first() == Some(&"return") && body.last() == Some(&";") && body.len() >= 3 {
        &body[1..body.len() - 1]
    } else {
        return None;
    };
    if expr.starts_with(&["this", "."]) {
        expr = &expr[2..];
    }
    match expr {
        ["name", "(", ")"] => Some(EnumReturnExpr::Name),
        ["name"] if kotlin => Some(EnumReturnExpr::Name),
        ["name", ".", "lowercase", "(", ")"] if kotlin => Some(EnumReturnExpr::NameLower),
        ["name", ".", "uppercase", "(", ")"] if kotlin => Some(EnumReturnExpr::NameUpper),
        ["name", "(", ")", ".", "toLowerCase", "(", inner @ .., ")"]
            if inner.is_empty()
                || inner.ends_with(&["Locale", ".", "ROOT"])
                || inner.ends_with(&["Locale", ".", "ENGLISH"]) =>
        {
            Some(EnumReturnExpr::NameLower)
        }
        ["name", "(", ")", ".", "toUpperCase", "(", inner @ .., ")"]
            if inner.is_empty()
                || inner.ends_with(&["Locale", ".", "ROOT"])
                || inner.ends_with(&["Locale", ".", "ENGLISH"]) =>
        {
            Some(EnumReturnExpr::NameUpper)
        }
        ["ordinal", "(", ")"] => Some(EnumReturnExpr::Ordinal),
        ["ordinal"] if kotlin => Some(EnumReturnExpr::Ordinal),
        [m, "(", ")"] if is_simple_ident(m) => Some(EnumReturnExpr::Method((*m).to_string())),
        [f] if is_simple_ident(f) => Some(EnumReturnExpr::Field((*f).to_string())),
        _ => None,
    }
}

fn parse_enum_variant_methods(
    tokens: &[Token],
    kotlin: bool,
    out: &mut BTreeMap<String, (String, bool)>,
) {
    let mut m = 0usize;
    while m < tokens.len() {
        if t(tokens, m) == ";" {
            m += 1;
            continue;
        }
        let (_, _, n) = prefix(tokens, m);
        if n >= tokens.len() {
            break;
        }
        if t(tokens, n) == "{" {
            m = paired(tokens, n) + 1;
            continue;
        }
        let mut par = n;
        while par < tokens.len() && !matches!(t(tokens, par), "(" | ";" | "{" | "=") {
            if t(tokens, par) == "<" {
                let end = paired(tokens, par);
                if end >= tokens.len() {
                    par = tokens.len();
                    break;
                }
                par = end;
            }
            par += 1;
        }
        if t(tokens, par) == "(" {
            if par == 0 {
                m = paired(tokens, par) + 1;
                continue;
            }
            let end = paired(tokens, par);
            let name = t(tokens, par - 1).to_string();
            let mut after = end + 1;
            while after < tokens.len() && !matches!(t(tokens, after), "{" | ";" | "=") {
                if kotlin && tokens[after].line > tokens[end].line {
                    break;
                }
                after += 1;
            }
            let finish = if t(tokens, after) == "{" {
                paired(tokens, after) + 1
            } else if t(tokens, after) == "=" {
                let mut e = after + 1;
                while e < tokens.len() && tokens[e].line == tokens[after].line {
                    if t(tokens, e) == "{" {
                        e = paired(tokens, e);
                    }
                    e += 1;
                }
                e
            } else if t(tokens, after) == ";" {
                after + 1
            } else {
                after
            };
            if par + 1 == end {
                let expr_slice = if t(tokens, after) == "{" && finish >= after + 4 {
                    let inner = &tokens[after + 1..finish - 1];
                    if t(inner, 0) == "return" && inner.last().is_some_and(|tok| tok.text == ";") {
                        Some(&inner[1..inner.len() - 1])
                    } else {
                        None
                    }
                } else if t(tokens, after) == "=" && finish > after + 1 {
                    let inner = &tokens[after + 1..finish];
                    let trimmed = if inner.last().is_some_and(|tok| tok.text == ";") {
                        &inner[..inner.len() - 1]
                    } else {
                        inner
                    };
                    Some(trimmed)
                } else {
                    None
                };
                if let Some(slice) = expr_slice {
                    let (val, lit, is_str) = eval_enum_arg(slice);
                    if lit {
                        out.insert(name, (val, is_str));
                    }
                }
            }
            m = finish.max(end + 1);
        } else {
            let mut end = par;
            while end < tokens.len() && t(tokens, end) != ";" {
                if t(tokens, end) == "{" {
                    end = paired(tokens, end);
                }
                end += 1;
            }
            m = end + 1;
        }
    }
}

struct RawEnumCtor<'a> {
    arity: usize,
    param_names: Vec<Option<String>>,
    bindings: BTreeMap<String, usize>,
    const_bindings: BTreeMap<String, (String, bool)>,
    tainted: HashSet<String>,
    delegate_args: Option<Vec<&'a [Token]>>,
}

fn split_top_level_statements(tokens: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut brace = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        match tok.text.as_str() {
            "(" => paren += 1,
            ")" => paren = paren.saturating_sub(1),
            "{" => brace += 1,
            "}" => brace = brace.saturating_sub(1),
            ";" if paren == 0 && brace == 0 => {
                out.push(&tokens[start..=i]);
                start = i + 1;
            }
            _ => (),
        }
    }
    if start < tokens.len() {
        out.push(&tokens[start..]);
    }
    out
}

fn parse_raw_enum_ctor<'a>(
    params: &[&[Token]],
    body_tokens: &'a [Token],
    kotlin: bool,
) -> RawEnumCtor<'a> {
    let param_names: Vec<_> = params
        .iter()
        .map(|param| field(param, kotlin).map(|f| f.name))
        .collect();
    let has_control_flow = body_tokens.iter().any(|tok| {
        matches!(
            tok.text.as_str(),
            "if" | "else" | "switch" | "for" | "while" | "try" | "catch"
        )
    });
    let mut bindings = BTreeMap::new();
    let mut const_bindings = BTreeMap::new();
    let mut tainted = HashSet::new();
    let mut delegate_args = None;

    for (stmt_idx, stmt) in split_top_level_statements(body_tokens)
        .into_iter()
        .enumerate()
    {
        let core = if stmt.last().is_some_and(|tok| tok.text == ";") {
            &stmt[..stmt.len() - 1]
        } else {
            stmt
        };
        if core.is_empty() {
            continue;
        }
        if stmt_idx == 0
            && !has_control_flow
            && t(core, 0) == "this"
            && t(core, 1) == "("
            && paired(core, 1) + 1 == core.len()
        {
            delegate_args = Some(split(&core[2..core.len() - 1], ","));
            continue;
        }
        let eq_pos = core.iter().position(|tok| tok.text == "=");
        if let Some(eq) = eq_pos {
            let lhs = &core[..eq];
            let rhs = &core[eq + 1..];
            let target = if lhs.len() == 3 && lhs[0].text == "this" && lhs[1].text == "." {
                Some(lhs[2].text.as_str())
            } else if lhs.len() == 1
                && is_simple_ident(&lhs[0].text)
                && !param_names
                    .iter()
                    .any(|p| p.as_deref() == Some(lhs[0].text.as_str()))
            {
                Some(lhs[0].text.as_str())
            } else {
                None
            };
            if let Some(target) = target {
                if has_control_flow || tainted.contains(target) {
                    bindings.remove(target);
                    const_bindings.remove(target);
                    tainted.insert(target.to_string());
                    continue;
                }
                if rhs.len() == 1
                    && let Some(idx) = param_names
                        .iter()
                        .position(|p| p.as_deref() == Some(rhs[0].text.as_str()))
                {
                    if bindings.contains_key(target) || const_bindings.contains_key(target) {
                        bindings.remove(target);
                        const_bindings.remove(target);
                        tainted.insert(target.to_string());
                    } else {
                        bindings.insert(target.to_string(), idx);
                    }
                } else {
                    let (val, lit, is_str) = eval_enum_arg(rhs);
                    if lit {
                        if bindings.contains_key(target) || const_bindings.contains_key(target) {
                            bindings.remove(target);
                            const_bindings.remove(target);
                            tainted.insert(target.to_string());
                        } else {
                            const_bindings.insert(target.to_string(), (val, is_str));
                        }
                    } else {
                        bindings.remove(target);
                        const_bindings.remove(target);
                        tainted.insert(target.to_string());
                    }
                }
            }
        }
    }

    RawEnumCtor {
        arity: params.len(),
        param_names,
        bindings,
        const_bindings,
        tainted,
        delegate_args,
    }
}

fn resolve_enum_constructors(raw_ctors: Vec<RawEnumCtor<'_>>) -> Vec<EnumConstructor> {
    let mut resolved: Vec<EnumConstructor> = raw_ctors
        .iter()
        .map(|c| EnumConstructor {
            arity: c.arity,
            bindings: c.bindings.clone(),
            const_bindings: c.const_bindings.clone(),
        })
        .collect();

    for _ in 0..4 {
        let snapshot = resolved.clone();
        let mut changed = false;
        for (i, raw) in raw_ctors.iter().enumerate() {
            let Some(args) = &raw.delegate_args else {
                continue;
            };
            let mut targets = snapshot.iter().filter(|c| c.arity == args.len());
            let (Some(target), None) = (targets.next(), targets.next()) else {
                continue;
            };
            let mut next_bindings = raw.bindings.clone();
            let mut next_consts = raw.const_bindings.clone();
            for (field, &target_idx) in &target.bindings {
                if raw.tainted.contains(field)
                    || next_bindings.contains_key(field)
                    || next_consts.contains_key(field)
                {
                    continue;
                }
                let Some(arg_slice) = args.get(target_idx) else {
                    continue;
                };
                if arg_slice.len() == 1
                    && let Some(p_idx) = raw
                        .param_names
                        .iter()
                        .position(|p| p.as_deref() == Some(arg_slice[0].text.as_str()))
                {
                    next_bindings.insert(field.clone(), p_idx);
                } else {
                    let (val, lit, is_str) = eval_enum_arg(arg_slice);
                    if lit {
                        next_consts.insert(field.clone(), (val, is_str));
                    }
                }
            }
            for (field, val) in &target.const_bindings {
                if !raw.tainted.contains(field)
                    && !next_bindings.contains_key(field)
                    && !next_consts.contains_key(field)
                {
                    next_consts.insert(field.clone(), val.clone());
                }
            }
            if resolved[i].bindings != next_bindings || resolved[i].const_bindings != next_consts {
                resolved[i].bindings = next_bindings;
                resolved[i].const_bindings = next_consts;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    resolved
}

fn parse_tokens(
    path: &str,
    ts: &[Token],
    inherited_package: &str,
    inherited_imports: &[String],
    inherited_static_imports: &[String],
    outer: &str,
) -> Vec<Class> {
    let kotlin = path.ends_with(".kt");
    let mut package = inherited_package.to_string();
    let mut imports = inherited_imports.to_vec();
    let mut static_imports = inherited_static_imports.to_vec();
    let mut i = 0;
    while i < ts.len() {
        if matches!(t(ts, i), "package" | "import") {
            let imp = t(ts, i) == "import";
            i += 1;
            let is_static = imp && t(ts, i) == "static";
            if is_static {
                i += 1;
            }
            let start = i;
            while i < ts.len() && t(ts, i) != ";" && (i == start || ts[i].line == ts[start].line) {
                i += 1;
            }
            let s = joined(&ts[start..i]);
            if is_static {
                static_imports.push(s);
            } else if imp {
                imports.push(s);
            } else {
                package = s;
            }
        } else {
            i += 1;
        }
    }
    let mut classes = Vec::new();
    let mut file_constants = BTreeMap::new();
    i = 0;
    while i < ts.len() {
        let (a, d, n) = prefix(ts, i);
        if kotlin && outer.is_empty() && matches!(t(ts, n), "val" | "var") {
            let e = parse_kotlin_val_stmt(ts, n, ts.len());
            if let Some((k, v)) = extract_kotlin_constant(&ts[n..e], true) {
                file_constants.entry(k).or_insert(v);
            }
            i = if t(ts, e) == ";" { e + 1 } else { e.max(n + 1) };
            continue;
        }
        let mut cstart = n;
        let is_java_annotation = t(ts, cstart) == "@" && t(ts, cstart + 1) == "interface";
        let is_kotlin_annotation =
            kotlin && t(ts, cstart) == "annotation" && t(ts, cstart + 1) == "class";
        if is_java_annotation
            || (matches!(t(ts, cstart), "data" | "enum" | "annotation" | "sealed")
                && t(ts, cstart + 1) == "class")
        {
            cstart += 1;
        }
        let is_named_object =
            kotlin && t(ts, cstart) == "object" && !matches!(t(ts, cstart + 1), "" | ":" | "{");
        if !matches!(t(ts, cstart), "class" | "interface" | "record" | "enum") && !is_named_object {
            i = n.max(i + 1);
            continue;
        }
        if cstart + 1 >= ts.len() {
            return classes;
        }
        let mut c = Class {
            name: format!("{outer}{}", t(ts, cstart + 1)),
            package: package.clone(),
            imports: imports.clone(),
            static_imports: static_imports.clone(),
            path: path.into(),
            annotations: a,
            doc: d,
            is_annotation: is_java_annotation || is_kotlin_annotation,
            ..Default::default()
        };
        let is_enum = t(ts, cstart) == "enum" || t(ts, cstart.saturating_sub(1)) == "enum";
        let is_interface = t(ts, cstart) == "interface";
        let is_record = t(ts, cstart) == "record";
        c.is_interface = is_interface;
        let mut p = (cstart + 2).min(ts.len());
        if t(ts, p) == "<" {
            let e = paired(ts, p);
            if e >= ts.len() {
                return classes;
            }
            c.generics = split(&ts[p + 1..e], ",")
                .iter()
                .filter_map(|v| parse_generic_param_name(v, kotlin))
                .collect();
            p = e + 1;
        }
        if kotlin {
            let mut cp = p;
            loop {
                if t(ts, cp).starts_with("/**") {
                    cp += 1;
                } else if t(ts, cp) == "@" {
                    let (_, next) = parse_annotation(ts, cp);
                    cp = next.max(cp + 1);
                } else if matches!(t(ts, cp), "public" | "private" | "protected" | "internal") {
                    cp += 1;
                } else {
                    break;
                }
            }
            if t(ts, cp) == "constructor" {
                cp += 1;
            }
            if t(ts, cp) == "(" {
                p = cp;
            }
        }
        if t(ts, p) == "(" {
            let e = paired(ts, p);
            let params = split(&ts[p + 1..e], ",");
            let mut bindings = BTreeMap::new();
            for (idx, v) in params.iter().enumerate() {
                if let Some(f) = field(v, kotlin) {
                    if is_enum {
                        bindings.insert(f.name.clone(), idx);
                    }
                    c.fields.push(f);
                }
            }
            if is_enum {
                c.enum_constructors.push(EnumConstructor {
                    arity: params.len(),
                    bindings,
                    const_bindings: BTreeMap::new(),
                });
            }
            p = e + 1;
        }
        let base_start = p;
        while p < ts.len() && !matches!(t(ts, p), "{" | ";") {
            if kotlin
                && ts[p].line > ts[cstart].line
                && matches!(t(ts, p), "@" | "class" | "data" | "interface" | "object")
            {
                break;
            }
            p += 1;
        }
        parse_base_clauses(
            &ts[base_start..p],
            is_interface,
            kotlin,
            &mut c.bases,
            &mut c.interfaces,
        );
        if t(ts, p) != "{" {
            classes.push(c);
            i = p.max(cstart + 2);
            continue;
        }
        let body_end = paired(ts, p);
        let mut m = p + 1;
        if is_enum {
            let start = m;
            while m < body_end && !matches!(t(ts, m), ";" | "}") {
                if matches!(t(ts, m), "(" | "{") {
                    m = paired(ts, m);
                }
                m += 1;
            }
            for v in split(&ts[start..m], ",") {
                let (anns, doc, idx) = prefix(v, 0);
                if idx >= v.len() || matches!(t(v, idx), ";" | "}") {
                    continue;
                }
                let name = t(v, idx).to_string();
                if !name
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_alphabetic() || ch == '_' || ch == '$')
                {
                    continue;
                }
                let mut args = Vec::new();
                let mut arg_literals = Vec::new();
                let mut arg_strings = Vec::new();
                let mut body_idx = idx + 1;
                if t(v, body_idx) == "(" {
                    let arg_end = paired(v, body_idx);
                    if arg_end < v.len() {
                        for arg_slice in split(&v[body_idx + 1..arg_end], ",") {
                            let (val, lit, is_str) = eval_enum_arg(arg_slice);
                            args.push(val);
                            arg_literals.push(lit);
                            arg_strings.push(is_str);
                        }
                    }
                    body_idx = arg_end + 1;
                }
                let mut method_returns = BTreeMap::new();
                if t(v, body_idx) == "{" {
                    let const_end = paired(v, body_idx);
                    if const_end < v.len() {
                        parse_enum_variant_methods(
                            &v[body_idx + 1..const_end],
                            kotlin,
                            &mut method_returns,
                        );
                    }
                }
                c.variants.push(name.clone());
                c.enum_items.push(EnumVariant {
                    name,
                    doc,
                    annotations: anns,
                    args,
                    arg_literals,
                    arg_strings,
                    method_returns,
                });
            }
            if t(ts, m) == ";" {
                m += 1;
            }
        }
        let mut raw_ctors: Vec<RawEnumCtor> = Vec::new();
        while m < body_end {
            if t(ts, m) == ";" {
                m += 1;
                continue;
            }
            let (anns, docs, n) = prefix(ts, m);
            if n >= body_end {
                break;
            }
            if t(ts, n) == "{" {
                m = paired(ts, n) + 1;
                continue;
            }
            if matches!(t(ts, n), "class" | "interface" | "enum" | "record")
                || (kotlin
                    && (matches!(t(ts, n), "object" | "companion")
                        || (t(ts, n) == "data" && t(ts, n + 1) == "class")))
            {
                let mut e = n;
                let header_line = ts[n].line;
                if kotlin {
                    while e < body_end && t(ts, e) != "{" && t(ts, e) != ";" {
                        let tok = t(ts, e);
                        if matches!(tok, "(" | "<") {
                            e = paired(ts, e) + 1;
                            continue;
                        }
                        if e > n
                            && ts[e].line > header_line
                            && (tok.starts_with("/**")
                                || matches!(
                                    tok,
                                    "@" | "class"
                                        | "data"
                                        | "interface"
                                        | "object"
                                        | "companion"
                                        | "fun"
                                        | "val"
                                        | "var"
                                        | "override"
                                        | "private"
                                        | "public"
                                        | "protected"
                                        | "internal"
                                        | "abstract"
                                        | "open"
                                        | "suspend"
                                        | "init"
                                        | "constructor"
                                ))
                        {
                            break;
                        }
                        e += 1;
                    }
                } else {
                    while e < body_end && t(ts, e) != "{" {
                        e += 1;
                    }
                }
                let end = if e < body_end && t(ts, e) == "{" {
                    paired(ts, e) + 1
                } else if e < body_end && t(ts, e) == ";" {
                    e + 1
                } else if kotlin {
                    e.max(n + 1)
                } else {
                    body_end
                };
                if t(ts, n) == "companion" && e < body_end {
                    let mut companion_constants = BTreeMap::new();
                    let mut cm = e + 1;
                    while cm < end - 1 {
                        let (_, _, cn) = prefix(ts, cm);
                        if cn >= end - 1 {
                            break;
                        }
                        if matches!(t(ts, cn), "val" | "var") {
                            let ce = parse_kotlin_val_stmt(ts, cn, end - 1);
                            if let Some((k, v)) = extract_kotlin_constant(&ts[cn..ce], true) {
                                companion_constants.insert(k, v);
                            }
                            cm = if t(ts, ce) == ";" {
                                ce + 1
                            } else {
                                ce.max(cn + 1)
                            };
                        } else if t(ts, cn) == "{" {
                            cm = paired(ts, cn) + 1;
                        } else {
                            cm = cn + 1;
                        }
                    }
                    for (k, v) in &companion_constants {
                        c.constants.insert(k.clone(), v.clone());
                    }
                    if t(ts, n + 1) == "object"
                        && !matches!(t(ts, n + 2), "" | ":" | "{")
                        && !companion_constants.is_empty()
                    {
                        classes.push(Class {
                            name: format!("{}.{}", c.name, t(ts, n + 2)),
                            package: package.clone(),
                            imports: imports.clone(),
                            static_imports: static_imports.clone(),
                            path: path.into(),
                            constants: companion_constants,
                            ..Default::default()
                        });
                    }
                } else if t(ts, n) == "object" {
                    if !matches!(t(ts, n + 1), "" | ":" | "{") {
                        classes.extend(parse_tokens(
                            path,
                            &ts[m..end],
                            &package,
                            &imports,
                            &static_imports,
                            &format!("{}.", c.name),
                        ));
                    }
                } else if t(ts, n) != "companion" {
                    classes.extend(parse_tokens(
                        path,
                        &ts[m..end],
                        &package,
                        &imports,
                        &static_imports,
                        &format!("{}.", c.name),
                    ));
                }
                m = end;
                continue;
            }
            if kotlin && matches!(t(ts, n), "val" | "var") {
                let is_const = ts[m..n].iter().any(|x| x.text == "const");
                let e = parse_kotlin_val_stmt(ts, n, body_end);
                if (is_const || is_named_object)
                    && let Some((k, v)) = extract_kotlin_constant(&ts[n..e], true)
                {
                    c.constants.insert(k, v);
                }
                if !is_const
                    && !is_named_object
                    && let Some(mut f) = field(&ts[n..e], true)
                {
                    f.annotations = anns;
                    f.doc = docs;
                    c.fields.push(f);
                }
                m = if t(ts, e) == ";" { e + 1 } else { e.max(n + 1) };
                continue;
            }
            if is_record
                && t(ts, n) == c.name.rsplit('.').next().unwrap_or(&c.name)
                && t(ts, n + 1) == "{"
            {
                // record 紧凑构造器没有参数列表，按普通构造器整块跳过；若误入字段
                // 分支，构造器体会拼进字段类型，并吞掉其后的嵌套类型声明。
                m = paired(ts, n + 1) + 1;
                continue;
            }
            let mut par = n;
            while par < body_end && !matches!(t(ts, par), "(" | ";" | "{" | "=") {
                if t(ts, par) == "<" {
                    let end = paired(ts, par);
                    if end >= body_end {
                        par = body_end;
                        break;
                    }
                    par = end;
                }
                par += 1;
            }
            if t(ts, par) == "(" {
                if par <= n {
                    m = paired(ts, par) + 1;
                    continue;
                }
                let end = paired(ts, par);
                let name = t(ts, par - 1).to_string();
                let mut method_generics = Vec::new();
                let mut java_ret_start = n;
                if kotlin && t(ts, n) == "fun" && t(ts, n + 1) == "<" {
                    let ge = paired(ts, n + 1);
                    if ge < par {
                        method_generics = split(&ts[n + 2..ge], ",")
                            .iter()
                            .filter_map(|v| parse_generic_param_name(v, true))
                            .collect();
                    }
                } else if !kotlin && t(ts, n) == "<" {
                    let ge = paired(ts, n);
                    if ge < par {
                        method_generics = split(&ts[n + 1..ge], ",")
                            .iter()
                            .filter_map(|v| parse_generic_param_name(v, false))
                            .collect();
                        if ge + 1 < par - 1 {
                            java_ret_start = ge + 1;
                        }
                    }
                }
                if !kotlin && par <= java_ret_start {
                    m = paired(ts, par) + 1;
                    continue;
                }
                let mut after = end + 1;
                let ty = if kotlin {
                    if t(ts, after) == ":" {
                        after += 1;
                        let s = after;
                        while after < body_end
                            && !matches!(t(ts, after), "{" | "=" | ";")
                            && !(ts[after].line > ts[end].line
                                && (t(ts, after).starts_with("/**")
                                    || matches!(
                                        t(ts, after),
                                        "@" | "fun"
                                            | "override"
                                            | "suspend"
                                            | "public"
                                            | "private"
                                            | "protected"
                                            | "internal"
                                            | "abstract"
                                            | "open"
                                            | "val"
                                            | "var"
                                            | "companion"
                                            | "class"
                                            | "data"
                                            | "interface"
                                            | "object"
                                            | "where"
                                            | "init"
                                            | "constructor"
                                    )))
                        {
                            if matches!(t(ts, after), "<" | "(") {
                                let close = paired(ts, after);
                                if close < body_end {
                                    after = close + 1;
                                    continue;
                                }
                            }
                            after += 1;
                        }
                        joined_type(&ts[s..after])
                    } else {
                        "Unit".into()
                    }
                } else {
                    joined_type(&ts[java_ret_start..par - 1])
                };
                while after < body_end && !matches!(t(ts, after), "{" | ";" | "=") {
                    if kotlin && ts[after].line > ts[end].line {
                        break;
                    }
                    after += 1;
                }
                let finish = if t(ts, after) == "{" {
                    paired(ts, after) + 1
                } else if t(ts, after) == "=" {
                    let mut e = after + 1;
                    let mut cur_line = ts[after].line;
                    while e < body_end {
                        let tok = t(ts, e);
                        if ts[e].line > cur_line {
                            let prev = if e > after { t(ts, e - 1) } else { "=" };
                            let prev_continues = matches!(
                                prev,
                                "=" | "."
                                    | "?."
                                    | "::"
                                    | ","
                                    | "+"
                                    | "-"
                                    | "*"
                                    | "/"
                                    | "&&"
                                    | "||"
                                    | "?:"
                                    | "->"
                                    | "return"
                                    | "throw"
                            );
                            let cur_continues = matches!(tok, "." | "?." | "?:" | "&&" | "||");
                            let cur_starts_member = tok.starts_with("/**")
                                || matches!(
                                    tok,
                                    "@" | "}"
                                        | "fun"
                                        | "val"
                                        | "var"
                                        | "override"
                                        | "public"
                                        | "private"
                                        | "protected"
                                        | "internal"
                                        | "abstract"
                                        | "open"
                                        | "suspend"
                                        | "class"
                                        | "data"
                                        | "interface"
                                        | "object"
                                        | "companion"
                                        | "init"
                                        | "constructor"
                                );
                            if cur_starts_member || (!prev_continues && !cur_continues) {
                                break;
                            }
                            cur_line = ts[e].line;
                        }
                        if matches!(tok, "{" | "(" | "[") {
                            let close = paired(ts, e);
                            if close < body_end {
                                cur_line = ts[close].line;
                                e = close + 1;
                                continue;
                            }
                        }
                        if tok == ";" {
                            break;
                        }
                        e += 1;
                    }
                    e
                } else if t(ts, after) == ";" {
                    after + 1
                } else {
                    after
                };
                let body: Vec<_> = if is_enum
                    && t(ts, after) == "{"
                    && finish <= ts.len()
                    && finish >= after + 2
                {
                    ts[after + 1..finish - 1]
                        .iter()
                        .map(|token| token.text.as_str())
                        .collect()
                } else {
                    Vec::new()
                };
                let eq_expr: Option<Vec<&str>> =
                    if is_enum && t(ts, after) == "=" && finish > after + 1 {
                        Some(
                            ts[after + 1..finish]
                                .iter()
                                .map(|token| token.text.as_str())
                                .collect(),
                        )
                    } else {
                        None
                    };
                if is_enum && name == c.name.rsplit('.').next().unwrap_or(&c.name) {
                    let params = split(&ts[par + 1..end], ",");
                    let body_tokens =
                        if t(ts, after) == "{" && finish <= ts.len() && finish >= after + 2 {
                            &ts[after + 1..finish - 1]
                        } else {
                            &[]
                        };
                    raw_ctors.push(parse_raw_enum_ctor(&params, body_tokens, kotlin));
                }
                if name != c.name.rsplit('.').next().unwrap_or(&c.name) {
                    let returned_enum_expr =
                        parse_enum_return_expr(&body, eq_expr.as_deref(), kotlin);
                    let returned_field = match &returned_enum_expr {
                        Some(EnumReturnExpr::Field(f)) => Some(f.clone()),
                        _ => None,
                    };
                    let mut decl_start = m;
                    while decl_start < n && t(ts, decl_start).starts_with("/**") {
                        decl_start += 1;
                    }
                    c.methods.push(Method {
                        returned_field,
                        returned_enum_expr,
                        name,
                        ty,
                        annotations: anns,
                        generics: method_generics,
                        params: split(&ts[par + 1..end], ",")
                            .iter()
                            .filter_map(|p| field(p, kotlin))
                            .collect(),
                        doc: docs,
                        start_line: ts[m].line,
                        line: ts[decl_start].line,
                        end_line: ts[finish.saturating_sub(1).min(ts.len() - 1)].line,
                    });
                }
                m = finish.max(end + 1);
            } else {
                let mut end = par;
                while end < body_end && t(ts, end) != ";" {
                    if t(ts, end) == "{" {
                        end = paired(ts, end);
                    }
                    end += 1;
                }
                let is_static = ts[m..end].iter().any(|x| x.text == "static");
                let is_transient = ts[m..end].iter().any(|x| x.text == "transient");
                let is_final = ts[m..end].iter().any(|x| x.text == "final");
                if (is_static || is_interface)
                    && !kotlin
                    && t(ts, par) == "="
                    && let Some(f) = field(&ts[n..end], false)
                    && (f.ty.rsplit('.').next() == Some("String") || f.ty == "CharSequence")
                    && let Some(expr) = extract_const_expr(&ts[par + 1..end])
                {
                    c.constants.insert(f.name, expr);
                }
                if !is_interface
                    && !is_static
                    && !is_transient
                    && let Some(mut f) = field(&ts[n..end], false)
                {
                    f.annotations = anns;
                    f.doc = docs;
                    f.is_final = is_final;
                    c.fields.push(f);
                }
                m = end + 1;
            }
        }
        if is_enum && !raw_ctors.is_empty() {
            c.enum_constructors = resolve_enum_constructors(raw_ctors);
        }
        classes.push(c);
        i = body_end + 1;
    }
    if !file_constants.is_empty() {
        for class in &mut classes {
            for (k, v) in &file_constants {
                class
                    .constants
                    .entry(k.clone())
                    .or_insert_with(|| v.clone());
            }
        }
    }
    classes
}

pub fn summary(doc: &str) -> String {
    doc.lines()
        .take_while(|l| !l.starts_with('@'))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}
pub fn tag(doc: &str, name: &str) -> Option<String> {
    let expected: Vec<_> = name.split_whitespace().collect();
    let lines: Vec<_> = doc.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let Some(mut rest) = line.trim().strip_prefix('@') else {
            continue;
        };
        let mut matches = true;
        for word in &expected {
            rest = rest.trim_start();
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if &rest[..end] != *word {
                matches = false;
                break;
            }
            rest = &rest[end..];
        }
        if matches {
            let mut parts = vec![rest.trim()];
            for continuation in &lines[index + 1..] {
                if continuation.trim_start().starts_with('@') {
                    break;
                }
                parts.push(continuation.trim());
            }
            if let Some(value) = nonempty(&parts.join("\n")) {
                return Some(value);
            }
        }
    }
    None
}
pub fn has_tag(doc: &str, name: &str) -> bool {
    let expected: Vec<_> = name.split_whitespace().collect();
    if expected.is_empty() {
        return false;
    }
    doc.lines().any(|line| {
        let Some(mut rest) = line.trim().strip_prefix('@') else {
            return false;
        };
        for word in &expected {
            rest = rest.trim_start();
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if &rest[..end] != *word {
                return false;
            }
            rest = &rest[end..];
        }
        true
    })
}

/// 尚未闭合的编辑缓冲区不进入模型解析，调用方可以展示具体行号。
pub fn issues(source: &str) -> Vec<String> {
    syntax_issues(&lex(source))
}
fn syntax_issues(ts: &[Token]) -> Vec<String> {
    let mut stack = Vec::new();
    for t in ts {
        match t.text.as_str() {
            "(" | "[" | "{" => stack.push(t),
            ")" | "]" | "}" => {
                let Some(open) = stack.pop() else {
                    return vec![format!("第 {} 行存在未匹配的 {}", t.line + 1, t.text)];
                };
                if !matches!(
                    (open.text.as_str(), t.text.as_str()),
                    ("(", ")") | ("[", "]") | ("{", "}")
                ) {
                    return vec![format!("第 {} 行括号不匹配", t.line + 1)];
                }
            }
            _ => (),
        }
    }
    stack
        .into_iter()
        .map(|t| format!("第 {} 行 {} 未闭合", t.line + 1, t.text))
        .collect()
}

fn is_type_decl_name(next: &str, kotlin: bool) -> bool {
    (kotlin && next.len() >= 3 && next.starts_with('`') && next.ends_with('`'))
        || (is_simple_ident(next)
            && !matches!(
                next,
                "class"
                    | "interface"
                    | "enum"
                    | "record"
                    | "object"
                    | "companion"
                    | "where"
                    | "extends"
                    | "implements"
            ))
}

fn is_header_group(ts: &[Token], start: usize, end: usize, kotlin: bool) -> bool {
    if end >= ts.len() {
        return false;
    }
    let mut brace_depth = 0usize;
    for i in (start + 1)..end {
        match t(ts, i) {
            "{" => brace_depth += 1,
            "}" => brace_depth = brace_depth.saturating_sub(1),
            "class" | "interface" | "enum" | "record" | "object"
                if brace_depth == 0
                    && (i == 0 || !matches!(t(ts, i - 1), "." | "::"))
                    && is_type_decl_name(t(ts, i + 1), kotlin) =>
            {
                return false;
            }
            _ => (),
        }
    }
    true
}

pub fn broken_source_summary(path: &str, source: &str, warning: String) -> BrokenSource {
    let kotlin = path.ends_with(".kt");
    let ts = lex_with_mode(source, kotlin);
    let mut package = String::new();
    let mut i = 0;
    while i < ts.len() {
        if t(&ts, i) == "package" && (i == 0 || t(&ts, i - 1) != ".") {
            i += 1;
            let start = i;
            while i < ts.len() && t(&ts, i) != ";" && (i == start || ts[i].line == ts[start].line) {
                i += 1;
            }
            package = joined(&ts[start..i]);
            break;
        }
        i += 1;
    }

    enum BlockKind {
        Type(String),
        NonType { closed: bool },
    }
    let mut simple_names = BTreeSet::new();
    let mut qualified_names = BTreeSet::new();
    let mut hint_qualified_names = BTreeSet::new();
    let mut recovery_qualified_names = BTreeSet::new();
    let mut blocks: Vec<BlockKind> = Vec::new();
    let mut pending_type: Option<String> = None;
    let mut saw_kotlin_top_level_non_type = false;
    let mut idx = 0;
    while idx < ts.len() {
        let tok = t(&ts, idx);
        match tok {
            "class" | "interface" | "enum" | "record" | "object"
                if idx == 0 || !matches!(t(&ts, idx - 1), "." | "::") =>
            {
                let next = t(&ts, idx + 1);
                if is_type_decl_name(next, kotlin) {
                    let unescaped = next.replace('`', "");
                    let has_closed_non_type = blocks
                        .iter()
                        .any(|b| matches!(b, BlockKind::NonType { closed: true }));
                    let has_unclosed_non_type = blocks
                        .iter()
                        .any(|b| matches!(b, BlockKind::NonType { closed: false }));
                    if has_closed_non_type {
                        // Completed function-local types cannot be referenced from outside.
                    } else if has_unclosed_non_type {
                        let last_non_type = blocks
                            .iter()
                            .rposition(|b| matches!(b, BlockKind::NonType { .. }))
                            .map(|p| p + 1)
                            .unwrap_or(0);
                        let local_enclosing: Vec<&str> = blocks[last_non_type..]
                            .iter()
                            .filter_map(|b| match b {
                                BlockKind::Type(n) => Some(n.as_str()),
                                BlockKind::NonType { .. } => None,
                            })
                            .collect();
                        for start in 0..=local_enclosing.len() {
                            let mut parts: Vec<&str> = local_enclosing[start..].to_vec();
                            parts.push(next);
                            let nested = parts.join(".");
                            if package.is_empty() {
                                recovery_qualified_names.insert(nested.clone());
                            } else {
                                recovery_qualified_names.insert(format!("{package}.{nested}"));
                            }
                            if nested.contains('`') {
                                let nested_unescaped = nested.replace('`', "");
                                if package.is_empty() {
                                    recovery_qualified_names.insert(nested_unescaped);
                                } else {
                                    recovery_qualified_names
                                        .insert(format!("{package}.{nested_unescaped}"));
                                }
                            }
                        }
                        pending_type = Some(next.to_string());
                    } else {
                        let enclosing: Vec<&str> = blocks
                            .iter()
                            .filter_map(|b| match b {
                                BlockKind::Type(n) => Some(n.as_str()),
                                BlockKind::NonType { .. } => None,
                            })
                            .collect();
                        if enclosing.is_empty() {
                            simple_names.insert(next.to_string());
                            if unescaped != next {
                                simple_names.insert(unescaped.clone());
                            }
                        }
                        for start in 0..=enclosing.len() {
                            let mut parts: Vec<&str> = enclosing[start..].to_vec();
                            parts.push(next);
                            let nested = parts.join(".");
                            let target_qualified = if start == 0 {
                                if nested != next {
                                    simple_names.insert(nested.clone());
                                }
                                &mut qualified_names
                            } else {
                                &mut recovery_qualified_names
                            };
                            if package.is_empty() {
                                target_qualified.insert(nested.clone());
                            } else {
                                target_qualified.insert(format!("{package}.{nested}"));
                            }
                            if nested.contains('`') {
                                let nested_unescaped = nested.replace('`', "");
                                if start == 0 && nested_unescaped != unescaped {
                                    simple_names.insert(nested_unescaped.clone());
                                }
                                if package.is_empty() {
                                    target_qualified.insert(nested_unescaped);
                                } else {
                                    target_qualified
                                        .insert(format!("{package}.{nested_unescaped}"));
                                }
                            }
                        }
                        pending_type = Some(next.to_string());
                    }
                }
            }
            "(" | "[" if pending_type.is_some() => {
                let end = paired(&ts, idx);
                if is_header_group(&ts, idx, end, kotlin) {
                    idx = end + 1;
                    continue;
                }
                pending_type = None;
            }
            "{" => {
                if let Some(name) = pending_type.take() {
                    blocks.push(BlockKind::Type(name));
                } else {
                    blocks.push(BlockKind::NonType {
                        closed: paired(&ts, idx) < ts.len(),
                    });
                }
            }
            "}" => {
                blocks.pop();
                pending_type = None;
            }
            ";" | "fun" | "val" | "var" | "import" | "package" | "typealias" => {
                if kotlin && blocks.is_empty() && matches!(tok, "fun" | "val" | "var" | "typealias")
                {
                    saw_kotlin_top_level_non_type = true;
                }
                pending_type = None;
            }
            _ => (),
        }
        idx += 1;
    }

    if let Some(stem) = path
        .rsplit('/')
        .next()
        .and_then(|file| {
            file.strip_suffix(".java")
                .or_else(|| file.strip_suffix(".kt"))
        })
        .filter(|stem| !stem.is_empty())
    {
        if !kotlin {
            simple_names.insert(stem.to_string());
            if package.is_empty() {
                hint_qualified_names.insert(stem.to_string());
            } else {
                hint_qualified_names.insert(format!("{package}.{stem}"));
            }
        } else if !crate::schema::is_implicit_builtin_type(stem) {
            if package.is_empty() {
                hint_qualified_names.insert(stem.to_string());
            } else {
                hint_qualified_names.insert(format!("{package}.{stem}"));
            }
            if simple_names.is_empty() && !saw_kotlin_top_level_non_type {
                simple_names.insert(stem.to_string());
            }
        }
    }

    BrokenSource {
        path: path.to_string(),
        warning,
        package,
        simple_names,
        qualified_names,
        hint_qualified_names,
        recovery_qualified_names,
    }
}

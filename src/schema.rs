//! 以完整类型签名注册模型，泛型实例各自生成组件，循环引用保留为 $ref。
use crate::source::{self, Class, EnumConstructor, EnumReturnExpr, Field, annotation, has};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// 外部依赖查找和未解析诊断共用平台边界，不从普通依赖仓库推测平台类。
pub(crate) fn is_platform_type(name: &str) -> bool {
    [
        "java.", "javax.", "jakarta.", "sun.", "com.sun.", "jdk.", "kotlin.", "kotlinx.", "scala.",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

// 时间类型的导入识别、依赖过滤与 Schema 使用同一份映射。格式沿用常见的字符串序列化约定。
const TEMPORAL_TYPES: &[(&str, &str)] = &[
    ("java.time.LocalDate", "date"),
    ("java.time.LocalDateTime", "date-time"),
    ("java.time.OffsetDateTime", "date-time"),
    ("java.time.ZonedDateTime", "date-time"),
    ("java.time.Instant", "date-time"),
    ("java.time.LocalTime", ""),
    ("java.time.OffsetTime", ""),
    ("java.util.Date", "date-time"),
    ("java.sql.Date", "date-time"),
    ("java.sql.Timestamp", "date-time"),
    ("java.time.YearMonth", "year-month"),
    ("java.time.Duration", "duration"),
    ("java.time.Year", ""),
    ("java.time.MonthDay", ""),
    ("java.time.Period", ""),
    ("java.time.Month", ""),
    ("java.time.DayOfWeek", ""),
    ("java.time.ZoneId", ""),
    ("java.time.ZoneOffset", ""),
    ("java.util.Calendar", "date-time"),
    ("javax.xml.datatype.XMLGregorianCalendar", "date-time"),
    ("org.joda.time.DateTime", "date-time"),
    ("org.joda.time.ReadableDateTime", "date-time"),
    ("org.joda.time.LocalDate", "date"),
    ("org.joda.time.LocalDateTime", "date-time"),
    ("org.joda.time.LocalTime", ""),
    ("org.joda.time.Instant", "date-time"),
    ("org.joda.time.MutableDateTime", "date-time"),
    ("org.joda.time.DateMidnight", "date-time"),
    ("org.joda.time.ReadableInstant", "date-time"),
    ("org.joda.time.YearMonth", "year-month"),
    ("org.joda.time.MonthDay", ""),
    ("org.joda.time.Duration", "duration"),
    ("org.joda.time.Period", ""),
    ("org.joda.time.DateTimeZone", ""),
];

pub(crate) fn temporal_format(name: &str) -> Option<&'static str> {
    // 旧版支持无导入的时间简单名，仅在无法绑定具体类时沿用。
    let legacy = matches!(
        name,
        "LocalDate"
            | "LocalDateTime"
            | "OffsetDateTime"
            | "ZonedDateTime"
            | "Instant"
            | "LocalTime"
            | "OffsetTime"
            | "Date"
            | "Timestamp"
    );
    TEMPORAL_TYPES.iter().find_map(|&(fqn, format)| {
        (fqn == name || (legacy && fqn.rsplit('.').next() == Some(name))).then_some(format)
    })
}

/// 根模块的路径为空，仍是已绑定的工作区类型。外部类型按引用方解析嵌套字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TypeOrigin {
    Unbound,
    Workspace(String),
    External(String),
}

impl TypeOrigin {
    pub(crate) fn resolved(class: &Class, request_module: Option<&str>) -> Self {
        if class.is_external {
            Self::External(request_module.unwrap_or_default().to_owned())
        } else {
            Self::Workspace(source_module_path(&class.path).to_owned())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Type {
    pub name: String,
    pub args: Vec<Type>,
    pub array: u32,
    pub nullable: bool,
    pub(crate) is_type_var: bool,
    pub(crate) origin: TypeOrigin,
}
impl Type {
    pub fn parse(s: &str) -> Self {
        let s = s.trim();
        let (s, nullable) = if s == "?" || s == "*" {
            (s, false)
        } else {
            let s = s
                .trim_start_matches("? extends ")
                .trim_start_matches("? super ")
                .trim_start_matches("?extends")
                .trim_start_matches("?super")
                .trim_start_matches("out ")
                .trim_start_matches("in ");
            let nullable = s.ends_with('?');
            (s.trim_end_matches('?'), nullable)
        };
        let mut s = s;
        let mut array = 0;
        while let Some(base) = s.strip_suffix("[]").or_else(|| s.strip_suffix("...")) {
            array += 1;
            s = base;
        }
        let (name, args) = if let Some(p) = s.find('<') {
            let inner = s[p + 1..].strip_suffix('>').unwrap_or(&s[p + 1..]);
            let mut depth = 0;
            let mut start = 0;
            let mut args = Vec::new();
            for (i, c) in inner.char_indices() {
                match c {
                    '<' => depth += 1,
                    '>' => depth -= 1,
                    ',' if depth == 0 => {
                        args.push(Self::parse(&inner[start..i]));
                        start = i + 1;
                    }
                    _ => (),
                }
            }
            args.push(Self::parse(&inner[start..]));
            (s[..p].to_string(), args)
        } else {
            (s.to_string(), vec![])
        };
        Self {
            name,
            args,
            array,
            nullable,
            is_type_var: false,
            origin: TypeOrigin::Unbound,
        }
    }
    pub fn simple(&self) -> &str {
        self.name.rsplit('.').next().unwrap_or(&self.name)
    }
    pub fn signature(&self) -> String {
        format!(
            "{}{}{}",
            self.name,
            if self.args.is_empty() {
                String::new()
            } else {
                format!(
                    "<{}>",
                    self.args
                        .iter()
                        .map(Self::signature)
                        .collect::<Vec<_>>()
                        .join(",")
                )
            },
            "[]".repeat(self.array as usize)
        )
    }
    pub(crate) fn cache_signature(&self) -> String {
        let prefix = match &self.origin {
            _ if self.is_type_var => "$".to_owned(),
            TypeOrigin::Workspace(path) if !path.is_empty() => format!("{path}::"),
            TypeOrigin::External(path) => format!("ext-ctx:{path}::"),
            _ => String::new(),
        };
        format!(
            "{prefix}{}{}{}",
            self.name,
            if self.args.is_empty() {
                String::new()
            } else {
                format!(
                    "<{}>",
                    self.args
                        .iter()
                        .map(|arg| format!(
                            "{}{}",
                            arg.cache_signature(),
                            if arg.nullable { "?" } else { "" }
                        ))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            },
            "[]".repeat(self.array as usize)
        )
    }
    pub fn substitute(&self, bindings: &BTreeMap<String, Type>) -> Self {
        if let Some(t) = lookup_binding(bindings, &self.name) {
            let mut t = t.clone();
            t.array += self.array;
            t.nullable |= self.nullable;
            return t;
        }
        Self {
            args: self.args.iter().map(|a| a.substitute(bindings)).collect(),
            ..self.clone()
        }
    }
    pub(crate) fn substitute_in_scope(
        &self,
        bindings: &BTreeMap<String, Type>,
        ctx: &Class,
        index: &ClassIndex,
    ) -> Self {
        if !index.has_own_member_type(&self.name, ctx)
            && let Some(t) = lookup_binding(bindings, &self.name)
        {
            let mut t = t.clone();
            t.array += self.array;
            t.nullable |= self.nullable;
            return t;
        }
        Self {
            is_type_var: self.is_type_var || index.is_type_param(&self.name, ctx),
            args: self
                .args
                .iter()
                .map(|a| a.substitute_in_scope(bindings, ctx, index))
                .collect(),
            ..self.clone()
        }
    }
}

pub(crate) fn same_type_param(declared: &str, name: &str) -> bool {
    declared == name || declared.trim_matches('`') == name.trim_matches('`')
}

pub(crate) fn lookup_binding<'a>(
    bindings: &'a BTreeMap<String, Type>,
    name: &str,
) -> Option<&'a Type> {
    if let Some(found) = bindings.get(name) {
        return Some(found);
    }
    let unescaped = name.trim_matches('`');
    bindings
        .iter()
        .find(|(k, _)| k.trim_matches('`') == unescaped)
        .map(|(_, v)| v)
}

pub(crate) enum ResolveOutcome<'a> {
    Found(&'a Class),
    Ambiguous(BTreeSet<String>),
    Broken {
        warnings: Vec<String>,
        qualified: Option<String>,
    },
    Missing,
}

pub(crate) fn ambiguous_type_warning(
    name: &str,
    ctx: &Class,
    candidates: BTreeSet<String>,
) -> String {
    format!(
        "类型 {name} 存在歧义（{}）：{}，未选择任一模型",
        ctx.path,
        candidates.into_iter().collect::<Vec<_>>().join("、")
    )
}

pub(crate) fn source_module_path(path: &str) -> &str {
    path.rsplit_once("/src/").map_or("", |(prefix, _)| prefix)
}

fn class_module_id(c: &Class) -> String {
    if c.is_external {
        String::new()
    } else {
        source_module_path(&c.path).to_string()
    }
}

fn class_cache_id(c: &Class) -> String {
    let module = class_module_id(c);
    if module.is_empty() {
        c.qualified()
    } else {
        format!("{module}::{}", c.qualified())
    }
}

pub(crate) struct ClassIndex<'a> {
    classes: &'a [Class],
    qualified: Vec<String>,
    by_qualified: HashMap<String, Vec<usize>>,
    by_simple: HashMap<&'a str, Vec<usize>>,
    broken_sources: &'a [source::BrokenSource],
    module_deps: BTreeMap<String, BTreeSet<String>>,
}

impl<'a> ClassIndex<'a> {
    pub(crate) fn new(classes: &'a [Class]) -> Self {
        Self::with_broken(classes, &[])
    }

    pub(crate) fn with_broken(
        classes: &'a [Class],
        broken_sources: &'a [source::BrokenSource],
    ) -> Self {
        Self::with_broken_and_deps(classes, broken_sources, BTreeMap::new())
    }

    pub(crate) fn with_broken_and_deps(
        classes: &'a [Class],
        broken_sources: &'a [source::BrokenSource],
        module_deps: BTreeMap<String, BTreeSet<String>>,
    ) -> Self {
        let mut qualified = Vec::with_capacity(classes.len());
        let mut by_qualified: HashMap<String, Vec<usize>> = HashMap::with_capacity(classes.len());
        let mut by_simple: HashMap<&'a str, Vec<usize>> = HashMap::with_capacity(classes.len());
        for (idx, class) in classes.iter().enumerate() {
            let q = class.qualified();
            by_qualified.entry(q.clone()).or_default().push(idx);
            qualified.push(q);
            by_simple.entry(class.name.as_str()).or_default().push(idx);
        }
        Self {
            classes,
            qualified,
            by_qualified,
            by_simple,
            broken_sources,
            module_deps,
        }
    }

    fn get_qualified_for(&self, q: &str, ctx: &Class) -> Option<&'a Class> {
        self.get_qualified_for_with_request_mod(q, ctx, None)
    }

    fn get_qualified_for_with_request_mod(
        &self,
        q: &str,
        ctx: &Class,
        req_mod: Option<&str>,
    ) -> Option<&'a Class> {
        let indices = self.by_qualified.get(q)?;
        let effective_mod = self.effective_request_module(ctx, req_mod);
        let deps = effective_mod.and_then(|m| self.module_deps.get(m));
        indices
            .iter()
            .find(|&&idx| {
                let c = &self.classes[idx];
                !c.is_external && effective_mod.is_some_and(|m| source_module_path(&c.path) == m)
            })
            .or_else(|| {
                indices.iter().find(|&&idx| {
                    let c = &self.classes[idx];
                    !c.is_external && deps.is_some_and(|d| d.contains(source_module_path(&c.path)))
                })
            })
            .or_else(|| indices.iter().find(|&&idx| !self.classes[idx].is_external))
            .or_else(|| indices.first())
            .map(|&idx| &self.classes[idx])
    }

    pub(crate) fn get_qualified_in_module(&self, q: &str, module: &str) -> Option<&'a Class> {
        self.by_qualified.get(q).and_then(|indices| {
            indices
                .iter()
                .find(|&&idx| {
                    let c = &self.classes[idx];
                    !c.is_external && source_module_path(&c.path) == module
                })
                .map(|&idx| &self.classes[idx])
        })
    }

    pub(crate) fn resolve_qualified(&self, q: &str, ctx: &Class) -> ResolveOutcome<'a> {
        self.resolve_qualified_with_request_mod(q, ctx, None)
    }

    pub(crate) fn resolve_qualified_with_request_mod(
        &self,
        q: &str,
        ctx: &Class,
        req_mod: Option<&str>,
    ) -> ResolveOutcome<'a> {
        if let Some(c) = self.get_qualified_for_with_request_mod(q, ctx, req_mod) {
            return self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod);
        }
        let ctx_mod = (!ctx.is_external)
            .then(|| source_module_path(&ctx.path))
            .or(req_mod);
        let broken = self.broken_for_qualified(q, true, ctx_mod);
        if !broken.is_empty() {
            return ResolveOutcome::Broken {
                warnings: broken,
                qualified: Some(q.to_string()),
            };
        }
        ResolveOutcome::Missing
    }

    pub(crate) fn contains_qualified(&self, q: &str) -> bool {
        self.by_qualified.contains_key(q)
    }

    fn has_workspace_qualified_in_module(&self, qualified: &str, module: &str) -> bool {
        self.by_qualified.get(qualified).is_some_and(|indices| {
            indices.iter().any(|&idx| {
                let c = &self.classes[idx];
                !c.is_external && source_module_path(&c.path) == module
            })
        })
    }

    fn broken_matches_qualified(
        &self,
        broken: &source::BrokenSource,
        qualified: &str,
        allow_inferred: bool,
        ctx_mod: Option<&str>,
    ) -> bool {
        let broken_mod = source_module_path(&broken.path);
        let mut candidate = qualified;
        loop {
            let parsed_enclosing_in_ctx_mod = candidate != qualified
                && ctx_mod.is_some_and(|m| {
                    broken_mod != m && self.has_workspace_qualified_in_module(candidate, m)
                });
            if !parsed_enclosing_in_ctx_mod {
                if broken.qualified_names.contains(candidate) {
                    return true;
                }
                if allow_inferred && !self.has_workspace_qualified_in_module(candidate, broken_mod)
                {
                    if broken.hint_qualified_names.contains(candidate)
                        || broken.recovery_qualified_names.contains(candidate)
                    {
                        return true;
                    }
                    if broken.package.is_empty() {
                        let rel = candidate.replace('.', "/");
                        let simple = candidate.rsplit('.').next().unwrap_or(candidate);
                        for ext in ["java", "kt"] {
                            if ext == "kt" && is_implicit_builtin_type(simple) {
                                continue;
                            }
                            let suffix = format!("/{rel}.{ext}");
                            if broken.path == format!("{rel}.{ext}")
                                || broken.path.ends_with(&suffix)
                            {
                                return true;
                            }
                        }
                    }
                }
            }
            let Some((parent, _)) = candidate.rsplit_once('.') else {
                break;
            };
            if !broken.package.is_empty() && parent.len() <= broken.package.len() {
                break;
            }
            candidate = parent;
        }
        false
    }

    fn broken_for_qualified(
        &self,
        qualified: &str,
        allow_inferred: bool,
        ctx_mod: Option<&str>,
    ) -> Vec<String> {
        if self.broken_sources.is_empty() || qualified.is_empty() {
            return Vec::new();
        }
        self.broken_sources
            .iter()
            .filter(|b| self.broken_matches_qualified(b, qualified, allow_inferred, ctx_mod))
            .map(|b| b.warning.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn broken_for_qualified_in_module(
        &self,
        qualified: &str,
        module: &str,
        allow_inferred: bool,
    ) -> Vec<String> {
        if self.broken_sources.is_empty() || qualified.is_empty() {
            return Vec::new();
        }
        self.broken_sources
            .iter()
            .filter(|b| {
                source_module_path(&b.path) == module
                    && self.broken_matches_qualified(b, qualified, allow_inferred, Some(module))
            })
            .map(|b| b.warning.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn effective_request_module<'b>(
        &self,
        ctx: &'b Class,
        req_mod: Option<&'b str>,
    ) -> Option<&'b str> {
        if !ctx.is_external {
            Some(source_module_path(&ctx.path))
        } else {
            req_mod
        }
    }

    fn is_relevant_workspace_module_for_external(
        &self,
        ctx: &Class,
        req_mod: Option<&str>,
        broken_mod: &str,
    ) -> bool {
        let Some(effective_mod) = self.effective_request_module(ctx, req_mod) else {
            return false;
        };
        broken_mod == effective_mod
            || self
                .module_deps
                .get(effective_mod)
                .is_some_and(|deps| deps.contains(broken_mod))
    }

    fn broken_for_qualified_in_relevant_modules(
        &self,
        qualified: &str,
        ctx: &Class,
        req_mod: Option<&str>,
        allow_inferred: bool,
    ) -> Vec<String> {
        if self.broken_sources.is_empty() || qualified.is_empty() {
            return Vec::new();
        }
        let ctx_mod = self.effective_request_module(ctx, req_mod);
        self.broken_sources
            .iter()
            .filter(|b| {
                self.is_relevant_workspace_module_for_external(
                    ctx,
                    req_mod,
                    source_module_path(&b.path),
                ) && self.broken_matches_qualified(b, qualified, allow_inferred, ctx_mod)
            })
            .map(|b| b.warning.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn resolve_found_or_broken_with_request_mod(
        &self,
        c: &'a Class,
        ctx: &Class,
        req_mod: Option<&str>,
    ) -> ResolveOutcome<'a> {
        let request = self.effective_request_module(ctx, req_mod);
        let owner = source_module_path(&c.path);
        if !c.is_external && request.is_none_or(|m| m == owner) {
            return ResolveOutcome::Found(c);
        }
        let qualified = c.qualified();
        let warnings =
            self.broken_for_qualified_in_relevant_modules(&qualified, ctx, req_mod, true);
        if !warnings.is_empty() {
            return ResolveOutcome::Broken {
                warnings,
                qualified: Some(qualified),
            };
        }
        // 已检查依赖后，同优先级仍有多个模块提供同名类型时，不能靠文件顺序决定上传字段。
        if !c.is_external
            && let Some(deps) = request.and_then(|m| self.module_deps.get(m))
            && let Some(indices) = self.by_qualified.get(&qualified)
            && indices.len() > 1
        {
            let candidates: BTreeSet<_> = indices
                .iter()
                .map(|&idx| &self.classes[idx])
                .filter(|other| {
                    !other.is_external
                        && deps.contains(source_module_path(&other.path)) == deps.contains(owner)
                })
                .map(|other| other.path.clone())
                .collect();
            if candidates.len() > 1 {
                return ResolveOutcome::Ambiguous(candidates);
            }
        }
        ResolveOutcome::Found(c)
    }

    pub(crate) fn has_own_member_type(&self, name: &str, ctx: &Class) -> bool {
        if name.contains('.') {
            return false;
        }
        let ctx_mod = source_module_path(&ctx.path);
        let mut buf = String::new();
        if !ctx.package.is_empty() {
            buf.push_str(&ctx.package);
            buf.push('.');
        }
        buf.push_str(&ctx.name);
        buf.push('.');
        buf.push_str(name);
        self.get_qualified_for(&buf, ctx).is_some()
            || !self
                .broken_for_qualified_in_module(&buf, ctx_mod, false)
                .is_empty()
    }

    pub(crate) fn is_type_param(&self, name: &str, ctx: &Class) -> bool {
        if name.contains('.') {
            return false;
        }
        let ctx_mod = source_module_path(&ctx.path);
        let mut buf = String::new();
        let mut enclosing = ctx.name.as_str();
        loop {
            buf.clear();
            if !ctx.package.is_empty() {
                buf.push_str(&ctx.package);
                buf.push('.');
            }
            buf.push_str(enclosing);
            let enclosing_len = buf.len();
            buf.push('.');
            buf.push_str(name);
            if self.get_qualified_for(&buf, ctx).is_some()
                || !self
                    .broken_for_qualified_in_module(&buf, ctx_mod, false)
                    .is_empty()
            {
                return false;
            }
            buf.truncate(enclosing_len);
            let has_param = if enclosing == ctx.name {
                ctx.generics.iter().any(|g| same_type_param(g, name))
            } else {
                self.get_qualified_for(&buf, ctx)
                    .is_some_and(|outer| outer.generics.iter().any(|g| same_type_param(g, name)))
            };
            if has_param {
                return true;
            }
            match enclosing.rsplit_once('.') {
                Some((parent, _)) => enclosing = parent,
                None => break,
            }
        }
        false
    }

    pub(crate) fn collect_type_params(&self, ctx: &Class) -> BTreeSet<String> {
        let mut params: BTreeSet<String> = ctx
            .generics
            .iter()
            .filter(|g| self.is_type_param(g, ctx))
            .cloned()
            .collect();
        let mut buf = String::new();
        let mut enclosing = ctx.name.as_str();
        while let Some((parent, _)) = enclosing.rsplit_once('.') {
            enclosing = parent;
            buf.clear();
            if !ctx.package.is_empty() {
                buf.push_str(&ctx.package);
                buf.push('.');
            }
            buf.push_str(enclosing);
            if let Some(outer) = self.get_qualified_for(&buf, ctx) {
                for g in &outer.generics {
                    if self.is_type_param(g, ctx) {
                        params.insert(g.clone());
                    }
                }
            }
        }
        params
    }

    pub(crate) fn resolve(
        &self,
        name: &str,
        ctx: &Class,
        respect_external: bool,
    ) -> ResolveOutcome<'a> {
        self.resolve_with_request_mod(name, ctx, respect_external, None)
    }

    pub(crate) fn resolve_with_request_mod(
        &self,
        name: &str,
        ctx: &Class,
        respect_external: bool,
        req_mod: Option<&str>,
    ) -> ResolveOutcome<'a> {
        let ctx_mod = source_module_path(&ctx.path);
        let broken_ctx_mod = self.effective_request_module(ctx, req_mod);
        if name.contains('.') {
            if let Some(c) = self.get_qualified_for_with_request_mod(name, ctx, req_mod) {
                return self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod);
            }
            let broken = self.broken_for_qualified(name, true, broken_ctx_mod);
            if !broken.is_empty() {
                return ResolveOutcome::Broken {
                    warnings: broken,
                    qualified: Some(name.to_string()),
                };
            }
            if let Some((head, tail)) = name.split_once('.') {
                match self.resolve_with_request_mod(head, ctx, false, req_mod) {
                    ResolveOutcome::Found(outer) => {
                        let candidate = format!("{}.{tail}", outer.qualified());
                        if let Some(c) =
                            self.get_qualified_for_with_request_mod(&candidate, ctx, req_mod)
                        {
                            return self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod);
                        }
                        let broken = self.broken_for_qualified(&candidate, true, broken_ctx_mod);
                        if !broken.is_empty() {
                            return ResolveOutcome::Broken {
                                warnings: broken,
                                qualified: Some(candidate),
                            };
                        }
                    }
                    ResolveOutcome::Broken {
                        warnings,
                        qualified,
                    } => {
                        return ResolveOutcome::Broken {
                            warnings,
                            qualified: qualified.map(|q| format!("{q}.{tail}")),
                        };
                    }
                    ResolveOutcome::Ambiguous(_) | ResolveOutcome::Missing => {}
                }
                for imp in ctx
                    .imports
                    .iter()
                    .filter(|i| !i.ends_with(".*") && i.rsplit('.').next() == Some(head))
                {
                    let candidate = format!("{imp}.{tail}");
                    if let Some(c) =
                        self.get_qualified_for_with_request_mod(&candidate, ctx, req_mod)
                    {
                        return self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod);
                    }
                    let broken: Vec<String> = self
                        .broken_sources
                        .iter()
                        .filter(|b| {
                            self.broken_matches_qualified(b, &candidate, true, broken_ctx_mod)
                                || self.broken_matches_qualified(b, imp, true, broken_ctx_mod)
                        })
                        .map(|b| b.warning.clone())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    if !broken.is_empty() {
                        return ResolveOutcome::Broken {
                            warnings: broken,
                            qualified: Some(candidate),
                        };
                    }
                }
            }
        }
        let mut buf = String::new();
        let mut enclosing = ctx.name.as_str();
        loop {
            buf.clear();
            if !ctx.package.is_empty() {
                buf.push_str(&ctx.package);
                buf.push('.');
            }
            buf.push_str(enclosing);
            buf.push('.');
            buf.push_str(name);
            if let Some(c) = self.get_qualified_for_with_request_mod(&buf, ctx, req_mod) {
                return self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod);
            }
            let broken = match broken_ctx_mod {
                Some(m) => self.broken_for_qualified_in_module(&buf, m, false),
                None if ctx.is_external => Vec::new(),
                None => self.broken_for_qualified_in_module(&buf, ctx_mod, false),
            };
            if !broken.is_empty() {
                return ResolveOutcome::Broken {
                    warnings: broken,
                    qualified: Some(buf),
                };
            }
            match enclosing.rsplit_once('.') {
                Some((parent, _)) => enclosing = parent,
                None => break,
            }
        }
        // 显式导入先绑定名称；即使源码不可用，也不能改绑到通配或同包类型。
        let explicit: BTreeSet<&str> = ctx
            .imports
            .iter()
            .filter(|i| !i.ends_with(".*") && i.rsplit('.').next() == Some(name))
            .map(String::as_str)
            .collect();
        if !explicit.is_empty() {
            return if explicit.len() > 1 {
                ResolveOutcome::Ambiguous(explicit.into_iter().map(str::to_owned).collect())
            } else if let Some(w) = explicit.first() {
                if let Some(c) = self.get_qualified_for_with_request_mod(w, ctx, req_mod) {
                    self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod)
                } else {
                    let broken = self.broken_for_qualified(w, true, broken_ctx_mod);
                    if !broken.is_empty() {
                        ResolveOutcome::Broken {
                            warnings: broken,
                            qualified: Some((*w).to_string()),
                        }
                    } else {
                        ResolveOutcome::Missing
                    }
                }
            } else {
                ResolveOutcome::Missing
            };
        }
        buf.clear();
        if !ctx.package.is_empty() {
            buf.push_str(&ctx.package);
            buf.push('.');
        }
        buf.push_str(name);
        if let Some(c) = self.get_qualified_for_with_request_mod(&buf, ctx, req_mod) {
            return self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod);
        }
        let broken_same_pkg: Vec<String> = self
            .broken_sources
            .iter()
            .filter(|b| {
                let b_mod = source_module_path(&b.path);
                let scope_mod = broken_ctx_mod.unwrap_or(ctx_mod);
                (!self.has_workspace_qualified_in_module(&buf, scope_mod) || b_mod == scope_mod)
                    && self.broken_matches_qualified(b, &buf, false, broken_ctx_mod)
            })
            .map(|b| b.warning.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !broken_same_pkg.is_empty() {
            return ResolveOutcome::Broken {
                warnings: broken_same_pkg,
                qualified: Some(buf),
            };
        }
        let external = if respect_external {
            Schemas::external_name(name, ctx)
        } else {
            String::new()
        };
        let mut wildcard = BTreeSet::new();
        let mut broken_wildcard = BTreeSet::new();
        let mut broken_wildcard_qualified = None;
        for p in ctx.imports.iter().filter_map(|i| i.strip_suffix(".*")) {
            buf.clear();
            buf.push_str(p);
            buf.push('.');
            buf.push_str(name);
            let resolved_in_index = self.get_qualified_for_with_request_mod(&buf, ctx, req_mod);
            if resolved_in_index.is_some()
                || (respect_external && external != name && external == buf)
            {
                wildcard.insert(buf.clone());
            }
            for b in self.broken_sources {
                let broken_mod = source_module_path(&b.path);
                let broken_applies = match resolved_in_index {
                    Some(found) if found.is_external => {
                        self.is_relevant_workspace_module_for_external(ctx, req_mod, broken_mod)
                    }
                    Some(found) => {
                        let found_mod = source_module_path(&found.path);
                        broken_ctx_mod == Some(broken_mod)
                            || broken_mod == found_mod
                            || (broken_ctx_mod.is_some_and(|m| m != found_mod)
                                && self.is_relevant_workspace_module_for_external(
                                    ctx, req_mod, broken_mod,
                                ))
                    }
                    None => true,
                };
                if broken_applies && self.broken_matches_qualified(b, &buf, false, broken_ctx_mod) {
                    broken_wildcard.insert(b.warning.clone());
                    if broken_wildcard_qualified.is_none() {
                        broken_wildcard_qualified = Some(buf.clone());
                    }
                }
            }
        }
        if !broken_wildcard.is_empty() {
            return ResolveOutcome::Broken {
                warnings: broken_wildcard.into_iter().collect(),
                qualified: broken_wildcard_qualified,
            };
        }
        if !wildcard.is_empty() {
            return if wildcard.len() > 1 {
                ResolveOutcome::Ambiguous(wildcard)
            } else if let Some(c) = wildcard
                .first()
                .and_then(|w| self.get_qualified_for_with_request_mod(w, ctx, req_mod))
            {
                self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod)
            } else {
                ResolveOutcome::Missing
            };
        }
        // 已知外部通配 import 不能被项目其他包中的同名类抢占。
        if respect_external && external != name {
            return ResolveOutcome::Missing;
        }
        if !is_implicit_builtin_type(name) {
            let mut broken_recovery = BTreeSet::new();
            let mut broken_recovery_qualified = None;
            buf.clear();
            if !ctx.package.is_empty() {
                buf.push_str(&ctx.package);
                buf.push('.');
            }
            buf.push_str(name);
            for b in self.broken_sources {
                if self.broken_matches_qualified(b, &buf, true, broken_ctx_mod) {
                    broken_recovery.insert(b.warning.clone());
                    if broken_recovery_qualified.is_none() {
                        broken_recovery_qualified = Some(buf.clone());
                    }
                }
            }
            for p in ctx.imports.iter().filter_map(|i| i.strip_suffix(".*")) {
                buf.clear();
                buf.push_str(p);
                buf.push('.');
                buf.push_str(name);
                for b in self.broken_sources {
                    if self.broken_matches_qualified(b, &buf, true, broken_ctx_mod) {
                        broken_recovery.insert(b.warning.clone());
                        if broken_recovery_qualified.is_none() {
                            broken_recovery_qualified = Some(buf.clone());
                        }
                    }
                }
            }
            if !broken_recovery.is_empty() {
                return ResolveOutcome::Broken {
                    warnings: broken_recovery.into_iter().collect(),
                    qualified: broken_recovery_qualified,
                };
            }
            let mut broken_simple = BTreeSet::new();
            let mut broken_simple_qualified = None;
            for b in self.broken_sources {
                if b.simple_names.contains(name) {
                    broken_simple.insert(b.warning.clone());
                    if broken_simple_qualified.is_none() {
                        broken_simple_qualified = Some(if b.package.is_empty() {
                            name.to_string()
                        } else {
                            format!("{}.{name}", b.package)
                        });
                    }
                }
            }
            if !broken_simple.is_empty() {
                return ResolveOutcome::Broken {
                    warnings: broken_simple.into_iter().collect(),
                    qualified: broken_simple_qualified,
                };
            }
        }
        let Some(indices) = self.by_simple.get(name) else {
            return ResolveOutcome::Missing;
        };
        let candidates: BTreeSet<String> = indices
            .iter()
            .map(|&idx| self.qualified[idx].clone())
            .collect();
        if candidates.len() > 1 {
            ResolveOutcome::Ambiguous(candidates)
        } else if let Some(c) = candidates
            .first()
            .and_then(|w| self.get_qualified_for_with_request_mod(w, ctx, req_mod))
        {
            self.resolve_found_or_broken_with_request_mod(c, ctx, req_mod)
        } else {
            ResolveOutcome::Missing
        }
    }
}

pub(crate) fn path_in_dir(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path == dir
        || (path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'/'))
}

pub(crate) fn is_implicit_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "char"
            | "Character"
            | "Char"
            | "CharSequence"
            | "int"
            | "Integer"
            | "Int"
            | "short"
            | "Short"
            | "byte"
            | "Byte"
            | "long"
            | "Long"
            | "BigInteger"
            | "float"
            | "Float"
            | "double"
            | "Double"
            | "BigDecimal"
            | "Number"
            | "boolean"
            | "Boolean"
            | "Object"
            | "Any"
            | "void"
            | "Void"
            | "Unit"
            | "?"
            | "*"
            | "Throwable"
            | "Exception"
            | "RuntimeException"
            | "Error"
            | "Enum"
            | "Class"
            | "Comparable"
            | "Iterable"
            | "AutoCloseable"
            | "Cloneable"
            | "Serializable"
            | "List"
            | "Set"
            | "Collection"
            | "ArrayList"
            | "LinkedList"
            | "Array"
            | "Sequence"
            | "MutableList"
            | "MutableSet"
            | "Map"
            | "HashMap"
            | "LinkedHashMap"
            | "TreeMap"
            | "SortedMap"
            | "AbstractMap"
            | "ConcurrentHashMap"
            | "MutableMap"
            | "Optional"
            | "UUID"
            | "MultipartFile"
            | "File"
            | "InputStream"
            | "ResponseEntity"
            | "HttpEntity"
            | "Mono"
            | "Flux"
            | "CompletionStage"
            | "CompletableFuture"
            | "DeferredResult"
            | "Callable"
            | "Pair"
    ) || temporal_format(name).is_some()
}

pub struct Schemas<'a> {
    pub classes: &'a [Class],
    pub components: BTreeMap<String, Value>,
    pub warnings: BTreeSet<String>,
    pub notices: BTreeSet<String>,
    active: BTreeSet<String>,
    active_stack: Vec<String>,
    pub component_warnings: BTreeMap<String, BTreeSet<String>>,
    pub component_notices: BTreeMap<String, BTreeSet<String>>,
    pub op_warnings: BTreeSet<String>,
    pub op_notices: BTreeSet<String>,
    pub op_touched: BTreeSet<String>,
    types: BTreeMap<String, Type>,
    project: crate::project::ProjectContext,
    pub(crate) index: ClassIndex<'a>,
    rule_warnings: &'a [crate::rules::RuleWarning],
    request_module_stack: Vec<String>,
    validation_groups_stack: Vec<BTreeSet<String>>,
}
impl<'a> Schemas<'a> {
    pub fn new(classes: &'a [Class]) -> Self {
        Self::with_project(classes, &crate::project::ProjectContext::default())
    }
    pub fn with_project(classes: &'a [Class], project: &crate::project::ProjectContext) -> Self {
        Self::with_diagnostics(classes, project, &[], &[])
    }
    pub fn with_diagnostics(
        classes: &'a [Class],
        project: &crate::project::ProjectContext,
        broken_sources: &'a [source::BrokenSource],
        rule_warnings: &'a [crate::rules::RuleWarning],
    ) -> Self {
        Self {
            classes,
            components: BTreeMap::new(),
            warnings: BTreeSet::new(),
            notices: BTreeSet::new(),
            active: BTreeSet::new(),
            active_stack: Vec::new(),
            component_warnings: BTreeMap::new(),
            component_notices: BTreeMap::new(),
            op_warnings: BTreeSet::new(),
            op_notices: BTreeSet::new(),
            op_touched: BTreeSet::new(),
            types: BTreeMap::new(),
            project: project.clone(),
            index: ClassIndex::with_broken_and_deps(
                classes,
                broken_sources,
                project.module_deps.clone(),
            ),
            rule_warnings,
            request_module_stack: Vec::new(),
            validation_groups_stack: Vec::new(),
        }
    }
    pub fn push_validation_groups(&mut self, groups: BTreeSet<String>) {
        self.validation_groups_stack.push(groups);
    }
    pub fn pop_validation_groups(&mut self) {
        self.validation_groups_stack.pop();
    }
    fn active_validation_groups(&self) -> Option<&BTreeSet<String>> {
        self.validation_groups_stack
            .last()
            .filter(|g| !g.is_empty())
    }
    fn effective_request_module<'b>(&'b self, ctx: &'b Class) -> Option<&'b str> {
        if !ctx.is_external {
            Some(source_module_path(&ctx.path))
        } else {
            self.request_module_stack.last().map(String::as_str)
        }
    }
    fn warn_model_rules(&mut self, class: &Class) {
        if class.is_external || class.path.is_empty() {
            return;
        }
        let msgs: Vec<String> = self
            .rule_warnings
            .iter()
            .filter(|rw| {
                !rw.dir.is_empty()
                    && !rw.message.contains("class.prefix.path")
                    && path_in_dir(&class.path, &rw.dir)
            })
            .map(|rw| rw.message.clone())
            .collect();
        for msg in msgs {
            self.warn(msg);
        }
    }
    pub fn begin_operation(&mut self) {
        self.op_warnings.clear();
        self.op_notices.clear();
        self.op_touched.clear();
        self.request_module_stack.clear();
    }
    pub fn begin_operation_for(&mut self, controller: &Class) {
        self.begin_operation();
        if !controller.is_external {
            self.request_module_stack
                .push(source_module_path(&controller.path).to_string());
        }
    }
    pub fn warn(&mut self, msg: String) {
        self.warnings.insert(msg.clone());
        if let Some(key) = self.active_stack.last() {
            self.component_warnings
                .entry(key.clone())
                .or_default()
                .insert(msg);
        } else {
            self.op_warnings.insert(msg);
        }
    }
    pub fn notice(&mut self, msg: String) {
        self.notices.insert(msg.clone());
        if let Some(key) = self.active_stack.last() {
            self.component_notices
                .entry(key.clone())
                .or_default()
                .insert(msg);
        } else {
            self.op_notices.insert(msg);
        }
    }
    pub fn resolve(&mut self, name: &str, ctx: &Class) -> Option<&'a Class> {
        let req_mod = self.effective_request_module(ctx).map(str::to_owned);
        match self
            .index
            .resolve_with_request_mod(name, ctx, true, req_mod.as_deref())
        {
            ResolveOutcome::Found(c) => Some(c),
            ResolveOutcome::Ambiguous(candidates) => {
                self.warn(ambiguous_type_warning(name, ctx, candidates));
                None
            }
            ResolveOutcome::Broken { warnings, .. } => {
                for w in warnings {
                    self.warn(w);
                }
                None
            }
            ResolveOutcome::Missing => None,
        }
    }
    pub(crate) fn resolve_type(&mut self, ty: &Type, ctx: &Class) -> Option<&'a Class> {
        if ty.is_type_var {
            return None;
        }
        match &ty.origin {
            TypeOrigin::Workspace(module) => self.index.get_qualified_in_module(&ty.name, module),
            TypeOrigin::External(_) => self
                .index
                .by_qualified
                .get(&ty.name)?
                .iter()
                .map(|&idx| &self.classes[idx])
                .find(|c| c.is_external),
            TypeOrigin::Unbound => self.resolve(&ty.name, ctx),
        }
    }
    fn canonical(&mut self, ty: &Type, ctx: &Class) -> Type {
        let req_mod = self.effective_request_module(ctx).map(str::to_owned);
        let (name, origin) = if ty.is_type_var || ty.origin != TypeOrigin::Unbound {
            (ty.name.clone(), ty.origin.clone())
        } else {
            match self
                .index
                .resolve_with_request_mod(&ty.name, ctx, true, req_mod.as_deref())
            {
                ResolveOutcome::Found(c) => {
                    (c.qualified(), TypeOrigin::resolved(c, req_mod.as_deref()))
                }
                ResolveOutcome::Ambiguous(candidates) => {
                    self.warn(ambiguous_type_warning(&ty.name, ctx, candidates));
                    (Self::external_name(&ty.name, ctx), TypeOrigin::Unbound)
                }
                ResolveOutcome::Broken {
                    warnings,
                    qualified,
                } => {
                    for w in warnings {
                        self.warn(w);
                    }
                    (
                        qualified.unwrap_or_else(|| Self::external_name(&ty.name, ctx)),
                        TypeOrigin::Unbound,
                    )
                }
                ResolveOutcome::Missing => {
                    (Self::external_name(&ty.name, ctx), TypeOrigin::Unbound)
                }
            }
        };
        Type {
            name,
            origin,
            args: ty.args.iter().map(|t| self.canonical(t, ctx)).collect(),
            ..ty.clone()
        }
    }
    pub(crate) fn external_name(name: &str, ctx: &Class) -> String {
        if let Some((head, tail)) = name.split_once('.') {
            if let Some(import) = ctx
                .imports
                .iter()
                .find(|i| !i.ends_with(".*") && i.rsplit('.').next() == Some(head))
            {
                return format!("{import}.{tail}");
            }
            return name.into();
        }
        if let Some(import) = ctx
            .imports
            .iter()
            .find(|i| i.rsplit('.').next() == Some(name))
        {
            return import.clone();
        }
        for full in [
            "java.util.Properties",
            "java.util.Map.Entry",
            "cn.hutool.core.lang.tree.Tree",
            "org.springframework.web.servlet.mvc.method.annotation.SseEmitter",
            "org.springframework.http.codec.multipart.FilePart",
            "org.springframework.http.codec.multipart.Part",
            "jakarta.servlet.http.Part",
            "javax.servlet.http.Part",
            "org.springframework.core.io.Resource",
            "org.springframework.core.io.InputStreamResource",
            "org.springframework.core.io.ByteArrayResource",
            "org.springframework.core.io.FileSystemResource",
            "org.springframework.core.io.PathResource",
            "org.springframework.core.io.UrlResource",
            "org.springframework.data.util.Pair",
            "cn.hutool.core.lang.Dict",
            "cn.hutool.json.JSONObject",
            "cn.hutool.json.JSONArray",
            "com.alibaba.fastjson.JSONObject",
            "com.alibaba.fastjson.JSONArray",
            "com.alibaba.fastjson2.JSONObject",
            "com.alibaba.fastjson2.JSONArray",
            "org.json.JSONObject",
            "org.json.JSONArray",
            "com.fasterxml.jackson.databind.JsonNode",
            "com.fasterxml.jackson.databind.node.ObjectNode",
            "com.fasterxml.jackson.databind.node.ArrayNode",
            "com.google.gson.JsonObject",
            "com.google.gson.JsonArray",
            "com.google.gson.JsonElement",
        ]
        .into_iter()
        .chain(TEMPORAL_TYPES.iter().map(|&(name, _)| name))
        {
            if full.rsplit('.').next() == Some(name)
                && ctx
                    .imports
                    .iter()
                    .any(|i| i == &format!("{}.*", full.rsplit_once('.').unwrap().0))
            {
                return full.into();
            }
        }
        name.into()
    }
    pub fn schema(&mut self, ty: &Type, ctx: &Class) -> Value {
        let mut value = self.inner(ty, ctx);
        if ty.nullable {
            if value.get("$ref").is_some() {
                value = json!({"allOf":[value],"nullable":true});
            } else {
                value["nullable"] = json!(true);
            }
        }
        value
    }
    fn inner(&mut self, ty: &Type, ctx: &Class) -> Value {
        if self.active.len() > 48 || self.components.len() > 2000 {
            self.warn("模型展开达到上限，停止递归".into());
            return json!({"type":"object","x-apifox-unresolved":ty.signature()});
        }
        if ty.array > 0 {
            let mut item = ty.clone();
            item.array -= 1;
            return json!({"type":"array","items":self.schema(&item,ctx)});
        }
        if ty.is_type_var {
            let signature = ty.signature();
            self.warn(format!(
                "无法解析类型 {signature}（{}），未推测字段",
                ctx.path
            ));
            return json!({"type":"object","description":format!("未解析类型：{signature}"),"x-apifox-unresolved":signature});
        }
        let simple = ty.simple();
        let first = ty
            .args
            .first()
            .cloned()
            .unwrap_or_else(|| Type::parse("Object"));
        if matches!(
            simple,
            "Properties"
                | "Tree"
                | "SseEmitter"
                | "FilePart"
                | "Part"
                | "Resource"
                | "InputStreamResource"
                | "ByteArrayResource"
                | "FileSystemResource"
                | "PathResource"
                | "UrlResource"
                | "Pair"
                | "Dict"
                | "JSONObject"
                | "JSONArray"
                | "JsonNode"
                | "ObjectNode"
                | "ArrayNode"
                | "JsonObject"
                | "JsonArray"
                | "JsonElement"
        ) {
            let external = self
                .resolve_type(ty, ctx)
                .map(Class::qualified)
                .unwrap_or_else(|| Self::external_name(&ty.name, ctx));
            match external.as_str() {
                "java.util.Properties" => {
                    return json!({"type":"object","additionalProperties":{},"description":"Properties 动态键值对象"});
                }
                "cn.hutool.core.lang.tree.Tree" => return self.hutool_tree(ty, ctx),
                "org.springframework.web.servlet.mvc.method.annotation.SseEmitter" => {
                    return json!({"type":"string","description":"SSE 事件流"});
                }
                "org.springframework.http.codec.multipart.FilePart"
                | "org.springframework.http.codec.multipart.Part"
                | "jakarta.servlet.http.Part"
                | "javax.servlet.http.Part" => {
                    if self.resolve_type(ty, ctx).is_none() {
                        return json!({"type":"string","format":"binary"});
                    }
                }
                "org.springframework.core.io.Resource"
                | "org.springframework.core.io.InputStreamResource"
                | "org.springframework.core.io.ByteArrayResource"
                | "org.springframework.core.io.FileSystemResource"
                | "org.springframework.core.io.PathResource"
                | "org.springframework.core.io.UrlResource" => {
                    return json!({"type":"string","format":"binary"});
                }
                "cn.hutool.core.lang.Dict"
                | "cn.hutool.json.JSONObject"
                | "com.alibaba.fastjson.JSONObject"
                | "com.alibaba.fastjson2.JSONObject"
                | "org.json.JSONObject"
                | "com.fasterxml.jackson.databind.node.ObjectNode"
                | "com.google.gson.JsonObject" => {
                    self.notice(format!(
                        "{simple} 为动态 JSON 对象，未确定的键按 additionalProperties 保留（{}）",
                        ctx.path
                    ));
                    return json!({"type":"object","additionalProperties":{}});
                }
                "cn.hutool.json.JSONArray"
                | "com.alibaba.fastjson.JSONArray"
                | "com.alibaba.fastjson2.JSONArray"
                | "org.json.JSONArray"
                | "com.fasterxml.jackson.databind.node.ArrayNode"
                | "com.google.gson.JsonArray" => {
                    self.notice(format!(
                        "{simple} 为动态 JSON 数组，元素结构保持开放（{}）",
                        ctx.path
                    ));
                    return json!({"type":"array","items":{}});
                }
                "com.fasterxml.jackson.databind.JsonNode" | "com.google.gson.JsonElement" => {
                    self.notice(format!(
                        "{simple} 为任意 JSON 值，结构保持开放（{}）",
                        ctx.path
                    ));
                    return json!({});
                }
                "org.springframework.data.util.Pair" => {
                    let first_ty = ty
                        .args
                        .first()
                        .cloned()
                        .unwrap_or_else(|| Type::parse("Object"));
                    let second_ty = ty
                        .args
                        .get(1)
                        .cloned()
                        .unwrap_or_else(|| Type::parse("Object"));
                    let first_schema = self.schema(&first_ty, ctx);
                    let second_schema = self.schema(&second_ty, ctx);
                    return json!({
                        "type": "object",
                        "properties": {
                            "first": first_schema,
                            "second": second_schema
                        },
                        "x-apifox-orders": ["first", "second"]
                    });
                }
                _ => (),
            }
        }
        if (ty.name == "Map.Entry"
            || ty.name == "java.util.Map.Entry"
            || (simple == "Entry" && Self::external_name(&ty.name, ctx) == "java.util.Map.Entry"))
            && self.resolve_type(ty, ctx).is_none()
        {
            return json!({
                "type": "object",
                "additionalProperties": self.schema(
                    ty.args.get(1).unwrap_or(&Type::parse("Object")),
                    ctx
                )
            });
        }
        match simple {
            "ResponseEntity" | "HttpEntity" | "Optional" | "Mono" | "CompletionStage"
            | "CompletableFuture" | "DeferredResult" | "Callable" => {
                return self.schema(&first, ctx);
            }
            "List" | "Set" | "Collection" | "Iterable" | "ArrayList" | "LinkedList" | "HashSet"
            | "LinkedHashSet" | "TreeSet" | "Array" | "Flux" | "Sequence" | "MutableList"
            | "MutableSet" => {
                return json!({"type":"array","items":self.schema(&first,ctx)});
            }
            "Map" | "HashMap" | "LinkedHashMap" | "TreeMap" | "SortedMap" | "AbstractMap"
            | "ConcurrentHashMap" | "MutableMap" => {
                return json!({"type":"object","additionalProperties":self.schema(ty.args.get(1).unwrap_or(&Type::parse("Object")),ctx)});
            }
            "String" | "char" | "Character" | "Char" | "CharSequence" => {
                return json!({"type":"string"});
            }
            "int" | "Integer" | "Int" | "short" | "Short" | "byte" | "Byte" => {
                return json!({"type":"integer","format":"int32"});
            }
            "long" | "Long" | "BigInteger" => return json!({"type":"integer","format":"int64"}),
            "float" | "Float" => return json!({"type":"number","format":"float"}),
            "double" | "Double" | "BigDecimal" | "Number" => {
                return json!({"type":"number","format":"double"});
            }
            "boolean" | "Boolean" => return json!({"type":"boolean"}),
            "UUID" => return json!({"type":"string","format":"uuid"}),
            "MultipartFile" | "File" | "InputStream" => {
                return json!({"type":"string","format":"binary"});
            }
            "Object" | "Any" | "?" | "*" => return json!({}),
            "void" | "Void" | "Unit" | "" => {
                return json!({"type":"object"});
            }
            _ => (),
        }
        let class = self.resolve_type(ty, ctx);
        let name = class
            .map(Class::qualified)
            .unwrap_or_else(|| Self::external_name(&ty.name, ctx));
        if (class.is_none() || name.contains('.'))
            && let Some(format) = temporal_format(&name)
        {
            let mut schema = json!({"type":"string"});
            if !format.is_empty() {
                schema["format"] = json!(format);
            }
            return schema;
        }
        let Some(class) = class else {
            let signature = ty.signature();
            let reason = if is_platform_type(&name) {
                format!("平台类型 {name} 的 JSON 结构取决于序列化方式，未展开字段")
            } else {
                "未推测字段".into()
            };
            self.warn(format!(
                "无法解析类型 {signature}（{}），{reason}",
                ctx.path
            ));
            return json!({"type":"object","description":format!("未解析类型：{signature}"),"x-apifox-unresolved":signature});
        };
        let req_mod = match &ty.origin {
            TypeOrigin::External(module) => Some(module.clone()),
            _ => self.effective_request_module(ctx).map(str::to_owned),
        };
        let resolved = Type {
            name,
            origin: TypeOrigin::resolved(class, req_mod.as_deref()),
            is_type_var: false,
            args: ty.args.iter().map(|t| self.canonical(t, ctx)).collect(),
            ..ty.clone()
        };
        let mut signature = resolved.cache_signature();
        if let Some(groups) = self.active_validation_groups() {
            let joined = groups.iter().cloned().collect::<Vec<_>>().join(",");
            signature.push_str("|grp:");
            signature.push_str(&joined);
        }
        // 完整签名只作内部标识；导出时统一映射为可读模型名。
        let key = component_key(&signature);
        self.types.insert(key.clone(), resolved.clone());
        self.op_touched.insert(key.clone());
        if !self.components.contains_key(&key) && !self.active.contains(&key) {
            self.active.insert(key.clone());
            self.active_stack.push(key.clone());
            if let Some(rm) = req_mod {
                self.request_module_stack.push(rm);
            } else {
                self.request_module_stack.push(String::new());
            }
            self.warn_model_rules(class);
            let bindings: BTreeMap<_, _> = class
                .generics
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let actual = resolved.args.get(i).cloned().unwrap_or_else(|| {
                        self.notice(format!(
                            "{} 未指定泛型参数 {name}，对应字段保留为开放结构（{}）",
                            class.name, class.path
                        ));
                        Type::parse("Object")
                    });
                    (name.clone(), actual)
                })
                .collect();
            let shape = if !class.variants.is_empty() {
                self.enum_schema(class)
            } else {
                let mut properties = serde_json::Map::new();
                let mut required = Vec::new();
                let mut additional = None;
                self.fields(
                    class,
                    &bindings,
                    &mut properties,
                    &mut required,
                    &mut additional,
                    &mut BTreeSet::new(),
                );
                let mut v = json!({"type":"object","properties":properties});
                v["x-apifox-orders"] = json!(
                    v["properties"]
                        .as_object()
                        .map(|p| p.keys().cloned().collect::<Vec<_>>())
                        .unwrap_or_default()
                );
                if let Some(schema) = additional {
                    v["additionalProperties"] = schema;
                }
                if !required.is_empty() {
                    v["required"] = json!(required);
                }
                v
            };
            let mut shape = shape;
            shape["description"] = json!(crate::documentation::model_description(class));
            if let Some(title) = crate::documentation::model_title(class) {
                shape["title"] = json!(title);
            }
            if crate::documentation::model_deprecated(class) {
                shape["deprecated"] = json!(true);
            }
            self.components.insert(key.clone(), shape);
            self.request_module_stack.pop();
            self.active_stack.pop();
            self.active.remove(&key);
        }
        json!({"$ref":format!("#/components/schemas/{key}")})
    }

    fn enum_schema(&mut self, class: &Class) -> Value {
        if class.enum_items.is_empty() {
            return json!({"type":"string","enum":class.variants});
        }
        let enabled = |annotations: &[crate::source::Annotation]| {
            annotation(annotations, "JsonValue")
                .is_some_and(|ann| ann.value("value").as_deref() != Some("false"))
        };
        let mut raw_targets: Vec<(Option<EnumReturnExpr>, &str, Option<&str>)> = class
            .fields
            .iter()
            .filter(|field| enabled(&field.annotations))
            .map(|field| {
                (
                    Some(EnumReturnExpr::Field(field.name.clone())),
                    field.ty.as_str(),
                    None,
                )
            })
            .chain(
                class
                    .methods
                    .iter()
                    .filter(|method| enabled(&method.annotations))
                    .map(|method| {
                        (
                            resolve_enum_method_expr(class, method),
                            method.ty.as_str(),
                            Some(method.name.as_str()),
                        )
                    }),
            )
            .collect();

        // 若同时在字段与同名 getter 上标注 @JsonValue，按同一目标去重。
        let mut targets: Vec<(Option<EnumReturnExpr>, &str, Option<&str>)> = Vec::new();
        for item in raw_targets.drain(..) {
            if let Some(expr) = &item.0
                && targets
                    .iter()
                    .any(|(existing, _, _)| existing.as_ref() == Some(expr))
            {
                continue;
            }
            targets.push(item);
        }

        let mut used_val_idx = None;
        let mut resolved_ok = false;
        let mut out_type = json!("string");
        let mut out_format: Option<&'static str> = None;
        let mut values = Vec::new();

        if targets.len() == 1 {
            let (expr_opt, raw_ty, method_name) = &targets[0];
            match expr_opt {
                Some(EnumReturnExpr::Name) => {
                    resolved_ok = true;
                    out_type = json!("string");
                    values = class
                        .enum_items
                        .iter()
                        .map(|item| json!(item.name))
                        .collect();
                }
                Some(EnumReturnExpr::NameLower) => {
                    resolved_ok = true;
                    out_type = json!("string");
                    values = class
                        .enum_items
                        .iter()
                        .map(|item| json!(item.name.to_ascii_lowercase()))
                        .collect();
                }
                Some(EnumReturnExpr::NameUpper) => {
                    resolved_ok = true;
                    out_type = json!("string");
                    values = class
                        .enum_items
                        .iter()
                        .map(|item| json!(item.name.to_ascii_uppercase()))
                        .collect();
                }
                Some(EnumReturnExpr::Ordinal) => {
                    resolved_ok = true;
                    out_type = json!("integer");
                    out_format = Some("int32");
                    values = (0..class.enum_items.len()).map(|idx| json!(idx)).collect();
                }
                Some(EnumReturnExpr::Field(field_name)) => {
                    let ty = Type::parse(raw_ty);
                    if let Some((tname, fmt)) = primitive_enum_schema_type(ty.simple()) {
                        let ctors = enum_constructors_for(class);
                        let mut extracted = Vec::with_capacity(class.enum_items.len());
                        let mut common_idx: Option<Option<usize>> = None;
                        let mut ok = !ctors.is_empty();
                        for item in &class.enum_items {
                            if !ok {
                                break;
                            }
                            let mut matches = ctors.iter().filter(|c| c.arity == item.args.len());
                            let (Some(ctor), None) = (matches.next(), matches.next()) else {
                                ok = false;
                                break;
                            };
                            let parsed = if let Some(&idx) = ctor.bindings.get(field_name) {
                                if item.arg_literals.get(idx).copied() != Some(true) {
                                    None
                                } else {
                                    let is_str =
                                        item.arg_strings.get(idx).copied().unwrap_or(false);
                                    common_idx = Some(match common_idx {
                                        None => Some(idx),
                                        Some(prev) if prev == Some(idx) => Some(idx),
                                        _ => None,
                                    });
                                    parse_enum_literal(tname, &item.args[idx], is_str)
                                }
                            } else if let Some((raw, is_str)) = ctor.const_bindings.get(field_name)
                            {
                                common_idx = Some(None);
                                parse_enum_literal(tname, raw, *is_str)
                            } else {
                                None
                            };
                            if let Some(v) = parsed {
                                extracted.push(v);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if ok && !extracted.is_empty() {
                            resolved_ok = true;
                            used_val_idx = common_idx.flatten();
                            out_type = json!(tname);
                            out_format = fmt;
                            values = extracted;
                        }
                    }
                }
                Some(EnumReturnExpr::Method(_)) | None => {
                    if let Some(mname) = method_name {
                        let ty = Type::parse(raw_ty);
                        if let Some((tname, fmt)) = primitive_enum_schema_type(ty.simple()) {
                            let mut extracted = Vec::with_capacity(class.enum_items.len());
                            let mut ok = true;
                            for item in &class.enum_items {
                                let Some((raw, is_str)) = item.method_returns.get(*mname) else {
                                    ok = false;
                                    break;
                                };
                                let Some(v) = parse_enum_literal(tname, raw, *is_str) else {
                                    ok = false;
                                    break;
                                };
                                extracted.push(v);
                            }
                            if ok && !extracted.is_empty() {
                                resolved_ok = true;
                                out_type = json!(tname);
                                out_format = fmt;
                                values = extracted;
                            }
                        }
                    }
                }
            }
        }

        if !targets.is_empty() && !resolved_ok {
            let suffix = if class.path.is_empty() {
                String::new()
            } else {
                format!("（{}）", class.path)
            };
            self.warn(format!(
                "无法可靠解析 {} 的 @JsonValue 构造参数绑定或枚举值{suffix}",
                class.qualified()
            ));
            return json!({"x-apifox-unresolved":true});
        }
        if !resolved_ok {
            values = class
                .enum_items
                .iter()
                .map(|item| {
                    let custom = [("JsonProperty", "value"), ("SerializedName", "value")]
                        .into_iter()
                        .find_map(|(a, k)| {
                            annotation(&item.annotations, a).and_then(|a| a.text(k))
                        });
                    json!(custom.unwrap_or_else(|| item.name.clone()))
                })
                .collect();
        }

        let descriptions: Vec<Option<String>> = class
            .enum_items
            .iter()
            .map(|item| {
                crate::documentation::text(
                    &item.annotations,
                    &[("Schema", "description"), ("ApiModelProperty", "value")],
                )
                .or_else(|| source::nonempty(&source::summary(&item.doc)))
                .or_else(|| {
                    item.args
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| Some(*i) != used_val_idx)
                        .filter(|(i, s)| {
                            item.arg_strings.get(*i).copied().unwrap_or(false)
                                && !s.trim().is_empty()
                        })
                        .map(|(_, s)| s.trim().to_string())
                        .next_back()
                })
            })
            .collect();

        let mut obj = json!({"type": out_type, "enum": values});
        if let Some(fmt) = out_format {
            obj["format"] = json!(fmt);
        }
        let has_meta = used_val_idx.is_some()
            || descriptions.iter().any(Option::is_some)
            || values
                .iter()
                .zip(&class.enum_items)
                .any(|(v, item)| v.as_str() != Some(item.name.as_str()));
        if has_meta {
            let entries: Vec<Value> = class
                .enum_items
                .iter()
                .zip(values.iter())
                .zip(descriptions.iter())
                .map(|((item, val), desc)| {
                    json!({
                        "value": val,
                        "name": item.name,
                        "description": desc.as_deref().unwrap_or("")
                    })
                })
                .collect();
            obj["x-apifox-enum"] = json!(entries);
        }
        obj
    }

    fn hutool_tree(&mut self, ty: &Type, ctx: &Class) -> Value {
        let mut resolved = self.canonical(ty, ctx);
        resolved.name = "cn.hutool.core.lang.tree.Tree".into();
        let key = component_key(&resolved.cache_signature());
        self.types.insert(key.clone(), resolved.clone());
        self.op_touched.insert(key.clone());
        if !self.components.contains_key(&key) && !self.active.contains(&key) {
            self.active.insert(key.clone());
            self.active_stack.push(key.clone());
            for w in self.project.broken_tree_warnings.clone() {
                self.warn(w);
            }
            let id = resolved
                .args
                .first()
                .cloned()
                .unwrap_or_else(|| Type::parse("Object"));
            let mut fields = serde_json::Map::new();
            for field in ["id", "parentId", "name", "weight", "children"] {
                if let Some(name) = self.project.tree_keys.get(field).cloned() {
                    let shape = match field {
                        "id" | "parentId" => self.schema(&id, ctx),
                        "name" => json!({"type":"string"}),
                        "children" => {
                            json!({"type":"array","items":{"$ref":format!("#/components/schemas/{key}")}})
                        }
                        _ => json!({}),
                    };
                    fields.insert(name, shape);
                }
            }
            let order: Vec<_> = fields.keys().cloned().collect();
            self.components.insert(key.clone(),json!({"type":"object","properties":fields,"additionalProperties":{},"x-apifox-orders":order,"description":"Hutool Tree 节点，字段名按库默认值和项目全局默认配置解析，动态扩展字段保持开放"}));
            self.notice("Hutool Tree 按 5.8.x 默认结构及项目全局字面量配置生成；局部定制字段和动态扩展字段需核对".into());
            self.active_stack.pop();
            self.active.remove(&key);
        }
        json!({"$ref":format!("#/components/schemas/{key}")})
    }
    fn fields(
        &mut self,
        class: &Class,
        bindings: &BTreeMap<String, Type>,
        props: &mut serde_json::Map<String, Value>,
        required: &mut Vec<String>,
        additional: &mut Option<Value>,
        seen: &mut BTreeSet<String>,
    ) {
        if !seen.insert(class.qualified()) {
            return;
        }
        self.warn_model_rules(class);
        for base in &class.bases {
            let ty = Type::parse(base).substitute_in_scope(bindings, class, &self.index);
            if matches!(
                ty.simple(),
                "Serializable"
                    | "Comparable"
                    | "Cloneable"
                    | "AutoCloseable"
                    | "Object"
                    | "Any"
                    | "Enum"
            ) {
                continue;
            }
            if matches!(
                ty.simple(),
                "Map"
                    | "HashMap"
                    | "LinkedHashMap"
                    | "TreeMap"
                    | "SortedMap"
                    | "AbstractMap"
                    | "ConcurrentHashMap"
            ) {
                let value = ty
                    .args
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| Type::parse("Object"));
                *additional = Some(self.schema(&value, class));
                self.notice(format!("{} 继承 Map，动态字段按 additionalProperties 保留，声明中未确定的键不会推测（{}）", class.name, class.path));
            } else if let Some(parent) = self.resolve_type(&ty, class) {
                let canonical = self.canonical(&ty, class);
                let b: BTreeMap<String, Type> = parent
                    .generics
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        let actual = canonical.args.get(i).cloned().unwrap_or_else(|| {
                            self.notice(format!(
                                "{} 未指定泛型参数 {name}，对应字段保留为开放结构（{}）",
                                parent.name, parent.path
                            ));
                            Type::parse("Object")
                        });
                        (name.clone(), actual)
                    })
                    .collect();
                let pushed = if !class.is_external && parent.is_external {
                    self.request_module_stack
                        .push(source_module_path(&class.path).to_string());
                    true
                } else {
                    false
                };
                self.fields(parent, &b, props, required, additional, seen);
                if pushed {
                    self.request_module_stack.pop();
                }
            } else {
                self.warn(format!("无法解析父类型 {base}（{}）", class.path));
            }
        }
        let ignored_props: BTreeSet<String> =
            annotation(&class.annotations, "JsonIgnoreProperties")
                .map(|a| a.values("value").into_iter().collect())
                .unwrap_or_default();
        let naming_strategy = annotation(&class.annotations, "JsonNaming")
            .and_then(|a| a.value("value"))
            .unwrap_or_default();
        for f in &class.fields {
            if annotation(&f.annotations, "JsonIgnore")
                .is_some_and(|a| a.value("value").as_deref() != Some("false"))
                || annotation(&f.annotations, "JSONField")
                    .and_then(|a| a.value("serialize"))
                    .as_deref()
                    == Some("false")
                || annotation(&f.annotations, "Schema")
                    .and_then(|a| a.value("hidden"))
                    .as_deref()
                    == Some("true")
            {
                continue;
            }
            let explicit_name = [
                ("JsonProperty", "value"),
                ("JSONField", "name"),
                ("SerializedName", "value"),
                ("Schema", "name"),
            ]
            .into_iter()
            .find_map(|(a, k)| annotation(&f.annotations, a).and_then(|a| a.value(k)))
            .filter(|n| !n.is_empty());
            let name = explicit_name.unwrap_or_else(|| apply_naming(&f.name, &naming_strategy));
            if ignored_props.contains(&f.name) || ignored_props.contains(&name) {
                continue;
            }
            let ty = Type::parse(&f.ty).substitute_in_scope(bindings, class, &self.index);
            let base = self.schema(&ty, class);
            let mut schema = if base.get("$ref").is_some() {
                json!({"allOf":[base]})
            } else {
                base
            };
            decorate(&mut schema, f);
            if crate::documentation::field_deprecated(f) {
                schema["deprecated"] = json!(true);
            }
            if ["NotNull", "NotBlank", "NotEmpty"].iter().any(|name| {
                f.annotations.iter().any(|a| {
                    if a.name != *name {
                        return false;
                    }
                    let Some(active) = self.active_validation_groups() else {
                        return true;
                    };
                    let raw_groups = a.values("groups");
                    if raw_groups.is_empty() {
                        return active.contains("Default");
                    }
                    raw_groups.iter().any(|g| {
                        let simple = normalize_group_name(g);
                        simple == "Default" || active.contains(&simple)
                    })
                })
            }) || annotation(&f.annotations, "Schema").is_some_and(|a| {
                a.value("required").as_deref() == Some("true")
                    || a.value("requiredMode").as_deref() == Some("Schema.RequiredMode.REQUIRED")
            }) {
                required.push(name.clone());
            }
            props.insert(name, schema);
        }
        seen.remove(&class.qualified());
    }

    /// 同一外部类型按请求模块分别解析。导出时先假定同源类型可共享，再按
    /// 结构、诊断及引用目标逐轮拆分。分组只分不合，循环引用也能收敛。
    fn export_representatives(&self) -> BTreeMap<String, String> {
        fn clear_request_module(ty: &mut Type) {
            if let TypeOrigin::External(module) = &mut ty.origin {
                module.clear();
            }
            for arg in &mut ty.args {
                clear_request_module(arg);
            }
        }
        let mut groups = BTreeMap::<String, Vec<&String>>::new();
        for (key, ty) in &self.types {
            let mut source = ty.clone();
            clear_request_module(&mut source);
            groups
                .entry(source.cache_signature())
                .or_default()
                .push(key);
        }
        let mut candidates: Vec<_> = groups.into_values().filter(|g| g.len() > 1).collect();
        let mut representatives = BTreeMap::new();
        for group in &candidates {
            for &key in group {
                representatives.insert(key.clone(), group[0].clone());
            }
        }
        while !candidates.is_empty() {
            let mut next = Vec::new();
            let mut changed = false;
            for group in candidates {
                let mut partitions = HashMap::<_, Vec<&String>>::new();
                for key in group {
                    let mut shape = self.components[key].clone();
                    rename_refs(&mut shape, &representatives);
                    partitions
                        .entry((
                            shape,
                            self.component_warnings.get(key),
                            self.component_notices.get(key),
                        ))
                        .or_default()
                        .push(key);
                }
                changed |= partitions.len() > 1;
                for partition in partitions.into_values() {
                    for &key in &partition {
                        representatives.insert(key.clone(), partition[0].clone());
                    }
                    if partition.len() > 1 {
                        next.push(partition);
                    }
                }
            }
            if !changed {
                break;
            }
            candidates = next;
        }
        representatives.retain(|key, representative| key != representative);
        representatives
    }

    /// 导出名使用简单类名和泛型参数；冲突类型仍保持独立，不能覆盖同名 DTO。
    pub fn export_names(&self) -> BTreeMap<String, String> {
        let mut declared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for class in self.classes {
            declared
                .entry(model_name(&Type::parse(&class.qualified())))
                .or_default()
                .insert(class_cache_id(class));
        }
        let aliases = self.export_representatives();
        let unique = self
            .types
            .iter()
            .filter(|(key, _)| !aliases.contains_key(*key));
        let mut counts = BTreeMap::<String, usize>::new();
        for (_, ty) in unique.clone() {
            *counts.entry(model_name(ty)).or_default() += 1;
        }
        let mut used: BTreeSet<String> = counts.keys().chain(declared.keys()).cloned().collect();
        // 引用方仅用于隔离缓存，单一外部模型仍保留原有导出名称。
        fn declaration_id(ty: &Type) -> String {
            if matches!(ty.origin, TypeOrigin::External(_)) {
                ty.signature()
            } else {
                ty.cache_signature()
            }
        }
        fn ambiguous(ty: &Type, declared: &BTreeMap<String, BTreeSet<String>>) -> bool {
            declared
                .get(&model_name(ty))
                .is_some_and(|types| types.iter().any(|name| name != &declaration_id(ty)))
                || ty.args.iter().any(|arg| ambiguous(arg, declared))
        }
        let mut names: BTreeMap<_, _> = unique
            .map(|(key, ty)| {
                let base = model_name(ty);
                let own_class = declared
                    .get(&base)
                    .is_some_and(|types| types.len() == 1 && types.contains(&declaration_id(ty)));
                let collision = (counts[&base] > 1
                    && (!own_class || matches!(ty.origin, TypeOrigin::External(_))))
                    || ambiguous(ty, &declared);
                let name = if collision {
                    let mut candidate =
                        format!("{base}_{:016x}", signature_hash(&ty.cache_signature()));
                    while used.contains(&candidate) {
                        candidate.push('_');
                    }
                    used.insert(candidate.clone());
                    candidate
                } else {
                    base
                };
                (key.clone(), name)
            })
            .collect();
        for (alias, key) in aliases {
            names.insert(alias, names[&key].clone());
        }
        names
    }
}

/// 泛型名称与官方插件示例保持相同的可读形式，例如 R<List<User>> → RListUser。
pub fn model_name(ty: &Type) -> String {
    let base: String = ty
        .simple()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    format!(
        "{}{}{}",
        if base.is_empty() { "Model" } else { &base },
        ty.args.iter().map(model_name).collect::<String>(),
        "Array".repeat(ty.array as usize)
    )
}
fn primitive_enum_schema_type(simple: &str) -> Option<(&'static str, Option<&'static str>)> {
    match simple {
        "int" | "Integer" | "Int" | "short" | "Short" | "byte" | "Byte" => {
            Some(("integer", Some("int32")))
        }
        "long" | "Long" | "BigInteger" => Some(("integer", Some("int64"))),
        "float" | "Float" => Some(("number", Some("float"))),
        "double" | "Double" | "BigDecimal" | "Number" => Some(("number", Some("double"))),
        "boolean" | "Boolean" => Some(("boolean", None)),
        "String" | "char" | "Character" | "Char" | "CharSequence" => Some(("string", None)),
        _ => None,
    }
}

fn parse_enum_literal(tname: &str, raw: &str, is_str: bool) -> Option<Value> {
    match tname {
        "integer" if !is_str => raw.parse::<i64>().ok().map(|v| json!(v)),
        "number" if !is_str => raw.parse::<f64>().ok().map(|v| json!(v)),
        "boolean" if !is_str => raw.parse::<bool>().ok().map(|v| json!(v)),
        "string" if is_str => Some(json!(raw)),
        _ => None,
    }
}

fn resolve_enum_method_expr(
    class: &Class,
    method: &crate::source::Method,
) -> Option<EnumReturnExpr> {
    let mut expr = method.returned_enum_expr.clone()?;
    let mut visited = BTreeSet::new();
    visited.insert(method.name.clone());
    for _ in 0..4 {
        let EnumReturnExpr::Method(callee) = &expr else {
            return Some(expr);
        };
        if !visited.insert(callee.clone()) {
            return None;
        }
        let target = class
            .methods
            .iter()
            .find(|m| m.name == *callee && m.params.is_empty())?;
        expr = target.returned_enum_expr.clone()?;
    }
    None
}

fn enum_constructors_for(class: &Class) -> Vec<EnumConstructor> {
    if !class.enum_constructors.is_empty() {
        return class.enum_constructors.clone();
    }
    if has(&class.annotations, "AllArgsConstructor") {
        let mut bindings = BTreeMap::new();
        for (idx, f) in class.fields.iter().enumerate() {
            bindings.insert(f.name.clone(), idx);
        }
        return vec![EnumConstructor {
            arity: class.fields.len(),
            bindings,
            const_bindings: BTreeMap::new(),
        }];
    }
    if has(&class.annotations, "RequiredArgsConstructor") {
        let mut bindings = BTreeMap::new();
        let mut arity = 0usize;
        for f in &class.fields {
            if f.is_final || has(&f.annotations, "NonNull") {
                bindings.insert(f.name.clone(), arity);
                arity += 1;
            }
        }
        return vec![EnumConstructor {
            arity,
            bindings,
            const_bindings: BTreeMap::new(),
        }];
    }
    Vec::new()
}

fn signature_hash(signature: &str) -> u64 {
    // 固定算法使冲突名不依赖扫描顺序或 Rust 随机哈希种子。
    signature.bytes().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

/// 替换结构中的组件引用；普通描述、示例或业务数据里的同名文本保持原样。
pub fn rename_refs(value: &mut Value, names: &BTreeMap<String, String>) {
    match value {
        Value::Object(map) => {
            if let Some(key) = map
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|s| s.strip_prefix("#/components/schemas/"))
                && let Some(name) = names.get(key)
            {
                map.insert("$ref".into(), json!(format!("#/components/schemas/{name}")));
            }
            for child in map.values_mut() {
                rename_refs(child, names);
            }
        }
        Value::Array(items) => {
            for child in items {
                rename_refs(child, names);
            }
        }
        _ => (),
    }
}
pub fn component_key(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_string()
            } else {
                format!("_{:x}_", c as u32)
            }
        })
        .collect()
}
pub(crate) fn normalize_group_name(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_end_matches("::class.java")
        .trim_end_matches("::class")
        .trim_end_matches(".class")
        .trim();
    trimmed.rsplit('.').next().unwrap_or(trimmed).to_string()
}

pub(crate) fn extract_validation_groups(anns: &[source::Annotation]) -> BTreeSet<String> {
    let mut groups = BTreeSet::new();
    for a in anns {
        if a.name == "Validated" {
            for g in a.values("value") {
                let s = normalize_group_name(&g);
                if !s.is_empty() {
                    groups.insert(s);
                }
            }
        }
    }
    groups
}

fn format_json_pattern_example(pattern: &str) -> Option<String> {
    let p = pattern.trim();
    if p.is_empty() || p.len() > 64 {
        return None;
    }
    let bytes = p.as_bytes();
    let mut out = String::with_capacity(p.len() + 4);
    let mut i = 0;
    let mut in_quote = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' {
            if bytes.get(i + 1) == Some(&b'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if in_quote {
            let ch = p[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let rest = &p[i..];
        let matched = [
            ("yyyy", "2026"),
            ("YYYY", "2026"),
            ("yy", "26"),
            ("MM", "11"),
            ("dd", "17"),
            ("HH", "12"),
            ("hh", "12"),
            ("mm", "30"),
            ("ss", "00"),
            ("SSS", "000"),
            ("XXX", "+08:00"),
            ("XX", "+0800"),
            ("X", "+08"),
            ("Z", "+0800"),
        ]
        .into_iter()
        .find(|(tok, _)| rest.starts_with(tok));
        if let Some((tok, rep)) = matched {
            out.push_str(rep);
            i += tok.len();
        } else {
            let ch = rest.chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    (!out.is_empty()).then_some(out)
}

pub fn decorate(schema: &mut Value, f: &Field) {
    if let Some(desc) = crate::documentation::field_description(f) {
        schema["description"] = json!(desc);
    }
    if let Some(title) = source::annotation_text(&f.annotations, &[("Schema", "title")]) {
        schema["title"] = json!(title);
    }
    for (a, key, dest) in [
        ("Schema", "example", "example"),
        ("Schema", "defaultValue", "default"),
        ("Schema", "format", "format"),
        ("Pattern", "regexp", "pattern"),
        ("Min", "value", "minimum"),
        ("Max", "value", "maximum"),
        ("DecimalMin", "value", "minimum"),
        ("DecimalMax", "value", "maximum"),
    ] {
        if let Some(v) = annotation(&f.annotations, a).and_then(|a| a.value(key)) {
            if matches!(dest, "minimum" | "maximum") {
                let normalized = v
                    .trim()
                    .replace('_', "")
                    .trim_end_matches(['L', 'l', 'F', 'f', 'D', 'd'])
                    .to_string();
                if let Ok(n) = normalized.parse::<f64>()
                    && n.is_finite()
                {
                    schema[dest] = json!(n);
                }
            } else {
                schema[dest] = if matches!(dest, "default" | "example") {
                    typed_value(&v, schema)
                } else {
                    json!(v)
                };
            }
        }
    }
    if schema.get("example").is_none()
        && let Some(pattern) =
            annotation(&f.annotations, "JsonFormat").and_then(|a| a.value("pattern"))
        && let Some(example) = format_json_pattern_example(&pattern)
    {
        schema["example"] = json!(example);
    }
    if let Some(a) = annotation(&f.annotations, "Size") {
        let array = schema["type"] == "array";
        for (key, target) in [
            ("min", if array { "minItems" } else { "minLength" }),
            ("max", if array { "maxItems" } else { "maxLength" }),
        ] {
            if let Some(v) = a.value(key).and_then(|v| v.parse::<u64>().ok()) {
                schema[target] = json!(v);
            }
        }
    }
    if let Some(a) = annotation(&f.annotations, "Schema") {
        let vals = a.values("allowableValues");
        if !vals.is_empty() {
            schema["enum"] = json!(vals);
        }
        if a.value("accessMode")
            .is_some_and(|v| v.ends_with("READ_ONLY"))
        {
            schema["readOnly"] = json!(true);
        }
        if a.value("accessMode")
            .is_some_and(|v| v.ends_with("WRITE_ONLY"))
        {
            schema["writeOnly"] = json!(true);
        }
    }
    if crate::documentation::schema_deprecated(&f.annotations) {
        schema["deprecated"] = json!(true);
    }
}
pub fn typed_value(s: &str, schema: &Value) -> Value {
    match schema["type"].as_str() {
        Some("integer") => s.parse::<i64>().map(|v| json!(v)).unwrap_or(json!(s)),
        Some("number") => s.parse::<f64>().map(|v| json!(v)).unwrap_or(json!(s)),
        Some("boolean") => s.parse::<bool>().map(|v| json!(v)).unwrap_or(json!(s)),
        _ => json!(s),
    }
}

fn apply_naming(name: &str, strategy: &str) -> String {
    if strategy.contains("SnakeCaseStrategy") {
        to_delimited_case(name, '_')
    } else if strategy.contains("KebabCaseStrategy") {
        to_delimited_case(name, '-')
    } else if strategy.contains("LowerCaseStrategy") {
        name.to_lowercase()
    } else if strategy.contains("UpperCamelCaseStrategy") {
        let mut chars = name.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => String::new(),
        }
    } else {
        name.to_string()
    }
}

fn to_delimited_case(name: &str, sep: char) -> String {
    let mut out = String::new();
    let mut prev_sep = true;
    let chars: Vec<char> = name.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' || c == '-' {
            if !prev_sep && !out.is_empty() {
                out.push(sep);
                prev_sep = true;
            }
            continue;
        }
        if c.is_uppercase() {
            let prev_lower =
                i > 0 && (chars[i - 1].is_lowercase() || chars[i - 1].is_ascii_digit());
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if !out.is_empty() && !prev_sep && (prev_lower || next_lower) {
                out.push(sep);
            }
            for lc in c.to_lowercase() {
                out.push(lc);
            }
            prev_sep = false;
        } else {
            out.push(c);
            prev_sep = false;
        }
    }
    out
}

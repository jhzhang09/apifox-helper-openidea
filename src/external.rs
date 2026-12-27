//! 按需从本地 Maven / Gradle 依赖仓库解析项目缺失的外部类型（`-sources.jar` 优先，`.class` 字节码兜底）。
use crate::{
    classfile::{self, DEFAULT_MAX_ENTRY_BYTES, ZipIndex},
    openapi::Scope,
    schema::{ClassIndex, ResolveOutcome, Schemas, Type, is_platform_type, temporal_format},
    source::{self, Class, has},
};
use openidea_plugin::{Error, host};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const MAX_JAR_BYTES: u64 = 15 * 1024 * 1024;
const MAX_TOTAL_JAR_BYTES: usize = 32 * 1024 * 1024;
const MAX_JARS: usize = 64;
const MAX_PROBED_JARS: usize = 128;
const MAX_CLASSES: usize = 512;
const MAX_ROUNDS: usize = 6;
const MAX_POM_FILES: u32 = 200;

thread_local! {
    static FAILED_MVN_FINGERPRINTS: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

const DEFAULT_REPO_ROOTS: &[&str] = &["~/.m2/repository", "~/.gradle/caches/modules-2/files-2.1"];

#[derive(Clone, Debug, Default)]
pub struct ExternalResolution {
    pub classes: Vec<Class>,
    pub resolved_count: usize,
    pub jar_count: usize,
    pub javap_count: usize,
}

pub fn resolve_external_classes(
    project: &host::Project,
    root: &str,
    classes: &[Class],
    scope: &Scope,
) -> ExternalResolution {
    resolve_external_classes_with_task(project, root, classes, scope, None).unwrap_or_default()
}

pub fn resolve_external_classes_with_task(
    project: &host::Project,
    root: &str,
    classes: &[Class],
    scope: &Scope,
    task: Option<&host::Task>,
) -> Result<ExternalResolution, Error> {
    resolve_external_classes_impl(project, root, classes, scope, DEFAULT_REPO_ROOTS, task)
}

pub fn resolve_external_classes_with_roots(
    project: &host::Project,
    root: &str,
    classes: &[Class],
    scope: &Scope,
    repo_roots: &[&str],
) -> ExternalResolution {
    resolve_external_classes_impl(project, root, classes, scope, repo_roots, None)
        .unwrap_or_default()
}

fn check_cancelled(task: Option<&host::Task>) -> Result<(), Error> {
    if task.is_some_and(|t| t.is_cancelled()) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn resolve_external_classes_impl(
    project: &host::Project,
    root: &str,
    classes: &[Class],
    scope: &Scope,
    repo_roots: &[&str],
    task: Option<&host::Task>,
) -> Result<ExternalResolution, Error> {
    check_cancelled(task)?;
    let mut all_classes: Vec<Class> = classes.to_vec();
    let mut known_fqns: HashSet<String> = all_classes.iter().map(Class::qualified).collect();
    let mut resolved_classes: Vec<Class> = Vec::new();
    let mut attempted_fqns: HashSet<String> = HashSet::new();

    let first_round = collect_missing_fqns(&all_classes, scope, &mut attempted_fqns);
    if first_round.all.is_empty() {
        return Ok(ExternalResolution::default());
    }

    if let Some(t) = task {
        t.report(0, None, Some("正在分析外部依赖类型..."));
    }

    let active_roots: Vec<String> = repo_roots
        .iter()
        .filter(|r| host::fs::stat(r).is_ok())
        .map(|r| r.trim_end_matches(['/', '\\']).to_string())
        .collect();

    let mut deps = collect_project_deps(project, root, &active_roots, task)?;
    let mut jar_count = 0usize;

    if !active_roots.is_empty() {
        let mut cache = JarCache::new(active_roots);
        let mut pending = first_round.all;

        for _round in 0..MAX_ROUNDS {
            check_cancelled(task)?;
            if pending.is_empty() || resolved_classes.len() >= MAX_CLASSES {
                break;
            }
            let total = pending.len();
            let mut newly_added = false;
            for (i, fqn) in pending.into_iter().enumerate() {
                check_cancelled(task)?;
                if resolved_classes.len() >= MAX_CLASSES {
                    break;
                }
                if known_fqns.contains(&fqn) {
                    continue;
                }
                if let Some(t) = task
                    && (i == 0 || i % 4 == 0 || i + 1 == total)
                {
                    t.report(
                        (i + 1) as u32,
                        Some(total as u32),
                        Some(&format!("解析外部类型：{fqn}")),
                    );
                }
                let parsed = cache.resolve_fqn(&fqn, &mut deps, task)?;
                if !parsed.is_empty() {
                    for cls in parsed {
                        if known_fqns.insert(cls.qualified()) {
                            all_classes.push(cls.clone());
                            resolved_classes.push(cls);
                            newly_added = true;
                            if resolved_classes.len() >= MAX_CLASSES {
                                break;
                            }
                        }
                    }
                }
            }
            if !newly_added {
                break;
            }
            pending = collect_missing_fqns(&all_classes, scope, &mut attempted_fqns).all;
        }
        jar_count = cache.loaded_jar_count();
    }

    let mut javap_count = 0usize;
    if deps.has_pom && resolved_classes.len() < MAX_CLASSES {
        let mut javap_attempted = HashSet::new();
        let remaining = collect_missing_fqns(&all_classes, scope, &mut javap_attempted);
        let has_explicit_missing = remaining.explicit.iter().any(|f| !known_fqns.contains(f));
        if !remaining.all.is_empty() && (jar_count == 0 || has_explicit_missing) {
            javap_count = resolve_via_mvn_javap(
                project,
                &deps,
                scope,
                &mut all_classes,
                &mut known_fqns,
                &mut resolved_classes,
                remaining.all,
                &mut javap_attempted,
                task,
            )?;
        }
    }

    Ok(ExternalResolution {
        resolved_count: resolved_classes.len(),
        classes: resolved_classes,
        jar_count,
        javap_count,
    })
}

fn is_builtin_or_jdk_type(name: &str) -> bool {
    let simple = name.rsplit('.').next().unwrap_or(name);
    matches!(
        simple,
        "byte"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "boolean"
            | "char"
            | "void"
            | "Void"
            | "Unit"
            | "Object"
            | "Any"
            | "String"
            | "CharSequence"
            | "Integer"
            | "Int"
            | "Long"
            | "Double"
            | "Float"
            | "Boolean"
            | "Short"
            | "Byte"
            | "Character"
            | "Char"
            | "BigDecimal"
            | "BigInteger"
            | "Number"
            | "List"
            | "Set"
            | "Collection"
            | "Iterable"
            | "ArrayList"
            | "LinkedList"
            | "HashSet"
            | "Map"
            | "HashMap"
            | "LinkedHashMap"
            | "TreeMap"
            | "SortedMap"
            | "ConcurrentHashMap"
            | "AbstractMap"
            | "MutableList"
            | "MutableSet"
            | "MutableMap"
            | "Sequence"
            | "Array"
            | "Optional"
            | "ResponseEntity"
            | "HttpEntity"
            | "Mono"
            | "Flux"
            | "CompletionStage"
            | "CompletableFuture"
            | "DeferredResult"
            | "Callable"
            | "MultipartFile"
            | "File"
            | "InputStream"
            | "UUID"
            | "HttpServletRequest"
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
            | "Serializable"
            | "Comparable"
            | "Cloneable"
            | "AutoCloseable"
            | "Enum"
            | "Record"
            | "?"
            | "*"
            | ""
    )
}

fn is_ignored_external_package(fqn: &str) -> bool {
    is_platform_type(fqn)
        || temporal_format(fqn).is_some()
        || [
            "reactor.core.",
            "org.reactivestreams.",
            "org.springframework.http.codec.multipart.",
            "org.springframework.web.multipart.",
            "org.springframework.web.server.",
            "org.springframework.data.util.Pair",
            "org.springframework.core.io.",
            "org.springframework.web.servlet.mvc.method.annotation.SseEmitter",
            "cn.hutool.core.lang.tree.Tree",
            "cn.hutool.core.lang.Dict",
            "cn.hutool.json.",
            "com.alibaba.fastjson.",
            "com.alibaba.fastjson2.",
            "org.json.",
            "com.fasterxml.jackson.databind.JsonNode",
            "com.fasterxml.jackson.databind.node.",
            "com.google.gson.Json",
        ]
        .iter()
        .any(|prefix| fqn.starts_with(prefix))
}

/// 源码包的通配导入不能证明某个简单名属于平台。仅用同一 JAR 中同名字段的
/// 字节码签名补全名称，保留源码注释、泛型和业务类的原始声明。
fn bind_platform_imports(source: &mut Class, binary: &Class) {
    fn bind(ty: &Type, compiled: &Type, imports: &mut Vec<String>) {
        if ty.simple() != compiled.simple() || ty.array != compiled.array {
            return;
        }
        if ty.name == ty.simple()
            && is_platform_type(&compiled.name)
            && let Some((pkg, _)) = compiled.name.rsplit_once('.')
            && imports.iter().any(|i| i.strip_suffix(".*") == Some(pkg))
            && !imports
                .iter()
                .any(|i| i.rsplit('.').next() == Some(ty.simple()))
        {
            imports.push(compiled.name.clone());
        }
        for (arg, bound) in ty.args.iter().zip(&compiled.args) {
            bind(arg, bound, imports);
        }
    }
    let fields: HashMap<_, _> = binary.fields.iter().map(|f| (&f.name, &f.ty)).collect();
    for field in &source.fields {
        if let Some(compiled) = fields.get(&field.name) {
            bind(
                &Type::parse(&field.ty),
                &Type::parse(compiled),
                &mut source.imports,
            );
        }
    }
}

struct MissingFqns {
    all: Vec<String>,
    explicit: HashSet<String>,
}

fn collect_missing_fqns(
    classes: &[Class],
    scope: &Scope,
    attempted_fqns: &mut HashSet<String>,
) -> MissingFqns {
    let index = ClassIndex::new(classes);
    let mut seen_classes = HashSet::new();
    let mut controller_ancestors = HashSet::new();
    let mut expanded_ctrl_methods = HashSet::new();
    let mut class_queue: Vec<&Class> = Vec::new();
    let mut type_queue: Vec<(Type, &Class, bool)> = Vec::new();
    let mut missing = BTreeSet::new();
    let mut explicit = HashSet::new();

    for c in classes {
        if c.is_external
            || !scope.accepts_class(c)
            || !["RestController", "Controller", "FeignClient", "Path"]
                .iter()
                .any(|a| has(&c.annotations, a))
        {
            continue;
        }
        controller_ancestors.insert(c.qualified());
        expanded_ctrl_methods.insert(c.qualified());
        if seen_classes.insert(c.qualified()) {
            class_queue.push(c);
        }
        for m in &c.methods {
            if !scope.accepts(c, m) {
                continue;
            }
            type_queue.push((Type::parse(&m.ty), c, false));
            for p in &m.params {
                type_queue.push((Type::parse(&p.ty), c, false));
            }
        }
    }

    while !class_queue.is_empty() || !type_queue.is_empty() {
        while let Some(cls) = class_queue.pop() {
            let is_ctrl = controller_ancestors.contains(&cls.qualified());
            if is_ctrl && expanded_ctrl_methods.insert(cls.qualified()) {
                for m in &cls.methods {
                    if crate::openapi::is_endpoint_method(m)
                        || crate::source::annotation(&m.annotations, "Path").is_some()
                    {
                        type_queue.push((Type::parse(&m.ty), cls, false));
                        for p in &m.params {
                            type_queue.push((Type::parse(&p.ty), cls, false));
                        }
                    }
                }
            }
            for base in &cls.bases {
                type_queue.push((Type::parse(base), cls, is_ctrl));
            }
            if is_ctrl || cls.is_interface {
                for iface in &cls.interfaces {
                    type_queue.push((Type::parse(iface), cls, is_ctrl));
                }
            }
            for f in &cls.fields {
                type_queue.push((Type::parse(&f.ty), cls, false));
            }
        }
        while let Some((ty, ctx, from_ctrl_base)) = type_queue.pop() {
            collect_type_candidates(
                &ty,
                ctx,
                from_ctrl_base,
                &index,
                &mut seen_classes,
                &mut controller_ancestors,
                &mut class_queue,
                &mut missing,
                &mut explicit,
                attempted_fqns,
            );
        }
    }

    MissingFqns {
        all: missing.into_iter().collect(),
        explicit,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_type_candidates<'a>(
    ty: &Type,
    ctx: &'a Class,
    from_ctrl_base: bool,
    index: &ClassIndex<'a>,
    seen_classes: &mut HashSet<String>,
    controller_ancestors: &mut HashSet<String>,
    class_queue: &mut Vec<&'a Class>,
    missing: &mut BTreeSet<String>,
    explicit: &mut HashSet<String>,
    attempted_fqns: &mut HashSet<String>,
) {
    for arg in &ty.args {
        collect_type_candidates(
            arg,
            ctx,
            from_ctrl_base,
            index,
            seen_classes,
            controller_ancestors,
            class_queue,
            missing,
            explicit,
            attempted_fqns,
        );
    }
    let name = ty.name.trim();
    if name.is_empty()
        || is_builtin_or_jdk_type(name)
        || ctx.generics.iter().any(|g| g == name)
        || (name.len() == 1 && name.chars().all(|c| c.is_ascii_uppercase()))
    {
        return;
    }
    if let ResolveOutcome::Found(found) = index.resolve(name, ctx, true) {
        let q = found.qualified();
        let added_ctrl = from_ctrl_base && controller_ancestors.insert(q.clone());
        if seen_classes.insert(q) || added_ctrl {
            class_queue.push(found);
        }
        return;
    }

    let ext = Schemas::external_name(name, ctx);
    if temporal_format(&ext).is_some() {
        return;
    }
    let mut candidates = Vec::new();
    let is_qualified_pkg =
        ext.contains('.') && !ext.chars().next().is_some_and(|c| c.is_ascii_uppercase());
    if is_qualified_pkg {
        candidates.push((ext, true));
    } else {
        if !ctx.package.is_empty() {
            candidates.push((format!("{}.{}", ctx.package, ext), false));
        }
        for imp in &ctx.imports {
            if let Some(pkg) = imp.strip_suffix(".*") {
                candidates.push((format!("{pkg}.{ext}"), false));
            }
        }
    }
    for (fqn, is_explicit) in candidates {
        if fqn.contains('.')
            && !is_ignored_external_package(&fqn)
            && !index.contains_qualified(&fqn)
            && attempted_fqns.insert(fqn.clone())
        {
            if is_explicit {
                explicit.insert(fqn.clone());
            }
            missing.insert(fqn);
        }
    }
}

type PomDependency = (String, String, Option<String>, Option<String>);

#[derive(Clone, Debug, Default)]
struct PomData {
    self_coord: Option<(String, String)>,
    parent: Option<(String, String, String)>,
    properties: BTreeMap<String, String>,
    managed_deps: Vec<PomDependency>,
    deps: Vec<PomDependency>,
}

#[derive(Default)]
struct ProjectDeps {
    preferred_versions: HashMap<(String, String), String>,
    declared_deps: Vec<(String, String, Option<String>)>,
    workspace_modules: HashSet<(String, String)>,
    loaded_parent_poms: HashSet<(String, String, String)>,
    has_pom: bool,
    pom_fingerprint: u64,
}

fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn extract_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim())
}

fn extract_all_blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let inner_start = start + open.len();
        let Some(end) = rest[inner_start..].find(&close) else {
            break;
        };
        out.push(&rest[inner_start..inner_start + end]);
        rest = &rest[inner_start + end + close.len()..];
    }
    out
}

fn interpolate_props(raw: &str, props: &BTreeMap<String, String>) -> String {
    let mut cur = raw.trim().to_string();
    for _ in 0..8 {
        let Some(start) = cur.find("${") else {
            break;
        };
        let Some(end) = cur[start + 2..].find('}') else {
            break;
        };
        let key = &cur[start + 2..start + 2 + end];
        let Some(val) = props.get(key) else {
            break;
        };
        cur = format!("{}{val}{}", &cur[..start], &cur[start + 2 + end + 1..]);
    }
    cur
}

fn remove_pom_blocks(xml: &mut String, block: &str) {
    let open = format!("<{block}>");
    let close = format!("</{block}>");
    while let Some(s) = xml.find(&open) {
        if let Some(rel_e) = xml[s..].find(&close) {
            xml.replace_range(s..s + rel_e + close.len(), "");
        } else {
            xml.truncate(s);
            break;
        }
    }
}

fn parse_pom(xml: &str) -> PomData {
    let mut cleaned = strip_xml_comments(xml);
    let mut data = PomData::default();
    if let Some(parent_xml) = extract_tag(&cleaned, "parent")
        && let (Some(g), Some(a), Some(v)) = (
            extract_tag(parent_xml, "groupId"),
            extract_tag(parent_xml, "artifactId"),
            extract_tag(parent_xml, "version"),
        )
    {
        data.parent = Some((g.to_string(), a.to_string(), v.to_string()));
        data.properties
            .entry("project.parent.version".into())
            .or_insert_with(|| v.to_string());
    }
    // 构建插件和报告插件的依赖不在业务源码的编译类路径上。
    for block in ["build", "reporting"] {
        remove_pom_blocks(&mut cleaned, block);
    }
    let mut top_only = cleaned.clone();
    for block in [
        "parent",
        "dependencies",
        "dependencyManagement",
        "profiles",
        "properties",
    ] {
        remove_pom_blocks(&mut top_only, block);
    }
    if let Some(ver) = extract_tag(&top_only, "version")
        && !ver.contains('<')
    {
        data.properties
            .entry("project.version".into())
            .or_insert_with(|| ver.to_string());
    } else if let Some((_, _, v)) = &data.parent {
        data.properties
            .entry("project.version".into())
            .or_insert_with(|| v.clone());
    }
    if let Some(grp) = extract_tag(&top_only, "groupId")
        && !grp.contains('<')
    {
        data.properties
            .entry("project.groupId".into())
            .or_insert_with(|| grp.to_string());
    } else if let Some((g, _, _)) = &data.parent {
        data.properties
            .entry("project.groupId".into())
            .or_insert_with(|| g.clone());
    }
    if let Some((g, _, _)) = &data.parent {
        data.properties
            .entry("project.parent.groupId".into())
            .or_insert_with(|| g.clone());
    }
    let self_group = data.properties.get("project.groupId").cloned();
    if let (Some(sg), Some(sa)) = (self_group, extract_tag(&top_only, "artifactId"))
        && !sa.contains('<')
    {
        data.self_coord = Some((sg, sa.to_string()));
    }
    if let Some(props_xml) = extract_tag(&cleaned, "properties") {
        let mut rest = props_xml;
        while let Some(open) = rest.find('<') {
            let Some(close_angle) = rest[open + 1..].find('>') else {
                break;
            };
            let tag = rest[open + 1..open + 1 + close_angle].trim();
            if tag.starts_with('/') || tag.ends_with('/') || tag.contains(' ') {
                rest = &rest[open + 1 + close_angle + 1..];
                continue;
            }
            let close_tag = format!("</{tag}>");
            let val_start = open + 1 + close_angle + 1;
            if let Some(val_end) = rest[val_start..].find(&close_tag) {
                let val = rest[val_start..val_start + val_end].trim();
                data.properties.insert(tag.to_string(), val.to_string());
                rest = &rest[val_start + val_end + close_tag.len()..];
            } else {
                rest = &rest[val_start..];
            }
        }
    }

    if let Some(dm_xml) = extract_tag(&cleaned, "dependencyManagement") {
        for dep_xml in extract_all_blocks(dm_xml, "dependency") {
            if extract_tag(dep_xml, "type") == Some("test-jar")
                || extract_tag(dep_xml, "classifier") == Some("tests")
            {
                continue;
            }
            if let (Some(g), Some(a)) = (
                extract_tag(dep_xml, "groupId"),
                extract_tag(dep_xml, "artifactId"),
            ) {
                let v = extract_tag(dep_xml, "version").map(str::to_string);
                let s = extract_tag(dep_xml, "scope").map(str::to_string);
                data.managed_deps.push((g.to_string(), a.to_string(), v, s));
            }
        }
    }

    // 移除全部 dependencyManagement 块后再提取直接 dependencies
    let mut direct_xml = cleaned.clone();
    remove_pom_blocks(&mut direct_xml, "dependencyManagement");
    for deps_block in extract_all_blocks(&direct_xml, "dependencies") {
        for dep_xml in extract_all_blocks(deps_block, "dependency") {
            if let (Some(g), Some(a)) = (
                extract_tag(dep_xml, "groupId"),
                extract_tag(dep_xml, "artifactId"),
            ) {
                let v = extract_tag(dep_xml, "version").map(str::to_string);
                if extract_tag(dep_xml, "type") == Some("test-jar")
                    || extract_tag(dep_xml, "classifier") == Some("tests")
                {
                    continue;
                }
                let scope = extract_tag(dep_xml, "scope").map(str::to_owned);
                data.deps.push((g.to_string(), a.to_string(), v, scope));
            }
        }
    }
    data
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

struct WorkspacePom {
    depth: usize,
    path: String,
    data: PomData,
}

fn load_repo_pom_cached<'a>(
    repo_roots: &[String],
    group: &str,
    artifact: &str,
    version: &str,
    cache: &'a mut HashMap<(String, String, String), Option<PomData>>,
    loaded_parent_poms: &mut HashSet<(String, String, String)>,
) -> Option<&'a PomData> {
    let key = (group.to_string(), artifact.to_string(), version.to_string());
    if !cache.contains_key(&key) {
        loaded_parent_poms.insert(key.clone());
        let parsed = read_repo_pom(repo_roots, group, artifact, version).map(|t| parse_pom(&t));
        cache.insert(key.clone(), parsed);
    }
    cache.get(&key).and_then(|opt| opt.as_ref())
}

fn collect_pom_chain(
    start_idx: usize,
    poms: &[WorkspacePom],
    workspace_by_coord: &HashMap<(String, String), usize>,
    repo_roots: &[String],
    repo_cache: &mut HashMap<(String, String, String), Option<PomData>>,
    loaded_parent_poms: &mut HashSet<(String, String, String)>,
) -> Vec<PomData> {
    let mut chain = Vec::new();
    let mut seen_ws = HashSet::new();
    let mut seen_repo = HashSet::new();
    seen_ws.insert(start_idx);
    chain.push(poms[start_idx].data.clone());
    let mut next_parent = poms[start_idx].data.parent.clone();

    for _ in 0..6 {
        let Some((pg, pa, pv)) = next_parent else {
            break;
        };
        if let Some(&ws_idx) = workspace_by_coord.get(&(pg.clone(), pa.clone()))
            && seen_ws.insert(ws_idx)
        {
            chain.push(poms[ws_idx].data.clone());
            next_parent = poms[ws_idx].data.parent.clone();
            continue;
        }
        if pv.contains("${") || !seen_repo.insert((pg.clone(), pa.clone(), pv.clone())) {
            break;
        }
        let Some(parent_pom) =
            load_repo_pom_cached(repo_roots, &pg, &pa, &pv, repo_cache, loaded_parent_poms)
                .cloned()
        else {
            break;
        };
        next_parent = parent_pom.parent.clone();
        chain.push(parent_pom);
    }

    chain.reverse();
    chain
}

#[allow(clippy::too_many_arguments)]
fn expand_bom_managed(
    group: &str,
    artifact: &str,
    version: &str,
    inherited_props: &BTreeMap<String, String>,
    repo_roots: &[String],
    repo_cache: &mut HashMap<(String, String, String), Option<PomData>>,
    loaded_parent_poms: &mut HashSet<(String, String, String)>,
    visited_boms: &mut HashSet<(String, String, String)>,
    depth: u8,
    out_managed: &mut HashMap<(String, String), String>,
) {
    if depth > 2
        || version.contains("${")
        || !visited_boms.insert((group.to_string(), artifact.to_string(), version.to_string()))
    {
        return;
    }
    let Some(bom) = load_repo_pom_cached(
        repo_roots,
        group,
        artifact,
        version,
        repo_cache,
        loaded_parent_poms,
    )
    .cloned() else {
        return;
    };
    // 展开 BOM 自身的 parent 链（先祖先再当前 BOM，子类覆盖父类属性与管理版本）
    let mut chain = vec![bom];
    let mut visited_parents = HashSet::new();
    for _ in 0..4 {
        let Some((pg, pa, pv)) = chain.last().and_then(|p| p.parent.clone()) else {
            break;
        };
        if !visited_parents.insert((pg.clone(), pa.clone(), pv.clone())) {
            break;
        }
        let Some(parent_bom) =
            load_repo_pom_cached(repo_roots, &pg, &pa, &pv, repo_cache, loaded_parent_poms)
                .cloned()
        else {
            break;
        };
        chain.push(parent_bom);
    }
    chain.reverse();

    let mut chain_props = BTreeMap::new();
    for p in &chain {
        for (k, v) in &p.properties {
            chain_props.insert(k.clone(), v.clone());
        }
    }
    let mut bom_props = inherited_props.clone();
    for (k, v) in chain_props {
        if matches!(
            k.as_str(),
            "project.version"
                | "project.groupId"
                | "project.parent.version"
                | "project.parent.groupId"
        ) {
            bom_props.insert(k, v);
        } else {
            bom_props.entry(k).or_insert(v);
        }
    }
    let mut nested_boms = Vec::new();
    for p in chain.iter().rev() {
        for (mg, ma, mv, ms) in &p.managed_deps {
            let g_res = interpolate_props(mg, &bom_props);
            let a_res = interpolate_props(ma, &bom_props);
            let Some(mv) = mv else {
                continue;
            };
            let v_res = interpolate_props(mv, &bom_props);
            if v_res.contains("${") || v_res.is_empty() {
                continue;
            }
            if ms.as_deref() == Some("import") {
                nested_boms.push((g_res, a_res, v_res));
            } else {
                out_managed.entry((g_res, a_res)).or_insert(v_res);
            }
        }
    }
    for (bg, ba, bv) in nested_boms {
        expand_bom_managed(
            &bg,
            &ba,
            &bv,
            &bom_props,
            repo_roots,
            repo_cache,
            loaded_parent_poms,
            visited_boms,
            depth + 1,
            out_managed,
        );
    }
}

struct EffectivePom {
    managed_scopes: HashMap<(String, String), String>,
    props: BTreeMap<String, String>,
    effective_managed: HashMap<(String, String), String>,
    own_managed: HashMap<(String, String), String>,
}

impl EffectivePom {
    // 先解析覆盖后的属性和依赖管理，项目图与 JAR 查找使用相同的作用域。
    fn compile_coord(&self, dep: &PomDependency) -> Option<(String, String)> {
        let (g, a, _, scope) = dep;
        let coord = (
            interpolate_props(g, &self.props),
            interpolate_props(a, &self.props),
        );
        let scope = scope.as_ref().or_else(|| self.managed_scopes.get(&coord));
        if let Some(scope) = scope
            && matches!(
                interpolate_props(scope, &self.props).as_str(),
                "test" | "runtime" | "import"
            )
        {
            return None;
        }
        Some(coord)
    }
}

fn resolve_effective_pom(
    chain: &[PomData],
    repo_roots: &[String],
    repo_cache: &mut HashMap<(String, String, String), Option<PomData>>,
    loaded_parent_poms: &mut HashSet<(String, String, String)>,
) -> EffectivePom {
    let mut effective_props = BTreeMap::new();
    for pom in chain {
        for (k, v) in &pom.properties {
            effective_props.insert(k.clone(), v.clone());
        }
    }

    let mut managed_scopes = HashMap::new();
    let mut effective_managed: HashMap<(String, String), String> = HashMap::new();
    let parent_snapshot: HashMap<(String, String), String> = if chain.len() > 1 {
        resolve_effective_pom(
            &chain[..chain.len() - 1],
            repo_roots,
            repo_cache,
            loaded_parent_poms,
        )
        .effective_managed
    } else {
        HashMap::new()
    };
    let mut visited_boms = HashSet::new();

    for pom in chain {
        let mut step_props = effective_props.clone();
        for (k, v) in &pom.properties {
            if matches!(
                k.as_str(),
                "project.version"
                    | "project.groupId"
                    | "project.parent.version"
                    | "project.parent.groupId"
            ) {
                step_props.insert(k.clone(), v.clone());
            }
        }
        let mut bom_managed = HashMap::new();
        for (mg, ma, mv, ms) in &pom.managed_deps {
            if ms.as_deref() != Some("import") {
                continue;
            }
            let g_res = interpolate_props(mg, &step_props);
            let a_res = interpolate_props(ma, &step_props);
            let Some(mv) = mv else {
                continue;
            };
            let v_res = interpolate_props(mv, &step_props);
            if !v_res.contains("${") && !v_res.is_empty() {
                expand_bom_managed(
                    &g_res,
                    &a_res,
                    &v_res,
                    &step_props,
                    repo_roots,
                    repo_cache,
                    loaded_parent_poms,
                    &mut visited_boms,
                    0,
                    &mut bom_managed,
                );
            }
        }
        for (coord, ver) in bom_managed {
            effective_managed.insert(coord, ver);
        }
        for (mg, ma, mv, ms) in &pom.managed_deps {
            if ms.as_deref() == Some("import") {
                continue;
            }
            let g_res = interpolate_props(mg, &step_props);
            let a_res = interpolate_props(ma, &step_props);
            if let Some(scope) = ms {
                managed_scopes.insert((g_res.clone(), a_res.clone()), scope.clone());
            }
            let Some(mv) = mv else {
                continue;
            };
            let v_res = interpolate_props(mv, &step_props);
            if !v_res.contains("${") && !v_res.is_empty() {
                effective_managed.insert((g_res, a_res), v_res);
            }
        }
    }

    let own_managed = effective_managed
        .iter()
        .filter(|(k, v)| parent_snapshot.get(*k) != Some(*v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    EffectivePom {
        managed_scopes,
        props: effective_props,
        effective_managed,
        own_managed,
    }
}

pub fn collect_workspace_module_deps(
    project: &host::Project,
    root: &str,
    task: Option<&host::Task>,
) -> Result<BTreeMap<String, BTreeSet<String>>, Error> {
    check_cancelled(task)?;
    let mut direct: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    // 1. Maven workspace module dependencies
    let active_roots: Vec<String> = DEFAULT_REPO_ROOTS
        .iter()
        .filter(|r| host::fs::stat(r).is_ok())
        .map(|r| r.trim_end_matches(['/', '\\']).to_string())
        .collect();
    let mut pom_paths = BTreeMap::new();
    if let Ok(files) = project.find_files("**/pom.xml", MAX_POM_FILES) {
        for path in files {
            let rel = rel_workspace_path(root, &path);
            if !source::ignored_path(&rel) {
                pom_paths.insert(rel, path);
            }
        }
    }
    if project.exists("pom.xml")? {
        pom_paths
            .entry("pom.xml".to_string())
            .or_insert_with(|| "pom.xml".to_string());
    }
    let mut raw_poms = Vec::new();
    for (rel, path) in pom_paths {
        check_cancelled(task)?;
        if let Ok(text) = project.read_file(&path) {
            let module_path = rel.strip_suffix("/pom.xml").unwrap_or("").to_string();
            let depth = rel.bytes().filter(|&b| b == b'/').count();
            raw_poms.push((depth, rel, module_path, parse_pom(&text)));
        }
    }
    raw_poms.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut poms = Vec::with_capacity(raw_poms.len());
    let mut pom_modules = Vec::with_capacity(raw_poms.len());
    for (depth, path, module_path, data) in raw_poms {
        poms.push(WorkspacePom { depth, path, data });
        pom_modules.push(module_path);
    }
    let mut workspace_parent_by_coord: HashMap<(String, String), usize> = HashMap::new();
    let mut workspace_by_coord: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (idx, pom) in poms.iter().enumerate() {
        if let Some(coord) = &pom.data.self_coord {
            workspace_parent_by_coord
                .entry(coord.clone())
                .or_insert(idx);
            workspace_by_coord
                .entry(coord.clone())
                .or_default()
                .push(idx);
        }
    }
    let mut repo_cache: HashMap<(String, String, String), Option<PomData>> = HashMap::new();
    let mut loaded_parent_poms: HashSet<(String, String, String)> = HashSet::new();
    let mut resolved_poms = Vec::with_capacity(poms.len());
    for idx in 0..poms.len() {
        let chain = collect_pom_chain(
            idx,
            &poms,
            &workspace_parent_by_coord,
            &active_roots,
            &mut repo_cache,
            &mut loaded_parent_poms,
        );
        let eff = resolve_effective_pom(
            &chain,
            &active_roots,
            &mut repo_cache,
            &mut loaded_parent_poms,
        );
        let self_ver = eff
            .props
            .get("project.version")
            .map(|v| interpolate_props(v, &eff.props))
            .filter(|s| !s.is_empty() && !s.contains("${"));
        resolved_poms.push((chain, eff, self_ver));
    }
    for idx in 0..poms.len() {
        let from_mod = &pom_modules[idx];
        let (chain, eff, _) = &resolved_poms[idx];
        for pom in chain {
            for dep in &pom.deps {
                let Some((g_res, a_res)) = eff.compile_coord(dep) else {
                    continue;
                };
                let dep_ver = dep
                    .2
                    .as_deref()
                    .map(|raw| interpolate_props(raw, &eff.props))
                    .filter(|s| !s.is_empty() && !s.contains("${"))
                    .or_else(|| {
                        eff.effective_managed
                            .get(&(g_res.clone(), a_res.clone()))
                            .cloned()
                    });
                if let Some(targets) = workspace_by_coord.get(&(g_res, a_res)) {
                    for &target_idx in targets {
                        if target_idx == idx {
                            continue;
                        }
                        let to_mod = &pom_modules[target_idx];
                        let version_matches =
                            match (dep_ver.as_deref(), resolved_poms[target_idx].2.as_deref()) {
                                (Some(dv), Some(wv)) => dv == wv,
                                _ => true,
                            };
                        if version_matches && to_mod != from_mod {
                            direct
                                .entry(from_mod.clone())
                                .or_default()
                                .insert(to_mod.clone());
                        }
                    }
                }
            }
        }
    }

    // 2. Gradle workspace module dependencies
    let mut project_dirs: HashMap<String, String> = HashMap::new();
    let mut settings_texts = Vec::new();
    for settings_file in ["settings.gradle.kts", "settings.gradle"] {
        let path = if project.exists(settings_file)? {
            settings_file.to_owned()
        } else {
            format!("{}/{settings_file}", root.trim_end_matches(['/', '\\']))
        };
        if let Ok(text) = project.read_file(&path) {
            let cleaned = strip_gradle_comments(&text);
            parse_gradle_settings_project_dirs(&cleaned, &mut project_dirs);
            settings_texts.push(cleaned);
        }
    }
    let dir_to_logical: HashMap<String, String> = project_dirs
        .iter()
        .map(|(logical, dir)| (dir.clone(), logical.clone()))
        .collect();
    let mut known_gradle_modules = BTreeSet::new();
    for cleaned in &settings_texts {
        parse_gradle_settings_includes(cleaned, &project_dirs, &mut known_gradle_modules);
    }
    let mut gradle_paths = BTreeMap::new();
    for glob in ["**/build.gradle", "**/build.gradle.kts"] {
        if let Ok(files) = project.find_files(glob, 100) {
            for path in files {
                let rel = rel_workspace_path(root, &path);
                if !source::ignored_path(&rel) {
                    gradle_paths.insert(rel, path);
                }
            }
        }
    }
    for root_gradle in ["build.gradle.kts", "build.gradle"] {
        if project.exists(root_gradle)? {
            gradle_paths
                .entry(root_gradle.to_string())
                .or_insert_with(|| root_gradle.to_string());
        }
    }
    let mut gradle_builds = Vec::new();
    for (rel, path) in gradle_paths {
        check_cancelled(task)?;
        if let Ok(text) = project.read_file(&path) {
            let module_path = rel
                .strip_suffix("/build.gradle.kts")
                .or_else(|| rel.strip_suffix("/build.gradle"))
                .unwrap_or("")
                .to_string();
            known_gradle_modules.insert(module_path.clone());
            gradle_builds.push((module_path, gradle_compile_script(&text, |_| {})));
        }
    }
    for (from_mod, cleaned) in &gradle_builds {
        collect_gradle_script_deps(
            from_mod,
            std::slice::from_ref(from_mod),
            cleaned,
            &project_dirs,
            &dir_to_logical,
            &known_gradle_modules,
            &mut direct,
        );
    }

    // 3. Transitive closure (excluding self-edges)
    let mut closed = BTreeMap::new();
    for start in direct.keys() {
        let mut visited = BTreeSet::new();
        let mut stack: Vec<String> = direct
            .get(start)
            .into_iter()
            .flatten()
            .filter(|m| *m != start)
            .cloned()
            .collect();
        while let Some(next) = stack.pop() {
            if &next != start
                && visited.insert(next.clone())
                && let Some(neighbors) = direct.get(&next)
            {
                for n in neighbors {
                    if n != start && !visited.contains(n) {
                        stack.push(n.clone());
                    }
                }
            }
        }
        if !visited.is_empty() {
            closed.insert(start.clone(), visited);
        }
    }
    Ok(closed)
}

fn rel_workspace_path(root: &str, path: &str) -> String {
    let norm_root = root.replace('\\', "/");
    let norm_root = norm_root.trim_end_matches('/');
    let norm_path = path.replace('\\', "/");
    let stripped = if !norm_root.is_empty()
        && (norm_path == norm_root
            || (norm_path.starts_with(norm_root)
                && norm_path.as_bytes().get(norm_root.len()) == Some(&b'/')))
    {
        &norm_path[norm_root.len()..]
    } else {
        norm_path.as_str()
    };
    stripped.trim_start_matches('/').to_string()
}

fn strip_gradle_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                out.push('\\');
                let ch = text[i + 1..].chars().next().unwrap();
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn read_quoted_literal(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let q = s.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let mut val = String::new();
    let mut chars = s[1..].char_indices();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            if let Some((_, esc)) = chars.next() {
                val.push(esc);
            }
            continue;
        }
        if ch == q {
            return Some((val, &s[1 + idx + ch.len_utf8()..]));
        }
        val.push(ch);
    }
    None
}

fn read_balanced_group(s: &str, open: u8, close: u8) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let ch = s[i + 1..].chars().next().unwrap();
                i += 1 + ch.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            let ch = s[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            i += 1;
            continue;
        }
        if bytes[i] == open {
            depth += 1;
            i += 1;
            continue;
        }
        if bytes[i] == close {
            depth -= 1;
            if depth == 0 {
                return Some((&s[..i], &s[i + 1..]));
            }
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

fn normalize_gradle_project_path(raw: &str) -> String {
    raw.trim()
        .trim_start_matches(':')
        .replace(':', "/")
        .trim_matches('/')
        .to_string()
}

fn parse_gradle_settings_project_dirs(cleaned: &str, out: &mut HashMap<String, String>) {
    let mut rest = cleaned;
    while let Some(pos) = rest.find("project") {
        let before = pos
            .checked_sub(1)
            .and_then(|idx| rest.as_bytes().get(idx).copied());
        if before.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') {
            rest = &rest[pos + "project".len()..];
            continue;
        }
        let after = rest[pos + "project".len()..].trim_start();
        let Some(after_paren) = after.strip_prefix('(') else {
            rest = &rest[pos + "project".len()..];
            continue;
        };
        let Some((proj_spec, after_lit)) = read_quoted_literal(after_paren) else {
            rest = &rest[pos + "project".len()..];
            continue;
        };
        let after_close = after_lit.trim_start().strip_prefix(')');
        let Some(after_dot) = after_close.and_then(|s| s.trim_start().strip_prefix(".projectDir"))
        else {
            rest = &rest[pos + "project".len()..];
            continue;
        };
        let Some(after_eq) = after_dot.trim_start().strip_prefix('=') else {
            rest = &rest[pos + "project".len()..];
            continue;
        };
        let mut rhs = after_eq.trim_start();
        if let Some(after_new) = rhs.strip_prefix("new")
            && after_new.chars().next().is_some_and(char::is_whitespace)
        {
            rhs = after_new.trim_start();
        }
        rhs = rhs.strip_prefix("java.io.").unwrap_or(rhs);
        let file_call = rhs
            .strip_prefix("file")
            .or_else(|| rhs.strip_prefix("File"))
            .map(str::trim_start)
            .and_then(|s| s.strip_prefix('('));
        if let Some(in_file) = file_call
            && let Some((args, tail)) = read_balanced_group(in_file, b'(', b')')
        {
            let mut segments = Vec::new();
            let mut scan = args;
            while let Some(q_idx) = scan.find(['"', '\'']) {
                if let Some((lit, lit_tail)) = read_quoted_literal(&scan[q_idx..]) {
                    let norm = lit.trim().trim_start_matches("./").trim_matches('/');
                    if !norm.is_empty() {
                        segments.push(norm.to_string());
                    }
                    scan = lit_tail;
                } else {
                    break;
                }
            }
            if !segments.is_empty() {
                let key = normalize_gradle_project_path(&proj_spec);
                out.insert(key, segments.join("/"));
            }
            rest = tail;
            continue;
        }
        rest = after_eq;
    }
}

fn camel_to_delimited(s: &str, delim: char) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push(delim);
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_ident_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    let prev_ok = start
        .checked_sub(1)
        .and_then(|idx| bytes.get(idx).copied())
        .is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_' && b != b'.');
    let next_ok = bytes
        .get(end)
        .copied()
        .is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_');
    prev_ok && next_ok
}

fn parse_gradle_settings_includes(
    cleaned: &str,
    project_dirs: &HashMap<String, String>,
    known_gradle_modules: &mut BTreeSet<String>,
) {
    let bytes = cleaned.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let ch = cleaned[i + 1..].chars().next().unwrap();
                i += 1 + ch.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            let ch = cleaned[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            i += 1;
            continue;
        }
        if cleaned[i..].starts_with("include") && is_ident_boundary(bytes, i, i + "include".len()) {
            let after = cleaned[i + "include".len()..].trim_start();
            let (args, tail) = if let Some(after_paren) = after.strip_prefix('(') {
                if let Some((args, tail)) = read_balanced_group(after_paren, b'(', b')') {
                    (args, tail)
                } else {
                    break;
                }
            } else {
                let end = after.find(['\n', ';']).unwrap_or(after.len());
                (&after[..end], &after[end..])
            };
            let mut scan = args;
            while let Some(q_idx) = scan.find(['"', '\'']) {
                if let Some((lit, lit_tail)) = read_quoted_literal(&scan[q_idx..]) {
                    let key = normalize_gradle_project_path(&lit);
                    // include(":api:leaf") 同时创建 :api，各级目录可独立重映射。
                    for end in key.match_indices('/').map(|(i, _)| i).chain([key.len()]) {
                        let logical = &key[..end];
                        if !logical.is_empty() {
                            known_gradle_modules.insert(
                                project_dirs
                                    .get(logical)
                                    .cloned()
                                    .unwrap_or_else(|| logical.to_owned()),
                            );
                        }
                    }
                    scan = lit_tail;
                } else {
                    break;
                }
            }
            i = bytes.len() - tail.len();
            continue;
        }
        let ch = cleaned[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
}

fn resolve_gradle_project_spec(
    raw_spec: &str,
    declaring_dir: &str,
    project_dirs: &HashMap<String, String>,
    dir_to_logical: &HashMap<String, String>,
) -> String {
    let trimmed = raw_spec.trim();
    let logical = if trimmed.starts_with(':') {
        normalize_gradle_project_path(trimmed)
    } else {
        let declaring_logical = dir_to_logical
            .get(declaring_dir)
            .map(String::as_str)
            .unwrap_or(declaring_dir);
        let rel = normalize_gradle_project_path(trimmed);
        if declaring_logical.is_empty() {
            rel
        } else if rel.is_empty() {
            declaring_logical.to_string()
        } else {
            format!("{declaring_logical}/{rel}")
        }
    };
    project_dirs.get(&logical).cloned().unwrap_or(logical)
}

fn subproject_targets(
    scope_mod: &str,
    dir_to_logical: &HashMap<String, String>,
    known_gradle_modules: &BTreeSet<String>,
) -> Vec<String> {
    let scope_logical = dir_to_logical
        .get(scope_mod)
        .map(String::as_str)
        .unwrap_or(scope_mod);
    if scope_logical.is_empty() {
        known_gradle_modules
            .iter()
            .filter(|m| !m.is_empty())
            .cloned()
            .collect()
    } else {
        let prefix = format!("{scope_logical}/");
        known_gradle_modules
            .iter()
            .filter(|m| {
                let logical = dir_to_logical
                    .get(m.as_str())
                    .map(String::as_str)
                    .unwrap_or(m.as_str());
                logical.starts_with(&prefix)
            })
            .cloned()
            .collect()
    }
}

fn allproject_targets(
    scope_mod: &str,
    dir_to_logical: &HashMap<String, String>,
    known_gradle_modules: &BTreeSet<String>,
) -> Vec<String> {
    let mut out = vec![scope_mod.to_string()];
    out.extend(subproject_targets(
        scope_mod,
        dir_to_logical,
        known_gradle_modules,
    ));
    out
}

fn gradle_module_matches_name(
    module_path: &str,
    want: &str,
    dir_to_logical: &HashMap<String, String>,
) -> bool {
    let logical = dir_to_logical
        .get(module_path)
        .map(String::as_str)
        .unwrap_or(module_path);
    logical.rsplit('/').next() == Some(want)
}

fn narrow_gradle_if_targets(
    cond: &str,
    targets: &[String],
    project_dirs: &HashMap<String, String>,
    dir_to_logical: &HashMap<String, String>,
) -> (Vec<String>, bool) {
    let mut c = cond.trim();
    while let Some(inner) = c.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        c = inner.trim();
    }
    if c.contains("&&") || c.contains("||") {
        return (targets.to_vec(), false);
    }
    let (lhs, neg, rhs) = if let Some((l, r)) = c.split_once("!=") {
        (l.trim(), true, r.trim())
    } else if let Some((l, r)) = c.split_once("==") {
        (l.trim(), false, r.trim())
    } else {
        return (targets.to_vec(), false);
    };
    let Some((lit, tail)) = read_quoted_literal(rhs) else {
        return (targets.to_vec(), false);
    };
    if !tail.trim().is_empty() {
        return (targets.to_vec(), false);
    }
    match lhs {
        "name" | "project.name" | "it.name" => (
            targets
                .iter()
                .filter(|m| gradle_module_matches_name(m, &lit, dir_to_logical) != neg)
                .cloned()
                .collect(),
            true,
        ),
        "path" | "project.path" | "it.path" => {
            let key = normalize_gradle_project_path(&lit);
            let want = project_dirs.get(&key).cloned().unwrap_or(key);
            (
                targets
                    .iter()
                    .filter(|m| (*m == &want) != neg)
                    .cloned()
                    .collect(),
                true,
            )
        }
        _ => (targets.to_vec(), false),
    }
}

fn collect_gradle_script_deps(
    scope_mod: &str,
    targets: &[String],
    cleaned: &str,
    project_dirs: &HashMap<String, String>,
    dir_to_logical: &HashMap<String, String>,
    known_gradle_modules: &BTreeSet<String>,
    direct: &mut BTreeMap<String, BTreeSet<String>>,
) {
    if targets.is_empty() {
        return;
    }
    let bytes = cleaned.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let ch = cleaned[i + 1..].chars().next().unwrap();
                i += 1 + ch.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            let ch = cleaned[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            i += 1;
            continue;
        }
        if bytes[i] == b'{' {
            if let Some((body, tail)) = read_balanced_group(&cleaned[i + 1..], b'{', b'}') {
                collect_gradle_script_deps(
                    scope_mod,
                    targets,
                    body,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                i = bytes.len() - tail.len();
                continue;
            }
            break;
        }
        if cleaned[i..].starts_with("dependencies")
            && is_ident_boundary(bytes, i, i + "dependencies".len())
        {
            let after = cleaned[i + "dependencies".len()..].trim_start();
            if let Some(after_brace) = after.strip_prefix('{')
                && let Some((deps_body, tail)) = read_balanced_group(after_brace, b'{', b'}')
            {
                collect_gradle_deps_block(
                    deps_body,
                    targets,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                i = bytes.len() - tail.len();
                continue;
            }
        }
        if cleaned[i..].starts_with("subprojects")
            && is_ident_boundary(bytes, i, i + "subprojects".len())
        {
            let after = cleaned[i + "subprojects".len()..].trim_start();
            if let Some(after_brace) = after.strip_prefix('{')
                && let Some((body, tail)) = read_balanced_group(after_brace, b'{', b'}')
            {
                let sub_targets =
                    subproject_targets(scope_mod, dir_to_logical, known_gradle_modules);
                collect_gradle_script_deps(
                    scope_mod,
                    &sub_targets,
                    body,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                i = bytes.len() - tail.len();
                continue;
            }
        }
        if cleaned[i..].starts_with("allprojects")
            && is_ident_boundary(bytes, i, i + "allprojects".len())
        {
            let after = cleaned[i + "allprojects".len()..].trim_start();
            if let Some(after_brace) = after.strip_prefix('{')
                && let Some((body, tail)) = read_balanced_group(after_brace, b'{', b'}')
            {
                let all_targets =
                    allproject_targets(scope_mod, dir_to_logical, known_gradle_modules);
                collect_gradle_script_deps(
                    scope_mod,
                    &all_targets,
                    body,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                i = bytes.len() - tail.len();
                continue;
            }
        }
        if cleaned[i..].starts_with("configure")
            && is_ident_boundary(bytes, i, i + "configure".len())
        {
            let after = cleaned[i + "configure".len()..].trim_start();
            if let Some(after_paren) = after.strip_prefix('(')
                && let Some((cfg_args, after_args)) = read_balanced_group(after_paren, b'(', b')')
                && let Some(after_brace) = after_args.trim_start().strip_prefix('{')
                && let Some((cfg_body, tail)) = read_balanced_group(after_brace, b'{', b'}')
            {
                let explicit = extract_gradle_project_refs_in_deps_block(
                    cfg_args,
                    scope_mod,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                );
                let cfg_targets: Vec<String> = if !explicit.is_empty()
                    && !cfg_args.contains("subprojects")
                    && !cfg_args.contains("allprojects")
                {
                    explicit.into_iter().collect()
                } else if cfg_args.contains("allprojects") {
                    allproject_targets(scope_mod, dir_to_logical, known_gradle_modules)
                } else {
                    subproject_targets(scope_mod, dir_to_logical, known_gradle_modules)
                };
                collect_gradle_script_deps(
                    scope_mod,
                    &cfg_targets,
                    cfg_body,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                i = bytes.len() - tail.len();
                continue;
            }
        }
        if cleaned[i..].starts_with("project") && is_ident_boundary(bytes, i, i + "project".len()) {
            let after = cleaned[i + "project".len()..].trim_start();
            if let Some(after_paren) = after.strip_prefix('(')
                && let Some((proj_args, after_args)) = read_balanced_group(after_paren, b'(', b')')
                && let Some(after_brace) = after_args.trim_start().strip_prefix('{')
                && let Some((proj_body, tail)) = read_balanced_group(after_brace, b'{', b'}')
            {
                if let Some((proj_spec, _)) = read_quoted_literal(proj_args) {
                    let target_mod = resolve_gradle_project_spec(
                        &proj_spec,
                        scope_mod,
                        project_dirs,
                        dir_to_logical,
                    );
                    collect_gradle_script_deps(
                        &target_mod,
                        std::slice::from_ref(&target_mod),
                        proj_body,
                        project_dirs,
                        dir_to_logical,
                        known_gradle_modules,
                        direct,
                    );
                }
                i = bytes.len() - tail.len();
                continue;
            }
        }
        if cleaned[i..].starts_with("if") && is_ident_boundary(bytes, i, i + "if".len()) {
            let after = cleaned[i + "if".len()..].trim_start();
            if let Some(after_paren) = after.strip_prefix('(')
                && let Some((cond, after_cond)) = read_balanced_group(after_paren, b'(', b')')
                && let Some(after_brace) = after_cond.trim_start().strip_prefix('{')
                && let Some((then_body, mut cur_tail)) =
                    read_balanced_group(after_brace, b'{', b'}')
            {
                let (narrowed, recognized) =
                    narrow_gradle_if_targets(cond, targets, project_dirs, dir_to_logical);
                collect_gradle_script_deps(
                    scope_mod,
                    &narrowed,
                    then_body,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                let mut remaining_targets: Vec<String> = if recognized {
                    targets
                        .iter()
                        .filter(|t| !narrowed.contains(t))
                        .cloned()
                        .collect()
                } else {
                    targets.to_vec()
                };
                loop {
                    let after_branch = cur_tail.trim_start();
                    let Some(after_else) = after_branch.strip_prefix("else") else {
                        break;
                    };
                    if !after_else
                        .chars()
                        .next()
                        .is_some_and(|c| c == '{' || c.is_whitespace())
                    {
                        break;
                    }
                    let after_else_ws = after_else.trim_start();
                    if let Some(after_if) = after_else_ws.strip_prefix("if")
                        && after_if
                            .chars()
                            .next()
                            .is_some_and(|c| c == '(' || c.is_whitespace())
                        && let Some(after_if_paren) = after_if.trim_start().strip_prefix('(')
                        && let Some((elif_cond, after_elif_cond)) =
                            read_balanced_group(after_if_paren, b'(', b')')
                        && let Some(after_elif_brace) =
                            after_elif_cond.trim_start().strip_prefix('{')
                        && let Some((elif_body, elif_tail)) =
                            read_balanced_group(after_elif_brace, b'{', b'}')
                    {
                        let (elif_narrowed, elif_recognized) = narrow_gradle_if_targets(
                            elif_cond,
                            &remaining_targets,
                            project_dirs,
                            dir_to_logical,
                        );
                        collect_gradle_script_deps(
                            scope_mod,
                            &elif_narrowed,
                            elif_body,
                            project_dirs,
                            dir_to_logical,
                            known_gradle_modules,
                            direct,
                        );
                        if elif_recognized {
                            remaining_targets.retain(|t| !elif_narrowed.contains(t));
                        }
                        cur_tail = elif_tail;
                        continue;
                    }
                    if let Some(after_else_brace) = after_else_ws.strip_prefix('{')
                        && let Some((else_body, else_tail)) =
                            read_balanced_group(after_else_brace, b'{', b'}')
                    {
                        collect_gradle_script_deps(
                            scope_mod,
                            &remaining_targets,
                            else_body,
                            project_dirs,
                            dir_to_logical,
                            known_gradle_modules,
                            direct,
                        );
                        cur_tail = else_tail;
                    }
                    break;
                }
                i = bytes.len() - cur_tail.len();
                continue;
            }
        }
        let ch = cleaned[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
}

fn collect_gradle_deps_block(
    deps_body: &str,
    targets: &[String],
    project_dirs: &HashMap<String, String>,
    dir_to_logical: &HashMap<String, String>,
    known_gradle_modules: &BTreeSet<String>,
    direct: &mut BTreeMap<String, BTreeSet<String>>,
) {
    if targets.is_empty() {
        return;
    }
    let bytes = deps_body.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    'deps: while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let ch = deps_body[i + 1..].chars().next().unwrap();
                i += 1 + ch.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            let ch = deps_body[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            i += 1;
            continue;
        }
        if bytes[i] == b'{' {
            if let Some((body, tail)) = read_balanced_group(&deps_body[i + 1..], b'{', b'}') {
                collect_gradle_deps_block(
                    body,
                    targets,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                i = bytes.len() - tail.len();
                continue 'deps;
            }
            break;
        }
        if deps_body[i..].starts_with("if") && is_ident_boundary(bytes, i, i + "if".len()) {
            let after = deps_body[i + "if".len()..].trim_start();
            if let Some(after_paren) = after.strip_prefix('(')
                && let Some((cond, after_cond)) = read_balanced_group(after_paren, b'(', b')')
                && let Some(after_brace) = after_cond.trim_start().strip_prefix('{')
                && let Some((then_body, mut cur_tail)) =
                    read_balanced_group(after_brace, b'{', b'}')
            {
                let (narrowed, recognized) =
                    narrow_gradle_if_targets(cond, targets, project_dirs, dir_to_logical);
                collect_gradle_deps_block(
                    then_body,
                    &narrowed,
                    project_dirs,
                    dir_to_logical,
                    known_gradle_modules,
                    direct,
                );
                let mut remaining_targets: Vec<String> = if recognized {
                    targets
                        .iter()
                        .filter(|t| !narrowed.contains(t))
                        .cloned()
                        .collect()
                } else {
                    targets.to_vec()
                };
                loop {
                    let after_branch = cur_tail.trim_start();
                    let Some(after_else) = after_branch.strip_prefix("else") else {
                        break;
                    };
                    if !after_else
                        .chars()
                        .next()
                        .is_some_and(|c| c == '{' || c.is_whitespace())
                    {
                        break;
                    }
                    let after_else_ws = after_else.trim_start();
                    if let Some(after_if) = after_else_ws.strip_prefix("if")
                        && after_if
                            .chars()
                            .next()
                            .is_some_and(|c| c == '(' || c.is_whitespace())
                        && let Some(after_if_paren) = after_if.trim_start().strip_prefix('(')
                        && let Some((elif_cond, after_elif_cond)) =
                            read_balanced_group(after_if_paren, b'(', b')')
                        && let Some(after_elif_brace) =
                            after_elif_cond.trim_start().strip_prefix('{')
                        && let Some((elif_body, elif_tail)) =
                            read_balanced_group(after_elif_brace, b'{', b'}')
                    {
                        let (elif_narrowed, elif_recognized) = narrow_gradle_if_targets(
                            elif_cond,
                            &remaining_targets,
                            project_dirs,
                            dir_to_logical,
                        );
                        collect_gradle_deps_block(
                            elif_body,
                            &elif_narrowed,
                            project_dirs,
                            dir_to_logical,
                            known_gradle_modules,
                            direct,
                        );
                        if elif_recognized {
                            remaining_targets.retain(|t| !elif_narrowed.contains(t));
                        }
                        cur_tail = elif_tail;
                        continue;
                    }
                    if let Some(after_else_brace) = after_else_ws.strip_prefix('{')
                        && let Some((else_body, else_tail)) =
                            read_balanced_group(after_else_brace, b'{', b'}')
                    {
                        collect_gradle_deps_block(
                            else_body,
                            &remaining_targets,
                            project_dirs,
                            dir_to_logical,
                            known_gradle_modules,
                            direct,
                        );
                        cur_tail = else_tail;
                    }
                    break;
                }
                i = bytes.len() - cur_tail.len();
                continue 'deps;
            }
        }
        if deps_body[i..].starts_with("project") && is_ident_boundary(bytes, i, i + "project".len())
        {
            let after = deps_body[i + "project".len()..].trim_start();
            if let Some(after_paren) = after.strip_prefix('(')
                && let Some((args, tail)) = read_balanced_group(after_paren, b'(', b')')
            {
                let mut inner = args.trim_start();
                if let Some(after_path) = inner.strip_prefix("path") {
                    let trimmed = after_path.trim_start();
                    if let Some(after_sep) = trimmed
                        .strip_prefix('=')
                        .or_else(|| trimmed.strip_prefix(':'))
                    {
                        inner = after_sep.trim_start();
                    }
                }
                if let Some((proj_spec, _)) = read_quoted_literal(inner) {
                    for from_mod in targets {
                        let resolved = resolve_gradle_project_spec(
                            &proj_spec,
                            from_mod,
                            project_dirs,
                            dir_to_logical,
                        );
                        if &resolved != from_mod {
                            direct.entry(from_mod.clone()).or_default().insert(resolved);
                        }
                    }
                }
                i = bytes.len() - tail.len();
                continue 'deps;
            }
        }
        if deps_body[i..].starts_with("projects.")
            && is_ident_boundary(bytes, i, i + "projects".len())
        {
            let tail = &deps_body[i + "projects.".len()..];
            let mut segments = Vec::new();
            let mut seg_rest = tail;
            loop {
                let end = seg_rest
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(seg_rest.len());
                if end == 0 {
                    break;
                }
                segments.push(&seg_rest[..end]);
                seg_rest = &seg_rest[end..];
                if let Some(next) = seg_rest.strip_prefix('.') {
                    seg_rest = next;
                } else {
                    break;
                }
            }
            if !segments.is_empty() {
                for len in (1..=segments.len()).rev() {
                    let slice = &segments[..len];
                    let candidates = [
                        slice.join("/"),
                        slice
                            .iter()
                            .map(|s| camel_to_delimited(s, '-'))
                            .collect::<Vec<_>>()
                            .join("/"),
                        slice
                            .iter()
                            .map(|s| camel_to_delimited(s, '_'))
                            .collect::<Vec<_>>()
                            .join("/"),
                    ];
                    if let Some(matched) = candidates.into_iter().find(|cand| {
                        project_dirs.contains_key(cand) || known_gradle_modules.contains(cand)
                    }) {
                        let resolved = project_dirs.get(&matched).cloned().unwrap_or(matched);
                        for from_mod in targets {
                            if &resolved != from_mod {
                                direct
                                    .entry(from_mod.clone())
                                    .or_default()
                                    .insert(resolved.clone());
                            }
                        }
                        break;
                    }
                }
            }
            i = bytes.len() - seg_rest.len();
            continue 'deps;
        }
        let ch = deps_body[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
}

fn extract_gradle_project_refs_in_deps_block(
    deps_body: &str,
    declaring_dir: &str,
    project_dirs: &HashMap<String, String>,
    dir_to_logical: &HashMap<String, String>,
    known_gradle_modules: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut tmp = BTreeMap::new();
    let targets = [declaring_dir.to_string()];
    collect_gradle_deps_block(
        deps_body,
        &targets,
        project_dirs,
        dir_to_logical,
        known_gradle_modules,
        &mut tmp,
    );
    tmp.remove(declaring_dir).unwrap_or_default()
}

fn collect_project_deps(
    project: &host::Project,
    root: &str,
    repo_roots: &[String],
    task: Option<&host::Task>,
) -> Result<ProjectDeps, Error> {
    check_cancelled(task)?;
    let mut out = ProjectDeps::default();
    let mut poms = Vec::new();
    let mut fp = 0xcbf29ce484222325u64;
    if let Ok(mut files) = project.find_files("**/pom.xml", MAX_POM_FILES) {
        files.sort();
        for (i, path) in files.into_iter().enumerate() {
            check_cancelled(task)?;
            if let Some(t) = task
                && (i == 0 || i % 8 == 0)
            {
                t.report(0, None, Some("正在读取 Maven POM 配置..."));
            }
            let rel = rel_workspace_path(root, &path);
            if !source::ignored_path(&rel)
                && let Ok(text) = project.read_file(&path)
            {
                out.has_pom = true;
                fp = fnv1a_update(fp, rel.as_bytes());
                fp = fnv1a_update(fp, &[0]);
                fp = fnv1a_update(fp, text.as_bytes());
                let data = parse_pom(&text);
                if let Some(coord) = &data.self_coord {
                    out.workspace_modules.insert(coord.clone());
                }
                let depth = rel.bytes().filter(|&b| b == b'/').count();
                poms.push(WorkspacePom {
                    depth,
                    path: rel,
                    data,
                });
            }
        }
    }
    out.pom_fingerprint = fp;
    poms.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.path.cmp(&b.path)));

    let mut workspace_by_coord: HashMap<(String, String), usize> = HashMap::new();
    for (idx, pom) in poms.iter().enumerate() {
        if let Some(coord) = &pom.data.self_coord {
            workspace_by_coord.entry(coord.clone()).or_insert(idx);
        }
    }

    let mut repo_cache: HashMap<(String, String, String), Option<PomData>> = HashMap::new();
    let mut declared_map: BTreeMap<(String, String), Option<String>> = BTreeMap::new();

    for idx in 0..poms.len() {
        check_cancelled(task)?;
        if let Some(t) = task
            && (idx == 0 || idx % 4 == 0)
        {
            t.report(0, None, Some("正在解析 Maven 依赖版本..."));
        }
        let chain = collect_pom_chain(
            idx,
            &poms,
            &workspace_by_coord,
            repo_roots,
            &mut repo_cache,
            &mut out.loaded_parent_poms,
        );
        let mut eff = resolve_effective_pom(
            &chain,
            repo_roots,
            &mut repo_cache,
            &mut out.loaded_parent_poms,
        );
        // 先按本模块自身的 effective_managed 解析继承链上的直接依赖，再合并到全局首选表，
        // 避免根模块旧版本或兄弟模块覆盖污染本模块。
        for pom in &chain {
            for dep in &pom.deps {
                let Some((g_res, a_res)) = eff.compile_coord(dep) else {
                    continue;
                };
                let coord = (g_res, a_res);
                let v_res = dep
                    .2
                    .as_deref()
                    .map(|raw| interpolate_props(raw, &eff.props))
                    .filter(|s| !s.contains("${") && !s.is_empty())
                    .or_else(|| eff.effective_managed.get(&coord).cloned())
                    .or_else(|| out.preferred_versions.get(&coord).cloned());
                if let Some(ver) = &v_res {
                    out.preferred_versions.insert(coord.clone(), ver.clone());
                }
                match declared_map.get_mut(&coord) {
                    Some(slot) => {
                        if v_res.is_some() {
                            *slot = v_res;
                        }
                    }
                    None => {
                        declared_map.insert(coord, v_res);
                    }
                }
            }
        }
        for (coord, ver) in eff.effective_managed.drain() {
            out.preferred_versions.entry(coord).or_insert(ver);
        }
        for (coord, ver) in eff.own_managed.drain() {
            out.preferred_versions.insert(coord, ver);
        }
    }
    for ((g, a), v) in declared_map {
        out.declared_deps.push((g, a, v));
    }

    collect_gradle_deps(project, root, &mut out, task)?;
    Ok(out)
}

fn collect_gradle_deps(
    project: &host::Project,
    root: &str,
    out: &mut ProjectDeps,
    task: Option<&host::Task>,
) -> Result<(), Error> {
    if let Ok(files) = project.find_files("**/libs.versions.toml", 20) {
        for path in files {
            check_cancelled(task)?;
            let rel = rel_workspace_path(root, &path);
            if source::ignored_path(&rel) {
                continue;
            }
            if let Ok(text) = project.read_file(&path) {
                let mut catalog_versions = HashMap::new();
                let mut libraries = Vec::new();
                let mut section = "";
                for line in text.lines() {
                    let line = line.trim();
                    if line.starts_with('[') && line.ends_with(']') {
                        section = &line[1..line.len() - 1];
                        continue;
                    }
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    if section == "versions"
                        && let Some((k, v)) = line.split_once('=')
                    {
                        let raw_v = v.trim();
                        let ver = read_quoted_literal(raw_v)
                            .map(|(s, _)| s)
                            .unwrap_or_else(|| {
                                raw_v.split('#').next().unwrap_or(raw_v).trim().to_string()
                            });
                        if !ver.is_empty() {
                            catalog_versions.insert(k.trim().to_string(), ver);
                        }
                    } else if section == "libraries"
                        && let Some((_, v)) = line.split_once('=')
                    {
                        libraries.push(v.trim());
                    }
                }
                for lib in libraries {
                    parse_gradle_library_toml(lib, &catalog_versions, out);
                }
            }
        }
    }
    for glob in ["**/build.gradle", "**/build.gradle.kts"] {
        if let Ok(files) = project.find_files(glob, 100) {
            for path in files {
                check_cancelled(task)?;
                let rel = rel_workspace_path(root, &path);
                if !source::ignored_path(&rel)
                    && let Ok(text) = project.read_file(&path)
                {
                    extract_gradle_coordinates(&text, out);
                }
            }
        }
    }
    Ok(())
}

fn push_declared_dep(
    out: &mut ProjectDeps,
    group: String,
    artifact: String,
    version: Option<String>,
) {
    if let Some(v) = &version {
        out.preferred_versions
            .entry((group.clone(), artifact.clone()))
            .or_insert_with(|| v.clone());
    }
    if out
        .declared_deps
        .iter()
        .any(|(g, a, v)| g == &group && a == &artifact && v == &version)
    {
        return;
    }
    out.declared_deps.push((group, artifact, version));
}

fn is_valid_gradle_id(s: &str, require_alpha_start: bool) -> bool {
    if s.is_empty()
        || s.contains("..")
        || s.ends_with(['.', '-'])
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    if require_alpha_start {
        s.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic())
    } else {
        s.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric())
            && s.bytes().any(|b| b.is_ascii_alphabetic())
    }
}

fn is_dynamic_gradle_version(s: &str) -> bool {
    if matches!(
        s,
        "+" | "latest.release" | "latest.integration" | "RELEASE" | "LATEST"
    ) {
        return true;
    }
    if let Some(prefix) = s.strip_suffix(".+") {
        return !prefix.is_empty()
            && !prefix.contains("..")
            && !prefix.starts_with('.')
            && !prefix.ends_with('.')
            && prefix.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && prefix.bytes().any(|b| b.is_ascii_digit());
    }
    false
}

fn is_valid_gradle_version(s: &str, require_structured: bool) -> bool {
    if s.is_empty()
        || s.contains("..")
        || s.ends_with(['.', '-', '+'])
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
        || !s
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        || !s.bytes().any(|b| b.is_ascii_digit())
    {
        return false;
    }
    if require_structured {
        s.contains('.')
            || s.contains('-')
            || (s.len() >= 8 && s.bytes().all(|b| b.is_ascii_digit()))
    } else {
        true
    }
}

fn parse_gradle_coordinate(literal: &str) -> Option<(String, String, Option<String>)> {
    let base = match literal.rsplit_once('@') {
        Some((prefix, ext))
            if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            prefix
        }
        _ => literal,
    };
    let parts: Vec<&str> = base.split(':').collect();
    let (g, a, v) = match parts.as_slice() {
        [g, a, v] => (*g, *a, *v),
        [g, a, v, classifier]
            if !classifier.is_empty()
                && !classifier.contains("..")
                && classifier
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) =>
        {
            (*g, *a, *v)
        }
        _ => return None,
    };
    if !is_valid_gradle_id(g, true) || !is_valid_gradle_id(a, false) {
        return None;
    }
    if is_dynamic_gradle_version(v) {
        Some((g.to_string(), a.to_string(), None))
    } else if is_valid_gradle_version(v, !g.contains('.')) {
        Some((g.to_string(), a.to_string(), Some(v.to_string())))
    } else {
        None
    }
}

fn scan_gradle_string_literals(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            if bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q) {
                i += 3;
                while i < bytes.len() {
                    if bytes.get(i..i + 3) == Some(&[q, q, q]) {
                        i += 3;
                        break;
                    }
                    if bytes[i] == b'\\' && bytes.get(i + 1..i + 4) != Some(&[q, q, q]) {
                        i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8);
                        continue;
                    }
                    i += 1;
                }
                continue;
            }
            i += 1;
            let start = i;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8);
                    continue;
                }
                if bytes[i] == q {
                    out.push(text[start..i].to_string());
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out
}

fn parse_gradle_library_toml(rhs: &str, versions: &HashMap<String, String>, out: &mut ProjectDeps) {
    if rhs.starts_with('"') || rhs.starts_with('\'') {
        if let Some((s, _)) = read_quoted_literal(rhs)
            && let Some((g, a, v)) = parse_gradle_coordinate(&s)
        {
            push_declared_dep(out, g, a, v);
        }
        return;
    }
    let find_str = |key: &str| -> Option<String> {
        let mut offset = 0;
        while let Some(rel) = rhs[offset..].find(key) {
            let idx = offset + rel;
            offset = idx + key.len();
            let boundary_ok = idx == 0
                || rhs[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c == '{' || c == ',' || c.is_ascii_whitespace());
            if !boundary_ok {
                continue;
            }
            let after = rhs[idx + key.len()..].trim_start();
            let Some(after) = after.strip_prefix('=') else {
                continue;
            };
            let after = after.trim_start();
            let Some(quote) = after.chars().next().filter(|&q| q == '"' || q == '\'') else {
                continue;
            };
            let end = after[1..].find(quote)?;
            return Some(after[1..1 + end].to_string());
        }
        None
    };
    let (g, a) = if let Some(module) = find_str("module") {
        let Some((g, a)) = module.split_once(':') else {
            return;
        };
        (g.to_string(), a.to_string())
    } else if let (Some(g), Some(a)) = (find_str("group"), find_str("name")) {
        (g, a)
    } else {
        return;
    };
    if !is_valid_gradle_id(&g, true) || !is_valid_gradle_id(&a, false) {
        return;
    }
    let ver = find_str("version.ref")
        .and_then(|r| versions.get(&r).cloned())
        .or_else(|| find_str("version"))
        .filter(|v| !is_dynamic_gradle_version(v) && is_valid_gradle_version(v, false));
    push_declared_dep(out, g, a, ver);
}

fn gradle_identifier(s: &str) -> (&str, &str) {
    let end = s
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(s.len());
    s.split_at(end)
}

// 只识别生产编译配置。测试、运行时、注解处理器和未知配置不能决定生产 DTO 的来源。
fn gradle_compile_configuration(name: &str) -> bool {
    matches!(
        name,
        "api"
            | "implementation"
            | "compileOnly"
            | "compileOnlyApi"
            | "compile"
            | "providedCompile"
            | "debugImplementation"
            | "releaseImplementation"
            | "debugApi"
            | "releaseApi"
            | "debugCompileOnly"
            | "releaseCompileOnly"
            | "commonMainImplementation"
            | "commonMainApi"
            | "jvmMainImplementation"
            | "jvmMainApi"
    )
}

fn gradle_compile_argument<'a>(word: &str, args: &'a str) -> Option<&'a str> {
    if word == "add" {
        let (config, rest) = read_quoted_literal(args)?;
        if gradle_compile_configuration(&config) {
            return rest.trim_start().strip_prefix(',');
        }
        return None;
    }
    gradle_compile_configuration(word).then_some(args)
}

// Kotlin 调用由括号限定，Groovy 省略括号时以语句结束符为界。
fn gradle_arguments(rest: &str) -> Option<(&str, &str)> {
    if let Some(args) = rest.trim_start().strip_prefix('(') {
        return read_balanced_group(args, b'(', b')');
    }
    let mut tail = rest.trim_start_matches([' ', '\t']);
    let start = tail;
    while let Some(ch) = tail.chars().next() {
        tail = match ch {
            '\n' | '\r' | ';' | '{' | '}' => break,
            '(' => read_balanced_group(&tail[1..], b'(', b')')?.1,
            '"' | '\'' => read_quoted_literal(tail)?.1,
            _ => &tail[ch.len_utf8()..],
        };
    }
    Some((&start[..start.len() - tail.len()], tail))
}

/// 工作区模块和外部坐标共用同一个配置筛选入口。保留项目作用域、条件及花括号，
/// 只把实际传给生产配置的参数交给后续解析。变量声明本身不会建立依赖。
fn gradle_compile_script(text: &str, mut coordinate: impl FnMut(&str)) -> String {
    let cleaned = strip_gradle_comments(text);
    let mut rest = cleaned.as_str();
    let mut out = String::with_capacity(rest.len());
    let mut bindings = Vec::<(usize, &str, &str)>::new();
    let mut depth = 0usize;
    let mut deps_depth = None;
    // 块内调用、Kotlin 引号配置与块外 dependencies.add 共用配置筛选和变量绑定。
    let mut emit = |out: &mut String, bindings: &[(usize, &str, &str)], word: &str, args: &str| {
        let Some(args) = gradle_compile_argument(word, args) else {
            return;
        };
        let args = args.trim();
        let value = bindings
            .iter()
            .rev()
            .find(|b| b.1 == args)
            .map_or(args, |b| b.2);
        coordinate(value);
        if !value.starts_with(['"', '\'']) {
            out.push(' ');
            out.push_str(value);
            out.push(' ');
        }
    };
    while let Some(ch) = rest.chars().next() {
        let input = rest;
        rest = &rest[ch.len_utf8()..];
        match ch {
            '"' | '\'' => {
                let Some((config, tail)) = read_quoted_literal(input) else {
                    break;
                };
                if deps_depth.is_some()
                    && tail.trim_start().starts_with('(')
                    && let Some((args, next)) = gradle_arguments(tail)
                {
                    emit(&mut out, &bindings, &config, args);
                    rest = next;
                    continue;
                }
                rest = tail;
            }
            '{' => depth += 1,
            '}' => {
                if deps_depth == Some(depth) {
                    deps_depth = None;
                }
                depth = depth.saturating_sub(1);
                while bindings.last().is_some_and(|b| b.0 > depth) {
                    bindings.pop();
                }
            }
            _ if ch.is_ascii_alphabetic() || ch == '_' => {
                let (word, after) = gradle_identifier(input);
                rest = after;
                if matches!(word, "buildscript" | "plugins")
                    && let Some(body) = after.trim_start().strip_prefix('{')
                {
                    let Some((_, tail)) = read_balanced_group(body, b'{', b'}') else {
                        break;
                    };
                    rest = tail;
                    out.push(' ');
                    continue;
                }
                if word == "dependencies"
                    && let Some(call) = after.trim_start().strip_prefix('.')
                    && let (method, tail) = gradle_identifier(call.trim_start())
                    && (method == "add" || gradle_compile_configuration(method))
                    && let Some((args, next)) = gradle_arguments(tail)
                {
                    let standalone = deps_depth.is_none();
                    if standalone {
                        out.push_str(" dependencies {");
                    }
                    emit(&mut out, &bindings, method, args);
                    if standalone {
                        out.push_str("} ");
                    }
                    rest = next;
                    continue;
                }
                if word == "dependencies"
                    && deps_depth.is_none()
                    && after.trim_start().starts_with('{')
                {
                    deps_depth = Some(depth + 1);
                } else if matches!(word, "val" | "var" | "def") {
                    let (name, rhs) = gradle_identifier(after.trim_start());
                    let rhs = rhs.trim_start();
                    let rhs = if let Some(typed) = rhs.strip_prefix(':') {
                        gradle_identifier(typed.trim_start()).1.trim_start()
                    } else {
                        rhs
                    };
                    if !name.is_empty()
                        && let Some(rhs) = rhs.strip_prefix('=')
                        && let Some((value, tail)) = gradle_arguments(rhs.trim_start())
                    {
                        let value = value.trim();
                        // 仅替换可静态识别的简单赋值；同名局部声明遮蔽外层。
                        let value = if value
                            .strip_prefix("project")
                            .is_some_and(|s| s.trim_start().starts_with('('))
                            || value.starts_with("projects.")
                            || value.starts_with(['"', '\''])
                        {
                            value
                        } else {
                            bindings
                                .iter()
                                .rev()
                                .find(|b| b.1 == value)
                                .map_or("", |b| b.2)
                        };
                        bindings.push((depth, name, value));
                        rest = tail;
                        out.push(' ');
                        continue;
                    }
                } else if deps_depth.is_some() {
                    if word == "if"
                        && let Some(cond) = after.trim_start().strip_prefix('(')
                        && let Some((_, tail)) = read_balanced_group(cond, b'(', b')')
                    {
                        rest = tail;
                    } else if word == "constraints"
                        && let Some(body) = after.trim_start().strip_prefix('{')
                    {
                        let Some((_, tail)) = read_balanced_group(body, b'{', b'}') else {
                            break;
                        };
                        rest = tail;
                        continue;
                    } else if word != "else" {
                        let Some((args, tail)) = gradle_arguments(after) else {
                            break;
                        };
                        rest = tail;
                        emit(&mut out, &bindings, word, args);
                        continue;
                    }
                }
            }
            _ => {}
        }
        out.push_str(&input[..input.len() - rest.len()]);
    }
    out
}

fn extract_gradle_coordinates(text: &str, out: &mut ProjectDeps) {
    gradle_compile_script(text, |args| {
        for literal in scan_gradle_string_literals(args) {
            if let Some((g, a, v)) = parse_gradle_coordinate(&literal) {
                push_declared_dep(out, g, a, v);
            }
        }
    });
}

fn read_repo_pom(
    repo_roots: &[String],
    group: &str,
    artifact: &str,
    version: &str,
) -> Option<String> {
    let group_path = group.replace('.', "/");
    for root in repo_roots {
        let dir = format!("{root}/{group_path}/{artifact}/{version}");
        let exact = format!("{dir}/{artifact}-{version}.pom");
        if let Ok(text) = host::fs::read_file(&exact) {
            return Some(text);
        }
        if let Ok(entries) = host::fs::read_dir(&dir) {
            for e in entries {
                if e.name.ends_with(".pom")
                    && let Ok(text) = host::fs::read_file(&format!("{dir}/{}", e.name))
                {
                    return Some(text);
                }
            }
        }
    }
    None
}

struct LoadedJar {
    label: String,
    main_bytes: Vec<u8>,
    main_index: ZipIndex,
    sources_path: Option<String>,
    sources_bytes: Option<Vec<u8>>,
    sources_index: Option<ZipIndex>,
    sources_checked: bool,
}

struct JarCache {
    repo_roots: Vec<String>,
    matched_jars: HashMap<String, LoadedJar>,
    probed_paths: HashSet<String>,
    probed_count: usize,
    class_to_jar_path: HashMap<String, (String, Option<String>)>,
    probed_group_jars: HashMap<String, Vec<(String, String, Option<String>)>>,
    total_bytes: usize,
}

impl JarCache {
    fn new(repo_roots: Vec<String>) -> Self {
        Self {
            repo_roots,
            matched_jars: HashMap::new(),
            probed_paths: HashSet::new(),
            probed_count: 0,
            class_to_jar_path: HashMap::new(),
            probed_group_jars: HashMap::new(),
            total_bytes: 0,
        }
    }

    fn loaded_jar_count(&self) -> usize {
        self.matched_jars.len()
    }

    fn can_retain_more(&self) -> bool {
        self.matched_jars.len() < MAX_JARS && self.total_bytes < MAX_TOTAL_JAR_BYTES
    }

    fn can_probe_more(&self) -> bool {
        self.probed_count < MAX_PROBED_JARS && self.can_retain_more()
    }

    fn resolve_fqn(
        &mut self,
        fqn: &str,
        deps: &mut ProjectDeps,
        task: Option<&host::Task>,
    ) -> Result<Vec<Class>, Error> {
        check_cancelled(task)?;
        let (pkg, cls) = match fqn.rsplit_once('.') {
            Some((p, c)) => (p, c),
            None => return Ok(Vec::new()),
        };
        let mut class_entries = vec![format!(
            "{}/{}.class",
            pkg.replace('.', "/"),
            cls.replace('.', "$")
        )];
        let mut source_entries = vec![format!("{}/{}.java", pkg.replace('.', "/"), cls)];
        if let Some((outer_pkg, inner_cls)) = pkg.rsplit_once('.') {
            class_entries.push(format!(
                "{}/{}${}.class",
                outer_pkg.replace('.', "/"),
                inner_cls,
                cls
            ));
            source_entries.push(format!(
                "{}/{}.java",
                outer_pkg.replace('.', "/"),
                inner_cls
            ));
        }

        if let Some(found) = self.extract_from_indexed(&class_entries, &source_entries, fqn) {
            return Ok(found);
        }

        if !self.can_probe_more() {
            return Ok(Vec::new());
        }

        let candidates = self.candidate_jar_pairs(pkg, deps);
        for (main_jar, sources_jar) in candidates {
            check_cancelled(task)?;
            if !self.can_probe_more() {
                break;
            }
            if !self.probe_jar(&main_jar, sources_jar, &class_entries) {
                continue;
            }
            if let Some(found) = self.extract_from_indexed(&class_entries, &source_entries, fqn) {
                return Ok(found);
            }
        }
        Ok(Vec::new())
    }

    fn extract_from_indexed(
        &mut self,
        class_entries: &[String],
        source_entries: &[String],
        fqn: &str,
    ) -> Option<Vec<Class>> {
        let (matched_class_entry, main_path, sources_path) =
            class_entries.iter().find_map(|entry| {
                self.class_to_jar_path
                    .get(entry)
                    .map(|(m, s)| (entry.clone(), m.clone(), s.clone()))
            })?;

        if !self.matched_jars.contains_key(&main_path) {
            if !self.can_retain_more() {
                return None;
            }
            let stat = host::fs::stat(&main_path).ok()?;
            if stat.size > MAX_JAR_BYTES
                || self.total_bytes + stat.size as usize > MAX_TOTAL_JAR_BYTES
            {
                return None;
            }
            let bytes = host::fs::read_bytes(&main_path).ok()?;
            let index = ZipIndex::parse(&bytes)?;
            self.retain_jar(&main_path, sources_path, bytes, index);
        }

        self.extract_from_retained(&main_path, &matched_class_entry, source_entries, fqn)
    }

    fn extract_from_retained(
        &mut self,
        main_path: &str,
        matched_class_entry: &str,
        source_entries: &[String],
        fqn: &str,
    ) -> Option<Vec<Class>> {
        let (label, src_path_opt, sources_checked) = {
            let jar = self.matched_jars.get(main_path)?;
            (
                format!("{} ({fqn})", jar.label),
                jar.sources_path.clone(),
                jar.sources_checked,
            )
        };

        if !sources_checked {
            if let Some(jar) = self.matched_jars.get_mut(main_path) {
                jar.sources_checked = true;
            }
            if let Some(src_path) = src_path_opt
                && let Ok(stat) = host::fs::stat(&src_path)
                && stat.size <= MAX_JAR_BYTES
                && self.total_bytes + stat.size as usize <= MAX_TOTAL_JAR_BYTES
                && let Ok(bytes) = host::fs::read_bytes(&src_path)
            {
                let src_index = ZipIndex::parse(&bytes);
                self.total_bytes += bytes.len();
                if let Some(jar) = self.matched_jars.get_mut(main_path) {
                    jar.sources_bytes = Some(bytes);
                    jar.sources_index = src_index;
                }
            }
        }

        let jar = self.matched_jars.get(main_path)?;
        if let (Some(src_bytes), Some(src_index)) =
            (jar.sources_bytes.as_deref(), jar.sources_index.as_ref())
        {
            for src_entry in source_entries {
                if let Some(raw) =
                    src_index.read_entry(src_bytes, src_entry, DEFAULT_MAX_ENTRY_BYTES)
                    && let Ok(text) = String::from_utf8(raw)
                {
                    let mut parsed = source::parse(&label, &text);
                    for c in &mut parsed {
                        c.is_external = true;
                        if c.is_interface {
                            classfile::synthesize_interface_fields(c);
                        }
                    }
                    if let Some(class) = parsed.iter_mut().find(|c| c.qualified() == fqn) {
                        if class
                            .imports
                            .iter()
                            .any(|i| i.ends_with(".*") && is_platform_type(i))
                            && let Some(bytes) = jar.main_index.read_entry(
                                &jar.main_bytes,
                                matched_class_entry,
                                DEFAULT_MAX_ENTRY_BYTES,
                            )
                            && let Some(binary) = classfile::parse_classfile(&bytes, &label)
                            && binary.qualified() == fqn
                        {
                            bind_platform_imports(class, &binary);
                        }
                        return Some(parsed);
                    }
                }
            }
        }

        let class_bytes = jar.main_index.read_entry(
            &jar.main_bytes,
            matched_class_entry,
            DEFAULT_MAX_ENTRY_BYTES,
        )?;
        let cls = classfile::parse_classfile(&class_bytes, &label)?;
        Some(vec![cls])
    }

    fn retain_jar(
        &mut self,
        main_path: &str,
        sources_path: Option<String>,
        bytes: Vec<u8>,
        index: ZipIndex,
    ) {
        if self.matched_jars.contains_key(main_path) {
            return;
        }
        self.total_bytes += bytes.len();
        let label = main_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(main_path)
            .to_string();
        self.matched_jars.insert(
            main_path.to_string(),
            LoadedJar {
                label,
                main_bytes: bytes,
                main_index: index,
                sources_path,
                sources_bytes: None,
                sources_index: None,
                sources_checked: false,
            },
        );
    }

    /// 探测候选 JAR：只把 `.class` 目录写入轻量索引；未命中所需类时立即丢弃字节，不占配额。
    fn probe_jar(
        &mut self,
        main_path: &str,
        sources_path: Option<String>,
        target_entries: &[String],
    ) -> bool {
        if !self.probed_paths.insert(main_path.to_string()) {
            return false;
        }
        let Ok(stat) = host::fs::stat(main_path) else {
            return false;
        };
        if stat.size > MAX_JAR_BYTES {
            return false;
        }
        let bytes = match host::fs::read_bytes(main_path) {
            Ok(b) => b,
            Err(Error::Denied(_)) | Err(Error::Invalid(_)) | Err(_) => return false,
        };
        self.probed_count += 1;
        let Some(index) = ZipIndex::parse(&bytes) else {
            return false;
        };
        let mut hit = false;
        for name in index.entry_names() {
            if name.ends_with(".class") {
                if !hit && target_entries.iter().any(|t| t == name) {
                    hit = true;
                }
                self.class_to_jar_path
                    .entry(name.to_string())
                    .or_insert_with(|| (main_path.to_string(), sources_path.clone()));
            }
        }
        if hit && self.total_bytes + bytes.len() <= MAX_TOTAL_JAR_BYTES {
            self.retain_jar(main_path, sources_path, bytes, index);
        }
        hit
    }

    fn candidate_jar_pairs(
        &mut self,
        pkg: &str,
        deps: &ProjectDeps,
    ) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push_pair = |pair: (String, Option<String>)| {
            if seen.insert(pair.0.clone()) {
                out.push(pair);
            }
        };

        // 1. 优先匹配 groupId 是包前缀的显式项目依赖
        let mut matching_deps: Vec<&(String, String, Option<String>)> = deps
            .declared_deps
            .iter()
            .filter(|(g, _, _)| pkg == g || pkg.starts_with(&format!("{g}.")))
            .collect();
        matching_deps.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        for (g, a, v) in matching_deps {
            for pair in self.find_artifact_jars(g, a, v.as_deref(), deps) {
                push_pair(pair);
            }
        }

        // 2. 按包前 3 段 / 2 段扫描本地 Maven / Gradle 仓库 group 目录
        let segs: Vec<&str> = pkg.split('.').collect();
        let mut group_candidates = Vec::new();
        if segs.len() >= 3 {
            group_candidates.push(segs[..3].join("."));
        }
        if segs.len() >= 2 {
            group_candidates.push(segs[..2].join("."));
        }
        if segs.len() >= 4 {
            group_candidates.push(segs[..4].join("."));
        }
        // 对常见无点 groupId（如 joda-time、commons-io、dom4j）补充兜底探测候选
        if segs.len() >= 2 && matches!(segs[0], "org" | "com" | "net" | "io") {
            let mut push_unique = |cand: String| {
                if !group_candidates.contains(&cand) {
                    group_candidates.push(cand);
                }
            };
            if segs.len() >= 3 {
                push_unique(format!("{}-{}", segs[1], segs[2]));
            }
            if segs.len() >= 4 {
                push_unique(format!("{}-{}", segs[2], segs[3]));
            }
            if segs[1].len() >= 3 {
                push_unique(segs[1].to_string());
            }
        }
        for group in &group_candidates {
            for pair in self.probe_group_dir(group, &segs, deps) {
                push_pair(pair);
            }
        }

        // 3. 补充与目标包共享前缀、artifactId 或无点 groupId 命中的声明依赖，避免加载无关依赖耗尽配额
        let two_seg_prefix = if segs.len() >= 2 {
            Some(segs[..2].join("."))
        } else {
            None
        };
        let match_segs = if segs.len() >= 2
            && matches!(segs[0], "com" | "org" | "net" | "io" | "cn" | "gov" | "edu")
        {
            &segs[1..]
        } else {
            &segs[..]
        };
        for (g, a, v) in &deps.declared_deps {
            if !(pkg == g || pkg.starts_with(&format!("{g}."))) {
                let shares_prefix = two_seg_prefix
                    .as_deref()
                    .is_some_and(|p| g == p || g.starts_with(&format!("{p}.")));
                let artifact_matches = match_segs
                    .iter()
                    .any(|seg| seg.len() >= 3 && a.contains(seg));
                let dotless_group_matches = !g.contains('.')
                    && match_segs
                        .iter()
                        .any(|seg| seg.len() >= 3 && g.contains(seg));
                if shares_prefix || artifact_matches || dotless_group_matches {
                    for pair in self.find_artifact_jars(g, a, v.as_deref(), deps) {
                        push_pair(pair);
                    }
                }
            }
        }

        out
    }

    fn find_artifact_jars(
        &self,
        group: &str,
        artifact: &str,
        version: Option<&str>,
        deps: &ProjectDeps,
    ) -> Vec<(String, Option<String>)> {
        if deps
            .workspace_modules
            .contains(&(group.to_string(), artifact.to_string()))
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        let group_path = group.replace('.', "/");
        let resolved_ver = version.map(str::to_string).or_else(|| {
            deps.preferred_versions
                .get(&(group.to_string(), artifact.to_string()))
                .cloned()
        });

        for root in &self.repo_roots {
            // Maven 布局：<root>/<group_path>/<artifact>/<version>/
            let m2_artifact_dir = format!("{root}/{group_path}/{artifact}");
            let mut m2_hit = false;
            if let Some(ver) = &resolved_ver {
                let ver_dir = format!("{m2_artifact_dir}/{ver}");
                if let Some(pair) = pick_jars_in_version_dir(&ver_dir, artifact) {
                    out.push(pair);
                    m2_hit = true;
                }
            }
            if !m2_hit && let Ok(entries) = host::fs::read_dir(&m2_artifact_dir) {
                let mut versions: Vec<String> = entries
                    .into_iter()
                    .filter(|e| e.kind == openidea_plugin::FileKind::Directory)
                    .map(|e| e.name)
                    .collect();
                versions.sort_by(|a, b| b.cmp(a));
                for ver in versions {
                    let ver_dir = format!("{m2_artifact_dir}/{ver}");
                    if let Some(pair) = pick_jars_in_version_dir(&ver_dir, artifact) {
                        out.push(pair);
                        break;
                    }
                }
            }

            // Gradle 布局：<root>/<group>/<artifact>/<version>/<hash>/
            let gradle_artifact_dir = format!("{root}/{group}/{artifact}");
            let mut gradle_hit = false;
            if let Some(ver) = &resolved_ver {
                let ver_dir = format!("{gradle_artifact_dir}/{ver}");
                let pairs = pick_gradle_jars_in_version_dir(&ver_dir, artifact);
                if !pairs.is_empty() {
                    out.extend(pairs);
                    gradle_hit = true;
                }
            }
            if !gradle_hit && let Ok(entries) = host::fs::read_dir(&gradle_artifact_dir) {
                let mut versions: Vec<String> = entries
                    .into_iter()
                    .filter(|e| e.kind == openidea_plugin::FileKind::Directory)
                    .map(|e| e.name)
                    .collect();
                versions.sort_by(|a, b| b.cmp(a));
                for ver in versions {
                    let ver_dir = format!("{gradle_artifact_dir}/{ver}");
                    let pairs = pick_gradle_jars_in_version_dir(&ver_dir, artifact);
                    if !pairs.is_empty() {
                        out.extend(pairs);
                        break;
                    }
                }
            }
        }
        out
    }

    fn probe_group_dir(
        &mut self,
        group: &str,
        pkg_segs: &[&str],
        deps: &ProjectDeps,
    ) -> Vec<(String, Option<String>)> {
        let mut collected: Vec<(String, String, Option<String>)> = Vec::new();
        let group_path = group.replace('.', "/");
        for root in self.repo_roots.clone() {
            // Maven 布局（无点 group 时 m2_group_dir 与 gradle_group_dir 同名，需区分缓存键）
            let m2_group_dir = format!("{root}/{group_path}");
            let m2_cache_key = format!("m2:{m2_group_dir}");
            if !self.probed_group_jars.contains_key(&m2_cache_key) {
                let mut found = Vec::new();
                if let Ok(entries) = host::fs::read_dir(&m2_group_dir) {
                    let mut artifacts: Vec<String> = entries
                        .into_iter()
                        .filter(|e| e.kind == openidea_plugin::FileKind::Directory)
                        .map(|e| e.name)
                        .collect();
                    artifacts.sort();
                    for artifact in artifacts.into_iter().take(48) {
                        if deps
                            .workspace_modules
                            .contains(&(group.to_string(), artifact.clone()))
                        {
                            continue;
                        }
                        let ver = deps
                            .preferred_versions
                            .get(&(group.to_string(), artifact.clone()))
                            .map(String::as_str);
                        let m2_artifact_dir = format!("{m2_group_dir}/{artifact}");
                        let mut m2_hit = false;
                        if let Some(v) = ver {
                            let ver_dir = format!("{m2_artifact_dir}/{v}");
                            if let Some((main, src)) = pick_jars_in_version_dir(&ver_dir, &artifact)
                            {
                                found.push((artifact.clone(), main, src));
                                m2_hit = true;
                            }
                        }
                        if !m2_hit && let Ok(ver_entries) = host::fs::read_dir(&m2_artifact_dir) {
                            let mut versions: Vec<String> = ver_entries
                                .into_iter()
                                .filter(|e| e.kind == openidea_plugin::FileKind::Directory)
                                .map(|e| e.name)
                                .collect();
                            versions.sort_by(|a, b| b.cmp(a));
                            for v in versions {
                                let ver_dir = format!("{m2_artifact_dir}/{v}");
                                if let Some((main, src)) =
                                    pick_jars_in_version_dir(&ver_dir, &artifact)
                                {
                                    found.push((artifact.clone(), main, src));
                                    break;
                                }
                            }
                        }
                    }
                }
                self.probed_group_jars.insert(m2_cache_key.clone(), found);
            }
            if let Some(cached) = self.probed_group_jars.get(&m2_cache_key) {
                collected.extend(cached.iter().cloned());
            }

            // Gradle 布局
            let gradle_group_dir = format!("{root}/{group}");
            let gradle_cache_key = format!("gradle:{gradle_group_dir}");
            if !self.probed_group_jars.contains_key(&gradle_cache_key) {
                let mut found = Vec::new();
                if let Ok(entries) = host::fs::read_dir(&gradle_group_dir) {
                    let mut artifacts: Vec<String> = entries
                        .into_iter()
                        .filter(|e| e.kind == openidea_plugin::FileKind::Directory)
                        .map(|e| e.name)
                        .collect();
                    artifacts.sort();
                    for artifact in artifacts.into_iter().take(48) {
                        if deps
                            .workspace_modules
                            .contains(&(group.to_string(), artifact.clone()))
                        {
                            continue;
                        }
                        let ver = deps
                            .preferred_versions
                            .get(&(group.to_string(), artifact.clone()))
                            .map(String::as_str);
                        let gradle_artifact_dir = format!("{gradle_group_dir}/{artifact}");
                        let mut gradle_hit = false;
                        if let Some(v) = ver {
                            let pairs = pick_gradle_jars_in_version_dir(
                                &format!("{gradle_artifact_dir}/{v}"),
                                &artifact,
                            );
                            if !pairs.is_empty() {
                                for (main, src) in pairs {
                                    found.push((artifact.clone(), main, src));
                                }
                                gradle_hit = true;
                            }
                        }
                        if !gradle_hit
                            && let Ok(ver_entries) = host::fs::read_dir(&gradle_artifact_dir)
                        {
                            let mut versions: Vec<String> = ver_entries
                                .into_iter()
                                .filter(|e| e.kind == openidea_plugin::FileKind::Directory)
                                .map(|e| e.name)
                                .collect();
                            versions.sort_by(|a, b| b.cmp(a));
                            for v in versions {
                                let pairs = pick_gradle_jars_in_version_dir(
                                    &format!("{gradle_artifact_dir}/{v}"),
                                    &artifact,
                                );
                                if !pairs.is_empty() {
                                    for (main, src) in pairs {
                                        found.push((artifact.clone(), main, src));
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
                self.probed_group_jars
                    .insert(gradle_cache_key.clone(), found);
            }
            if let Some(cached) = self.probed_group_jars.get(&gradle_cache_key) {
                collected.extend(cached.iter().cloned());
            }
        }
        collected.sort_by(|a, b| {
            let score = |name: &str| -> usize {
                pkg_segs
                    .iter()
                    .filter(|seg| seg.len() >= 3 && name.contains(*seg))
                    .count()
            };
            score(&b.0).cmp(&score(&a.0)).then_with(|| a.0.cmp(&b.0))
        });
        collected
            .into_iter()
            .map(|(_, main, src)| (main, src))
            .collect()
    }
}

fn is_main_jar(name: &str) -> bool {
    name.ends_with(".jar")
        && !name.ends_with("-sources.jar")
        && !name.ends_with("-javadoc.jar")
        && !name.ends_with("-tests.jar")
        && !name.ends_with("-test-sources.jar")
}

fn pick_jars_in_version_dir(ver_dir: &str, artifact: &str) -> Option<(String, Option<String>)> {
    let entries = host::fs::read_dir(ver_dir).ok()?;
    let mut main_jars = Vec::new();
    let mut source_jars = Vec::new();
    for e in entries {
        if e.kind != openidea_plugin::FileKind::File {
            continue;
        }
        if e.name.ends_with("-sources.jar") {
            source_jars.push(e.name);
        } else if is_main_jar(&e.name) {
            main_jars.push(e.name);
        }
    }
    main_jars.sort_by(|a, b| {
        let a_snapshot = a.ends_with("-SNAPSHOT.jar");
        let b_snapshot = b.ends_with("-SNAPSHOT.jar");
        let a_pref = a.starts_with(artifact);
        let b_pref = b.starts_with(artifact);
        b_pref
            .cmp(&a_pref)
            .then_with(|| b_snapshot.cmp(&a_snapshot))
            .then_with(|| b.cmp(a))
    });
    let main = main_jars.into_iter().next()?;
    source_jars.sort_by(|a, b| {
        let a_snapshot = a.ends_with("-SNAPSHOT-sources.jar");
        let b_snapshot = b.ends_with("-SNAPSHOT-sources.jar");
        b_snapshot.cmp(&a_snapshot).then_with(|| b.cmp(a))
    });
    let src = source_jars
        .into_iter()
        .next()
        .map(|s| format!("{ver_dir}/{s}"));
    Some((format!("{ver_dir}/{main}"), src))
}

fn pick_gradle_jars_in_version_dir(ver_dir: &str, artifact: &str) -> Vec<(String, Option<String>)> {
    let Ok(hashes) = host::fs::read_dir(ver_dir) else {
        return Vec::new();
    };
    let mut main_jars = Vec::new();
    let mut source_jars = Vec::new();
    for h in hashes {
        if h.kind != openidea_plugin::FileKind::Directory {
            continue;
        }
        let hash_dir = format!("{ver_dir}/{}", h.name);
        let Ok(files) = host::fs::read_dir(&hash_dir) else {
            continue;
        };
        for f in files {
            if f.kind != openidea_plugin::FileKind::File {
                continue;
            }
            if f.name.ends_with("-sources.jar") {
                source_jars.push(format!("{hash_dir}/{}", f.name));
            } else if is_main_jar(&f.name) && f.name.starts_with(artifact) {
                main_jars.push(format!("{hash_dir}/{}", f.name));
            }
        }
    }
    let src = source_jars.into_iter().next();
    main_jars.into_iter().map(|m| (m, src.clone())).collect()
}

fn has_windows_drive_path(raw: &str) -> bool {
    if raw.contains(":\\") {
        return true;
    }
    for line in raw.lines() {
        let bytes = line.trim().as_bytes();
        let mut i = 0;
        while i + 2 < bytes.len() {
            if bytes[i].is_ascii_alphabetic()
                && bytes[i + 1] == b':'
                && (bytes[i + 2] == b'/' || bytes[i + 2] == b'\\')
                && (i == 0 || bytes[i - 1] == b';' || bytes[i - 1].is_ascii_whitespace())
            {
                return true;
            }
            i += 1;
        }
    }
    false
}

fn parse_classpath_entries(raw: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let sep = if raw.contains(';') || has_windows_drive_path(raw) {
        ';'
    } else {
        ':'
    };
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        for part in line.split(sep) {
            let item = part.trim();
            if item.is_empty() {
                continue;
            }
            if (item.ends_with(".jar") || item.contains('/') || item.contains('\\'))
                && seen.insert(item.to_string())
            {
                entries.push(item.to_string());
            }
        }
    }
    entries
}

fn maven_classpath(
    project: &host::Project,
    fingerprint: u64,
    task: Option<&host::Task>,
) -> Result<Option<String>, Error> {
    check_cancelled(task)?;
    if FAILED_MVN_FINGERPRINTS.with(|s| s.borrow().contains(&fingerprint)) {
        return Ok(None);
    }
    let plugin_dir = host::fs::plugin_dir().ok();
    let cache_path = plugin_dir
        .as_ref()
        .map(|d| format!("{d}/maven-cp-{fingerprint:016x}.txt"));
    if let Some(cp_path) = &cache_path
        && let Ok(cached) = host::fs::read_file(cp_path)
        && !cached.trim().is_empty()
    {
        return Ok(Some(cached));
    }

    if let Some(t) = task {
        t.report(0, None, Some("正在通过 Maven 获取依赖类路径..."));
    }

    let tmp_path = plugin_dir
        .as_ref()
        .map(|d| format!("{d}/maven-cp-{fingerprint:016x}.raw"));
    if let Some(tmp) = &tmp_path {
        let _ = host::fs::write_file(tmp, "");
    }
    let mut args = vec![
        "-o".to_string(),
        "-q".to_string(),
        "-fn".to_string(),
        "-DincludeScope=compile".to_string(),
    ];
    if let Some(tmp) = &tmp_path {
        args.push(format!("-Dmdep.outputFile={tmp}"));
        args.push("-Dmdep.appendOutput=true".to_string());
    }
    args.push("dependency:build-classpath".to_string());

    let output = match project.run_process("mvn", &args, None) {
        Ok(out) => out,
        Err(Error::Cancelled) if task.is_some_and(|t| t.is_cancelled()) => {
            return Err(Error::Cancelled);
        }
        Err(Error::Denied(_) | Error::Cancelled) => {
            return Ok(None);
        }
        Err(_) => {
            FAILED_MVN_FINGERPRINTS.with(|s| {
                s.borrow_mut().insert(fingerprint);
            });
            return Ok(None);
        }
    };
    let raw = tmp_path
        .as_deref()
        .and_then(|p| host::fs::read_file(p).ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(output.stdout);

    let entries = parse_classpath_entries(&raw);
    if entries.is_empty() {
        FAILED_MVN_FINGERPRINTS.with(|s| {
            s.borrow_mut().insert(fingerprint);
        });
        return Ok(None);
    }
    let sep = if entries
        .iter()
        .any(|e| e.contains('\\') || e.as_bytes().get(1) == Some(&b':'))
    {
        ";"
    } else {
        ":"
    };
    let joined = entries.join(sep);
    if let Some(cp_path) = &cache_path {
        let _ = host::fs::write_file(cp_path, &joined);
    }
    Ok(Some(joined))
}

fn fqn_to_jvm_name(fqn: &str) -> String {
    let parts: Vec<&str> = fqn.split('.').collect();
    if parts.len() >= 2
        && parts[parts.len() - 2]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
    {
        let mut out = parts[..parts.len() - 1].join(".");
        out.push('$');
        out.push_str(parts[parts.len() - 1]);
        return out;
    }
    fqn.to_string()
}

fn javap_batch(
    project: &host::Project,
    classpath: &str,
    batch: &[String],
) -> Result<Vec<Class>, Error> {
    let jvm_names: Vec<String> = batch.iter().map(|f| fqn_to_jvm_name(f)).collect();
    let mut args = Vec::new();
    if classpath.len() > 4096
        && let Ok(dir) = host::fs::plugin_dir()
    {
        let args_path = format!("{dir}/javap-cp.args");
        let escaped = classpath.replace('\\', "\\\\").replace('"', "\\\"");
        if host::fs::write_file(&args_path, &format!("-cp \"{escaped}\"\n")).is_ok() {
            args.push(format!("@{args_path}"));
        }
    }
    if args.is_empty() {
        args.push("-cp".to_string());
        args.push(classpath.to_string());
    }
    args.push("-p".to_string());
    args.push("-v".to_string());
    args.extend(jvm_names);

    let output = match project.run_process("javap", &args, None) {
        Ok(out) => out,
        Err(err @ (Error::Denied(_) | Error::NotFound(_) | Error::Cancelled)) => {
            return Err(err);
        }
        Err(_) => return Ok(Vec::new()),
    };
    if output.stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(classfile::parse_javap_verbose(&output.stdout))
}

#[allow(clippy::too_many_arguments)]
fn resolve_via_mvn_javap(
    project: &host::Project,
    deps: &ProjectDeps,
    scope: &Scope,
    all_classes: &mut Vec<Class>,
    known_fqns: &mut HashSet<String>,
    resolved_classes: &mut Vec<Class>,
    mut pending: Vec<String>,
    attempted_fqns: &mut HashSet<String>,
    task: Option<&host::Task>,
) -> Result<usize, Error> {
    let Some(classpath) = maven_classpath(project, deps.pom_fingerprint, task)? else {
        return Ok(0);
    };
    let mut javap_resolved = 0usize;
    for _round in 0..4 {
        check_cancelled(task)?;
        if pending.is_empty() || resolved_classes.len() >= MAX_CLASSES {
            break;
        }
        let chunks: Vec<&[String]> = pending.chunks(32).collect();
        let batch_total = chunks.len() as u32;
        let mut newly_added = false;
        for (idx, chunk) in chunks.into_iter().enumerate() {
            check_cancelled(task)?;
            if resolved_classes.len() >= MAX_CLASSES {
                break;
            }
            if let Some(t) = task {
                t.report(
                    (idx + 1) as u32,
                    Some(batch_total),
                    Some("正在通过 javap 解析外部类型..."),
                );
            }
            let batch_classes = match javap_batch(project, &classpath, chunk) {
                Ok(list) => list,
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(_) => return Ok(javap_resolved),
            };
            for cls in batch_classes {
                if known_fqns.insert(cls.qualified()) {
                    all_classes.push(cls.clone());
                    resolved_classes.push(cls);
                    javap_resolved += 1;
                    newly_added = true;
                    if resolved_classes.len() >= MAX_CLASSES {
                        break;
                    }
                }
            }
        }
        if !newly_added {
            break;
        }
        pending = collect_missing_fqns(all_classes, scope, attempted_fqns).all;
    }
    Ok(javap_resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_gradle_call_forms_keep_coordinates_and_workspace_edges() {
        let declarations = [
            r#"dependencies.add("implementation", ARG)"#,
            r#"dependencies { "implementation"(ARG) }"#,
            r#"dependencies { releaseImplementation(ARG) }"#,
            r#"dependencies { debugImplementation(ARG) }"#,
            r#"dependencies { implementation(ARG) }"#,
            r#"dependencies { add("api", ARG) }"#,
            r#"dependencies { jvmMainImplementation(ARG) }"#,
        ];
        for form in declarations {
            let mut deps = ProjectDeps::default();
            extract_gradle_coordinates(
                &form.replace("ARG", r#""com.example:models:1.0""#),
                &mut deps,
            );
            assert_eq!(
                deps.declared_deps,
                [("com.example".into(), "models".into(), Some("1.0".into()))],
                "{form}"
            );
            let h = openidea_plugin::mock::MockHost::install();
            h.add_file(
                "app/build.gradle.kts",
                &form.replace("ARG", r#"project(":models")"#),
            );
            let proj = h.invocation().project().unwrap();
            let graph = collect_workspace_module_deps(&proj, &proj.root().unwrap(), None).unwrap();
            assert_eq!(
                graph.get("app"),
                Some(&BTreeSet::from(["models".into()])),
                "{form}"
            );
        }
    }

    #[test]
    fn non_production_gradle_call_forms_stay_excluded() {
        let script = r#"
            dependencies.add("testImplementation", ARG)
            dependencies {
                "testImplementation"(ARG)
                debugAndroidTestImplementation(ARG)
                testReleaseImplementation(ARG)
                constraints.add("implementation", ARG)
                testFixturesApi(ARG)
                runtimeOnly(ARG)
            }
        "#;
        let mut deps = ProjectDeps::default();
        extract_gradle_coordinates(
            &script.replace("ARG", r#""com.example:models:1.0""#),
            &mut deps,
        );
        assert!(deps.declared_deps.is_empty());
        let h = openidea_plugin::mock::MockHost::install();
        h.add_file(
            "app/build.gradle.kts",
            &script.replace("ARG", r#"project(":models")"#),
        );
        let proj = h.invocation().project().unwrap();
        assert!(
            collect_workspace_module_deps(&proj, &proj.root().unwrap(), None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn parse_classpath_entries_splits_unix_and_windows_separators() {
        let unix = parse_classpath_entries(
            "/Users/dev/.m2/a.jar:/Users/dev/.m2/b.jar\n/Users/dev/.m2/b.jar:/Users/dev/.m2/c.jar",
        );
        assert_eq!(
            unix,
            vec![
                "/Users/dev/.m2/a.jar",
                "/Users/dev/.m2/b.jar",
                "/Users/dev/.m2/c.jar"
            ]
        );
        let win = parse_classpath_entries(r"C:\m2\a.jar;D:/m2/b.jar;C:\m2\a.jar");
        assert_eq!(win, vec![r"C:\m2\a.jar", "D:/m2/b.jar"]);
    }

    #[test]
    fn parse_pom_skips_test_jar_in_dm_and_strips_multiple_dm_blocks() {
        let pom = r#"
            <project>
              <groupId>com.acme</groupId><artifactId>svc</artifactId><version>1.0</version>
              <dependencyManagement>
                <dependencies>
                  <dependency>
                    <groupId>com.acme</groupId><artifactId>common</artifactId><version>1.2.3</version>
                  </dependency>
                  <dependency>
                    <groupId>com.acme</groupId><artifactId>common</artifactId><version>1.2.3</version>
                    <type>test-jar</type><scope>test</scope>
                  </dependency>
                </dependencies>
              </dependencyManagement>
              <profiles><profile>
                <dependencyManagement>
                  <dependencies>
                    <dependency>
                      <groupId>com.acme</groupId><artifactId>leaked</artifactId><version>9.9</version>
                    </dependency>
                  </dependencies>
                </dependencyManagement>
              </profile></profiles>
              <dependencies>
                <dependency>
                  <groupId>com.acme</groupId><artifactId>common</artifactId>
                </dependency>
              </dependencies>
            </project>
        "#;
        let data = parse_pom(pom);
        assert_eq!(
            data.managed_deps,
            vec![(
                "com.acme".into(),
                "common".into(),
                Some("1.2.3".into()),
                None
            )]
        );
        assert_eq!(
            data.deps,
            vec![("com.acme".into(), "common".into(), None, None)]
        );
        let unclosed = r#"<project><dependencyManagement><dependencies><dependency><groupId>x</groupId><artifactId>y</artifactId></dependency></dependencies>"#;
        let unclosed_data = parse_pom(unclosed);
        assert!(unclosed_data.deps.is_empty());
    }

    #[test]
    fn rel_workspace_path_normalizes_windows_separators_and_boundaries() {
        assert_eq!(
            rel_workspace_path(r"C:\repo", r"C:\repo\mod\pom.xml"),
            "mod/pom.xml"
        );
        assert_eq!(
            rel_workspace_path(r"C:\repo\", r"C:/repo/mod/pom.xml"),
            "mod/pom.xml"
        );
        assert_eq!(
            rel_workspace_path(r"C:\repo", r"C:\repo-other\pom.xml"),
            "C:/repo-other/pom.xml"
        );
    }

    #[test]
    fn child_property_override_and_toml_comments_and_order_work() {
        let h = openidea_plugin::mock::MockHost::install();
        h.add_file(
            "pom.xml",
            r#"<project>
                <groupId>com.acme</groupId><artifactId>parent</artifactId><version>1.0</version>
                <properties><dto.version>1.0.0</dto.version></properties>
                <dependencyManagement><dependencies>
                    <dependency><groupId>com.acme</groupId><artifactId>dto</artifactId><version>${dto.version}</version></dependency>
                </dependencies></dependencyManagement>
            </project>"#,
        );
        h.add_file(
            "svc/pom.xml",
            r#"<project>
                <parent><groupId>com.acme</groupId><artifactId>parent</artifactId><version>1.0</version></parent>
                <artifactId>svc</artifactId>
                <properties><dto.version>2.0.0</dto.version></properties>
                <dependencies>
                    <dependency><groupId>com.acme</groupId><artifactId>dto</artifactId></dependency>
                </dependencies>
            </project>"#,
        );
        h.add_file(
            "gradle/libs.versions.toml",
            r#"
[libraries]
jackson = { module = "com.fasterxml.jackson.core:jackson-databind", version.ref = "jackson" } # inline comment
dto = "com.acme:gradle-dto:3.0.0" # pinned

[versions]
jackson = "2.15.3" # latest
"#,
        );
        let proj = h.invocation().project().unwrap();
        let deps = collect_project_deps(&proj, &proj.root().unwrap(), &[], None).unwrap();
        assert_eq!(
            deps.preferred_versions
                .get(&("com.acme".into(), "dto".into())),
            Some(&"2.0.0".into())
        );
        assert_eq!(
            deps.preferred_versions.get(&(
                "com.fasterxml.jackson.core".into(),
                "jackson-databind".into()
            )),
            Some(&"2.15.3".into())
        );
        assert_eq!(
            deps.preferred_versions
                .get(&("com.acme".into(), "gradle-dto".into())),
            Some(&"3.0.0".into())
        );
    }

    #[test]
    fn expand_bom_managed_inherits_parent_bom_and_overrides_props() {
        let mut cache: HashMap<(String, String, String), Option<PomData>> = HashMap::new();
        let parent_key = ("com.acme".into(), "bom-parent".into(), "1.0".into());
        let child_key = ("com.acme".into(), "bom".into(), "1.0".into());
        cache.insert(
            parent_key,
            Some(parse_pom(
                r#"<project>
                    <groupId>com.acme</groupId><artifactId>bom-parent</artifactId><version>1.0</version>
                    <properties><lib.a>1.0</lib.a><lib.b>1.0</lib.b></properties>
                    <dependencyManagement><dependencies>
                        <dependency><groupId>com.acme</groupId><artifactId>a</artifactId><version>${lib.a}</version></dependency>
                        <dependency><groupId>com.acme</groupId><artifactId>b</artifactId><version>${lib.b}</version></dependency>
                    </dependencies></dependencyManagement>
                </project>"#,
            )),
        );
        cache.insert(
            child_key,
            Some(parse_pom(
                r#"<project>
                    <parent><groupId>com.acme</groupId><artifactId>bom-parent</artifactId><version>1.0</version></parent>
                    <artifactId>bom</artifactId>
                    <properties><lib.b>2.0</lib.b></properties>
                </project>"#,
            )),
        );
        let mut out = HashMap::new();
        let mut loaded = HashSet::new();
        let mut visited = HashSet::new();
        expand_bom_managed(
            "com.acme",
            "bom",
            "1.0",
            &BTreeMap::new(),
            &[],
            &mut cache,
            &mut loaded,
            &mut visited,
            0,
            &mut out,
        );
        assert_eq!(
            out.get(&("com.acme".into(), "a".into())),
            Some(&"1.0".into())
        );
        assert_eq!(
            out.get(&("com.acme".into(), "b".into())),
            Some(&"2.0".into())
        );
    }

    #[test]
    fn denied_mvn_does_not_poison_cache_and_denied_javap_stops_immediately() {
        let h = openidea_plugin::mock::MockHost::install();
        let proj = h.invocation().project().unwrap();
        let fp = 0xdead_beef_cafe_babe_u64;
        FAILED_MVN_FINGERPRINTS.with(|s| s.borrow_mut().remove(&fp));
        let _ = maven_classpath(&proj, fp, None).unwrap();
        assert!(!FAILED_MVN_FINGERPRINTS.with(|s| s.borrow().contains(&fp)));

        let err = javap_batch(&proj, "/fake.jar", &["com.acme.Foo".into()]).unwrap_err();
        assert!(
            matches!(err, Error::Denied(_)),
            "expected Denied, got {err:?}"
        );
    }
}

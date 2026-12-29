//! OpenIDEA 宿主适配。解析只读项目，写文件、上传和调试均由显式动作触发。
use crate::{
    apifox::{self, Config},
    openapi::{self, Export, Scope},
    source,
};
use openidea_plugin::endpoints::{Endpoint as HostEndpoint, EndpointsProvider};
use openidea_plugin::providers::{Document as ProviderDocument, LineMarker, Providers};
use openidea_plugin::views::{Body, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Error, HttpRequest, Invocation, Location, NotificationLevel, PickItem, Plugin, Position, Range,
    host, register_plugin,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
const VIEW: &str = "apifox";
const FILE_LIMIT: u32 = 10_000;
const MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENDPOINT_PARSE_FILES: usize = 1_500;
const MAX_ENDPOINT_EXTRA_FILES: usize = 64;
pub const MAX_VIEW_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const VIEW_CHUNK_ENCODED_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOKEN_BYTES: usize = 4096;
const UI_PREFS_KEY: &str = "ui:prefs";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UiPrefs {
    pub show_detail_panel: bool,
    pub show_error_banner: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree_height_px: Option<u32>,
}
impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            show_detail_panel: true,
            show_error_banner: true,
            tree_height_px: None,
        }
    }
}

pub fn load_ui_prefs() -> UiPrefs {
    match host::storage::get(UI_PREFS_KEY) {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_default(),
        _ => UiPrefs::default(),
    }
}

fn save_ui_prefs(v: &Value) -> Result<UiPrefs, Error> {
    let mut prefs = load_ui_prefs();
    if let Some(show) = v.get("showDetailPanel").and_then(Value::as_bool) {
        prefs.show_detail_panel = show;
    }
    if let Some(show) = v.get("showErrorBanner").and_then(Value::as_bool) {
        prefs.show_error_banner = show;
    }
    if let Some(raw_height) = v.get("treeHeightPx") {
        if raw_height.is_null() {
            prefs.tree_height_px = None;
        } else if let Some(h) = raw_height.as_u64() {
            prefs.tree_height_px = Some((h as u32).clamp(120, 1200));
        }
    }
    host::storage::set(
        UI_PREFS_KEY,
        &serde_json::to_string(&prefs).map_err(|e| Error::Invalid(e.to_string()))?,
    )?;
    Ok(prefs)
}

fn sync_fp_key(root: &str) -> String {
    format!("sync-fp:{root}")
}

pub fn load_sync_fingerprints(root: &str) -> std::collections::BTreeMap<String, String> {
    match host::storage::get(&sync_fp_key(root)) {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_default(),
        _ => std::collections::BTreeMap::new(),
    }
}

fn record_sync_fingerprints(root: &str, batches: &[UploadBatch]) {
    if root.is_empty() {
        return;
    }
    let mut map = load_sync_fingerprints(root);
    let mut changed = false;
    for batch in batches {
        for (op_id, fp) in &batch.fingerprints {
            if !op_id.is_empty() && !fp.is_empty() {
                map.insert(op_id.clone(), fp.clone());
                changed = true;
            }
        }
    }
    if !changed {
        return;
    }
    while map.len() > 5000 {
        if let Some(first) = map.keys().next().cloned() {
            map.remove(&first);
        } else {
            break;
        }
    }
    if let Ok(raw) = serde_json::to_string(&map) {
        let _ = host::storage::set(&sync_fp_key(root), &raw);
    }
}

enum PendingConfirmKind {
    Upload {
        batches: Vec<UploadBatch>,
    },
    Export {
        format: crate::export::Format,
        document: Value,
        base_url: String,
        endpoint_count: usize,
        warning_count: usize,
        notice_count: usize,
    },
    Debug {
        req: HttpRequest,
    },
}

struct PendingConfirm {
    id: String,
    project_root: String,
    kind: PendingConfirmKind,
}

enum ConfirmOutcome {
    Confirmed,
    Declined,
    Deferred,
}

thread_local! {
    static PENDING_FOCUS: RefCell<Option<(String, String, Option<String>)>> = const { RefCell::new(None) };
    static PENDING_CONFIRM: RefCell<Option<PendingConfirm>> = const { RefCell::new(None) };
    static CONFIRM_SEQ: Cell<u64> = const { Cell::new(0) };
}

fn clear_pending_confirm() {
    PENDING_CONFIRM.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

fn store_pending_confirm(project_root: String, kind: PendingConfirmKind) -> String {
    let seq = CONFIRM_SEQ.with(|c| {
        let next = c.get() + 1;
        c.set(next);
        next
    });
    let id = format!("confirm-{seq}");
    PENDING_CONFIRM.with(|slot| {
        *slot.borrow_mut() = Some(PendingConfirm {
            id: id.clone(),
            project_root,
            kind,
        });
    });
    id
}

fn take_pending_confirm(project_root: &str, id: &str) -> Option<PendingConfirmKind> {
    PENDING_CONFIRM.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard
            .as_ref()
            .is_some_and(|p| p.project_root == project_root && p.id == id)
        {
            guard.take().map(|p| p.kind)
        } else {
            None
        }
    })
}

fn confirm_or_defer(
    result: Result<bool, Error>,
    task: Option<&host::Task>,
) -> Result<ConfirmOutcome, Error> {
    if task.is_some_and(|t| t.is_cancelled()) {
        return Err(Error::Cancelled);
    }
    match result {
        Ok(true) => Ok(ConfirmOutcome::Confirmed),
        Ok(false) => Ok(ConfirmOutcome::Declined),
        Err(Error::Cancelled | Error::Invalid(_)) => Ok(ConfirmOutcome::Deferred),
        Err(other) => Err(other),
    }
}

fn finish_panel_upload(
    root: &str,
    batches: Vec<UploadBatch>,
    confirm_body: String,
    task: &host::Task,
    stage: &mut &'static str,
    confirm_fn: impl FnOnce(&str, &str) -> Result<bool, Error>,
) -> Result<Value, Error> {
    if task.is_cancelled() {
        return Err(cancelled_error(stage, Error::Cancelled));
    }
    *stage = "等待同步确认弹窗";
    task.report(0, None, Some("等待确认同步..."));
    let confirm_result = confirm_fn("同步到 Apifox", &confirm_body);
    match confirm_or_defer(confirm_result, Some(task)).map_err(|e| cancelled_error(stage, e))? {
        ConfirmOutcome::Confirmed => {
            if task.is_cancelled() {
                return Err(cancelled_error(stage, Error::Cancelled));
            }
            *stage = "上传 OpenAPI 到 Apifox";
            task.report(0, None, Some("正在上传到 Apifox..."));
            let summary =
                run_upload_batches(&batches, Some(task)).map_err(|e| cancelled_error(stage, e))?;
            record_sync_fingerprints(root, &batches);
            Ok(json!({
                "op": "notice",
                "message": format!("同步完成：{summary}"),
                "syncedFingerprints": load_sync_fingerprints(root),
            }))
        }
        ConfirmOutcome::Declined => Ok(json!({"op": "notice", "message": "已取消同步"})),
        ConfirmOutcome::Deferred => {
            let confirm_id =
                store_pending_confirm(root.to_owned(), PendingConfirmKind::Upload { batches });
            Ok(json!({
                "op": "confirm-action",
                "confirmId": confirm_id,
                "action": "upload",
                "title": "同步到 Apifox",
                "body": confirm_body,
                "okLabel": "确认同步",
            }))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_panel_export(
    ctx: &Invocation,
    root: &str,
    export: Export,
    format: crate::export::Format,
    task: &host::Task,
    stage: &mut &'static str,
    confirm_fn: impl FnOnce(&str, &str) -> Result<bool, Error>,
) -> Result<Value, Error> {
    let p = project(ctx)?;
    let path = format.path();
    if p.exists(path)? {
        if task.is_cancelled() {
            return Err(cancelled_error(stage, Error::Cancelled));
        }
        *stage = "等待覆盖确认弹窗";
        task.report(0, None, Some("等待确认覆盖文件..."));
        let body = format!("将覆盖项目中的 {path}，是否继续？");
        let confirm_result = confirm_fn("覆盖 OpenAPI 文件", &body);
        match confirm_or_defer(confirm_result, Some(task)).map_err(|e| cancelled_error(stage, e))? {
            ConfirmOutcome::Confirmed => (),
            ConfirmOutcome::Declined => {
                return Err(Error::Failed("已取消覆盖导出文件".into()));
            }
            ConfirmOutcome::Deferred => {
                let confirm_id = store_pending_confirm(
                    root.to_owned(),
                    PendingConfirmKind::Export {
                        format,
                        document: export.document,
                        base_url: export.detected_url,
                        endpoint_count: export.endpoints.len(),
                        warning_count: export.warnings.len(),
                        notice_count: export.notices.len(),
                    },
                );
                return Ok(json!({
                    "op": "confirm-action",
                    "confirmId": confirm_id,
                    "action": "export",
                    "title": "覆盖 OpenAPI 文件",
                    "body": body,
                    "okLabel": "确认覆盖",
                }));
            }
        }
    }
    *stage = "写入 OpenAPI 文件";
    task.report(0, None, Some("正在写入 OpenAPI 文件..."));
    p.write_file(
        path,
        &format.render_with_base_url(&export.document, &export.detected_url)?,
    )
    .map_err(|e| cancelled_error(stage, e))?;
    Ok(json!({
        "op": "notice",
        "message": format!(
            "已导出 {} 个接口到 {path}；{} 条错误，{} 条结构提示",
            export.endpoints.len(),
            export.warnings.len(),
            export.notices.len()
        )
    }))
}

#[derive(Default)]
pub struct ApifoxHelper;
fn project(ctx: &Invocation) -> Result<host::Project, Error> {
    ctx.project().ok_or_else(|| "请先打开项目".into())
}
fn key(ctx: &Invocation) -> Result<String, Error> {
    Ok(format!("config:{}", project(ctx)?.root()?))
}
pub fn load_config(ctx: &Invocation) -> Result<Config, Error> {
    match host::storage::get(&key(ctx)?)? {
        Some(s) => {
            serde_json::from_str(&s).map_err(|e| Error::Invalid(format!("配置解析失败：{e}")))
        }
        None => Ok(Config::default()),
    }
}
fn save_config(ctx: &Invocation, v: &Value) -> Result<(), Error> {
    let mut config: Config =
        serde_json::from_value(v.clone()).map_err(|e| Error::Invalid(e.to_string()))?;
    let stored = load_config(ctx)?;
    config.module_urls = stored.module_urls;
    config.global_headers = stored.global_headers;
    config.global_headers_origin = stored.global_headers_origin;
    config.base_url = stored.base_url;
    config.debug_envs = stored.debug_envs;
    config.active_debug_env = stored.active_debug_env;
    let target_changed = config.project_id != stored.project_id
        || config.private_api_url.trim() != stored.private_api_url.trim();
    if v.get("module_settings").is_none() {
        config.module_settings = stored.module_settings;
        if target_changed {
            config.clear_remote_module_targets();
        }
    } else {
        let mut normalized = std::collections::BTreeMap::new();
        for (path, mut target) in config.module_settings {
            if path.len() > 512 || path.contains(|c: char| c.is_control()) {
                return Err("模块路径无效".into());
            }
            target.apifox_module = target.module_id()?.map(|id| id.to_string());
            target.prefix = apifox::normalize_prefix(&target.prefix)?;
            if target.apifox_module.is_some() || !target.prefix.is_empty() {
                normalized.insert(path, target);
            }
        }
        config.module_settings = normalized;
    }
    config.validate()?;
    host::storage::set(
        &key(ctx)?,
        &serde_json::to_string(&config).map_err(|e| Error::Invalid(e.to_string()))?,
    )
}
fn private_token_state_for(raw_url: &str) -> (bool, String) {
    match apifox::normalize_private_server(raw_url) {
        Ok(server) => (
            host::secret_is_set(&apifox::private_token_secret_name(&server)),
            server,
        ),
        Err(_) => (false, String::new()),
    }
}
fn config_state(ctx: &Invocation) -> Result<Value, Error> {
    let config = load_config(ctx)?;
    let (private_set, private_server) = private_token_state_for(&config.private_api_url);
    Ok(json!({
        "op": "config",
        "config": config,
        "uiPrefs": load_ui_prefs(),
        "tokenSet": host::secret_is_set("apifox_token"),
        "privateTokenSet": private_set,
        "privateTokenServer": private_server,
        "projectRoot": project(ctx)?.root()?,
        "syncedFingerprints": load_sync_fingerprints(&project(ctx)?.root()?),
    }))
}
fn take_pending_focus(root: &str) -> Option<(String, Option<String>)> {
    PENDING_FOCUS.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.as_ref().is_some_and(|(r, _, _)| r == root) {
            let (_, op_id, tab) = guard.take().unwrap();
            Some((op_id, tab))
        } else {
            None
        }
    })
}

fn panel_context(ctx: &Invocation) -> Result<Value, Error> {
    if ctx.project().is_some() {
        let mut state = config_state(ctx)?;
        let root = project(ctx)?.root()?;
        match crate::snapshot::load(&root) {
            Ok(snapshot) => state["snapshot"] = json!(snapshot),
            Err(error) => {
                state["snapshot"] = Value::Null;
                state["snapshotError"] = json!(error.to_string());
            }
        }
        if let Some((op_id, tab)) = take_pending_focus(&root) {
            state["focusOperationId"] = json!(op_id);
            if let Some(tab) = tab {
                state["focusTab"] = json!(tab);
            }
        }
        Ok(state)
    } else {
        Ok(json!({
            "op": "config",
            "config": Config::default(),
            "uiPrefs": load_ui_prefs(),
            "tokenSet": false,
            "projectRoot": null
        }))
    }
}
fn relative(root: &str, path: &str) -> String {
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
struct ProjectSources {
    classes: Vec<source::Class>,
    settings: crate::project::ProjectSettings,
    warnings: Vec<String>,
    broken_sources: Vec<source::BrokenSource>,
    rule_warnings: Vec<crate::rules::RuleWarning>,
    config_notices: Vec<String>,
    rule_prefixes: std::collections::BTreeMap<String, String>,
}

fn load_rule_files(
    project: &host::Project,
    root: &str,
    classes: &mut [source::Class],
) -> Result<
    (
        Vec<crate::rules::RuleWarning>,
        std::collections::BTreeMap<String, String>,
    ),
    Error,
> {
    // 保留宿主返回的读取路径，相对路径只用于模块归属和诊断。
    let mut found = std::collections::BTreeMap::new();
    for path in project.find_files("**/.apifox-helper.properties", 200)? {
        let rel = relative(root, &path);
        if !source::ignored_path(&rel) {
            found.insert(rel, path);
        }
    }
    if project.exists(".apifox-helper.properties")? {
        found
            .entry(".apifox-helper.properties".into())
            .or_insert_with(|| ".apifox-helper.properties".into());
    }
    let mut candidates: Vec<_> = found
        .into_iter()
        .filter_map(|(rel, path)| {
            let module_path = if rel == ".apifox-helper.properties" {
                String::new()
            } else {
                rel.strip_suffix("/.apifox-helper.properties")?.to_owned()
            };
            Some((rel, module_path, path))
        })
        .collect();
    candidates.sort_by(|a, b| {
        let depth = |m: &str| m.matches('/').count() + usize::from(!m.is_empty());
        (depth(&a.1), &a.1).cmp(&(depth(&b.1), &b.1))
    });

    let mut warnings = Vec::new();
    let mut rule_prefixes = std::collections::BTreeMap::new();
    for (rel, module_path, path) in candidates {
        let text = project.read_file(&path)?;
        let outcome = if module_path.is_empty() {
            crate::rules::apply_with_prefix(classes, &text)
        } else {
            let prefix_dir = format!("{module_path}/");
            let indices: Vec<usize> = classes
                .iter()
                .enumerate()
                .filter_map(|(idx, c)| c.path.starts_with(&prefix_dir).then_some(idx))
                .collect();
            let mut subset: Vec<source::Class> = indices
                .iter()
                .map(|&idx| std::mem::take(&mut classes[idx]))
                .collect();
            let outcome = crate::rules::apply_with_prefix(&mut subset, &text);
            for (idx, class) in indices.into_iter().zip(subset) {
                classes[idx] = class;
            }
            outcome
        };
        for w in outcome.warnings {
            let message = if module_path.is_empty() {
                w
            } else {
                format!("{rel}：{w}")
            };
            warnings.push(crate::rules::RuleWarning {
                dir: module_path.clone(),
                message,
            });
        }
        if let Some(prefix) = outcome.class_prefix_path {
            rule_prefixes.insert(module_path, prefix);
        }
    }
    Ok((warnings, rule_prefixes))
}

fn cancelled_error(stage: &str, err: Error) -> Error {
    match err {
        Error::Cancelled => Error::Failed(format!(
            "操作已取消或超时（阶段：{stage}）。如未手动取消，请重试"
        )),
        other => other,
    }
}

fn set_stage(stage: &mut Option<&mut &'static str>, value: &'static str) {
    if let Some(slot) = stage.as_deref_mut() {
        *slot = value;
    }
}

fn load_project_sources(
    project: &host::Project,
    root: &str,
    strict_syntax: bool,
    task: Option<&host::Task>,
    mut stage: Option<&mut &'static str>,
) -> Result<ProjectSources, Error> {
    set_stage(&mut stage, "发现项目源码");
    if task.is_some_and(|t| t.is_cancelled()) {
        return Err(Error::Cancelled);
    }
    let mut paths = project.find_files("**/*.java", FILE_LIMIT)?;
    let kt = project.find_files("**/*.kt", FILE_LIMIT)?;
    if paths.len() >= FILE_LIMIT as usize || kt.len() >= FILE_LIMIT as usize {
        return Err("项目源码超过扫描上限，请拆分项目后导出，避免产生不完整文档".into());
    }
    paths.extend(kt);
    paths.sort();
    paths.dedup();
    let production_paths: Vec<String> = paths
        .into_iter()
        .filter(|p| source::production_source(&relative(root, p)))
        .collect();
    let total = production_paths.len();
    let mut classes = Vec::new();
    let mut syntax_warnings = Vec::new();
    let mut broken_sources = Vec::new();
    let mut settings = crate::project::ProjectSettings::default();
    let mut bytes = 0;
    set_stage(&mut stage, "解析项目源码");
    if total > 0
        && let Some(task) = task
    {
        task.report(0, Some(total as u32), Some("正在解析项目源码..."));
    }
    for (i, path) in production_paths.iter().enumerate() {
        if task.is_some_and(|t| t.is_cancelled()) {
            return Err(Error::Cancelled);
        }
        // read_file 已优先读取未保存缓冲区；恢复的标签页不一定有版本化内存文档。
        let text = project.read_file(path)?;
        bytes += text.len();
        if bytes > MAX_SOURCE_BYTES {
            return Err("源码大小超过 64 MiB，已停止导出".into());
        }
        let rel = relative(root, path);
        match source::parse_checked(&rel, &text) {
            Ok(parsed) => {
                classes.extend(parsed);
                settings.java(&text);
            }
            Err(issues) => {
                if strict_syntax {
                    let msg = format!(
                        "源码语法未完成：{}（{}），请完成源码编辑后重新扫描",
                        issues.join("；"),
                        rel
                    );
                    settings.broken_java(&rel, &text, msg.clone());
                    broken_sources.push(source::broken_source_summary(&rel, &text, msg.clone()));
                    syntax_warnings.push(msg);
                }
            }
        }
        if let Some(task) = task
            && (i == 0 || (i + 1) % 16 == 0 || i + 1 == total)
        {
            task.report((i + 1) as u32, Some(total as u32), Some(&rel));
        }
    }
    let (rule_warnings, rule_prefixes) = load_rule_files(project, root, &mut classes)?;
    let mut warnings = syntax_warnings;
    warnings.extend(rule_warnings.iter().map(|rw| rw.message.clone()));
    set_stage(&mut stage, "读取应用配置文件");
    if let Some(task) = task {
        task.report(0, None, Some("正在读取应用配置文件..."));
    }
    let mut config_notices = Vec::new();
    for glob in [
        "**/application.yml",
        "**/application.yaml",
        "**/application.properties",
    ] {
        if task.is_some_and(|t| t.is_cancelled()) {
            return Err(Error::Cancelled);
        }
        let files = project.find_files(glob, 1000)?;
        if files.len() >= 1000 {
            return Err("基础配置文件超过扫描上限".into());
        }
        for path in files {
            let rel = relative(root, &path);
            if source::ignored_path(&rel) {
                continue;
            }
            let text = project.read_file(&path)?;
            if let Err(error) = settings.config(&rel, &text) {
                config_notices.push(error);
            }
        }
    }
    // 即使语法完整，跨模块同名类也需要按声明依赖选择。普通项目避免额外读取构建文件。
    let mut owners = std::collections::HashMap::new();
    if !broken_sources.is_empty()
        || classes.iter().any(|class| {
            let module = crate::schema::source_module_path(&class.path);
            owners
                .insert((&class.package, &class.name), module)
                .is_some_and(|prev| prev != module)
        })
    {
        let mut deps = crate::external::collect_workspace_module_deps(project, root, task)?;
        // 空集合表示已检查该模块，但没有可确认的生产依赖。未扫描构建文件的轻量入口仍可区分。
        for class in &classes {
            let module = crate::schema::source_module_path(&class.path);
            if !deps.contains_key(module) {
                deps.insert(module.to_owned(), BTreeSet::new());
            }
        }
        settings.set_module_deps(deps);
    }
    Ok(ProjectSources {
        classes,
        settings,
        warnings,
        broken_sources,
        rule_warnings,
        config_notices,
        rule_prefixes,
    })
}

fn looks_like_endpoint_file(text: &str) -> bool {
    [
        "RestController",
        "Controller",
        "FeignClient",
        "Mapping",
        "@Path",
        "@GET",
        "@POST",
        "@PUT",
        "@DELETE",
        "@PATCH",
        "@HEAD",
        "@OPTIONS",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

fn push_simple_type_names(raw: &str, out: &mut std::collections::HashSet<String>) {
    let head = raw.split('<').next().unwrap_or(raw).trim();
    if head.is_empty() {
        return;
    }
    for seg in head.split('.') {
        let seg = seg.trim();
        if seg.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            out.insert(seg.to_string());
        }
    }
}

fn collect_endpoint_related_names(classes: &[source::Class]) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    for c in classes {
        for base in c.bases.iter().chain(&c.interfaces) {
            push_simple_type_names(base, &mut names);
        }
        for imp in &c.static_imports {
            let parts: Vec<&str> = imp.split('.').collect();
            if parts.len() >= 2 {
                let owner = parts[parts.len() - 2].trim();
                if owner
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_uppercase())
                {
                    names.insert(owner.to_string());
                }
            }
        }
        for ann in c
            .annotations
            .iter()
            .chain(c.methods.iter().flat_map(|m| m.annotations.iter()))
        {
            if matches!(
                ann.name.as_str(),
                "RequestMapping"
                    | "GetMapping"
                    | "PostMapping"
                    | "PutMapping"
                    | "DeleteMapping"
                    | "PatchMapping"
                    | "Path"
            ) {
                for expr in ann.args.values().flatten() {
                    for token in expr.split(|ch: char| {
                        !ch.is_ascii_alphanumeric() && ch != '_' && ch != '.' && ch != '$'
                    }) {
                        if let Some((owner, _)) = token.split_once('.') {
                            let owner = owner.trim();
                            if owner
                                .chars()
                                .next()
                                .is_some_and(|ch| ch.is_ascii_uppercase())
                            {
                                names.insert(owner.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    names
}

fn load_endpoint_sources(project: &host::Project, root: &str) -> Result<ProjectSources, Error> {
    let mut paths = project.find_files("**/*.java", FILE_LIMIT)?;
    let kt = project.find_files("**/*.kt", FILE_LIMIT)?;
    if paths.len() >= FILE_LIMIT as usize || kt.len() >= FILE_LIMIT as usize {
        return Err("项目源码超过扫描上限，请拆分项目后导出，避免产生不完整文档".into());
    }
    paths.extend(kt);
    paths.sort();
    paths.dedup();
    let production_paths: Vec<String> = paths
        .into_iter()
        .filter(|p| source::production_source(&relative(root, p)))
        .collect();

    let mut classes = Vec::new();
    let mut bytes = 0usize;
    let mut parsed_count = 0usize;
    let mut unparsed_by_stem: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();

    for path in production_paths {
        let text = project.read_file(&path)?;
        bytes += text.len();
        if bytes > MAX_SOURCE_BYTES {
            return Err("源码大小超过 64 MiB，已停止导出".into());
        }
        let rel = relative(root, &path);
        if looks_like_endpoint_file(&text) && parsed_count < MAX_ENDPOINT_PARSE_FILES {
            parsed_count += 1;
            if let Ok(parsed) = source::parse_checked(&rel, &text) {
                classes.extend(parsed);
            }
        } else if let Some(stem) = rel
            .rsplit('/')
            .next()
            .and_then(|f| f.rsplit_once('.'))
            .map(|(s, _)| s.to_string())
        {
            unparsed_by_stem.entry(stem).or_default().push(path);
        }
    }

    let mut frontier_start = 0usize;
    let mut extra_parsed = 0usize;
    for _ in 0..4 {
        if frontier_start >= classes.len() || extra_parsed >= MAX_ENDPOINT_EXTRA_FILES {
            break;
        }
        let candidates = collect_endpoint_related_names(&classes[frontier_start..]);
        frontier_start = classes.len();
        for name in candidates {
            if extra_parsed >= MAX_ENDPOINT_EXTRA_FILES {
                break;
            }
            if let Some(candidate_paths) = unparsed_by_stem.remove(&name) {
                for path in candidate_paths {
                    if extra_parsed >= MAX_ENDPOINT_EXTRA_FILES {
                        break;
                    }
                    extra_parsed += 1;
                    if let Ok(text) = project.read_file(&path)
                        && let Ok(parsed) = source::parse_checked(&relative(root, &path), &text)
                    {
                        classes.extend(parsed);
                    }
                }
            }
        }
    }

    let (rule_warnings, rule_prefixes) = load_rule_files(project, root, &mut classes)?;
    let warnings = rule_warnings.iter().map(|rw| rw.message.clone()).collect();
    let mut settings = crate::project::ProjectSettings::default();
    let mut config_notices = Vec::new();
    for glob in [
        "**/application.yml",
        "**/application.yaml",
        "**/application.properties",
    ] {
        let files = project.find_files(glob, 1000)?;
        if files.len() >= 1000 {
            return Err("基础配置文件超过扫描上限".into());
        }
        for path in files {
            let rel = relative(root, &path);
            if source::ignored_path(&rel) {
                continue;
            }
            let text = project.read_file(&path)?;
            if let Err(error) = settings.config(&rel, &text) {
                config_notices.push(error);
            }
        }
    }
    Ok(ProjectSources {
        classes,
        settings,
        warnings,
        broken_sources: Vec::new(),
        rule_warnings,
        config_notices,
        rule_prefixes,
    })
}

pub fn scan(ctx: &Invocation, scope_name: &str) -> Result<Export, Error> {
    let task = host::begin_task("解析 API 和数据模型", true);
    let mut stage = "发现项目源码";
    scan_with_task(ctx, scope_name, &task, &mut stage)
}

fn scan_with_task(
    ctx: &Invocation,
    scope_name: &str,
    task: &host::Task,
    stage: &mut &'static str,
) -> Result<Export, Error> {
    *stage = "读取项目配置";
    let project = project(ctx)?;
    let root = project.root()?;
    let config = load_config(ctx)?;
    task.report(0, None, Some("正在发现项目源码..."));
    let ProjectSources {
        mut classes,
        settings,
        warnings,
        broken_sources,
        rule_warnings,
        config_notices,
        rule_prefixes,
    } = load_project_sources(&project, &root, true, Some(task), Some(stage))?;
    let mut scope = Scope::default();
    match scope_name {
        "project" => (),
        "method" => {
            let editor = ctx
                .editor()
                .ok_or("请先打开 Controller 并将光标放在接口方法内")?;
            let selections = editor.selections()?;
            let line = selections.first().map(|s| s.start.line).unwrap_or(0);
            scope.method_line = Some((relative(&root, &editor.path()), line));
        }
        "selection" => {
            scope.paths = ctx
                .selected_paths()
                .iter()
                .map(|p| relative(&root, p))
                .collect();
            if scope.paths.iter().any(|p| p.is_empty() || p == ".") {
                scope.paths.clear();
            } else if scope.paths.is_empty() {
                if let Some(e) = ctx.editor() {
                    scope.paths.push(relative(&root, &e.path()));
                } else {
                    return Err("请选中 Controller 文件或目录".into());
                }
            }
        }
        _ => return Err("无效的扫描范围".into()),
    }
    *stage = "解析外部依赖类型";
    let ext = crate::external::resolve_external_classes_with_task(
        &project,
        &root,
        &classes,
        &scope,
        Some(task),
    )?;
    if !ext.classes.is_empty() {
        classes.extend(ext.classes);
    }
    if task.is_cancelled() {
        return Err(Error::Cancelled);
    }
    *stage = "生成 OpenAPI 文档";
    task.report(0, None, Some("正在生成 OpenAPI 文档..."));
    let mut export = openapi::generate_with_diagnostics(
        &classes,
        &scope,
        &config.title,
        &settings.finish(),
        &broken_sources,
        &rule_warnings,
    );
    if ext.resolved_count > 0 {
        let notice = match (ext.jar_count > 0, ext.javap_count > 0) {
            (true, true) => format!(
                "已从本地依赖仓库（{} 个 JAR）与 Maven/javap 解析 {} 个外部类型",
                ext.jar_count, ext.resolved_count
            ),
            (true, false) => format!(
                "已从本地依赖仓库解析 {} 个外部类型（{} 个 JAR）",
                ext.resolved_count, ext.jar_count
            ),
            (false, true) => format!("已通过 Maven/javap 解析 {} 个外部类型", ext.resolved_count),
            (false, false) => format!("已解析 {} 个外部类型", ext.resolved_count),
        };
        export.notices.push(notice);
    }
    export.notices.extend(config_notices);
    if task.is_cancelled() {
        return Err(Error::Cancelled);
    }
    *stage = "读取模块构建配置";
    task.report(0, None, Some("正在读取模块构建配置..."));
    let mut modules = std::collections::BTreeMap::new();
    for endpoint in &mut export.endpoints {
        if !modules.contains_key(&endpoint.module_path) {
            if task.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let pom = if endpoint.module_path.is_empty() {
                "pom.xml".to_string()
            } else {
                format!("{}/pom.xml", endpoint.module_path)
            };
            let name = if project.exists(&pom)? {
                crate::navigation::pom_artifact_id(&project.read_file(&pom)?)
            } else {
                let gradle_files: &[&str] = if endpoint.module_path.is_empty() {
                    &[
                        "settings.gradle.kts",
                        "settings.gradle",
                        "build.gradle.kts",
                        "build.gradle",
                    ]
                } else {
                    &["build.gradle.kts", "build.gradle"]
                };
                let mut found = None;
                for gf in gradle_files {
                    let candidate = if endpoint.module_path.is_empty() {
                        (*gf).to_string()
                    } else {
                        format!("{}/{gf}", endpoint.module_path)
                    };
                    if project.exists(&candidate)? {
                        found =
                            crate::navigation::gradle_project_name(&project.read_file(&candidate)?);
                        if found.is_some() {
                            break;
                        }
                    }
                }
                found
            };
            modules.insert(
                endpoint.module_path.clone(),
                name.unwrap_or_else(|| endpoint.module.clone()),
            );
        }
        if let Some(name) = modules.get(&endpoint.module_path) {
            endpoint.module = name.clone();
        }
    }
    let mut seen_warnings: std::collections::HashSet<String> =
        export.warnings.iter().cloned().collect();
    if scope_name == "project" {
        for msg in warnings {
            if seen_warnings.insert(msg.clone()) {
                export.warnings.push(msg);
            }
        }
    } else {
        let mut selected_files: std::collections::BTreeSet<&str> = BTreeSet::new();
        let mut selected_controller_files: std::collections::BTreeSet<&str> = BTreeSet::new();
        for ep in &export.endpoints {
            selected_files.insert(ep.file.as_str());
            selected_controller_files.insert(ep.file.as_str());
            if let Some(decl) = ep.declaration_file.as_deref() {
                selected_files.insert(decl);
            }
        }
        let selected_modules: std::collections::BTreeSet<&str> = export
            .endpoints
            .iter()
            .map(|ep| ep.module_path.as_str())
            .collect();
        for msg in warnings {
            if warning_applies_to_selection(
                &msg,
                Some(&scope),
                &selected_files,
                &selected_controller_files,
                &selected_modules,
            ) && seen_warnings.insert(msg.clone())
            {
                export.warnings.push(msg);
            }
        }
    }
    export.rule_prefixes = rule_prefixes;
    if export.endpoints.is_empty() {
        return Err(format!(
            "当前范围未识别到接口，请检查 Spring/JAX-RS 注解和光标位置。{}",
            export.warnings.first().map(String::as_str).unwrap_or("")
        )
        .into());
    }
    Ok(export)
}
fn write_export_with_task(
    ctx: &Invocation,
    export: &Export,
    format: crate::export::Format,
    task: Option<&host::Task>,
    stage: &mut &'static str,
) -> Result<String, Error> {
    let p = project(ctx)?;
    let path = format.path();
    if p.exists(path)? {
        if task.is_some_and(|t| t.is_cancelled()) {
            return Err(Error::Cancelled);
        }
        *stage = "等待覆盖确认弹窗";
        if let Some(t) = task {
            t.report(0, None, Some("等待确认覆盖文件..."));
        }
        if !host::confirm(
            "覆盖 OpenAPI 文件",
            &format!("将覆盖项目中的 {path}，是否继续？"),
        )? {
            return Err(Error::Failed("已取消覆盖导出文件".into()));
        }
    }
    *stage = "写入 OpenAPI 文件";
    if let Some(t) = task {
        t.report(0, None, Some("正在写入 OpenAPI 文件..."));
    }
    p.write_file(path, &format.render(&export.document)?)?;
    Ok(format!(
        "已导出 {} 个接口到 {path}；{} 条错误，{} 条结构提示",
        export.endpoints.len(),
        export.warnings.len(),
        export.notices.len()
    ))
}
fn is_unresolved_type_warning(msg: &str) -> bool {
    msg.starts_with("无法解析类型 ") || msg.starts_with("无法解析父类型 ")
}

pub struct UploadBatch {
    pub config: Config,
    pub document: Value,
    pub label: String,
    pub endpoint_count: usize,
    pub prefixes: Vec<String>,
    pub fingerprints: Vec<(String, String)>,
}

pub fn effective_upload_prefix<'a>(
    config: &'a Config,
    rule_prefixes: &'a std::collections::BTreeMap<String, String>,
    module_path: &str,
) -> &'a str {
    if let Some(target) = config.module_settings.get(module_path)
        && !target.prefix.is_empty()
    {
        return target.prefix.as_str();
    }
    if let Some(prefix) = rule_prefixes.get(module_path) {
        return prefix.as_str();
    }
    let mut current = module_path;
    while let Some((parent, _)) = current.rsplit_once('/') {
        if let Some(prefix) = rule_prefixes.get(parent) {
            return prefix.as_str();
        }
        current = parent;
    }
    rule_prefixes.get("").map(String::as_str).unwrap_or("")
}

fn join_upload_path(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        return path.to_owned();
    }
    let body = path.trim_start_matches('/');
    if body.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}/{body}")
    }
}

fn batch_label(target: Option<u64>, endpoints: &[&openapi::Endpoint]) -> String {
    let names: BTreeSet<&str> = endpoints
        .iter()
        .map(|ep| {
            if ep.module.is_empty() {
                "根项目"
            } else {
                ep.module.as_str()
            }
        })
        .collect();
    let local = names.into_iter().collect::<Vec<_>>().join("、");
    let remote = match target {
        Some(id) => format!("Apifox 模块 {id}"),
        None => "默认模块".into(),
    };
    format!("{local} → {remote}")
}

/// 同一路由可能对应多个模块，分批之前必须从全部选中操作追踪引用。
fn prune_unreferenced_schemas<'a>(
    document: &mut Value,
    endpoints: impl IntoIterator<Item = &'a openapi::Endpoint>,
) {
    let mut needed = BTreeSet::new();
    let mut pending: Vec<&Value> = endpoints.into_iter().map(|ep| &ep.operation).collect();
    let schemas_map = document["components"]["schemas"].as_object();
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(map) => {
                if let Some(name) = map
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|r| r.strip_prefix("#/components/schemas/"))
                    && needed.insert(name.to_string())
                    && let Some(schema) = schemas_map.and_then(|m| m.get(name))
                {
                    pending.push(schema);
                }
                pending.extend(map.values());
            }
            Value::Array(items) => pending.extend(items),
            _ => (),
        }
    }
    if let Some(schemas) = document["components"]["schemas"].as_object_mut() {
        schemas.retain(|name, _| needed.contains(name));
    }
}

/// 按本地模块映射的目标 Apifox 模块分批；未映射或单模块无前缀时保持单次上传。
pub fn upload_batches(config: &Config, export: &Export) -> Result<Vec<UploadBatch>, Error> {
    let mut groups: std::collections::BTreeMap<Option<u64>, Vec<&openapi::Endpoint>> =
        std::collections::BTreeMap::new();
    for ep in &export.endpoints {
        let target = config.module_settings.get(&ep.module_path);
        let mapped_module = match target {
            Some(t) => t.module_id()?,
            None => None,
        };
        groups
            .entry(mapped_module.or(config.module))
            .or_default()
            .push(ep);
    }
    if groups.is_empty() {
        groups.insert(config.module, Vec::new());
    }
    let single = groups.len() == 1;
    let mut batches = Vec::new();
    for (target, endpoints) in groups {
        let reuse_document = single
            && target == config.module
            && endpoints.iter().all(|ep| {
                effective_upload_prefix(config, &export.rule_prefixes, &ep.module_path).is_empty()
            });
        let mut paths = json!({});
        let mut prefixes = BTreeSet::new();
        let mut seen_routes: std::collections::BTreeMap<(String, String), String> =
            std::collections::BTreeMap::new();
        for ep in &endpoints {
            let prefix = effective_upload_prefix(config, &export.rule_prefixes, &ep.module_path);
            if !prefix.is_empty() {
                prefixes.insert(prefix.to_owned());
            }
            let path = join_upload_path(prefix, &ep.path);
            let method = ep.method.to_lowercase();
            let owner = endpoint_route_owner(ep);
            if let Some(prev) = seen_routes.insert((path.clone(), method.clone()), owner.clone()) {
                return Err(Error::Invalid(format!(
                    "按模块映射拼接路径前缀后发生路由冲突：{} {}（{} 与 {}），请调整路径前缀或目标 Apifox 模块后再同步",
                    ep.method, path, prev, owner
                )));
            }
            if !reuse_document {
                paths[&path][method] = ep.operation.clone();
            }
        }
        let mut document = export.document.clone();
        if !reuse_document {
            document["paths"] = paths;
            prune_unreferenced_schemas(&mut document, endpoints.iter().copied());
        }
        let mut batch_config = config.clone();
        batch_config.module = target;
        let fingerprints: Vec<(String, String)> = endpoints
            .iter()
            .filter_map(|ep| {
                let op_id = ep.operation["operationId"].as_str()?;
                (!ep.fingerprint.is_empty()).then(|| (op_id.to_string(), ep.fingerprint.clone()))
            })
            .collect();
        batches.push(UploadBatch {
            config: batch_config,
            document,
            label: batch_label(target, &endpoints),
            endpoint_count: endpoints.len(),
            prefixes: prefixes.into_iter().collect(),
            fingerprints,
        });
    }
    Ok(batches)
}

fn endpoint_route_owner(ep: &openapi::Endpoint) -> String {
    if ep.module_path.is_empty() {
        ep.handler.clone()
    } else {
        format!("{}（{}）", ep.handler, ep.module_path)
    }
}

fn run_upload_batches(batches: &[UploadBatch], task: Option<&host::Task>) -> Result<String, Error> {
    if batches.len() == 1 {
        return apifox::upload(&batches[0].config, &batches[0].document);
    }
    let mut done: Vec<String> = Vec::new();
    for (index, batch) in batches.iter().enumerate() {
        if task.is_some_and(|t| t.is_cancelled()) {
            if !done.is_empty() {
                return Err(Error::Failed(format!(
                    "已完成 {}；第 {}/{} 批（{}）开始前已取消",
                    done.join("；"),
                    index + 1,
                    batches.len(),
                    batch.label
                )));
            }
            return Err(Error::Cancelled);
        }
        if let Some(t) = task {
            t.report(
                index as u32,
                Some(batches.len() as u32),
                Some(&format!("正在上传 {}...", batch.label)),
            );
        }
        match apifox::upload(&batch.config, &batch.document) {
            Ok(summary) => done.push(format!("{}：{}", batch.label, summary)),
            Err(error) => {
                let prior = if done.is_empty() {
                    String::new()
                } else {
                    format!("已完成 {}；", done.join("；"))
                };
                return Err(Error::Failed(format!(
                    "{prior}第 {}/{} 批（{}）同步失败：{error}",
                    index + 1,
                    batches.len(),
                    batch.label
                )));
            }
        }
    }
    Ok(done.join("；"))
}

fn prepare_upload_confirmation(
    ctx: &Invocation,
    export: &Export,
) -> Result<(Vec<UploadBatch>, String), Error> {
    let (unresolved, blocking): (Vec<&String>, Vec<&String>) = export
        .warnings
        .iter()
        .partition(|w| is_unresolved_type_warning(w));
    if !blocking.is_empty() {
        return Err(format!(
            "存在 {} 条未解决的解析提示，已阻止上传。请在侧栏预览并修正，或导出 OpenAPI 手动检查。首条：{}",
            blocking.len(),
            blocking[0]
        )
        .into());
    }
    let config = load_config(ctx)?;
    config.validate()?;
    let batches = upload_batches(&config, export)?;
    let unresolved_note = if unresolved.is_empty() {
        String::new()
    } else {
        format!(
            " 注意：包含 {} 条未解析类型（将按开放对象结构上传，首条：{}），若 Apifox 服务端已有手工字段且开启覆盖策略可能被覆盖。",
            unresolved.len(),
            unresolved[0]
        )
    };
    let plan_note = if batches.len() > 1
        || batches
            .iter()
            .any(|b| !b.prefixes.is_empty() || b.config.module != config.module)
    {
        let details: Vec<String> = batches
            .iter()
            .map(|b| {
                let prefix_note = if b.prefixes.is_empty() {
                    String::new()
                } else {
                    format!("，路径前缀 {}", b.prefixes.join("、"))
                };
                format!("{}（{} 个接口{prefix_note}）", b.label, b.endpoint_count)
            })
            .collect();
        if batches.len() > 1 {
            format!(
                " 按模块映射分 {} 批同步：{}。",
                batches.len(),
                details.join("；")
            )
        } else {
            format!(" 目标模块映射：{}。", details.join("；"))
        }
    } else {
        String::new()
    };
    let preview_lines: Vec<String> = export
        .endpoints
        .iter()
        .take(10)
        .map(|ep| format!("- {} {}", ep.method, ep.path))
        .collect();
    let preview_note = if preview_lines.is_empty() {
        String::new()
    } else if export.endpoints.len() > 10 {
        format!(
            "\n接口明细：\n{}\n… 等共 {} 个接口",
            preview_lines.join("\n"),
            export.endpoints.len()
        )
    } else {
        format!("\n接口明细：\n{}", preview_lines.join("\n"))
    };
    let body = format!(
        "目标服务器：{}。将 {} 个接口及其数据模型同步到项目 {}，目标接口目录 {}，覆盖策略 {}。有 {} 条结构提示，请核对预览；源码未确定的动态字段或泛型保持开放结构。{}{}是否继续？{preview_note}",
        config.server()?,
        export.endpoints.len(),
        config.project_id,
        config
            .endpoint_folder
            .map(|n| n.to_string())
            .unwrap_or_else(|| "根目录".into()),
        config.overwrite,
        export.notices.len(),
        unresolved_note,
        plan_note
    );
    Ok((batches, body))
}

fn confirm_upload_with_task(
    ctx: &Invocation,
    export: &Export,
    task: Option<&host::Task>,
    stage: &mut &'static str,
) -> Result<Option<String>, Error> {
    *stage = "校验解析结果";
    let (batches, body) = prepare_upload_confirmation(ctx, export)?;
    if task.is_some_and(|t| t.is_cancelled()) {
        return Err(Error::Cancelled);
    }
    *stage = "等待同步确认弹窗";
    if let Some(t) = task {
        t.report(0, None, Some("等待确认同步..."));
    }
    if !host::confirm("同步到 Apifox", &body)? {
        return Ok(None);
    }
    if task.is_some_and(|t| t.is_cancelled()) {
        return Err(Error::Cancelled);
    }
    *stage = "上传 OpenAPI 到 Apifox";
    if let Some(t) = task {
        t.report(0, None, Some("正在上传到 Apifox..."));
    }
    let summary = run_upload_batches(&batches, task)?;
    if let Ok(root) = project(ctx).and_then(|p| p.root()) {
        record_sync_fingerprints(&root, &batches);
    }
    Ok(Some(format!("同步完成：{summary}")))
}
fn configure(ctx: &Invocation) -> Result<Option<String>, Error> {
    let mut c = load_config(ctx)?;
    let Some(id) = host::input("Apifox 项目 ID（项目设置 → 基本设置）", Some(&c.project_id))?
    else {
        return Ok(None);
    };
    c.set_project_id(&id);
    let Some(folder) = host::input(
        "接口目录 ID（留空为根目录）",
        c.endpoint_folder.map(|v| v.to_string()).as_deref(),
    )?
    else {
        return Ok(None);
    };
    c.endpoint_folder = if folder.trim().is_empty() {
        None
    } else {
        Some(
            folder
                .trim()
                .parse()
                .map_err(|_| Error::Invalid("目录 ID 必须是数字".into()))?,
        )
    };
    c.validate()?;
    host::storage::set(
        &key(ctx)?,
        &serde_json::to_string(&c).map_err(|e| Error::Invalid(e.to_string()))?,
    )?;
    if let Err(err) = apifox::ensure_token_ready(&c) {
        host::notify(NotificationLevel::Info, "Apifox Helper", &err.to_string());
    }
    Ok(Some("Apifox 项目配置已保存".into()))
}
pub fn schema_example(doc: &Value, schema: &Value) -> Value {
    fn inner(doc: &Value, schema: &Value, seen: &mut BTreeSet<String>, depth: usize) -> Value {
        if depth > 12 {
            return Value::Null;
        }
        if let Some(ex) = schema.get("example") {
            return ex.clone();
        }
        if let Some(def) = schema.get("default") {
            return def.clone();
        }
        if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
            if !seen.insert(r.to_string()) {
                return Value::Null;
            }
            let out = r
                .strip_prefix('#')
                .and_then(|ptr| doc.pointer(ptr))
                .map(|target| inner(doc, target, seen, depth + 1))
                .unwrap_or(Value::Null);
            seen.remove(r);
            return out;
        }
        if let Some(items) = schema.get("allOf").and_then(Value::as_array) {
            let mut merged = serde_json::Map::new();
            for item in items {
                if let Value::Object(map) = inner(doc, item, seen, depth + 1) {
                    merged.extend(map);
                }
            }
            return Value::Object(merged);
        }
        if let Some(vals) = schema.get("enum").and_then(Value::as_array)
            && let Some(first) = vals.first()
        {
            return first.clone();
        }
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            let mut out = serde_json::Map::new();
            for (k, v) in props {
                if v.get("readOnly") == Some(&Value::Bool(true)) {
                    continue;
                }
                out.insert(k.clone(), inner(doc, v, seen, depth + 1));
            }
            return Value::Object(out);
        }
        if let Some(item_schema) = schema.get("items") {
            return json!([inner(doc, item_schema, seen, depth + 1)]);
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("string") => json!(""),
            Some("integer") | Some("number") => json!(0),
            Some("boolean") => json!(false),
            Some("object") => json!({}),
            _ => Value::Null,
        }
    }
    inner(doc, schema, &mut BTreeSet::new(), 0)
}
pub fn url_origin(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    Some(format!("{scheme}://{host}:{port}"))
}

const CROSS_ORIGIN_SAFE_HEADERS: &[&str] = &[
    "accept",
    "accept-charset",
    "accept-encoding",
    "accept-language",
    "cache-control",
    "content-encoding",
    "content-language",
    "content-type",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-unmodified-since",
    "pragma",
    "traceparent",
    "tracestate",
    "x-correlation-id",
    "x-request-id",
    "x-trace",
    "x-trace-id",
];

pub fn is_non_sensitive_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    CROSS_ORIGIN_SAFE_HEADERS.contains(&lower.as_str())
}

pub fn is_credential_header(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && !is_non_sensitive_header(trimmed)
}

fn strip_credential_headers_json(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(trimmed) else {
        return String::new();
    };
    map.retain(|k, _| !is_credential_header(k));
    if map.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&Value::Object(map)).unwrap_or_default()
    }
}

pub fn resolve_debug_defaults_with_origin(
    config: &Config,
    module_path: &str,
    detected_url: &str,
) -> (String, String, Option<String>) {
    let active = config.active_debug_env.trim();
    if !active.is_empty()
        && let Some(env) = config.debug_envs.iter().find(|e| e.name.trim() == active)
    {
        let base = if env.base_url.trim().is_empty() {
            detected_url
        } else {
            env.base_url.trim()
        };
        let approved_origin = if !env.headers_origin.trim().is_empty() {
            url_origin(&env.headers_origin)
        } else {
            None
        };
        return (
            base.to_string(),
            env.global_headers.clone(),
            approved_origin,
        );
    }
    let manual = config
        .module_urls
        .get(module_path)
        .map(String::as_str)
        .unwrap_or_else(|| {
            if config.base_url == "http://localhost:8080" {
                ""
            } else {
                &config.base_url
            }
        });
    let base = if manual.is_empty() {
        detected_url
    } else {
        manual
    };
    let approved_origin = if !config.global_headers_origin.trim().is_empty() {
        url_origin(&config.global_headers_origin)
    } else {
        None
    };
    (
        base.to_string(),
        config.global_headers.clone(),
        approved_origin,
    )
}

pub fn resolve_debug_defaults(
    config: &Config,
    module_path: &str,
    detected_url: &str,
) -> (String, String) {
    let (base, raw_headers, approved_origin) =
        resolve_debug_defaults_with_origin(config, module_path, detected_url);
    let same_origin = approved_origin.is_some() && approved_origin == url_origin(&base);
    let effective_headers = if same_origin {
        raw_headers
    } else {
        strip_credential_headers_json(&raw_headers)
    };
    (base, effective_headers)
}

pub fn build_command_debug_headers(
    config: &Config,
    module_path: &str,
    detected_url: &str,
    submitted_url: &str,
) -> Vec<[String; 2]> {
    let (_base, default_headers, approved_origin) =
        resolve_debug_defaults_with_origin(config, module_path, detected_url);
    let same_origin = approved_origin.is_some() && approved_origin == url_origin(submitted_url);
    let mut headers = Vec::new();
    if !default_headers.trim().is_empty()
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(default_headers.trim())
    {
        for (k, v) in map {
            if !same_origin && is_credential_header(&k) {
                continue;
            }
            let s = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            headers.push([k, s]);
        }
    }
    headers.push(["Content-Type".into(), "application/json".into()]);
    headers
}

pub fn debug_request(v: &Value) -> Result<HttpRequest, Error> {
    let url = v["url"].as_str().ok_or("缺少请求地址")?;
    let parsed = url::Url::parse(url).map_err(|_| Error::Invalid("无效的请求地址".into()))?;
    if !["http", "https"].contains(&parsed.scheme())
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("调试仅支持不含内嵌凭据的 HTTP(S) URL".into());
    }
    let method = v["method"].as_str().unwrap_or("GET").to_uppercase();
    if ![
        "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE",
    ]
    .contains(&method.as_str())
    {
        return Err("不支持的 HTTP 方法".into());
    }
    let headers: Vec<(String, String)> =
        serde_json::from_value(v.get("headers").cloned().unwrap_or(json!([])))
            .map_err(|_| Error::Invalid("请求头必须是名称和值的数组".into()))?;
    if headers.iter().any(|(k, v)| {
        k.chars().any(char::is_control)
            || v.chars().any(char::is_control)
            || k.contains("{{secret:")
            || v.contains("{{secret:")
    }) {
        return Err("请求头无效，或试图将 Apifox 访问令牌用于接口调试".into());
    }
    if let Some(headers_origin) = v
        .get("headersOrigin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && url_origin(parsed.as_str()).as_deref() != Some(headers_origin)
        && headers.iter().any(|(k, _)| is_credential_header(k))
    {
        return Err(Error::Invalid(
            "目标地址与当前凭据请求头的协议、主机或端口不一致，已阻止发送；请重新确认请求头".into(),
        ));
    }
    let body = v["body"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.as_bytes().to_vec());
    if body.as_ref().is_some_and(|b| b.len() > 2 * 1024 * 1024) {
        return Err("请求体超过 2 MiB".into());
    }
    Ok(HttpRequest {
        method,
        url: parsed.to_string(),
        headers,
        body,
        timeout_ms: Some(30_000),
    })
}
fn execute_debug_request(req: &HttpRequest) -> Result<Value, Error> {
    let started = std::time::SystemTime::now();
    let response = host::fetch(req)?;
    let duration_ms = started.elapsed().map(|d| d.as_millis() as u64).ok();
    Ok(json!({
        "status": response.status,
        "headers": response.headers,
        "body": response.text(),
        "durationMs": duration_ms
    }))
}
fn send_debug(v: &Value) -> Result<Value, Error> {
    let req = debug_request(v)?;
    if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS")
        && !host::confirm(
            "发送调试请求",
            &format!(
                "{} {} 可能修改目标服务数据。是否发送？",
                req.method, req.url
            ),
        )?
    {
        return Err(Error::Failed("已取消发送调试请求".into()));
    }
    execute_debug_request(&req)
}
fn json_escaped_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

pub fn encode_view_messages(
    value: Value,
    max_message_bytes: usize,
    max_chunk_encoded_bytes: usize,
) -> Vec<String> {
    let serialized = value.to_string();
    if serialized.len() <= max_message_bytes {
        return vec![serialized];
    }
    let chunk_limit = max_chunk_encoded_bytes.max(16);
    let mut slices = Vec::new();
    let mut start = 0;
    while start < serialized.len() {
        let rest = &serialized[start..];
        let mut encoded = 0usize;
        let mut end_rel = 0usize;
        for (idx, ch) in rest.char_indices() {
            let char_len = json_escaped_len(ch);
            if idx > 0 && encoded + char_len > chunk_limit {
                break;
            }
            encoded += char_len;
            end_rel = idx + ch.len_utf8();
        }
        if end_rel == 0 {
            end_rel = rest.len();
        }
        slices.push(&rest[..end_rel]);
        start += end_rel;
    }
    let total = slices.len();
    slices
        .into_iter()
        .enumerate()
        .map(|(index, data)| {
            json!({
                "op": "chunk",
                "clientId": value["clientId"],
                "requestId": value["requestId"],
                "projectRoot": value["projectRoot"],
                "index": index,
                "total": total,
                "data": data,
            })
            .to_string()
        })
        .collect()
}

fn secret_target(target: Option<&str>) -> Result<(&'static str, &'static str), Error> {
    match target {
        Some("public") => Ok(("apifox_token", "Apifox Access Token")),
        Some("private") => Ok(("apifox_private_token", "Apifox Private Access Token")),
        _ => Err(Error::Invalid("未知的令牌类型".into())),
    }
}

fn map_secret_error(name: &str, err: Error) -> Error {
    match err {
        Error::Denied(_) => Error::Failed(format!(
            "未获得 secrets 权限。请在 OpenIDEA 的 Settings → Plugins → Apifox Helper for OpenIDEA 中允许 secrets 权限，或直接在该页面的 Secrets 中配置 {name}"
        )),
        other => other,
    }
}

fn post(value: Value) -> Result<(), Error> {
    for frame in encode_view_messages(value, MAX_VIEW_MESSAGE_BYTES, VIEW_CHUNK_ENCODED_BYTES) {
        host::post_view_message(VIEW, &frame)?;
    }
    Ok(())
}
fn cursor_endpoint_id(ctx: &Invocation) -> Option<(String, String)> {
    let proj = ctx.project()?;
    let root = proj.root().ok()?;
    let editor = ctx.editor()?;
    let rel = relative(&root, &editor.path());
    if !source::production_source(&rel) {
        return None;
    }
    let line = editor
        .selections()
        .ok()?
        .first()
        .map(|s| s.start.line)
        .unwrap_or(0);
    let text = editor
        .document()
        .map(|d| d.text)
        .or_else(|_| proj.read_file(&rel))
        .ok()?;
    let classes = source::parse(&rel, &text);
    if classes.is_empty() {
        return None;
    }
    if let Ok(Some(snap)) = crate::snapshot::load(&root) {
        if let Some(ep) = snap.export.endpoints.iter().find(|e| {
            (e.file == rel || e.declaration_file.as_deref() == Some(rel.as_str()))
                && e.line <= line
                && line <= e.end_line
        }) {
            return ep.operation["operationId"]
                .as_str()
                .map(|id| (root, id.to_string()));
        }
        for c in &classes {
            for m in &c.methods {
                if m.start_line <= line && m.end_line >= line {
                    let handler = format!("{}.{}", c.name, m.name);
                    if let Some(ep) = snap.export.endpoints.iter().find(|e| {
                        (e.file == rel || e.declaration_file.as_deref() == Some(rel.as_str()))
                            && e.handler == handler
                    }) {
                        return ep.operation["operationId"]
                            .as_str()
                            .map(|id| (root, id.to_string()));
                    }
                }
            }
        }
    }
    let single = openapi::generate(
        &classes,
        &Scope {
            method_line: Some((rel.clone(), line)),
            ..Default::default()
        },
        "",
    );
    if let Some(ep) = single.endpoints.first() {
        return ep.operation["operationId"]
            .as_str()
            .map(|id| (root, id.to_string()));
    }
    None
}
impl Plugin for ApifoxHelper {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "configure" => configure(ctx),
            "open-panel" => {
                if let Some((root, op_id)) = cursor_endpoint_id(ctx) {
                    PENDING_FOCUS.with(|slot| {
                        *slot.borrow_mut() = Some((root.clone(), op_id.clone(), None));
                    });
                    host::reveal_view(VIEW)?;
                    let _ =
                        post(json!({"op":"focus-endpoint","operationId":op_id,"projectRoot":root}));
                } else {
                    host::reveal_view(VIEW)?;
                }
                Ok(None)
            }
            "export-openapi" | "export-project" | "upload" | "upload-method" | "export-method" => {
                let scope = match id {
                    "export-project" => "project",
                    "upload-method" | "export-method" => "method",
                    _ => "selection",
                };
                let is_upload = id.starts_with("upload");
                let task = host::begin_task(
                    if is_upload {
                        "同步到 Apifox"
                    } else {
                        "导出 OpenAPI 文档"
                    },
                    true,
                );
                let mut stage = "发现项目源码";
                let export = scan_with_task(ctx, scope, &task, &mut stage)
                    .map_err(|e| cancelled_error(stage, e))?;
                if is_upload {
                    confirm_upload_with_task(ctx, &export, Some(&task), &mut stage)
                        .map_err(|e| cancelled_error(stage, e))
                } else {
                    write_export_with_task(
                        ctx,
                        &export,
                        crate::export::Format::Json,
                        Some(&task),
                        &mut stage,
                    )
                    .map(Some)
                    .map_err(|e| cancelled_error(stage, e))
                }
            }
            "debug" => {
                let (export, ep_index) = if ctx.editor().is_some()
                    && let Ok(method_export) = scan(ctx, "method")
                    && method_export.endpoints.len() == 1
                {
                    (method_export, 0)
                } else {
                    let export = scan(ctx, "selection")?;
                    let items: Vec<_> = export
                        .endpoints
                        .iter()
                        .enumerate()
                        .map(|(i, e)| {
                            PickItem::new(&i.to_string(), &format!("{} {}", e.method, e.path))
                                .description(&e.handler)
                        })
                        .collect();
                    let Some(index) = host::pick("选择调试接口", &items)? else {
                        return Ok(None);
                    };
                    let i = index
                        .parse::<usize>()
                        .map_err(|_| Error::Invalid("无效的接口选择".into()))?;
                    if i >= export.endpoints.len() {
                        return Err("无效的接口选择".into());
                    }
                    (export, i)
                };
                let ep = &export.endpoints[ep_index];
                if let Ok(root) = project(ctx).and_then(|p| p.root())
                    && let Some(op_id) = ep.operation["operationId"].as_str()
                {
                    PENDING_FOCUS.with(|slot| {
                        *slot.borrow_mut() =
                            Some((root.clone(), op_id.to_string(), Some("debug".into())));
                    });
                    let _ = host::reveal_view(VIEW);
                    let _ = post(
                        json!({"op":"focus-endpoint","operationId":op_id,"tab":"debug","projectRoot":root}),
                    );
                }
                let config = load_config(ctx)?;
                let (base, _default_headers, _approved_origin) = resolve_debug_defaults_with_origin(
                    &config,
                    &ep.module_path,
                    &export.detected_url,
                );
                let default_url = format!("{}{}", base.trim_end_matches('/'), ep.path);
                let Some(url) = host::input("请求 URL（请替换路径参数）", Some(&default_url))?
                else {
                    return Ok(None);
                };
                let body = if let Some(content) = ep.operation.pointer("/requestBody/content")
                    && let Some((_, media_obj)) = content.as_object().and_then(|m| m.iter().next())
                {
                    let default_body = media_obj
                        .get("schema")
                        .map(|s| schema_example(&export.document, s))
                        .and_then(|v| serde_json::to_string_pretty(&v).ok())
                        .unwrap_or_else(|| "{}".into());
                    let Some(text) = host::input_multiline("请求体 JSON", Some(&default_body))?
                    else {
                        return Ok(None);
                    };
                    Some(text)
                } else {
                    None
                };
                let headers = build_command_debug_headers(
                    &config,
                    &ep.module_path,
                    &export.detected_url,
                    &url,
                );
                let response = send_debug(
                    &json!({"url":url,"method":ep.method,"headers":headers,"body":body}),
                )?;
                Ok(Some(
                    serde_json::to_string_pretty(&response)
                        .map_err(|e| Error::Invalid(e.to_string()))?,
                ))
            }
            _ => Err(Error::NotFound(id.into())),
        }
    }
}
impl Views for ApifoxHelper {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        if view != VIEW {
            return Err(Error::NotFound(view.into()));
        }
        // 配置随页面渲染同步传入，不依赖 iframe 初始化消息的回复时机。
        // 宿主会截断超过 4 MiB 的 HTML；快照通过独立消息恢复，不能嵌入页面脚本。
        let initial = if let Some(proj) = ctx.project() {
            let mut state = config_state(ctx)?;
            let root = proj.root()?;
            state["snapshotAvailable"] = json!(crate::snapshot::exists(&root).unwrap_or(false));
            if let Some((op_id, tab)) = take_pending_focus(&root) {
                state["focusOperationId"] = json!(op_id);
                if let Some(tab) = tab {
                    state["focusTab"] = json!(tab);
                }
            }
            state
        } else {
            json!({
                "op": "config",
                "config": Config::default(),
                "uiPrefs": load_ui_prefs(),
                "tokenSet": false,
                "projectRoot": null,
                "snapshotAvailable": false
            })
        };
        let initial = initial
            .to_string()
            .replace('<', "\\u003c")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        let page = include_str!("panel.html").replacen("\"__APIFOX_CONFIG__\"", &initial, 1);
        Ok(View::new(Body::Html(page)))
    }
    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW {
            return Err(Error::NotFound(view.into()));
        }
        if let ViewEvent::Message(message) = event {
            let request: Value =
                serde_json::from_str(&message).map_err(|e| Error::Invalid(e.to_string()))?;
            let root = ctx.project().map(|p| p.root()).transpose()?;
            if request["op"].as_str() == Some("focus-ack") {
                if let (Some(req_root), Some(msg_root), Some(op_id)) = (
                    root.as_deref(),
                    request["projectRoot"].as_str(),
                    request["operationId"].as_str(),
                ) && req_root == msg_root
                {
                    PENDING_FOCUS.with(|slot| {
                        let mut guard = slot.borrow_mut();
                        if guard
                            .as_ref()
                            .is_some_and(|(r, id, _)| r == req_root && id == op_id)
                        {
                            *guard = None;
                        }
                    });
                }
                return Ok(());
            }
            let result = (|| -> Result<Value, Error> {
                let v = &request;
                let action = v["op"].as_str().unwrap_or("");
                // 面板可能由宿主复用；读取、写入和网络动作都必须属于当前本地项目。
                let project_mismatch = v["projectRoot"].as_str() != root.as_deref();
                if !matches!(action, "init" | "context")
                    && (project_mismatch || (root.is_none() && action != "save-ui-prefs"))
                {
                    clear_pending_confirm();
                    let mut state = panel_context(ctx)?;
                    state["contextChanged"] = json!(true);
                    state["message"] =
                        json!("本地项目已切换，已阻止旧面板动作，请在当前项目重新操作");
                    return Ok(state);
                }
                if matches!(
                    action,
                    "init"
                        | "save-config"
                        | "save-ui-prefs"
                        | "save-token"
                        | "delete-token"
                        | "scan"
                        | "export"
                        | "upload"
                        | "debug"
                ) {
                    clear_pending_confirm();
                }
                match action {
                    "init" => panel_context(ctx),
                    "context" => {
                        if v["projectRoot"].as_str() == root.as_deref() {
                            Ok(json!({"op":"context"}))
                        } else {
                            clear_pending_confirm();
                            let mut state = panel_context(ctx)?;
                            state["contextChanged"] = json!(true);
                            Ok(state)
                        }
                    }
                    "list-projects" => {
                        let mut config = load_config(ctx)?;
                        if let Some(address) = v["private_api_url"].as_str() {
                            config.private_api_url = address.into();
                        }
                        let list = apifox::list_projects(&config)?;
                        Ok(json!({"op":"projects","projects":list.projects,"notices":list.notices}))
                    }
                    "list-modules" => {
                        let mut config = load_config(ctx)?;
                        if let Some(address) = v["private_api_url"].as_str() {
                            config.private_api_url = address.into();
                        }
                        if let Some(id) = v["project_id"].as_str() {
                            config.project_id = id.trim().into();
                        }
                        let modules = apifox::list_modules(&config)?;
                        Ok(json!({
                            "op": "modules",
                            "modules": modules,
                            "private_api_url": config.private_api_url.trim(),
                            "project_id": config.project_id,
                        }))
                    }
                    "save-config" => {
                        save_config(ctx, &v["config"])?;
                        let mut state = config_state(ctx)?;
                        state["message"] = json!("配置已保存");
                        state["saved"] = json!(true);
                        Ok(state)
                    }
                    "save-ui-prefs" => {
                        let prefs = save_ui_prefs(&v["uiPrefs"])?;
                        Ok(json!({
                            "op": "ui-prefs",
                            "uiPrefs": prefs,
                            "projectRoot": root,
                        }))
                    }
                    "save-token" => {
                        let (target_kind, label) = secret_target(v["target"].as_str())?;
                        let raw = v["value"].as_str().unwrap_or("").trim();
                        if raw.is_empty() {
                            return Err(Error::Invalid("请先输入访问令牌".into()));
                        }
                        if raw.contains(['\r', '\n']) || raw.len() > MAX_TOKEN_BYTES {
                            return Err(Error::Invalid("访问令牌格式无效".into()));
                        }
                        let (private_set, private_server) = if target_kind == "apifox_private_token"
                        {
                            let raw_url = v
                                .get("private_api_url")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    load_config(ctx)
                                        .map(|c| c.private_api_url)
                                        .unwrap_or_default()
                                });
                            let server = apifox::normalize_private_server(&raw_url)?;
                            let secret_name = apifox::private_token_secret_name(&server);
                            host::secret_set(&secret_name, raw)
                                .map_err(|e| map_secret_error(&secret_name, e))?;
                            (host::secret_is_set(&secret_name), server)
                        } else {
                            host::secret_set(target_kind, raw)
                                .map_err(|e| map_secret_error(target_kind, e))?;
                            let raw_url = v
                                .get("private_api_url")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    load_config(ctx)
                                        .map(|c| c.private_api_url)
                                        .unwrap_or_default()
                                });
                            private_token_state_for(&raw_url)
                        };
                        Ok(json!({
                            "op": "token-updated",
                            "tokenSet": host::secret_is_set("apifox_token"),
                            "privateTokenSet": private_set,
                            "privateTokenServer": private_server,
                            "message": format!("{label} 已保存到系统密钥库"),
                        }))
                    }
                    "delete-token" => {
                        let (target_kind, label) = secret_target(v["target"].as_str())?;
                        let (private_set, private_server) = if target_kind == "apifox_private_token"
                        {
                            let raw_url = v
                                .get("private_api_url")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    load_config(ctx)
                                        .map(|c| c.private_api_url)
                                        .unwrap_or_default()
                                });
                            let server = apifox::normalize_private_server(&raw_url)?;
                            let secret_name = apifox::private_token_secret_name(&server);
                            host::secret_delete(&secret_name)
                                .map_err(|e| map_secret_error(&secret_name, e))?;
                            (host::secret_is_set(&secret_name), server)
                        } else {
                            host::secret_delete(target_kind)
                                .map_err(|e| map_secret_error(target_kind, e))?;
                            let raw_url = v
                                .get("private_api_url")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    load_config(ctx)
                                        .map(|c| c.private_api_url)
                                        .unwrap_or_default()
                                });
                            private_token_state_for(&raw_url)
                        };
                        Ok(json!({
                            "op": "token-updated",
                            "tokenSet": host::secret_is_set("apifox_token"),
                            "privateTokenSet": private_set,
                            "privateTokenServer": private_server,
                            "message": format!("{label} 已从系统密钥库清除"),
                        }))
                    }
                    "list-targets" => {
                        let mut config = load_config(ctx)?;
                        if let Some(address) = v["private_api_url"].as_str() {
                            config.private_api_url = address.into();
                        }
                        if let Some(id) = v["project_id"].as_str() {
                            config.project_id = id.trim().into();
                        }
                        if let Some(b) = v.get("branch") {
                            config.branch = b
                                .as_u64()
                                .or_else(|| b.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
                        }
                        let server = config.server()?;
                        apifox::ensure_token_ready(&config)?;
                        let mut notices = Vec::new();
                        let branches = match apifox::list_branches(&config) {
                            Ok(list) => list,
                            Err(err) => {
                                notices.push(format!("分支加载失败：{err}"));
                                Vec::new()
                            }
                        };
                        let endpoint_folders = match apifox::list_folders(&config, false) {
                            Ok(list) => list,
                            Err(err) => {
                                notices.push(format!("接口目录加载失败：{err}"));
                                Vec::new()
                            }
                        };
                        let schema_folders = match apifox::list_folders(&config, true) {
                            Ok(list) => list,
                            Err(err) => {
                                notices.push(format!("模型目录加载失败：{err}"));
                                Vec::new()
                            }
                        };
                        if notices.len() == 3 {
                            return Err(Error::Failed(notices.join("；")));
                        }
                        Ok(json!({
                            "op": "targets",
                            "projectId": config.project_id,
                            "server": server,
                            "branch": config.branch,
                            "branches": branches,
                            "endpointFolders": endpoint_folders,
                            "schemaFolders": schema_folders,
                            "notices": notices,
                        }))
                    }
                    "save-debug" => {
                        let mut config = load_config(ctx)?;
                        let update_module_default = v
                            .get("updateModuleDefault")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        if update_module_default {
                            let module = v["modulePath"].as_str().ok_or("缺少模块路径")?;
                            let base = v["baseUrl"].as_str().ok_or("缺少前置 URL")?.trim();
                            if !base.is_empty() {
                                let parsed = url::Url::parse(base)
                                    .map_err(|_| Error::Invalid("无效的前置 URL".into()))?;
                                if !matches!(parsed.scheme(), "http" | "https")
                                    || parsed.host().is_none()
                                    || !parsed.username().is_empty()
                                    || parsed.password().is_some()
                                    || parsed.query().is_some()
                                    || parsed.fragment().is_some()
                                {
                                    return Err(
                                        "前置 URL 仅支持无凭据、查询参数和片段的 HTTP(S) 地址"
                                            .into(),
                                    );
                                }
                            }
                            config.module_urls.insert(module.into(), base.into());
                            config.global_headers =
                                v["headers"].as_str().ok_or("缺少默认请求头")?.to_owned();
                            let raw_origin = v
                                .get("headersOrigin")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            let normalized_origin = if let Some(o) = raw_origin {
                                url_origin(o)
                                    .ok_or_else(|| Error::Invalid("凭据授权源无效".into()))?
                            } else if !base.is_empty() {
                                url_origin(base).unwrap_or_default()
                            } else {
                                String::new()
                            };
                            config.global_headers_origin =
                                if config.global_headers.trim().is_empty() {
                                    String::new()
                                } else {
                                    normalized_origin
                                };
                        }
                        if let Some(raw_envs) = v.get("debug_envs") {
                            config.debug_envs = serde_json::from_value(raw_envs.clone())
                                .map_err(|_| Error::Invalid("调试环境格式无效".into()))?;
                            for env in &mut config.debug_envs {
                                if env.global_headers.trim().is_empty() {
                                    env.headers_origin.clear();
                                } else if !env.headers_origin.trim().is_empty() {
                                    env.headers_origin = url_origin(&env.headers_origin)
                                        .ok_or_else(|| {
                                            Error::Invalid(format!(
                                                "调试环境「{}」凭据授权源无效",
                                                env.name.trim()
                                            ))
                                        })?;
                                }
                            }
                        }
                        if let Some(active) = v.get("active_debug_env").and_then(Value::as_str) {
                            config.active_debug_env = active.trim().to_string();
                        }
                        if !config.active_debug_env.is_empty()
                            && !config
                                .debug_envs
                                .iter()
                                .any(|e| e.name.trim() == config.active_debug_env)
                        {
                            config.active_debug_env.clear();
                        }
                        config.validate_headers()?;
                        host::storage::set(
                            &key(ctx)?,
                            &serde_json::to_string(&config)
                                .map_err(|e| Error::Invalid(e.to_string()))?,
                        )?;
                        Ok(json!({
                            "op": "debug-saved",
                            "module_urls": config.module_urls,
                            "global_headers": config.global_headers,
                            "global_headers_origin": config.global_headers_origin,
                            "debug_envs": config.debug_envs,
                            "active_debug_env": config.active_debug_env,
                        }))
                    }
                    "scan" => {
                        // 侧栏扫描固定整个项目，局部导出命令不会覆盖完整快照。
                        let task = host::begin_task("解析 API 和数据模型", true);
                        let mut stage = "发现项目源码";
                        let export = scan_with_task(ctx, "project", &task, &mut stage)
                            .map_err(|e| cancelled_error(stage, e))?;
                        task.report(0, None, Some("正在保存扫描快照..."));
                        let snapshot =
                            crate::snapshot::Snapshot::new(project(ctx)?.root()?, export)?;
                        let error = snapshot.save().err().map(|e| e.to_string());
                        Ok(
                            json!({"op":"scan","export":snapshot.export,"scannedAtMs":snapshot.scanned_at_ms,"snapshotSaved":error.is_none(),"snapshotError":error}),
                        )
                    }
                    "export" | "upload" => {
                        let is_upload = v["op"] == "upload";
                        let task = host::begin_task(
                            if is_upload {
                                "同步到 Apifox"
                            } else {
                                "导出 OpenAPI 文档"
                            },
                            true,
                        );
                        let mut stage = "发现项目源码";
                        let export = scan_with_task(
                            ctx,
                            v["scope"].as_str().unwrap_or("project"),
                            &task,
                            &mut stage,
                        )
                        .map_err(|e| cancelled_error(stage, e))?;
                        let selected = v["selected"].as_array().ok_or("请先选择接口")?;
                        let ids: Vec<String> = selected
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect();
                        let export = filter_export(export, &ids)?;
                        if is_upload {
                            stage = "校验解析结果";
                            let (batches, confirm_body) =
                                prepare_upload_confirmation(ctx, &export)?;
                            finish_panel_upload(
                                root.as_deref().unwrap_or_default(),
                                batches,
                                confirm_body,
                                &task,
                                &mut stage,
                                host::confirm,
                            )
                        } else {
                            let format = crate::export::Format::parse(
                                v["format"].as_str().unwrap_or("json"),
                            )?;
                            finish_panel_export(
                                ctx,
                                root.as_deref().unwrap_or_default(),
                                export,
                                format,
                                &task,
                                &mut stage,
                                host::confirm,
                            )
                        }
                    }
                    "debug" => {
                        let req = debug_request(v)?;
                        if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
                            let body = format!(
                                "{} {} 可能修改目标服务数据。是否发送？",
                                req.method, req.url
                            );
                            match confirm_or_defer(host::confirm("发送调试请求", &body), None)?
                            {
                                ConfirmOutcome::Confirmed => (),
                                ConfirmOutcome::Declined => {
                                    return Err(Error::Failed("已取消发送调试请求".into()));
                                }
                                ConfirmOutcome::Deferred => {
                                    let confirm_id = store_pending_confirm(
                                        root.clone().unwrap_or_default(),
                                        PendingConfirmKind::Debug { req },
                                    );
                                    return Ok(json!({
                                        "op": "confirm-action",
                                        "confirmId": confirm_id,
                                        "action": "debug",
                                        "title": "发送调试请求",
                                        "body": body,
                                        "okLabel": "确认发送",
                                    }));
                                }
                            }
                        }
                        Ok(json!({"op":"response","response":execute_debug_request(&req)?}))
                    }
                    "confirm-action" => {
                        let confirm_id = v["confirmId"].as_str().ok_or("缺少确认标识")?;
                        let accepted = v["accepted"].as_bool().unwrap_or(false);
                        let root_dir = root.as_deref().ok_or("请先打开项目")?;
                        let Some(pending) = take_pending_confirm(root_dir, confirm_id) else {
                            if !accepted {
                                return Ok(json!({"op":"notice","message":"已取消操作"}));
                            }
                            return Err("确认状态已失效，请重新发起操作".into());
                        };
                        match (pending, accepted) {
                            (PendingConfirmKind::Upload { .. }, false) => {
                                Ok(json!({"op":"notice","message":"已取消同步"}))
                            }
                            (PendingConfirmKind::Export { .. }, false) => {
                                Err(Error::Failed("已取消覆盖导出文件".into()))
                            }
                            (PendingConfirmKind::Debug { .. }, false) => {
                                Err(Error::Failed("已取消发送调试请求".into()))
                            }
                            (PendingConfirmKind::Upload { batches }, true) => {
                                let task = host::begin_task("同步到 Apifox", true);
                                task.report(0, None, Some("正在上传到 Apifox..."));
                                let summary = run_upload_batches(&batches, Some(&task))
                                    .map_err(|e| cancelled_error("上传 OpenAPI 到 Apifox", e))?;
                                record_sync_fingerprints(root_dir, &batches);
                                Ok(json!({
                                    "op": "notice",
                                    "message": format!("同步完成：{summary}"),
                                    "syncedFingerprints": load_sync_fingerprints(root_dir),
                                }))
                            }
                            (
                                PendingConfirmKind::Export {
                                    format,
                                    document,
                                    base_url,
                                    endpoint_count,
                                    warning_count,
                                    notice_count,
                                },
                                true,
                            ) => {
                                let task = host::begin_task("导出 OpenAPI 文档", true);
                                task.report(0, None, Some("正在写入 OpenAPI 文件..."));
                                let p = project(ctx)?;
                                let path = format.path();
                                p.write_file(
                                    path,
                                    &format.render_with_base_url(&document, &base_url)?,
                                )?;
                                Ok(json!({
                                    "op": "notice",
                                    "message": format!(
                                        "已导出 {endpoint_count} 个接口到 {path}；{warning_count} 条错误，{notice_count} 条结构提示"
                                    )
                                }))
                            }
                            (PendingConfirmKind::Debug { req }, true) => {
                                let task = host::begin_task("发送调试请求", true);
                                task.report(0, None, Some("正在发送调试请求..."));
                                let response = execute_debug_request(&req)
                                    .map_err(|e| cancelled_error("发送调试请求", e))?;
                                Ok(json!({"op":"response","response":response}))
                            }
                        }
                    }
                    "copy" => {
                        let text = v["text"].as_str().ok_or("缺少复制内容")?;
                        host::copy_to_clipboard(text).map_err(|e| match e {
                            Error::Denied(_) => Error::Failed(
                                "请在插件权限中允许 clipboard 权限，或直接从预览框复制".into(),
                            ),
                            other => other,
                        })?;
                        let label = v["label"].as_str().unwrap_or("内容");
                        Ok(json!({"op":"notice","message":format!("已复制{label}到剪贴板")}))
                    }
                    "navigate" => {
                        let proj = project(ctx)?;
                        let root_dir = proj.root()?;
                        if let Some(file) = v["file"].as_str() {
                            let rel = file.trim_start_matches('/');
                            if rel.is_empty() || rel.contains("..") {
                                return Err("无效的文件路径".into());
                            }
                            if !proj.exists(rel)? {
                                return Err(format!("文件不存在：{rel}").into());
                            }
                            let line = v["line"].as_u64().unwrap_or(0) as u32;
                            host::open_location(&format!("{root_dir}/{rel}"), line, 0)?;
                            return Ok(json!({"op":"notice","message":"已定位源码"}));
                        }
                        let id = v["operationId"].as_str().ok_or("缺少接口标识")?;
                        // 优先基于快照定位单文件，避免无关文件语法未闭合或大项目全量重扫阻断跳转。
                        if let Ok(Some(snap)) = crate::snapshot::load(&root_dir)
                            && let Some(snap_ep) = snap
                                .export
                                .endpoints
                                .iter()
                                .find(|e| e.operation["operationId"] == id)
                            && snap_ep.declaration_file.is_none()
                            && proj.exists(&snap_ep.file)?
                        {
                            let text = proj.read_file(&snap_ep.file)?;
                            if let Ok(classes) = source::parse_checked(&snap_ep.file, &text) {
                                let title = load_config(ctx).map(|c| c.title).unwrap_or_default();
                                let single = openapi::generate(&classes, &Scope::default(), &title);
                                if let Some(ep) = single
                                    .endpoints
                                    .iter()
                                    .find(|e| e.operation["operationId"] == id)
                                {
                                    host::open_location(
                                        &format!(
                                            "{root_dir}/{}",
                                            ep.declaration_file.as_ref().unwrap_or(&ep.file)
                                        ),
                                        ep.line,
                                        0,
                                    )?;
                                    return Ok(json!({"op":"notice","message":"已定位源码"}));
                                }
                                let matched: Vec<u32> = classes
                                    .iter()
                                    .flat_map(|c| {
                                        c.methods
                                            .iter()
                                            .filter(|m| {
                                                format!("{}.{}", c.name, m.name) == snap_ep.handler
                                            })
                                            .map(|m| m.line)
                                    })
                                    .collect();
                                if matched.len() == 1 {
                                    host::open_location(
                                        &format!("{root_dir}/{}", snap_ep.file),
                                        matched[0],
                                        0,
                                    )?;
                                    return Ok(json!({"op":"notice","message":"已定位源码"}));
                                }
                            }
                        }
                        let export = scan(ctx, "project")?;
                        // 通过稳定标识重新定位当前声明，避免扫描后编辑源码导致旧行号失效。
                        let endpoint = export
                            .endpoints
                            .iter()
                            .find(|e| e.operation["operationId"] == id)
                            .ok_or("接口已变化，请重新扫描后跳转")?;
                        host::open_location(
                            &format!(
                                "{root_dir}/{}",
                                endpoint.declaration_file.as_ref().unwrap_or(&endpoint.file)
                            ),
                            endpoint.line,
                            0,
                        )?;
                        Ok(json!({"op":"notice","message":"已定位源码"}))
                    }
                    _ => Err("未知的侧栏动作".into()),
                }
            })();
            let mut response = match result {
                Ok(value) => value,
                Err(Error::Cancelled) => {
                    json!({"op":"error","message":"操作已取消或超时，请重试"})
                }
                Err(e) => json!({"op":"error","message":e.to_string()}),
            };
            response["projectRoot"] = json!(root);
            response["requestId"] = request["requestId"].clone();
            response["clientId"] = request["clientId"].clone();
            post(response)?;
        }
        Ok(())
    }
}
impl EndpointsProvider for ApifoxHelper {
    fn endpoints(&mut self, ctx: &Invocation) -> Result<Vec<HostEndpoint>, Error> {
        let Some(proj) = ctx.project() else {
            return Ok(Vec::new());
        };
        let root = proj.root()?;
        let sources = load_endpoint_sources(&proj, &root)?;
        let endpoints = openapi::list_endpoints(&sources.classes, &sources.settings.finish());
        Ok(endpoints
            .into_iter()
            .map(|ep| HostEndpoint {
                method: Some(ep.method),
                path: ep.path,
                framework: "Spring / JAX-RS".into(),
                handler: Some(ep.handler),
                location: Location {
                    path: format!("{root}/{}", ep.declaration_file.unwrap_or(ep.file)),
                    range: Range::new(Position::new(ep.line, 0), Position::new(ep.line, 0)),
                },
            })
            .collect())
    }
}
impl Providers for ApifoxHelper {
    fn line_markers(&mut self, doc: &ProviderDocument) -> Vec<LineMarker> {
        if !source::production_source(&doc.path) {
            return Vec::new();
        }
        let classes = source::parse(&doc.path, &doc.text);
        if classes.is_empty() {
            return Vec::new();
        }
        let export = openapi::generate(&classes, &Scope::default(), "API");
        let mut markers = Vec::new();
        let mut marked_lines = BTreeSet::new();
        for ep in export.endpoints {
            if marked_lines.insert(ep.line) {
                markers.push(LineMarker {
                    line: ep.line,
                    icon: Some("run".into()),
                    tooltip: format!(
                        "Apifox: {} {} ({})",
                        ep.method,
                        ep.path,
                        ep.operation["summary"].as_str().unwrap_or(&ep.handler)
                    ),
                    target: None,
                });
            }
        }
        for c in &classes {
            if !["RestController", "Controller", "FeignClient", "Path"]
                .iter()
                .any(|a| source::has(&c.annotations, a))
            {
                continue;
            }
            for m in &c.methods {
                if openapi::is_endpoint_method(m) && marked_lines.insert(m.line) {
                    markers.push(LineMarker {
                        line: m.line,
                        icon: Some("run".into()),
                        tooltip: format!("Apifox 接口方法：{}.{}", c.name, m.name),
                        target: None,
                    });
                }
            }
        }
        markers
    }
}
pub fn filter_export(mut export: Export, ids: &[String]) -> Result<Export, Error> {
    let total = export.endpoints.len();
    let endpoints: Vec<_> = export
        .endpoints
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            e.operation["operationId"]
                .as_str()
                .is_some_and(|id| ids.iter().any(|s| s == id))
        })
        .map(|(_, e)| e.clone())
        .collect();
    if endpoints.len() != ids.len() {
        return Err("接口范围已变更，请重新扫描后选择接口".into());
    }
    if endpoints.is_empty() {
        return Err("请至少选择一个接口".into());
    }
    export.document["paths"] = openapi::merged_paths(&endpoints);
    prune_unreferenced_schemas(&mut export.document, &endpoints);
    let mut selected_files: BTreeSet<&str> = BTreeSet::new();
    let mut selected_controller_files: BTreeSet<&str> = BTreeSet::new();
    for ep in &endpoints {
        selected_files.insert(ep.file.as_str());
        selected_controller_files.insert(ep.file.as_str());
        if let Some(decl) = ep.declaration_file.as_deref() {
            selected_files.insert(decl);
        }
    }
    let selected_modules: BTreeSet<&str> =
        endpoints.iter().map(|ep| ep.module_path.as_str()).collect();
    let scoped_warnings: BTreeSet<_> = export
        .endpoints
        .iter()
        .flat_map(|ep| &ep.warnings)
        .collect();
    let mut filtered_warnings: BTreeSet<_> = export
        .warnings
        .into_iter()
        .filter(|msg| {
            !scoped_warnings.contains(msg)
                && warning_applies_to_selection(
                    msg,
                    None,
                    &selected_files,
                    &selected_controller_files,
                    &selected_modules,
                )
        })
        .collect();
    for ep in &endpoints {
        filtered_warnings.extend(ep.warnings.iter().cloned());
    }
    export.warnings = filtered_warnings.into_iter().collect();
    if endpoints.len() < total {
        let scoped_notices: BTreeSet<_> =
            export.endpoints.iter().flat_map(|ep| &ep.notices).collect();
        let mut filtered_notices: BTreeSet<_> = export
            .notices
            .into_iter()
            .filter(|msg| !scoped_notices.contains(msg))
            .collect();
        for ep in &endpoints {
            filtered_notices.extend(ep.notices.iter().cloned());
        }
        export.notices = filtered_notices.into_iter().collect();
    }
    export.endpoints = endpoints;
    Ok(export)
}

fn warning_file(msg: &str) -> Option<&str> {
    // 语法告警中的文件名可含任意括号，路径边界由固定文案确定。
    if let Some(details) = msg.strip_prefix("源码语法未完成：")
        && let Some((_, path)) = details.split_once('（')
        && let Some(path) = path.strip_suffix("），请完成源码编辑后重新扫描")
    {
        return Some(path);
    }
    // 其他诊断可能先给出路由、再给出多个文件。只检查完整的最外层括号。
    for (open, close) in [('（', '）'), ('(', ')')] {
        let mut start = 0;
        let mut depth = 0;
        for (i, ch) in msg.char_indices() {
            if ch == open {
                if depth == 0 {
                    start = i + ch.len_utf8();
                }
                depth += 1;
            } else if ch == close && depth > 0 {
                depth -= 1;
                if depth == 0
                    && [".java", ".kt", ".yml", ".yaml", ".properties"]
                        .iter()
                        .any(|ext| msg[start..i].ends_with(ext))
                {
                    return Some(&msg[start..i]);
                }
            }
        }
    }
    None
}

fn warning_rule_module(msg: &str) -> Option<&str> {
    msg.split_once("/.apifox-helper.properties：")
        .map(|(dir, _)| dir)
}

fn rule_dir_applies_to_selection(
    dir: &str,
    selected_files: &std::collections::BTreeSet<&str>,
    selected_controller_files: &std::collections::BTreeSet<&str>,
    selected_modules: &std::collections::BTreeSet<&str>,
    is_prefix_rule: bool,
) -> bool {
    let files = if is_prefix_rule {
        selected_controller_files
    } else {
        selected_files
    };
    files
        .iter()
        .any(|file| crate::schema::path_in_dir(file, dir))
        || selected_modules
            .iter()
            .any(|module| crate::schema::path_in_dir(module, dir))
}

fn warning_applies_to_selection(
    msg: &str,
    scope: Option<&Scope>,
    selected_files: &std::collections::BTreeSet<&str>,
    selected_controller_files: &std::collections::BTreeSet<&str>,
    selected_modules: &std::collections::BTreeSet<&str>,
) -> bool {
    if let Some(dir) = warning_rule_module(msg) {
        return rule_dir_applies_to_selection(
            dir,
            selected_files,
            selected_controller_files,
            selected_modules,
            msg.contains("class.prefix.path"),
        ) || scope.is_some_and(|s| s.matches_rule_dir(dir));
    }
    warning_file(msg).is_none_or(|file| {
        selected_files.contains(file) || scope.is_some_and(|s| s.matches_path(file))
    })
}
register_plugin!(ApifoxHelper, views, endpoints, providers);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_or_defer_maps_outcomes() {
        let h = openidea_plugin::mock::MockHost::install();
        let task = host::begin_task("confirm-test", true);

        assert!(matches!(
            confirm_or_defer(Ok(true), None),
            Ok(ConfirmOutcome::Confirmed)
        ));
        assert!(matches!(
            confirm_or_defer(Ok(false), Some(&task)),
            Ok(ConfirmOutcome::Declined)
        ));
        assert!(matches!(
            confirm_or_defer(Err(Error::Cancelled), Some(&task)),
            Ok(ConfirmOutcome::Deferred)
        ));
        assert!(matches!(
            confirm_or_defer(Err(Error::Invalid("no dialog".into())), Some(&task)),
            Ok(ConfirmOutcome::Deferred)
        ));
        assert!(matches!(
            confirm_or_defer(Err(Error::Denied("ui".into())), Some(&task)),
            Err(Error::Denied(_))
        ));

        h.cancel_tasks();
        assert!(matches!(
            confirm_or_defer(Err(Error::Cancelled), Some(&task)),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            confirm_or_defer(Ok(true), Some(&task)),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn upload_task_cancelled_during_native_confirm_stops_without_deferring() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "storage",
            "secrets",
            "net:api.apifox.com",
        ]);
        h.set_secret("apifox_token", "test-token-only");
        clear_pending_confirm();

        let config = Config {
            project_id: "123".into(),
            ..Default::default()
        };
        let doc = json!({"openapi": "3.0.3", "paths": {}});
        let batches = vec![UploadBatch {
            config,
            document: doc,
            label: "默认模块".into(),
            endpoint_count: 0,
            prefixes: Vec::new(),
            fingerprints: Vec::new(),
        }];

        // 任务未取消且原生确认返回 Cancelled 时，应降级为侧栏二次确认
        let active_task = host::begin_task("同步到 Apifox", true);
        let mut stage = "发现项目源码";
        let deferred = finish_panel_upload(
            "/project",
            batches,
            "确认同步？".into(),
            &active_task,
            &mut stage,
            |_, _| Err(Error::Cancelled),
        )
        .unwrap();
        assert_eq!(deferred["op"], "confirm-action");
        let cid = deferred["confirmId"].as_str().unwrap().to_owned();
        assert!(take_pending_confirm("/project", &cid).is_some());

        // 等待原生确认期间取消后台任务时，应直接终止操作，不再弹出侧栏确认
        clear_pending_confirm();
        let cancelled_task = host::begin_task("同步到 Apifox", true);
        stage = "发现项目源码";
        let err = finish_panel_upload(
            "/project",
            vec![UploadBatch {
                config: Config {
                    project_id: "123".into(),
                    ..Default::default()
                },
                document: json!({"openapi": "3.0.3", "paths": {}}),
                label: "默认模块".into(),
                endpoint_count: 0,
                prefixes: Vec::new(),
                fingerprints: Vec::new(),
            }],
            "确认同步？".into(),
            &cancelled_task,
            &mut stage,
            |_, _| {
                h.cancel_tasks();
                Err(Error::Cancelled)
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("等待同步确认弹窗"), "unexpected error: {msg}");
        assert!(PENDING_CONFIRM.with(|slot| slot.borrow().is_none()));
        assert!(h.requests().is_empty());
    }

    #[test]
    fn export_overwrite_task_cancelled_during_native_confirm_stops_without_deferring() {
        let h = openidea_plugin::mock::MockHost::install()
            .with_capabilities(&["project.read", "project.write"]);
        h.add_file("apifox-openapi.json", "ORIGINAL");
        clear_pending_confirm();

        let export = Export {
            detected_url: String::new(),
            document: json!({"openapi": "3.0.3", "paths": {}}),
            endpoints: Vec::new(),
            warnings: Vec::new(),
            notices: Vec::new(),
            rule_prefixes: Default::default(),
        };

        // 任务未取消且原生确认返回 Cancelled 时，应降级为侧栏二次确认
        let active_task = host::begin_task("导出 OpenAPI 文档", true);
        let mut stage = "发现项目源码";
        let deferred = finish_panel_export(
            &h.invocation(),
            "/project",
            export.clone(),
            crate::export::Format::Json,
            &active_task,
            &mut stage,
            |_, _| Err(Error::Cancelled),
        )
        .unwrap();
        assert_eq!(deferred["op"], "confirm-action");
        let cid = deferred["confirmId"].as_str().unwrap().to_owned();
        assert!(take_pending_confirm("/project", &cid).is_some());

        // 等待原生确认期间取消后台任务时，应直接终止操作且不覆盖原文件
        clear_pending_confirm();
        let cancelled_task = host::begin_task("导出 OpenAPI 文档", true);
        stage = "发现项目源码";
        let err = finish_panel_export(
            &h.invocation(),
            "/project",
            export,
            crate::export::Format::Json,
            &cancelled_task,
            &mut stage,
            |_, _| {
                h.cancel_tasks();
                Err(Error::Cancelled)
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("等待覆盖确认弹窗"), "unexpected error: {msg}");
        assert!(PENDING_CONFIRM.with(|slot| slot.borrow().is_none()));
        assert_eq!(
            h.invocation()
                .project()
                .unwrap()
                .read_file("apifox-openapi.json")
                .unwrap(),
            "ORIGINAL"
        );
    }

    #[test]
    fn pending_confirm_is_isolated_by_project_and_single_use() {
        clear_pending_confirm();
        let id = store_pending_confirm(
            "/project-a".into(),
            PendingConfirmKind::Upload {
                batches: vec![UploadBatch {
                    config: Config::default(),
                    document: json!({"openapi":"3.0.3"}),
                    label: "默认模块".into(),
                    endpoint_count: 0,
                    prefixes: Vec::new(),
                    fingerprints: Vec::new(),
                }],
            },
        );
        assert!(take_pending_confirm("/project-b", &id).is_none());
        assert!(take_pending_confirm("/project-a", "wrong-id").is_none());
        assert!(matches!(
            take_pending_confirm("/project-a", &id),
            Some(PendingConfirmKind::Upload { .. })
        ));
        assert!(take_pending_confirm("/project-a", &id).is_none());
    }

    #[test]
    fn upload_confirmation_uses_natural_wording_for_single_and_multi_batches() {
        let h = openidea_plugin::mock::MockHost::install()
            .with_capabilities(&["project.read", "storage"]);
        h.add_file(
            "svc-a/src/main/java/A.java",
            r#"package a; @RestController class A { @GetMapping("/users") public String u(){return "";} }"#,
        );
        h.add_file(
            "svc-b/src/main/java/B.java",
            r#"package b; @RestController class B { @GetMapping("/orders") public String o(){return "";} }"#,
        );
        let mut config = Config {
            project_id: "123".into(),
            ..Default::default()
        };
        config.module_settings.insert(
            "svc-a".into(),
            apifox::ModuleTarget {
                apifox_module: Some("11".into()),
                prefix: String::new(),
            },
        );
        config.module_settings.insert(
            "svc-b".into(),
            apifox::ModuleTarget {
                apifox_module: Some("22".into()),
                prefix: String::new(),
            },
        );
        host::storage::set("config:/project", &serde_json::to_string(&config).unwrap()).unwrap();

        let export = scan(&h.invocation(), "project").unwrap();
        let (_, multi_body) = prepare_upload_confirmation(&h.invocation(), &export).unwrap();
        assert!(
            multi_body.contains("按模块映射分 2 批同步："),
            "{multi_body}"
        );

        let single_id = export.endpoints[0].operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let single_export = filter_export(export, &[single_id]).unwrap();
        let (_, single_body) =
            prepare_upload_confirmation(&h.invocation(), &single_export).unwrap();
        assert!(single_body.contains("目标模块映射："), "{single_body}");
        assert!(!single_body.contains("分 1 批"), "{single_body}");
    }

    #[test]
    fn syntax_error_in_unrelated_file_does_not_break_clean_endpoints_or_partial_upload() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/GoodController.java",
            "package demo;\n@RestController\npublic class GoodController {\n    @GetMapping(\"/ok\") public String ok() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "src/OtherGoodController.java",
            "package demo;\n@RestController\npublic class OtherGoodController {\n    @GetMapping(\"/other\") public String other() { return \"other\"; }\n}\n",
        );
        h.add_file(
            "src/BrokenWip.java",
            "package demo;\npublic class BrokenWip {",
        );
        h.add_file(
            "src/BrokenRouteController.java",
            "package demo;\n@RestController\npublic class BrokenRouteController {\n    @GetMapping(UNKNOWN_CONST) public String bad() { return \"\"; }\n}\n",
        );
        host::storage::set(
            "config:/project",
            &serde_json::to_string(&Config {
                project_id: "123".into(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();

        // Full project scan still succeeds and surfaces file-scoped diagnostics.
        let export =
            scan(&h.invocation(), "project").expect("project scan should isolate broken files");
        assert_eq!(export.endpoints.len(), 2);
        assert!(
            export
                .warnings
                .iter()
                .any(|w| w.contains("src/BrokenWip.java")),
            "expected syntax warning for BrokenWip.java, got {:?}",
            export.warnings
        );
        assert!(
            export
                .warnings
                .iter()
                .any(|w| w.contains("src/BrokenRouteController.java")),
            "expected route warning for BrokenRouteController.java, got {:?}",
            export.warnings
        );

        // Selecting only a clean endpoint in the sidebar drops unrelated file warnings and allows upload.
        let good_id = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "src/GoodController.java")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let filtered = filter_export(export, &[good_id]).unwrap();
        assert!(
            filtered.warnings.is_empty(),
            "unrelated warnings should be filtered out: {:?}",
            filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &filtered)
            .expect("clean endpoint upload should not be blocked by unrelated files");

        // Selection scan on the clean file also succeeds cleanly.
        h.select_paths(&["src/GoodController.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 1);
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("selection upload on clean file should succeed");
    }

    #[test]
    fn filter_export_all_selected_preserves_duplicate_route_and_model_blocking_warnings() {
        // Case A: duplicate route warning points to BController.java while retained endpoint is in AController.java.
        let h_dup = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h_dup.add_file(
            "src/AController.java",
            "package demo;\n@RestController\npublic class AController {\n    @GetMapping(\"/users\") public String listA() { return \"a\"; }\n}\n",
        );
        h_dup.add_file(
            "src/BController.java",
            "package demo;\n@RestController\npublic class BController {\n    @GetMapping(\"/users\") public String listB() { return \"b\"; }\n}\n",
        );
        host::storage::set(
            "config:/project",
            &serde_json::to_string(&Config {
                project_id: "123".into(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();

        let export = scan(&h_dup.invocation(), "project").unwrap();
        assert_eq!(export.endpoints.len(), 1);
        let all_ids: Vec<String> = export
            .endpoints
            .iter()
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        let filtered = filter_export(export, &all_ids).unwrap();
        assert!(
            filtered
                .warnings
                .iter()
                .any(|w| w.contains("重复路由") && w.contains("src/BController.java")),
            "all-selected filter_export should keep duplicate route warning: {:?}",
            filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h_dup.invocation(), &filtered).is_err());

        // Case B: single endpoint returning UserDto with ambiguous field type Status.
        let h_amb = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h_amb.add_file(
            "src/a/Status.java",
            "package a;\npublic class Status { public int code; }\n",
        );
        h_amb.add_file(
            "src/b/Status.java",
            "package b;\npublic class Status { public String name; }\n",
        );
        h_amb.add_file(
            "src/dto/UserDto.java",
            "package dto;\npublic class UserDto { public Status status; }\n",
        );
        h_amb.add_file(
            "src/UserController.java",
            "package api;\nimport dto.UserDto;\n@RestController\npublic class UserController {\n    @GetMapping(\"/user\") public UserDto user() { return null; }\n}\n",
        );
        host::storage::set(
            "config:/project",
            &serde_json::to_string(&Config {
                project_id: "123".into(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();

        let export = scan(&h_amb.invocation(), "project").unwrap();
        assert_eq!(export.endpoints.len(), 1);
        let all_ids: Vec<String> = export
            .endpoints
            .iter()
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        let filtered = filter_export(export, &all_ids).unwrap();
        assert!(
            filtered
                .warnings
                .iter()
                .any(|w| w.contains("存在歧义") && w.contains("src/dto/UserDto.java")),
            "all-selected filter_export should keep model ambiguity warning: {:?}",
            filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h_amb.invocation(), &filtered).is_err());
    }

    #[test]
    fn broken_syntax_in_reachable_model_or_base_controller_blocks_dependent_endpoint_only() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/model/BaseDto.java",
            "package model;\npublic class BaseDto { public Long id;",
        );
        h.add_file(
            "src/model/UserDto.java",
            "package model;\npublic class UserDto extends BaseDto { public String name; }\n",
        );
        h.add_file(
            "src/web/UserController.java",
            "package web;\nimport model.UserDto;\n@RestController\npublic class UserController {\n    @GetMapping(\"/users\") public UserDto user() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/BaseController.java",
            "package web;\n@RequestMapping(\"/v2\")\npublic class BaseController {",
        );
        h.add_file(
            "src/web/ChildController.java",
            "package web;\n@RestController\npublic class ChildController extends BaseController {\n    @GetMapping(\"/child\") public String child() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "src/web/CleanController.java",
            "package web;\n@RestController\npublic class CleanController {\n    @GetMapping(\"/clean\") public String clean() { return \"ok\"; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        let user_filtered =
            filter_export(export.clone(), &[id_for("src/web/UserController.java")]).unwrap();
        assert!(
            user_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/model/BaseDto.java")),
            "expected BaseDto.java syntax warning, got {:?}",
            user_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &user_filtered).is_err());

        let child_filtered =
            filter_export(export.clone(), &[id_for("src/web/ChildController.java")]).unwrap();
        assert!(
            child_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/web/BaseController.java")),
            "expected BaseController.java syntax warning, got {:?}",
            child_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &child_filtered).is_err());

        let clean_id = id_for("src/web/CleanController.java");
        let clean_filtered = filter_export(export, &[clean_id]).unwrap();
        assert!(
            clean_filtered.warnings.is_empty(),
            "{:?}",
            clean_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &clean_filtered)
            .expect("clean endpoint should not be blocked by BaseDto/BaseController");

        h.select_paths(&["src/web/UserController.java"]);
        let user_sel = scan(&h.invocation(), "selection").unwrap();
        assert!(
            user_sel
                .warnings
                .iter()
                .any(|w| w.contains("src/model/BaseDto.java")),
            "selection scan should retain BaseDto.java syntax warning: {:?}",
            user_sel.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &user_sel).is_err());

        h.select_paths(&["src/web/ChildController.java"]);
        let child_sel = scan(&h.invocation(), "selection").unwrap();
        assert!(
            child_sel
                .warnings
                .iter()
                .any(|w| w.contains("src/web/BaseController.java")),
            "selection scan should retain BaseController.java syntax warning: {:?}",
            child_sel.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &child_sel).is_err());

        h.select_paths(&["src/web/CleanController.java"]);
        let clean_sel = scan(&h.invocation(), "selection").unwrap();
        assert!(clean_sel.warnings.is_empty(), "{:?}", clean_sel.warnings);
        prepare_upload_confirmation(&h.invocation(), &clean_sel)
            .expect("clean selection scan should succeed");
    }

    #[test]
    fn inherited_ancestor_and_dto_module_rule_warnings_are_retained_for_dependent_endpoints() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "parent/.apifox-helper.properties",
            "class.prefix.path=groovy:it\n",
        );
        h.add_file(
            "parent/child/src/main/java/demo/ChildController.java",
            "package demo;\n@RestController\npublic class ChildController {\n    @GetMapping(\"/child\") public String child() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "common-dto/.apifox-helper.properties",
            "field.ignore=badExpr\n",
        );
        h.add_file(
            "common-dto/src/main/java/dto/SharedDto.java",
            "package dto;\npublic class SharedDto { public String id; }\n",
        );
        h.add_file(
            "svc-a/src/main/java/demo/SvcAController.java",
            "package demo;\nimport dto.SharedDto;\n@RestController\npublic class SvcAController {\n    @GetMapping(\"/svc-a\") public SharedDto svc() { return null; }\n}\n",
        );
        h.add_file(
            "other/src/main/java/demo/OtherController.java",
            "package demo;\n@RestController\npublic class OtherController {\n    @GetMapping(\"/other\") public String other() { return \"ok\"; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        let child_filtered = filter_export(
            export.clone(),
            &[id_for(
                "parent/child/src/main/java/demo/ChildController.java",
            )],
        )
        .unwrap();
        assert!(
            child_filtered
                .warnings
                .iter()
                .any(|w| w.contains("parent/.apifox-helper.properties")),
            "expected parent rule warning, got {:?}",
            child_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &child_filtered).is_err());

        let svc_filtered = filter_export(
            export.clone(),
            &[id_for("svc-a/src/main/java/demo/SvcAController.java")],
        )
        .unwrap();
        assert!(
            svc_filtered
                .warnings
                .iter()
                .any(|w| w.contains("common-dto/.apifox-helper.properties")),
            "expected common-dto rule warning, got {:?}",
            svc_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &svc_filtered).is_err());

        let other_id = id_for("other/src/main/java/demo/OtherController.java");
        let other_filtered = filter_export(export, &[other_id]).unwrap();
        assert!(
            other_filtered.warnings.is_empty(),
            "{:?}",
            other_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &other_filtered)
            .expect("unrelated module should not be blocked by parent or common-dto rule warnings");

        h.select_paths(&["parent/child/src/main/java/demo/ChildController.java"]);
        let child_sel = scan(&h.invocation(), "selection").unwrap();
        assert!(
            child_sel
                .warnings
                .iter()
                .any(|w| w.contains("parent/.apifox-helper.properties")),
            "selection scan should retain parent rule warning: {:?}",
            child_sel.warnings
        );
    }

    #[test]
    fn selection_and_method_scopes_preserve_in_scope_syntax_warnings_without_blaming_unrelated_files()
     {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/a_unrelated/ABroken.java",
            "package a_unrelated;\npublic class ABroken {",
        );
        let good_src = "package orders;\n@RestController\npublic class GoodOrderController {\n    @GetMapping(\"/orders\") public String list() { return \"ok\"; }\n    private String helper() { return \"\"; }\n}\n";
        let broken_src = "package orders;\n@RestController\npublic class BrokenOrderController {\n    @GetMapping(\"/broken\") public String broken() {";
        h.add_file("src/orders/GoodOrderController.java", good_src);
        h.add_file("src/orders/BrokenOrderController.java", broken_src);

        h.select_paths(&["src/orders"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 1);
        assert!(
            selected
                .warnings
                .iter()
                .any(|w| w.contains("src/orders/BrokenOrderController.java")),
            "directory selection should keep in-directory broken file warning: {:?}",
            selected.warnings
        );
        assert!(
            selected
                .warnings
                .iter()
                .all(|w| !w.contains("src/a_unrelated/ABroken.java")),
            "directory selection should drop unrelated broken file warning: {:?}",
            selected.warnings
        );

        h.open_editor(
            "src/orders/GoodOrderController.java",
            "java",
            good_src,
            &[(4, 4, 4, 4)],
        );
        let helper_err = scan(&h.invocation(), "method").unwrap_err().to_string();
        assert!(
            !helper_err.contains("ABroken.java"),
            "empty method scan should not blame unrelated broken file: {helper_err}"
        );

        h.open_editor(
            "src/orders/BrokenOrderController.java",
            "java",
            broken_src,
            &[(3, 4, 3, 4)],
        );
        let broken_err = scan(&h.invocation(), "method").unwrap_err().to_string();
        assert!(
            broken_err.contains("src/orders/BrokenOrderController.java"),
            "method scan inside broken file should surface that file's syntax error: {broken_err}"
        );
        assert!(
            !broken_err.contains("ABroken.java"),
            "method scan inside broken file should not blame ABroken.java: {broken_err}"
        );
    }

    #[test]
    fn broken_same_package_or_wildcard_source_is_not_shadowed_by_other_package_fallback() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/model/BaseDto.java",
            "package model;\npublic class BaseDto { public Long id;",
        );
        h.add_file(
            "src/model/UserDto.java",
            "package model;\npublic class UserDto extends BaseDto { public String name; }\n",
        );
        h.add_file(
            "src/other/BaseDto.java",
            "package other;\npublic class BaseDto { public String wrongField; }\n",
        );
        h.add_file(
            "src/web/UserController.java",
            "package web;\nimport model.UserDto;\n@RestController\npublic class UserController {\n    @GetMapping(\"/user\") public UserDto user() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/OtherController.java",
            "package web;\nimport other.BaseDto;\n@RestController\npublic class OtherController {\n    @GetMapping(\"/other\") public BaseDto other() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/BaseController.java",
            "package web;\npublic class BaseController {",
        );
        h.add_file(
            "src/web/ChildController.java",
            "package web;\n@RestController\npublic class ChildController extends BaseController {\n    @GetMapping(\"/child\") public String child() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "src/other/BaseController.java",
            "package other;\n@RequestMapping(\"/wrong\")\npublic class BaseController {}\n",
        );
        h.add_file(
            "src/pkg1/ItemDto.java",
            "package pkg1;\npublic class ItemDto { public String ok;",
        );
        h.add_file(
            "src/pkg2/ItemDto.java",
            "package pkg2;\npublic class ItemDto { public String wrongItem; }\n",
        );
        h.add_file(
            "src/web/WildcardController.java",
            "package web;\nimport pkg1.*;\n@RestController\npublic class WildcardController {\n    @GetMapping(\"/item\") public ItemDto item() { return null; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        let user_filtered =
            filter_export(export.clone(), &[id_for("src/web/UserController.java")]).unwrap();
        assert!(
            user_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/model/BaseDto.java")),
            "same-package broken BaseDto should not be shadowed by other.BaseDto: {:?}",
            user_filtered.warnings
        );
        let user_props = &user_filtered.document["components"]["schemas"]["UserDto"]["properties"];
        assert!(user_props.get("wrongField").is_none(), "{user_props}");
        assert!(prepare_upload_confirmation(&h.invocation(), &user_filtered).is_err());

        let other_filtered =
            filter_export(export.clone(), &[id_for("src/web/OtherController.java")]).unwrap();
        assert!(
            other_filtered.warnings.is_empty(),
            "{:?}",
            other_filtered.warnings
        );
        assert!(
            other_filtered.document["components"]["schemas"]["BaseDto"]["properties"]
                .get("wrongField")
                .is_some()
        );
        prepare_upload_confirmation(&h.invocation(), &other_filtered)
            .expect("explicit import of other.BaseDto should stay clean");

        let child_filtered =
            filter_export(export.clone(), &[id_for("src/web/ChildController.java")]).unwrap();
        assert_eq!(child_filtered.endpoints[0].path, "/child");
        assert!(
            child_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/web/BaseController.java")),
            "same-package broken BaseController should not be shadowed by other.BaseController: {:?}",
            child_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &child_filtered).is_err());

        let wildcard_id = id_for("src/web/WildcardController.java");
        let wildcard_filtered = filter_export(export, &[wildcard_id]).unwrap();
        assert!(
            wildcard_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/pkg1/ItemDto.java")),
            "wildcard broken ItemDto should not be shadowed by pkg2.ItemDto: {:?}",
            wildcard_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &wildcard_filtered).is_err());

        h.select_paths(&["src/web/UserController.java"]);
        let user_sel = scan(&h.invocation(), "selection").unwrap();
        assert!(
            user_sel
                .warnings
                .iter()
                .any(|w| w.contains("src/model/BaseDto.java")),
            "{:?}",
            user_sel.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &user_sel).is_err());

        h.select_paths(&["src/web/ChildController.java"]);
        let child_sel = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(child_sel.endpoints[0].path, "/child");
        assert!(
            child_sel
                .warnings
                .iter()
                .any(|w| w.contains("src/web/BaseController.java")),
            "{:?}",
            child_sel.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &child_sel).is_err());
    }

    #[test]
    fn broken_kotlin_unicode_and_constructor_lambda_nested_types_block_importing_controllers() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/dto/Models.kt",
            "package dto\ndata class 用户(val id: Long",
        );
        h.add_file(
            "src/dto/Outer.kt",
            "package dto\nclass Outer(val f: () -> Unit = {}) {\n    class Nested(val x: Int\n",
        );
        h.add_file(
            "src/dto/Bodyless.kt",
            "package dto\ndata class Empty(val id: Int)\nfun helper() {\n    val f = 1\n}\nclass Real {\n    class Inner(val x: Int\n",
        );
        h.add_file(
            "src/web/UnicodeController.java",
            "package web;\nimport dto.用户;\n@RestController\npublic class UnicodeController {\n    @GetMapping(\"/u\") public 用户 u() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/NestedController.java",
            "package web;\nimport dto.Outer.Nested;\n@RestController\npublic class NestedController {\n    @GetMapping(\"/n\") public Nested n() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/InnerController.java",
            "package web;\nimport dto.Real.Inner;\n@RestController\npublic class InnerController {\n    @GetMapping(\"/i\") public Inner i() { return null; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        for (controller, broken_file) in [
            ("src/web/UnicodeController.java", "src/dto/Models.kt"),
            ("src/web/NestedController.java", "src/dto/Outer.kt"),
            ("src/web/InnerController.java", "src/dto/Bodyless.kt"),
        ] {
            let filtered = filter_export(export.clone(), &[id_for(controller)]).unwrap();
            assert!(
                filtered.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} filter_export should keep {broken_file}: {:?}",
                filtered.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &filtered).is_err());

            h.select_paths(&[controller]);
            let selected = scan(&h.invocation(), "selection").unwrap();
            assert!(
                selected.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} selection scan should keep {broken_file}: {:?}",
                selected.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &selected).is_err());
        }
    }

    #[test]
    fn broken_ancestor_generic_argument_propagates_warning_and_blocks_wrong_package_binding() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/common/BaseController.java",
            "package common;\npublic class BaseController<T> {\n    @GetMapping(\"/item\") public T item() { return null; }\n}\n",
        );
        h.add_file(
            "src/common/UserDto.java",
            "package common;\npublic class UserDto { public String wrongCommonField; }\n",
        );
        h.add_file(
            "src/api/UserDto.java",
            "package api;\npublic class UserDto { public Long id;",
        );
        h.add_file(
            "src/api/UserController.java",
            "package api;\nimport common.BaseController;\n@RestController\npublic class UserController extends BaseController<UserDto> {}\n",
        );
        h.add_file(
            "src/common/BaseDto.java",
            "package common;\npublic class BaseDto<T> { public T data; }\n",
        );
        h.add_file(
            "src/common/ItemDto.java",
            "package common;\npublic class ItemDto { public String wrongCommonItem; }\n",
        );
        h.add_file(
            "src/api/ItemDto.java",
            "package api;\npublic class ItemDto { public String ok;",
        );
        h.add_file(
            "src/api/WrapDto.java",
            "package api;\nimport common.BaseDto;\npublic class WrapDto extends BaseDto<ItemDto> {}\n",
        );
        h.add_file(
            "src/api/WrapController.java",
            "package api;\n@RestController\npublic class WrapController {\n    @GetMapping(\"/wrap\") public WrapDto wrap() { return null; }\n}\n",
        );
        h.add_file(
            "src/common/CleanController.java",
            "package common;\n@RestController\npublic class CleanController {\n    @GetMapping(\"/clean\") public UserDto clean() { return null; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        let user_id = id_for("src/api/UserController.java");
        let user_filtered = filter_export(export.clone(), &[user_id]).unwrap();
        assert!(
            user_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/api/UserDto.java")),
            "broken generic arg on BaseController<UserDto> should propagate warning: {:?}",
            user_filtered.warnings
        );
        assert!(
            user_filtered.document["components"]["schemas"]
                .get("UserDto")
                .is_none(),
            "should not bind api.UserDto to common.UserDto: {:?}",
            user_filtered.document["components"]["schemas"]
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &user_filtered).is_err());

        let wrap_id = id_for("src/api/WrapController.java");
        let wrap_filtered = filter_export(export.clone(), &[wrap_id]).unwrap();
        assert!(
            wrap_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/api/ItemDto.java")),
            "broken generic arg on BaseDto<ItemDto> should propagate warning: {:?}",
            wrap_filtered.warnings
        );
        assert!(
            wrap_filtered.document["components"]["schemas"]
                .get("ItemDto")
                .is_none(),
            "should not bind api.ItemDto to common.ItemDto: {:?}",
            wrap_filtered.document["components"]["schemas"]
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &wrap_filtered).is_err());

        let clean_id = id_for("src/common/CleanController.java");
        let clean_filtered = filter_export(export, &[clean_id]).unwrap();
        assert!(
            clean_filtered.warnings.is_empty(),
            "{:?}",
            clean_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &clean_filtered)
            .expect("common.CleanController should stay clean");

        h.select_paths(&["src/api/UserController.java"]);
        let user_sel = scan(&h.invocation(), "selection").unwrap();
        assert!(
            user_sel
                .warnings
                .iter()
                .any(|w| w.contains("src/api/UserDto.java")),
            "{:?}",
            user_sel.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &user_sel).is_err());

        h.select_paths(&["src/api/WrapController.java"]);
        let wrap_sel = scan(&h.invocation(), "selection").unwrap();
        assert!(
            wrap_sel
                .warnings
                .iter()
                .any(|w| w.contains("src/api/ItemDto.java")),
            "{:?}",
            wrap_sel.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &wrap_sel).is_err());
    }

    #[test]
    fn broken_kotlin_recovers_types_after_unmatched_parens_and_unclosed_outer_class() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/dto/Models.kt",
            "package dto\nfun helper(x: Int\ndata class UserDto(val id: Long)\nclass Outer(val f: () -> Unit = {}) {\n    class Nested(val x: Int)\n}\n",
        );
        h.add_file(
            "src/dto/UnclosedFirst.kt",
            "package dto\nclass First {\n    fun broken() {\n        val a = 1\n}\nclass Second {\n    class Inner(val y: Int)\n}\n",
        );
        h.add_file(
            "src/dto/OuterSemi.kt",
            "package dto\nclass SemiOuter(val f: () -> Unit = { println(\"x\"); }) {\n    class SemiNested(val x: Int\n",
        );
        h.add_file(
            "src/web/UserDtoController.java",
            "package web;\nimport dto.UserDto;\n@RestController\npublic class UserDtoController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/OuterNestedController.java",
            "package web;\nimport dto.Outer.Nested;\n@RestController\npublic class OuterNestedController {\n    @GetMapping(\"/n\") public Nested n() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/SecondInnerController.java",
            "package web;\nimport dto.Second.Inner;\n@RestController\npublic class SecondInnerController {\n    @GetMapping(\"/i\") public Inner i() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/SemiNestedController.java",
            "package web;\nimport dto.SemiOuter.SemiNested;\n@RestController\npublic class SemiNestedController {\n    @GetMapping(\"/s\") public SemiNested s() { return null; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        for (controller, broken_file) in [
            ("src/web/UserDtoController.java", "src/dto/Models.kt"),
            ("src/web/OuterNestedController.java", "src/dto/Models.kt"),
            (
                "src/web/SecondInnerController.java",
                "src/dto/UnclosedFirst.kt",
            ),
            ("src/web/SemiNestedController.java", "src/dto/OuterSemi.kt"),
        ] {
            let filtered = filter_export(export.clone(), &[id_for(controller)]).unwrap();
            assert!(
                filtered.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} filter_export should keep {broken_file}: {:?}",
                filtered.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &filtered).is_err());

            h.select_paths(&[controller]);
            let selected = scan(&h.invocation(), "selection").unwrap();
            assert!(
                selected.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} selection scan should keep {broken_file}: {:?}",
                selected.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &selected).is_err());
        }
    }

    #[test]
    fn broken_static_route_constant_is_not_resolved_from_external_or_fallback_holder() {
        let mut stale_external = source::parse(
            "external/routing/Routes.java",
            "package routing;\npublic class Routes {\n    public static final String BASE = \"/stale\";\n}\n",
        )
        .pop()
        .unwrap();
        stale_external.is_external = true;

        let fallback = source::parse(
            "src/fallback/Defaults.java",
            "package fallback;\npublic class Defaults {\n    public static final String BASE = \"/fallback\";\n}\n",
        )
        .pop()
        .unwrap();

        let ctrl_explicit = source::parse(
            "src/web/ExplicitRouteController.java",
            "package web;\nimport static routing.Routes.BASE;\n@RestController\npublic class ExplicitRouteController {\n    @GetMapping(BASE) public String ok() { return \"ok\"; }\n}\n",
        )
        .pop()
        .unwrap();

        let ctrl_wildcard = source::parse(
            "src/web/WildcardRouteController.java",
            "package web;\nimport static routing.Routes.*;\nimport static fallback.Defaults.*;\n@RestController\npublic class WildcardRouteController {\n    @GetMapping(BASE) public String ok() { return \"ok\"; }\n}\n",
        )
        .pop()
        .unwrap();

        let broken = source::broken_source_summary(
            "src/routing/Routes.java",
            "package routing;\npublic class Routes {\n    public static final String BASE = \"/new\";",
            "源码语法未完成：第 2 行 { 未闭合（src/routing/Routes.java），请完成源码编辑后重新扫描"
                .into(),
        );

        let export = openapi::generate_with_diagnostics(
            &[stale_external, fallback, ctrl_explicit, ctrl_wildcard],
            &Scope::default(),
            "API",
            &crate::project::ProjectContext::default(),
            &[broken],
            &[],
        );

        assert!(
            export.endpoints.is_empty(),
            "broken static route holder should not export stale or fallback endpoints: {:?}",
            export
                .endpoints
                .iter()
                .map(|ep| &ep.path)
                .collect::<Vec<_>>()
        );
        assert!(
            export.warnings.iter().any(|w| {
                w.contains("src/web/ExplicitRouteController.java")
                    && w.contains("src/routing/Routes.java")
            }),
            "expected broken route warning for ExplicitRouteController: {:?}",
            export.warnings
        );
        assert!(
            export.warnings.iter().any(|w| {
                w.contains("src/web/WildcardRouteController.java")
                    && w.contains("src/routing/Routes.java")
            }),
            "expected broken route warning for WildcardRouteController: {:?}",
            export.warnings
        );
    }

    #[test]
    fn ancestor_generic_bindings_are_not_double_substituted() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file("src/A.java", "public class A { public String dtoField; }\n");
        h.add_file(
            "src/Parent.java",
            "public class Parent<T> {\n    @GetMapping(\"/a\") public T getA() { return null; }\n}\n",
        );
        h.add_file(
            "src/Mid.java",
            "public class Mid<A, B> extends Parent<B> {}\n",
        );
        h.add_file(
            "src/Ctrl.java",
            "@RestController\npublic class Ctrl extends Mid<String, A> {}\n",
        );

        let export = scan(&h.invocation(), "project").unwrap();
        assert!(export.warnings.is_empty(), "{:?}", export.warnings);
        assert_eq!(export.endpoints.len(), 1);
        let schema_ref = export.endpoints[0].operation["responses"]["200"]["content"]
            ["application/json"]["schema"]["$ref"]
            .as_str();
        assert_eq!(schema_ref, Some("#/components/schemas/A"));
        assert!(
            export.document["components"]["schemas"]["A"]["properties"]
                .get("dtoField")
                .is_some()
        );
    }

    #[test]
    fn broken_kotlin_backtick_type_blocks_importing_controller() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/dto/BacktickModels.kt",
            "package dto\ndata class `User-Dto`(val id: Long",
        );
        h.add_file(
            "src/web/BacktickController.kt",
            "package web\nimport dto.`User-Dto`\n@RestController\nclass BacktickController {\n    @GetMapping(\"/bt\") fun bt(): `User-Dto`? = null\n}\n",
        );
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
        let bt_id = export.endpoints[0].operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let filtered = filter_export(export, &[bt_id]).unwrap();
        assert!(
            filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/dto/BacktickModels.kt")),
            "filter_export should retain backtick model warning: {:?}",
            filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &filtered).is_err());

        h.select_paths(&["src/web/BacktickController.kt"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert!(
            selected
                .warnings
                .iter()
                .any(|w| w.contains("src/dto/BacktickModels.kt")),
            "selection scan should retain backtick model warning: {:?}",
            selected.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &selected).is_err());
    }

    #[test]
    fn broken_kotlin_constructor_local_class_and_unclosed_header_recovery() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/dto/LocalInCtor.kt",
            "package dto\nclass LocalOuter(val f: () -> Unit = { class Local {} }) {\n    class LocalNested(val x: Int\n",
        );
        h.add_file(
            "src/dto/BrokenHeaderRecovery.kt",
            "package dto\ndata class BrokenHeader(val x: Int\nclass RealOuter {\n    fun oops() { val a = 1) }\n    class RealNested(val y: Int)\n}\n",
        );
        h.add_file(
            "src/web/LocalNestedController.java",
            "package web;\nimport dto.LocalOuter.LocalNested;\n@RestController\npublic class LocalNestedController {\n    @GetMapping(\"/ln\") public LocalNested ln() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/RealNestedController.java",
            "package web;\nimport dto.RealOuter.RealNested;\n@RestController\npublic class RealNestedController {\n    @GetMapping(\"/rn\") public RealNested rn() { return null; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        for (controller, broken_file) in [
            (
                "src/web/LocalNestedController.java",
                "src/dto/LocalInCtor.kt",
            ),
            (
                "src/web/RealNestedController.java",
                "src/dto/BrokenHeaderRecovery.kt",
            ),
        ] {
            let filtered = filter_export(export.clone(), &[id_for(controller)]).unwrap();
            assert!(
                filtered.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} filter_export should retain {broken_file}: {:?}",
                filtered.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &filtered).is_err());

            h.select_paths(&[controller]);
            let selected = scan(&h.invocation(), "selection").unwrap();
            assert!(
                selected.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} selection scan should retain {broken_file}: {:?}",
                selected.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &selected).is_err());
        }
    }

    #[test]
    fn broken_enclosing_type_with_unterminated_string_blocks_nested_import() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/dto/Outer.java",
            "package dto;\npublic class Outer {\n    String broken = \"unterminated\n    public static class Nested { public int id; }\n}\n",
        );
        h.add_file(
            "src/dto/KtOuter.kt",
            "package dto\nclass KtOuter {\n    val broken = \"unterminated\n    class Nested(val id: Int)\n}\n",
        );
        h.add_file(
            "src/web/ExplicitNestedController.java",
            "package web;\nimport dto.Outer.Nested;\n@RestController\npublic class ExplicitNestedController {\n    @GetMapping(\"/en\") public Nested get() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/WildcardNestedController.java",
            "package web;\nimport dto.Outer.*;\n@RestController\npublic class WildcardNestedController {\n    @GetMapping(\"/wn\") public Nested get() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/KtNestedController.java",
            "package web;\nimport dto.KtOuter.Nested;\n@RestController\npublic class KtNestedController {\n    @GetMapping(\"/kn\") public Nested get() { return null; }\n}\n",
        );
        h.add_file(
            "src/web/CleanController.java",
            "package web;\n@RestController\npublic class CleanController {\n    @GetMapping(\"/clean\") public String clean() { return \"ok\"; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        for (controller, broken_file) in [
            (
                "src/web/ExplicitNestedController.java",
                "src/dto/Outer.java",
            ),
            (
                "src/web/WildcardNestedController.java",
                "src/dto/Outer.java",
            ),
            ("src/web/KtNestedController.java", "src/dto/KtOuter.kt"),
        ] {
            let filtered = filter_export(export.clone(), &[id_for(controller)]).unwrap();
            assert!(
                filtered.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} filter_export should retain {broken_file}: {:?}",
                filtered.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &filtered).is_err());

            h.select_paths(&[controller]);
            let selected = scan(&h.invocation(), "selection").unwrap();
            assert!(
                selected.warnings.iter().any(|w| w.contains(broken_file)),
                "{controller} selection scan should retain {broken_file}: {:?}",
                selected.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &selected).is_err());
        }

        let clean_id = id_for("src/web/CleanController.java");
        let clean_filtered = filter_export(export, &[clean_id]).unwrap();
        assert!(
            clean_filtered.warnings.is_empty(),
            "{:?}",
            clean_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &clean_filtered)
            .expect("clean controller should not be blocked by Outer/KtOuter");
    }

    #[test]
    fn implicit_platform_types_are_not_blocked_by_unrelated_broken_kotlin_utility_or_other_pkg_class()
     {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/unrelated/String.kt",
            "package unrelated\nfun String.trimSafe(x: Int",
        );
        h.add_file(
            "src/api/String.kt",
            "package api\nfun String.localHelper(x: Int",
        );
        h.add_file(
            "src/unrelated/List.java",
            "package unrelated;\npublic class List {",
        );
        h.add_file(
            "src/unrelated/LocalDate.java",
            "package unrelated;\npublic class LocalDate {",
        );
        h.add_file(
            "src/common/BaseController.java",
            "package common;\npublic class BaseController<T> {\n    @GetMapping(\"/base\") public T get() { return null; }\n}\n",
        );
        h.add_file(
            "src/common/R.java",
            "package common;\npublic class R<T> { public T data; }\n",
        );
        h.add_file(
            "src/api/CleanBaseController.java",
            "package api;\nimport common.BaseController;\nimport common.R;\nimport java.time.*;\n@RestController\npublic class CleanBaseController extends BaseController<String> {\n    @GetMapping(\"/wrap\") public R<String> wrap() { return null; }\n    @GetMapping(\"/list\") public List<String> list() { return null; }\n    @GetMapping(\"/date\") public LocalDate date() { return null; }\n}\n",
        );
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
        let ids: Vec<String> = export
            .endpoints
            .iter()
            .filter(|ep| ep.file == "src/api/CleanBaseController.java")
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids.len(), 4);

        let filtered = filter_export(export, &ids).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &filtered)
            .expect("CleanBaseController filter_export should not be blocked by utility String.kt or unrelated List/LocalDate");

        h.select_paths(&["src/api/CleanBaseController.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 4);
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("CleanBaseController selection scan should not be blocked");
    }

    #[test]
    fn broken_kotlin_file_with_preceding_helper_retains_filename_hint_for_explicit_import() {
        for broken_dto in [
            "package dto\nclass Helper {\n    val s = \"unterminated\n}\ndata class UserDto(val id: Long)\n",
            "package dto\nfun helper() {\n    val s = \"unterminated\n}\ndata class UserDto(val id: Long)\n",
        ] {
            let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
                "project.read",
                "editor.read",
                "storage",
            ]);
            h.add_file("src/dto/UserDto.kt", broken_dto);
            h.add_file(
                "src/api/ApiController.kt",
                "package api\nimport dto.UserDto\n@RestController\n@RequestMapping(\"/api\")\nclass ApiController {\n    @GetMapping(\"/user\")\n    fun getUser(): UserDto = throw RuntimeException()\n}\n",
            );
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
            assert_eq!(export.endpoints.len(), 1);
            let id = export.endpoints[0].operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned();

            let filtered = filter_export(export, &[id]).unwrap();
            assert!(
                filtered
                    .warnings
                    .iter()
                    .any(|w| w.contains("src/dto/UserDto.kt")),
                "filter_export should retain src/dto/UserDto.kt: {:?}",
                filtered.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &filtered).is_err());

            h.select_paths(&["src/api/ApiController.kt"]);
            let selected = scan(&h.invocation(), "selection").unwrap();
            assert!(
                selected
                    .warnings
                    .iter()
                    .any(|w| w.contains("src/dto/UserDto.kt")),
                "selection scan should retain src/dto/UserDto.kt: {:?}",
                selected.warnings
            );
            assert!(prepare_upload_confirmation(&h.invocation(), &selected).is_err());
        }
    }

    #[test]
    fn generic_controller_and_method_type_params_are_not_matched_to_unrelated_broken_classes() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file("src/other/T.java", "package other;\npublic class T {\n");
        h.add_file("src/other/K.java", "package other;\npublic class K {\n");
        h.add_file(
            "src/base/Base.java",
            "package base;\npublic class Base<V> {\n    @GetMapping(\"/item\") public V getItem() { return null; }\n}\n",
        );
        h.add_file(
            "src/api/ApiController.java",
            "package api;\nimport base.Base;\n@RestController\n@RequestMapping(\"/api\")\npublic class ApiController<T> extends Base<T> {\n    @GetMapping(\"/ping\") public String ping() { return \"ok\"; }\n    @PostMapping(\"/echo\") public <K> String echo(@RequestBody K body) { return \"ok\"; }\n}\n",
        );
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
        let ping_id = export
            .endpoints
            .iter()
            .find(|ep| ep.path == "/api/ping")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let all_ids: Vec<String> = export
            .endpoints
            .iter()
            .filter(|ep| ep.file == "src/api/ApiController.java")
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(all_ids.len(), 3);

        let ping_filtered = filter_export(export.clone(), &[ping_id]).unwrap();
        assert!(
            ping_filtered.warnings.is_empty(),
            "{:?}",
            ping_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &ping_filtered)
            .expect("/api/ping should not be blocked by unrelated other/T.java or other/K.java");

        let all_filtered = filter_export(export, &all_ids).unwrap();
        assert!(
            !all_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/other/T.java") || w.contains("src/other/K.java")),
            "controller endpoints should not attach unrelated T.java/K.java syntax errors: {:?}",
            all_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &all_filtered)
            .expect("generic controller endpoints should not fail syntax gate");

        h.select_paths(&["src/api/ApiController.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 3);
        assert!(
            !selected
                .warnings
                .iter()
                .any(|w| w.contains("src/other/T.java") || w.contains("src/other/K.java")),
            "selection scan should not attach unrelated T.java/K.java syntax errors: {:?}",
            selected.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("selection scan on generic controller should not fail syntax gate");
    }

    #[test]
    fn escaped_kotlin_generic_parameter_names_substitute_consistently() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/dto/Box.kt",
            "package dto\ndata class Box<`T`>(val value: `T`)\ndata class MixedBox<`T`>(val value: T)\n",
        );
        h.add_file(
            "src/api/BoxController.kt",
            "package api\nimport dto.Box\nimport dto.MixedBox\n@RestController\n@RequestMapping(\"/api\")\nclass BoxController {\n    @GetMapping(\"/box\")\n    fun getBox(): Box<String> = throw RuntimeException()\n    @GetMapping(\"/mixed\")\n    fun getMixed(): MixedBox<String> = throw RuntimeException()\n}\n",
        );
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
        assert_eq!(export.endpoints.len(), 2);
        assert!(export.warnings.is_empty(), "{:?}", export.warnings);
        let schemas = export.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        for model in ["BoxString", "MixedBoxString"] {
            let schema = schemas
                .get(model)
                .unwrap_or_else(|| panic!("missing schema for {model}: {schemas:?}"));
            assert_eq!(
                schema["properties"]["value"]["type"], "string",
                "escaped generic parameter in {model} should substitute to string: {schema:?}"
            );
        }
    }

    #[test]
    fn filename_hint_in_broken_utility_file_does_not_shadow_parsed_enclosing_class() {
        for broken_util in [
            "package api\nfun ApiController.ext(x: Int",
            "/* unterminated\npackage api\nfun ApiController.ext()",
        ] {
            let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
                "project.read",
                "editor.read",
                "storage",
            ]);
            h.add_file(
                "src/api/Base.kt",
                "package api\nopen class Base<T> {\n    @GetMapping(\"/base\")\n    fun base(): T = throw RuntimeException()\n}\n",
            );
            h.add_file(
                "src/api/Controllers.kt",
                "package api\n@RestController\n@RequestMapping(\"/api\")\nclass ApiController : Base<String>() {\n    @GetMapping(\"/ping\")\n    fun ping(): String = \"ok\"\n}\n",
            );
            h.add_file("src/api/ApiController.kt", broken_util);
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
            let ids: Vec<String> = export
                .endpoints
                .iter()
                .filter(|ep| ep.file == "src/api/Controllers.kt")
                .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(
                ids.len(),
                2,
                "Controllers.kt should keep both /api/ping and inherited /api/base: {:?}",
                export
                    .endpoints
                    .iter()
                    .map(|ep| (&ep.file, &ep.path))
                    .collect::<Vec<_>>()
            );

            let filtered = filter_export(export, &ids).unwrap();
            assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
            prepare_upload_confirmation(&h.invocation(), &filtered)
                .expect("filter_export for Controllers.kt should not be blocked by utility ApiController.kt");

            h.select_paths(&["src/api/Controllers.kt"]);
            let selected = scan(&h.invocation(), "selection").unwrap();
            assert_eq!(selected.endpoints.len(), 2);
            assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
            prepare_upload_confirmation(&h.invocation(), &selected)
                .expect("selection scan for Controllers.kt should not be blocked by utility ApiController.kt");
        }
    }

    #[test]
    fn concrete_binding_matching_generic_parameter_name_resolves_concrete_model() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file("src/Item.java", "public class Item { public String id; }\n");
        h.add_file(
            "src/Page.java",
            "public class Page<Item> { public Item value; }\n",
        );
        h.add_file(
            "src/Base.java",
            "public class Base<Item> {\n    @GetMapping(\"/base-item\") public Item baseItem() { return null; }\n}\n",
        );
        h.add_file(
            "src/Ctrl.java",
            "@RestController\n@RequestMapping(\"/api\")\npublic class Ctrl extends Base<Item> {\n    @GetMapping(\"/page\") public Page<Item> page() { return null; }\n}\n",
        );
        h.add_file("src/other/T.java", "package other;\npublic class T {\n");
        h.add_file(
            "src/GenericCtrl.java",
            "@RestController\n@RequestMapping(\"/generic\")\npublic class GenericCtrl<T> {\n    @GetMapping(\"/page\") public Page<T> page() { return null; }\n}\n",
        );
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
        let ctrl_ids: Vec<String> = export
            .endpoints
            .iter()
            .filter(|ep| ep.file == "src/Ctrl.java")
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ctrl_ids.len(), 2);

        let ctrl_filtered = filter_export(export.clone(), &ctrl_ids).unwrap();
        assert!(
            ctrl_filtered.warnings.is_empty(),
            "Ctrl should have no warnings: {:?}",
            ctrl_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &ctrl_filtered)
            .expect("Ctrl should pass syntax gate");

        let schemas = ctrl_filtered.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        let item_schema = schemas.get("Item").expect("Item schema should exist");
        assert_eq!(item_schema["properties"]["id"]["type"], "string");
        let page_schema = schemas
            .get("PageItem")
            .expect("PageItem schema should exist");
        let value_prop = &page_schema["properties"]["value"];
        assert_eq!(
            value_prop["$ref"]
                .as_str()
                .or_else(|| value_prop["allOf"][0]["$ref"].as_str()),
            Some("#/components/schemas/Item"),
            "Page<Item>.value should reference Item: {page_schema:?}"
        );

        let generic_id = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "src/GenericCtrl.java")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let generic_filtered = filter_export(export, &[generic_id]).unwrap();
        assert!(
            !generic_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/other/T.java")),
            "GenericCtrl returning Page<T> should not match unrelated other/T.java: {:?}",
            generic_filtered.warnings
        );
    }

    #[test]
    fn broken_nested_class_sharing_wildcard_imported_simple_name_does_not_block_clean_controller() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/api/Other.java",
            "package api;\npublic class Other {\n    public static class UserDto {\n        public Long id;\n    }\n    public void unfinished(\n",
        );
        h.add_file(
            "src/model/UserDto.java",
            "package model;\npublic class UserDto { public Long id; }\n",
        );
        h.add_file(
            "src/api/Controller.java",
            "package api;\nimport model.*;\n@RestController\n@RequestMapping(\"/api\")\npublic class Controller {\n    @GetMapping(\"/user\") public UserDto getUser() { return null; }\n}\n",
        );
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
        let id = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "src/api/Controller.java")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();

        let filtered = filter_export(export, &[id]).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &filtered)
            .expect("Controller importing model.* should not be blocked by api.Other.UserDto");
        let schemas = filtered.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        let user_dto = schemas.get("UserDto").expect("UserDto schema should exist");
        assert_eq!(user_dto["properties"]["id"]["type"], "integer");

        h.select_paths(&["src/api/Controller.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 1);
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("selection scan on Controller should not be blocked by api.Other.UserDto");
    }

    #[test]
    fn type_variable_schema_cache_does_not_collide_with_concrete_model_of_same_name() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file("src/Item.java", "public class Item { public String id; }\n");
        h.add_file(
            "src/Page.java",
            "public class Page<T> { public T value; }\n",
        );
        h.add_file(
            "src/AController.java",
            "@RestController\n@RequestMapping(\"/a\")\npublic class AController<Item> {\n    @GetMapping(\"/page\") public Page<Item> page() { return null; }\n}\n",
        );
        h.add_file(
            "src/BController.java",
            "@RestController\n@RequestMapping(\"/b\")\npublic class BController {\n    @GetMapping(\"/page\") public Page<Item> page() { return null; }\n}\n",
        );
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
        let b_id = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "src/BController.java")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let b_filtered = filter_export(export, &[b_id]).unwrap();
        assert!(b_filtered.warnings.is_empty(), "{:?}", b_filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &b_filtered)
            .expect("concrete BController should pass syntax gate");

        let resp_ref = b_filtered.endpoints[0].operation["responses"]["200"]["content"]
            ["application/json"]["schema"]["$ref"]
            .as_str()
            .expect("BController response should reference a Page schema");
        let schema_key = resp_ref
            .strip_prefix("#/components/schemas/")
            .expect("schema $ref should point to #/components/schemas/");
        let schemas = b_filtered.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        let page_schema = schemas
            .get(schema_key)
            .unwrap_or_else(|| panic!("missing {schema_key}: {schemas:?}"));
        let value_prop = &page_schema["properties"]["value"];
        assert_eq!(
            value_prop["$ref"]
                .as_str()
                .or_else(|| value_prop["allOf"][0]["$ref"].as_str()),
            Some("#/components/schemas/Item"),
            "concrete Page<Item>.value should expand Item instead of reusing AController's type-var schema: {page_schema:?}"
        );
        let item_schema = schemas.get("Item").expect("Item schema should exist");
        assert_eq!(item_schema["properties"]["id"]["type"], "string");
    }

    #[test]
    fn java_generic_parameter_named_out_or_in_is_preserved() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/Box.java",
            "public class Box<out> { public out value; }\n",
        );
        h.add_file(
            "src/BoxController.java",
            "@RestController\n@RequestMapping(\"/box\")\npublic class BoxController {\n    @GetMapping(\"/out\") public Box<String> getOut() { return null; }\n}\n",
        );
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
        assert!(export.warnings.is_empty(), "{:?}", export.warnings);
        let schemas = export.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        let box_schema = schemas
            .get("BoxString")
            .expect("BoxString schema should exist");
        assert_eq!(box_schema["properties"]["value"]["type"], "string");
    }

    #[test]
    fn broken_kotlin_utility_filename_hint_does_not_block_wildcard_import() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file("src/api/UserDto.kt", "package api\nfun String.pretty() {\n");
        h.add_file(
            "src/model/UserDto.java",
            "package model;\npublic class UserDto { public Long id; }\n",
        );
        h.add_file(
            "src/api/Controller.java",
            "package api;\nimport model.*;\n@RestController\n@RequestMapping(\"/api\")\npublic class Controller {\n    @GetMapping(\"/user\") public UserDto getUser() { return null; }\n}\n",
        );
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
        let id = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "src/api/Controller.java")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();

        let filtered = filter_export(export, &[id]).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &filtered).expect(
            "Controller importing model.* should not be blocked by api/UserDto.kt utility hint",
        );
        let schemas = filtered.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        let user_dto = schemas.get("UserDto").expect("UserDto schema should exist");
        assert_eq!(user_dto["properties"]["id"]["type"], "integer");

        h.select_paths(&["src/api/Controller.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 1);
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected).expect(
            "selection scan on Controller should not be blocked by api/UserDto.kt utility hint",
        );
    }

    #[test]
    fn multi_module_broken_dto_blocks_own_module_without_blocking_sibling_module() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "module-a/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto {\n",
        );
        h.add_file(
            "module-b/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String fromB; }\n",
        );
        h.add_file(
            "module-a/src/main/java/api/AController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/a\")\npublic class AController {\n    @GetMapping(\"/user\") public UserDto getUser() { return null; }\n}\n",
        );
        h.add_file(
            "module-b/src/main/java/api/BController.java",
            "package api;\nimport dto.*;\n@RestController\n@RequestMapping(\"/b\")\npublic class BController {\n    @GetMapping(\"/user\") public UserDto getUser() { return null; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        let a_filtered = filter_export(
            export.clone(),
            &[id_for("module-a/src/main/java/api/AController.java")],
        )
        .unwrap();
        assert!(
            a_filtered
                .warnings
                .iter()
                .any(|w| w.contains("module-a/src/main/java/dto/UserDto.java")),
            "AController filter_export should retain module-a broken UserDto: {:?}",
            a_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &a_filtered).is_err());

        h.select_paths(&["module-a/src/main/java/api/AController.java"]);
        let a_selected = scan(&h.invocation(), "selection").unwrap();
        assert!(
            a_selected
                .warnings
                .iter()
                .any(|w| w.contains("module-a/src/main/java/dto/UserDto.java")),
            "AController selection scan should retain module-a broken UserDto: {:?}",
            a_selected.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &a_selected).is_err());

        let b_id = id_for("module-b/src/main/java/api/BController.java");
        let b_filtered = filter_export(export, &[b_id]).unwrap();
        assert!(b_filtered.warnings.is_empty(), "{:?}", b_filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &b_filtered)
            .expect("BController filter_export should not be blocked by module-a UserDto");
        let schemas = b_filtered.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        let user_dto = schemas.get("UserDto").expect("UserDto schema should exist");
        assert_eq!(user_dto["properties"]["fromB"]["type"], "string");

        h.select_paths(&["module-b/src/main/java/api/BController.java"]);
        let b_selected = scan(&h.invocation(), "selection").unwrap();
        assert!(b_selected.warnings.is_empty(), "{:?}", b_selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &b_selected)
            .expect("BController selection scan should not be blocked by module-a UserDto");
    }

    #[test]
    fn java_generic_parameter_named_open_is_preserved() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/Box.java",
            "public class Box<open> { public java.util.List<open> values; }\n",
        );
        h.add_file(
            "src/BoxController.java",
            "@RestController\n@RequestMapping(\"/box\")\npublic class BoxController {\n    @GetMapping(\"/open\") public Box<String> getOpen() { return null; }\n}\n",
        );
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
        assert!(export.warnings.is_empty(), "{:?}", export.warnings);
        let schemas = export.document["components"]["schemas"]
            .as_object()
            .expect("components.schemas should be an object");
        let box_schema = schemas
            .get("BoxString")
            .expect("BoxString schema should exist");
        assert_eq!(box_schema["properties"]["values"]["type"], "array");
        assert_eq!(
            box_schema["properties"]["values"]["items"]["type"],
            "string"
        );
    }

    #[test]
    fn multi_module_same_qualified_dto_gets_distinct_schema_cache_and_diagnostics() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "module-a/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String fromA; }\n",
        );
        h.add_file(
            "module-b/src/main/java/dto/BaseDto.java",
            "package dto;\npublic class BaseDto {\n",
        );
        h.add_file(
            "module-b/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto extends BaseDto { public String fromB; }\n",
        );
        h.add_file(
            "module-a/src/main/java/api/AController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/a\")\npublic class AController {\n    @GetMapping(\"/user\") public UserDto getUser() { return null; }\n}\n",
        );
        h.add_file(
            "module-b/src/main/java/api/BController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/b\")\npublic class BController {\n    @GetMapping(\"/user\") public UserDto getUser() { return null; }\n}\n",
        );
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
        let id_for = |file: &str| {
            export
                .endpoints
                .iter()
                .find(|ep| ep.file == file)
                .unwrap()
                .operation["operationId"]
                .as_str()
                .unwrap()
                .to_owned()
        };

        let a_id = id_for("module-a/src/main/java/api/AController.java");
        let a_filtered = filter_export(export.clone(), &[a_id]).unwrap();
        assert!(a_filtered.warnings.is_empty(), "{:?}", a_filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &a_filtered)
            .expect("AController filter_export should pass");
        let a_ref = a_filtered.endpoints[0].operation["responses"]["200"]["content"]
            ["application/json"]["schema"]["$ref"]
            .as_str()
            .unwrap()
            .strip_prefix("#/components/schemas/")
            .unwrap();
        assert_eq!(
            a_filtered.document["components"]["schemas"][a_ref]["properties"]["fromA"]["type"],
            "string"
        );

        let b_id = id_for("module-b/src/main/java/api/BController.java");
        let b_filtered = filter_export(export, &[b_id]).unwrap();
        assert!(
            b_filtered
                .warnings
                .iter()
                .any(|w| w.contains("module-b/src/main/java/dto/BaseDto.java")),
            "BController filter_export should retain module-b broken BaseDto: {:?}",
            b_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &b_filtered).is_err());

        h.select_paths(&["module-b/src/main/java/api/BController.java"]);
        let b_selected = scan(&h.invocation(), "selection").unwrap();
        assert!(
            b_selected
                .warnings
                .iter()
                .any(|w| w.contains("module-b/src/main/java/dto/BaseDto.java")),
            "BController selection scan should retain module-b broken BaseDto: {:?}",
            b_selected.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &b_selected).is_err());
    }

    #[test]
    fn inherited_method_preserves_per_occurrence_type_variable_vs_concrete_dto() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/common/UserDto.java",
            "package common;\npublic class UserDto { public String name; }\n",
        );
        h.add_file(
            "src/common/Base.java",
            "package common;\nimport org.springframework.data.util.Pair;\npublic class Base<T> {\n    @GetMapping(\"/pair\") public Pair<T, UserDto> getPair() { return null; }\n}\n",
        );
        h.add_file(
            "src/api/Controller.java",
            "package api;\nimport common.Base;\n@RestController\n@RequestMapping(\"/api\")\npublic class Controller<UserDto> extends Base<UserDto> {}\n",
        );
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
        assert_eq!(export.endpoints.len(), 1);
        let pair_schema = &export.endpoints[0].operation["responses"]["200"]["content"]["application/json"]
            ["schema"];
        assert_eq!(
            pair_schema["properties"]["first"]["x-apifox-unresolved"],
            "UserDto"
        );
        let second_ref = pair_schema["properties"]["second"]["$ref"]
            .as_str()
            .or_else(|| pair_schema["properties"]["second"]["allOf"][0]["$ref"].as_str())
            .expect("Pair.second should reference concrete common.UserDto");
        let dto_key = second_ref
            .strip_prefix("#/components/schemas/")
            .expect("schema ref");
        assert_eq!(
            export.document["components"]["schemas"][dto_key]["properties"]["name"]["type"],
            "string"
        );
    }

    #[test]
    fn cross_module_broken_enclosing_controller_does_not_block_sibling_module() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "module-a/src/main/java/api/Controller.java",
            "package api;\npublic class Controller {\n",
        );
        h.add_file(
            "module-b/src/main/java/common/Base.java",
            "package common;\npublic class Base<T> {\n    @GetMapping(\"/base\") public T base() { return null; }\n}\n",
        );
        h.add_file(
            "module-b/src/main/java/api/Controller.java",
            "package api;\nimport common.Base;\n@RestController\n@RequestMapping(\"/b\")\npublic class Controller extends Base<String> {\n    @GetMapping(\"/ping\") public String ping() { return \"ok\"; }\n}\n",
        );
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
        let ids: Vec<String> = export
            .endpoints
            .iter()
            .filter(|ep| ep.file == "module-b/src/main/java/api/Controller.java")
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids.len(), 2);

        let filtered = filter_export(export, &ids).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &filtered).expect(
            "module-b Controller filter_export should not be blocked by module-a Controller",
        );

        h.select_paths(&["module-b/src/main/java/api/Controller.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 2);
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected).expect(
            "module-b Controller selection scan should not be blocked by module-a Controller",
        );
    }

    #[test]
    fn broken_hutool_tree_config_does_not_corrupt_tree_keys_and_blocks_tree_endpoints_only() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/config/TreeConfig.java",
            "package config;\nimport cn.hutool.core.lang.tree.TreeNodeConfig;\npublic class TreeConfig {\n    static { TreeNodeConfig.DEFAULT_CONFIG.setIdKey(\"id\"); }\n}\n",
        );
        h.add_file(
            "src/config/WipTreeConfig.java",
            "package config;\nimport cn.hutool.core.lang.tree.TreeNodeConfig;\npublic class WipTreeConfig {\n    static { TreeNodeConfig.DEFAULT_CONFIG.setIdKey(\"draftId\"); }\n",
        );
        h.add_file(
            "src/dto/SimpleDto.java",
            "package dto;\npublic class SimpleDto { public String name; }\n",
        );
        h.add_file(
            "src/api/TreeController.java",
            "package api;\nimport cn.hutool.core.lang.tree.Tree;\nimport dto.SimpleDto;\n@RestController\n@RequestMapping(\"/api\")\npublic class TreeController {\n    @GetMapping(\"/ping\") public String ping() { return \"ok\"; }\n    @GetMapping(\"/dto\") public SimpleDto dto() { return null; }\n    @GetMapping(\"/tree\") public Tree<Long> tree() { return null; }\n}\n",
        );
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
        let ping_id = export
            .endpoints
            .iter()
            .find(|ep| ep.path == "/api/ping")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let dto_id = export
            .endpoints
            .iter()
            .find(|ep| ep.path == "/api/dto")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let tree_id = export
            .endpoints
            .iter()
            .find(|ep| ep.path == "/api/tree")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();

        let ping_filtered = filter_export(export.clone(), &[ping_id]).unwrap();
        assert!(
            ping_filtered.warnings.is_empty(),
            "{:?}",
            ping_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &ping_filtered)
            .expect("/api/ping should not be blocked by WipTreeConfig.java");

        let dto_filtered = filter_export(export.clone(), &[dto_id]).unwrap();
        assert!(
            dto_filtered.warnings.is_empty(),
            "ordinary DTO endpoint should not receive Tree config warning: {:?}",
            dto_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &dto_filtered)
            .expect("/api/dto should not be blocked by WipTreeConfig.java");

        let tree_filtered = filter_export(export, &[tree_id]).unwrap();
        assert!(
            tree_filtered
                .warnings
                .iter()
                .any(|w| w.contains("src/config/WipTreeConfig.java")),
            "Tree endpoint filter_export should retain WipTreeConfig.java warning: {:?}",
            tree_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &tree_filtered).is_err());

        let tree_ref =
            tree_filtered.endpoints[0].operation["responses"]["200"]["content"]["application/json"]
                ["schema"]["$ref"]
                .as_str()
                .unwrap()
                .strip_prefix("#/components/schemas/")
                .unwrap();
        assert!(
            tree_filtered.document["components"]["schemas"][tree_ref]["properties"]["id"]
                .is_object(),
            "WipTreeConfig should not corrupt clean Tree id key: {:?}",
            tree_filtered.document["components"]["schemas"][tree_ref]
        );
    }

    #[test]
    fn inherited_route_constant_resolves_in_declaring_base_before_broken_subclass_type() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/routing/Routes.java",
            "package routing;\npublic class Routes {\n    public static final String BASE = \"/base\";\n    public static final String SUB = \"/sub\";\n}\n",
        );
        h.add_file(
            "src/common/Base.java",
            "package common;\nimport routing.Routes;\n@RequestMapping(Routes.BASE)\npublic class Base {\n    @GetMapping(Routes.SUB) public String item() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "src/api/Routes.java",
            "package api;\npublic class Routes {\n",
        );
        h.add_file(
            "src/api/Controller.java",
            "package api;\nimport common.Base;\n@RestController\npublic class Controller extends Base {}\n",
        );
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
        let ep = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "src/api/Controller.java")
            .expect("inherited endpoint should be exported");
        assert_eq!(ep.path, "/base/sub");
        let id = ep.operation["operationId"].as_str().unwrap().to_owned();

        let filtered = filter_export(export, &[id]).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &filtered).expect(
            "inherited route constant should not be vetoed by unrelated broken api/Routes.java",
        );

        h.select_paths(&["src/api/Controller.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 1);
        assert_eq!(selected.endpoints[0].path, "/base/sub");
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("selection scan on inherited controller should pass");
    }

    #[test]
    fn inherited_query_model_parameter_preserves_subclass_module_binding() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "module-a/src/main/java/dto/Filter.java",
            "package dto;\npublic class Filter { public String keyword; }\n",
        );
        h.add_file(
            "module-b/src/main/java/dto/Filter.java",
            "package dto;\npublic class Filter {\n",
        );
        h.add_file(
            "module-b/src/main/java/common/Base.java",
            "package common;\npublic class Base<T> {\n    @GetMapping(\"/find\") public String find(T filter) { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "module-a/src/main/java/api/AController.java",
            "package api;\nimport common.Base;\nimport dto.Filter;\n@RestController\n@RequestMapping(\"/a\")\npublic class AController extends Base<Filter> {}\n",
        );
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
        let ep = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "module-a/src/main/java/api/AController.java")
            .expect("AController endpoint should be exported");
        let id = ep.operation["operationId"].as_str().unwrap().to_owned();

        let filtered = filter_export(export, &[id]).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &filtered)
            .expect("AController inherited query model should not be blocked by module-b Filter");
        let params = filtered.endpoints[0].operation["parameters"]
            .as_array()
            .expect("parameters should be an array");
        assert!(
            params.iter().any(|p| p["name"] == "keyword"),
            "Filter.keyword query param should be expanded: {params:?}"
        );

        h.select_paths(&["module-a/src/main/java/api/AController.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 1);
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("selection scan on AController should pass");
    }

    #[test]
    fn broken_file_with_local_default_config_variable_does_not_block_tree_endpoints() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/config/LocalTreeConfig.java",
            "package config;\nimport cn.hutool.core.lang.tree.TreeNodeConfig;\npublic class LocalTreeConfig {\n    static final TreeNodeConfig DEFAULT_CONFIG = new TreeNodeConfig();\n",
        );
        h.add_file(
            "src/api/TreeController.java",
            "@RestController\n@RequestMapping(\"/api\")\npublic class TreeController {\n    @GetMapping(\"/tree\") public cn.hutool.core.lang.tree.Tree<Long> tree() { return null; }\n}\n",
        );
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
        assert_eq!(export.endpoints.len(), 1);
        let id = export.endpoints[0].operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let filtered = filter_export(export, &[id]).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&h.invocation(), &filtered)
            .expect("Tree endpoint should not be blocked by local DEFAULT_CONFIG variable");

        h.select_paths(&["src/api/TreeController.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert_eq!(selected.endpoints.len(), 1);
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("selection scan on TreeController should pass");
    }

    #[test]
    fn member_class_shadows_controller_type_parameter() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/api/ApiController.java",
            r#"package api;
import org.springframework.web.bind.annotation.*;

@RestController
@RequestMapping("/api")
public class ApiController<T> {
    public static class T {
        public String id;
    }

    @GetMapping("/own")
    public T own() {
        return new T();
    }
}
"#,
        );
        h.add_file(
            "src/api/Base.java",
            r#"package api;
import org.springframework.web.bind.annotation.*;

public class Base<T> {
    public static class T {
        public String code;
    }

    @GetMapping("/inherited")
    public T inherited() {
        return new T();
    }
}
"#,
        );
        h.add_file(
            "src/api/SubController.java",
            r#"package api;
import org.springframework.web.bind.annotation.*;

@RestController
@RequestMapping("/sub")
public class SubController extends Base<String> {
}
"#,
        );

        host::storage::set(
            "config:/project",
            &serde_json::to_string(&Config {
                project_id: "123".into(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();

        let all = scan(&h.invocation(), "project").unwrap();
        assert_eq!(all.endpoints.len(), 2);
        assert!(all.warnings.is_empty(), "{:?}", all.warnings);
        prepare_upload_confirmation(&h.invocation(), &all)
            .expect("member-class shadowing scan should pass");

        let spec = &all.document;
        let own_schema = &spec["paths"]["/api/own"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"];
        let own_ref = own_schema["$ref"]
            .as_str()
            .unwrap_or_else(|| panic!("own should have $ref: {spec}"));
        let own_name = own_ref.strip_prefix("#/components/schemas/").unwrap();
        assert!(
            spec["components"]["schemas"][own_name]["properties"]["id"].is_object(),
            "own member class T should expand id property: {spec}"
        );

        let inherited_schema = &spec["paths"]["/sub/inherited"]["get"]["responses"]["200"]["content"]
            ["application/json"]["schema"];
        let inherited_ref = inherited_schema["$ref"]
            .as_str()
            .unwrap_or_else(|| panic!("inherited should have $ref: {spec}"));
        let inherited_name = inherited_ref.strip_prefix("#/components/schemas/").unwrap();
        assert!(
            spec["components"]["schemas"][inherited_name]["properties"]["code"].is_object(),
            "inherited member class Base.T should expand code property: {spec}"
        );
    }

    #[test]
    fn external_class_veto_respects_workspace_module_dependencies() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "pom.xml",
            "<project><modelVersion>4.0.0</modelVersion><groupId>com.acme</groupId><artifactId>root</artifactId><version>1.0.0</version></project>\n",
        );
        h.add_file(
            "module-b/pom.xml",
            "<project><parent><groupId>com.acme</groupId><artifactId>root</artifactId><version>1.0.0</version></parent><artifactId>module-b</artifactId></project>\n",
        );
        h.add_file(
            "module-c/pom.xml",
            "<project><parent><groupId>com.acme</groupId><artifactId>root</artifactId><version>1.0.0</version></parent><artifactId>module-c</artifactId><dependencies><dependency><groupId>${project.groupId}</groupId><artifactId>module-b</artifactId><version>1.0.0</version></dependency></dependencies></project>\n",
        );
        h.add_file(
            "module-a/build.gradle.kts",
            r#"dependencies { testImplementation(project(":module-b")) }"#,
        );
        h.add_file(
            "module-d/build.gradle.kts",
            "dependencies {\n    implementation(project(\":module-b\"))\n}\n",
        );
        let inv = h.invocation();
        let proj = project(&inv).unwrap();
        let root = proj.root().unwrap();
        let module_deps =
            crate::external::collect_workspace_module_deps(&proj, &root, None).unwrap();
        assert!(
            module_deps
                .get("module-c")
                .is_some_and(|d| d.contains("module-b")),
            "Maven module-c should depend on module-b: {module_deps:?}"
        );
        assert!(
            module_deps
                .get("module-d")
                .is_some_and(|d| d.contains("module-b")),
            "Gradle module-d should depend on module-b: {module_deps:?}"
        );
        assert!(
            !module_deps.contains_key("module-a"),
            "independent module-a should have no deps: {module_deps:?}"
        );

        let mut ext_dto = source::parse(
            "external/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String id; }\n",
        )
        .pop()
        .unwrap();
        ext_dto.is_external = true;

        let broken_b = source::broken_source_summary(
            "module-b/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String broken;",
            "源码语法未完成：第 2 行 { 未闭合（module-b/src/main/java/dto/UserDto.java），请完成源码编辑后重新扫描".into(),
        );

        let ctrl_a_explicit = source::parse(
            "module-a/src/main/java/api/AExplicitController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/a-exp\")\npublic class AExplicitController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let ctrl_a_wild = source::parse(
            "module-a/src/main/java/api/AWildController.java",
            "package api;\nimport dto.*;\n@RestController\n@RequestMapping(\"/a-wild\")\npublic class AWildController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let ctrl_b = source::parse(
            "module-b/src/main/java/api/BController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/b\")\npublic class BController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let ctrl_c = source::parse(
            "module-c/src/main/java/api/CController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/c\")\npublic class CController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let ctrl_d = source::parse(
            "module-d/src/main/java/api/DController.java",
            "package api;\nimport dto.*;\n@RestController\n@RequestMapping(\"/d\")\npublic class DController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();

        let ctx = crate::project::ProjectContext {
            module_deps,
            ..Default::default()
        };
        let export = openapi::generate_with_diagnostics(
            &[
                ext_dto,
                ctrl_a_explicit,
                ctrl_a_wild,
                ctrl_b,
                ctrl_c,
                ctrl_d,
            ],
            &Scope::default(),
            "API",
            &ctx,
            &[broken_b],
            &[],
        );

        let ep_for = |file: &str| export.endpoints.iter().find(|ep| ep.file == file).unwrap();
        assert!(
            ep_for("module-a/src/main/java/api/AExplicitController.java")
                .warnings
                .is_empty(),
            "{:?}",
            ep_for("module-a/src/main/java/api/AExplicitController.java").warnings
        );
        assert!(
            ep_for("module-a/src/main/java/api/AWildController.java")
                .warnings
                .is_empty(),
            "{:?}",
            ep_for("module-a/src/main/java/api/AWildController.java").warnings
        );
        for dep_ctrl in [
            "module-b/src/main/java/api/BController.java",
            "module-c/src/main/java/api/CController.java",
            "module-d/src/main/java/api/DController.java",
        ] {
            assert!(
                ep_for(dep_ctrl)
                    .warnings
                    .iter()
                    .any(|w| w.contains("module-b/src/main/java/dto/UserDto.java")),
                "{dep_ctrl} should be vetoed by module-b broken UserDto: {:?}",
                ep_for(dep_ctrl).warnings
            );
        }
    }

    #[test]
    fn broken_kotlin_function_local_class_does_not_shadow_wildcard_import() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "src/api/Helpers.kt",
            "package api\nfun helper() {\n    class UserDto(val id: String)\n}\nfun broken(\n",
        );
        h.add_file(
            "src/api/OuterHelper.kt",
            "package api\nclass OuterHelper {\n    fun ok() {\n        class UserDto(val id: String)\n    }\n    fun broken(\n",
        );
        h.add_file(
            "src/model/UserDto.java",
            "package model;\npublic class UserDto { public String name; }\n",
        );
        h.add_file(
            "src/api/ApiController.java",
            "package api;\nimport model.*;\n@RestController\n@RequestMapping(\"/api\")\npublic class ApiController {\n    @GetMapping(\"/user\") public UserDto user() { return null; }\n}\n",
        );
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
        let op_id = export
            .endpoints
            .iter()
            .find(|ep| ep.file == "src/api/ApiController.java")
            .unwrap()
            .operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let filtered = filter_export(export, &[op_id]).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        assert!(
            filtered.document["components"]["schemas"]["UserDto"]["properties"]["name"].is_object(),
            "wildcard imported model.UserDto should expand name: {}",
            filtered.document
        );
        prepare_upload_confirmation(&h.invocation(), &filtered)
            .expect("ApiController filter_export should pass");

        h.select_paths(&["src/api/ApiController.java"]);
        let selected = scan(&h.invocation(), "selection").unwrap();
        assert!(selected.warnings.is_empty(), "{:?}", selected.warnings);
        prepare_upload_confirmation(&h.invocation(), &selected)
            .expect("ApiController selection scan should pass");
    }

    #[test]
    fn ancestor_module_upload_prefix_warning_is_excluded_from_subclass_endpoint() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "common/.apifox-helper.properties",
            "class.prefix.path=groovy:it\n",
        );
        h.add_file(
            "common/src/main/java/base/BaseController.java",
            "package base;\nimport org.springframework.web.bind.annotation.*;\npublic class BaseController {\n    @GetMapping(\"/inherited\") public String inherited() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "service/.apifox-helper.properties",
            "class.prefix.path=/svc\n",
        );
        h.add_file(
            "service/src/main/java/web/ServiceController.java",
            "package web;\nimport base.BaseController;\nimport org.springframework.web.bind.annotation.*;\n@RestController\n@RequestMapping(\"/items\")\npublic class ServiceController extends BaseController {\n    @GetMapping(\"/own\") public String own() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "common-rules/.apifox-helper.properties",
            "method.ignore=badExpr\n",
        );
        h.add_file(
            "common-rules/src/main/java/base2/Base2Controller.java",
            "package base2;\nimport org.springframework.web.bind.annotation.*;\npublic class Base2Controller {\n    @GetMapping(\"/inherited2\") public String inherited2() { return \"ok\"; }\n}\n",
        );
        h.add_file(
            "service2/src/main/java/web2/Service2Controller.java",
            "package web2;\nimport base2.Base2Controller;\nimport org.springframework.web.bind.annotation.*;\n@RestController\n@RequestMapping(\"/items2\")\npublic class Service2Controller extends Base2Controller {\n    @GetMapping(\"/own2\") public String own2() { return \"ok\"; }\n}\n",
        );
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
        let svc_ids: Vec<String> = export
            .endpoints
            .iter()
            .filter(|ep| ep.file == "service/src/main/java/web/ServiceController.java")
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(svc_ids.len(), 2);
        let svc_filtered = filter_export(export.clone(), &svc_ids).unwrap();
        assert!(
            svc_filtered.warnings.is_empty(),
            "ServiceController should not inherit common class.prefix.path warning: {:?}",
            svc_filtered.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &svc_filtered)
            .expect("ServiceController filter_export should pass");

        h.select_paths(&["service/src/main/java/web/ServiceController.java"]);
        let svc_selected = scan(&h.invocation(), "selection").unwrap();
        assert!(
            svc_selected.warnings.is_empty(),
            "{:?}",
            svc_selected.warnings
        );
        prepare_upload_confirmation(&h.invocation(), &svc_selected)
            .expect("ServiceController selection scan should pass");

        let svc2_ids: Vec<String> = export
            .endpoints
            .iter()
            .filter(|ep| ep.file == "service2/src/main/java/web2/Service2Controller.java")
            .map(|ep| ep.operation["operationId"].as_str().unwrap().to_owned())
            .collect();
        let svc2_filtered = filter_export(export, &svc2_ids).unwrap();
        assert!(
            svc2_filtered
                .warnings
                .iter()
                .any(|w| w.contains("common-rules/.apifox-helper.properties")),
            "Service2Controller should retain common-rules method.ignore warning: {:?}",
            svc2_filtered.warnings
        );
        assert!(prepare_upload_confirmation(&h.invocation(), &svc2_filtered).is_err());
    }

    #[test]
    fn gradle_settings_project_dir_and_config_blocks_do_not_corrupt_module_deps() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "settings.gradle.kts",
            r#"
include(":models", ":app", ":tools")
project(":models").projectDir = file("modules/models")
project(":app").projectDir = File(rootDir, "modules/app")
rootProject.name = "demo"
"#,
        );
        h.add_file(
            "build.gradle.kts",
            r#"
buildscript {
    dependencies {
        classpath(project(":tools"))
    }
}
project(":tools") {
    tasks.register("lint") {}
}
"#,
        );
        h.add_file(
            "modules/app/build.gradle.kts",
            r#"
dependencies {
    implementation(project(":models"))
}
"#,
        );
        let inv = h.invocation();
        let proj = project(&inv).unwrap();
        let root = proj.root().unwrap();
        let module_deps =
            crate::external::collect_workspace_module_deps(&proj, &root, None).unwrap();
        assert_eq!(
            module_deps.get("modules/app").cloned().unwrap_or_default(),
            BTreeSet::from(["modules/models".to_string()]),
            "modules/app should depend only on modules/models: {module_deps:?}"
        );
        assert!(
            !module_deps.contains_key(""),
            "root should not depend on tools from config-only project() block: {module_deps:?}"
        );

        let mut ext_dto = source::parse(
            "external/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String id; }\n",
        )
        .pop()
        .unwrap();
        ext_dto.is_external = true;

        let broken_models = source::broken_source_summary(
            "modules/models/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String broken;",
            "源码语法未完成：第 2 行 { 未闭合（modules/models/src/main/java/dto/UserDto.java），请完成源码编辑后重新扫描".into(),
        );
        let broken_tools = source::broken_source_summary(
            "tools/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String broken;",
            "源码语法未完成：第 2 行 { 未闭合（tools/src/main/java/dto/UserDto.java），请完成源码编辑后重新扫描".into(),
        );

        let root_ctrl = source::parse(
            "src/main/java/api/RootController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/root\")\npublic class RootController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let app_ctrl = source::parse(
            "modules/app/src/main/java/api/AppController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/app\")\npublic class AppController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();

        let ctx = crate::project::ProjectContext {
            module_deps,
            ..Default::default()
        };
        let export = openapi::generate_with_diagnostics(
            &[ext_dto, root_ctrl, app_ctrl],
            &Scope::default(),
            "API",
            &ctx,
            &[broken_models, broken_tools],
            &[],
        );

        let ep_for = |file: &str| export.endpoints.iter().find(|ep| ep.file == file).unwrap();
        assert!(
            ep_for("src/main/java/api/RootController.java")
                .warnings
                .is_empty(),
            "RootController should not be vetoed by tools/UserDto: {:?}",
            ep_for("src/main/java/api/RootController.java").warnings
        );
        assert!(
            ep_for("modules/app/src/main/java/api/AppController.java")
                .warnings
                .iter()
                .any(|w| w.contains("modules/models/src/main/java/dto/UserDto.java")),
            "AppController should be vetoed by modules/models/UserDto: {:?}",
            ep_for("modules/app/src/main/java/api/AppController.java").warnings
        );
    }

    #[test]
    fn external_envelope_preserves_workspace_provenance_and_cache_isolation() {
        let mut ext_env = source::parse(
            "external/ext/Envelope.java",
            "package ext;\nimport dto.UserDto;\npublic class Envelope { public UserDto data; }\n",
        )
        .pop()
        .unwrap();
        ext_env.is_external = true;

        let mut ext_dto = source::parse(
            "external/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String stale; }\n",
        )
        .pop()
        .unwrap();
        ext_dto.is_external = true;

        let broken_models = source::broken_source_summary(
            "models/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String broken;",
            "源码语法未完成：第 2 行 { 未闭合（models/src/main/java/dto/UserDto.java），请完成源码编辑后重新扫描".into(),
        );

        let app_ctrl = source::parse(
            "app/src/main/java/api/AppController.java",
            "package api;\nimport ext.Envelope;\n@RestController\n@RequestMapping(\"/app\")\npublic class AppController {\n    @GetMapping(\"/env\") public Envelope env() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let other_ctrl = source::parse(
            "other/src/main/java/api/OtherController.java",
            "package api;\nimport ext.Envelope;\n@RestController\n@RequestMapping(\"/other\")\npublic class OtherController {\n    @GetMapping(\"/env\") public Envelope env() { return null; }\n}\n",
        )
        .pop()
        .unwrap();

        let mut module_deps = std::collections::BTreeMap::new();
        module_deps.insert("app".to_string(), BTreeSet::from(["models".to_string()]));
        let ctx = crate::project::ProjectContext {
            module_deps,
            ..Default::default()
        };

        for classes in [
            vec![
                ext_env.clone(),
                ext_dto.clone(),
                other_ctrl.clone(),
                app_ctrl.clone(),
            ],
            vec![ext_env, ext_dto, app_ctrl, other_ctrl],
        ] {
            let export = openapi::generate_with_diagnostics(
                &classes,
                &Scope::default(),
                "API",
                &ctx,
                std::slice::from_ref(&broken_models),
                &[],
            );
            let ep_for = |file: &str| export.endpoints.iter().find(|ep| ep.file == file).unwrap();
            let app_ep = ep_for("app/src/main/java/api/AppController.java");
            let other_ep = ep_for("other/src/main/java/api/OtherController.java");
            assert!(
                app_ep
                    .warnings
                    .iter()
                    .any(|w| w.contains("models/src/main/java/dto/UserDto.java")),
                "app endpoint should retain broken models/UserDto warning through external Envelope: {:?}",
                app_ep.warnings
            );
            assert!(
                other_ep.warnings.is_empty(),
                "other endpoint should not be vetoed by unrelated models/UserDto: {:?}",
                other_ep.warnings
            );
        }
    }

    #[test]
    fn gradle_centralized_subprojects_if_block_adds_workspace_edge() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "settings.gradle.kts",
            "include(\":app\", \":models\", \":other\")\n",
        );
        h.add_file(
            "build.gradle.kts",
            r#"
subprojects {
    if (name == "app") {
        dependencies {
            implementation(project(":models"))
        }
    }
}
"#,
        );
        let inv = h.invocation();
        let proj = project(&inv).unwrap();
        let root = proj.root().unwrap();
        let module_deps =
            crate::external::collect_workspace_module_deps(&proj, &root, None).unwrap();
        assert_eq!(
            module_deps.get("app").cloned().unwrap_or_default(),
            BTreeSet::from(["models".to_string()]),
            "centralized subprojects/if block should add app -> models: {module_deps:?}"
        );
        assert!(
            !module_deps.contains_key("other") && !module_deps.contains_key(""),
            "unrelated modules should not get models edge: {module_deps:?}"
        );
    }

    #[test]
    fn maven_workspace_edge_requires_matching_effective_version() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "pom.xml",
            r#"<project>
    <modelVersion>4.0.0</modelVersion>
    <groupId>demo</groupId>
    <artifactId>root</artifactId>
    <version>1.0</version>
    <dependencyManagement>
        <dependencies>
            <dependency>
                <groupId>demo</groupId>
                <artifactId>managed-models</artifactId>
                <version>1.0</version>
            </dependency>
        </dependencies>
    </dependencyManagement>
</project>
"#,
        );
        h.add_file(
            "models/pom.xml",
            "<project><groupId>demo</groupId><artifactId>models</artifactId><version>2.0</version></project>\n",
        );
        h.add_file(
            "managed-models/pom.xml",
            "<project><groupId>demo</groupId><artifactId>managed-models</artifactId><version>2.0</version></project>\n",
        );
        h.add_file(
            "app-old/pom.xml",
            r#"<project>
    <parent><groupId>demo</groupId><artifactId>root</artifactId><version>1.0</version></parent>
    <artifactId>app-old</artifactId>
    <dependencies>
        <dependency><groupId>demo</groupId><artifactId>models</artifactId><version>1.0</version></dependency>
        <dependency><groupId>demo</groupId><artifactId>managed-models</artifactId></dependency>
    </dependencies>
</project>
"#,
        );
        h.add_file(
            "app-new/pom.xml",
            r#"<project>
    <parent><groupId>demo</groupId><artifactId>root</artifactId><version>1.0</version></parent>
    <artifactId>app-new</artifactId>
    <dependencies>
        <dependency><groupId>demo</groupId><artifactId>models</artifactId><version>2.0</version></dependency>
    </dependencies>
</project>
"#,
        );

        let inv = h.invocation();
        let proj = project(&inv).unwrap();
        let root = proj.root().unwrap();
        let module_deps =
            crate::external::collect_workspace_module_deps(&proj, &root, None).unwrap();
        assert!(
            !module_deps.contains_key("app-old"),
            "app-old (version 1.0) should not depend on workspace 2.0 modules: {module_deps:?}"
        );
        assert_eq!(
            module_deps.get("app-new").cloned().unwrap_or_default(),
            BTreeSet::from(["models".to_string()]),
            "app-new (version 2.0) should depend on workspace models 2.0: {module_deps:?}"
        );
    }

    #[test]
    fn gradle_relative_project_eof_plugins_and_else_branch_semantics() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "settings.gradle.kts",
            r#"
include(":app", ":app:models", ":models", ":tools")
project(":app:models").projectDir = file("custom/app-models")
"#,
        );
        h.add_file(
            "build.gradle.kts",
            r#"
project(":app") {
    if (name == "app") {
        dependencies {
            implementation(project(":models"))
        }
    } else {
        dependencies {
            implementation(project(":tools"))
        }
    }
}
"#,
        );
        h.add_file(
            "app/build.gradle.kts",
            r#"
dependencies {
    implementation(project("models"))
}
"#,
        );
        h.add_file("tools/build.gradle.kts", "plugins { id(\"java\") }");

        let inv = h.invocation();
        let proj = project(&inv).unwrap();
        let root = proj.root().unwrap();
        let module_deps =
            crate::external::collect_workspace_module_deps(&proj, &root, None).unwrap();
        assert_eq!(
            module_deps.get("app").cloned().unwrap_or_default(),
            BTreeSet::from(["custom/app-models".to_string(), "models".to_string()]),
            "app should resolve relative project('models') to custom/app-models and exclude else-branch tools: {module_deps:?}"
        );
    }

    #[test]
    fn broken_dependency_module_dto_blocks_unrelated_workspace_fallback() {
        let broken_models = source::broken_source_summary(
            "models/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String broken;",
            "源码语法未完成：第 2 行 { 未闭合（models/src/main/java/dto/UserDto.java），请完成源码编辑后重新扫描".into(),
        );
        let tools_dto = source::parse(
            "tools/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String fromTools; }\n",
        )
        .pop()
        .unwrap();
        let app_ctrl = source::parse(
            "app/src/main/java/api/AppController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/app\")\npublic class AppController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let app_wild = source::parse(
            "app/src/main/java/api/AppWildController.java",
            "package api;\nimport dto.*;\n@RestController\n@RequestMapping(\"/app-wild\")\npublic class AppWildController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();
        let tools_ctrl = source::parse(
            "tools/src/main/java/api/ToolsController.java",
            "package api;\nimport dto.UserDto;\n@RestController\n@RequestMapping(\"/tools\")\npublic class ToolsController {\n    @GetMapping(\"/u\") public UserDto u() { return null; }\n}\n",
        )
        .pop()
        .unwrap();

        let mut module_deps = std::collections::BTreeMap::new();
        module_deps.insert("app".to_string(), BTreeSet::from(["models".to_string()]));
        let ctx = crate::project::ProjectContext {
            module_deps,
            ..Default::default()
        };
        let export = openapi::generate_with_diagnostics(
            &[tools_dto, app_ctrl, app_wild, tools_ctrl],
            &Scope::default(),
            "API",
            &ctx,
            &[broken_models],
            &[],
        );

        let ep_for = |file: &str| export.endpoints.iter().find(|ep| ep.file == file).unwrap();
        for app_file in [
            "app/src/main/java/api/AppController.java",
            "app/src/main/java/api/AppWildController.java",
        ] {
            assert!(
                ep_for(app_file)
                    .warnings
                    .iter()
                    .any(|w| w.contains("models/src/main/java/dto/UserDto.java")),
                "{app_file} should retain broken models/UserDto warning instead of falling back to tools: {:?}",
                ep_for(app_file).warnings
            );
        }
        assert!(
            ep_for("tools/src/main/java/api/ToolsController.java")
                .warnings
                .is_empty(),
            "ToolsController should resolve its own UserDto cleanly: {:?}",
            ep_for("tools/src/main/java/api/ToolsController.java").warnings
        );
    }

    #[test]
    fn gradle_nested_if_inside_dependencies_block_narrows_targets() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file(
            "settings.gradle.kts",
            "include(\":app\", \":models\", \":tools\", \":common\")\n",
        );
        h.add_file(
            "build.gradle.kts",
            r#"
subprojects {
    dependencies {
        if (project.name == "tools") {
            implementation(project(":models"))
        } else if (project.name == "app") {
            implementation(project(":common"))
        }
    }
}
"#,
        );
        let inv = h.invocation();
        let proj = project(&inv).unwrap();
        let root = proj.root().unwrap();
        let module_deps =
            crate::external::collect_workspace_module_deps(&proj, &root, None).unwrap();
        assert_eq!(
            module_deps.get("tools").cloned().unwrap_or_default(),
            BTreeSet::from(["models".to_string()]),
            "tools should depend on models: {module_deps:?}"
        );
        assert_eq!(
            module_deps.get("app").cloned().unwrap_or_default(),
            BTreeSet::from(["common".to_string()]),
            "app should depend only on common: {module_deps:?}"
        );
        assert!(
            !module_deps.contains_key("models") && !module_deps.contains_key("common"),
            "models and common should have no edges: {module_deps:?}"
        );
    }

    #[test]
    fn gradle_implicit_parents_respect_project_dirs() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&["project.read"]);
        h.set_project_root(Some("/workspace"));
        h.add_file(
            "/workspace/settings.gradle",
            "include ':api:leaf', ':models'\nproject(':api').projectDir = file('modules/api')",
        );
        h.add_file("build.gradle", "subprojects { if (name == 'api') { dependencies { implementation project(':models') } } }");
        let proj = project(&h.invocation()).unwrap();
        let deps =
            crate::external::collect_workspace_module_deps(&proj, &proj.root().unwrap(), None)
                .unwrap();
        assert_eq!(
            deps,
            std::collections::BTreeMap::from([(
                "modules/api".into(),
                BTreeSet::from(["models".into()])
            )])
        );
    }

    #[test]
    fn gradle_constraints_do_not_create_dependencies() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&["project.read"]);
        h.add_file(
            "settings.gradle.kts",
            "include(\":app\", \":models\", \":real\")",
        );
        h.add_file(
            "app/build.gradle.kts",
            r#"dependencies {
            constraints { implementation(project(":models")) { because("}") } }
            constraints.add("implementation", project(":models"))
            implementation(project(":real"))
        }"#,
        );
        let proj = project(&h.invocation()).unwrap();
        let deps =
            crate::external::collect_workspace_module_deps(&proj, &proj.root().unwrap(), None)
                .unwrap();
        assert_eq!(deps["app"], BTreeSet::from(["real".into()]));
    }

    #[test]
    fn root_generic_binding_survives_worker_context() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.add_file("src/main/java/api/C.java", "package api;\n@RestController public class C { @GetMapping(\"/box\") public common.Box<dto.UserDto> box() { return null; } }");
        h.add_file(
            "worker/src/main/java/common/Box.java",
            "package common;\npublic class Box<T> { public T item; }",
        );
        h.add_file(
            "src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String rootOnly; }",
        );
        h.add_file(
            "worker/src/main/java/dto/UserDto.java",
            "package dto;\npublic class UserDto { public String workerOnly; }",
        );
        let export = scan(&h.invocation(), "project").unwrap();
        let schema = &export.endpoints[0].operation["responses"]["200"]["content"]["application/json"]
            ["schema"];
        let example = schema_example(&export.document, schema);
        assert!(example["item"].get("rootOnly").is_some(), "{example}");
    }

    #[test]
    fn clean_external_cache_is_scoped_to_request_module() {
        let mut classes = source::parse(
            "external/common/Envelope.java",
            "package common;\npublic class Envelope { public dto.UserDto data; }",
        );
        classes[0].is_external = true;
        for module in ["a", "b"] {
            classes.extend(source::parse(
                &format!("{module}/src/main/java/dto/UserDto.java"),
                &format!("package dto;\npublic class UserDto {{ public String {module}Only; }}"),
            ));
        }
        for module in ["b", "c"] {
            classes.extend(source::parse(&format!("{module}/src/main/java/api/C.java"), &format!("package api;\n@RestController public class C {{ @GetMapping(\"/{module}\") public common.Envelope get() {{ return null; }} }}")));
        }
        for _ in 0..2 {
            let export = openapi::generate_with_diagnostics(
                &classes,
                &Scope::default(),
                "API",
                &Default::default(),
                &[],
                &[],
            );
            assert_eq!(export.endpoints.len(), 2);
            for ep in &export.endpoints {
                let filtered = filter_export(
                    export.clone(),
                    &[ep.operation["operationId"].as_str().unwrap().to_owned()],
                )
                .unwrap();
                let schema =
                    &ep.operation["responses"]["200"]["content"]["application/json"]["schema"];
                let example = schema_example(&filtered.document, schema);
                let field = if ep.module_path == "b" {
                    "bOnly"
                } else {
                    "aOnly"
                };
                assert!(example["data"].get(field).is_some(), "{field}: {example}");
            }
            let n = classes.len();
            classes.swap(n - 2, n - 1);
        }
    }

    #[test]
    fn clean_scan_prefers_declared_dependency_among_duplicate_models() {
        let h = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        h.set_project_root(Some("/workspace"));
        h.add_file(
            "/workspace/.apifox-helper.properties",
            "class.prefix.path=/v1",
        );
        h.add_file("settings.gradle", "include ':app', ':a', ':z'");
        h.add_file(
            "/workspace/app/build.gradle",
            "dependencies { implementation project(':z') }",
        );
        h.add_file("app/src/main/java/api/C.java", "package api;\n@RestController public class C { @GetMapping(\"/user\") public dto.UserDto get() { return null; } }");
        for module in ["a", "z"] {
            h.add_file(
                &format!("{module}/src/main/java/dto/UserDto.java"),
                &format!("package dto;\npublic class UserDto {{ public String {module}Only; }}"),
            );
        }
        let export = scan(&h.invocation(), "project").unwrap();
        let schema = &export.endpoints[0].operation["responses"]["200"]["content"]["application/json"]
            ["schema"];
        let example = schema_example(&export.document, schema);
        assert!(example.get("zOnly").is_some(), "{example}");
        assert_eq!(export.rule_prefixes[""], "/v1");
    }

    #[test]
    fn production_dependencies_ignore_test_scopes_and_resolve_aliases() {
        for (file, script) in [
            (
                "build.gradle.kts",
                r#"val models = project(":a")
                dependencies {
                    val source: Project = project(":z")
                    val models = source
                    implementation(models)
                }
                dependencies { testImplementation(models) }"#,
            ),
            (
                "build.gradle.kts",
                r#"val models = project(":z")
                dependencies {
                    testImplementation(project(":a"))
                    implementation(models)
                    add("androidTestImplementation", projects.a)
                    runtimeOnly(project(":a"))
                }"#,
            ),
            (
                "build.gradle",
                r#"def models = project(path: ':z')
                dependencies {
                    integrationTestImplementation project(':a')
                    add 'api', models
                    testFixturesApi projects.a
                    annotationProcessor project(':a')
                }"#,
            ),
            (
                "build.gradle.kts",
                r#"dependencies {
                val models = projects.z
                val unused = project(":a")
                add("compileOnly", models)
                testCompileOnly(project(":a"))
            }"#,
            ),
        ] {
            let h = openidea_plugin::mock::MockHost::install();
            h.add_file("settings.gradle", "include ':app', ':a', ':z'");
            h.add_file(&format!("app/{file}"), script);
            h.add_file("app/src/main/java/api/C.java","package api;\n@RestController public class C { @GetMapping(\"/user\") public dto.UserDto get() { return null; } }");
            for (m, field) in [("a", "testOnly"), ("z", "production")] {
                h.add_file(
                    &format!("{m}/src/main/java/dto/UserDto.java"),
                    &format!("package dto;\npublic class UserDto {{ public String {field}; }}"),
                );
            }
            let inv = h.invocation();
            let proj = project(&inv).unwrap();
            let deps =
                crate::external::collect_workspace_module_deps(&proj, &proj.root().unwrap(), None)
                    .unwrap();
            assert_eq!(
                deps.get("app"),
                Some(&BTreeSet::from(["z".into()])),
                "{script}"
            );
            let ex = scan(&inv, "project").unwrap();
            let ep = &ex.endpoints[0];
            let schema = &ep.operation["responses"]["200"]["content"]["application/json"]["schema"];
            assert_eq!(
                schema_example(&ex.document, schema),
                json!({"production":""})
            );
            assert!(ex.warnings.is_empty(), "{:?}", ex.warnings);
        }
    }

    #[test]
    fn production_dependencies_exclude_maven_test_and_plugin_classpaths() {
        let h = openidea_plugin::mock::MockHost::install();
        for m in [
            "testlib",
            "pluginlib",
            "providedlib",
            "managedlib",
            "runtime",
            "tests",
        ] {
            h.add_file(&format!("{m}/pom.xml"), &format!("<project><groupId>demo</groupId><artifactId>{m}</artifactId><version>1</version></project>"));
        }
        h.add_file("app/pom.xml", r#"<project><groupId>demo</groupId><artifactId>app</artifactId><version>1</version>
          <properties><nonprod>test</nonprod></properties>
          <dependencyManagement><dependencies>
            <dependency><groupId>demo</groupId><artifactId>managedlib</artifactId><version>1</version><scope>${nonprod}</scope></dependency>
          </dependencies></dependencyManagement>
          <dependencies>
            <dependency><groupId>demo</groupId><artifactId>managedlib</artifactId></dependency>
            <dependency><groupId>demo</groupId><artifactId>runtime</artifactId><version>1</version><scope>runtime</scope></dependency>
            <dependency><groupId>demo</groupId><artifactId>tests</artifactId><version>1</version><type>test-jar</type></dependency>
            <dependency><groupId>demo</groupId><artifactId>testlib</artifactId><version>1</version><scope>test</scope></dependency>
            <dependency><groupId>demo</groupId><artifactId>providedlib</artifactId><version>1</version><scope>provided</scope></dependency>
          </dependencies>
          <build><plugins><plugin><dependencies>
            <dependency><groupId>demo</groupId><artifactId>pluginlib</artifactId><version>1</version></dependency>
          </dependencies></plugin></plugins></build>
        </project>"#);
        let proj = project(&h.invocation()).unwrap();
        let deps =
            crate::external::collect_workspace_module_deps(&proj, &proj.root().unwrap(), None)
                .unwrap();
        assert_eq!(deps["app"], BTreeSet::from(["providedlib".into()]));
    }

    #[test]
    fn diagnostic_paths_preserve_nested_delimiters_and_selected_dependencies() {
        let h = openidea_plugin::mock::MockHost::install();
        let inv = h.invocation();
        host::storage::set(
            "config:/project",
            &serde_json::to_string(&Config {
                project_id: "123".into(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        let ctrl = "package api;\n@RestController public class C {\n@GetMapping(\"/ok\") public String ok() { return null; }\n}";
        let path = "app/src/main/java/api/C.java";
        h.add_file(path, ctrl);
        let dir = "tools（旧（1））：v2(backup)";
        let broken = format!("{dir}/src/main/java/dto/Bad.java");
        h.add_file(&broken, "package dto; public class Bad {");
        h.add_file(
            &format!("{dir}/.apifox-helper.properties"),
            "class.prefix.path=groovy:bad",
        );
        h.add_file(&format!("{dir}/src/main/java/api/Other.java"),"package api;\n@RestController class Other { @GetMapping(UNKNOWN) public String bad() { return null; } }");
        let ex = scan(&inv, "project").unwrap();
        assert!(ex.warnings.iter().any(|w| w.contains(&broken)));
        let id = ex.endpoints[0].operation["operationId"]
            .as_str()
            .unwrap()
            .to_owned();
        let filtered = filter_export(ex, &[id]).unwrap();
        assert!(filtered.warnings.is_empty(), "{:?}", filtered.warnings);
        prepare_upload_confirmation(&inv, &filtered).unwrap();
        h.select_paths(&[path]);
        assert!(scan(&inv, "selection").unwrap().warnings.is_empty());
        h.open_editor(path, "java", ctrl, &[(2, 3, 2, 3)]);
        assert!(scan(&h.invocation(), "method").unwrap().warnings.is_empty());
        h.add_file("app/src/main/java/api/D.java","package api;\n@RestController class D { @GetMapping(\"/bad\") public dto.Bad bad() { return null; } }");
        let ex = scan(&h.invocation(), "project").unwrap();
        let ep = ex.endpoints.iter().find(|ep| ep.path == "/bad").unwrap();
        let filtered = filter_export(
            ex.clone(),
            &[ep.operation["operationId"].as_str().unwrap().into()],
        )
        .unwrap();
        assert!(filtered.warnings.iter().any(|w| w.contains(&broken)));
        assert!(prepare_upload_confirmation(&h.invocation(), &filtered).is_err());
    }
}

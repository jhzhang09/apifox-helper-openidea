//! Apifox 项目查询与 OpenAPI 同步；令牌由宿主密钥库替换，不进入插件存储。
use openidea_plugin::{Error, HttpRequest, host};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn deserialize_module_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(|id| Some(id.to_string()))
            .ok_or_else(|| serde::de::Error::custom("Apifox 模块 ID 必须是非负整数")),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.bytes().all(|b| b.is_ascii_digit()) && trimmed.parse::<u64>().is_ok()
            {
                Ok(Some(trimmed.to_owned()))
            } else {
                Err(serde::de::Error::custom("Apifox 模块 ID 必须是非负整数"))
            }
        }
        _ => Err(serde::de::Error::custom("Apifox 模块 ID 必须是数字或留空")),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ModuleTarget {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_module_id"
    )]
    pub apifox_module: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
}

impl ModuleTarget {
    pub fn module_id(&self) -> Result<Option<u64>, Error> {
        match self.apifox_module.as_deref() {
            None | Some("") => Ok(None),
            Some(raw) => {
                let trimmed = raw.trim();
                if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("Apifox 模块 ID 必须是非负整数".into());
                }
                trimmed
                    .parse::<u64>()
                    .map(Some)
                    .map_err(|_| Error::Invalid("Apifox 模块 ID 超出范围或格式无效".into()))
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DebugEnv {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub global_headers: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub headers_origin: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub private_api_url: String,
    pub project_id: String,
    pub project_name: String,
    pub team_name: String,
    pub endpoint_folder: Option<u64>,
    pub schema_folder: Option<u64>,
    pub branch: Option<u64>,
    pub module: Option<u64>,
    pub overwrite: String,
    pub title: String,
    pub base_url: String,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub module_urls: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub module_settings: std::collections::BTreeMap<String, ModuleTarget>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub global_headers: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub global_headers_origin: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub debug_envs: Vec<DebugEnv>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub active_debug_env: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            private_api_url: String::new(),
            project_id: String::new(),
            project_name: String::new(),
            team_name: String::new(),
            endpoint_folder: None,
            schema_folder: None,
            branch: None,
            module: None,
            overwrite: "AUTO_MERGE".into(),
            title: "API 文档".into(),
            base_url: "http://localhost:8080".into(),
            module_urls: Default::default(),
            module_settings: Default::default(),
            global_headers: String::new(),
            global_headers_origin: String::new(),
            debug_envs: Vec::new(),
            active_debug_env: String::new(),
        }
    }
}

impl Config {
    pub fn server(&self) -> Result<String, Error> {
        let raw = self.private_api_url.trim();
        if raw.is_empty() {
            return Ok("https://api.apifox.com".into());
        }
        let address =
            url::Url::parse(raw).map_err(|_| Error::Invalid("私有化 API 地址无效".into()))?;
        if !raw.starts_with("https://")
            || raw.contains('\\')
            || raw.chars().any(char::is_control)
            || address.host().is_none()
            || !address.username().is_empty()
            || address.password().is_some()
            || address.query().is_some()
            || address.fragment().is_some()
        {
            return Err("请输入 HTTPS API 根地址，不含账号、密码、查询参数或片段".into());
        }
        if address
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("api.apifox.com"))
        {
            return Err(
                "公网 Apifox（api.apifox.com）请留空私有化 API 地址，以使用 apifox_token".into(),
            );
        }
        Ok(address.as_str().trim_end_matches('/').into())
    }
    pub fn token_name(&self) -> Result<String, Error> {
        if self.private_api_url.trim().is_empty() {
            Ok("apifox_token".into())
        } else {
            let server = self.server()?;
            Ok(private_token_secret_name(&server))
        }
    }
    fn authorization(&self) -> Result<String, Error> {
        Ok(format!("Bearer {{{{secret:{}}}}}", self.token_name()?))
    }
    /// 切换远端项目或服务器时清理远端模块映射，保留本地路径前缀。
    pub fn clear_remote_module_targets(&mut self) {
        for target in self.module_settings.values_mut() {
            target.apifox_module = None;
        }
        self.module_settings
            .retain(|_, target| !target.prefix.is_empty());
    }
    /// 切换远端项目时清理其关联标识，同一项目保留已有配置。
    pub fn set_project_id(&mut self, id: &str) {
        let id = id.trim();
        if self.project_id != id {
            self.project_name.clear();
            self.team_name.clear();
            self.endpoint_folder = None;
            self.schema_folder = None;
            self.branch = None;
            self.module = None;
            self.clear_remote_module_targets();
        }
        self.project_id = id.into();
    }
}

/// 归一化上传路径前缀：补前导斜杠、去尾部斜杠；拒绝空白、查询/片段、连续斜杠与模板占位符。
pub fn normalize_prefix(raw: &str) -> Result<String, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.contains(|c: char| c.is_whitespace() || c.is_control())
        || trimmed.contains(['?', '#', '\\', '"', '<', '>'])
        || trimmed.contains("{{")
        || trimmed.contains("${")
        || trimmed.contains("#{")
    {
        return Err("路径前缀不能包含空白、查询参数、片段或模板占位符".into());
    }
    let body = trimmed.trim_matches('/');
    if body.is_empty() {
        return Ok(String::new());
    }
    if body.contains("//") {
        return Err("路径前缀不能包含连续斜杠".into());
    }
    Ok(format!("/{body}"))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteProject {
    pub id: String,
    pub name: String,
    pub team_id: String,
    pub team_name: String,
}
#[derive(Debug, Serialize)]
pub struct ProjectList {
    pub projects: Vec<RemoteProject>,
    pub notices: Vec<String>,
}

/// 协议来源：本地官方 ApifoxHelper 2.1.2-262 的资源配置和字节码，不是公开 API 文档。
pub fn project_list_request(config: &Config, teams: bool) -> Result<HttpRequest, Error> {
    let base = config.server()?;
    Ok(HttpRequest {
        timeout_ms: Some(30_000),
        ..HttpRequest::get(&format!(
            "{base}{}",
            if teams {
                "/api/v1/user-teams?locale=zh-CN"
            } else {
                "/api/v1/user-projects"
            }
        ))
        .header("X-Apifox-Version", "2024-03-28")
        .header("Authorization", &config.authorization()?)
        .header("Accept", "application/json")
    })
}
fn list_data_for(
    status: u16,
    body: &str,
    resource: &str,
    manual_hint: &str,
) -> Result<Vec<Value>, Error> {
    match status {
        200..=299 => (),
        401 => return Err("Apifox 令牌无效或已过期，请更新插件密钥后重试".into()),
        403 => return Err(format!("Apifox 拒绝访问{resource}列表，请检查账号和令牌权限").into()),
        404 => {
            return Err(format!(
                "Apifox 未找到对应的{resource}列表，请检查项目 ID 或{manual_hint}"
            )
            .into());
        }
        429 => return Err(format!("Apifox {resource}查询过于频繁，请稍后重试").into()),
        _ => {
            return Err(format!(
                "Apifox {resource}查询返回 HTTP {status}，请稍后重试或{manual_hint}"
            )
            .into());
        }
    }
    let v: Value = serde_json::from_str(body)
        .map_err(|_| Error::Invalid(format!("Apifox {resource}列表返回非 JSON 数据")))?;
    if v.get("success") == Some(&Value::Bool(false))
        || v.get("errorCode")
            .is_some_and(|code| !code.is_null() && code != &json!(0) && code != &json!("0"))
    {
        return Err(format!("Apifox 未能返回可用{resource}列表，请检查令牌权限或稍后重试").into());
    }
    let items = v.get("data").and_then(Value::as_array).ok_or_else(|| {
        Error::Invalid(format!(
            "Apifox {resource}列表结构已变化，暂时请{manual_hint}"
        ))
    })?;
    if items.len() > 20_000 {
        return Err(format!("Apifox {resource}列表超过展示上限").into());
    }
    Ok(items.clone())
}
fn list_data(status: u16, body: &str) -> Result<Vec<Value>, Error> {
    list_data_for(status, body, "项目", "手动填写项目 ID")
}
fn remote_id(value: &Value) -> Option<String> {
    value.as_u64().map(|n| n.to_string()).or_else(|| {
        value
            .as_str()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_owned)
    })
}
fn required_name(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
pub fn parse_projects(status: u16, body: &str) -> Result<Vec<RemoteProject>, Error> {
    let mut projects = std::collections::BTreeMap::new();
    for item in list_data(status, body)? {
        let kind = item
            .get("type")
            .and_then(Value::as_str)
            .ok_or("Apifox 项目缺少类型，无法判断是否支持 OpenAPI 同步")?;
        if kind != "HTTP" {
            continue;
        }
        let id = remote_id(&item["id"]).ok_or("Apifox 项目 ID 格式无效")?;
        let name = required_name(&item["name"]).ok_or("Apifox 项目名称格式无效")?;
        let team_id = remote_id(&item["teamId"]).ok_or("Apifox 项目团队 ID 格式无效")?;
        let project = RemoteProject {
            id: id.clone(),
            name,
            team_id,
            team_name: String::new(),
        };
        if projects.get(&id).is_some_and(|old| old != &project) {
            return Err("Apifox 返回了冲突的项目数据，请重试".into());
        }
        projects.insert(id, project);
    }
    Ok(projects.into_values().collect())
}
pub fn parse_teams(
    status: u16,
    body: &str,
) -> Result<std::collections::BTreeMap<String, String>, Error> {
    let mut teams = std::collections::BTreeMap::new();
    for item in list_data(status, body)? {
        let id = remote_id(&item["id"]).ok_or("Apifox 团队 ID 格式无效")?;
        let name = required_name(&item["name"]).ok_or("Apifox 团队名称格式无效")?;
        teams.insert(id, name);
    }
    Ok(teams)
}
pub const PRIVATE_TOKEN_GROUP: &str = "apifox_private_token";

pub fn normalize_private_server(raw: &str) -> Result<String, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请先填写私有化 Apifox API 根地址再保存私有化令牌".into());
    }
    Config {
        private_api_url: trimmed.into(),
        ..Config::default()
    }
    .server()
}

/// 纯 Rust FIPS 180-4 SHA-256，返回前 16 字节（32 位小写十六进制）。
fn sha256_hex_prefix_16(input: &str) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = input.as_bytes().to_vec();
    let bit_len = (msg.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(32);
    for word in &h[..4] {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

pub fn private_token_entry_id(normalized_server: &str) -> String {
    let digest = sha256_hex_prefix_16(normalized_server);
    let host = url::Url::parse(normalized_server)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let mut label = String::new();
    for ch in host.chars() {
        let mapped =
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '-'
            };
        if label.is_empty() && !(mapped.is_ascii_lowercase() || mapped.is_ascii_digit()) {
            continue;
        }
        if label.len() >= 31 {
            break;
        }
        label.push(mapped);
    }
    let label = label.trim_end_matches('-');
    if label.is_empty() {
        format!("s-{digest}")
    } else {
        format!("{label}-{digest}")
    }
}

pub fn private_token_secret_name(normalized_server: &str) -> String {
    format!(
        "{PRIVATE_TOKEN_GROUP}/{}",
        private_token_entry_id(normalized_server)
    )
}

pub fn ensure_token_ready(config: &Config) -> Result<(), Error> {
    let server = config.server()?;
    let token_name = config.token_name()?;
    if !host::secret_is_set(&token_name) {
        if token_name == "apifox_token" {
            return Err(
                "未设置访问令牌（apifox_token）。请点右上角「Apifox 设置」直接保存，或在 OpenIDEA 的 Settings → Plugins → Apifox Helper for OpenIDEA → Secrets 中配置，并允许 secrets 与目标服务器网络权限"
                    .into(),
            );
        }
        return Err(format!(
            "未设置私有化服务器（{server}）的访问令牌（{token_name}）。请在侧栏「Apifox 设置」填写该私服地址后保存私有化令牌，并允许 secrets 与目标服务器网络权限"
        )
        .into());
    }
    Ok(())
}

pub fn list_projects(config: &Config) -> Result<ProjectList, Error> {
    let request = project_list_request(config, false)?;
    ensure_token_ready(config)?;
    let response = host::fetch(&request)?;
    let mut projects = parse_projects(response.status, &response.text())?;
    let mut notices = Vec::new();
    if !projects.is_empty() {
        let teams = host::fetch(&project_list_request(config, true)?)
            .and_then(|r| parse_teams(r.status, &r.text()));
        match teams {
            Ok(teams) => {
                for project in &mut projects {
                    project.team_name = teams
                        .get(&project.team_id)
                        .cloned()
                        .unwrap_or_else(|| format!("团队 {}", project.team_id));
                }
            }
            Err(_) => {
                notices.push("项目已加载，团队名称暂时无法获取，按团队 ID 显示".into());
                for project in &mut projects {
                    project.team_name = format!("团队 {}", project.team_id);
                }
            }
        }
        projects
            .sort_by(|a, b| (&a.team_name, &a.name, &a.id).cmp(&(&b.team_name, &b.name, &b.id)));
    }
    Ok(ProjectList { projects, notices })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteModule {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub is_default: bool,
}

/// 协议来源：本地官方 ApifoxHelper 2.1.2-262 VerifyRequest.getBranchAndVersionAndModelByProjectId 字节码。
pub fn module_list_request(config: &Config) -> Result<HttpRequest, Error> {
    let base = config.server()?;
    if config.project_id.is_empty() || !config.project_id.bytes().all(|c| c.is_ascii_digit()) {
        return Err("请先配置有效的 Apifox 项目 ID，再获取模块列表".into());
    }
    Ok(HttpRequest {
        timeout_ms: Some(30_000),
        ..HttpRequest::get(&format!(
            "{base}/api/v1/projects/{}/modules",
            config.project_id
        ))
        .header("Authorization", &config.authorization()?)
        .header("X-Project-Id", &config.project_id)
        .header("X-Client-Version", "2.7.17")
        .header("Accept", "application/json")
    })
}

pub fn parse_modules(status: u16, body: &str) -> Result<Vec<RemoteModule>, Error> {
    let mut modules = std::collections::BTreeMap::new();
    for item in list_data_for(status, body, "模块", "手动填写模块 ID")? {
        let id = remote_id(&item["id"]).ok_or("Apifox 模块 ID 格式无效")?;
        let name = required_name(&item["name"]).ok_or("Apifox 模块名称格式无效")?;
        let is_default = item.get("type").and_then(Value::as_str) == Some("DEFAULT");
        let module = RemoteModule {
            id: id.clone(),
            name,
            is_default,
        };
        if modules.get(&id).is_some_and(|old| old != &module) {
            return Err("Apifox 返回了冲突的模块数据，请重试".into());
        }
        modules.insert(id, module);
    }
    let mut modules: Vec<RemoteModule> = modules.into_values().collect();
    modules.sort_by(|a, b| (!a.is_default, &a.name, &a.id).cmp(&(!b.is_default, &b.name, &b.id)));
    Ok(modules)
}

pub fn list_modules(config: &Config) -> Result<Vec<RemoteModule>, Error> {
    let request = module_list_request(config)?;
    ensure_token_ready(config)?;
    let response = host::fetch(&request)?;
    parse_modules(response.status, &response.text())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteBranch {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub is_main: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteFolder {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_id: Option<String>,
}

/// 协议来源：本地官方 ApifoxHelper 2.1.2-262 VerifyRequest.getBranchAndVersionAndModelByProjectId 字节码。
pub fn branch_list_request(config: &Config) -> Result<HttpRequest, Error> {
    let base = config.server()?;
    if config.project_id.is_empty() || !config.project_id.bytes().all(|c| c.is_ascii_digit()) {
        return Err("请先配置有效的 Apifox 项目 ID，再获取分支列表".into());
    }
    Ok(HttpRequest {
        timeout_ms: Some(30_000),
        ..HttpRequest::get(&format!(
            "{base}/api/v1/projects/{}/sprint-branches",
            config.project_id
        ))
        .header("Authorization", &config.authorization()?)
        .header("X-Project-Id", &config.project_id)
        .header("X-Client-Version", "2.7.17")
        .header("Accept", "application/json")
    })
}

pub fn parse_branches(status: u16, body: &str) -> Result<Vec<RemoteBranch>, Error> {
    let mut branches = std::collections::BTreeMap::new();
    for item in list_data_for(status, body, "分支", "手动填写分支 ID")? {
        let id = remote_id(&item["id"]).ok_or("Apifox 分支 ID 格式无效")?;
        let name = required_name(&item["name"]).ok_or("Apifox 分支名称格式无效")?;
        let is_main = item.get("isMain").and_then(Value::as_bool) == Some(true)
            || matches!(
                item.get("type").and_then(Value::as_str),
                Some("MAIN" | "DEFAULT")
            );
        let branch = RemoteBranch {
            id: id.clone(),
            name,
            is_main,
        };
        branches.insert(id, branch);
    }
    let mut branches: Vec<RemoteBranch> = branches.into_values().collect();
    branches.sort_by(|a, b| (!a.is_main, &a.name, &a.id).cmp(&(!b.is_main, &b.name, &b.id)));
    Ok(branches)
}

pub fn list_branches(config: &Config) -> Result<Vec<RemoteBranch>, Error> {
    let request = branch_list_request(config)?;
    ensure_token_ready(config)?;
    let response = host::fetch(&request)?;
    parse_branches(response.status, &response.text())
}

/// 协议来源：本地官方 ApifoxHelper 2.1.2-262 VerifyRequest.makeProjectFolderByProjectId / makeProjectSchemaFolderByProjectId 字节码。
pub fn folder_list_request(config: &Config, schema: bool) -> Result<HttpRequest, Error> {
    let base = config.server()?;
    if config.project_id.is_empty() || !config.project_id.bytes().all(|c| c.is_ascii_digit()) {
        return Err("请先配置有效的 Apifox 项目 ID，再获取目录列表".into());
    }
    let path = if schema {
        "/api/v1/api-schema-folders"
    } else {
        "/api/v1/api-detail-folders"
    };
    let mut req = HttpRequest {
        timeout_ms: Some(30_000),
        ..HttpRequest::get(&format!("{base}{path}"))
            .header("X-Apifox-Version", "2024-03-28")
            .header("Authorization", &config.authorization()?)
            .header("X-Project-Id", &config.project_id)
            .header("Accept", "application/json")
    };
    if let Some(branch) = config.branch {
        req = req.header("X-Branch-Id", &branch.to_string());
    }
    Ok(req)
}

pub fn parse_folders(status: u16, body: &str, schema: bool) -> Result<Vec<RemoteFolder>, Error> {
    let resource = if schema {
        "模型目录"
    } else {
        "接口目录"
    };
    let hint = if schema {
        "手动填写模型目录 ID"
    } else {
        "手动填写接口目录 ID"
    };
    let mut raw_map =
        std::collections::BTreeMap::<String, (String, Option<String>, Option<String>)>::new();
    for item in list_data_for(status, body, resource, hint)? {
        let Some(id) = remote_id(&item["id"]) else {
            continue;
        };
        let Some(name) = required_name(&item["name"]) else {
            continue;
        };
        let parent_id = item
            .get("parentId")
            .and_then(remote_id)
            .filter(|pid| pid != "0" && pid != &id);
        let module_id = item.get("moduleId").and_then(remote_id);
        raw_map.insert(id, (name, parent_id, module_id));
    }
    let mut folders = Vec::with_capacity(raw_map.len());
    for (id, (name, parent_id, module_id)) in &raw_map {
        let mut parts = vec![name.clone()];
        let mut visited = std::collections::HashSet::new();
        visited.insert(id.clone());
        let mut cur = parent_id.clone();
        while let Some(pid) = cur {
            if !visited.insert(pid.clone()) {
                break;
            }
            if let Some((pname, pparent, _)) = raw_map.get(&pid) {
                parts.push(pname.clone());
                cur = pparent.clone();
            } else {
                break;
            }
        }
        parts.reverse();
        folders.push(RemoteFolder {
            id: id.clone(),
            name: name.clone(),
            path: parts.join(" / "),
            parent_id: parent_id.clone(),
            module_id: module_id.clone(),
        });
    }
    folders.sort_by(|a, b| (&a.path, &a.id).cmp(&(&b.path, &b.id)));
    Ok(folders)
}

pub fn list_folders(config: &Config, schema: bool) -> Result<Vec<RemoteFolder>, Error> {
    let request = folder_list_request(config, schema)?;
    ensure_token_ready(config)?;
    let response = host::fetch(&request)?;
    parse_folders(response.status, &response.text(), schema)
}

impl Config {
    pub fn validate(&self) -> Result<(), Error> {
        self.server()?;
        if self.project_id.is_empty() || !self.project_id.bytes().all(|c| c.is_ascii_digit()) {
            return Err("Apifox 项目 ID 必须是数字".into());
        }
        if ![
            "AUTO_MERGE",
            "OVERWRITE_EXISTING",
            "KEEP_EXISTING",
            "CREATE_NEW",
        ]
        .contains(&self.overwrite.as_str())
        {
            return Err("无效的覆盖策略".into());
        }
        if self.module_settings.len() > 1000 {
            return Err("模块映射超过 1000 条上限".into());
        }
        for (path, target) in &self.module_settings {
            if path.len() > 512 || path.contains(|c: char| c.is_control()) {
                return Err("模块路径无效".into());
            }
            target.module_id()?;
            if normalize_prefix(&target.prefix)? != target.prefix {
                return Err("模块路径前缀格式无效，请重新保存配置".into());
            }
        }
        self.validate_headers()
    }
    pub fn validate_headers(&self) -> Result<(), Error> {
        validate_header_json(&self.global_headers, "公共请求头")?;
        validate_origin(&self.global_headers_origin, "公共请求头授权源")?;
        if self.debug_envs.len() > 50 {
            return Err("调试环境数量超过 50 个上限".into());
        }
        for env in &self.debug_envs {
            let name = env.name.trim();
            if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
                return Err("调试环境名称无效".into());
            }
            let base = env.base_url.trim();
            if !base.is_empty() {
                let parsed = url::Url::parse(base)
                    .map_err(|_| Error::Invalid(format!("调试环境「{name}」的前置 URL 无效")))?;
                if !matches!(parsed.scheme(), "http" | "https")
                    || parsed.host().is_none()
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                    || parsed.query().is_some()
                    || parsed.fragment().is_some()
                {
                    return Err(format!(
                        "调试环境「{name}」的前置 URL 仅支持无凭据、查询参数和片段的 HTTP(S) 地址"
                    )
                    .into());
                }
            }
            validate_header_json(&env.global_headers, &format!("调试环境「{name}」请求头"))?;
            validate_origin(
                &env.headers_origin,
                &format!("调试环境「{name}」凭据授权源"),
            )?;
        }
        Ok(())
    }
}

fn validate_origin(raw: &str, label: &str) -> Result<(), Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| Error::Invalid(format!("{label}无效")))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return Err(format!("{label}仅支持无路径、凭据、查询参数和片段的 HTTP(S) 源").into());
    }
    Ok(())
}

fn validate_header_json(raw: &str, label: &str) -> Result<(), Error> {
    if !raw.trim().is_empty() {
        let parsed: Value = serde_json::from_str(raw.trim())
            .map_err(|_| Error::Invalid(format!("{label}必须是有效的 JSON 对象")))?;
        let obj = parsed
            .as_object()
            .ok_or_else(|| Error::Invalid(format!("{label}必须是 JSON 键值对象")))?;
        for (k, v) in obj {
            let s = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            if k.chars().any(char::is_control)
                || s.chars().any(char::is_control)
                || k.contains("{{secret:")
                || s.contains("{{secret:")
            {
                return Err(format!("{label}无效，或试图将 Apifox 访问令牌用于接口调试").into());
            }
        }
    }
    Ok(())
}
pub fn import_request(config: &Config, document: &Value) -> Result<HttpRequest, Error> {
    config.validate()?;
    let mut options = json!({"endpointOverwriteBehavior":config.overwrite,"schemaOverwriteBehavior":config.overwrite,"updateFolderOfChangedEndpoint":false,"prependBasePath":false,"deleteUnmatchedResources":false});
    for (key, value) in [
        ("targetEndpointFolderId", config.endpoint_folder),
        ("targetSchemaFolderId", config.schema_folder),
        ("targetBranchId", config.branch),
        ("moduleId", config.module),
    ] {
        if let Some(v) = value {
            options[key] = json!(v);
        }
    }
    let body=json!({"input":serde_json::to_string(document).map_err(|e|Error::Invalid(e.to_string()))?,"options":options}).to_string();
    Ok(HttpRequest {
        timeout_ms: Some(60_000),
        ..HttpRequest::post(
            &format!(
                "{}/v1/projects/{}/import-openapi?locale=zh-CN",
                config.server()?,
                config.project_id
            ),
            body,
        )
        .header("X-Apifox-Api-Version", "2024-03-28")
        .header("Authorization", &config.authorization()?)
        .header("Content-Type", "application/json")
    })
}
pub fn outcome(status: u16, body: &str) -> Result<String, Error> {
    if !(200..300).contains(&status) {
        return Err(format!("Apifox 返回 HTTP {status}，请检查令牌权限、项目 ID 和网络").into());
    }
    let v: Value = serde_json::from_str(body)
        .map_err(|_| Error::Invalid("Apifox 返回了非 JSON 数据".into()))?;
    let c = v
        .pointer("/data/counters")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::Invalid("Apifox 未返回导入统计，不能确认同步完成".into()))?;
    let count = |name: &str| c.get(name).and_then(Value::as_u64).unwrap_or(0);
    let failures: [&str; 4] = [
        "endpointFailed",
        "schemaFailed",
        "endpointFolderFailed",
        "schemaFolderFailed",
    ];
    let errors = v
        .pointer("/data/errors")
        .filter(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()));
    let summary = format!(
        "接口新增 {}，更新 {}，忽略 {}；模型新增 {}，更新 {}",
        count("endpointCreated"),
        count("endpointUpdated"),
        count("endpointIgnored"),
        count("schemaCreated"),
        count("schemaUpdated")
    );
    if failures.iter().any(|k| count(k) > 0) || errors.is_some() {
        return Err(format!("Apifox 部分导入失败：{summary}；请到 Apifox 检查导入结果").into());
    }
    if !c.contains_key("endpointCreated") || !c.contains_key("endpointUpdated") {
        return Err("Apifox 返回的统计不完整，不能确认同步完成".into());
    }
    Ok(summary)
}
pub fn upload(config: &Config, doc: &Value) -> Result<String, Error> {
    let request = import_request(config, doc)?;
    ensure_token_ready(config)?;
    let resp = host::fetch(&request)?;
    outcome(resp.status, &resp.text())
}

#[cfg(test)]
mod tests {
    use super::sha256_hex_prefix_16;

    #[test]
    fn sha256_prefix_matches_fips_vector() {
        assert_eq!(
            sha256_hex_prefix_16("abc"),
            "ba7816bf8f01cfea414140de5dae2223"
        );
        assert_eq!(sha256_hex_prefix_16(""), "e3b0c44298fc1c149afbf4c8996fb924");
    }
}

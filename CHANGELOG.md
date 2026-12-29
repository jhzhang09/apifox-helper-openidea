# 更新记录

## 0.1.33 — 2026-12-29

### 安全与兼容性变更

- **按规范化私服根地址隔离私有化密钥（升级至 OpenIDEA 插件 API `1.26` 密钥组）**（响应社区注册表 PR #1142 第 6 轮审核）：
  - 将 `engines.openidea` 升级至 `^1.26`（OpenIDEA `0.1.63+`），移除可被 IDE 设置单独覆盖的共享私有化密钥 `[[contributes.secrets]] apifox_private_token`，改用 `[[contributes.secretGroups]] name = "apifox_private_token"` 为每个规范化私服 HTTPS 根地址生成独立条目（`apifox_private_token/<host>-<sha256前16字节>`）。
  - 彻底消除在 IDE 设置中直接替换共享密钥导致新令牌误发给旧私服的风险；多个私服项目可同时保存各自令牌互不覆盖，升级后需在各私服项目侧栏重新保存一次令牌。

## 0.1.32 — 2026-12-27

### 安全与缺陷修复

- **独立跟踪凭据授权源并 fail-closed 拦截跨源重绑**（响应社区注册表 PR #1142 第 5 轮审核）：
  - 调试草稿与历史记录独立保存 `headersOrigin`，恢复草稿、切换调试环境、`syncHeadersOrigin`、`#headers` `input`、`#send` 与 `copyCurlFor` 在遇到来源缺失、目标变化或请求头 JSON 无法解析时不再把旧凭据重新绑定到新源，防止「清空 URL 往返」或「破坏 JSON 后改地址再补回」两条编辑顺序把旧认证头带到其他服务。
- **私有化访问令牌绑定服务器根地址**（响应社区注册表 PR #1142 第 5 轮审核）：
  - 保存 `apifox_private_token` 时校验私有化 API 根地址并在插件级存储记录规范化根地址（`private-token-server`）；清除令牌时同步清除绑定。
  - 在查询项目、模块、分支、目录与上传前统一执行 `ensure_token_ready`，令牌未绑定或与当前私服不一致时零发包阻断并提示重新保存；侧栏项目选择器在跨实例或未绑定状态下不再自动发起 `list-projects`。

## 0.1.31 — 2026-12-27

### 安全与缺陷修复

- **非敏感头白名单与零隐式源推断**（响应社区注册表 PR #1142 第 4 轮审核）：
  - 移除读取时从 `module_urls` / `env.base_url` 推断 `global_headers_origin` / `headers_origin` 的回退逻辑，避免从 `0.1.26` 升级的多模块旧配置将模块 A 的共享凭据误发给模块 B；保存其他环境时也不再自动回填未触碰环境的空 `headers_origin`。
  - 将前后端跨源请求头判断由凭据黑名单改为严格非敏感头白名单（`Accept`、`Content-Type`、`Cache-Control`、`If-*`、`traceparent`、`tracestate`、`X-Correlation-Id`、`X-Request-Id`、`X-Trace`、`X-Trace-Id` 等），所有自定义请求头（如 `X-Access-Key`）默认绑定到已授权源。

## 0.1.30 — 2026-12-27

### 安全与缺陷修复

- **统一持久化凭据授权源并消除复制 cURL 默认头回退**（响应社区注册表 PR #1142 审核）：
  - 在 `Config` 与 `DebugEnv` 中新增 `global_headers_origin` / `headers_origin`（保存时记录凭据获准使用的实际 `(scheme, host, port)` 源并校验合法性）。自动识别模式下分支切换端口（如 `8080` → `9090`）或缺少授权源时，侧栏默认值与命令面板 `debug` 命令均先移除凭据头并提示用户重新确认保存。
  - 新增统一 `parseCurrentHeadersInput()` 严格解析当前请求头输入框：空白字符串按 `{}` 处理；`copyCurlFor()` 遇到无效 JSON 或非对象时停止复制并提示错误，绝不回退到环境默认请求头。

## 0.1.29 — 2026-12-27

### 安全与缺陷修复

- **彻底闭环调试环境与跨源认证请求头隔离**（响应社区注册表 PR #1142 复审）：
  - `debug-saved` 保存回调在逐字段更新默认请求头前，改为核对「实际请求 URL 源」与「新默认 URL 源」一致；当用户已将请求 URL 改到服务 B 时，保存环境 A（或模块默认 A）的新认证头不会写入 B 的请求头，也不会把 `lastHeadersOrigin` 改写为 B。
  - 引入 `lastOriginCreds` 跟踪当前源关联的凭据快照，防止未触发 `change` 修改 URL 后编辑无关请求头（如 `X-Trace`）洗白旧凭据。
  - `#url` 增加 `blur` 事件触发剥离；`saveDebugDraft`（切换接口或环境）、`copyCurlFor` 与快捷 header 参数编辑统一遵守源隔离不变量。

## 0.1.28 — 2026-12-27

### 安全与缺陷修复

- **隔离调试环境与跨源认证请求头**（响应社区注册表 PR #1142 审核）：
  - 切换调试环境（包括默认请求头留空的环境以及切回「模块默认设置」）时，按目标环境严格重建请求头与 URL，清空旧环境的 `Authorization` 等请求头，不再残留前一个环境的凭据。
  - 按「环境 + 接口」隔离 `debugDrafts` 与在途响应回写，并记录请求头所属源（`protocol + host + port`），防止切环境或切接口时串用响应或凭据。
  - 命名环境的保存、编辑、删除携带 `updateModuleDefault: false`，避免命名环境凭据污染模块默认 `global_headers` / `module_urls`。
  - 前端修改目标 URL 的协议、主机或端口（含未触发 `change` 直接点击发送）时自动剥离凭据类请求头（`Authorization`、`Proxy-Authorization`、`Cookie`、`API-Key`、`Token` 等）并保留非凭据头；后端 `debug_request` 与命令面板调试命令同步按 `(scheme, host, port)` 源做防御性校验与剥离。

## 0.1.27 — 2026-12-27

### 新增功能

- **变更识别与按需多选同步**：按 `operationId` 记录成功上传后的 OpenAPI 指纹（覆盖方法、路径、操作与传递引用模型），下次扫描自动标记 `新` / `改` 徽章；树工具栏新增默认关闭的「多选」开关（默认视图保持零复选框），支持跨 Controller 勾选并批量上传、仅上传变更接口或导出 YAML / `.http`。
- **在线分支与目录选择 + 上传前明细预览**：基于官方协议核对新增 `list-targets`（`sprint-branches`、`api-detail-folders`、`api-schema-folders`），在高级同步选项提供在线下拉选择并联动原有数字 ID 输入框；同步确认弹窗补充即将同步的接口明细预览。
- **多格式导出与快捷复制**：新增 `.http` 请求文件（`apifox-requests.http`）、Markdown 文档（`apifox-endpoints.md`）与 TypeScript 类型定义（`apifox-types.d.ts`）的导出格式及单接口快捷复制。
- **Spring 生态增强**：自动将 `server.servlet.context-path` 与 `spring.mvc.servlet.path` 拼入本地调试默认地址（不影响导出路径）；支持一级自定义组合元注解（Java `@interface` / Kotlin `annotation class`）、`@JsonFormat(pattern)` 示例生成及 `@Validated` 分组必填校验。
- **调试环境预设与编辑增强**：支持保存/切换/删除多个调试环境（前置 URL 与默认请求头，保持 `{{secret:` 与控制字符防护）、实时 JSON 语法校验提示与一键格式化、复制响应内容及最近 8 条调试历史记录。

### 界面与交互优化

- 新增接口树与详情区可拖拽分隔条（支持鼠标拖拽与上下方向键微调，通过 `ui:prefs` 跨重启持久化高度）。
- 新增吸顶接口操作栏（彩色 HTTP 方法标签、完整路径、变更徽章及复制路径 / `.http` / TS / 上传 / 定位快捷按钮），切换详情标签页时始终可见。
- 搜索框下方新增快捷筛选栏（`仅看错误`、`隐藏废弃`、`仅看变更`、HTTP 方法下拉），配合彩色方法标签提升大项目扫读效率。
- 「Apifox 设置」抽屉分层为默认展开的核心区（访问令牌、同步项目、模块映射）与默认折叠的高级同步选项（私服地址、在线分支/目录、模块 ID、覆盖策略、文档标题）。
- 更新市场 `description` 与 `change-notes` 为结构化 GFM Markdown（保持 `engines.openidea = "^1.9"` 兼容老版本 OpenIDEA）。

### 稳定性与安全加固

- 修复实时编辑括号平衡但未完成代码触发切片越界 / `usize` 下溢 panic，以及空块注释 `/**/` 产生 `"/"` 文档。
- 修复 `classfile.rs` 中 WASM 32 位 ZIP 偏移回绕、畸形 `.class` 无界预分配与无界递归，以及 `parse_javap_block` 类级注解缩进（`2`）与非泛型接口继承丢失。
- 拒绝将公网 `api.apifox.com` 填入 `private_api_url` 以防止私有化令牌跨域名发送，并在请求头校验中同步拦截键名 `{{secret:` 及控制字符。
- 统一 Windows `\` 与路径边界归一化，修复项目祖先目录含 `build` / `target` 误忽略配置与构建文件、Project View 选中项目根目录返回 0 接口、Unix 多 JAR classpath 误按 `;` 拆分。
- 修复多批次上传中途取消丢失已完成摘要、`debug` 命令取消请求体弹窗仍继续发送、`mvn`/`javap` 权限拒绝污染缓存或重复重试。
- 修复 Maven `<dependencyManagement>` `test-jar` 污染主依赖、多/未闭合 `<dependencyManagement>` 泄漏、子模块属性覆盖、BOM `<parent>` 继承及 `libs.versions.toml` 行尾注释与段序问题。
- 修复 Kotlin 无体嵌套 `data class`、带注解/`constructor` 主构造、尾随逗号/vararg、无 `@` 嵌套注解、多行 `=` 表达式体、接口返回类型吞 KDoc、默认参数 `<` 比较符、无参枚举构造 `@JsonValue`、Java `?` 与 Kotlin `out`/`in`/`*` 通配符、跨导入覆写匹配、泛型可空缓存隔离、`ConcurrentHashMap`/`TreeMap`、raw 泛型基类、`@Min(1L)`、`@ResponseStatus` 枚举映射与返回类型注解剥离。
- 修复跨项目 `open-panel`/`debug` 焦点丢失与 `focus-ack` 清理、`cursor_endpoint_id` 优先查快照、A→B→A `activeEndpointIndex` 与快捷参数同步、未改动接口不污染 `debugDrafts`、在途调试响应隔离、分片 `context` 超时续期、空扫描重置调试表单、自定义 URL origin 保留与过期取消提示样式。

## 0.1.26 — 2026-12-23

- 支持 OpenAPI 3 / Java / Kotlin 废弃标记解析与展示：支持 `@Operation(deprecated = true)`、`@Parameter(deprecated = true)`（含 `@Parameters` 与 `@Operation(parameters = ...)`）、`@Schema(deprecated = true)`、方法/控制器/参数/模型/枚举/字段级 `@Deprecated` 以及裸 Javadoc `@deprecated` 标签；展开的 Query DTO 与表单字段同步透传废弃状态；侧栏接口树为废弃接口添加删除线与提示，详情与参数约束栏展示废弃标记。
- 侧栏「Apifox 设置」新增两个独立持久化界面显示开关（默认均为开启，全局存储于 `ui:prefs` 并跨项目、跨 IDE 重启保留，不污染项目同步配置，#18、#19）：支持隐藏底部接口详情与调试面板并释放接口树高度限制，以及隐藏顶部错误与诊断提示栏（保留节点 `⚠` 标记与上传前阻断校验）。

## 0.1.25 — 2026-12-19

- 隔离未完成的 Java/Kotlin 文件，保留全项目诊断。按所选接口及其依赖判断是否阻止同步，处理带括号的目录名和侧栏跳转。
- 修复跨模块同名 DTO、泛型继承和外部模型缓存混用。结构、引用和诊断一致的同源模型共享导出组件，无法确定来源的同名模型会提示歧义并阻止相关上传。
- 区分生产编译依赖与测试、运行时及构建插件依赖，改进 Gradle 项目变量、无点号 groupId、动态版本和多版本坐标识别。
- 补充 Java、Kotlin 和 Joda-Time 时间类型映射。保留不同模块的同路径接口，扫描后只展示含接口的模块，保留隐藏映射和继承的路径前缀。

## 0.1.24 — 2026-12-16

- 修复在侧栏「Apifox 设置」点击 **获取 Apifox 模块** 后、请求尚未返回前切换项目 ID 或服务器地址时，旧项目的延迟模块查询响应仍被写入当前项目下拉列表并可被保存的问题（回应社区注册表 PR #769 审核意见）：后端 `modules` 响应回传实际查询目标，前端记录并发起校验 `pendingModulesKey`，收到响应或报错时若目标已变化则直接丢弃。
- 补充延迟模块查询响应与延迟报错的回归测试。

## 0.1.23 — 2026-12-16

- 新增多模块 Apifox 模块在线查询与映射配置（#9、#11）：依据官方 ApifoxHelper 2.1.2-262 字节码核对 `GET /api/v1/projects/{projectId}/modules` 协议（`Authorization`、`X-Project-Id`、`X-Client-Version: 2.7.17`），在侧栏「Apifox 设置 → 模块映射」按本地 Maven/Gradle 模块选择目标 Apifox 模块（自动标记默认模块，或手动填写 ID）及上传路径前缀；64 位模块 ID 全链路以十进制字符串传递，避免精度丢失。
- 支持根目录及子模块 `.apifox-helper.properties` 中的静态 `class.prefix.path`（子模块就近覆盖根目录；侧栏填写非空前缀时优先覆盖，不叠加），继续拒绝 Groovy 脚本与动态表达式并给出提示。
- 新增按目标 Apifox 模块分批上传：合并同目标模块接口、自动裁剪未引用的 `components.schemas`、规范拼接 `/` 前缀与路径、拦截批内 `(path, method)` 路由冲突，并在部分批次失败时明确回报已完成与失败批次；切换远端项目/服务器/令牌或刷新模块列表时保留未保存草稿并即时清理旧远端模块选择。
- 更新 `README.md`、`docs/configuration.md` 与 `docs/compatibility.md`，移除不再相关的 `spring-api-export` 对比与致谢描述。

## 0.1.22 — 2026-12-14

- 修复侧栏同步与导出覆盖在等待宿主原生确认期间取消后台任务时仍降级弹出侧栏确认框的问题：原生 `host::confirm` 返回后优先检查 `task.is_cancelled()`，已取消即刻终止当前操作且不暂存待确认任务；保留原任务仍有效时的侧栏模态确认降级。
- 补充同步与导出覆盖「等待原生确认时取消后台任务」及「任务有效时降级侧栏确认」回归测试。

## 0.1.21 — 2026-12-14

- 延长后台进度任务生命周期：侧栏与命令的同步/导出使用单个 `host::Task` 贯穿源码扫描、外部依赖解析、确认弹窗与上传/写入全流程，并为 Maven POM / Gradle 依赖与模块构建配置解析补齐取消检查与进度续期；将底层 `Error::Cancelled` 按具体执行阶段转为明确中文提示。
- 侧栏确认弹窗自动降级：当侧栏 WebView 发起同步、导出覆盖或非幂等调试请求时，若宿主原生 `host::confirm` 返回 `cancelled` 或不可用，后端将已校验的待执行数据按本地项目与一次性 `confirmId` 暂存内存，自动降级为侧栏内居中模态确认弹窗（暗色遮罩、高对比度主按钮、纯文本防 XSS 渲染、支持 Escape 取消及切项目自动清理），确认后直接执行无需再次全量扫描。
- 补充单任务全流程上传、上传取消阶段报错、伪造/失效确认标识拦截及侧栏模态确认卡片与 XSS 转义回归测试。

## 0.1.20 — 2026-12-10

- 方法行号跳过前置文档注释（`/** … */`、`///`、KDoc），接口标记与跳转定位到注解/声明行，避免与编辑器 Javadoc 渲染图标叠加导致装订区抖动（#4）；同时保留含文档注释的起始行，光标在注释内时仍可命中同步与打开侧栏。
- Feign 接口报文镜像与对应控制器实现同方法同路由时只记结构提示并保留控制器声明（含条件重载变体），不再因镜像重复升级为阻断同步的错误（#5）；无对应实现的 Feign 声明照常扫描。
- 侧栏单接口右键菜单新增「复制接口路径」，直接复制拼接后的完整接口路径（#6）。
- 同步到 Apifox 增加进行中提示，结果在状态条区分成功（绿色、含导入统计）与失败（红色），并自动滚动到可见位置（有反馈改进，承接 #6 的使用反馈）。
- 修复 Java record 紧凑构造器（无参数列表）被误解析为字段：不再生成混入构造体的伪类型，也不吞掉其后的嵌套/同级类型声明（#3）。

## 0.1.19 — 2026-12-01

- 侧栏「Apifox 设置」新增只写式访问令牌输入与清除（公网 `apifox_token` / 私有化 `apifox_private_token` 直接写入系统密钥库，不落盘明文、不回传页面），并补全所有缺令牌与权限提示的 OpenIDEA `Settings → Plugins → Apifox Helper for OpenIDEA → Secrets` 路径（#2）。
- 精简侧栏与扫描快照中冗余的 `document.paths`，并对超过 4 MiB 的侧栏响应按 UTF-8 边界自动分片传输与重组，修复大项目扫描触发宿主 `8388608` 字节（8 MiB）单条消息上限报错（#2）。

## 0.1.18 — 2026-11-26

- 修复 Maven 父子 POM 版本解析优先级：按祖先父 POM / 导入 BOM → 当前子 POM 顺序合并 `<properties>` 与 `<dependencyManagement>`，使子 POM 的显式管理版本、属性覆盖与导入 BOM 正确覆盖父 POM 继承版本，避免在省略直接依赖 `<version>` 时静默读取旧版外部 JAR 模型。

## 0.1.17 — 2026-11-26

- 新增外部依赖类型按需解析：优先读取已授权的 `~/.m2/repository` 与 `~/.gradle/caches`（`-sources.jar` 优先、纯 Rust `.class` 字节码兜底，支持父 POM/BOM 与同包嵌套枚举），自定义仓库或未授权目录时回退至离线 `mvn -o` + `javap -p -v` 并按 POM 指纹缓存类路径；同时支持 `FilePart`、`Part`、`Map.Entry` 与显式导入嵌套类型。
- 支持 Spring 条件路由重载合并：同一 HTTP 方法与路径因 `consumes`、`produces`、`params` 或 `headers` 区分时合并为单个 OpenAPI 操作并提示，不再误报为阻断性重复路由。
- 修复大项目扫描任务栏进度消失与 60s 超时 / 600 亿 fuel 崩溃：将单个进度 `Task` 贯穿源码解析、外部依赖解析与 OpenAPI 生成并支持取消；`EndpointsProvider` 改为关键字预过滤 + 有界父类/常量追踪，跳过无关 DTO；`Views::render` 不再重复反序列化整份扫描快照。
- 扩展 `@JsonValue` 枚举解析：支持 Lombok `@AllArgsConstructor`/`@RequiredArgsConstructor`、Kotlin 主构造与表达式方法、`name()`/`toLowerCase`/`toUpperCase`/`ordinal()`、getter 委托、重载与 `this(...)` 委托构造、校验语句及枚举常量覆写方法；真实不可解析错误附带可点击文件路径。

## 0.1.16 — 2026-11-25

- 为类型解析引入 `ClassIndex` 索引并跳过基础类型的冗余扫描，将宿主 `EndpointsProvider` 改为轻量级路由索引，修复大项目打开或同步时超出 600 亿 WASM fuel 崩溃（#1）。
- 词法扫描合并为单次遍历并优化字节切片处理，支持 Java 15+ `""" ... """` 文本块、Kotlin 原始字符串与嵌套块注释，兼容 `sealed` / `non-sealed` / `value class` / `inner class` / `fun interface` / `data object` 等现代类修饰符。
- 支持 Spring Boot 3 通配路径变量 `{*var}` 规范化、`HttpSession` 等框架注入参数忽略、`org.springframework.core.io.Resource` 二进制流、`Pair`、常见 JSON 动态容器（`JSONObject` / `JSONArray` / `Dict` / `JsonNode`）以及带后缀的 Maven YAML 占位符（如 `@currentDate@Z`）。
- 第三方 JAR 未解析类型改为在同步确认弹窗中显式提示风险并允许确认放行，真实契约错误（路由冲突、导入歧义、`@JsonValue` 失败等）仍保持硬阻断。

## 0.1.15 — 2026-11-19

- 从枚举构造器直接赋值和 getter 返回字段确定 `@JsonValue` 的绑定，无法可靠确定时阻止同步。
- 路由常量显式导入优先于通配导入，同级多候选不再按声明顺序任选。

## 0.1.14 — 2026-11-19

- 支持按本地项目配置私有化 Apifox HTTPS 地址，公网与私服令牌分开保存。
- 调试配置独立于同步配置；扫描时识别项目地址，支持手动覆盖、默认请求头和一键生成测试数据。
- 侧栏展示请求与响应模型、字段约束、枚举说明和关联模型，支持复制及定位源码。
- 修复继承重载接口、跨包模型解析、父类源码定位及部分同步告警。

## 0.1.13 — 2026-11-18

- 增强常驻可视化工作台：按本地项目隔离接口树、模型与 OpenAPI 预览、调试及配置草稿，拒绝旧项目动作和过期回复。
- 持久化每个项目最后一次完整扫描和扫描时间，重开恢复并标记缓存；上传前始终重新扫描校验。
- 修复恢复标签页未建立内存文档时的扫描失败，保留未保存缓冲区优先语义。
- 修复同名 DTO 的导入优先级，按显式导入、同包类型、通配导入分阶段绑定；真实歧义报告错误。
- 修复正则路由量词、字符类与转义解析；按规范化后的方法和路径查重，冲突阻止上传。
- 修复命令入口切换远端项目时遗留旧模型目录、分支、模块 ID 和名称的问题。
- 正式签名包直接使用公开 CI 的 WASM 组件，附加编译环境、源码提交与组件摘要供核验。
- 完善与 Spring Api Export v0.1.2 的交互比较；其已有菜单及弹窗，本项目侧重常驻可视化工作台。

0.1.13-rc.1–rc.4 为本地验证候选版，不提供公开 Release。

## 0.1.12 — 2026-11-17

- 使用发布者 `jhzhang` 的 Ed25519 密钥签名，保留插件 ID。
- 增加官方工具签名、安装检查和社区注册表提交流程。
- 将 SDK 声明及第三方许可文本汇总进 NOTICE，保证官方打包工具完整收录。
- 使用 OpenIDEA v0.1.47 发布工具验证安装包；接口扫描与同步行为保持不变。

## 0.1.11 — 2026-11-17

首次公开源码与 GitHub Release。

- 提供源码扫描、嵌套泛型模型、OpenAPI JSON/YAML 导出、Apifox 同步与 HTTP 调试。
- 包含模块/包/Controller 接口树、右键操作、双击源码跳转与窄侧栏自适应布局。
- 支持 Swagger 非空说明优先、Javadoc 兜底，处理嵌套注解和 Spring/Swagger RequestBody 区分。
- 提供项目选择器、持久化配置回填和标准测试源码排除。
- 完善安装、权限、数据流、兼容范围和开发文档，增加公开源码 CI。
- 发布包重映射构建机绝对路径，保留 SDK 及第三方许可声明。

0.1.0–0.1.10 为公开仓库创建前的本地迭代版本，不提供对应公开 Git 标签。

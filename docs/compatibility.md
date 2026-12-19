# 兼容范围与已知限制

[返回 README](../README.md)

## 源码识别

| 范围               | 已支持                                                                                                                                                                                                                                                                                  |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Spring / OpenFeign | RestController、Controller、FeignClient、RequestMapping、Get/Post/Put/Delete/PatchMapping，类/方法路径和路径/方法数组，条件路由重载合并（`consumes`/`produces`/`params`/`headers`），接口/泛型父类映射继承合并，跨类/接口/Kotlin `object` 与 `companion object` 路由常量及 `+` 拼接折叠 |
| JAX-RS             | Path、GET/POST/PUT/DELETE/PATCH/HEAD/OPTIONS、Produces/Consumes                                                                                                                                                                                                                         |
| 请求参数           | RequestBody、RequestParam、PathVariable、RequestHeader、CookieValue、RequestPart、MultipartFile、WebFlux `FilePart`/`Part`、`@Parameter(in=...)` 位置覆盖、`@ModelAttribute` DTO 字段说明透传；JAX-RS 常见 Query/Path/Header/Cookie/FormParam                                           |
| 服务端参数         | 忽略 RequestAttribute、Context、Servlet 请求/响应、Principal、Authentication、BindingResult 等                                                                                                                                                                                          |
| DTO                | 嵌套类型、静态内部类、record、泛型、继承、List/Set/数组/Map/`Map.Entry`、枚举（`@JsonValue` 含 Lombok/Kotlin/委托/内置变换、`x-apifox-enum`）、循环引用、类型位置注解；可选本地 Maven/Gradle JAR（`-sources.jar` / `.class`）与离线 `mvn`/`javap` 外部类型解析                          |
| 包装类型           | 业务包装保留实际字段；解包 ResponseEntity、HttpEntity、Mono、Optional 等，Flux 按数组处理                                                                                                                                                                                               |
| Kotlin             | 显式类型的 data class 构造参数、属性、可空类型、显式返回类型的 suspend fun、`object` / `companion object` 常量                                                                                                                                                                          |
| 说明               | Javadoc、KDoc、Java /// 注释，以及常见 Swagger/OpenAPI 说明与 `@Operation(tags=...)` 注解                                                                                                                                                                                               |
| 字段               | JsonProperty、JSONField、SerializedName 命名，JsonIgnore 与类级 `@JsonIgnoreProperties`、`@JsonNaming` 策略（SnakeCase/KebabCase/LowerCase/UpperCamelCase），常见 Bean Validation 约束                                                                                                  |
| 基础库             | JDK Properties；Hutool Tree 5.8.x 默认节点结构；SseEmitter 与 text/event-stream                                                                                                                                                                                                         |
| OpenIDEA 集成      | Endpoints 面板索引、Java/Kotlin 控制器方法行标记（Line Markers）、打开侧栏/调试时按编辑器光标自动同步聚焦对应接口                                                                                                                                                                       |

Hutool Tree 保留 ID 泛型、递归 children 和开放的动态字段。可识别 TreeNodeConfig.DEFAULT_CONFIG 的字面量字段名 setter；局部定制、表达式键名、运行时扩展字段需要核对。

扫描排除标准的 src/test、src/testFixtures、src/integrationTest、src/integration-test、src/androidTest、src/testIntegration，以及根目录 test/tests 和生成目录。测试 DTO 和配置也被排除；生产源码包名中出现 test 不会被排除。

全项目扫描不依赖选中的目录或打开的标签；宿主 read_file 优先使用可用的未保存缓冲区，否则读取磁盘。标签恢复与内存文档加载不同步不会因此中断扫描。

扫描快照按本地项目根目录持久化，关闭工程或宿主重建页面后恢复上次结果，显示扫描时间并标记为缓存快照。没有快照的项目显示空结果。搜索、按接口区分的调试草稿和配置草稿仍只在当前页面会话内隔离，不持久化调试请求或响应。上传始终重新扫描当前源码；仅所选接口或所选模型存在阻断错误时阻止上传（筛选子集时会自动剥离无关接口的错误，避免其他未选中类阻断同步）。

面板通过窗口激活及每 750 ms 的轻量上下文检查识别项目切换；切换检测尚未完成时，后端也会拒绝旧项目动作，要求在当前项目重新操作。其他页面及过期请求的回复不会覆盖当前结果。

同名类型优先显式导入，再查同包类型和通配导入；真实歧义会报告错误。Spring 正则路由去除正则约束后，在同一本地模块内按最终 HTTP 方法和路径查重；无法无损表示的冲突保留首个声明并报告，上传会被阻止。不同模块的同路径控制器分别保留。合并导出时，每个方法和路径只取所选接口中最先扫描到的一条。上传时按目标 Apifox 模块分批，分别保留各批引用的模型。只有同一目标模块内拼接前缀后仍重名的路由才会冲突。跨模块 Feign 接口的所有条件变体都能匹配同一模块的控制器时，仅保留控制器。

工作区出现同名类型时，优先使用本模块或能从生产编译依赖中确定的类型。多个候选仍无法区分时，扫描会列出冲突文件并阻止相关接口上传。Gradle 支持常用的 `implementation`、`api`、`compileOnly`、`add` 和简单项目变量引用。测试配置、运行时专用配置及版本约束不建立生产编译依赖。Maven 会排除测试、运行时专用依赖和构建插件依赖。动态脚本、自定义配置及完整传递依赖仍需核对。

外部模型按引用模块分别解析。同源类型的结构、嵌套引用和诊断一致时，导出只保留一份组件。存在差异时分别命名，避免跨模块复用错误的字段或告警。

## 边界

这是词法和声明解析器，不是编译器或 IntelliJ PSI。以下能力尚不完整：

- Maven/Gradle 外部依赖 JAR 与完整 classpath 解析（模块名已支持从 `pom.xml` 或 `settings.gradle[.kts]` / `build.gradle[.kts]` 读取）。
- 运行时非编译期常量路由表达式、注解处理器、自定义 Spring 组合元注解（Meta-annotation）。
- Kotlin 类型推断、typealias、扩展属性。
- Jackson 自定义序列化器、计算型 getter、多态与视图（已支持类级 `@JsonNaming`、`@JsonIgnoreProperties` 与枚举 `@JsonValue`）。
- Swagger 全部结构覆盖注解、原插件的完整高级规则和脚本。
- 完整 Spring profile / 环境变量 / 远端配置绑定。
- 独立数据模型导出、目录/分支在线选择（模块已支持在线拉取选择，目录与分支仍需手动填写 ID）。
- 文件二进制上传调试、Cookie 会话、前后置脚本和自动重试。

时间类型按常见 JSON 字符串约定生成。比如 `java.time.YearMonth` 使用 `year-month`，`java.time.Duration` 使用 `duration`。运行时若配置为数字时间戳或自定义格式，请核对实际报文。

对没有内置映射的平台类型（如 `java.awt.Point`），插件保留开放对象及未解析标记，并在同步前提示风险。外部源码包使用通配导入时，可用同一 JAR 的字段签名确认类型归属。缺少可靠依据时不会仅凭通配符推断平台类型。

找不到业务类型时不会套用默认 code/msg/data 等结构，会报告未解析类型。原始泛型未提供 T、Map 动态键或 Tree 动态字段等使用开放结构并提示；应先检查预览再同步。

方法扫描范围目前依赖行号；同一行写多个接口时请使用侧栏单接口右键操作。未知注解和运行时动态行为无法保证全部发现。

## 验证范围

自动化验证包括 SDK MockHost 的命令与权限流程、模型与引用回归、说明优先级、项目列表协议、侧栏 DOM 交互、JSON/YAML 等价、OpenAPI 标准校验、Clippy 和 WASM 组件构建。

DOM 测试不等于原生 WebView 的真实尺寸验证。用户已在 OpenIDEA / Apifox 中试用并反馈过功能，但具体平台、IDE 版本和服务端配置仍应自行核对。自动化测试不连接真实 Apifox，不使用任何个人令牌。

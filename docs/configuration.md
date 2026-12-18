# 配置与文档说明

[返回 README](../README.md)

## 同步配置

| 配置 | 含义 |
| --- | --- |
| 私有化 API 地址 | 留空使用公网 SaaS；私有化填写 HTTPS 根地址，可带路径前缀，使用独立的 `Apifox Private Access Token` |
| 访问令牌 / 私有化令牌 | 可在侧栏 **Apifox 设置** 直接写入或清除（只写不回显），也可在 **Settings → Plugins → Apifox Helper for OpenIDEA → Secrets** 管理 |
| 同步项目 | 从账号项目列表选择，或手动输入项目 ID |
| 接口目录 / 模型目录 ID | 留空为项目根目录 |
| 分支 / 模块 ID | 留空为主分支和默认模块 |
| 模块映射 | 按本地模块选择目标 Apifox 模块并设置上传路径前缀，见下文 |
| 已有文档处理 | AUTO_MERGE、OVERWRITE_EXISTING、KEEP_EXISTING、CREATE_NEW |
| 文档标题 | OpenAPI info.title |

项目选择器首次打开自动查询，后续复用当前页面的列表。刷新、搜索、取消不会更改目标；选中后仍需保存。切换到其他项目或服务器会清空关联目录、分支、模块 ID 和模块映射中的 Apifox 模块选择，同一项目保留原配置；模块映射的本地路径前缀描述本地服务路由，切换项目后保留。

查询失败时保留原 ID，可重试或手动填写。团队名称暂时无法加载时按团队 ID 显示并提示。接口目录和分支仍需手动填写；模块列表可点击「获取 Apifox 模块」在线拉取，失败时同样支持手动填写 ID。

## 模块映射与路径前缀

扫描后，**Apifox 设置** 的模块映射区只列出本次扫描中包含接口的本地模块。仅提供路径前缀的父目录不单独显示，子模块仍可继承前缀。点击 **保存项目配置** 时，未显示的模块映射也会保留。

- **目标 Apifox 模块**：点击 **获取 Apifox 模块** 从当前同步服务器和项目拉取模块列表供选择（自动标记默认模块），也可 **手动填写 ID**；留空跟随上方“模块 ID”（默认模块）。模块列表属于特定服务器与项目，切换后旧列表不再作为选项；已保存但不在列表中的 ID 仍会显示。
- **路径前缀**：上传时拼接到该模块接口路径前方，如前缀 `/shop` 使 `/users` 上传为 `/shop/users`。自动补前导斜杠、去尾部斜杠；拒绝空白、查询参数、片段、连续斜杠和模板占位符。若本地模块目录或根目录的 `.apifox-helper.properties` 已配置静态 `class.prefix.path`，输入框会以占位提示展示；侧栏填写非空前缀时优先覆盖 `.apifox-helper.properties`（不叠加）。前缀只影响上传到 Apifox 的路径，不改变本地预览、调试和导出。

配置模块映射或路径前缀后，上传按目标 Apifox 模块分批：映射到同一模块的本地模块合并为一批，每批只包含该批接口及其引用的数据模型，确认弹窗会列出分批计划与生效前缀。若同一批次内拼接前缀后出现相同 HTTP 方法和路径的冲突，会阻止上传并提示调整；未设置映射和前缀时保持单次上传。某批失败时会提示已完成的批次和失败批次，已上传的批次不会回滚。

## 调试设置

选中接口后打开 **调试 → 调试设置**。每次扫描从全项目基础配置（`application.yml`、`application.yaml`、`application.properties`）解析一次 `server.address` 和 `server.port`，所有自动模式的接口共用同一地址。切换接口或模块不会重新识别；配置变化后请重新扫描。不推测运行时 profile 和环境变量；未识别或存在冲突的地址、端口分别使用 `localhost`、`8080`，通配监听地址按本机访问。

选择 **手动填写** 可为当前模块保存前置 URL（含协议、端口，可带路径）；旧版非默认调试地址继续沿用。默认请求头按本地项目共享，接口显式默认值或示例优先。无需 Apifox 项目 ID 即可保存调试设置。

## 配置保存位置

配置由 OpenIDEA 的插件 storage 保存，键为 `config:<本地项目根目录>`。macOS 默认目录：

```text
~/Library/Application Support/ai.l0ng.openidea/plugins/.data/jhzhang.apifox-helper/storage/
```

文件名由宿主哈希生成。项目 ID、名称、目录、同步策略等配置与插件版本目录分离；同一插件 ID 的升级复用已有记录。不同根目录、工作树或移动后的项目使用独立配置，目前没有自动路径迁移。

页面渲染时直接回填保存值，重新打开配置面板时刷新；未保存输入不会被迟到回复覆盖。访问令牌由系统密钥库保存（可通过侧栏只写保存或在插件 Secrets 中管理），不在此目录的项目配置中。

## 扫描快照

完整扫描成功后，结果及扫描时间以 `scan-snapshot:<本地项目根目录>` 为键保存到同一宿主 storage，包含接口定义、关联模型 `components.schemas`、解析错误和结构提示（省略重复的 `document.paths`，也不包含原始源码、访问令牌或调试响应）。插件升级复用快照，根目录变化或不同工作树使用独立记录。

重新打开工程会恢复上次结果，显示本地时间并标明“缓存快照，源码可能已变化”。缓存仅供预览；右键上传时重新读取当前项目的源码和未保存缓冲区，校验接口标识及解析错误后才允许确认上传。已删除、改名或有解析错误的接口不会直接按缓存上传。

每个项目仅保留最后一次完整快照，局部导出不会替换它。快照上限为 6 MiB；宿主 storage 总量上限为 64 MiB。超大扫描结果在发往侧栏时会自动分片传输，避免触发宿主 8 MiB 单条消息上限。保存失败时本次扫描结果仍可查看，并显示“未持久化”，原有快照保留。损坏或格式不兼容的快照显示恢复提示，可以通过重新扫描覆盖。

## 注解说明优先级

说明先去除首尾空白，空字符串和仅换行的值继续回退。模型、字段、请求体和响应说明分别取值，不互相覆盖。校验注解的 message 不替代字段说明。

| 内容 | 从高到低 |
| --- | --- |
| 模型说明 | Schema.description → ApiModel.description → 类 Javadoc |
| 模型标题 | Schema.title → ApiModel.value → 可读模型名；组件 ID 不随标题更改 |
| 字段说明 | Schema.description → ApiModelProperty.value → ApiModelProperty.notes → 字段 Javadoc |
| 接口名称 | Operation.summary → ApiOperation.value → 方法 Javadoc 首行 → 方法名 |
| 接口详细说明 | Operation.description → ApiOperation.notes → 方法 Javadoc 正文 |
| Controller 分组 | Tag.name → Api.tags 首个非空项 → Api.value → 类 Javadoc 首行 → 类名 |
| 参数说明 | 参数上的 Parameter.description → 按名称匹配的方法级 Parameter / Parameters / Operation.parameters → ApiParam.value → Schema.description → @param |
| 请求体说明 | 参数上的 Swagger RequestBody.description → 方法上的 Swagger RequestBody.description → Operation.requestBody.description → 参数说明规则 |
| 响应说明 | 按状态码匹配 ApiResponse.description 或旧版 ApiResponse.message；方法级先于类级，同一位置新版先于旧版；默认成功响应再回退到 @return / “成功” |

支持重复 ApiResponse、ApiResponses 容器、Operation.responses / requestBody / parameters 中的嵌套注解；Javadoc 的 @param / @return 支持多行。

Spring 与 Swagger 的同名 RequestBody 按全名、显式 import 或对应通配 import 区分。Swagger 的说明注解不改变 Spring 的绑定方式或 required 默认值。未求值的说明常量与表达式不覆盖 Javadoc。

本版本读取上述说明、标题与响应状态码，尚不使用注解 content/schema/implementation/ref 替换源码类型结构，也不解析远程引用。其他显式响应没有说明时使用“响应”，不为错误响应推测数据结构。

## 模型名称与顺序

- 普通模型使用简单类名，如 User、Address；泛型实例使用 ResultUser、ResultListUser。
- 内部按完整类型签名区分；不同包或泛型的简称发生冲突时使用固定签名后缀，避免覆盖。
- 嵌套对象、集合元素和循环引用使用 $ref。
- 父类字段先于当前类字段，其余按源码顺序导出，并生成 x-apifox-orders。
- 旧版编码模型名不会自动从 Apifox 删除。确认无引用后可手动清理旧模型。

## 模块名称与基础配置路由

### 模块名识别

模块名按所属目录的构建文件依次解析：

1. Maven：`pom.xml` 中的 `<artifactId>`。
2. Gradle：模块目录的 `build.gradle.kts` / `build.gradle`（或根目录 `settings.gradle.kts` / `settings.gradle`）中的 `rootProject.name` 或 `archivesBaseName`。
3. 找不到或未解析时回退为模块目录名。

### 动态路由解析

`${key}` 从不带环境后缀的 application.yml、application.yaml、application.properties 中解析，支持嵌套键、YAML 多文档、默认值与递归引用。带 profile 激活条件的 YAML 文档和测试资源不参与。

例如：

```yaml
sse:
  path: /resource/sse
```

`${sse.path}/close` 会生成 `/resource/sse/close`。多个基础文件值冲突、循环引用、缺少配置或残留动态值会报告阻断错误。

这不是完整 Spring 配置绑定：不会读取进程环境、远端配置或推测运行时 profile，基础配置不代表实际部署的最终值。

## 旧规则

有限兼容根目录及各子模块目录下的 `.apifox-helper.properties`（子模块配置就近覆盖根目录）：

```properties
param.ignore=@org.springframework.web.bind.annotation.RequestAttribute
field.ignore=@example.InternalField
method.ignore=@example.InternalApi
class.prefix.path=/shop
```

只解释上述注解忽略规则以及静态字面量形式的 `class.prefix.path`（上传时拼接到对应模块接口路径前方，侧栏同名模块的自定义前缀优先覆盖），不执行 Groovy / JavaScript、`${...}` 或 `@注解#属性` 等表达式；其他规则给出提示。RequestAttribute 等常见服务端参数已有内置忽略处理。

## 项目列表查询协议

项目查询、团队查询、模块查询和 OpenAPI 导入使用同一个同步服务器，默认 `https://api.apifox.com`。私有化实例需支持对应接口；列表不可用时可手填 ID。查询协议依据官方 ApifoxHelper 2.1.2-262 安装包的资源配置，以及 VerifyRequest 的 javap 字节码反汇编核对，**不是原始源码**：

- GET /api/v1/user-projects；响应 data 数组含 id、name、teamId、type（请求头 `X-Apifox-Version: 2024-03-28`，`Authorization` 使用宿主令牌占位符；仅提供 HTTP 类型项目）。
- GET /api/v1/user-teams?locale=zh-CN；响应 data 数组含 id、name（同上请求头）。
- GET /api/v1/projects/{projectId}/modules；响应 data 数组含 id、name、type（`type == "DEFAULT"` 表示默认模块；请求头 `Authorization` 使用宿主令牌占位符，另带 `X-Project-Id: {projectId}`、`X-Client-Version: 2.7.17`）。

这些查询接口未列入当前公开开放 API 文档，作为官方插件兼容协议接入，可能随服务变化。结构不匹配或查询失败时保留原配置并提示手动填写。文档导入使用公开的 [OpenAPI 导入 API](https://apifox-openapi.apifox.cn/api-173409873)。

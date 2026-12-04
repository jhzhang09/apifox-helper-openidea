# 发布协作约定

- 用户要求正式发版或更新社区市场时，统一遵循 [docs/releasing.md](docs/releasing.md)，以当前官方规则和项目脚本核对流程。
- 正式包直接使用对应提交的公开 CI 组件，复用原发布者身份和签名密钥，公开构建来源并校验下载附件。
- 已上架插件的后续正式更新使用新版本和新的社区注册表更新 PR；尚未合并的同一发布申请继续更新原分支，首次收录 PR 合并后不再用于发布后续版本。
- 用户已授权“发布新版并更新市场”时，连续完成手册中的可执行步骤并报告外部审核状态，不逐步重复确认。仅要求改代码、改文档或打本地包时，不自行提交、推送或发布。
- 保留无关改动；不提交密钥、原始 IDEA 安装包、真实项目源码/导出或被忽略的本地回归入口。

## Review guidelines

- 重点检查逻辑错误、安全漏洞、性能问题及向后兼容性，不报告纯粹的代码风格或个人偏好问题。
- 只报告具有实际影响且可操作的问题，给出具体代码位置、触发条件与修复建议。
- 检查边界条件、异常处理，以及核心修复是否配有不依赖本地个人项目的最小回归测试。
- 源码与模型解析（`src/source.rs`、`src/schema.rs`、`src/openapi.rs`、`src/documentation.rs`）：核查 Java/Kotlin 双语言兼容、泛型与递归模型防死循环、以及方法行号/范围变更对 `line_markers`、`endpoints` 跳转和光标命令（`export-method`、`upload-method`、`open-panel`）的联动影响。
- 外部依赖与字节码解析（`src/external.rs`、`src/classfile.rs`、`src/project.rs`）：核查多模块 Maven/Gradle 版本覆盖逻辑，以及可选权限（`~/.m2`、`~/.gradle`、`mvn`、`javap`）缺失或失败时的安全降级。
- 宿主交互与侧栏（`src/plugin.rs`、`src/panel.html`、`src/snapshot.rs`、`src/apifox.rs`）：核查多项目隔离（配置、快照、上传目标）、大项目 8 MiB 消息分片传输、未保存缓冲与侧栏关闭重开状态、`panel.html` 渲染源码/接口内容时的 XSS 风险，以及公共/私有化令牌（`apifox_token` / `apifox_private_token`）不泄露、不跨域名误发。
- 权限、合规与仓库边界：核查 `plugin.toml` 权限/Secrets 变更是否遵循最小权限并同步说明，`Cargo.toml`/`Cargo.lock` 依赖变动是否需更新第三方许可声明，以及是否误提交密钥、令牌或真实业务源码；普通功能 PR 不要求提交本地编译的 `dist/plugin.wasm` 或修改版本号。

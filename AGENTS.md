# QuietShift 开发与发布规范（AGENTS）

本仓库采用 **SemVer 2.0.0**（`MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`，如 `0.1.0+4`）管理版本号、安装包、便携包与模块热更新，并由 GitHub Actions 在提交/合入 `main` 时自动构建发布。

## 大模型必须自主判断每次提交的发布等级

在后续所有开发任务中，**AI 编码助手 / 大模型必须在每次提交或生成 PR 说明前，主动评估代码改动的影响范围并决定发布等级**，不得忽略或留空：

| 发布等级 | 适用改动范围 | 必须采取的标记方式（满足其一） |
|---|---|---|
| **Major (`X.0.0`)** | 破坏性变更：变更签名清单协议（`PROTOCOL_VERSION`）；破坏固定入口（`QuietShift.exe` / `qs.exe`）、命名管道 RPC、MCP 接口、`settings.json`、`versions.json` 向后兼容性；移除已有公开行为 | 提交标题带 `!:`（如 `feat!:`、`refactor!:`），或在提交正文写 `BREAKING CHANGE: <说明>`；或添加 `[major]` / PR 标签 `release:major` |
| **Minor (`x.Y.0`)** | 向后兼容的新增能力：新增调度策略/场景能力、UI 功能、CLI 子命令、MCP 能力、安装器/分发方式或更新源格式支持 | 提交标题使用 `feat:` 或 `feat(scope):`；或提交信息含 `[minor]` / PR 标签 `release:minor` |
| **Patch (`x.y.Z`)** | 向后兼容的修复与调优：Bug 修复、性能或稳定性优化、`assets/agents.json` 规则更新、UI 细节调整、安全加固 | 提交标题使用 `fix:`、`perf:`、`refactor:`，或含 `[patch]` / PR 标签 `release:patch`（CI 默认回退等级） |
| **Skip（不发布）** | **严格仅限**文档（`.md`）、注释、测试或纯开发辅助文件，不改变任何发布二进制或内置规则 | **必须**在提交信息中包含 `[skip release]` 或为 PR 打上 `release:skip` 标签 |

### 工作流判断优先级与注意事项

1. **避免误发布**：合入 `main` 后若没有任何跳过信号，`.github/workflows/release.yml` 默认至少执行一次 `patch` 发布。因此纯文档、注释或仅测试改动**必须**显式附加 `[skip release]` 或 `release:skip`。
2. **解析优先级**：`workflow_dispatch` 手动指定 > `release:skip` / `[skip release]` > 手动调高 `Cargo.toml` 版本号 > PR 标签（`release:major` / `release:minor` / `release:patch`）与提交指令（`[major]` / `[minor]` / `[patch]`）> Conventional Commits（`!:` / `BREAKING CHANGE:` > `feat:`）> 默认 `patch`。
3. **多提交 PR / Squash Merge**：CI 会扫描自上一个 `v*` Tag 以来的全部提交及关联 PR 标签并取最高等级。使用 Squash Merge 时，务必确保最终合并提交标题与 PR 标签准确反映本次合并的最高等级。
4. **不要随意修改 `Cargo.toml` 版本号**：日常提交保持 `Cargo.toml` 中 `[workspace.package].version` 不变，由发布工作流根据上述信号计算目标 `x.y.z[-pre]`，并使用 Release 工作流的自增运行序号 `${{ github.run_number }}` 作为 `+build`（记录在附注 Tag `v<x.y.z>` 的说明 `QuietShift <x.y.z+build>` 及 Release 说明中，便于与工作流运行 1 对 1 定位；本地离线调用 `scripts/version.py resolve` 未传入 `--build-number` 时回退为 `last_build + 1`）。仅在刻意手动钉住某个更高版本时才直接修改 `Cargo.toml`。
5. **交互与汇报习惯**：在向用户总结改动时，应明确说明建议的提交类型/发布等级（例如：`建议发布等级：minor（feat: ...）` 或 `建议发布等级：skip（[skip release]）`）。

## 关键工程护栏

- **SemVer 优先级比较**：判断版本“是否更新”必须使用 `qs_common::is_newer`、`qs_common::max_precedence` 或 `qs_feed::is_newer_version`（底层调用 `semver::Version::cmp_precedence`）。禁止直接用 `<`、`>`、`<=`、`>=` 或 `.max()` 比较 `Version`，因为 `+build` 元数据按 SemVer 2.0.0 规范不参与优先级排序。
- **签名与密钥安全**：禁止将 `private/publisher.key` 或任何私钥提交到 Git 仓库、便携包、安装器、工作流日志或任务输出中。GitHub Actions 仅通过仓库 Secret `QS_PUBLISHER_KEY` 在临时目录使用并在结束时清理。
- **产物命名**：Git Tag 使用 `v<x.y.z[-pre]>`（不含 `+build`），安装包/便携包等 GitHub Release 文件名使用 `+` 替换为 `.` 的形式（如 `QuietShift-win64-v0.1.0.4-setup.exe`），内部清单、目录和 UI 保留规范 SemVer `0.1.0+4`。
- **提交前本地验证**：
  ```powershell
  cargo fmt --all -- --check
  cargo build --release --workspace --locked -j 4
  cargo test --release --workspace --locked
  cargo clippy --release --workspace --all-targets --all-features --locked -- -D warnings
  python scripts/version.py self-test
  ```
- **第三方许可同步**：若增减或升级 Rust 依赖，须运行 `python scripts/notices.py` 同步更新 `THIRD-PARTY-NOTICES.txt`。
- **本机状态清理**：测试完成后不要在后台残留运行中的 `QuietShift.exe` / `runtime.exe`，也不要改变宿主机 Windows 活动电源计划。

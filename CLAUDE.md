# CLAUDE.md

请遵循仓库根目录 [AGENTS.md](AGENTS.md) 中的全部开发、验证与发布规范。

特别要求：
- 每次准备提交或创建 PR 前，**必须根据代码改动自主评估并明确 SemVer 发布等级**：
  - 破坏性变更 → `type!:` / `BREAKING CHANGE:` / `release:major` / `[major]`
  - 向后兼容新特性 → `feat:` / `release:minor` / `[minor]`
  - 向后兼容修复或规则更新 → `fix:` / `perf:` / `refactor:` / `release:patch` / `[patch]`
  - 仅文档/注释/测试/CI 辅助文件（不改产物） → **必须**添加 `[skip release]` 或 PR 标签 `release:skip`，避免合入 `main` 后默认触发 `patch` 发布。
- 版本优先级比较统一使用 `qs_common::is_newer` / `qs_feed::is_newer_version`（`cmp_precedence`），切勿直接比较 `semver::Version`。

## 变更说明

<!-- 简要说明本次改动内容与验证结果 -->

## 发布等级（AI 与开发者必填）

合并到 `main` 时，GitHub Actions 会自动判断 SemVer 递增等级。请确保至少通过以下方式之一明确发布等级：

- [ ] `release:major` / 提交含 `!:` 或 `BREAKING CHANGE:` — 破坏性变更（协议、配置/状态格式、固定入口或外部接口不兼容）
- [ ] `release:minor` / 提交为 `feat:` — 向后兼容的新增功能或分发能力
- [ ] `release:patch` / 提交为 `fix:`、`perf:`、`refactor:` — 向后兼容的修复、优化或内置规则更新
- [ ] `release:skip` / 提交含 `[skip release]` — 仅文档、注释、测试或 CI 调整，不发布新版本

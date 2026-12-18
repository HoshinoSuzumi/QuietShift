# 构建、试验与发布

适用于 Windows 11 x64。测试过的工具链为 Rust 1.98.1 的 x86_64-pc-windows-msvc 目标、Visual Studio 18 Build Tools、Windows SDK 10.0.26100、Python 3.15。Cargo.lock 固定 Rust 依赖。程序运行无需 Python。

## 本地构建

在工作区运行以下 PowerShell 命令。已包含托盘图标和原生资源。只有在替换原始标志时才需要使用 uv run --with resvg-py --with pillow python scripts/icon.py 重建图标。

```powershell
cargo build --release --workspace --locked -j 4
cargo test --release --workspace --locked
cargo clippy --release --workspace --all-targets --all-features --locked -- -D warnings
python scripts/notices.py
python scripts/package.py --output build/local --key build/local.key
```

新建独立发布目录时使用新的输出路径。不要向含有用户状态的安装目录重新打包。构建产物包括固定启动器 `QuietShift.exe`、命令行入口 `qs.exe`、独立的 `runtime.exe`、`panel.exe` 和 `bridge.exe`。安装目录使用 `versions/<semver>`（如 `versions/0.1.0+4`）组织组件，`state/versions.json` 保存当前、前一和最高已处理 SemVer 版本。PE 固定版本号写入四段 `major.minor.patch.build`（如 `0.1.0.4`），字符串版本保留完整 SemVer（`0.1.0+4`）。首次运行要使用打包后的完整目录或安装包。

## 打包安装版与便携版

`scripts/package.py` 会基于 [packaging/QuietShift.iss](packaging/QuietShift.iss) 与 [scripts/version.py](scripts/version.py) 一次性产出：

- **便携版**：`QuietShift-win64-v<artifact_ver>-portable.zip`（文件名将 `+` 替换为 `.`，如 `0.1.0.4`）
- **安装版**：`QuietShift-win64-v<artifact_ver>-setup.exe`（需本机安装 Inno Setup 6 的 `ISCC.exe`；当前用户目录 `%LocalAppData%\Programs\QuietShift`，免 UAC，升级自动退出旧进程并保留 `state\settings.json`，安装后调用 `qs.exe activate <semver>` 校验激活）
- **模块热更新包与直链资产**：`QuietShift-win64-v<artifact_ver>-channel.zip`（完整 `channel/` 树），以及 `release-assets/` 下的 `latest.json`、`blob-<sha256>`（`runtime.exe`、`panel.exe`、`agents.json`、`bridge.exe` 内容寻址模块）和 `SHA256SUMS.txt`

常用打包参数：

```powershell
# 同时构建便携包、channel 包与安装版（若无 ISCC.exe 则跳过安装版并提示；加 --require-installer 则强制失败）
python scripts/package.py --output build/local --key build/local.key --default-feed "https://github.com/HoshinoSuzumi/QuietShift/releases/latest/download"
```

## 复现验证

- lab/compare.rs 以相同事件回放 A 和 B。A 是有意保留的落选版本，扩展边界测试会返回非零。B 在 lab/neon/engine.rs，也是产品实际引用的模块。单独运行 B 的 20 项测试可覆盖更深的进程树。
- scripts/e2e.py 会在 build 下生成独立签名测试包与自有进程，短时切换 Windows 真实电源计划，然后还原。请在无游戏和重要性能任务时运行。--extended 另测自动计算加速与核心崩溃恢复。--background 需要真实桌面已空闲至少 1 分钟，会等候自动更新。默认测试不要求 UAC。
- 面板的离屏测试通过 Slint 软件渲染器注入鼠标事件并比较刷新前后像素。设置环境变量 `$env:QS_UI_DIR = Join-Path $PWD 'build/ui-r3'` 后运行 `cargo test --release --locked -p qs-panel --features qa`，可以用合成数据输出深浅色、最小尺寸的各页截图。原生面板的 `QS_CAPTURE` 仅在启用 qa 特性时读取。常规发布不启用该特性。

```powershell
rustc --edition=2024 -O --cfg neon lab/compare.rs -o build/neon.exe
.\build\neon.exe
rustc --edition=2024 --test -O lab/neon/tests.rs -o build/enginetest.exe
.\build\enginetest.exe
python scripts/e2e.py --extended
```

## 发布下一个版本（SemVer 2.0.0 & GitHub Actions）

交付目录 `dist/channel` 是签名本地源。打开 `dist/QuietShift` 中的程序，在没有旧配置时它会自动发现相邻的 `channel` 目录（或安装目录的 `default-feed.txt`）。版本号遵循 SemVer 2.0.0（如 `0.1.0+4`）：`x.y.z[-pre]` 必须严格高于已经发布或被拒绝的最高版本（仅 `+build` 递增不会触发客户端升级）。保留密钥的离线备份，避免随项目、源代码包、Agent 对话、日志或更新目录分发。

```powershell
cargo build --release --workspace --locked -j 4
python scripts/package.py --feed-only --version 0.1.1+5 --output dist --key private/publisher.key
```

### GitHub Actions 自动构建与发布

仓库包含 [.github/workflows/ci.yml](.github/workflows/ci.yml)（PR 校验 + 安装版/便携版冒烟打包）与 [.github/workflows/release.yml](.github/workflows/release.yml)（`main` 提交/合并自动发布，支持 `workflow_dispatch` 手动触发与 `dry_run`）：

1. 在 GitHub 仓库 Settings → Secrets and variables → Actions 中配置 `QS_PUBLISHER_KEY`（填入 `private/publisher.key` 原文或 Base64）。
2. 自动判断递增等级优先级（详见 [AGENTS.md](AGENTS.md) 与 [scripts/version.py](scripts/version.py)）：
   - `workflow_dispatch` 手动指定的 `version` / `bump`
   - 跳过标记：PR 标签 `release:skip` 或提交信息 `[skip release]`
   - 若手动调高了 `Cargo.toml` 的 `[workspace.package].version` 则直接采用
   - PR 标签（`release:major` / `release:minor` / `release:patch`）与提交指令（`[major]` / `[minor]` / `[patch]`）
   - Conventional Commits：`!:` 或 `BREAKING CHANGE:` → `major`；`feat:` → `minor`；其余 → `patch`（默认回退 `patch`）
   - `+build` 构建号：Release 工作流默认使用 GitHub Actions 自增运行序号 `${{ github.run_number }}`（可通过 Release 说明中的 Workflow Run 链接直接定位到对应构建；本地不传 `--build-number` 调用 `scripts/version.py resolve` 时回退为 `last_build + 1`）
3. AI 编码助手在后续开发提交前须遵循 [AGENTS.md](AGENTS.md) 自主评估并标记本次改动的发布等级（或显式标记 `[skip release]`）。

发布脚本会把四个组件放进一个签名清单（Protocol v2），每个文件按 SHA-256 单独寻址。校验组件时要求名称、长度、哈希、SemVer 版本与协议全部一致。`qs-feed` 同时兼容传统的 `blobs/<sha256>` 分层源与 GitHub Releases 扁平直链资产（`latest.json` + `blob-<sha256>`）。发布者工具支持可选的 `--ttl-secs` 有效期，详见 [crates/feed/README.md](crates/feed/README.md)。发布目录及本机的 `state/versions.json` 和 `publisher.pub` 需要受当前用户权限保护。

后台检查不会自动把未经签名的可执行文件加入运行目录。热更新范围是四个签名组件。固定启动器、签名公钥、命令行入口和技能文件需要另外维护。为保留手动回退和旧 MCP 会话，旧目录不会由启动器立即清理。运行期间避免外部工具移动版本文件。

## 发行时的第三方署名

R2 已移除面板中的 Slint 徽标，第三方许可全文仍随包保留。若按 Slint Royalty-free 2.0 分发，需依照随附许可第 2 条，在可公开访问的网页显著展示官方署名徽标，例如软件的下载页。仅保留本地许可文本不能代替网页署名。也可选择适合分发方式的其他授权。本地构建和签名脚本不会发布网页或上传任何文件。

# QuietShift 的 Agent 接入

**先运行 QuietShift，再配置 Agent 客户端。** 无需开放端口。每个客户端会话使用一个 stdio 桥接进程。通过当前用户和会话的本地命名管道与核心通信。客户端无需管理员权限。

## 配置

在「设置与更新 → Agent 接入」选择「复制 JSON 配置」或「复制 Codex TOML」。复制内容会包含本机实际路径。合并到客户端现有配置，保留其他服务器。软件移动后重新复制路径。T3 Code 可在 MCP 设置中指定命令为完整路径的 qs.exe，唯一参数为 --mcp。

通用 JSON 示例使用假定的安装目录。

```json
{
  "mcpServers": {
    "quietshift": {
      "command": "C:/Apps/QuietShift/qs.exe",
      "args": ["--mcp"]
    }
  }
}
```

Codex TOML 示例使用同一目录。

```toml
[mcp_servers.quietshift]
command = "C:/Apps/QuietShift/qs.exe"
args = ["--mcp"]
```

## Skill

在面板里打开技能目录，将其中的 quietshift 文件夹完整复制到目标用户的技能目录。例如 Codex 默认使用 %USERPROFILE%\.codex\skills\quietshift，Claude Code 使用 %USERPROFILE%\.claude\skills\quietshift。重新加载客户端。只复制 skill 无法连接本机核心，还需要配置上述 MCP 服务。

## 工具

| 调用 | 用途 |
|---|---|
| `quietshift_status({})` | 读取场景、控制方式、是否识别调用方、是否允许申请以及剩余时长。 |
| `quietshift_request({"seconds":180})` | 为调用方申请临时正常优先级，挂机时允许短时切换整机电源策略，接受 30 至 900 秒的整数。重复调用不会延长未过期申请。 |
| `quietshift_release({})` | 完成、失败或取消时主动释放。断开连接会尝试释放，核心会清理过期授权。 |

返回值中的 granted 表示实际获得授权，permitted 表示当前可申请。只观察、已暂停、游戏优先、专注工作、未识别控制器或用户关闭授权时都会拒绝。没有设置任意 PID、提高到高优先级、关掉游戏或执行命令的接口。

如果客户端统一通过共享服务拉起 MCP，进程树中可能只剩下服务或编辑器，此时 recognized 为 false。优先让专用 Agent 控制器直接启动桥接。避免将共享编辑器、终端或通用解释器标为可信入口。

示例请求可以写成「用 QuietShift 检查当前状态。如果允许，申请 180 秒性能完成本地编译，完成后立即释放。被拒绝时按现有策略继续。」

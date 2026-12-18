---
name: quietshift
description: Use QuietShift on Windows to check foreground scheduling, request temporary normal CPU scheduling for a local build, test run or render, and release it. Use when an identified coding Agent is about to do substantial CPU work or the user asks about QuietShift. Skip for remote inference, downloads, routine edits and unrelated software.
---

# QuietShift

Use the configured local MCP server. Check `quietshift_status` once before CPU-heavy work. If the user only asked about the current policy, report the result and stop.

When automatic control is enabled, the caller is recognized and a local build would benefit, call `quietshift_request` with `seconds` between 30 and 900. Start with 180 for a typical build. A grant restores normal scheduling for the recognized Agent and can briefly enable more CPU performance while away. The foreground and games retain precedence. Run only the work the user requested.

Respect a refusal, observation mode, a paused scheduler or a missing server. Continue the task under the existing policy. Do not repeatedly renew, change the power plan, set process priorities or request elevated access to bypass a refusal.

Release a granted request with `quietshift_release` from the same MCP session when the CPU-intensive step ends, including on failure or cancellation. Leave the short expiry as a fallback if the client disconnects. Never send PIDs, project names, commands or secrets to these tools.

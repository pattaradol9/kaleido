# MCP access

Kaleido can serve MCP clients over stdio with `kaleido mcp`. `kaleido mcp --demo` uses an offline cluster; it cannot connect to real clusters or the running app. Preferences → MCP groups client setup under Access methods, cluster and namespace access under Permissions, tool switches under Capabilities, and the call log under Activity. A missing policy permits no real clusters; malformed or unreadable policy files fail closed. Policy changes are read on each call. The policy is stored as `mcp.json` in Kaleido's configuration directory.

Namespace restrictions require an explicit allowed namespace. Requests for cluster-scoped data, Istio status, and traffic from a restricted cluster are denied, because they cannot safely be scoped to a namespace. Individual tools can be disabled in Preferences; disabled tools disappear from `tools/list` and calls are rejected. Secret data and authorization/cookie headers are masked unless secret revelation is enabled. Helm values, manifests, traffic bodies, logs, and other fields can contain secrets and are not reliably redacted. Responses are limited in size and list results indicate truncation.

`kaleido mcp --http` starts a separate server on an ephemeral `127.0.0.1` port. Its URL and bearer token are written to the private `mcp-http.json` in the configuration directory and can be copied from Preferences. Requests with an Origin header or an unexpected Host are rejected. The file can remain after an unclean exit; its last reported URL does not prove the server is still running. Keep the token private.

Traffic and opening an object require the Kaleido app and the relevant connected cluster. The app starts a separate loopback bridge and writes its token and port to the private `mcp-bridge.json`. It checks the token, Host, Origin and current policy; the MCP process checks policy again after the bridge response. Traffic reads only the existing capture and never starts one. Bridge details can also remain after a crash.

Read-only is the default. Read and change allows scaling and restarting supported workloads and applying or patching namespaced resources. Full additionally allows cluster-scoped apply/patch, namespaced deletion, node cordon/uncordon/drain, pod exec and port forwarding. Cluster-scoped operations require unrestricted cluster access. Each request opens a confirmation dialog that identifies the cluster, kind, namespace, name, and operation. Approval applies only to that request. Kaleido checks the policy again immediately before dispatch, performs the change in the app process, and cancels pending tasks when the app closes. A Kubernetes request already received by the API server may still complete after a disconnect. Closing the app, refusing the dialog, an expired request, or changing permissions prevents an unstarted operation.

Each call appends time, tool, cluster ID, success and duration to `mcp-calls.jsonl`; request contents are not included. The private file is capped at 5 MiB and cleared when the next record would exceed that limit. Preferences displays the most recent records.

## Source map

- [MCP server, permissions and transports](../src/mcp/)
- [Application bridge and confirmation](../src/app.rs)
- [Traffic capture and query](../src/ui/network.rs)
- [Preferences](../src/ui/prefs.rs)


## Client installation

Access methods provides a searchable list of supported client configurations. Install writes user configuration for Claude Code, Cursor, VS Code, Codex, Windsurf, Gemini CLI, Qwen Code, GitHub Copilot CLI, Kiro, JetBrains Junie, LM Studio, Zed, Kilo Code, Google Antigravity, Claude Desktop and OpenCode v1 or v2. Claude Code uses its CLI; Codex and Copilot honor `CODEX_HOME` and `COPILOT_HOME`. VS Code targets the default user profile. Antigravity targets the current 2.0 user configuration.

Continue, Cline and Roo Code have copyable configurations for manual setup. OpenCode versions use different layouts; choose the matching version. Continue's copied JSON belongs in a file inside the workspace `.continue/mcpServers/` directory. An existing Kaleido entry is never replaced. JSON files must be valid JSON without comments, including Zed, Kilo and OpenCode settings; if a file uses JSONC, installation reports an error and leaves it unchanged. Copy remains available for project settings or custom profiles.

The client registry follows the published configuration formats for [Gemini CLI](https://geminicli.com/docs/tools/mcp-server/), [Qwen Code](https://github.com/QwenLM/qwen-code-docs/blob/main/website/content/en/developers/tools/mcp-server.md), [GitHub Copilot CLI](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers), [Kiro](https://kiro.dev/docs/mcp/configuration/), [Junie](https://junie.jetbrains.com/docs/junie-cli-mcp-configuration.html), [LM Studio](https://lmstudio.ai/blog/lmstudio-v0.3.17), [Zed](https://zed.dev/docs/ai/mcp), [Kilo](https://kilo.ai/docs/automate/mcp/using-in-cli), [Antigravity](https://codelabs.developers.google.com/getting-started-google-antigravity), [OpenCode v2](https://opencode.ai/docs/mcp-servers), [Continue](https://docs.continue.dev/customize/deep-dives/mcp) and [Roo Code](https://roocodeinc.github.io/Roo-Code/features/mcp/using-mcp-in-roo/). Client versions and non-default configuration locations may require manual setup.

## Additional tools

- Tools that take a kind accept the discovery key (`Deployment.apps`), the kind alone (`Deployment`) or its plural (`deployments`), in any case; without a group the core group wins a tie. `kaleido_list_kinds` searches keys and plurals with `query`. Every tool carries MCP read-only or destructive hints so clients can auto-approve reads.
- `kaleido_list_resources` fills Pod and Node usage columns with one metrics-server reading per call; `kaleido_get_metrics` returns millicores and bytes, highest CPU first. `kaleido_get_events` returns type, reason, message, object, count and time, warnings first and then newest; without a namespace it covers the whole cluster when access is unrestricted.

- `kaleido_apply_resource` uses server-side apply with field manager `kaleido-mcp` and no forced conflict takeover; `kaleido_patch_resource` uses JSON merge patch. Both dry-run before changing a resource and show the full payload before approval.
- `kaleido_restart_resource` restarts a Deployment, StatefulSet or DaemonSet. Node drain cordons first, then evicts pods while skipping DaemonSet and mirror pods; an error or interruption can leave the node cordoned and only partially drained.
- `kaleido_get_pod_logs` fetches bounded logs for pods selected by labels, with either a relative or RFC3339 time filter. Log contents can include secrets.
- `kaleido_can_i` checks the connected identity using SelfSubjectAccessReview; the result is Kubernetes authorization, which is separate from Kaleido's own MCP policy.
- `kaleido_get_node_usage` reads kubelet summary disk, network and pod volume statistics, including PVC references when supplied by the kubelet. Availability varies by Kubernetes distribution and volume driver. It requires `nodes/proxy`, a powerful Kubernetes permission; Kaleido does not grant it. Network counters are cumulative.
- `kaleido_watch_resources` is a bounded long poll, not a continuously open MCP stream. Repeat using its returned resource version; Kubernetes may require a fresh list if that version expires. Secret data follows the reveal-secrets policy.
- `kaleido_exec_pod` is non-interactive, with a 30-second command timeout and bounded output; the command may continue remotely if the connection is interrupted. `kaleido_port_forward` binds only to localhost and stays active in the running app until paused on its Port Forwarding page, its permission is revoked, the cluster disconnects, or the app closes. Paused forwards keep their configuration for resuming later; delete them from that page to remove the configuration. Both require Full mode and a separate confirmation.

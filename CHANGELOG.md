# Changelog

## 0.0.1-beta.13 — 2026-12-31

### Added
- StatefulSet drawers have a Logs button that reads all the set's pods together, with the same pod and container filters as Deployment logs.
- Dragging a highlight to the edge of an unwrapped log scrolls it along.

### Changed
- The smart form is wider, lists resource kinds in a grouped side column and arranges its fields in titled cards beside the YAML.
- Workloads > Overview has new summary cards that fill the page and open their list on a click, and shows event types as coloured labels with a warning count.
- The namespace picker and the search field in the cluster top bar are the same width.
- Deployment logs, the details drawer, the YAML tab and saving logs do less work, so they stay responsive in large clusters.

### Removed
- The client search field in Preferences > MCP.

## 0.0.1-beta.12 — 2026-12-24

### Added
- Pod drawer header includes an icon button to jump directly to its owning Deployment drawer (resolved directly or through its ReplicaSet).
- Horizontal Pod Autoscalers list shows a `Metrics` column directly after `Namespace` with current and target values.
- Horizontal Pod Autoscaler drawer displays a summary card (replicas, min/max pods, linked target), `Metrics`, and an `Advisor` section with min-pod standby recommendations and notes.
- Deployment logs include equal-width multi-select checkbox dropdowns to filter by one or more pods and containers.
- Traffic web view includes a Pause/Resume control that freezes updates and queues incoming exchanges until resumed.

### Changed
- Traffic web view replaces the `Node` column with `User-Agent`, adds the Kaleido logo to the header, refreshes component styling, and aligns main content margins evenly with the header. Upgrade existing agents to 0.0.1-beta.4 to get the updated web view.

## 0.0.1-beta.11 — 2026-12-23

### Added
- Traffic shows the source IP address for each request.
- Open web displays live traffic in a browser. Kaleido forwards the web port to localhost when capture starts. Upgrade existing agents to 0.0.1-beta.3 to enable this view.
- In the browser, filter requests, explore connections on the workload map and export raw traffic records.

### Changed
- Traffic aligns filter fields and actions, wraps controls on smaller windows and leaves more room for requests.

## 0.0.1-beta.10 — 2026-12-22

Updating from 0.0.1-beta.9 or earlier still takes one manual install. From this version on, Kaleido updates itself.

### Added
- Kaleido installs a newer release by itself on macOS, Linux and Windows, without opening an installer; the new version runs from the next start. An install owned by root still asks for a password, and a Windows MSI install or another read-only one still only downloads the update.
- Preferences > About: "Install updates automatically", on by default.
- Logs: Ctrl/Cmd+F searches right away in both Filter and Search modes, starting from the highlighted text if there is one.

### Changed
- Terminals and log tabs that aren't on screen no longer redraw the window, and Kaleido wakes less often while hidden in the tray.

### Fixed
- A chat tool summary in Thai, or typing Thai or emoji in the YAML editor with Find open, no longer crashes the app.
- A log line with no end no longer grows without limit; lines are cut at 1 MiB.
- Logs with Wrap and Follow both on no longer scroll past the end into blank space, and a highlight stays on its line when new lines arrive.

### Security
- Releases are signed, and Kaleido installs one by itself only when the signature of its version and files checks out.
- A new version has to pass a self-check before it replaces the running one. If it then fails to start twice, the third start puts the previous version back and doesn't install that release again unasked.

## 0.0.1-beta.9 — 2026-12-21

### Added
- YAML editor find/replace popup, icon toolbar, and side-by-side diff view in the dock.

### Changed
- Aligned the Edit and Create YAML toolbar button group spacing (`space::S`) with the Logs toolbar.
- Reused a shared HTTP client across AI provider calls, cached MCP port-forward policy checks, avoided per-frame namespace allocation, coalesced log streaming repaints with a 64 MiB per-tab buffer cap, reused line/packet buffers, grouped service-resolution pods by namespace, and filtered Prometheus metric names before allocating labels.
- Bounded in-cluster agent TCP reassembly pending bytes (64 MiB global cap, 128 KiB per stream), dedup set (100,000), and pending DNS map (10,000), and avoided per-packet node-name and pcap-record heap allocations.

### Security
- Redacted `kubectl.kubernetes.io/last-applied-configuration` in MCP `kaleido_watch_resources` using `redact_secret`.
- Enforced `policy.reveal_secrets` for Helm `values` and `manifest` in `kaleido_get_helm_release`, and rejected leading `-` release names.
- Applied `positional()` flag-injection checks across all remaining `helm` CLI arguments (`namespace`, `version`, `show_only`, repo `name`/`url`, `query`, `chart`).
- Switched MCP bridge bearer token comparison to constant-time `same_secret`, added a 64 KiB body limit to the bridge router, and opened `mcp-calls.jsonl` with `O_NOFOLLOW` and `is_file()` validation in `recent()`.
- Bounded AI SSE stream line/frame sizes and non-streaming response JSON bodies, capped downloaded installer archives at 512 MiB, required HTTPS for update downloads, used random `create_new` + `O_NOFOLLOW` staging files in the updater, and warned on non-loopback `KALEIDO_BIND` in the capture agent.

## 0.0.1-beta.8 — 2026-12-20

### Added
- Deployment Configure drawer: edit container `command` and `args` directly as arrays with multiline item fields, add/remove controls, and validation before applying.
- Istio backups and history: save pre-upgrade snapshots, generate rollback plans, and manage Istio wizard runs with clearer confirmation dialogs and history interactions.
- Minimalist tab bar and confirmation modal styling in the shared UI controls.

### Fixed
- Configure drawer `Command` and `Args` rows now preserve trailing newlines and long multiline scripts cleanly without missing-glyph boxes, and lay out top-aligned left-to-right with proper Tab order.
- Configure drawer `body()` borrows baseline form state directly instead of cloning it on every frame.

## 0.0.1-beta.7 — 2026-12-19

### Added
- Istio install: choose an install profile and the ingress gateway's Service type (LoadBalancer, ClusterIP or NodePort). The wizard warns before a change that can interrupt traffic or replace the external IP.
- Network: an agent can be upgraded to a newer image from the Network page.
- Packet recordings report how many packets were missed before filtering when the capture fell behind.

### Fixed
- A packet capture with an address that isn't valid no longer captures all traffic. The request is refused with an error.
- Local shell commands from MCP clients are checked the same way `sh` reads escaped `$` and backticks inside double quotes.

### Security
- Installing an update on Linux checks the exact copy that is written into a system folder. Before, the same user could replace the file between the check and the install.
- On macOS, removing a file with administrator rights no longer builds the AppleScript from the file path.
- The local MCP server compares its access token in constant time.

## 0.0.1-beta.6 — 2026-12-18

### Added
- Istio EnvoyFilter and ProxyConfig resources appear in the sidebar when the cluster serves them, including resources available only in a non-preferred API version.
- Search and navigation for supported MCP client configurations.

### Changed
- Helm releases respect the selected namespaces, and errors, loading states and empty results are clearer across resource pages.
- Sidebar widths stay aligned between cluster pages and Preferences. Navigation text and Thai font rendering are improved.
- Workload summaries, resource tables, log search and terminal compatibility are improved.
- Updated the interface and Kubernetes dependencies.

## 0.0.1-beta.5 — 2026-12-05

### Changed
- GitHub release notes use the release's section of this changelog, so the update dialog shows what changed instead of only a compare link.

## 0.0.1-beta.4 — 2026-12-05

### Added
- Updates can be installed from inside the app when Kaleido is in a system folder, such as one installed from the .deb package. The system asks for your password, and Kaleido stays unchanged if you cancel.

### Changed
- The update check only offers a build that has a checksum on GitHub, and it verifies the download before installing.

## 0.0.1-beta.3 — 2026-12-05

### Added
- Deployment logs: open logs for a Deployment from its drawer. Logs cover every pod in the current and previous ReplicaSets, including init and ephemeral containers, with `[pod/container]` prefixes. A dropdown can show all pods or one pod.
- Log search in the dock: Filter and Search modes. Search supports match case, whole word, regex and next/previous match navigation.
- Change log dialog, opened from the title bar.
- Update button in the title bar when a newer release is available. It opens About, which shows that release's change log.

### Changed
- The log toolbar uses icon controls for Follow, Wrap, Timestamps, Previous container, Back to bottom and Save. Back to bottom, or clearing the search, resumes live following.
- Ask AI moved beside Close in the object drawer, as an icon button.
- About dialog redesigned: the project link and Close are icon buttons in the top-right corner, and the update actions sit bottom-right.
- Cluster catalog search field is wider.
- The namespace picker and search field resize correctly in narrow top bars, and the namespace menu width matches its picker.
- Menu and button labels no longer end in an ellipsis (for example "Preferences", "Save", "Reload").

### Fixed
- A failing container in a deployment's logs no longer stops the others.
- Log errors show the full error chain.

## 0.0.1-beta.2 — 2026-12-02

### Changed
- Linux releases are packaged as an AppImage.
- Pre-release builds skip the Windows MSI package.
- The updater compares pre-release builds correctly against the current version.

## 0.0.1-beta.1 — 2026-12-02

### Added
- Per-cluster AI assistant with cluster tools, a streaming chat, permissions, a to-do list and an explore sub-agent. Bring your own API key, with a provider preset for each.
- AI assistant button on the hotbar, and an "Ask AI" action in every object's menu.
- Traffic assistant: natural-language filters for captured traffic.
- Istio dashboard and reference tools for the assistant, with a diagnosis playbook.
- Load testing: a workspace for k6 scripts, variables and secrets, a trial run, AI-assisted fixes, and a traffic pipeline view.
- Security Advisor and CIS Benchmark pages, with details in a drawer and auto-fix patches where supported.
- Port forwarding groups with bulk actions.
- Access-denied states across pages.
- Font management in Preferences.
- Dynamic window title that shows the active cluster.
- App icon styles and icon management.
- MCP server and AI client configuration.
- Bulk restart and scale, and a collapsible Istio run list.
- Native macOS title bar.

### Changed
- Redesigned cluster catalog and hotbar.
- One control size across the app. Design rules are enforced in CI.
- Design tokens replace hard-coded sizes and widths.
- Preferences sidebar matches the cluster sidebar width.
- Drawers slide out when they close.
- Namespace menu, Create menu, and table columns scroll on narrow windows instead of hiding.
- The terminal and logs dock layout is polished.
- Chat typography is refined.
- Release builds use fat LTO and a smaller binary.

### Fixed
- Starring a cluster card pins it instead of connecting.
- Table row rules no longer disappear.
- Chat hover actions and bottom-follow scrolling no longer flicker or jump.
- Thai caret position and text input.
- Port-forward errors are handled and reported.
- Connection health checks and live discovery of resource kinds.
- Memory use is lower: mimalloc allocator, transparent huge pages disabled, and caches trimmed.
- Login-shell handling and session management are reworked.
- Clippy warnings are resolved.

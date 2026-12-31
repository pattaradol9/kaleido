# Kaleido

Kaleido is a desktop Kubernetes IDE built with Rust, egui and kube-rs. Monitor cluster health,
inspect pods and trace requests between services in one workspace.

[Install](#install) · [Explore features](#features) · [Build from source](#build-and-run)

[![Cluster overview with CPU and memory trends, node utilization and busy pods](docs/screenshots/cluster-overview.png)](docs/screenshots/cluster-overview.png)

| Pod details | Traffic capture |
| :---: | :---: |
| [![A running pod with container status, restart count and resource usage](docs/screenshots/pod-details.png)](docs/screenshots/pod-details.png) | [![Captured traffic with a selected HTTP request and its headers](docs/screenshots/traffic-capture.png)](docs/screenshots/traffic-capture.png) |

*Screenshots use sample cluster data. Click any image to view it at full size.*

## Features

| Area | What works |
| --- | --- |
| Catalog and hotbar | Clusters from `$KUBECONFIG`, `~/.kube/config` and added files or folders, or pasted YAML. Pin clusters to the hotbar, rename them, connect to several at once, and choose a default cluster. The cluster menu includes recent clusters and per-cluster preferences. |
| Resource lists | Every sidebar kind Lens has (Workloads, Config, Network, Storage, Namespaces, Events, Access Control) plus CRDs and custom resources, using each CRD's printer columns. Live updates over the watch API, namespace multi-select, search, sortable resizable columns, and multi-select bulk delete, restart and scale where supported. In narrow windows the least useful columns step aside (the Columns button shows how many) so Status and Age stay on screen. |
| Status parity | Pod status, READY and RESTARTS follow kubectl's printer, native sidecars included. Checked against `kubectl get pods -A` on two clusters (59 and 14 pods, identical). |
| Details drawer | Metadata, labels and annotations (click a chip to copy it), owner links, conditions and events. Plus per-kind sections: pod containers, ports, env, mounts, probes and volumes; workload pods; service endpoints; node capacity and usage; secret reveal; ingress rules; PV and PVC. ConfigMap text values have a one-click copy control. **Ask AI** opens the assistant on that object, with its status, pods, images, warnings and metrics already in the prompt. |
| Load testing | Upload a k6 script; Kaleido copies it with its files, finds the variables and secrets it needs, runs a trial and has AI fix what fails (risky changes wait for you) until it passes. Then run it from this computer with the cluster recorded beside it, and read the report in the app: thresholds, latency, endpoints, workload CPU and memory, restarts and events. Export to one HTML file if you want to keep it. See [docs/load-test.md](docs/load-test.md). |
| Actions | Edit YAML (replace guarded by resourceVersion), create from templates or multi-document YAML, delete, scale, rollout restart, cordon, uncordon and drain, CronJob trigger and suspend. Destructive actions ask for confirmation. |
| Dock | Tabs for pod shells (bash, falling back to sh), a local terminal with the cluster's `KUBECONFIG`, YAML editors, and pod, deployment or stateful set logs. The log toolbar has icon controls for Follow, Wrap, Timestamps, Previous container, Back to bottom and Save, with a 500-line tail per container by default. The row below switches between Filter and Search, with case, whole-word, regex and match navigation in Search. Ctrl+F (also ⌘F on macOS) goes to the log search in either mode, and searches for the highlighted text if there is some. Deployment and stateful set logs can show all pods or one pod. Back to bottom and clearing the search resume following live logs. |
| Port forwarding | Pod and service ports (services resolve `targetPort` to a ready pod), with a list page, open in browser and stop. |
| Traffic | Network > Traffic installs a small agent on every node, from the app, and shows the HTTP, gRPC, database (Redis, PostgreSQL, MySQL) and DNS traffic between pods live: who called whom (pods and services by name), status, latency, headers and bodies, with a query language, a service map, per-pod capture and pcap export. Ask AI can translate a natural-language request into a validated query using 18 provider presets or a custom OpenAI-compatible endpoint; captured traffic stays local. OpenAI, Anthropic and Gemini use their native APIs. Preferences > AI tests the API key and endpoint, loads the available models, and keeps each provider's key in the OS credential store. Uninstalling deletes one namespace. See [Traffic capture](#traffic-capture). |
| Helm | Releases: values (edit and upgrade), history and rollback, notes, manifest, uninstall. Charts: repo add and remove, search, README, versions, install. Works with Helm 3 and 4. |
| Istio upgrade | Istio > Upgrade shows the control planes (revision, version, tags), the namespaces they inject and which proxies still run an older version. The wizard walks an **in-place** or **canary** upgrade one step at a time, for a mesh installed with Helm or with `istioctl` (it detects which): each step shows the command it runs, asks before anything destructive, and waits for the one before it. A canary installs the new revision next to the old one, can bind namespaces to a **revision tag**, relabels and restarts them, moves Helm gateways to it by upgrading their release with the new revision (same name and Service, so routes keep working), and only offers to remove the old control plane once no namespace, tag or proxy uses it. Making the new revision the default comes after that. **Promote a tag** moves a tag to another revision; **Abort a canary** returns the namespaces and removes the canary. It follows [Istio's upgrade guide](https://istio.io/latest/docs/setup/upgrade/); ambient mode is not covered. |
| Security | Security > Advisor and Security > CIS Benchmarks scan workloads, RBAC, network policies and Istio configuration, show findings and remediation details in a drawer, and offer auto-fix patches where supported. |
| AI Assistant | Conversational AI chat with cluster read/write tools (writes require confirmation in the app). Open **Ask AI** from the sparkle icon beside Close in any object's drawer or from the resource row menu. Supports OpenAI, Anthropic and Gemini native APIs, 18 provider presets, or a custom OpenAI-compatible endpoint, with API keys stored in the OS credential store. |
| Overviews | Cluster CPU and memory usage, requests and limits (metrics-server), node readiness, warnings. Workloads status cards and recent events, with links into the relevant resources and clearer empty, loading and access-denied states. |
| Themes | 15 colour themes in the spirit of VS Code: Kaleido Dark and Light, One Dark Pro, Dracula, Nord, Tokyo Night, Catppuccin Mocha and Latte, Gruvbox Dark, Solarized Dark and Light, GitHub Dark and Light, Monokai and Rosé Pine. Each theme also sets the 16 ANSI terminal colours. Font size (9 to 20 pt, 12 by default) scales text and controls together: pick it in Preferences or press Ctrl/Cmd and + or -, and 0 to reset. Pick one from the gallery in Preferences (its Resource usage page graphs the app's own memory and CPU and counts what it holds for your clusters), or type "theme" in the command palette, which previews each theme as you move through the list. |
| App icons | Preferences > Appearance > App icons offers Classic, Midnight, Hologram, Prism, Snow, Neon and Sunset. The choice applies at once to the in-app logo, the window, the Dock or taskbar and the tray, and is kept between runs. A closed app, its installer and the Windows executable keep Classic. On Linux the choice is also written to the user's icon theme (`~/.local/share/icons/hicolor`, as `kaleido`), so the launcher and the Dock show it too, once the app has run with that style; Wayland ignores window icons. The Windows taskbar picks up a new style fully after a restart. |
| Navigation | Sidebar groups start collapsed and open automatically for their current page unless manually collapsed. Live counts and a "Find a resource" field (type, then Enter). Command palette (Ctrl+K or Ctrl+Shift+P), back and forward (Alt+Left and Alt+Right), Esc closes the drawer. |

Empty and unavailable views show a message explaining the state where possible. For resource
lists with no search results, the message suggests checking the search and selected namespaces.
When Kubernetes denies access, resource lists distinguish it from an empty result and write failures
show the server's permission message. Access is enforced by the cluster; available API verbs do not
indicate the current user's RBAC permissions. Helm release access failures also prevent Istio upgrades
until the installation method can be determined.
ConfigMap Overview lets you copy each text value directly from its value field; the button briefly
shows "Copied" without covering other controls.

MCP clients can use Kaleido's cluster access and the running app's traffic capture. See [MCP access](docs/mcp.md) for configuration, permissions and confirmation behavior.

Kaleido also runs an MCP server for AI clients (`kaleido mcp`), with stdio and loopback HTTP transports. Preferences can install client configuration, limit cluster and namespace access, disable individual tools, choose read-only or approved write permissions, and review recent calls. Changes requested through MCP are confirmed in the app; traffic tools read an existing capture and do not start one. See [MCP access](docs/mcp.md) for the full permission model and setup details.

## Install

Download a prebuilt package or archive for your platform from [GitHub Releases](https://github.com/pattaradol9/kaleido/releases/latest) (x86_64 and arm64):

| OS | Formats |
| --- | --- |
| Linux | `.deb`, `.AppImage`, pacman (`PKGBUILD`), plain `.tar.gz` |
| macOS (Apple Silicon, Intel) | `.dmg`, `.app` |
| Windows | NSIS `-setup.exe`, `.msi` (x64), plain `.zip` |

Builds are not code-signed, so macOS Gatekeeper and Windows SmartScreen warn on first launch.

### Updates

Kaleido checks GitHub for a newer release at launch, and on demand from **About**, **Preferences > About**, or the tray menu (**Check for updates**).

A published build installs a newer release as soon as it finds one: it downloads the file for this copy, checks it against the release's signed manifest, runs the new program once to see that it starts, and swaps it in, with nothing to click. The new version runs from the next start; **Restart now** switches at once. No installer is run. Turn this off with **Install updates automatically** in **Preferences > About**.

The program replaced is kept until the new one has stayed up for ten seconds or been closed normally. If a new version fails to get that far twice, the third start puts the previous one back and that version is not installed unasked again. This does not apply to installs that need a password.

| Installed as | Update |
| --- | --- |
| macOS `Kaleido.app` | The bundle is replaced from the `.dmg`. |
| Linux AppImage | The AppImage is replaced, keeping its file name. |
| Linux `.tar.gz` binary | The binary is replaced. |
| Windows NSIS `-setup.exe` or `.zip` | `kaleido.exe` is replaced from the `.zip`. The version under Windows **Installed apps** stays that of the installer. |
| Linux `.deb` or pacman | **Download and install** asks for your password, since root owns the program. |
| Windows `.msi`, or any folder you can't write to (except Linux above) | **Download** saves the file to your Downloads folder to install by hand. |

A release is installed only if `kaleido-update.txt`, which lists its version and every file's SHA-256, carries a valid Ed25519 signature. **Download** to the Downloads folder checks GitHub's checksum only.

The release workflow signs with the `KALEIDO_UPDATE_KEY` repository secret, an Ed25519 private key in PEM form whose public half is `PUBLIC_KEY` in `src/update/signed.rs`. Without it the release fails. Keep a backup of the key: installed copies accept no other, so losing it means every user has to update by hand once.

A development build never replaces itself on its own. On Apple Silicon Macs running the Intel build under Rosetta, Kaleido picks the native Apple Silicon `.dmg`.

## Build and run

```bash
cargo build --release
./target/release/kaleido                         # opens the catalog
./target/release/kaleido my-cluster              # connect to a context straight away
./target/release/kaleido my-cluster --page Deployment.apps --select my-namespace/my-deployment
./target/release/kaleido --demo                  # a made-up cluster: no kubeconfig, no network
```

Non-release builds show a build ID in the bottom-right corner. It changes when the app is rebuilt
after source or asset changes, without changing the release version. Tagged release workflow builds
hide the ID; `cargo build --release` alone does not mark a build as a published release.
Starting a non-release desktop build asks the previous non-release desktop instance to quit
normally and waits for it to finish saving and shutting down before opening. This also works when
the old window is hidden in the tray. Published release instances and MCP subprocesses are not
replaced. If the previous development instance cannot shut down within 15 seconds, the new
instance exits rather than forcing it to terminate.

`--demo` opens a built-in cluster with pods, workloads, services, config, events and a CRD in
every common state. Nothing reaches the network, time stands still so ages never change, and
settings are never saved.

`--page` takes a kind key (`Pod`, `Deployment.apps`, `Application.argoproj.io`, …) or one of
`overview`, `workloads`, `port-forwards`, `helm-charts`, `helm-releases`, `istio-upgrade`, `load-test`.

Requirements: `helm` for the Helm pages. Kaleido uses one it finds on this computer, or installs its own from Preferences > Helm. The Istio upgrade wizard also needs `istioctl` (Preferences > Helm) for its pre-check and for meshes installed with it; an install or upgrade must use the `istioctl` of the version you are moving to. `kubectl` is only
needed inside the terminal. The window reopens where and how large it was left, or maximized, and is moved back onto a visible monitor if the one it was on is gone (kept in `app.ron` next to `settings.json`; `--demo` remembers nothing). Settings, including the theme, live in `~/.config/kaleido/settings.json`
(`~/Library/Application Support/kaleido` on macOS, `%APPDATA%\kaleido` on Windows). Appearance
uses Open Sans by default and Terminal uses Roboto Mono. Both fonts are bundled under the
SIL Open Font License in `assets/fonts`. Preferences lets you choose a different typeface for
the interface, Terminal, and AI Chat. Chat follows Appearance by default. A Nerd Font found
through fontconfig or in the system font folders provides fallback glyphs for shell prompts.

## Traffic capture

The page lives under Network > Traffic. A desktop app can't see packets inside the cluster, so Kaleido
ships its own agent (`crates/agent`, a static Rust binary in a 1 MB image) and installs it for you.
Which platforms and clusters it works on, the privileges each option needs, and the security model are in
[docs/traffic-capture.md](docs/traffic-capture.md).

- **Query** (the bar above the list) takes a full query language instead of a protocol menu and a
  checkbox. Terms are `field:value`, all of which must match: `status:>=500 method:POST,PUT
  dst:payments latency:>250ms -path:/health*`. Combine them with `OR`, parentheses and `-` (or `NOT`);
  a bare word searches all of a call's text and the names at both ends. Fields cover the protocol,
  HTTP method, path, host, status, gRPC status, DNS name and answer, database command, statement and
  result, the caller and callee (name, namespace, workload or address), ports, node, latency, size,
  age, headers and bodies. Values may use `*` wildcards, `=exact`, `~regex`, ranges (`400..499`,
  `4xx`) and units (`250ms`, `10KiB`, `5m`). The bar suggests fields and values as you type (Tab or a
  click takes one; names of the pods and namespaces in the capture are offered), the quick-filter
  chips add the common ones, a right click on a cell adds "Only" or "Hide" for its value, and the
  Syntax button lists everything. A query that can't be read says where, and the list keeps the last
  one that could. The topbar's search and namespace pickers are not shown on this page, since they
  would not apply to it.
- **Map** (the Map tab) draws the same traffic as a service map: a box per workload (a Deployment or
  StatefulSet, not each pod; a service is drawn as the workload behind it), and a line for the requests
  one sent another, thicker for more of them and coloured by how many failed. Hover a line for its
  count, errors, average and p95 latency; click it to list just those requests, or click a box to focus
  on it. DNS lookups are left out unless you tick "Include DNS lookups". It is built in the app from the
  rows already captured, so it needs nothing more from the agent.
- **Install** creates the `kaleido-observe` namespace and a DaemonSet that runs on every Linux node. It
  uses the node's network (`hostNetwork`) with only the `NET_RAW` capability, a read-only filesystem,
  and no service account token. The namespace is labelled `pod-security.kubernetes.io/enforce:
  privileged`, which host networking requires. **Uninstall** deletes that namespace and nothing else.
- **Capture** only runs while you have the page's capture switched on. The app reaches each agent through
  a port-forward, so nothing is exposed on the network and your kubeconfig's permissions apply. When the
  last client hangs up, the agent stops reading packets.
- **Open web** shows live traffic in a browser tab. Start or resume capture and Kaleido automatically
  forwards the web port of each compatible agent (0.0.1-beta.3 or newer) to a free local loopback
  port. Click a path for exchange details. Keep the desktop capture running while using the tab.
  The web filter uses the desktop query language, quick filters, syntax examples and Ctrl+Space
  suggestions. Switch to **Map** to see calls between workloads. Click a box to highlight its
  connections or a line to see the requests in **List**. **Export raw** saves filtered or all
  retained exchanges as JSON or NDJSON.
  Pause closes the forwards. See [browser access](docs/traffic-capture.md#5-security-model).
- **What it reads:** HTTP/1.x and cleartext HTTP/2 (so gRPC too, with its service, method and
  `grpc-status`), each request paired with its response; **database commands** for Redis, PostgreSQL and
  MySQL/MariaDB, each with its result and timing; and DNS lookups. It reads the node's pod-facing
  interfaces (`veth*`, `cali*`, `lxc*`, `eni*` and so on). Authorization, Cookie and similar header values
  are replaced with `[redacted]` unless you turn that off when installing. HTTP bodies are cut at 16 KiB.
  For databases the same switch decides whether literals stay in the statement: with it on, SQL shows
  `WHERE name = ?` and Redis shows only the command and key (`SET session:1 ?`); `AUTH` arguments and
  database passwords are never shown either way.
- **Scope:** pods and workloads (Deployment, StatefulSet, DaemonSet) have a **Capture traffic** action in
  their menu and drawer. It opens the Traffic page limited to that pod, or to that workload and the
  services in front of it, and the agents filter at the source, so a scoped capture sends very little.
  The addresses are fixed when the capture starts, so a pod that restarts needs a new capture.
- **pcap:** the `pcap` button records the raw packets the agents see to a file you can open in Wireshark
  (link type raw IP; packets from all nodes go into the one file). It follows the scope, and a packet seen
  on two interfaces of a node appears twice, as it would in a capture on the node itself. Unlike the
  events, the packets are not redacted.
- **TLS (opt in):** tick "Also read TLS traffic" when installing. The agent then hooks OpenSSL's
  `SSL_write` and `SSL_read` with eBPF (an uprobe program in `crates/agent/bpf`, loaded with `aya`), so it
  reads requests and queries before they are encrypted and after they are decrypted, inside the
  processes that make them. It finds `libssl` in every container on the node (and binaries that carry
  OpenSSL, like Node) and hooks each once. Such rows show `https://` and "TLS, read inside the process".
  It costs privileges, which is why it is off by default: the agents get the host's PID namespace and the
  `BPF`, `PERFMON`, `SYS_PTRACE` and `SYS_ADMIN` capabilities (attaching a probe to a file in another
  container needed `SYS_ADMIN` on the kernels tried), with seccomp unconfined. It needs Linux 5.8+.
  Programs that don't use OpenSSL stay encrypted: Go (`crypto/tls`), Java, and Envoy (BoringSSL); for
  Istio use the sidecar option below. Only IPv4 connections are followed, and
  a single `SSL_write`/`SSL_read` call keeps its first 16 KiB, the rest is skipped (HTTP bodies are cut
  at 16 KiB anyway).
- **Service mesh (opt in, Istio):** tick "Also read inside pods with an Istio sidecar". With Istio, an
  application talks to its own Envoy over the pod's loopback in plaintext, and only Envoy to Envoy is
  mTLS, so the node's interfaces (and the OpenSSL hooks, since Envoy uses BoringSSL) never see the
  content. The agent instead steps into the network namespace of every pod that runs `envoy`
  (`setns`, one reader thread per pod, only the loopback) and reads the plaintext there:
  - the application's **outgoing** calls, on their way to the sidecar. The kernel rewrites the reply's
    source back to what the application dialled, so the agent pairs the reply with its request and
    reports the real destination (the service), not `127.0.0.1:15001`;
  - the sidecar's **incoming** calls to the application. The caller is named by the service account
    in the `x-forwarded-client-cert` header the sidecar adds, which resolves to a workload when only
    one workload runs as that account.
  A call between two meshed workloads is seen from both pods, so by default only the callee's view is
  listed ("Both sidecar views" shows the two). Needs the host's PID namespace and `SYS_ADMIN` and
  `SYS_PTRACE`. It covers HTTP, gRPC and the database protocols in IPv4; an outgoing non-HTTP call
  shows what the application dialled only once a reply has been seen. Linkerd and Istio ambient mode
  are not covered.
- **Not covered:** other database protocols, and TLS from programs that don't use OpenSSL and aren't behind
  an Istio sidecar (Go, Java). Connections already
  open when the capture started are picked up at their next new connection; for HTTP/2, PostgreSQL and
  MySQL that means one seen from its first bytes, because header compression, framing and login can't be
  decoded halfway. A PostgreSQL or MySQL connection that upgrades to TLS is dropped (unless TLS decryption
  reads it), as is MySQL with compression.
- **Image:** `ghcr.io/pattaradol9/kaleido-agent:<version>`, where the version is `AGENT_VERSION` in
  `crates/proto`. Push a tag such as `agent-v0.1.0` (or run the `agent` workflow) to build and publish
  it, then make the package public once so clusters can pull it without a secret. Clusters without
  internet can mirror it and set the image in Preferences > Traffic. To build it locally:
  `docker build -f crates/agent/Dockerfile -t kaleido-agent .`
- `crates/proto` is the wire format (one JSON object per line over the port-forward) shared by the
  agent and the app. Bump `AGENT_VERSION` only together with a new agent image.

## Checks

```bash
cargo test --workspace --lib --bins --examples     # pod status, quantities, JSONPath, helm parsing, palette,
                                                   # the traffic agent: what CI runs (.github/workflows/ci.yml)
cargo test --test ui -- --test-threads=1           # UI on the demo cluster: screenshots at 1024, 1440 and
                                                   # 1920 wide, plus clicks, typing and window resizing
UPDATE_SNAPSHOTS=1 cargo test --test ui            # accept new screenshots after an intended change
cargo run --example pods -- <context>              # print pod status lines to diff against kubectl
cargo run --example smoke -- <context>             # read-only end-to-end check of the cluster layer
cargo run --example smoke -- <context> --write     # also create/scale/edit/exec/port-forward/delete
                                                   # in a kaleido-smoke namespace: disposable clusters only
cargo run --example traffic -- <context> --write  # install the traffic agent, capture real requests between
                                                   # two pods, uninstall: disposable clusters only
                                                   # (add --tls for OpenSSL decryption, or --istio on a
                                                   # cluster with Istio for the sidecar capture)
cargo run --example glyphs                         # list UI glyphs egui's fonts cannot draw
```

## Packages

Linux, macOS and Windows, each on x86_64 and arm64. `.github/workflows/release.yml` builds them all
when a `v*` tag is pushed and attaches them to the GitHub release; it can also be run by hand.

| OS | Formats |
| --- | --- |
| Linux | `.deb`, `.AppImage`, pacman (`PKGBUILD`), plain `.tar.gz` |
| macOS (Apple Silicon, Intel) | `.app`, `.dmg` |
| Windows | NSIS `-setup.exe`, `.msi` (x64 only), plain `.zip` |

To package on the current machine (`cargo install cargo-packager` first):

```bash
cargo build --release
cargo packager --release --formats deb,appimage        # Linux; app,dmg on macOS; nsis,wix on Windows
```

Packages land in `target/release/` (or `target/<triple>/release/` with `--target`). The settings
live in `[package.metadata.packager]` in `Cargo.toml`. Builds are not code-signed, so macOS
Gatekeeper and Windows SmartScreen warn on first launch.

The logo is `assets/icon.svg`, the Classic style. The other styles offered in Preferences are
`assets/icon-<style>.svg`, and `assets/tray*.svg` are the marks without their tile, for the Linux
panel. `assets/build-icons.sh` renders them to the PNG, `.ico` and `.icns` files in `assets/icons/`
(needs `resvg` and Python with Pillow). `build.rs` embeds the Classic `.ico` in Windows
executables. A new style also needs an entry in `src/app_icon.rs`.

## Layout

- `src/k8s/`: cluster connection and discovery (`conn`), watch-backed stores (`store`), the navigation
  model (`kinds`), table columns (`columns`), write operations (`ops`), logs, port forwarding and Helm.
- `src/k8s/observe.rs`, `src/ui/network.rs` and `src/ui/service_map.rs`: installing the traffic agent, the
  Traffic page, and the service map (graph building, layout and drawing).
- `src/k8s/traffic_query.rs`: the Traffic page's query language (parser, matching, suggestions).
  `crates/agent` is the agent itself and `crates/proto` the wire format it shares with the app.
- `src/loadtest/` and `src/ui/loadtest/`: the Load Test page (checks, running k6, recording, reports).
- `src/security/` and `src/ui/security/`: Security Advisor and CIS Benchmarks (scanning, findings, auto-fix patches).
- `src/ai/` and `src/ui/chat.rs`: AI Assistant (provider clients, tool calling, chat UI).
- `src/update.rs`: GitHub release checker and in-place updater, with `src/update/signed.rs` (release signatures), `rollback.rs` (going back to the previous version) and `mac.rs` (the app bundle).
- `src/term.rs`: PTY and pod-exec sessions feeding a vt100 parser. `src/ui/terminal.rs` draws it.
- `src/ui/`: catalog and hotbar, cluster frame, lists, details drawer, dock, overviews, Helm,
  command palette and preferences. `src/ui/mod.rs` holds the shared widgets and the spacing,
  radius and size scales every view uses.
- `src/demo.rs`: the made-up cluster behind `--demo` and the UI tests (`tests/ui.rs`, screenshots in
  `tests/snapshots/`). The UI tests use egui_kittest, which renders with wgpu, so they need a GPU
  or a software Vulkan driver such as Mesa's lavapipe. The screenshots are recorded on macOS, whose
  titlebar differs from the other platforms', so elsewhere the image comparisons report differences
  (the clicks, typing and other checks still hold); CI leaves the UI tests out for that reason.

## Project background

Kaleido reimplements the workflow of Lens Desktop. The shipped Lens app was analysed with REA
to map its features. Kaleido uses new Rust code and reuses no Lens source code, assets or branding.

## License

Kaleido is open-source software licensed under the [Apache License 2.0](LICENSE). Bundled fonts in `assets/fonts` are licensed under the SIL Open Font License.

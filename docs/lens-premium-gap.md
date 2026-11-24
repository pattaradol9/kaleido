# Kaleido vs Lens Premium Features: gap analysis

Source: <https://docs.lenshq.io/k8slens/premium-features/> (page dated 2026-11-11).
Analysis date: 2026-11-24.

Lens lists 13 premium features, included in the Plus, Pro and Enterprise plans. A Personal
subscription gets a 14-day trial. The page does not say which feature belongs to which tier.

> Caveat: only the summary pages of Lens were read (premium-features, flux-cd, argo-cd,
> cost-monitoring, security-center, mcp-server). Details of the sub-pages were not verified.
> The "Missing" status below comes from keyword searches of `src/` and `crates/` plus the README,
> so a feature may exist under another name.

## Comparison

| # | Lens feature | Group | Kaleido | Notes |
|---|---|---|---|---|
| 1 | Lens MCP Server | AI | Done | `kaleido mcp` (stdio and loopback HTTP), permission model, in-app confirmation. See `docs/mcp.md`. |
| 2 | Ask AI | AI | Partial | AI chat and agent in `src/ai` and `src/ui/chat.rs`: pod logs, traffic and explorer sub-agent tools, 18 providers. The details drawer's "Ask AI" (and the row menu's entry) opens the assistant focused on that object: `src/ai/brief.rs` snapshots its status, pods, images, warnings, metrics and, for a Service, its endpoints, into the system prompt, and drafts the question into the composer. Lens drives the user's AI CLI and has a "see and drive Lens" mode. |
| 3 | Hotbar | Productivity | Done | |
| 4 | Advanced editor | Productivity | Missing | Compare unsaved edits with the last loaded version and revert in one click. Kaleido only guards replace with `resourceVersion`. |
| 5 | Lens Studio | Productivity | Missing | Split-screen tabs and opening any tab in its own window. The dock has tabs only. |
| 6 | Extensions | Productivity | Missing | Marketplace, extension API, build your own. Listed in README "Not implemented yet". |
| 7 | AWS EKS discovery | Cloud | Missing | Catalog reads only kubeconfig sources and files or YAML added by hand. |
| 8 | Azure AKS discovery | Cloud | Missing | |
| 9 | Google GKE discovery | Cloud | Missing | Sign in with Google, discover running clusters per project. |
| 10 | Flux CD | GitOps | Missing | Dashboard and views for every Flux kind, reconciliation health, drift, failures, Flux status on workloads. |
| 11 | Argo CD | GitOps | Missing | Dashboard, Application sync and refresh, Argo Rollouts promote, pause and abort. Only a sample CRD in `demo.rs`. |
| 12 | Cost Monitoring | Cost and security | Missing | Cost per namespace (CPU, memory, storage, network) over 24h, 7d, 30d, from OpenCost or Kubecost, or an estimate from metrics. |
| 13 | Security Center | Cost and security | Missing | Image and workload vulnerability scans via Trivy operator, reports and export. |

## Also missing from Lens (not premium)

From README "Not implemented yet": Prometheus charts, node shell (privileged pod), attach to a
running process, Lens ID and team features, a full conversational AI assistant.

## Kaleido-only (not in Lens' premium list)

Traffic capture with service map and pcap export, Istio upgrade wizard, 15 themes, MCP permission
model with call history.

## Suggested order

Ranked by value over effort. Pick what you want to build.

| Priority | Item | Size | Approach |
|---|---|---|---|
| 1 | Advanced editor (diff and revert) | S | Keep the loaded text in the YAML editor in `src/ui/yaml.rs`, show a diff against the current buffer, add a Revert button. |
| 2 | Argo CD and Flux CD | M | Read the CRDs through the existing CRD and custom resource support. Add a dashboard page, health and sync columns, and actions: sync or refresh (patch an annotation or the operation field), Flux reconcile (annotation), Rollouts promote and abort. |
| 3 | Security Center | M | Read trivy-operator CRDs (`VulnerabilityReport`, `ConfigAuditReport`, `RbacAssessmentReport`). Show a summary, per-image and per-workload views, and export. Offer to install the operator, as the traffic agent does. |
| 4 | Cloud discovery (EKS, GKE, AKS) | M | Call `aws eks list-clusters` and `update-kubeconfig`, `gcloud container clusters list`, `az aks list` and `get-credentials`. Add the result as catalog sources. Needs the CLIs installed. |
| 5 | ~~Ask AI parity~~ | Done | "Ask AI" in the details drawer and the row menu focuses the agent on the object with a snapshot of its status, pods, images, warnings and metrics (logs stay a tool call, so the first turn is not delayed by a large fetch). A chip over the composer drops the focus. |
| 6 | Cost Monitoring | L | Needs OpenCost or Kubecost in the cluster (query its API through the API server proxy), or Prometheus-based estimates. Pairs well with the Prometheus charts work. |
| 7 | Lens Studio | L | Needs a layout system for the dock (split panes) and multi-window support in egui. |
| 8 | Extensions | XL | Needs an extension API, a sandbox and a distribution model. Decide whether it is wanted at all. |

Sizes: S is days, M is one to two weeks, L is several weeks, XL is open-ended.

## Notes for implementers

- UI work must follow `docs/design.md`: use the shared controls in `src/ui/mod.rs` and the
  `size`, `space` and `radius` scales. `cargo test --lib` enforces this.
- After each code change, build and launch the real app (see `AGENTS.md`).

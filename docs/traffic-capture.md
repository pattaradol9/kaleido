# Traffic capture: requirements, install conditions and security

Network > Traffic reads the traffic between pods in a cluster and shows it live in the app. The app
cannot see packets inside a cluster on its own, so it installs a small agent (`crates/agent`) on every
Linux node. This page covers what has to be true before that works, on each platform, and what the
agent can and cannot see. For what the page shows, see the Traffic section of the [README](../README.md).

## 1. Where the Kaleido app runs

| Platform | Installers | Notes |
| --- | --- | --- |
| Linux x86_64 and arm64 | `.deb`, `.AppImage`, pacman (`PKGBUILD`), `.tar.gz` | Traffic page needs nothing extra on the desktop. |
| macOS 11+ (Apple Silicon and Intel) | `.app`, `.dmg` | Builds are not code-signed; see the README. |
| Windows x64 and arm64 | NSIS `-setup.exe`; `.msi` (x64 only); `.zip` | Same. The agent is installed into the cluster, not onto the desktop. |

The app only needs a kubeconfig that can reach the cluster's API server. It does not need Docker,
`kubectl`, or anything on the cluster nodes beyond what the agent itself needs (section 3).

## 2. Cluster requirements

Everything here applies to the cluster the Traffic page is pointed at.

**Nodes**

- Linux nodes only. The DaemonSet selects `kubernetes.io/os: linux`, so Windows nodes are skipped
  silently and the app will report fewer agents than nodes.
- `amd64` or `arm64`. The image `ghcr.io/pattaradol9/kaleido-agent:<version>` is multi-arch (both are
  built by `.github/workflows/agent.yml`).
- Kernel: any Linux kernel that has `AF_PACKET` (every mainstream distribution). Reading decrypted TLS
  (section 4) needs Linux 5.8 or newer.
- Pod network: the agent reads pod traffic on the node's pod-facing interfaces (`veth*`, `cali*`,
  `lxc*`, `eni*`, `azv*`, `gke*`, `tap*`, `ovn*`). If none of those exist, it falls back to the node's
  real interfaces. Pod traffic that never crosses such an interface on the node is not seen. This is
  checked only on the environments listed in section 6.

**Permissions** (the kubeconfig used by the app)

- Create or patch a **Namespace** (cluster-scoped) and a **DaemonSet** in `kaleido-observe`.
- Read **Pods** in `kaleido-observe`, and **pods/portforward** there, to reach each agent.
- Delete the namespace, to uninstall.
- `cluster-admin` satisfies all of this. A namespace-scoped role does not, because the namespace is
  cluster-scoped.

**Admission**

- The namespace is labelled `pod-security.kubernetes.io/enforce: privileged`, because the pod uses host
  networking and the Pod Security levels below `privileged` forbid it. The label is the app's own, so
  it works on clusters that enforce Pod Security by default, as long as no other admission policy
  intervenes.
- Policy engines (Kyverno, OPA Gatekeeper, and similar) that block `hostNetwork`, `hostPID`, added
  capabilities or unconfined seccomp will refuse the DaemonSet. The install then fails with the
  admission error in the app.
- **Managed modes that forbid host networking, host PID or privileged pods (for example GKE Autopilot)
  are expected to refuse the DaemonSet, so they are not supported.** This has not been tested on one.
  Standard node-pool modes are the target.

**Scheduling**

- The DaemonSet tolerates every taint (`operator: Exists`), so it also runs on tainted nodes, including
  control-plane nodes where those exist. This is deliberate, so the capture covers every node, but it
  means the agent runs where you may not expect it.
- The agent pods use `terminationGracePeriodSeconds: 2`, so an update or deletion is quick.

**Resources per agent**

| Mode | Request (CPU / memory) | Limit (CPU / memory) |
| --- | --- | --- |
| Default | 20m / 24Mi | 500m / 256Mi |
| TLS (section 4) | same | memory 384Mi |

The memory limit is the one to watch. Per-connection buffers can grow (see section 7), so a node with
heavy traffic may hit the limit and the pod is OOM-killed, which drops the capture until it restarts.
Load testing on a busy node has not been done yet.

## 3. What the install creates

- Namespace `kaleido-observe`, labelled `app.kubernetes.io/managed-by: kaleido` and the privileged
  Pod Security label.
- DaemonSet `kaleido-agent` in that namespace: one pod per Linux node, `hostNetwork: true`,
  `dnsPolicy: ClusterFirstWithHostNet`, no service account token, a read-only root filesystem,
  `runAsUser: 0` with every capability dropped except `NET_RAW`, and the `RuntimeDefault` seccomp profile.
- The install refuses to touch an existing `kaleido-observe` namespace that Kaleido did not create.
- A readiness probe (`/kaleido-agent --probe`) checks the agent answers on its port.

**Uninstall** deletes the namespace, which takes everything in it. Nothing else in the cluster is changed.

## 4. Feature levels

Each level is a checkbox at install time. Each one adds privilege, so each is off by default.

| Level | What it reads | Extra privilege | Platform condition |
| --- | --- | --- | --- |
| **Default** | HTTP/1.x, cleartext HTTP/2 and gRPC, Redis, PostgreSQL, MySQL, DNS, on pod-facing interfaces | `NET_RAW`, `hostNetwork` | Linux nodes (section 2) |
| **TLS (OpenSSL)** | Plaintext of OpenSSL `SSL_read`/`SSL_write` in other containers, via eBPF uprobes | `hostPID`; `BPF`, `PERFMON`, `SYS_PTRACE`, `SYS_ADMIN`, `SYS_RESOURCE`; seccomp `Unconfined` | Linux 5.8+. Programs that do not use OpenSSL (Go, Java, Envoy) stay encrypted. |
| **Istio sidecar** | Plaintext between an application and its Envoy sidecar, by stepping into each pod's network namespace | `hostPID`; `SYS_ADMIN`, `SYS_PTRACE`; seccomp `Unconfined` | Pods must run Envoy. Other mesh sidecars are not detected. |

Without the TLS level, encrypted traffic shows its addresses and ports but not its content.

## 5. Security model

- **What leaves the cluster:** nothing, except the event stream to the app, which goes through a
  port-forward that the kubeconfig's permissions authorise. The app does not expose a port.
- **The agent's own port:** the agent listens on `127.0.0.1:7788` inside the pod. Because the pod uses
  host networking, that is the **node's loopback**. Any other pod on the same node that also uses host
  networking can connect to it and read the events while a capture is running. The agent has no
  authentication on that port. This is a known gap. Adding a token or a unix socket is the planned fix.
- **Capture is on demand:** the agent reads packets only while at least one client is connected. When the
  last one hangs up, it stops.
- **Redaction:** "Hide Authorization, Cookie and similar header values" is on by default. With it on, the
  agent replaces sensitive header values with `[redacted]` (HTTP/1 and HTTP/2), replaces Redis argument
  values with `?`, and replaces literal values in SQL statements. HTTP bodies are sent as captured. None
  of this applies to pcap recordings.
- **Nothing is stored by the agent.** The app keeps the last 5,000 rows in memory.
- **pcap recordings are written to disk and are not redacted.** A recording holds raw packets, so plaintext
  HTTP headers, cookies and bodies are in the file. Treat it like any other sensitive capture.
- **TLS and mesh levels** read plaintext of other containers' processes and need the privileges listed in
  section 4. Enable them only where that is acceptable.

## 6. CNI and cluster types

| Environment | Status |
| --- | --- |
| kind, k3s, RKE2 (default CNI) | Expected to work. Pod interfaces match the list in section 2. |
| GKE Standard | Expected to work (`gke*`, `veth*`). Autopilot is not supported (section 2). |
| Calico (`cali*`), Flannel (`veth*`), Cilium (`lxc*`), AWS VPC CNI (`eni*`), Azure CNI (`azv*`) | Interface names match. Verified on none of them yet. |

Mark a row as verified only after a live capture on that cluster type.

## 7. Known limits

- **Memory:** per-flow buffers are large. A Postgres message can be up to 64 MB, a MySQL packet up to
  16 MB, a Redis buffer up to 8 MB, and the agent tracks up to 20,000 flows. The worst case can exceed
  the 256 MB limit. Lower the caps or raise the limit after a load test.
- **Protocol skew:** the app does not check the agent's version against its own. An agent image with a
  different protocol version has its events dropped without a message.
- **Restarting on error:** if the packet socket fails, the capture stops for that agent and is not
  restarted until every client has disconnected.
- **Agent restart after an accept error:** a failure while accepting a client connection stops the agent
  process, and the pod restarts.
- **Coverage:** HTTP and the database protocols above are parsed; other protocols are not. Only
  OpenSSL is decrypted. Traffic that never touches a pod-facing interface is not seen.

## 8. Installing the agent image

The app installs `ghcr.io/pattaradol9/kaleido-agent:<AGENT_VERSION>`, where `AGENT_VERSION` is in
`crates/proto/src/lib.rs`. To publish it:

1. Bump `AGENT_VERSION` together with the agent code.
2. Push a tag `agent-v<AGENT_VERSION>`, or run the `agent` workflow by hand. The publish job fails if the
   tag does not match `AGENT_VERSION`.
3. Confirm the image exists and is pullable without credentials, or that the cluster has a pull secret.

To use a private mirror, set the image in Preferences > Traffic. To build locally:
`docker build -f crates/agent/Dockerfile -t kaleido-agent .`

**Status (2026-11-09):** the `agent` workflow shows no runs in this repository, there is no `agent-v*`
tag, and the image could not be seen from this machine. So the default image may not be published yet.
Check this before a release.

## 9. Troubleshooting

- **"No agent is ready yet":** the DaemonSet pods are not Ready. Look at the pods in `kaleido-observe`
  and their events. The usual causes are an image pull failure (section 8) or an admission policy
  (section 2).
- **Agent count below node count:** a node is tainted or non-Linux, or its pod was evicted.
- **TLS says "off":** the kernel is older than 5.8, or the BPF program failed to load. The app shows the
  reason as a notice.
- **Mesh says "off":** no Envoy sidecar was found on the node, or the privileges are missing.
- **Nothing shows for a pod:** check the pod is on a node with a ready agent, and the traffic crosses a
  pod-facing interface (section 2).

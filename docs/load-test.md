# Load testing with k6

The **Load Test** page runs a [k6](https://k6.io) script from this computer, records the cluster
while it runs, and shows the result as a report inside Kaleido. Requests go from this computer to
the real address (domain, load balancer, ingress), not through a port forward.

## Requirements

- `k6` on `PATH` (or in `/opt/homebrew/bin`, `/usr/local/bin`). Tested with k6 2.4.0.
  When no k6 is on this computer, **Preferences > Load testing** can download a release from
  github.com/grafana/k6 into Kaleido's own folder and check it against its SHA-256; the section
  also names any k6 explicitly and can remove the ones Kaleido installed.
- For workload and node CPU and memory: metrics-server.
- Read access to pods, events and autoscalers in the namespaces you watch, and to nodes.
  The cluster checks also read Ingresses, Services, pods, autoscalers and resource quotas (and
  Istio VirtualServices or Gateway API HTTPRoutes where the cluster serves them) in all
  namespaces. What can't be read is reported and skipped.

## Upload

**Upload script…** copies a `.js` or `.ts` script into Kaleido's settings folder
(`loadtests/scripts/`) together with the local files it asks for: relative imports, `open()` paths
and `.proto` files. The original is never written to. Each script belongs to the cluster it was
uploaded from, and the Scripts list shows that cluster's; scripts saved before this are shown in
every cluster. A file that is not found, or whose path is
computed, can be added by hand. Every change to the copy is a numbered version that can be
restored; **Export a copy…** writes the fixed script back out.

## Setup

Reading the script's text finds the variables it takes from `__ENV` (required, or optional with
their defaults), the names it asks of `k6/secrets`, protocols, hosts, downloaded modules,
`k6/x/…` extensions (not supported), secrets written into the file and whether it sends requests
that change data. These are text rules: a computed name is reported, not guessed.

**Analyze** resolves targets from k6 HTTP and WebSocket calls, including common batch forms,
simple variables, and local imports. It reads configuration without running the script. When an
expression cannot be resolved, the page shows its source location.

The traffic pipeline follows matching Ingress, Gateway API and Istio routes to Kubernetes
Services and their workloads. Workloads with zero replicas can be identified from their pod
templates. When multiple routes are possible, the page shows the candidates and leaves those
workloads available for manual selection. Workload suggestions based on names also require a
manual selection.

Choose individual workloads under **Workloads to record** or click their boxes in the traffic
pipeline. The report includes their pods, autoscalers and related events. Selections are saved
per script and cluster.

Secrets for `k6/secrets` are given to k6 in a file only you can read. k6 gets the values typed on
the page plus what it needs to run (`PATH`, `HOME`, proxy and certificate settings, `K6_*`); the
rest of this computer's environment is not passed to the script.

## Verify

A trial run is `k6 inspect` and one iteration of each scenario (`k6 run --once`, at most 8
scenarios), after you agree: **the requests are real**. It passes only with no exception, no failed
request and no failed check. A script that expects error answers can be accepted by hand.

With an AI connection (Preferences), **Run and fix with AI** repeats this: on failure the AI is
asked for a change, the change is applied as a new version, and the trial runs again, at most 5
changes per session. It stops when the script passes, when the AI says only you can fix it (a
credential, a value, the system under test), or when two changes leave the same problem.

What is sent to the AI provider: the script files with the secrets found in them replaced by
placeholders, variable names (not values), and the trial's errors and output with secret values,
query strings and local folders removed. Data files are not sent. The hiding rules are patterns;
a secret in an unusual form can be missed, and URLs and whatever the script prints are included.

A change waits for your approval when it adds an address (or text that looks like part of one), a
module, a file read, another secret, encoded text or `eval`; changes a check or the options (load,
thresholds); removes a request or adds one that changes data; or adds `catch`, `return` or an
expected-status setting that could hide a failure. **Show me every change** holds all of them.
These are rules over text, not proof that a change is harmless: every change is shown as a diff and
can be undone.

## Checks

Beside the trial, fixed rules look at the script, the cluster, this computer and the data the
report will have. Nothing changes the cluster.

| Group | Checks |
| --- | --- |
| Script | secrets written in the file, thresholds (including one on errors), `check()`, `sleep()`, URLs with changing values and no `name`, virtual users against arrival rate, TLS verification |
| Cluster | production-looking context, URLs that match no route, services with no ready pod, ingress-nginx rate and connection limits against the estimated load, workloads without CPU requests or autoscalers, single pods, autoscalers at maximum, nearly full quotas |
| This computer | open-file limit, free memory against the number of VUs |
| Data | selected workloads, metrics-server |

## Run

Available once the present version has passed with the present values. Kaleido records the cluster
for the chosen time, runs k6, records again, and opens the report. You can stop it; a second press
kills k6 without waiting for requests in flight.

The traffic pipeline shows shared hops once and branches where routes diverge. During load,
new HTTP samples from k6 release particles along the connections between boxes. For overlapping
Istio routes, Kaleido reads the gateway replicas' active Envoy route order through Kubernetes
pod port-forwarding. A single destination agreed by the replicas lets particles follow the
matching branch. When the route is uncertain or the proxy configuration is unavailable, particles
go only as far as the shared path. Request counts and failures cover the last six seconds.

DNS, TCP and TLS failures and HTTP responses that k6 marks as failed are shown on the Endpoint
box. Kubernetes readiness problems are shown on the affected Service or Workload. An HTTP error
response alone leaves the responding cluster hop unverified.

## The report

Result and thresholds, p50/p95/p99, failures, completed k6 iterations, HTTP requests, the load before p95 stayed over
a `p(95)<N` threshold, time per request phase, endpoints, CPU and memory per workload (average per
pod), restarts, autoscaling and warning events, node peaks, and this computer's CPU and memory.
Notes typed on a report are saved with it.

Reports are kept in `loadtests/` in Kaleido's settings folder and listed under **Reports**.
**Export HTML** writes one self-contained file. Use **Rate unit** to view iterations and requests
per second, minute or hour. TPS treats one completed k6 iteration as one transaction. Reports
saved before Kaleido collected the k6 iteration counter may lack that total and rate.

The HTML workload card aligns the Pods, CPU and Memory charts on the same time axis. For workloads
with an HPA, it shows desired replicas alongside observed and ready Pods. The scale-up table uses
the controller's latest scale timestamp when it falls between the samples that detected the change.
The table also shows the first samples that reached the desired Pod count and Ready count.
New Pod counts use the creation timestamps of distinct Pods seen by the recorder, including any
replacements. The report can suggest tuning when this run shows a blocked metric, replica limit,
or readiness delay. Earlier exports without HPA samples show their observed Pod counts.

## Privacy

- Variables are passed to k6 in its environment, not on its command line. Values of names that look
  secret (token, password, key, …) and `k6/secrets` values are masked on the page, hidden in k6's
  output, and not saved. An uploaded script that holds a secret keeps it in Kaleido's copy.
- A report holds no request or response body, header, query string or variable value. Parts of a
  path that look like identifiers become `:id`; other path text is kept, so check a report before
  sharing it if your paths carry personal data. A `name` tag you set is kept as written, without
  its query.
- Event messages and image names from the cluster are included.

## Limits

- Percentiles over time and per endpoint are computed by Kaleido to within about 1 %; the totals and
  threshold results are k6's own.
- k6 writes every sample to a temporary file that Kaleido reads as it grows and deletes at the end.
  A long run at a high rate needs gigabytes of free disk.
- metrics-server renews figures every 15 s or more, so a short run has few CPU and memory points.
- Closing Kaleido or disconnecting the cluster ends the run. If Kaleido is killed outright, k6 may
  keep running.
- On Windows, stopping a run ends k6 without its summary, so thresholds are unknown.
- Not yet: CPU throttling and bottleneck findings, latency between services from the Traffic agent,
  k6 extensions, and comparing runs.

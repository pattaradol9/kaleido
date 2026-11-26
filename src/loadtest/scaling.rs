//! Autoscaling decisions and the pod counts observed during a load test.

use kube::api::DynamicObject;
use serde::{Deserialize, Serialize};

use super::record::{INTERVAL, Workload};
use crate::k8s::util;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hpa {
    pub name: String,
    pub min: Option<usize>,
    pub max: Option<usize>,
    pub targets: Vec<String>,
    utilization_resources: Vec<String>,
    pub scale_up_window_secs: Option<u64>,
    pub scale_up_policy: Option<String>,
    pub samples: Vec<HpaSample>,
    pub analysis: Option<ScalingAnalysis>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HpaSample {
    pub t: f64,
    pub desired: Option<usize>,
    pub current: Option<usize>,
    pub last_scale_at: Option<f64>,
    pub limited: Option<String>,
    pub inactive: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScalingAnalysis {
    pub load_samples: usize,
    pub created: Option<usize>,
    pub start_pods: Option<usize>,
    pub peak_pods: Option<usize>,
    pub peak_ready: Option<usize>,
    pub decisions: Vec<ScaleUp>,
    pub suggestions: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScaleUp {
    pub t: f64,
    pub reported_time: bool,
    pub from: usize,
    pub to: usize,
    pub created: Option<usize>,
    pub pods_at: Option<f64>,
    pub ready_at: Option<f64>,
    pub ready_delayed: bool,
}

fn replicas(scaler: &DynamicObject, path: &str) -> Option<usize> {
    util::i64_at(scaler, path).and_then(|n| usize::try_from(n).ok())
}

impl Hpa {
    pub fn record(&mut self, scaler: &DynamicObject, t: f64, origin_ms: i64) {
        self.name = util::name(scaler).into();
        self.min = replicas(scaler, "/spec/minReplicas").or(Some(1));
        self.max = replicas(scaler, "/spec/maxReplicas");
        let policy = util::str_at(scaler, "/spec/behavior/scaleUp/selectPolicy");
        self.scale_up_policy = (!policy.is_empty()).then(|| policy.to_string());
        self.scale_up_window_secs =
            util::i64_at(scaler, "/spec/behavior/scaleUp/stabilizationWindowSeconds").and_then(|n| n.try_into().ok());
        self.targets.clear();
        self.utilization_resources.clear();
        for metric in util::arr_at(scaler, "/spec/metrics") {
            let kind = util::vstr(metric, "/type");
            let (path, resource) = match kind {
                "Resource" => ("/resource", true),
                "ContainerResource" => ("/containerResource", true),
                "Pods" => ("/pods", false),
                "Object" => ("/object", false),
                "External" => ("/external", false),
                _ => continue,
            };
            let Some(spec) = metric.pointer(path) else { continue };
            let name = if resource {
                util::vstr(spec, "/name")
            } else {
                util::vstr(spec, "/metric/name")
            };
            let container = util::vstr(spec, "/container");
            let description = if container.is_empty() {
                name.to_string()
            } else {
                format!("{name} ({container})")
            };
            let target = match util::vstr(spec, "/target/type") {
                "Utilization" => {
                    if resource {
                        self.utilization_resources.push(name.to_string());
                    }
                    util::vi64(spec, "/target/averageUtilization").map(|value| format!("{value}% utilization"))
                }
                "AverageValue" => spec
                    .pointer("/target/averageValue")
                    .and_then(|v| v.as_str())
                    .map(|v| format!("{v} average")),
                "Value" => spec
                    .pointer("/target/value")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                _ => None,
            };
            self.targets
                .push(target.map_or_else(|| description.clone(), |target| format!("{description} · {target}")));
        }
        if let Some(cpu) = replicas(scaler, "/spec/targetCPUUtilizationPercentage") {
            self.targets.push(format!("cpu · {cpu}% utilization"));
            self.utilization_resources.push("cpu".into());
        }
        let condition = |name: &str, status: &str| {
            util::arr_at(scaler, "/status/conditions")
                .iter()
                .find(|c| util::vstr(c, "/type") == name && util::vstr(c, "/status") == status)
                .map(|c| util::vstr(c, "/reason").to_string())
        };
        let last_scale_at = util::str_at(scaler, "/status/lastScaleTime")
            .parse::<jiff::Timestamp>()
            .ok()
            .map(|time| (time.as_millisecond() - origin_ms) as f64 / 1000.0);
        self.samples.push(HpaSample {
            t,
            desired: replicas(scaler, "/status/desiredReplicas"),
            current: replicas(scaler, "/status/currentReplicas"),
            last_scale_at,
            limited: condition("ScalingLimited", "True"),
            inactive: condition("ScalingActive", "False"),
        });
    }
}

pub fn analyze_workloads(workloads: &mut [Workload], duration: f64, missed_p95: bool) {
    for workload in workloads {
        let mut scalers = std::mem::take(&mut workload.autoscalers);
        for scaler in &mut scalers {
            scaler.analysis = Some(analyze(scaler, workload, duration, missed_p95));
        }
        workload.autoscalers = scalers;
    }
}

fn analyze(hpa: &Hpa, workload: &Workload, duration: f64, missed_p95: bool) -> ScalingAnalysis {
    let in_load = |t: f64| (0.0..=duration).contains(&t);
    let samples: Vec<_> = hpa.samples.iter().filter(|sample| in_load(sample.t)).collect();
    let pods: Vec<_> = workload.samples.iter().filter(|sample| in_load(sample.t)).collect();
    let first = workload
        .samples
        .iter()
        .rfind(|sample| sample.t <= 0.0)
        .or_else(|| pods.first().copied());
    let created = |from: f64, until: f64| {
        let times = workload.pod_creations.as_ref()?;
        let count = times.iter().filter(|&&t| t >= from && t < until && in_load(t)).count();
        (count > 0 || pods.iter().any(|sample| sample.t >= from && sample.t < until)).then_some(count)
    };
    let desired_changes: Vec<_> = hpa
        .samples
        .windows(2)
        .filter_map(|pair| {
            let [before, after] = pair else { return None };
            let (from, to) = (before.desired?, after.desired?);
            if from == to {
                return None;
            }
            let reported_at = after
                .last_scale_at
                .filter(|t| Some(*t) != before.last_scale_at && *t >= before.t && *t <= after.t);
            Some((reported_at.unwrap_or(after.t), reported_at.is_some(), from, to))
        })
        .collect();
    let decisions = desired_changes
        .iter()
        .enumerate()
        .filter_map(|(index, &(t, reported_time, from, to))| {
            if to <= from || !in_load(t) {
                return None;
            }
            let next = desired_changes.get(index + 1).map_or(f64::INFINITY, |change| change.0);
            let mut observations = pods.iter().copied().filter(|sample| sample.t >= t && sample.t < next);
            let pods_at = observations
                .clone()
                .find(|sample| sample.replicas >= to)
                .map(|sample| sample.t);
            let ready_at = observations
                .clone()
                .find(|sample| sample.ready.is_some_and(|ready| ready >= to))
                .map(|sample| sample.t);
            let delay = INTERVAL.as_secs_f64() * 2.0;
            let ready_delayed = ready_at.map_or_else(
                || observations.any(|sample| sample.t - t >= delay && sample.ready.is_some()),
                |ready| ready - t >= delay,
            );
            Some(ScaleUp {
                t,
                reported_time,
                from,
                to,
                created: created(t, next),
                pods_at,
                ready_at,
                ready_delayed,
            })
        })
        .collect();
    let mut result = ScalingAnalysis {
        load_samples: samples.len(),
        created: created(0.0, f64::INFINITY),
        start_pods: first.map(|sample| sample.replicas),
        peak_pods: pods.iter().map(|sample| sample.replicas).max(),
        peak_ready: pods.iter().filter_map(|sample| sample.ready).max(),
        decisions,
        suggestions: Vec::new(),
    };
    suggestions(&mut result, hpa, workload, &samples, missed_p95);
    result
}

fn suggestions(result: &mut ScalingAnalysis, hpa: &Hpa, workload: &Workload, samples: &[&HpaSample], missed_p95: bool) {
    let mut add = |message: &str| result.suggestions.push(message.into());
    if samples.is_empty() {
        add("Collect HPA status during a representative run before changing its targets or replica limits.");
        return;
    }
    if samples.iter().any(|s| s.inactive.is_some()) {
        add(
            "ScalingActive was false during this run. Resolve the recorded HPA condition before tuning scaling behavior.",
        );
    }
    let resource_missing = |resource: &str, request: f64| {
        request <= 0.0
            && result.peak_pods.is_some_and(|pods| pods > 0)
            && hpa.utilization_resources.iter().any(|r| r == resource)
    };
    if resource_missing("cpu", workload.cpu_request) {
        add(
            "CPU utilization scaling needs CPU requests. Set requests for the containers used by the metric, then rerun and compare p95 and iteration rate.",
        );
    }
    if resource_missing("memory", workload.memory_request) {
        add(
            "Memory utilization scaling needs memory requests. Set requests for the containers used by the metric, then rerun.",
        );
    }
    if samples.windows(2).any(|pair| {
        pair.iter()
            .all(|sample| sample.limited.as_deref() == Some("TooManyReplicas"))
    }) {
        add(
            "The HPA reported a sustained replica ceiling. If latency or throughput is constrained, check node capacity, quotas and downstream headroom before raising maxReplicas in a repeat run.",
        );
    }
    if hpa.scale_up_policy.as_deref() == Some("Disabled") {
        add("Scale-up is disabled by selectPolicy. Review whether this workload should scale under load.");
    } else if samples.windows(2).any(|pair| {
        pair.iter()
            .all(|sample| sample.limited.as_deref() == Some("ScaleUpLimit"))
    }) {
        add(
            "The scale-up policy repeatedly limited replica increases. Test a less restrictive scale-up policy against the same traffic profile and compare p95.",
        );
    }
    if result.decisions.iter().any(|step| step.ready_delayed) {
        add(
            "The desired ready count lagged behind a scale-up decision. Check scheduling, image pulls and readiness probes. Test a higher minReplicas for predictable bursts if startup delay overlaps latency spikes.",
        );
    }
    if result.suggestions.is_empty() {
        if missed_p95 && result.decisions.is_empty() {
            result.suggestions.push("The HTTP p95 threshold failed without an observed scale-up. Compare HPA metrics with throughput and latency, then test a demand metric such as requests per pod or queue depth if resource usage lags demand.".into());
        } else {
            result.suggestions.push("No clear HPA tuning signal appeared in this run. Repeat with a representative traffic ramp and compare p95, iteration rate and ready replicas before changing the targets.".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loadtest::record::WorkloadSample;

    fn pods(t: f64, replicas: usize, ready: usize) -> WorkloadSample {
        WorkloadSample {
            t,
            replicas,
            ready: Some(ready),
            ..Default::default()
        }
    }

    fn desired(t: f64, count: usize, last_scale_at: Option<f64>) -> HpaSample {
        HpaSample {
            t,
            desired: Some(count),
            last_scale_at,
            ..Default::default()
        }
    }

    #[test]
    fn separates_controller_time_from_pods_created_and_ready_during_load() {
        let workload = Workload {
            cpu_request: 100.0,
            pod_creations: Some(vec![5.0, 14.0, 22.0, 35.0, 68.0]),
            samples: vec![
                pods(-2.0, 1, 1),
                pods(20.0, 2, 1),
                pods(30.0, 3, 2),
                pods(40.0, 3, 3),
                pods(70.0, 4, 4),
            ],
            ..Default::default()
        };
        let hpa = Hpa {
            samples: vec![
                desired(-2.0, 1, None),
                desired(20.0, 3, Some(12.0)),
                desired(45.0, 3, Some(12.0)),
                desired(70.0, 4, Some(66.0)),
            ],
            ..Default::default()
        };
        let result = analyze(&hpa, &workload, 60.0, false);
        assert_eq!(
            (result.start_pods, result.peak_pods, result.peak_ready, result.created),
            (Some(1), Some(3), Some(3), Some(4))
        );
        assert_eq!(
            result.decisions,
            [ScaleUp {
                t: 12.0,
                reported_time: true,
                from: 1,
                to: 3,
                created: Some(3),
                pods_at: Some(30.0),
                ready_at: Some(40.0),
                ready_delayed: true,
            }]
        );
        assert!(result.suggestions.iter().any(|s| s.contains("readiness probes")));
    }

    #[test]
    fn suggests_changing_requests_and_reviewing_replica_capacity_when_evidence_supports_it() {
        let mut first = desired(10.0, 4, None);
        first.limited = Some("TooManyReplicas".into());
        first.inactive = Some("FailedGetResourceMetric".into());
        let hpa = Hpa {
            utilization_resources: vec!["cpu".into()],
            samples: vec![first.clone(), HpaSample { t: 20.0, ..first }],
            ..Default::default()
        };
        let workload = Workload {
            samples: vec![pods(10.0, 4, 4)],
            ..Default::default()
        };
        let result = analyze(&hpa, &workload, 30.0, true);
        assert!(result.decisions.is_empty());
        assert!(result.suggestions.iter().any(|s| s.contains("CPU requests")));
        assert!(result.suggestions.iter().any(|s| s.contains("maxReplicas")));
        assert!(result.suggestions.iter().any(|s| s.contains("ScalingActive")));
    }
}

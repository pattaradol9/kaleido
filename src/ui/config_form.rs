//! Schema-driven forms for the config kinds that have a handful of standard fields: autoscalers,
//! disruption budgets, quotas, limit ranges, priority classes and admission webhooks. A form edits
//! a copy of the object's editable fields as JSON; what changed goes out as a merge patch, after
//! the schema's checks pass.

use super::margin_xy;
use eframe::egui::{self, Align, Layout, RichText, Stroke};
use serde_json::{Map, Value, json};

use super::configure::{is_cpu, is_memory, is_quota};
use super::glyph::Icon;
use super::{size, space};
use crate::theme::Palette;
use crate::theme::Weight as _;

#[derive(Clone, Copy)]
pub enum Ty {
    Text,
    /// A whole number in the range.
    Int(i64, i64),
    Choice(&'static [&'static str]),
    Bool,
    /// A whole number, or a percentage such as `50%`.
    Percent,
    Cpu,
    Memory,
    Quantity,
    /// Shown but not editable, for what the API doesn't allow changing.
    Fixed,
}

#[derive(Clone, Copy)]
pub struct Field {
    /// Relative to the group's root, or to the list item.
    path: &'static str,
    label: &'static str,
    hint: &'static str,
    ty: Ty,
    required: bool,
    /// Shares a row with the field before it.
    inline: bool,
    /// Fields cleared when this one is set.
    excludes: &'static [&'static str],
    /// Only shown while another field of the same group has this value.
    when: Option<(&'static str, &'static str)>,
    /// Only for object keys containing this text.
    only: Option<&'static str>,
}

const fn f(path: &'static str, label: &'static str, hint: &'static str, ty: Ty) -> Field {
    Field {
        path,
        label,
        hint,
        ty,
        required: false,
        inline: false,
        excludes: &[],
        when: None,
        only: None,
    }
}

impl Field {
    const fn req(self) -> Self {
        Self { required: true, ..self }
    }
    const fn inline(self) -> Self {
        Self { inline: true, ..self }
    }
    const fn excl(self, paths: &'static [&'static str]) -> Self {
        Self {
            excludes: paths,
            ..self
        }
    }
    const fn when(self, path: &'static str, value: &'static str) -> Self {
        Self {
            when: Some((path, value)),
            ..self
        }
    }
    const fn only(self, key: &'static str) -> Self {
        Self {
            only: Some(key),
            ..self
        }
    }
}

pub enum Kind {
    /// An object at the root.
    Fields(&'static [Field]),
    /// An array of objects at the root.
    List {
        fields: &'static [Field],
        noun: &'static str,
        /// Where an item's name is, for its heading.
        name: &'static str,
        template: fn() -> Value,
        /// Items can be added and removed.
        grow: bool,
        /// Items are edited only when this field has this value; others are listed as they are.
        editable: Option<(&'static str, &'static str)>,
    },
    /// An object of text values, such as a label selector.
    Map,
    /// An array of strings chosen from a list.
    Tags(&'static [&'static str]),
}

pub struct Group {
    title: &'static str,
    note: &'static str,
    root: &'static str,
    kind: Kind,
}

pub struct Schema {
    /// The top-level keys of the object the form owns.
    keys: &'static [&'static str],
    groups: &'static [Group],
    /// Cross-field rules, checked after the fields.
    rules: fn(&str, &Value) -> Vec<String>,
    /// Drops fields that no longer apply, before checking and patching.
    normalize: fn(&mut Value),
}

const CPU_MEM: &[&str] = &["cpu", "memory"];

fn no_rules(_: &str, _: &Value) -> Vec<String> {
    Vec::new()
}

fn no_normalize(_: &mut Value) {}

// ---- schemas ----

const HPA_REPLICAS: &[Field] = &[
    f("/minReplicas", "Minimum replicas", "Defaults to 1", Ty::Int(1, 100_000)).inline(),
    f(
        "/maxReplicas",
        "Maximum replicas",
        "Never scaled above this",
        Ty::Int(1, 100_000),
    )
    .req()
    .inline(),
];
const HPA_METRIC: &[Field] = &[
    f("/resource/name", "Resource", "", Ty::Choice(CPU_MEM)).req().inline(),
    f(
        "/resource/target/type",
        "Target type",
        "",
        Ty::Choice(&["Utilization", "AverageValue", "Value"]),
    )
    .req()
    .inline(),
    f(
        "/resource/target/averageUtilization",
        "Average utilization (%)",
        "Of the pods' requests",
        Ty::Int(1, 10_000),
    )
    .req()
    .when("/resource/target/type", "Utilization"),
    f(
        "/resource/target/averageValue",
        "Average value",
        "Per pod, e.g. 500m or 256Mi",
        Ty::Quantity,
    )
    .req()
    .when("/resource/target/type", "AverageValue"),
    f(
        "/resource/target/value",
        "Value",
        "In total, e.g. 2 or 1Gi",
        Ty::Quantity,
    )
    .req()
    .when("/resource/target/type", "Value"),
];
const HPA_BEHAVIOR_UP: &[Field] = &[
    f(
        "/stabilizationWindowSeconds",
        "Stabilization window (s)",
        "Defaults to 0",
        Ty::Int(0, 3600),
    )
    .inline(),
    f(
        "/selectPolicy",
        "Select policy",
        "Defaults to Max",
        Ty::Choice(&["Max", "Min", "Disabled"]),
    )
    .inline(),
];
const HPA_BEHAVIOR_DOWN: &[Field] = &[
    f(
        "/stabilizationWindowSeconds",
        "Stabilization window (s)",
        "Defaults to 300",
        Ty::Int(0, 3600),
    )
    .inline(),
    f(
        "/selectPolicy",
        "Select policy",
        "Defaults to Max",
        Ty::Choice(&["Max", "Min", "Disabled"]),
    )
    .inline(),
];
const HPA_POLICY: &[Field] = &[
    f("/type", "Type", "", Ty::Choice(&["Pods", "Percent"])).req().inline(),
    f("/value", "Value", "Pods or percent per period", Ty::Int(1, 100_000))
        .req()
        .inline(),
    f("/periodSeconds", "Period (s)", "1 to 1800", Ty::Int(1, 1800))
        .req()
        .inline(),
];

fn hpa_metric() -> Value {
    json!({"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 80}}})
}

fn hpa_policy() -> Value {
    json!({"type": "Percent", "value": 100, "periodSeconds": 60})
}

fn hpa_normalize(doc: &mut Value) {
    let Some(metrics) = doc.pointer_mut("/spec/metrics").and_then(Value::as_array_mut) else {
        return;
    };
    for m in metrics.iter_mut().filter(|m| m["type"] == "Resource") {
        let Some(target) = m.pointer_mut("/resource/target").and_then(Value::as_object_mut) else {
            continue;
        };
        let keep = match target.get("type").and_then(Value::as_str) {
            Some("Utilization") => "averageUtilization",
            Some("AverageValue") => "averageValue",
            Some("Value") => "value",
            _ => continue,
        };
        target.retain(|k, _| k == "type" || k == keep);
    }
}

fn hpa_rules(_: &str, doc: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let n = |p: &str| doc.pointer(p).and_then(Value::as_i64);
    if let (Some(min), Some(max)) = (n("/spec/minReplicas"), n("/spec/maxReplicas"))
        && min > max
    {
        out.push("The minimum replicas can't be above the maximum".to_string());
    }
    out
}

const PDB_BUDGET: &[Field] = &[
    f(
        "/minAvailable",
        "Minimum available",
        "Pods that must stay up: a number or 50%",
        Ty::Percent,
    )
    .excl(&["/maxUnavailable"])
    .inline(),
    f(
        "/maxUnavailable",
        "Maximum unavailable",
        "Pods that may be down: a number or 25%",
        Ty::Percent,
    )
    .excl(&["/minAvailable"])
    .inline(),
    f(
        "/unhealthyPodEvictionPolicy",
        "Unhealthy pod eviction",
        "Defaults to IfHealthyBudget",
        Ty::Choice(&["IfHealthyBudget", "AlwaysAllow"]),
    ),
];

fn pdb_rules(_: &str, doc: &Value) -> Vec<String> {
    let set = |p: &str| doc.pointer(p).is_some();
    if !set("/spec/minAvailable") && !set("/spec/maxUnavailable") {
        return vec!["Set the minimum available or the maximum unavailable".to_string()];
    }
    Vec::new()
}

const QUOTA_SCOPES: &[&str] = &[
    "Terminating",
    "NotTerminating",
    "BestEffort",
    "NotBestEffort",
    "PriorityClass",
];

const LIMIT_ITEM: &[Field] = &[
    f(
        "/type",
        "Type",
        "",
        Ty::Choice(&["Container", "Pod", "PersistentVolumeClaim"]),
    )
    .req(),
    f("/max/cpu", "Max CPU", "e.g. 2", Ty::Cpu).inline(),
    f("/max/memory", "Max memory", "e.g. 1Gi", Ty::Memory).inline(),
    f("/min/cpu", "Min CPU", "e.g. 50m", Ty::Cpu).inline(),
    f("/min/memory", "Min memory", "e.g. 64Mi", Ty::Memory).inline(),
    f("/default/cpu", "Default CPU limit", "", Ty::Cpu).inline(),
    f("/default/memory", "Default memory limit", "", Ty::Memory).inline(),
    f("/defaultRequest/cpu", "Default CPU request", "", Ty::Cpu).inline(),
    f("/defaultRequest/memory", "Default memory request", "", Ty::Memory).inline(),
    f(
        "/maxLimitRequestRatio/cpu",
        "Max CPU limit/request",
        "e.g. 4",
        Ty::Quantity,
    )
    .inline(),
    f(
        "/maxLimitRequestRatio/memory",
        "Max memory limit/request",
        "e.g. 2",
        Ty::Quantity,
    )
    .inline(),
    f("/max/storage", "Max storage", "Claims only", Ty::Memory).inline(),
    f("/min/storage", "Min storage", "Claims only", Ty::Memory).inline(),
];

fn limit_template() -> Value {
    json!({"type": "Container", "default": {"cpu": "500m", "memory": "256Mi"}, "defaultRequest": {"cpu": "100m", "memory": "128Mi"}})
}

const VPA_UPDATE: &[Field] = &[
    f(
        "/updateMode",
        "Update mode",
        "Off only recommends; Auto applies",
        Ty::Choice(&["Off", "Initial", "Recreate", "Auto"]),
    )
    .inline(),
    f(
        "/minReplicas",
        "Minimum replicas",
        "Kept running while updating",
        Ty::Int(1, 100_000),
    )
    .inline(),
];
const VPA_POLICY: &[Field] = &[
    f("/containerName", "Container", "* means all", Ty::Text).req().inline(),
    f("/mode", "Mode", "", Ty::Choice(&["Auto", "Off"])).inline(),
    f(
        "/controlledValues",
        "Controlled values",
        "",
        Ty::Choice(&["RequestsAndLimits", "RequestsOnly"]),
    )
    .inline(),
    f("/minAllowed/cpu", "Min CPU", "e.g. 50m", Ty::Cpu).inline(),
    f("/minAllowed/memory", "Min memory", "e.g. 64Mi", Ty::Memory).inline(),
    f("/maxAllowed/cpu", "Max CPU", "e.g. 2", Ty::Cpu).inline(),
    f("/maxAllowed/memory", "Max memory", "e.g. 4Gi", Ty::Memory).inline(),
];

fn vpa_template() -> Value {
    json!({"containerName": "*", "mode": "Auto"})
}

const PRIORITY: &[Field] = &[
    f("/value", "Value", "Can't be changed after creation", Ty::Fixed).inline(),
    f(
        "/preemptionPolicy",
        "Preemption policy",
        "Can't be changed after creation",
        Ty::Fixed,
    )
    .inline(),
    f(
        "/globalDefault",
        "Global default",
        "Used by pods without a priority class",
        Ty::Bool,
    ),
    f("/description", "Description", "", Ty::Text),
];

const WEBHOOK: &[Field] = &[
    f("/name", "Name", "", Ty::Fixed),
    f(
        "/failurePolicy",
        "Failure policy",
        "What happens when the call fails",
        Ty::Choice(&["Fail", "Ignore"]),
    )
    .inline(),
    f("/matchPolicy", "Match policy", "", Ty::Choice(&["Exact", "Equivalent"])).inline(),
    f(
        "/sideEffects",
        "Side effects",
        "",
        Ty::Choice(&["None", "NoneOnDryRun"]),
    )
    .inline(),
    f("/timeoutSeconds", "Timeout (s)", "1 to 30", Ty::Int(1, 30)).inline(),
    f(
        "/reinvocationPolicy",
        "Reinvocation",
        "",
        Ty::Choice(&["Never", "IfNeeded"]),
    )
    .only("Mutating"),
];

fn none() -> Value {
    json!({})
}

pub fn schema(key: &str) -> Option<&'static Schema> {
    static HPA: Schema = Schema {
        keys: &["spec"],
        groups: &[
            Group {
                title: "Replicas",
                note: "",
                root: "/spec",
                kind: Kind::Fields(HPA_REPLICAS),
            },
            Group {
                title: "Metrics",
                note: "Scales on the highest result across metrics. Other metric kinds are kept as they are.",
                root: "/spec/metrics",
                kind: Kind::List {
                    fields: HPA_METRIC,
                    noun: "Metric",
                    name: "/resource/name",
                    template: hpa_metric,
                    grow: true,
                    editable: Some(("/type", "Resource")),
                },
            },
            Group {
                title: "Scale up",
                note: "",
                root: "/spec/behavior/scaleUp",
                kind: Kind::Fields(HPA_BEHAVIOR_UP),
            },
            Group {
                title: "Scale-up policies",
                note: "",
                root: "/spec/behavior/scaleUp/policies",
                kind: Kind::List {
                    fields: HPA_POLICY,
                    noun: "Policy",
                    name: "/type",
                    template: hpa_policy,
                    grow: true,
                    editable: None,
                },
            },
            Group {
                title: "Scale down",
                note: "",
                root: "/spec/behavior/scaleDown",
                kind: Kind::Fields(HPA_BEHAVIOR_DOWN),
            },
            Group {
                title: "Scale-down policies",
                note: "",
                root: "/spec/behavior/scaleDown/policies",
                kind: Kind::List {
                    fields: HPA_POLICY,
                    noun: "Policy",
                    name: "/type",
                    template: hpa_policy,
                    grow: true,
                    editable: None,
                },
            },
        ],
        rules: hpa_rules,
        normalize: hpa_normalize,
    };
    static PDB: Schema = Schema {
        keys: &["spec"],
        groups: &[
            Group {
                title: "Budget",
                note: "",
                root: "/spec",
                kind: Kind::Fields(PDB_BUDGET),
            },
            Group {
                title: "Selected pods",
                note: "Labels the pods must all have.",
                root: "/spec/selector/matchLabels",
                kind: Kind::Map,
            },
        ],
        rules: pdb_rules,
        normalize: no_normalize,
    };
    static QUOTA: Schema = Schema {
        keys: &["spec"],
        groups: &[Group {
            title: "Scopes",
            note: "The quota counts only objects in these scopes. None means everything.",
            root: "/spec/scopes",
            kind: Kind::Tags(QUOTA_SCOPES),
        }],
        rules: no_rules,
        normalize: no_normalize,
    };
    static LIMITS: Schema = Schema {
        keys: &["spec"],
        groups: &[Group {
            title: "Limits",
            note: "Defaults and bounds applied to each object of the type in the namespace.",
            root: "/spec/limits",
            kind: Kind::List {
                fields: LIMIT_ITEM,
                noun: "Limit",
                name: "/type",
                template: limit_template,
                grow: true,
                editable: None,
            },
        }],
        rules: no_rules,
        normalize: no_normalize,
    };
    static VPA: Schema = Schema {
        keys: &["spec"],
        groups: &[
            Group {
                title: "Update policy",
                note: "",
                root: "/spec/updatePolicy",
                kind: Kind::Fields(VPA_UPDATE),
            },
            Group {
                title: "Container policies",
                note: "",
                root: "/spec/resourcePolicy/containerPolicies",
                kind: Kind::List {
                    fields: VPA_POLICY,
                    noun: "Container",
                    name: "/containerName",
                    template: vpa_template,
                    grow: true,
                    editable: None,
                },
            },
        ],
        rules: no_rules,
        normalize: no_normalize,
    };
    static PRIORITY_CLASS: Schema = Schema {
        keys: &["value", "globalDefault", "description", "preemptionPolicy"],
        groups: &[Group {
            title: "Priority class",
            note: "",
            root: "",
            kind: Kind::Fields(PRIORITY),
        }],
        rules: no_rules,
        normalize: no_normalize,
    };
    static WEBHOOKS: Schema = Schema {
        keys: &["webhooks"],
        groups: &[Group {
            title: "Webhooks",
            note: "Rules and client settings are edited in YAML.",
            root: "/webhooks",
            kind: Kind::List {
                fields: WEBHOOK,
                noun: "Webhook",
                name: "/name",
                template: none,
                grow: false,
                editable: None,
            },
        }],
        rules: no_rules,
        normalize: no_normalize,
    };
    match key {
        "HorizontalPodAutoscaler.autoscaling" => Some(&HPA),
        "PodDisruptionBudget.policy" => Some(&PDB),
        "ResourceQuota" => Some(&QUOTA),
        "LimitRange" => Some(&LIMITS),
        "VerticalPodAutoscaler.autoscaling.k8s.io" => Some(&VPA),
        "PriorityClass.scheduling.k8s.io" => Some(&PRIORITY_CLASS),
        "MutatingWebhookConfiguration.admissionregistration.k8s.io"
        | "ValidatingWebhookConfiguration.admissionregistration.k8s.io" => Some(&WEBHOOKS),
        _ => None,
    }
}

/// The part of an object the form edits.
pub fn load(schema: &Schema, data: &Value) -> Value {
    let mut doc = Map::new();
    for k in schema.keys {
        if let Some(v) = data.get(*k) {
            doc.insert((*k).to_string(), v.clone());
        }
    }
    Value::Object(doc)
}

/// The form's document with fields that no longer apply dropped.
pub fn effective(schema: &Schema, doc: &Value) -> Value {
    let mut out = doc.clone();
    (schema.normalize)(&mut out);
    out
}

/// A JSON merge patch that turns `base` into `now`; arrays go whole.
pub fn diff(base: &Value, now: &Value) -> Value {
    match (base, now) {
        (Value::Object(a), Value::Object(b)) => {
            let mut out = Map::new();
            for (k, v) in b {
                match a.get(k) {
                    Some(old) if old == v => {}
                    Some(old) => {
                        out.insert(k.clone(), diff(old, v));
                    }
                    None => {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
            for k in a.keys().filter(|k| !b.contains_key(*k)) {
                out.insert(k.clone(), Value::Null);
            }
            Value::Object(out)
        }
        _ => now.clone(),
    }
}

/// Merges `extra` into `into`, object by object.
pub fn merge(into: &mut Value, extra: Value) {
    match (into, extra) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(&k) {
                    Some(existing) => merge(existing, v),
                    None => {
                        a.insert(k, v);
                    }
                }
            }
        }
        (slot, extra) => *slot = extra,
    }
}

// ---- reading and writing the document ----

fn at<'a>(doc: &'a Value, ptr: &str) -> Option<&'a Value> {
    if ptr.is_empty() { Some(doc) } else { doc.pointer(ptr) }
}

fn set_at(root: &mut Value, ptr: &str, v: Value) {
    let segs: Vec<&str> = ptr.split('/').filter(|s| !s.is_empty()).collect();
    let mut cur = root;
    for (n, seg) in segs.iter().enumerate() {
        let last = n + 1 == segs.len();
        if let Value::Array(a) = cur {
            let Some(item) = seg.parse::<usize>().ok().filter(|i| *i < a.len()) else {
                return;
            };
            if last {
                a[item] = v;
                return;
            }
            cur = &mut a[item];
            continue;
        }
        if !cur.is_object() {
            *cur = Value::Object(Map::new());
        }
        let Some(map) = cur.as_object_mut() else { return };
        if last {
            map.insert((*seg).to_string(), v);
            return;
        }
        cur = map
            .entry((*seg).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
}

/// Removes the value, and any objects it leaves empty, except the top-level ones.
fn remove_at(root: &mut Value, ptr: &str) {
    let segs: Vec<&str> = ptr.split('/').filter(|s| !s.is_empty()).collect();
    fn go(cur: &mut Value, segs: &[&str], depth: usize) {
        match cur {
            Value::Array(a) => {
                if let Some(item) = segs.first().and_then(|s| s.parse::<usize>().ok())
                    && let Some(child) = a.get_mut(item)
                    && segs.len() > 1
                {
                    go(child, &segs[1..], depth + 1);
                }
            }
            Value::Object(m) => {
                if segs.len() == 1 {
                    m.remove(segs[0]);
                } else if let Some(child) = m.get_mut(segs[0]) {
                    go(child, &segs[1..], depth + 1);
                    if depth >= 1 && matches!(child, Value::Object(o) if o.is_empty()) {
                        m.remove(segs[0]);
                    }
                }
            }
            _ => {}
        }
    }
    if !segs.is_empty() {
        go(root, &segs, 0);
    }
}

fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

fn is_percent(text: &str) -> bool {
    let digits = text.strip_suffix('%').unwrap_or(text);
    !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && (digits.len() == text.len() || digits.parse::<u32>().is_ok_and(|n| n <= 100))
}

/// What is wrong with a field's value, if anything.
fn check(f: &Field, v: Option<&Value>) -> Option<String> {
    let text = text_of(v);
    let text = text.trim();
    if text.is_empty() {
        return f.required.then(|| format!("{} can't be empty", f.label));
    }
    match f.ty {
        Ty::Int(min, max) => match v.and_then(Value::as_i64) {
            Some(n) if (min..=max).contains(&n) => None,
            Some(_) => Some(format!("{} must be between {min} and {max}", f.label)),
            None => Some(format!("{} must be a whole number", f.label)),
        },
        Ty::Percent => (!is_percent(text)).then(|| format!("{} must be a number or a percentage like 50%", f.label)),
        Ty::Cpu => (!is_cpu(text)).then(|| format!("{} \"{text}\" isn't a quantity like 250m or 1", f.label)),
        Ty::Memory => (!is_memory(text)).then(|| format!("{} \"{text}\" isn't a quantity like 256Mi or 1Gi", f.label)),
        Ty::Quantity => {
            (!is_quota(text)).then(|| format!("{} \"{text}\" isn't a quantity like 500m, 2 or 1Gi", f.label))
        }
        Ty::Choice(options) => {
            (!options.contains(&text)).then(|| format!("{} must be one of {}", f.label, options.join(", ")))
        }
        Ty::Text | Ty::Bool | Ty::Fixed => None,
    }
}

fn visible(f: &Field, key: &str, doc: &Value, base: &str) -> bool {
    f.only.is_none_or(|k| key.contains(k))
        && f.when
            .is_none_or(|(path, value)| at(doc, &format!("{base}{path}")).and_then(Value::as_str) == Some(value))
}

fn item_editable(editable: Option<(&str, &str)>, doc: &Value, base: &str) -> bool {
    editable.is_none_or(|(path, value)| at(doc, &format!("{base}{path}")).and_then(Value::as_str) == Some(value))
}

fn fields_problems(fields: &[Field], key: &str, doc: &Value, base: &str, heading: &str, out: &mut Vec<String>) {
    for f in fields.iter().filter(|f| visible(f, key, doc, base)) {
        if let Some(problem) = check(f, at(doc, &format!("{base}{}", f.path))) {
            out.push(if heading.is_empty() {
                problem
            } else {
                format!("{heading}: {problem}")
            });
        }
    }
}

/// Everything that must be fixed before the form can be applied.
pub fn problems(schema: &Schema, key: &str, doc: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for g in schema.groups {
        match &g.kind {
            Kind::Fields(fields) => fields_problems(fields, key, doc, g.root, "", &mut out),
            Kind::List {
                fields, noun, editable, ..
            } => {
                for i in 0..at(doc, g.root).and_then(Value::as_array).map_or(0, Vec::len) {
                    let base = format!("{}/{i}", g.root);
                    if item_editable(*editable, doc, &base) {
                        fields_problems(fields, key, doc, &base, &format!("{noun} {}", i + 1), &mut out);
                    }
                }
            }
            Kind::Map => {
                if let Some(map) = at(doc, g.root).and_then(Value::as_object) {
                    for (k, v) in map {
                        if k.trim().is_empty() || text_of(Some(v)).is_empty() {
                            out.push(format!("{}: \"{k}\" needs a name and a value", g.title));
                        }
                    }
                }
            }
            Kind::Tags(_) => {}
        }
    }
    out.extend((schema.rules)(key, doc));
    out
}

// ---- drawing ----

/// Gives the form's fields one look: a step below the card they sit in, with a visible edge.
pub fn style(ui: &mut egui::Ui, p: &Palette) {
    let v = ui.visuals_mut();
    v.extreme_bg_color = p.bg;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.tint(p.text, p.border, 0.3));
    v.selection.stroke = Stroke::new(1.5, p.accent);
}

pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(super::radius::L)
        .inner_margin(margin_xy(space::L, space::M))
}

fn caption(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.label(RichText::new(text).size(12.0).color(p.muted));
}

/// One field: its caption above, the control below, `width` wide.
fn control(ui: &mut egui::Ui, doc: &mut Value, was: &Value, ptr: &str, f: &Field, width: f32, p: &Palette) {
    ui.allocate_ui_with_layout(egui::vec2(width, 0.0), Layout::top_down(Align::LEFT), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = space::XS;
        let label = ui.label(RichText::new(f.label).size(12.0).color(p.muted));
        if !f.hint.is_empty() {
            label.on_hover_text(f.hint);
        }
        let changed_from = at(was, ptr) != at(doc, ptr);
        let mut set: Option<Option<Value>> = None;
        let rect = match f.ty {
            Ty::Fixed => {
                let text = text_of(at(doc, ptr));
                let shown = if text.is_empty() { "—".to_string() } else { text };
                ui.allocate_ui_with_layout(
                    egui::vec2(width, size::CONTROL),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(egui::Label::new(RichText::new(&shown).monospace().color(p.text)).truncate())
                            .on_hover_text(&shown)
                    },
                )
                .response
                .rect
            }
            Ty::Bool => {
                let mut on = at(doc, ptr).and_then(Value::as_bool).unwrap_or(false);
                let r = ui
                    .allocate_ui_with_layout(
                        egui::vec2(width, size::CONTROL),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            let label = if on { "Yes" } else { "No" };
                            super::checkbox(ui, &mut on, label, p)
                        },
                    )
                    .inner;
                if r.changed() {
                    set = Some(Some(json!(on)));
                }
                r.rect
            }
            Ty::Choice(options) => {
                let current = text_of(at(doc, ptr));
                let label = if current.is_empty() { "Not set" } else { &current };
                let r = super::select(ui, label, width, p, |ui| {
                    if !f.required && ui.selectable_label(current.is_empty(), "Not set").clicked() {
                        set = Some(None);
                        ui.close();
                    }
                    for option in options {
                        if ui.selectable_label(current == *option, *option).clicked() {
                            set = Some(Some(json!(option)));
                            ui.close();
                        }
                    }
                });
                r.rect
            }
            _ => {
                let mut text = text_of(at(doc, ptr));
                let r = ui.add(
                    super::text_edit(&mut text, f.hint, width)
                        .id_salt(ptr)
                        .font(egui::TextStyle::Monospace),
                );
                if r.changed() {
                    set = Some(match (text.trim(), f.ty) {
                        ("", _) => None,
                        (t, Ty::Int(..)) => Some(t.parse::<i64>().map_or_else(|_| json!(t), |n| json!(n))),
                        (t, Ty::Percent) if t.chars().all(|c| c.is_ascii_digit()) => {
                            Some(json!(t.parse::<i64>().unwrap_or(0)))
                        }
                        (t, _) => Some(json!(t)),
                    });
                }
                r.rect
            }
        };
        if changed_from {
            ui.painter().rect_stroke(
                rect,
                super::radius::M,
                Stroke::new(1.5, p.accent),
                egui::StrokeKind::Inside,
            );
        }
        match set {
            Some(Some(v)) => {
                set_at(doc, ptr, v);
                // The paths this one replaces are the other half of an either/or.
                let base = ptr.strip_suffix(f.path).unwrap_or("");
                for other in f.excludes {
                    remove_at(doc, &format!("{base}{other}"));
                }
            }
            Some(None) => remove_at(doc, ptr),
            None => {}
        }
    });
}

/// The fields of one object or list item, `inline` ones side by side.
fn fields(ui: &mut egui::Ui, doc: &mut Value, was: &Value, key: &str, list: &[Field], base: &str, p: &Palette) {
    let shown: Vec<&Field> = list.iter().filter(|f| visible(f, key, doc, base)).collect();
    let mut i = 0;
    while i < shown.len() {
        let mut j = i + 1;
        while j < shown.len() && shown[j].inline {
            j += 1;
        }
        // Rows hold at most two fields, so each stays wide enough for its value in a narrow drawer.
        let row = &shown[i..j.min(i + 2)];
        j = i + row.len();
        let gap = space::S;
        let width = (ui.available_width() - gap * (row.len() as f32 - 1.0)) / row.len() as f32;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for f in row {
                control(ui, doc, was, &format!("{base}{}", f.path), f, width, p);
            }
        });
        i = j;
    }
}

pub fn show(ui: &mut egui::Ui, schema: &Schema, key: &str, doc: &mut Value, was: &Value, p: &Palette) {
    for (gi, g) in schema.groups.iter().enumerate() {
        match &g.kind {
            Kind::Fields(list) => {
                if !list.iter().any(|f| f.only.is_none_or(|k| key.contains(k))) {
                    continue;
                }
                super::section(ui, g.title, p);
                note(ui, g.note, p);
                card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = space::M;
                    fields(ui, doc, was, key, list, g.root, p);
                });
            }
            Kind::List {
                fields: list,
                noun,
                name,
                template,
                grow,
                editable,
            } => {
                let count = at(doc, g.root).and_then(Value::as_array).map_or(0, Vec::len);
                super::section(ui, &format!("{}  ·  {count}", g.title), p);
                note(ui, g.note, p);
                let mut remove = None;
                for i in 0..count {
                    let base = format!("{}/{i}", g.root);
                    let title = match text_of(at(doc, &format!("{base}{name}"))) {
                        t if t.is_empty() => format!("{noun} {}", i + 1),
                        t => format!("{noun} {}  ·  {t}", i + 1),
                    };
                    let edit = item_editable(*editable, doc, &base);
                    card_frame(p).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = space::M;
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(RichText::new(title).semibold()).truncate());
                            if *grow {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if super::icon_button(ui, Icon::Close, "Remove", p).clicked() {
                                        remove = Some(i);
                                    }
                                });
                            }
                        });
                        if edit {
                            fields(ui, doc, was, key, list, &base, p);
                        } else {
                            let kind = text_of(at(doc, &format!("{base}/type")));
                            caption(ui, &format!("A {kind} metric; edit it in YAML"), p);
                        }
                    });
                    ui.add_space(space::S);
                }
                if let Some(i) = remove
                    && let Some(items) = doc.pointer_mut(g.root).and_then(Value::as_array_mut)
                {
                    items.remove(i);
                    if items.is_empty() {
                        remove_at(doc, g.root);
                    }
                }
                if *grow
                    && ui
                        .add(super::Button::new(format!("Add {}", noun.to_lowercase()), p).icon(Icon::Plus))
                        .clicked()
                {
                    match doc.pointer_mut(g.root).and_then(Value::as_array_mut) {
                        Some(items) => items.push(template()),
                        None => set_at(doc, g.root, json!([template()])),
                    }
                }
            }
            Kind::Map => {
                super::section(ui, g.title, p);
                note(ui, g.note, p);
                card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = space::S;
                    map(ui, doc, was, g.root, (gi, "map"), p);
                });
            }
            Kind::Tags(options) => {
                super::section(ui, g.title, p);
                note(ui, g.note, p);
                let mut chosen: Vec<String> = at(doc, g.root)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let before = chosen.clone();
                ui.horizontal_wrapped(|ui| {
                    for option in *options {
                        let on = chosen.iter().any(|c| c == option);
                        if ui.selectable_label(on, *option).clicked() {
                            if on {
                                chosen.retain(|c| c != option);
                            } else {
                                chosen.push((*option).to_string());
                            }
                        }
                    }
                });
                if chosen != before {
                    if chosen.is_empty() {
                        remove_at(doc, g.root);
                    } else {
                        set_at(doc, g.root, json!(chosen));
                    }
                }
            }
        }
    }
}

fn note(ui: &mut egui::Ui, text: &str, p: &Palette) {
    if !text.is_empty() {
        ui.add_space(space::XXS);
        ui.label(RichText::new(text).size(12.0).color(p.muted));
    }
    ui.add_space(space::S);
}

/// Text values by name: each is edited in place, removed, or a new pair is added below.
fn map(ui: &mut egui::Ui, doc: &mut Value, was: &Value, root: &str, id: (usize, &str), p: &Palette) {
    let entries: Vec<(String, String)> = at(doc, root)
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), text_of(Some(v)))).collect())
        .unwrap_or_default();
    let mut remove = None;
    let width = ui.available_width();
    let key_width = (width * 0.38).clamp(80.0, 240.0);
    let value_width = (width - key_width - 28.0 - 2.0 * space::S).max(80.0);
    for (k, v) in &entries {
        let ptr = format!("{root}/{}", k.replace('~', "~0").replace('/', "~1"));
        let mut text = v.clone();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.allocate_ui_with_layout(
                egui::vec2(key_width, size::CONTROL),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(egui::Label::new(RichText::new(k).monospace()).truncate());
                },
            );
            let r = ui.add(
                super::text_edit(&mut text, "value", value_width)
                    .id_salt((id, k))
                    .font(egui::TextStyle::Monospace),
            );
            if r.changed() {
                set_at(doc, &ptr, json!(text));
            }
            if at(was, &ptr) != at(doc, &ptr) {
                ui.painter().rect_stroke(
                    r.rect,
                    super::radius::M,
                    Stroke::new(1.5, p.accent),
                    egui::StrokeKind::Inside,
                );
            }
            if super::icon_button(ui, Icon::Close, "Remove", p).clicked() {
                remove = Some(k.clone());
            }
        });
    }
    if let Some(k) = remove {
        remove_at(doc, &format!("{root}/{}", k.replace('~', "~0").replace('/', "~1")));
    }
    // Under the form's own id, which carries the object (see `configure::show`), so a pair half
    // typed into one object's form doesn't turn up in the next object's.
    let slot = ui.scope_id().with(("config-form-new", id, root));
    let (mut name, mut value) = ui
        .data_mut(|d| d.get_temp::<(String, String)>(slot))
        .unwrap_or_default();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        ui.add(
            super::text_edit(&mut name, "name", key_width)
                .id_salt((id, "new-name"))
                .font(egui::TextStyle::Monospace),
        );
        ui.add(
            super::text_edit(&mut value, "value", value_width)
                .id_salt((id, "new-value"))
                .font(egui::TextStyle::Monospace),
        );
        let ready = !name.trim().is_empty() && !value.is_empty();
        if ui
            .add_enabled(
                ready,
                super::Button::new("", p)
                    .icon(Icon::Plus)
                    .name("Add")
                    .min_width(size::CONTROL),
            )
            .on_hover_text("Add")
            .clicked()
        {
            let ptr = format!("{root}/{}", name.trim().replace('~', "~0").replace('/', "~1"));
            set_at(doc, &ptr, json!(value));
            name.clear();
            value.clear();
        }
    });
    ui.data_mut(|d| d.insert_temp(slot, (name, value)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hpa() -> Value {
        json!({"spec": {
            "scaleTargetRef": {"kind": "Deployment", "name": "web"},
            "minReplicas": 2, "maxReplicas": 5,
            "metrics": [
                {"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 70}}},
                {"type": "Pods", "pods": {"metric": {"name": "qps"}, "target": {"type": "AverageValue", "averageValue": "10"}}},
            ],
        }})
    }

    #[test]
    fn untouched_doc_diffs_to_nothing() {
        let s = schema("HorizontalPodAutoscaler.autoscaling").unwrap();
        let doc = hpa();
        assert_eq!(diff(&doc, &effective(s, &doc)), json!({}));
        assert!(problems(s, "HorizontalPodAutoscaler.autoscaling", &doc).is_empty());
    }

    #[test]
    fn changing_the_target_type_drops_the_old_target_field() {
        let s = schema("HorizontalPodAutoscaler.autoscaling").unwrap();
        let base = hpa();
        let mut doc = base.clone();
        set_at(&mut doc, "/spec/metrics/0/resource/target/type", json!("AverageValue"));
        let key = "HorizontalPodAutoscaler.autoscaling";
        // The new target still needs its value before it can be applied.
        assert_eq!(problems(s, key, &effective(s, &doc)).len(), 1);
        set_at(&mut doc, "/spec/metrics/0/resource/target/averageValue", json!("500m"));
        let now = effective(s, &doc);
        assert!(problems(s, key, &now).is_empty());
        let patch = diff(&base, &now);
        assert_eq!(
            patch["spec"]["metrics"][0]["resource"]["target"],
            json!({"type": "AverageValue", "averageValue": "500m"})
        );
        assert_eq!(patch["spec"]["metrics"][1]["type"], json!("Pods"));
    }

    #[test]
    fn bounds_and_either_or_rules() {
        let key = "HorizontalPodAutoscaler.autoscaling";
        let s = schema(key).unwrap();
        let mut doc = hpa();
        set_at(&mut doc, "/spec/minReplicas", json!(9));
        assert_eq!(problems(s, key, &doc).len(), 1);
        set_at(&mut doc, "/spec/maxReplicas", json!("many"));
        assert!(problems(s, key, &doc).iter().any(|p| p.contains("whole number")));

        let key = "PodDisruptionBudget.policy";
        let s = schema(key).unwrap();
        let mut pdb = json!({"spec": {"minAvailable": "50%", "selector": {"matchLabels": {"app": "web"}}}});
        assert!(problems(s, key, &pdb).is_empty());
        remove_at(&mut pdb, "/spec/minAvailable");
        assert_eq!(problems(s, key, &pdb).len(), 1);
        set_at(&mut pdb, "/spec/maxUnavailable", json!("150%"));
        assert_eq!(problems(s, key, &pdb).len(), 1);
    }

    #[test]
    fn removing_a_field_prunes_emptied_objects_but_not_the_top() {
        let mut doc = json!({"spec": {"behavior": {"scaleUp": {"selectPolicy": "Min"}}, "maxReplicas": 3}});
        remove_at(&mut doc, "/spec/behavior/scaleUp/selectPolicy");
        assert_eq!(doc, json!({"spec": {"maxReplicas": 3}}));
        remove_at(&mut doc, "/spec/maxReplicas");
        assert_eq!(doc, json!({"spec": {}}));
    }
}

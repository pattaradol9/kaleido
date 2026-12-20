//! The Configure tab of the details drawer: a form for what people change most on a workload
//! (replicas, images, command, args, environment and resources) and on config objects (config map
//! and secret values, quotas, autoscaler limits and disruption budgets), sent as one merge patch,
//! so a routine change doesn't need a trip through the YAML editor.

use super::margin_xy;
use std::collections::BTreeSet;

use base64::Engine;
use eframe::egui::{self, Align, Layout, Margin, RichText, Stroke};
use kube::api::DynamicObject;
use serde_json::{Map, Value, json};

use super::config_form;
use super::glyph::Icon;
use super::{section, size, space};
use crate::app::{Action, ObjRef, Op};
use crate::k8s::conn::Connection;
use crate::k8s::kinds;
use crate::k8s::util::{self, arr_at, varr, vstr};
use crate::theme::Palette;
use crate::theme::Weight as _;

const CONTAINERS: &str = "/spec/template/spec/containers";

/// Kinds with a Configure tab, when the user may patch them.
pub fn supports(conn: &Connection, key: &str) -> bool {
    (matches!(
        key,
        "Deployment.apps" | "StatefulSet.apps" | "DaemonSet.apps" | "ConfigMap" | "Secret" | "ResourceQuota"
    ) || config_form::schema(key).is_some())
        && conn.resource(key).is_some_and(|r| r.can("patch"))
}

/// What the Edit button promises for this kind.
pub fn edit_hint(key: &str) -> &'static str {
    match key {
        "ConfigMap" => "Change the values in this config map",
        "Secret" => "Change the values in this secret",
        "ResourceQuota" => "Change the hard limits and scopes",
        "HorizontalPodAutoscaler.autoscaling" => "Change replicas, metrics and scaling behaviour",
        "PodDisruptionBudget.policy" => "Change how many pods must stay up",
        "LimitRange" => "Change default and maximum sizes",
        "VerticalPodAutoscaler.autoscaling.k8s.io" => "Change the update mode and container bounds",
        "PriorityClass.scheduling.k8s.io" => "Change the default flag and description",
        k if k.contains("WebhookConfiguration") => "Change failure policy and timeouts",
        _ => "Change replicas, images, command, args, environment and resources",
    }
}

#[derive(Clone, Copy, PartialEq)]
enum DataKind {
    ConfigMap,
    Secret,
    Quota,
}

impl DataKind {
    fn of(key: &str) -> Option<Self> {
        match key {
            "ConfigMap" => Some(Self::ConfigMap),
            "Secret" => Some(Self::Secret),
            "ResourceQuota" => Some(Self::Quota),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::ConfigMap | Self::Secret => "Data",
            Self::Quota => "Hard limits",
        }
    }
}

/// The key/value pairs of a config map, a secret or a quota.
#[derive(Clone, PartialEq)]
struct DataForm {
    kind: DataKind,
    entries: Vec<Entry>,
}

#[derive(Clone, PartialEq)]
struct Entry {
    key: String,
    /// The text as edited; for a binary secret value, the stored base64, which is not editable.
    value: String,
    binary: bool,
    /// Added in this form, so its key is still being typed.
    fresh: bool,
}

/// Characters a config map or secret key may hold.
fn is_data_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 253
        && key != "."
        && key != ".."
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl DataForm {
    fn load(kind: DataKind, obj: &DynamicObject) -> Self {
        let path = if kind == DataKind::Quota { "/spec/hard" } else { "/data" };
        let entries = util::get(obj, path)
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(key, v)| {
                        let text = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
                        let (value, binary) = if kind == DataKind::Secret {
                            match base64::engine::general_purpose::STANDARD
                                .decode(&text)
                                .ok()
                                .and_then(|b| String::from_utf8(b).ok())
                            {
                                Some(decoded) => (decoded, false),
                                None => (text, true),
                            }
                        } else {
                            (text, false)
                        };
                        Entry {
                            key: key.clone(),
                            value,
                            binary,
                            fresh: false,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self { kind, entries }
    }

    /// The merge patch for what differs from `base`: changed values, and `null` for removed keys.
    fn patch(&self, base: &DataForm) -> Value {
        let mut map = Map::new();
        for e in &self.entries {
            if e.binary {
                continue;
            }
            let key = e.key.trim();
            if base
                .entries
                .iter()
                .any(|b| b.key == key && b.value == e.value && !b.binary)
            {
                continue;
            }
            let value = match self.kind {
                DataKind::Secret => json!(base64::engine::general_purpose::STANDARD.encode(&e.value)),
                _ => json!(e.value),
            };
            map.insert(key.into(), value);
        }
        for b in &base.entries {
            if !self.entries.iter().any(|e| e.key.trim() == b.key) {
                map.insert(b.key.clone(), Value::Null);
            }
        }
        match self.kind {
            DataKind::Quota => json!({"spec": {"hard": map}}),
            _ => json!({"data": map}),
        }
    }
}

#[derive(Clone, PartialEq)]
struct Form {
    /// `None` for kinds without replicas (DaemonSets).
    replicas: Option<i64>,
    containers: Vec<ContainerForm>,
    data: Option<DataForm>,
    /// The fields of a config kind with a standard schema; see [`super::config_form`].
    doc: Option<Value>,
}

#[derive(Clone, PartialEq)]
struct ContainerForm {
    name: String,
    image: String,
    command: Vec<String>,
    args: Vec<String>,
    env: Vec<EnvVar>,
    requests: Resources,
    limits: Resources,
}

#[derive(Clone, PartialEq, Default)]
struct Resources {
    cpu: String,
    memory: String,
}

#[derive(Clone, PartialEq)]
struct EnvVar {
    name: String,
    value: String,
    /// A `valueFrom` reference, kept as it is: the form shows it but doesn't edit it.
    from: Option<Value>,
}

impl Resources {
    fn load(c: &Value, field: &str) -> Self {
        Self {
            cpu: vstr(c, &format!("/resources/{field}/cpu")).to_string(),
            memory: vstr(c, &format!("/resources/{field}/memory")).to_string(),
        }
    }
}

impl Form {
    fn load(key: &str, obj: &DynamicObject) -> Self {
        let containers = arr_at(obj, CONTAINERS)
            .iter()
            .map(|c| ContainerForm {
                name: vstr(c, "/name").to_string(),
                image: vstr(c, "/image").to_string(),
                command: varr(c, "/command")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
                args: varr(c, "/args")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
                env: varr(c, "/env")
                    .iter()
                    .map(|e| EnvVar {
                        name: vstr(e, "/name").to_string(),
                        value: vstr(e, "/value").to_string(),
                        from: e.get("valueFrom").cloned(),
                    })
                    .collect(),
                requests: Resources::load(c, "requests"),
                limits: Resources::load(c, "limits"),
            })
            .collect();
        Self {
            replicas: kinds::is_scalable(key).then(|| util::i64_at(obj, "/spec/replicas").unwrap_or(1)),
            containers,
            data: DataKind::of(key).map(|kind| DataForm::load(kind, obj)),
            doc: config_form::schema(key).map(|s| config_form::load(s, &obj.data)),
        }
    }
}

impl ContainerForm {
    /// The container spec `c` with this form's values written over it; every other field is kept.
    fn apply(&self, base: &Self, mut c: Value) -> Value {
        let Some(spec) = c.as_object_mut() else { return c };
        if self.image != base.image {
            spec.insert("image".into(), json!(self.image.trim()));
        }
        for (field, value, old) in [
            ("command", &self.command, &base.command),
            ("args", &self.args, &base.args),
        ] {
            if value == old {
                continue;
            }
            if value.is_empty() {
                spec.remove(field);
            } else {
                spec.insert(field.into(), json!(value));
            }
        }
        if self.env != base.env {
            let env: Vec<Value> = self
                .env
                .iter()
                .filter(|e| !e.name.trim().is_empty())
                .map(|e| match &e.from {
                    Some(from) => json!({"name": e.name.trim(), "valueFrom": from}),
                    None => json!({"name": e.name.trim(), "value": e.value}),
                })
                .collect();
            if env.is_empty() {
                spec.remove("env");
            } else {
                spec.insert("env".into(), Value::Array(env));
            }
        }
        let mut resources = spec
            .get("resources")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (field, values, original) in [
            ("requests", &self.requests, &base.requests),
            ("limits", &self.limits, &base.limits),
        ] {
            let mut map: Map<String, Value> = resources
                .get(field)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (name, value, old) in [
                ("cpu", &values.cpu, &original.cpu),
                ("memory", &values.memory, &original.memory),
            ] {
                if value == old {
                    continue;
                }
                match value.trim() {
                    "" => map.remove(name),
                    v => map.insert(name.into(), json!(v)),
                };
            }
            if map.is_empty() {
                resources.remove(field);
            } else {
                resources.insert(field.into(), Value::Object(map));
            }
        }
        if resources.is_empty() {
            spec.remove("resources");
        } else {
            spec.insert("resources".into(), Value::Object(resources));
        }
        c
    }
}

/// The form's state while the drawer shows one workload: what was loaded and what is edited.
pub struct Editor {
    key: String,
    base: Form,
    form: Form,
    /// Secret entries (by position) whose value is shown in the clear.
    shown: BTreeSet<usize>,
    /// Immutable config maps and secrets can't be patched at all.
    immutable: bool,
}

impl Editor {
    pub fn new(key: &str, obj: &DynamicObject) -> Self {
        let form = Form::load(key, obj);
        Self {
            key: key.to_string(),
            base: form.clone(),
            form,
            shown: BTreeSet::new(),
            immutable: util::get(obj, "/immutable").and_then(Value::as_bool).unwrap_or(false),
        }
    }

    fn dirty(&self) -> bool {
        self.form != self.base
    }

    /// Follows the object as the cluster changes it, unless that would throw away edits. True when
    /// the cluster changed under unsaved edits.
    fn sync(&mut self, obj: &DynamicObject) -> bool {
        let fresh = Form::load(&self.key, obj);
        if fresh == self.base {
            return false;
        }
        // An applied change comes back as exactly what the form holds.
        if !self.dirty() || fresh == self.form {
            self.base = fresh.clone();
            self.form = fresh;
            return false;
        }
        true
    }

    fn reset(&mut self, obj: &DynamicObject) {
        *self = Self::new(&self.key, obj);
    }

    /// What has to be fixed before the form can be applied.
    fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.immutable {
            out.push("This object is immutable; delete and recreate it to change it".to_string());
        }
        if let Some(data) = &self.form.data {
            let mut seen = BTreeSet::new();
            for e in &data.entries {
                let key = e.key.trim();
                if data.kind != DataKind::Quota && !is_data_key(key) {
                    out.push(if key.is_empty() {
                        "A key has no name".to_string()
                    } else {
                        format!("\"{key}\" isn't a valid key; use letters, digits, - _ and .")
                    });
                } else if key.is_empty() {
                    out.push("A limit has no name".to_string());
                } else if !seen.insert(key) {
                    out.push(format!("{key} is set twice"));
                }
                if data.kind == DataKind::Quota && !e.value.trim().is_empty() && !is_quota(e.value.trim()) {
                    out.push(format!(
                        "{key}: \"{}\" isn't a quantity like 10, 500m or 1Gi",
                        e.value.trim()
                    ));
                }
                if data.kind == DataKind::Quota && e.value.trim().is_empty() {
                    out.push(format!("{key}: the limit can't be empty"));
                }
            }
        }
        if let (Some(schema), Some(doc)) = (config_form::schema(&self.key), &self.form.doc) {
            out.extend(config_form::problems(
                schema,
                &self.key,
                &config_form::effective(schema, doc),
            ));
        }
        for c in &self.form.containers {
            if c.image.trim().is_empty() {
                out.push(format!("{}: the image can't be empty", c.name));
            }
            let base_c = self.base.containers.iter().find(|b| b.name == c.name);
            for (what, items, old_items) in [
                ("command", &c.command, base_c.map(|b| &b.command)),
                ("args", &c.args, base_c.map(|b| &b.args)),
            ] {
                if old_items != Some(items) && items.iter().any(|s| s.is_empty()) {
                    out.push(format!("{}: a {what} item is empty", c.name));
                }
            }
            let mut seen = std::collections::BTreeSet::new();
            for e in &c.env {
                let name = e.name.trim();
                if name.is_empty() && !e.value.is_empty() {
                    out.push(format!("{}: a variable has a value but no name", c.name));
                } else if !name.is_empty() && !seen.insert(name) {
                    out.push(format!("{}: {name} is set twice", c.name));
                }
            }
            for (what, r) in [("request", &c.requests), ("limit", &c.limits)] {
                if !r.cpu.trim().is_empty() && !is_cpu(r.cpu.trim()) {
                    out.push(format!(
                        "{}: CPU {what} \"{}\" isn't a quantity like 250m or 1",
                        c.name,
                        r.cpu.trim()
                    ));
                }
                if !r.memory.trim().is_empty() && !is_memory(r.memory.trim()) {
                    out.push(format!(
                        "{}: memory {what} \"{}\" isn't a quantity like 256Mi or 1Gi",
                        c.name,
                        r.memory.trim()
                    ));
                }
            }
        }
        out
    }

    /// A merge patch with only what changed. Containers go as whole specs built from the current
    /// object, since a merge patch replaces lists.
    fn patch(&self, obj: &DynamicObject) -> Value {
        let mut spec = Map::new();
        let mut patch = json!({});
        if let (Some(schema), Some(doc), Some(base)) = (config_form::schema(&self.key), &self.form.doc, &self.base.doc)
        {
            patch = config_form::diff(base, &config_form::effective(schema, doc));
        }
        if let (Some(data), Some(base)) = (&self.form.data, &self.base.data)
            && data != base
        {
            config_form::merge(&mut patch, data.patch(base));
        }
        if self.form.data.is_some() || self.form.doc.is_some() {
            return patch;
        }
        if self.form.replicas != self.base.replicas
            && let Some(replicas) = self.form.replicas
        {
            spec.insert("replicas".into(), json!(replicas));
        }
        if self.form.containers != self.base.containers {
            let containers: Vec<Value> = arr_at(obj, CONTAINERS)
                .iter()
                .map(
                    |c| match self.form.containers.iter().find(|f| f.name == vstr(c, "/name")) {
                        Some(form) => match self.base.containers.iter().find(|b| b.name == form.name) {
                            Some(base) => form.apply(base, c.clone()),
                            None => c.clone(),
                        },
                        None => c.clone(),
                    },
                )
                .collect();
            spec.insert("template".into(), json!({"spec": {"containers": containers}}));
        }
        json!({ "spec": spec })
    }
}

/// A decimal number with an optional suffix from `suffixes`.
fn is_quantity(text: &str, suffixes: &[&str]) -> bool {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &text[digits.len()..];
    let number = !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && digits.chars().filter(|&c| c == '.').count() <= 1
        && digits.chars().any(|c| c.is_ascii_digit());
    number && (suffix.is_empty() || suffixes.contains(&suffix))
}

pub(super) fn is_cpu(text: &str) -> bool {
    is_quantity(text, &["m"])
}

pub(super) fn is_quota(text: &str) -> bool {
    is_quantity(
        text,
        &["m", "Ki", "Mi", "Gi", "Ti", "Pi", "Ei", "k", "M", "G", "T", "P", "E"],
    )
}

pub(super) fn is_memory(text: &str) -> bool {
    is_quantity(
        text,
        &["Ki", "Mi", "Gi", "Ti", "Pi", "Ei", "k", "M", "G", "T", "P", "E"],
    )
}

pub fn show(
    ui: &mut egui::Ui,
    editor: &mut Editor,
    target: &ObjRef,
    obj: &DynamicObject,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let stale = editor.sync(obj);
    egui::Panel::bottom("configure-footer")
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(p.panel)
                .inner_margin(super::margin_xy(space::L, space::M)),
        )
        .show(ui, |ui| {
            let top = ui.max_rect().top() - space::M;
            ui.painter().hline(
                (ui.max_rect().left() - space::L)..=(ui.max_rect().right() + space::L),
                top,
                Stroke::new(1.0, p.border),
            );
            footer(ui, editor, stale, target, obj, p, actions);
        });
    // The fields' ids carry the object: egui keeps each text field's undo history by id, and Ctrl+Z
    // in this object's field must not bring back what was typed into another object's form, which
    // Apply would then send.
    ui.push_id((&target.key, &target.namespace, &target.name), |ui| {
        super::scroll_within(
            ui,
            0.0,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |area, ui| {
                area.show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(Margin {
                            left: space::L as i8,
                            right: space::L as i8,
                            top: space::S as i8,
                            bottom: space::L as i8,
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            body(ui, editor, obj, p);
                        });
                })
            },
        );
    });
}

fn footer(
    ui: &mut egui::Ui,
    editor: &mut Editor,
    stale: bool,
    target: &ObjRef,
    obj: &DynamicObject,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let dirty = editor.dirty();
    let problems = if dirty { editor.problems() } else { Vec::new() };
    ui.horizontal(|ui| {
        ui.set_min_height(size::CONTROL);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let ready = dirty && problems.is_empty();
            let apply = ui
                .add_enabled_ui(ready, |ui| super::primary_button(ui, "Apply", p))
                .inner;
            if apply.clicked() {
                actions.push(Action::Run(Op::Patch(target.clone(), editor.patch(obj))));
            }
            let reset = ui.add_enabled_ui(dirty, |ui| super::tool_button(ui, "Reset", p)).inner;
            if reset.clicked() {
                editor.reset(obj);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let (text, color) = if stale {
                    (
                        "Changed on the cluster since you started editing".to_string(),
                        p.warning,
                    )
                } else if let Some(problem) = problems.first() {
                    (problem.clone(), p.error)
                } else if dirty && editor.form.data.as_ref().is_some_and(|d| d.kind != DataKind::Quota) {
                    (
                        "Running pods read these at start; restart them to pick up changes".to_string(),
                        p.muted,
                    )
                } else if dirty && editor.form.containers != editor.base.containers {
                    ("Container changes roll out new pods".to_string(), p.muted)
                } else if dirty {
                    ("Unsaved changes".to_string(), p.muted)
                } else {
                    ("Edit a field to change this object".to_string(), p.muted)
                };
                ui.add(egui::Label::new(RichText::new(text).size(super::text::S).color(color)).truncate());
            });
        });
    });
}

fn body(ui: &mut egui::Ui, editor: &mut Editor, obj: &DynamicObject, p: &Palette) {
    config_form::style(ui, p);
    let base = &editor.base;
    if let Some(replicas) = &mut editor.form.replicas {
        section(ui, "Replicas", p);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::XS;
            let less = ui
                .add_enabled_ui(*replicas > 0, |ui| step_button(ui, Icon::Minus, "Fewer replicas", p))
                .inner;
            if less.clicked() {
                *replicas -= 1;
            }
            let value = super::number_field(ui, replicas, 0..=10_000, 0.1, 64.0, p);
            if base.replicas != Some(*replicas) {
                changed_mark(ui, value.rect, p);
            }
            if step_button(ui, Icon::Plus, "More replicas", p).clicked() {
                *replicas += 1;
            }
            ui.add_space(space::M);
            let ready = util::i64_at(obj, "/status/readyReplicas").unwrap_or(0);
            ui.label(RichText::new(format!("{ready} ready now")).color(p.muted));
        });
    }

    if let (Some(schema), Some(doc), Some(was)) = (config_form::schema(&editor.key), &mut editor.form.doc, &base.doc) {
        config_form::show(ui, schema, &editor.key, doc, was, p);
    }

    if let (Some(data), Some(was)) = (&mut editor.form.data, &base.data) {
        data_section(ui, data, was, &mut editor.shown, p);
    }

    for (ci, c) in editor.form.containers.iter_mut().enumerate() {
        let was = base.containers.get(ci);
        section(ui, &format!("Container  ·  {}", c.name), p);

        label(ui, "Image", p);
        let response = field(
            ui,
            &mut c.image,
            "registry/image:tag",
            ui.available_width(),
            true,
            (ci, "image"),
        );
        if was.is_some_and(|w| w.image != c.image) {
            changed_mark(ui, response.rect, p);
        }

        ui.add_space(space::M);
        string_list_section(
            ui,
            ListCopy {
                title: "Command",
                add: "Add command",
                hint: "e.g. /bin/sh",
            },
            &mut c.command,
            was.map(|w| w.command.as_slice()),
            (ci, "command"),
            p,
        );

        ui.add_space(space::M);
        string_list_section(
            ui,
            ListCopy {
                title: "Args",
                add: "Add argument",
                hint: "e.g. --port=8080",
            },
            &mut c.args,
            was.map(|w| w.args.as_slice()),
            (ci, "args"),
            p,
        );

        ui.add_space(space::M);
        label(ui, "Resources", p);
        let width = ui.available_width();
        let key_width = 76.0;
        let column = ((width - key_width - 2.0 * space::S) / 2.0).max(80.0);
        egui::Grid::new((ci, "resources"))
            .num_columns(3)
            .spacing([space::S, space::S])
            .show(ui, |ui| {
                ui.label("");
                ui.label(RichText::new("CPU").size(12.0).color(p.muted));
                ui.label(RichText::new("Memory").size(12.0).color(p.muted));
                ui.end_row();
                for (title, values, old) in [
                    ("Requests", &mut c.requests, was.map(|w| &w.requests)),
                    ("Limits", &mut c.limits, was.map(|w| &w.limits)),
                ] {
                    ui.allocate_ui_with_layout(
                        egui::vec2(key_width, size::CONTROL),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_width(key_width);
                            ui.label(RichText::new(title).color(p.muted));
                        },
                    );
                    let cpu = field(ui, &mut values.cpu, "e.g. 250m", column, true, (ci, title, "cpu"));
                    if old.is_some_and(|o| o.cpu != values.cpu) {
                        changed_mark(ui, cpu.rect, p);
                    }
                    let mem = field(ui, &mut values.memory, "e.g. 256Mi", column, true, (ci, title, "mem"));
                    if old.is_some_and(|o| o.memory != values.memory) {
                        changed_mark(ui, mem.rect, p);
                    }
                    ui.end_row();
                }
            });

        ui.add_space(space::M);
        label(ui, &format!("Environment ({})", c.env.len()), p);
        let width = ui.available_width();
        let remove_width = 28.0;
        let name_width = ((width - remove_width - 2.0 * space::S) * 0.4).max(100.0);
        let value_width = (width - name_width - remove_width - 2.0 * space::S).max(100.0);
        let mut remove = None;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = space::S;
            for (ei, e) in c.env.iter_mut().enumerate() {
                let old = was.and_then(|w| w.env.get(ei));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    if e.from.is_some() {
                        // References are shown as they are; their target is edited elsewhere.
                        ui.allocate_ui_with_layout(
                            egui::vec2(name_width, size::CONTROL),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_width(name_width);
                                ui.add_space(space::S);
                                ui.add(
                                    egui::Label::new(RichText::new(&e.name).monospace().size(super::text::S))
                                        .truncate(),
                                );
                            },
                        );
                        ui.allocate_ui_with_layout(
                            egui::vec2(value_width, size::CONTROL),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_width(value_width);
                                ui.add_space(space::S);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(reference(e.from.as_ref()))
                                            .monospace()
                                            .size(super::text::S)
                                            .color(p.accent),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text("Set from another object; edit it in YAML");
                            },
                        );
                    } else {
                        let name = field(ui, &mut e.name, "NAME", name_width, true, (ci, ei, "name"));
                        if old.is_none_or(|o| o.name != e.name) {
                            changed_mark(ui, name.rect, p);
                        }
                        let value = field(ui, &mut e.value, "value", value_width, true, (ci, ei, "value"));
                        if old.is_none_or(|o| o.value != e.value) {
                            changed_mark(ui, value.rect, p);
                        }
                    }
                    if super::icon_button(ui, Icon::Close, "Remove this variable", p).clicked() {
                        remove = Some(ei);
                    }
                });
            }
        });
        if let Some(i) = remove {
            c.env.remove(i);
        }
        ui.add_space(space::XS);
        if ui.add(super::Button::new("Add variable", p).icon(Icon::Plus)).clicked() {
            c.env.push(EnvVar {
                name: String::new(),
                value: String::new(),
                from: None,
            });
        }
    }
}

/// The editable pairs of a config map, secret or quota.
fn data_section(ui: &mut egui::Ui, data: &mut DataForm, was: &DataForm, shown: &mut BTreeSet<usize>, p: &Palette) {
    let kind = data.kind;
    section(ui, &format!("{}  ·  {}", kind.title(), data.entries.len()), p);
    let width = ui.available_width();
    let mut remove = None;
    let mut rows = |ui: &mut egui::Ui| {
        for (i, e) in data.entries.iter_mut().enumerate() {
            let old = was.entries.iter().find(|w| w.key == e.key.trim());
            let moved = old.is_none_or(|o| o.value != e.value);
            if kind == DataKind::Quota {
                let remove_width = 28.0;
                let name_width = ((width - remove_width - 2.0 * space::S) * 0.5).max(100.0);
                let value_width = (width - name_width - remove_width - 2.0 * space::S).max(80.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    let name = field(ui, &mut e.key, "requests.cpu", name_width, true, (i, "qkey"));
                    if old.is_none() {
                        changed_mark(ui, name.rect, p);
                    }
                    let value = field(ui, &mut e.value, "10", value_width, true, (i, "qvalue"));
                    if moved && old.is_some() {
                        changed_mark(ui, value.rect, p);
                    }
                    if super::icon_button(ui, Icon::Close, "Remove this limit", p).clicked() {
                        remove = Some(i);
                    }
                });
                ui.add_space(space::XS);
                continue;
            }
            let secret = kind == DataKind::Secret;
            let clear = shown.contains(&i);
            if i > 0 {
                let y = ui.cursor().top() + space::XS;
                ui.painter()
                    .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.border));
                ui.add_space(space::M + space::XS);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                let room = (ui.available_width() - 90.0).max(80.0);
                if e.fresh {
                    let key = field(ui, &mut e.key, "KEY", room, true, (i, "key"));
                    changed_mark(ui, key.rect, p);
                } else {
                    ui.allocate_ui_with_layout(
                        egui::vec2(room, size::CONTROL),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(&e.key).monospace().strong().color(p.text)).truncate(),
                            );
                        },
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if super::icon_button(ui, Icon::Close, "Remove this key", p).clicked() {
                        remove = Some(i);
                    }
                    if secret
                        && !e.binary
                        && ui
                            .add(super::Button::new(if clear { "Hide" } else { "Show" }, p))
                            .clicked()
                    {
                        if clear {
                            shown.remove(&i);
                        } else {
                            shown.insert(i);
                        }
                    }
                });
            });
            ui.add_space(space::XS);
            if e.binary {
                ui.label(RichText::new("Binary value; edit it in YAML").size(12.0).color(p.muted));
            } else {
                let font = egui::FontId::monospace(12.5);
                let response = if secret && !clear {
                    // Hidden values aren't editable: show how much there is, and Show reveals it.
                    let chars = e.value.chars().count();
                    egui::Frame::new()
                        .fill(p.bg)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(super::radius::M)
                        .inner_margin(margin_xy(space::M, space::S))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("••••••••").color(p.muted));
                                let text = match chars {
                                    0 => "empty".to_string(),
                                    1 => "1 character".to_string(),
                                    n => format!("{n} characters"),
                                };
                                ui.label(RichText::new(text).size(12.0).color(p.muted));
                            });
                        })
                        .response
                } else {
                    super::scroll_within(
                        ui,
                        0.0,
                        egui::ScrollArea::vertical().max_height(240.0).id_salt((i, "scroll")),
                        |area, ui| {
                            area.auto_shrink([false, true]).show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut e.value)
                                        .id_salt((i, "value"))
                                        .font(font)
                                        .margin(super::margin_xy(space::M, space::S))
                                        .desired_rows(1)
                                        .desired_width(f32::INFINITY),
                                )
                            })
                        },
                    )
                    .inner
                };
                if moved && old.is_some() {
                    changed_mark(ui, response.rect, p);
                }
            }
        }
    };
    if kind == DataKind::Quota {
        rows(ui);
    } else {
        config_form::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            rows(ui);
        });
    }
    if let Some(i) = remove {
        data.entries.remove(i);
        shown.clear();
    }
    ui.add_space(space::XS);
    let add = if kind == DataKind::Quota {
        "Add limit"
    } else {
        "Add key"
    };
    if ui.add(super::Button::new(add, p).icon(Icon::Plus)).clicked() {
        data.entries.push(Entry {
            key: String::new(),
            value: String::new(),
            binary: false,
            fresh: true,
        });
        shown.insert(data.entries.len() - 1);
    }
}

/// Where a `valueFrom` reference points, in a few words.
fn reference(from: Option<&Value>) -> String {
    let Some(from) = from else { return String::new() };
    if let Some(r) = from.get("secretKeyRef") {
        format!("secret {} › {}", vstr(r, "/name"), vstr(r, "/key"))
    } else if let Some(r) = from.get("configMapKeyRef") {
        format!("config map {} › {}", vstr(r, "/name"), vstr(r, "/key"))
    } else if let Some(r) = from.get("fieldRef") {
        format!("field {}", vstr(r, "/fieldPath"))
    } else if let Some(r) = from.get("resourceFieldRef") {
        format!("resource {}", vstr(r, "/resource"))
    } else {
        "reference".into()
    }
}

pub(super) fn label(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.label(RichText::new(text).size(super::text::S).semibold().color(p.muted));
    ui.add_space(space::XXS);
}

struct ListCopy<'a> {
    title: &'a str,
    add: &'a str,
    hint: &'a str,
}

/// An editable array of strings (used for container `command` and `args`).
fn string_list_section(
    ui: &mut egui::Ui,
    copy: ListCopy<'_>,
    items: &mut Vec<String>,
    old_items: Option<&[String]>,
    id: impl std::hash::Hash + Copy + std::fmt::Debug,
    p: &Palette,
) {
    label(ui, &format!("{} ({})", copy.title, items.len()), p);
    let mut remove = None;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = space::S;
        for (i, item) in items.iter_mut().enumerate() {
            let changed = old_items.is_none_or(|o| o.get(i) != Some(item));
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                let field_width = (ui.available_width() - size::CONTROL - space::S).max(100.0);
                let response = ui.add(
                    egui::TextEdit::multiline(item)
                        .id_salt((id, i))
                        .hint_text(copy.hint)
                        .font(egui::FontId::monospace(super::text::S))
                        .margin(super::margin_xy(space::M, space::S))
                        .desired_rows(1)
                        .desired_width(field_width),
                );
                if changed {
                    changed_mark(ui, response.rect, p);
                }
                if super::icon_button(ui, Icon::Close, &format!("Remove {} item", copy.title), p).clicked() {
                    remove = Some(i);
                }
            });
        }
    });
    if let Some(i) = remove {
        items.remove(i);
    }
    ui.add_space(space::XS);
    if ui.add(super::Button::new(copy.add, p).icon(Icon::Plus)).clicked() {
        items.push(String::new());
    }
}

/// A single-line text field `width` wide, as tall as the other controls.
pub(super) fn field(
    ui: &mut egui::Ui,
    text: &mut String,
    hint: &str,
    width: f32,
    mono: bool,
    id: impl std::hash::Hash + std::fmt::Debug,
) -> egui::Response {
    let mut edit = super::text_edit(text, hint, width).id_salt(id);
    if mono {
        edit = edit.font(egui::TextStyle::Monospace);
    }
    ui.add(edit)
}

/// An accent outline around a control whose value differs from the cluster's.
pub(super) fn changed_mark(ui: &egui::Ui, rect: egui::Rect, p: &Palette) {
    ui.painter().rect_stroke(
        rect,
        super::radius::M,
        Stroke::new(1.5, p.accent),
        egui::StrokeKind::Inside,
    );
}

fn step_button(ui: &mut egui::Ui, icon: Icon, name: &str, p: &Palette) -> egui::Response {
    ui.add(super::Button::new("", p).icon(icon).name(name).min_width(size::CONTROL))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deployment() -> DynamicObject {
        serde_json::from_value(json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "default"},
            "spec": {"replicas": 2, "template": {"spec": {"containers": [{
                "name": "web", "image": "nginx:1.27", "ports": [{"containerPort": 80}],
                "env": [
                    {"name": "MODE", "value": "prod"},
                    {"name": "TOKEN", "valueFrom": {"secretKeyRef": {"name": "web", "key": "token"}}},
                ],
                "resources": {"requests": {"cpu": "100m", "ephemeral-storage": "1Gi"}},
            }]}}},
        }))
        .unwrap()
    }

    #[test]
    fn untouched_form_patches_nothing() {
        let obj = deployment();
        let editor = Editor::new("Deployment.apps", &obj);
        assert!(!editor.dirty());
        assert_eq!(editor.patch(&obj), json!({"spec": {}}));
    }

    #[test]
    fn patch_keeps_fields_the_form_does_not_show() {
        let obj = deployment();
        let mut editor = Editor::new("Deployment.apps", &obj);
        editor.form.replicas = Some(3);
        let c = &mut editor.form.containers[0];
        c.image = "nginx:1.28".into();
        c.requests.cpu.clear();
        c.limits.memory = "256Mi".into();
        c.env.remove(0);
        let patch = editor.patch(&obj);
        assert_eq!(patch["spec"]["replicas"], json!(3));
        let c = &patch["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["image"], json!("nginx:1.28"));
        assert_eq!(c["ports"], json!([{"containerPort": 80}]));
        assert_eq!(
            c["env"],
            json!([{"name": "TOKEN", "valueFrom": {"secretKeyRef": {"name": "web", "key": "token"}}}])
        );
        assert_eq!(
            c["resources"],
            json!({"requests": {"ephemeral-storage": "1Gi"}, "limits": {"memory": "256Mi"}})
        );
    }

    #[test]
    fn bad_quantities_and_duplicates_are_reported() {
        let obj = deployment();
        let mut editor = Editor::new("Deployment.apps", &obj);
        let c = &mut editor.form.containers[0];
        c.limits.cpu = "lots".into();
        c.env.push(EnvVar {
            name: "MODE".into(),
            value: "dev".into(),
            from: None,
        });
        assert_eq!(editor.problems().len(), 2);
        assert!(is_cpu("1.5") && is_cpu("250m") && !is_cpu("250Mi"));
        assert!(is_memory("512Mi") && is_memory("1G") && !is_memory("1.2.3Gi"));
    }

    fn object(v: Value) -> DynamicObject {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn config_map_patch_sets_changed_and_nulls_removed_keys() {
        let obj = object(json!({
            "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "c"},
            "data": {"A": "1", "B": "2", "C": "3"},
        }));
        let mut editor = Editor::new("ConfigMap", &obj);
        assert_eq!(editor.patch(&obj), json!({}));
        let data = editor.form.data.as_mut().unwrap();
        data.entries[0].value = "one".into();
        data.entries.remove(1);
        data.entries.push(Entry {
            key: "D".into(),
            value: "4\n".into(),
            binary: false,
            fresh: true,
        });
        assert!(editor.problems().is_empty());
        assert_eq!(editor.patch(&obj), json!({"data": {"A": "one", "B": null, "D": "4\n"}}));
        editor.form.data.as_mut().unwrap().entries[0].key = "bad key".into();
        assert_eq!(editor.problems().len(), 1);
    }

    #[test]
    fn secret_values_are_decoded_and_sent_as_base64() {
        let obj = object(json!({
            "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "s"},
            "data": {"pw": "aHVudGVyMg==", "bin": "/w=="},
        }));
        let mut editor = Editor::new("Secret", &obj);
        let data = editor.form.data.as_mut().unwrap();
        assert_eq!(data.entries[1].value, "hunter2");
        assert!(data.entries[0].binary);
        data.entries[1].value = "hunter3".into();
        assert_eq!(editor.patch(&obj), json!({"data": {"pw": "aHVudGVyMw=="}}));
    }

    #[test]
    fn autoscaler_edits_patch_only_what_changed() {
        let key = "HorizontalPodAutoscaler.autoscaling";
        let hpa = object(json!({
            "apiVersion": "autoscaling/v2", "kind": "HorizontalPodAutoscaler", "metadata": {"name": "h"},
            "spec": {"minReplicas": 2, "maxReplicas": 5, "scaleTargetRef": {"kind": "Deployment", "name": "web"}},
            "status": {"currentReplicas": 3},
        }));
        let mut editor = Editor::new(key, &hpa);
        assert!(!editor.dirty());
        assert_eq!(editor.patch(&hpa), json!({}));
        editor.form.doc.as_mut().unwrap()["spec"]["maxReplicas"] = json!(8);
        assert!(editor.problems().is_empty());
        assert_eq!(editor.patch(&hpa), json!({"spec": {"maxReplicas": 8}}));
        editor.form.doc.as_mut().unwrap()["spec"]["minReplicas"] = json!(9);
        assert_eq!(editor.problems().len(), 1);
    }

    #[test]
    fn follows_the_cluster_until_edited() {
        let obj = deployment();
        let mut editor = Editor::new("Deployment.apps", &obj);
        let mut newer = obj.clone();
        newer.data["spec"]["replicas"] = json!(5);
        assert!(!editor.sync(&newer));
        assert_eq!(editor.form.replicas, Some(5));
        editor.form.containers[0].image = "nginx:2".into();
        newer.data["spec"]["replicas"] = json!(6);
        assert!(editor.sync(&newer), "edits must survive a change on the cluster");
    }

    #[test]
    fn editing_one_field_keeps_other_fields_changed_in_the_cluster() {
        let mut obj = deployment();
        obj.data["spec"]["template"]["spec"]["containers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "sidecar", "image": "proxy:1"}));
        let mut editor = Editor::new("Deployment.apps", &obj);
        editor.form.containers[0].limits.memory = "256Mi".into();
        let mut newer = obj.clone();
        let containers = &mut newer.data["spec"]["template"]["spec"]["containers"];
        containers[0]["image"] = json!("nginx:2");
        containers[0]["env"][0]["value"] = json!("staging");
        containers[0]["resources"]["requests"]["cpu"] = json!("200m");
        containers[1]["image"] = json!("proxy:2");
        assert!(editor.sync(&newer));
        let patch = editor.patch(&newer);
        let patched = &patch["spec"]["template"]["spec"]["containers"];
        assert_eq!(patched[0]["image"], "nginx:2");
        assert_eq!(patched[0]["env"][0]["value"], "staging");
        assert_eq!(patched[0]["resources"]["requests"]["cpu"], "200m");
        assert_eq!(patched[0]["resources"]["limits"]["memory"], "256Mi");
        assert_eq!(patched[1]["image"], "proxy:2");
    }

    #[test]
    fn command_and_args_array_patch_and_validate() {
        let obj = object(json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "default"},
            "spec": {"replicas": 1, "template": {"spec": {"containers": [{
                "name": "web", "image": "busybox:1.36",
                "command": ["/bin/sh", "-c", "sleep 30; /home/tagthai/server\n"],
                "args": ["--verbose"],
            }]}}},
        }));
        let mut editor = Editor::new("Deployment.apps", &obj);
        assert_eq!(
            editor.form.containers[0].command,
            vec!["/bin/sh", "-c", "sleep 30; /home/tagthai/server\n"]
        );
        assert_eq!(editor.form.containers[0].args, vec!["--verbose"]);
        assert!(!editor.dirty());

        // Editing one element keeps the rest intact; clearing args removes the field.
        editor.form.containers[0].command[2] = "echo hello".into();
        editor.form.containers[0].args.clear();
        assert!(editor.problems().is_empty());
        let patch = editor.patch(&obj);
        let c = &patch["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["command"], json!(["/bin/sh", "-c", "echo hello"]));
        assert!(c.get("args").is_none());

        // Empty item added to command is caught by validation.
        editor.form.containers[0].command.push(String::new());
        assert_eq!(editor.problems().len(), 1);
    }
}

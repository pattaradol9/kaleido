//! The Configure tab of the details drawer: a form for what people change most on a workload
//! (replicas, images, environment and resources), sent as one merge patch, so a routine change
//! doesn't need a trip through the YAML editor.

use eframe::egui::{self, Align, Layout, Margin, RichText, Stroke};
use kube::api::DynamicObject;
use serde_json::{Map, Value, json};

use super::{section, size, space};
use crate::app::{Action, ObjRef, Op};
use crate::k8s::conn::Connection;
use crate::k8s::kinds;
use crate::k8s::util::{self, arr_at, varr, vstr};
use crate::theme::Palette;

const CONTAINERS: &str = "/spec/template/spec/containers";

/// Kinds with a Configure tab, when the user may patch them.
pub fn supports(conn: &Connection, key: &str) -> bool {
    matches!(key, "Deployment.apps" | "StatefulSet.apps" | "DaemonSet.apps")
        && conn.resource(key).is_some_and(|r| r.can("patch"))
}

#[derive(Clone, PartialEq)]
struct Form {
    /// `None` for kinds without replicas (DaemonSets).
    replicas: Option<i64>,
    containers: Vec<ContainerForm>,
}

#[derive(Clone, PartialEq)]
struct ContainerForm {
    name: String,
    image: String,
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
        }
    }
}

impl ContainerForm {
    /// The container spec `c` with this form's values written over it; every other field is kept.
    fn apply(&self, mut c: Value) -> Value {
        let Some(spec) = c.as_object_mut() else { return c };
        spec.insert("image".into(), json!(self.image.trim()));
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
        let mut resources = spec
            .get("resources")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (field, values) in [("requests", &self.requests), ("limits", &self.limits)] {
            let mut map: Map<String, Value> = resources
                .get(field)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (name, value) in [("cpu", &values.cpu), ("memory", &values.memory)] {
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
}

impl Editor {
    pub fn new(key: &str, obj: &DynamicObject) -> Self {
        let form = Form::load(key, obj);
        Self {
            key: key.to_string(),
            base: form.clone(),
            form,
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
        for c in &self.form.containers {
            if c.image.trim().is_empty() {
                out.push(format!("{}: the image can't be empty", c.name));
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
                        Some(form) => form.apply(c.clone()),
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

fn is_cpu(text: &str) -> bool {
    is_quantity(text, &["m"])
}

fn is_memory(text: &str) -> bool {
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
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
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
                } else if dirty && editor.form.containers != editor.base.containers {
                    ("Container changes roll out new pods".to_string(), p.muted)
                } else if dirty {
                    ("Unsaved changes".to_string(), p.muted)
                } else {
                    ("Edit a field to change this workload".to_string(), p.muted)
                };
                ui.add(egui::Label::new(RichText::new(text).size(12.5).color(color)).truncate());
            });
        });
    });
}

fn body(ui: &mut egui::Ui, editor: &mut Editor, obj: &DynamicObject, p: &Palette) {
    let base = editor.base.clone();
    if let Some(replicas) = &mut editor.form.replicas {
        section(ui, "Replicas", p);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::XS;
            let less = ui.add_enabled_ui(*replicas > 0, |ui| step_button(ui, "−", p)).inner;
            if less.clicked() {
                *replicas -= 1;
            }
            let value = super::number_field(ui, replicas, 0..=10_000, 0.1, 64.0, p);
            if base.replicas != Some(*replicas) {
                changed_mark(ui, value.rect, p);
            }
            if step_button(ui, "+", p).clicked() {
                *replicas += 1;
            }
            ui.add_space(space::M);
            let ready = util::i64_at(obj, "/status/readyReplicas").unwrap_or(0);
            ui.label(RichText::new(format!("{ready} ready now")).color(p.muted));
        });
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
                                ui.add(egui::Label::new(RichText::new(&e.name).monospace().size(12.5)).truncate());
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
                                            .size(12.5)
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
                    if super::icon_button(ui, "🗙", "Remove this variable", p).clicked() {
                        remove = Some(ei);
                    }
                });
            }
        });
        if let Some(i) = remove {
            c.env.remove(i);
        }
        ui.add_space(space::XS);
        if super::tool_button(ui, "✚  Add variable", p).clicked() {
            c.env.push(EnvVar {
                name: String::new(),
                value: String::new(),
                from: None,
            });
        }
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

fn label(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.label(RichText::new(text).size(12.5).strong().color(p.muted));
    ui.add_space(2.0);
}

/// A single-line text field `width` wide, as tall as the other controls.
fn field(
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
fn changed_mark(ui: &egui::Ui, rect: egui::Rect, p: &Palette) {
    ui.painter().rect_stroke(
        rect,
        super::radius::M,
        Stroke::new(1.5, p.accent),
        egui::StrokeKind::Inside,
    );
}

fn step_button(ui: &mut egui::Ui, text: &str, p: &Palette) -> egui::Response {
    ui.add(super::Button::new(text, p).min_width(size::CONTROL))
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
}

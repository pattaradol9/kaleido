//! UI tests on the demo cluster: screenshots at several window sizes, compared with the PNGs in
//! `tests/snapshots/`, plus a few interactions. `UPDATE_SNAPSHOTS=1 cargo test --test ui` accepts
//! new screenshots after an intended visual change.

use eframe::egui;
use egui_kittest::Harness;
use kaleido::app::{App, ObjRef, Screen};
use kaleido::k8s::kinds::Page;

/// kube's client needs a Tokio runtime even though the demo connection never sends a request.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("tokio runtime"))
}

/// The app on the demo cluster in a window of `width` × `height` logical points.
fn harness(width: f32, height: f32) -> Harness<'static, App> {
    let _runtime = runtime().enter();
    // Built as an eframe app, so it gets the root Ui exactly as in the real window.
    let mut harness = Harness::builder()
        .with_size(egui::vec2(width, height))
        .with_pixels_per_point(1.0)
        .wgpu()
        .build_eframe(|cc| App::demo(&cc.egui_ctx).expect("demo cluster"));
    settle(&mut harness);
    harness
}

/// Runs a few frames: enough for layout to settle, without waiting on repaint timers.
fn settle(harness: &mut Harness<'_, App>) {
    for _ in 0..4 {
        harness.step();
    }
}

fn go(harness: &mut Harness<'_, App>, page: Page) {
    let view = harness
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.set_page(page);
    settle(harness);
}

/// One test per window size: kittest wants one harness per test for snapshot bookkeeping.
macro_rules! at_sizes {
    ($name:ident, |$harness:ident| $body:block) => {
        mod $name {
            use super::*;
            fn run(size: &str, width: f32, height: f32) {
                let mut $harness = harness(width, height);
                $body
                $harness.snapshot(format!("{}_{size}", stringify!($name)));
            }
            #[test]
            fn small() {
                run("1024", 1024.0, 640.0)
            }
            #[test]
            fn medium() {
                run("1440", 1440.0, 900.0)
            }
            #[test]
            fn large() {
                run("1920", 1920.0, 1080.0)
            }
        }
    };
}

at_sizes!(pods, |h| {
    go(&mut h, Page::Kind("Pod".into()));
});

at_sizes!(deployments, |h| {
    go(&mut h, Page::Kind("Deployment.apps".into()));
});

at_sizes!(overview, |h| {
    go(&mut h, Page::ClusterOverview);
});

/// Opens the details drawer on the first `key` object whose name starts with `prefix`.
fn open_details(harness: &mut Harness<'_, App>, key: &str, prefix: &str) {
    let view = harness
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    let obj = view
        .conn()
        .and_then(|c| c.store(key))
        .and_then(|s| {
            let mut all = s.list();
            all.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
            all.into_iter()
                .find(|o| o.metadata.name.as_deref().is_some_and(|n| n.starts_with(prefix)))
        })
        .expect("demo object");
    view.details = Some(ObjRef::new(
        key,
        obj.metadata.namespace.as_deref().unwrap_or_default(),
        obj.metadata.name.as_deref().unwrap_or_default(),
    ));
    settle(harness);
}

at_sizes!(details, |h| {
    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "api-gateway");
});

at_sizes!(deployment_details, |h| {
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
});

/// The drawer lists every action as an icon button, with no "More" menu hiding some of them.
#[test]
fn drawer_shows_every_action_as_an_icon() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "api-gateway");
    for label in ["Shell", "Logs", "Edit YAML", "Delete"] {
        assert!(h.query_all_by_label(label).next().is_some(), "pod drawer lacks {label}");
    }
    assert!(h.query_all_by_label("More").next().is_none(), "the More menu is gone");

    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
    for label in ["Scale", "Restart", "Edit YAML", "Delete"] {
        assert!(
            h.query_all_by_label(label).next().is_some(),
            "deployment drawer lacks {label}"
        );
    }
    assert!(
        h.query_all_by_label_contains("Edit: Change replicas").next().is_some(),
        "the Configure form has its own button"
    );
}

/// A workload that reads config maps and secrets gets a tab for each, and one that reads none does not.
#[test]
fn workload_drawer_has_config_map_and_secret_tabs_when_used() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
    assert!(h.query_all_by_label("ConfigMaps (2)").next().is_some());
    assert!(h.query_all_by_label("Secrets (2)").next().is_some());

    h.get_by_label("ConfigMaps (2)").click();
    settle(&mut h);
    for name in ["api-gateway-config", "storefront-env"] {
        assert!(h.query_all_by_label(name).next().is_some(), "no config map {name}");
    }
    h.snapshot("deployment_config_maps_tab");

    h.get_by_label("Secrets (2)").click();
    settle(&mut h);
    for name in ["api-tls", "registry-pull"] {
        assert!(h.query_all_by_label(name).next().is_some(), "no secret {name}");
    }
    assert!(h.query_all_by_label("Show").next().is_some(), "values start hidden");
    h.snapshot("deployment_secrets_tab");

    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "storefront");
    assert!(h.query_all_by_label_contains("ConfigMaps (").next().is_none());
    assert!(h.query_all_by_label_contains("Secrets (").next().is_none());
}

at_sizes!(configure, |h| {
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
    h.get_by_label("Configure").click();
    settle(&mut h);
});

/// A pod with several containers asks which one: a drop-down with the names on the left, after a
/// dot that tells running containers from finished ones.
#[test]
fn logs_menu_lists_containers_left_aligned() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "api-gateway");
    h.query_all_by_label("Logs").next().expect("the logs icon").click();
    settle(&mut h);
    for name in ["istio-proxy", "istio-init"] {
        assert!(h.query_all_by_label(name).next().is_some(), "the menu lacks {name}");
    }
    h.snapshot("logs_menu");
}

#[test]
fn drawer_floats_over_the_list() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    let columns = |h: &Harness<'_, App>| h.get_by_label_contains("Columns").rect();
    let before = columns(&h);
    open_details(&mut h, "Pod", "api-gateway");
    assert_eq!(before, columns(&h), "opening the drawer must not reflow the list");
}

#[test]
fn each_page_keeps_its_own_drawer() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "api-gateway");
    let drawer = |h: &Harness<'_, App>| h.state().clusters[kaleido::demo::CLUSTER_ID].details.clone();
    assert!(drawer(&h).is_some(), "the pod drawer is open");

    h.get_by_label("Deployments").click();
    settle(&mut h);
    assert!(drawer(&h).is_none(), "deployments never opened a drawer");

    h.get_by_label("Pods").click();
    settle(&mut h);
    let back = drawer(&h).expect("the pod drawer comes back on Pods");
    assert!(back.key == "Pod" && back.name.starts_with("api-gateway"));
}

#[test]
fn row_hover_spans_the_card() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    let row = h
        .get_all_by_label_contains("checkout")
        .next()
        .expect("checkout pod")
        .rect();
    h.hover_at(egui::pos2(row.center().x, row.center().y));
    settle(&mut h);
    h.snapshot("row_hover");
}

#[test]
fn configure_scales_a_deployment() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
    h.get_by_label("Configure").click();
    settle(&mut h);
    h.get_by_label("More replicas").click();
    settle(&mut h);
    h.snapshot("configure_edited");
    let _runtime = runtime().enter();
    h.get_by_label("Apply").click();
    // The demo cluster can't take writes, so the patch comes back as a failed operation.
    for _ in 0..200 {
        h.step();
        if !h.state().toasts.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let toast = h.state().toasts.first().expect("Apply must send the patch");
    assert!(
        toast.text.contains("Update Deployment web/api-gateway"),
        "{}",
        toast.text
    );
}

at_sizes!(catalog, |h| {
    h.state_mut().screen = Screen::Catalog;
    settle(&mut h);
});

at_sizes!(workloads, |h| {
    go(&mut h, Page::WorkloadsOverview);
});

at_sizes!(events, |h| {
    go(&mut h, Page::Kind("Event".into()));
});

// Interactions, driven through the accessibility tree like a user would.

use eframe::egui::accesskit::Role;
use egui_kittest::kittest::Queryable;

fn page(harness: &Harness<'_, App>) -> Page {
    harness.state().clusters[kaleido::demo::CLUSTER_ID].page.clone()
}

#[test]
fn sidebar_click_opens_a_page() {
    let mut h = harness(1440.0, 900.0);
    h.get_by_label("Deployments").click();
    settle(&mut h);
    assert_eq!(page(&h), Page::Kind("Deployment.apps".into()));
}

#[test]
fn find_a_resource_by_typing() {
    let mut h = harness(1440.0, 900.0);
    let find = h.get_by(|node| node.placeholder() == Some("Find a resource"));
    find.focus();
    find.type_text("ingress");
    settle(&mut h);
    // The tree turns into a flat list of matches; Enter opens the first.
    assert!(h.query_by_label("Ingress Classes").is_some());
    assert!(h.query_by_label("Pods").is_none());
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(page(&h), Page::Kind("Ingress.networking.k8s.io".into()));
}

#[test]
fn bulk_delete_asks_first() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    // The first checkbox is the header's: it checks every row.
    h.get_all_by_role(Role::CheckBox)
        .next()
        .expect("header checkbox")
        .click();
    settle(&mut h);
    assert!(h.query_by_label("26 selected").is_some());
    h.get_by_label("Delete").click();
    settle(&mut h);
    assert!(h.state().dialog.is_some(), "Delete must ask before deleting");
    // The dialog's own button says Delete too; there must be exactly one per surface.
    assert_eq!(h.get_all_by_label("Delete").count(), 2);
    h.snapshot("confirm_delete");
    h.get_by_label("Cancel").click();
    settle(&mut h);
    assert!(h.state().dialog.is_none());
}

#[test]
fn columns_give_way_in_narrow_windows() {
    let mut h = harness(1920.0, 1080.0);
    go(&mut h, Page::Kind("Pod".into()));
    assert!(
        h.query_by_label_contains("Columns  +").is_none(),
        "all columns fit at 1920"
    );
    h.set_size(egui::vec2(1024.0, 640.0));
    settle(&mut h);
    assert!(
        h.query_by_label_contains("Columns  +").is_some(),
        "some columns hide at 1024"
    );
}

#[test]
fn sidebar_keeps_its_width() {
    let mut h = harness(1440.0, 900.0);
    let width = |h: &Harness<'_, App>| {
        h.get_by(|node| node.placeholder() == Some("Find a resource"))
            .rect()
            .width()
    };
    let before = width(&h);
    for _ in 0..30 {
        h.step();
    }
    assert_eq!(before, width(&h), "the sidebar must not grow frame by frame");
}

at_sizes!(preferences, |h| {
    // The shell field's hint comes from $SHELL; pin it so the snapshot is the same everywhere.
    h.state_mut().settings.shell = "/bin/bash".into();
    h.state_mut().screen = Screen::Preferences;
    settle(&mut h);
});

fn open_prefs_section(h: &mut Harness<'_, App>, title: &str) {
    h.state_mut().settings.shell = "/bin/bash".into();
    h.state_mut().screen = Screen::Preferences;
    settle(h);
    h.get_by_label(title).click();
    settle(h);
}

at_sizes!(preferences_resources, |h| {
    open_prefs_section(&mut h, "Resource usage");
});

#[test]
fn resource_usage_lists_what_the_app_holds() {
    let mut h = harness(1440.0, 900.0);
    open_prefs_section(&mut h, "Resource usage");
    for label in [
        "MEMORY",
        "CPU",
        "Connected clusters",
        "Objects in memory",
        "Terminals",
        "Port forwards",
    ] {
        assert!(
            h.query_all_by_label_contains(label).next().is_some(),
            "the resource page has no {label:?}"
        );
    }
}

#[test]
fn every_preferences_page_opens() {
    let mut h = harness(1280.0, 800.0);
    for title in [
        "Terminal",
        "Logs",
        "Helm",
        "Kubeconfig sources",
        "Cluster names",
        "Resource usage",
        "Appearance",
    ] {
        open_prefs_section(&mut h, title);
        assert!(
            h.query_all_by_label(title).count() >= 2,
            "{title} should be both a list entry and the page heading"
        );
        h.snapshot(format!("preferences_page_{}", title.to_lowercase().replace(' ', "_")));
    }
}

// Every colour must come from the palette, so a light theme has to look as finished as the dark one.
at_sizes!(light_theme, |h| {
    let light = kaleido::theme::theme("kaleido-light");
    kaleido::theme::apply(&h.ctx, light);
    h.state_mut().palette = light.palette;
    go(&mut h, Page::Kind("Pod".into()));
});

fn on_catalog(h: &mut Harness<'_, App>) {
    // Disconnect the demo cluster, so its card offers Connect like a fresh one.
    h.state_mut().clusters.clear();
    h.state_mut().screen = Screen::Catalog;
    settle(h);
}

fn screen_is_cluster(h: &Harness<'_, App>) -> bool {
    matches!(h.state().screen, Screen::Cluster(_))
}

#[test]
fn catalog_connect_button_takes_one_click() {
    let mut h = harness(1440.0, 900.0);
    on_catalog(&mut h);
    let _runtime = runtime().enter();
    h.get_by_label("Connect").click();
    settle(&mut h);
    assert!(screen_is_cluster(&h), "one click on Connect must open the cluster");
}

#[test]
fn catalog_card_opens_on_one_click() {
    let mut h = harness(1440.0, 900.0);
    on_catalog(&mut h);
    let _runtime = runtime().enter();
    // The middle of the card, between the status pill and the kubeconfig path, away from its buttons.
    // The widest node with the cluster's name is the card; the hotbar avatar has it too.
    let card = h
        .get_all_by_label("demo-cluster")
        .map(|n| n.rect())
        .max_by(|a, b| a.width().total_cmp(&b.width()))
        .expect("demo card");
    h.hover_at(egui::pos2(card.center().x, card.center().y));
    settle(&mut h);
    h.snapshot("catalog_hover");
    h.drag_at(egui::pos2(card.center().x, card.center().y));
    h.step();
    h.drop_at(egui::pos2(card.center().x, card.center().y));
    settle(&mut h);
    assert!(screen_is_cluster(&h), "one click on the card must open the cluster");
}

#[test]
fn logs_from_drawer_closes_it() {
    let _runtime = runtime().enter();
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    // One container, so the header's Logs icon acts at once instead of asking which.
    open_details(&mut h, "Pod", "grafana");
    // The header button; each container card has its own Logs button below it.
    h.get_all_by_label("Logs").next().expect("drawer Logs button").click();
    settle(&mut h);
    let view = h.state().clusters.get(kaleido::demo::CLUSTER_ID).expect("demo view");
    assert!(view.details.is_none(), "Logs must close the drawer");
    assert!(!view.dock.tabs.is_empty(), "Logs must open in the dock");
}

#[test]
fn pods_follow_a_live_resize() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    h.set_size(egui::vec2(1000.0, 680.0));
    settle(&mut h);
    h.snapshot("pods_resized_live");
}

#[test]
fn catalog_compact_layout() {
    let mut h = harness(1440.0, 900.0);
    h.state_mut().settings.catalog_layout = kaleido::settings::CatalogLayout::Compact;
    h.state_mut().screen = Screen::Catalog;
    settle(&mut h);
    h.snapshot("catalog_compact");
}

#[test]
fn catalog_list_layout() {
    let mut h = harness(1440.0, 900.0);
    h.state_mut().settings.catalog_layout = kaleido::settings::CatalogLayout::List;
    h.state_mut().screen = Screen::Catalog;
    settle(&mut h);
    h.snapshot("catalog_list");
}

#[test]
fn workloads_collapses_while_its_page_is_open() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    // The breadcrumb also says "Workloads"; the sidebar header is the first match.
    h.get_all_by_label("Workloads").next().expect("sidebar header").click();
    settle(&mut h);
    let view = h.state().clusters.get(kaleido::demo::CLUSTER_ID).expect("demo view");
    assert!(
        view.collapsed.contains("Workloads"),
        "the header must close the open group"
    );
}

/// The About dialog open, with the update check in `state`.
fn about(state: kaleido::update::State) -> Harness<'static, App> {
    let mut h = harness(1024.0, 640.0);
    h.state_mut().dialog = Some(kaleido::app::Dialog::About);
    h.state_mut().update = state;
    settle(&mut h);
    h
}

#[test]
fn about_dialog() {
    let mut h = about(Default::default());
    h.snapshot("about_dialog");
}

#[test]
fn about_up_to_date() {
    let mut h = about(kaleido::update::State::UpToDate);
    h.snapshot("about_up_to_date");
}

#[test]
fn about_update_available() {
    use kaleido::update::{Asset, Release, State};
    let release = Release {
        version: semver::Version::new(0, 2, 0),
        page: "https://github.com/pattaradol9/kaleido/releases/tag/v0.2.0".into(),
        notes: "Faster log streaming.\n\n- Logs keep their place when you scroll.\n- Port forwards show their status."
            .into(),
        archive: Some(Asset {
            name: "kaleido-v0.2.0-x86_64-unknown-linux-gnu.tar.gz".into(),
            url: "https://example.test/kaleido.tar.gz".into(),
        }),
    };
    let mut h = about(State::Available(release));
    h.snapshot("about_update_available");
}

#[test]
fn toasts() {
    let mut h = harness(1024.0, 640.0);
    h.state_mut().toast("Found 3 clusters", false);
    h.state_mut().toast(
        "Port forward failed: connection refused by the pod at 10.42.0.17:8080",
        true,
    );
    settle(&mut h);
    h.snapshot("toasts");
}

/// A slice of the apps/v1 Deployment schema, served from the cache instead of the cluster.
fn deployment_schema() -> std::sync::Arc<serde_json::Value> {
    let doc = serde_json::json!({
        "components": { "schemas": {
            "io.k8s.api.apps.v1.Deployment": {
                "x-kubernetes-group-version-kind": [{"group": "apps", "version": "v1", "kind": "Deployment"}],
                "properties": {
                    "apiVersion": {"type": "string"},
                    "kind": {"type": "string"},
                    "metadata": {"type": "object"},
                    "spec": {"$ref": "#/components/schemas/DeploymentSpec"}
                }
            },
            "DeploymentSpec": {
                "properties": {
                    "replicas": {"type": "integer"},
                    "selector": {"type": "object"},
                    "strategy": {"type": "object"},
                    "template": {"type": "object"}
                }
            }
        }}
    });
    std::sync::Arc::new(doc)
}

#[test]
fn edit_tab_shows_the_type_of_the_object() {
    kaleido::k8s::schema::remember("apps/v1", Some(deployment_schema()));
    let mut h = harness(1440.0, 900.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    let conn = view.conn().expect("demo connection").clone();
    let kind = kaleido::ui::dock::DockKind::edit(&conn, ObjRef::new("Deployment.apps", "web", "api-gateway"));
    view.dock.open_tab(kind);
    settle(&mut h);
    h.snapshot("edit_tab_type");
}

/// A slice of the v1 Pod schema, for the Create tab's default Pod template.
fn pod_schema() -> std::sync::Arc<serde_json::Value> {
    let doc = serde_json::json!({
        "components": { "schemas": {
            "io.k8s.api.core.v1.Pod": {
                "x-kubernetes-group-version-kind": [{"group": "", "version": "v1", "kind": "Pod"}],
                "properties": {
                    "apiVersion": {"type": "string"},
                    "kind": {"type": "string"},
                    "metadata": {"type": "object"},
                    "spec": {"$ref": "#/components/schemas/PodSpec"}
                }
            },
            "PodSpec": {
                "properties": {
                    "containers": {"type": "array", "items": {"$ref": "#/components/schemas/Container"}},
                    "restartPolicy": {"type": "string", "enum": ["Always", "OnFailure", "Never"]},
                    "serviceAccountName": {"type": "string"}
                }
            },
            "Container": {
                "properties": {"image": {"type": "string"}, "name": {"type": "string"}}
            }
        }}
    });
    std::sync::Arc::new(doc)
}

#[test]
fn create_tab_completes_field_names() {
    // The editor fetches schemas on the runtime, so the typing steps run inside it too.
    let _runtime = runtime().enter();
    kaleido::k8s::schema::remember("v1", Some(pod_schema()));
    let mut h = harness(1440.0, 900.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.dock.open_tab(kaleido::ui::dock::DockKind::create("web".into()));
    settle(&mut h);
    h.get_by(|node| node.role() == Role::MultilineTextInput).click();
    h.key_press_modifiers(egui::Modifiers::CTRL, egui::Key::End);
    h.get_by(|node| node.role() == Role::MultilineTextInput)
        .type_text("  cont");
    settle(&mut h);
    h.snapshot("create_tab_completion");
}

#[test]
fn enter_takes_the_completion_and_then_indents() {
    let _runtime = runtime().enter();
    kaleido::k8s::schema::remember("v1", Some(pod_schema()));
    let mut h = harness(1440.0, 900.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.dock.open_tab(kaleido::ui::dock::DockKind::create("web".into()));
    settle(&mut h);
    h.get_by(|node| node.role() == Role::MultilineTextInput).click();
    h.key_press_modifiers(egui::Modifiers::CTRL, egui::Key::End);
    h.get_by(|node| node.role() == Role::MultilineTextInput)
        .type_text("  cont");
    settle(&mut h);
    // Enter takes the highlighted suggestion instead of starting a new line.
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    let text = h
        .get_by(|node| node.role() == Role::MultilineTextInput)
        .value()
        .unwrap_or_default();
    assert!(text.ends_with("  containers:"), "after accepting: {text:?}");
    // The next Enter is a plain newline, indented one level under the list's key.
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    let text = h
        .get_by(|node| node.role() == Role::MultilineTextInput)
        .value()
        .unwrap_or_default();
    assert!(text.ends_with("  containers:\n    "), "after Enter: {text:?}");
}

#[test]
fn tab_indents_in_the_editor() {
    let _runtime = runtime().enter();
    kaleido::k8s::schema::remember("v1", Some(pod_schema()));
    let mut h = harness(1440.0, 900.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.dock.open_tab(kaleido::ui::dock::DockKind::create("web".into()));
    settle(&mut h);
    h.get_by(|node| node.role() == Role::MultilineTextInput).click();
    h.key_press_modifiers(egui::Modifiers::CTRL, egui::Key::End);
    h.key_press(egui::Key::Tab);
    settle(&mut h);
    let text = h
        .get_by(|node| node.role() == Role::MultilineTextInput)
        .value()
        .unwrap_or_default();
    assert!(text.ends_with("\n  "), "after Tab: {text:?}");
}

#[test]
fn shift_tab_outdents_the_line() {
    let _runtime = runtime().enter();
    kaleido::k8s::schema::remember("v1", Some(pod_schema()));
    let mut h = harness(1440.0, 900.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.dock.open_tab(kaleido::ui::dock::DockKind::create("web".into()));
    settle(&mut h);
    h.get_by(|node| node.role() == Role::MultilineTextInput).click();
    h.key_press_modifiers(egui::Modifiers::CTRL, egui::Key::End);
    h.key_press(egui::Key::Tab);
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Tab);
    settle(&mut h);
    let text = h
        .get_by(|node| node.role() == Role::MultilineTextInput)
        .value()
        .unwrap_or_default();
    assert!(text.ends_with("\n"), "after Shift+Tab: {text:?}");
}

#[test]
fn preferences_about_checks_for_updates() {
    use kaleido::update::{Asset, Release, State};
    let mut h = harness(1280.0, 800.0);
    open_prefs_section(&mut h, "About");
    for label in ["Installed version", "Check for updates"] {
        assert!(
            h.query_all_by_label_contains(label).next().is_some(),
            "the About page has no {label:?}"
        );
    }
    h.snapshot("preferences_about_idle");

    h.state_mut().update = State::Available(Release {
        version: semver::Version::new(9, 0, 0),
        page: "https://github.com/pattaradol9/kaleido/releases/tag/v9.0.0".into(),
        notes: "Faster log streaming.\n\n- Logs keep their place when you scroll.".into(),
        archive: Some(Asset {
            name: "kaleido-v9.0.0.tar.gz".into(),
            url: "https://example.test/kaleido.tar.gz".into(),
        }),
    });
    settle(&mut h);
    assert!(h.query_all_by_label("Download").next().is_some());
    assert!(h.query_all_by_label("Release page").next().is_some());
    h.snapshot("preferences_about_available");

    h.state_mut().update = State::UpToDate;
    settle(&mut h);
    assert!(h.query_all_by_label("Check again").next().is_some());
}

at_sizes!(traffic, |h| {
    go(&mut h, Page::Traffic);
});

#[test]
fn traffic_detail_shows_headers_and_body() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    // The newest exchange in the demo capture is a PUT with a JSON body both ways.
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.network.select_first();
    // The drawer slides in over a few frames.
    for _ in 0..30 {
        h.step();
    }
    h.snapshot("traffic_detail");
    for label in ["Request", "Latency", "Authorization"] {
        assert!(
            h.query_all_by_label_contains(label).next().is_some(),
            "the detail drawer has no {label:?}"
        );
    }
}

fn traffic_rows(h: &Harness<'_, App>) -> usize {
    h.state()
        .clusters
        .get(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .network
        .rows_shown()
}

#[test]
fn traffic_filters_narrow_the_rows() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    let all = traffic_rows(&h);
    assert!(all >= 8, "the demo cluster has captured traffic: {all}");

    // Errors only keeps the 5xx, the 404 and the NXDOMAIN lookup.
    h.get_by_label("Errors only").click();
    settle(&mut h);
    let errors = traffic_rows(&h);
    assert!(errors > 0 && errors < all, "{errors} of {all}");

    h.get_by_label("Errors only").click();
    settle(&mut h);
    assert_eq!(traffic_rows(&h), all);

    // The page search matches paths.
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.search = "/v1/cart".into();
    settle(&mut h);
    let cart = traffic_rows(&h);
    assert!(cart > 0 && cart < all, "{cart} of {all}");
}

#[test]
fn traffic_lists_database_queries_with_their_statements() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    for text in ["SELECT id, total FROM orders", "INSERT INTO orders"] {
        assert!(
            h.query_all_by_label_contains(text).next().is_some(),
            "no row for {text:?}"
        );
    }
    // The search matches the protocol and the database's name: the three queries and nothing else.
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.search = "postgres".into();
    settle(&mut h);
    assert_eq!(traffic_rows(&h), 3);

    // A failed statement counts as an error.
    h.get_by_label("Errors only").click();
    settle(&mut h);
    assert_eq!(traffic_rows(&h), 1);
}

#[test]
fn traffic_lists_grpc_calls_by_service_and_method() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    assert!(
        h.query_all_by_label_contains("shop.checkout.v1.Checkout/PlaceOrder")
            .next()
            .is_some(),
        "the gRPC call is listed under its service and method"
    );
    // gRPC failures count as errors even though the HTTP status is 200.
    let all = traffic_rows(&h);
    h.get_by_label("Errors only").click();
    settle(&mut h);
    assert!(
        h.query_all_by_label_contains("shop.checkout.v1.Checkout/GetQuote")
            .next()
            .is_some()
    );
    assert!(
        h.query_all_by_label_contains("shop.checkout.v1.Checkout/PlaceOrder")
            .next()
            .is_none()
    );
    assert!(traffic_rows(&h) < all);
}

#[test]
fn traffic_map_draws_workloads_and_their_calls() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .network
        .show_map();
    settle(&mut h);
    let size = |h: &Harness<'_, App>| {
        h.state()
            .clusters
            .get(kaleido::demo::CLUSTER_ID)
            .expect("demo view")
            .network
            .map_size()
            .expect("the map was built")
    };
    // storefront and api-gateway (also reached through its service), checkout, and the database
    // checkout queries.
    let (nodes, edges) = size(&h);
    assert_eq!(
        (nodes, edges),
        (4, 3),
        "pods and services collapse into their workloads"
    );
    h.snapshot("traffic_map");

    // DNS lookups add the cluster's DNS and a line from each caller.
    h.get_by_label("Include DNS lookups").click();
    settle(&mut h);
    let (with_dns_nodes, with_dns_edges) = size(&h);
    assert!(
        with_dns_nodes > nodes && with_dns_edges > edges,
        "{with_dns_nodes} boxes, {with_dns_edges} lines"
    );
}

#[test]
fn traffic_names_the_caller_of_a_call_that_came_through_a_sidecar() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    // The sidecar hands the call to the gateway from 127.0.0.6; the service account its
    // certificate names (storefront) says who it was.
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.search = "limit=50".into();
    settle(&mut h);
    assert_eq!(traffic_rows(&h), 1);
    assert!(
        h.query_all_by_label_contains("127.0.0.6").next().is_none(),
        "the sidecar's address isn't shown as the caller"
    );
    // And on the map it is one line from storefront, not from an address nobody knows.
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.search.clear();
    view.network.show_map();
    settle(&mut h);
    let view = h.state().clusters.get(kaleido::demo::CLUSTER_ID).expect("demo view");
    let (nodes, _) = view.network.map_size().expect("the map was built");
    assert_eq!(
        nodes, 4,
        "storefront, api-gateway, checkout and the database: no 127.0.0.6 box"
    );
}

#[test]
fn traffic_offers_to_install_the_agent() {
    use kaleido::k8s::observe::Status;
    use kaleido::ui::network::NetworkState;
    let mut h = harness(1440.0, 900.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.network = NetworkState::fixed(Status::absent(), None);
    go(&mut h, Page::Traffic);
    for label in [
        "Capture network traffic",
        "Install agent",
        "Also read TLS traffic (OpenSSL), with extra privileges",
        "Also read inside pods with an Istio sidecar, with extra privileges",
    ] {
        assert!(
            h.query_all_by_label_contains(label).next().is_some(),
            "the install card has no {label:?}"
        );
    }
    h.snapshot("traffic_install");
}

#[test]
fn traffic_waits_for_a_capture_to_start() {
    use kaleido::k8s::observe::Status;
    use kaleido::ui::network::NetworkState;
    let mut h = harness(1440.0, 900.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    let status = Status {
        installed: true,
        desired: 3,
        ready: 3,
        image: kaleido_observe_proto::default_image(),
        tls: false,
        mesh: false,
    };
    view.network = NetworkState::fixed(status, None);
    go(&mut h, Page::Traffic);
    assert!(h.query_all_by_label_contains("Start capture").next().is_some());
    assert!(h.query_all_by_label_contains("Uninstall").next().is_some());
    h.snapshot("traffic_idle");
}

fn istio_mesh() -> kaleido::k8s::istio::Mesh {
    use kaleido::k8s::istio::{Binding, ControlPlane, Mesh, NamespaceInfo, Proxy};
    let plane = |revision: &str, version: &str| ControlPlane {
        revision: revision.into(),
        namespace: "istio-system".into(),
        version: version.into(),
        ready: 2,
        replicas: 2,
        release: None,
    };
    let proxy = |pod: &str, version: &str, revision: &str| Proxy {
        namespace: "shop".into(),
        pod: pod.into(),
        version: version.into(),
        revision: revision.into(),
    };
    Mesh {
        planes: vec![plane("1-30-1", "1.30.1"), plane("default", "1.30.1")],
        tags: [("prod".to_string(), "1-30-1".to_string())].into(),
        namespaces: vec![NamespaceInfo {
            name: "shop".into(),
            binding: Binding::Revision("prod".into()),
            revision: Some("1-30-1".into()),
        }],
        proxies: vec![proxy("web-1", "1.30.1", "1-30-1"), proxy("web-2", "1.29.4", "1-30-1")],
        ..Mesh::default()
    }
}

#[test]
fn istio_upgrade_page_says_so_when_the_cluster_has_no_istio() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 800.0);
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .istio = IstioState::pinned(Default::default());
    go(&mut h, Page::IstioUpgrade);
    assert_eq!(page(&h), Page::IstioUpgrade);
    assert!(h.query_by_label("No Istio control plane").is_some());
}

#[test]
fn istio_upgrade_page_lists_control_planes_and_stale_proxies() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 800.0);
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .istio = IstioState::pinned(istio_mesh());
    go(&mut h, Page::IstioUpgrade);
    assert!(h.query_by_label("Control planes").is_some() || h.query_by_label("CONTROL PLANES").is_some());
    assert!(h.query_all_by_label("1-30-1").count() >= 1);
    assert!(
        h.query_all_by_label("prod").count() >= 1,
        "the tag shows against its revision"
    );
    assert!(
        h.query_by_label("1× 1.29.4, 1× 1.30.1").is_some(),
        "the namespace's proxies are counted by version"
    );
}

#[test]
fn istio_upgrade_wizard_offers_each_way_to_upgrade() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 800.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.istio = IstioState::pinned(istio_mesh());
    view.istio.open_wizard();
    go(&mut h, Page::IstioUpgrade);
    for mode in ["In-place upgrade", "Canary upgrade", "Promote a tag", "Abort a canary"] {
        assert!(h.query_by_label(mode).is_some(), "{mode} should be a choice");
    }
    // Each choice has its own settings on the next page.
    for (mode, field) in [
        ("Promote a tag", "Point it at"),
        ("Abort a canary", "Canary to remove"),
        ("In-place upgrade", "Upgrade to version"),
    ] {
        h.get_by_label(mode).click();
        settle(&mut h);
        h.get_by_label("Continue").click();
        settle(&mut h);
        assert!(h.query_by_label(field).is_some(), "{mode} asks for {field}");
        assert!(
            h.query_all_by_label_contains("Enter the version").count() > 0 || mode != "In-place upgrade",
            "without a version the steps can't be shown, and the wizard says why"
        );
        h.get_by_label("Back").click();
        settle(&mut h);
    }
}

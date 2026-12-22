//! UI tests on the demo cluster: screenshots at several window sizes, compared with the PNGs in
//! `tests/snapshots/`, plus a few interactions. `UPDATE_SNAPSHOTS=1 cargo test --test ui` accepts
//! new screenshots after an intended visual change.

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT as _;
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
    // The app holds the runtime's guard for its whole life (src/main.rs), so frames can start
    // background tasks; the harness does the same while it steps.
    let _runtime = runtime().enter();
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

/// A ConfigMap's values are copied from the value's own button, which then reports that it copied.
#[test]
fn config_map_values_can_be_copied_from_the_drawer() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("ConfigMap".into()));
    open_details(&mut h, "ConfigMap", "api-gateway-config");
    h.get_all_by_label("Copy value")
        .next()
        .expect("a copy button for each value")
        .click();
    settle(&mut h);
    assert!(h.query_by_label("Copied").is_some(), "the button says it copied");
}

at_sizes!(configure, |h| {
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
    h.get_by_label("Configure").click();
    settle(&mut h);
});

/// Completed init containers fold away, so the containers and the events stay on the first screen;
/// clicking the caption opens them, and with a failed one they start open.
#[test]
fn completed_init_containers_fold_away() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "api-gateway");
    assert_eq!(
        h.query_all_by_label("istio-init").count(),
        1,
        "only the folded section's caption names the init container"
    );
    h.get_by_label_contains("INIT CONTAINERS").click();
    settle(&mut h);
    assert_eq!(
        h.query_all_by_label("istio-init").count(),
        2,
        "clicking the caption opens the init container's card"
    );
    h.snapshot("details_init_containers_open");
}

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
fn drawer_logs_container_menu_matches_the_log_pod_picker() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
    h.get_by_label("Logs").click();
    settle(&mut h);
    let picker = h
        .get_by(|node| node.role() == Role::ComboBox && node.label().as_deref() == Some("All pods"))
        .rect();
    h.get_by_label("All pods").click();
    settle(&mut h);
    let pod_option = h
        .get_by(|node| node.role() == Role::Button && node.label().as_deref() == Some("All pods"))
        .rect();

    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "api-gateway");
    h.query_all_by_label("Logs").next().expect("drawer Logs menu").click();
    settle(&mut h);
    h.get_by(|node| node.role() == Role::Button && node.label().as_deref() == Some("istio-proxy"))
        .click();
    settle(&mut h);
    let container_picker = h
        .get_by(|node| node.role() == Role::ComboBox && node.label().as_deref() == Some("istio-proxy"))
        .rect();
    assert_eq!(container_picker.size(), picker.size());
    h.query_all_by_label("istio-proxy")
        .next()
        .expect("selected container")
        .click();
    settle(&mut h);
    let container_option = h
        .get_by(|node| node.role() == Role::Button && node.label().as_deref() == Some("istio-proxy"))
        .rect();
    // Rect sizes subtract screen coordinates. Permit only one rounding unit at that scale.
    let epsilon = f32::EPSILON
        * container_option
            .max
            .to_vec2()
            .max_elem()
            .max(pod_option.max.to_vec2().max_elem());
    assert!(
        (container_option.size() - pod_option.size()).abs().max_elem() <= epsilon,
        "{container_option:?} vs {pod_option:?}"
    );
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
    assert!(
        h.query_by_label("Deployments").is_none(),
        "Workloads starts collapsed on Cluster Overview"
    );
    h.get_by_label("Workloads").click();
    settle(&mut h);
    h.get_by_label("Deployments").click();
    settle(&mut h);
    assert_eq!(page(&h), Page::Kind("Deployment.apps".into()));
}

#[test]
fn hotbar_button_opens_the_assistant() {
    let mut h = harness(1440.0, 900.0);
    // The hotbar button labels itself with its shortcut, so the page's plain "AI Assistant"
    // breadcrumb cannot match it.
    h.get_by_label_contains("AI Assistant (").click();
    settle(&mut h);
    assert_eq!(page(&h), Page::Chat);
    assert!(h.query_by_label("Set up AI Assistant").is_some());
    for label in ["Chat history", "New chat", "Clear"] {
        assert!(h.query_by_label(label).is_none(), "unexpected chat action {label}");
    }
    h.get_by_label("Open AI Preferences").click();
    settle(&mut h);
    assert!(matches!(h.state().screen, Screen::Preferences));
}

/// The hotbar's assistant button sits right above the command palette.
#[test]
fn hotbar_assistant_sits_above_the_command_palette() {
    let h = harness(1440.0, 900.0);
    let assistant = h.get_by_label_contains("AI Assistant (").rect();
    let command = h.get_by_label_contains("Command palette").rect();
    assert!(
        assistant.bottom() < command.top(),
        "the assistant must sit above the command palette"
    );
    assert!(
        (assistant.center().x - command.center().x).abs() < 1.0,
        "both sit in the hotbar's column"
    );
}

/// The header row: the Clear and History buttons sit vertically centered on the title, History
/// left of Clear.
#[test]
fn the_chat_header_buttons_sit_centered_beside_the_title() {
    let mut h = harness(1440.0, 900.0);
    let mut connection = kaleido::ai::Connection::new(kaleido::ai::Provider::OpenAi);
    connection.has_key = true;
    h.state_mut().settings.ai_connections = Some(vec![connection]);
    go(&mut h, Page::Chat);
    let clear = h.get_by_label("Clear").rect();
    let history = h.get_by_label("Chat history").rect();
    // Two nodes carry "AI Assistant": the page's breadcrumb and the header's title. The title is
    // the one that sits on the buttons' row.
    let title = h
        .get_all_by_label("AI Assistant")
        .filter(|node| node.accesskit_node().role() != Role::Button)
        .map(|node| node.rect())
        .min_by_key(|rect| (rect.center().y - clear.center().y).abs() as u32)
        .expect("the AI Assistant header title");
    assert!(
        (clear.center().y - title.center().y).abs() < 2.0,
        "Clear must center on the title row"
    );
    assert!(
        (history.center().y - title.center().y).abs() < 2.0,
        "History must center on the title row"
    );
    assert!(history.right() < clear.left(), "History sits left of Clear");
    assert!(title.left() < history.left(), "The title sits left of the buttons");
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
fn narrow_windows_scroll_the_columns_instead_of_hiding_them() {
    let mut h = harness(1920.0, 1080.0);
    go(&mut h, Page::Kind("Pod".into()));
    assert!(
        h.query_by_label_contains("Columns  +").is_none(),
        "columns are never hidden to fit the window"
    );
    h.set_size(egui::vec2(640.0, 400.0));
    settle(&mut h);
    assert!(
        h.query_by_label_contains("Columns  +").is_none(),
        "columns are never hidden to fit the window"
    );
    // The table is wider than the card now: the rightmost header lies past the window's edge,
    // reached with the card's horizontal scroll bar.
    let status = h
        .query_by_label_contains("STATUS")
        .expect("the last column is still laid out");
    assert!(
        status.rect().right() > 640.0,
        "the table overflows instead of hiding columns: {:?}",
        status.rect()
    );
    // Wheeling sideways over the rows carries every column along together.
    h.event(egui::Event::PointerMoved(egui::pos2(320.0, 300.0)));
    h.step();
    let before = h
        .query_by_label_contains("NAMESPACE")
        .expect("the namespace header")
        .rect();
    h.event(egui::Event::MouseWheel {
        source: egui::MouseWheelSource::Unknown,
        unit: egui::MouseWheelUnit::Point,
        delta: egui::Vec2::new(-60.0, 0.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.step();
    let after = h
        .query_by_label_contains("NAMESPACE")
        .expect("the namespace header")
        .rect();
    assert!(
        after.right() < before.right() - 20.0,
        "the columns move together with the scroll: {before:?} -> {after:?}"
    );
}

#[test]
fn preferences_mirrors_the_resized_sidebar_and_locks_its_edge() {
    let mut h = harness(1440.0, 900.0);
    // Measure the painted panel, since only the cluster's rows sit inside a scroll area.
    let edge = |h: &Harness<'_, App>| {
        h.output()
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r)
                    if r.fill == h.state().palette.sidebar
                        && r.rect.width() >= kaleido::ui::width::SIDE_PANEL_MIN
                        && r.rect.height() > 500.0 =>
                {
                    Some(r.rect.right_center())
                }
                _ => None,
            })
            .expect("painted navigation panel")
    };
    for delta in [72.0, -96.0] {
        let from = edge(&h);
        drag_from_to(&mut h, from, from + egui::vec2(delta, 0.0));
        settle(&mut h);
        let resized = edge(&h).x;
        assert!(
            (resized - from.x) * delta.signum() > 20.0,
            "drag did not resize the cluster sidebar"
        );
        h.state_mut().screen = Screen::Preferences;
        settle(&mut h);
        let prefs = edge(&h);
        assert_eq!(prefs.x, resized);
        let text = h.state().palette.text;
        assert!(h.output().shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if t.galley.text() == "Kubeconfig sources" && t.galley.job.sections[0].format.color == text)));
        drag_from_to(&mut h, prefs, prefs - egui::vec2(delta, 0.0));
        settle(&mut h);
        assert_eq!(edge(&h).x, resized);
        h.state_mut().screen = Screen::Cluster(kaleido::demo::CLUSTER_ID.into());
        settle(&mut h);
        assert_eq!(edge(&h).x, resized);
    }
}

#[test]
fn sidebar_keeps_its_width() {
    let mut h = harness(1440.0, 900.0);
    let width = |h: &Harness<'_, App>| h.get_by_label("Custom Resources").rect().width();
    let before = width(&h);
    for _ in 0..30 {
        h.step();
    }
    assert_eq!(before, width(&h), "the sidebar must not grow frame by frame");
}

/// A long assistant answer with a wide table and mixed Thai/English lists, like the ones the
/// agent produces.
const LONG_MARKDOWN: &str = "\
### Deployment status

| Component | Replicas | สถานะ |
| --- | --- | --- |
| api-gateway-with-a-very-long-name-to-make-this-column-wide | five-replicas | Ready |
| billing-worker | two-replicas | พร้อมใช้งาน |

รายการที่ต้องแก้ไข:

- Scale `api-gateway` to 5 replicas
- Restart the `billing-worker` pods ทีละตัว เพื่อไม่ให้ผู้ใช้เห็นข้อผิดพลาด
  - ถ้า pod ล้มเหลว ให้ rollback กลับทันที
  - The rollout has to finish before the next step starts

ย่อหน้าสุดท้ายอธิบายรายละเอียดของการแก้ไขทั้งหมดก่อนที่จะดำเนินการต่อ.
";

/// A short assistant answer whose table needs far narrower columns than [`LONG_MARKDOWN`]'s.
const SHORT_MARKDOWN: &str = "\
### Pod status

| Component | Replicas | สถานะ |
| --- | --- | --- |
| pod | one-replica | Ready |
";

/// Two markdown answers must lay out one below the other, and each table must size its own
/// columns: the viewer's widgets (tables, lists) hang off each message's own id space, so one
/// message's table can neither overlap another's nor inherit the column widths it cached.
#[test]
fn assistant_markdown_messages_render_one_below_the_other() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Chat);
    let message = |text: &str| kaleido::ui::chat::ChatMessage {
        role: kaleido::ui::chat::Role::Assistant,
        text: text.into(),
        summary: String::new(),
        call: None,
        ok: None,
        pending: false,
        denied: false,
        images: Vec::new(),
        reasoning: None,
        usage: None,
    };
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .chat
        .messages
        .extend([message(LONG_MARKDOWN), message(SHORT_MARKDOWN)]);
    settle(&mut h);
    // One cell of each table's second column: a name nothing else on the page shares.
    let wide = h.get_by_label_contains("five-replicas").rect();
    let narrow = h.get_by_label_contains("one-replica").rect();
    // The second message renders below the first, never on top of it.
    assert!(
        narrow.top() >= wide.bottom(),
        "the second message renders below the first, not on top of it"
    );
    // The second table starts its second column right after its own narrow first column, so it
    // did not reuse the first table's cached column widths (which hang off the table's id).
    assert!(
        narrow.left() < wide.left(),
        "each table sizes its own columns; one table inherited another's widths"
    );
}

/// A settled `todo_write` card shows the current plan as a checklist, read from the state the
/// model maintains — the same card updates live as the model rewrites the plan mid-request.
#[test]
fn the_plan_card_renders_the_current_checklist() {
    use kaleido::ai::agent::{Todo, TodoPriority, TodoStatus};

    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Chat);
    {
        let view = h
            .state_mut()
            .clusters
            .get_mut(kaleido::demo::CLUSTER_ID)
            .expect("demo view");
        view.chat.todos = vec![
            Todo {
                content: "List pods".into(),
                status: TodoStatus::Completed,
                priority: TodoPriority::Medium,
            },
            Todo {
                content: "Patch checkout".into(),
                status: TodoStatus::InProgress,
                priority: TodoPriority::High,
            },
            Todo {
                content: "Verify rollout".into(),
                status: TodoStatus::Pending,
                priority: TodoPriority::Low,
            },
        ];
        view.chat.messages.push(kaleido::ui::chat::ChatMessage {
            role: kaleido::ui::chat::Role::Tool,
            text: r#"{"oldTodos":[],"todos":[],"summary":"Plan updated: 1 pending, 1 in progress, 1 completed"}"#
                .into(),
            summary: "Plan updated: 1 pending, 1 in progress, 1 completed".into(),
            call: Some(kaleido::ai::ToolCall {
                id: "plan-1".into(),
                name: "todo_write".into(),
                arguments: serde_json::json!({}),
            }),
            ok: Some(true),
            pending: false,
            denied: false,
            images: Vec::new(),
            reasoning: None,
            usage: None,
        });
    }
    settle(&mut h);
    // The row's summary and each item of the checklist are on the page.
    assert!(
        h.query_by_label_contains("Plan updated").is_some(),
        "the plan row's summary shows"
    );
    for item in ["List pods", "Patch checkout", "Verify rollout"] {
        assert!(
            h.query_by_label_contains(item).is_some(),
            "the checklist lacks {item:?}"
        );
    }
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
fn preferences_appearance_switches_the_app_icon() {
    let mut h = harness(1280.0, 800.0);
    // Appearance is the section Preferences opens on.
    h.state_mut().screen = Screen::Preferences;
    settle(&mut h);
    assert_eq!(h.state().settings.app_icon, "classic");
    for style in kaleido::app_icon::APP_ICONS {
        assert!(
            h.query_by_label(&format!("{} app icon", style.name)).is_some(),
            "the picker lacks {}",
            style.name
        );
    }

    h.get_by_label("Neon app icon").click();
    settle(&mut h);
    assert_eq!(h.state().settings.app_icon, "neon");
    assert_eq!(kaleido::app_icon::selected(&h.ctx).id, "neon");
}

#[test]
fn terminal_and_chat_fonts_are_typed_like_vs_code() {
    use kaleido::theme;

    let mut h = harness(1280.0, 800.0);
    h.state_mut().settings.terminal_font_family.clear();
    h.state_mut().screen = Screen::Preferences;
    settle(&mut h);
    // The interface font is fixed: Appearance offers no font family.
    assert!(h.query_by_label("Font family").is_none());

    // A list of names, the first installed one used, applied when the field is left.
    open_prefs_section(&mut h, "Terminal");
    let field = h.get_by(|node| node.placeholder() == Some(theme::DEFAULT_TERMINAL_FONT));
    field.focus();
    field.type_text("'No Such Font', Hack");
    settle(&mut h);
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(h.state().settings.terminal_font_family, "'No Such Font', Hack");
    h.ctx.fonts(|fonts| {
        let families = &fonts.definitions().families;
        assert_eq!(families[&theme::terminal_font(13.0).family][0], "Hack");
        assert_eq!(families[&egui::FontFamily::Proportional][0], "open-sans");
    });
    assert!(h.query_by_label_contains("Not installed").is_none());

    // A chat font none of whose names is installed says so, and the chat keeps the interface's.
    open_prefs_section(&mut h, "AI");
    let field = h.get_by(|node| node.placeholder() == Some(theme::DEFAULT_UI_FONT));
    field.focus();
    field.type_text("No Such Font");
    settle(&mut h);
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(h.state().settings.ai_chat_font_family.as_deref(), Some("No Such Font"));
    assert!(h.query_by_label("Not installed; Open Sans is used").is_some());
    h.ctx.fonts(|fonts| {
        let families = &fonts.definitions().families;
        assert_eq!(
            families[&theme::chat_family()],
            families[&egui::FontFamily::Proportional]
        );
    });

    // A field with text shows no placeholder; it is found by its text.
    let field = h.get_by(|node| node.role() == Role::TextInput && node.value().as_deref() == Some("No Such Font"));
    field.focus();
    field.type_text(", Inter");
    settle(&mut h);
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(
        h.state().settings.ai_chat_font_family.as_deref(),
        Some("No Such Font, Inter")
    );
    assert!(h.query_by_label_contains("Not installed").is_none());
    h.ctx.fonts(|fonts| {
        let families = &fonts.definitions().families;
        assert_eq!(families[&theme::chat_family()][0], "chat-regular");
        assert_eq!(families[&egui::FontFamily::Proportional][0], "open-sans");
    });

    h.state_mut().screen = Screen::Cluster(kaleido::demo::CLUSTER_ID.into());
    go(&mut h, Page::Chat);
    assert!(h.query_by_label("Set up AI Assistant").is_some());
}

#[test]
fn the_display_scale_can_be_picked_or_typed() {
    let mut h = harness(1280.0, 800.0);
    // Appearance is the page Preferences opens on.
    h.state_mut().screen = Screen::Preferences;
    settle(&mut h);
    // Without a monitor to measure, Auto is the designed size; the box beside it shows the same.
    assert!(h.query_by_label("Display scale").is_some());
    assert!(
        h.query_by_label("Auto (100%)").is_some(),
        "the list should lead with Auto"
    );
    assert!(
        h.query_all_by_label_contains("100%").count() >= 2,
        "the box should show the scale in percent besides the list"
    );

    // A scale chosen in the settings is what the interface runs at, times the font size's zoom.
    h.state_mut().settings.display_scale = Some(1.5);
    let expected = h.state().settings.ui_scale() * 1.5;
    assert!((h.state().scale() - expected).abs() < 1e-6);
    settle(&mut h);
    assert!(
        h.query_by_label("150%").is_some(),
        "the list should show the chosen scale"
    );
}

#[test]
fn ai_add_connection_requires_testing_before_creating() {
    let mut h = harness(1280.0, 800.0);
    open_prefs_section(&mut h, "AI");

    assert!(h.query_by_label("Create connection").is_none());
    h.get_by_label("Add connection").click();
    settle(&mut h);
    assert!(h.query_by_label("Add AI connection").is_some());
    assert!(h.get_by_label("Test").accesskit_node().is_disabled());
    assert!(h.query_by_label("Chat model").is_none());
    h.get_by(|node| node.role() == Role::ComboBox && node.label().as_deref() == Some("OpenAI"))
        .click();
    settle(&mut h);
    for label in [
        "Custom endpoints",
        "Custom OpenAI-compatible",
        "Custom Claude-compatible",
        "Hosted providers",
    ] {
        assert!(h.query_by_label(label).is_some(), "missing {label}");
    }
    h.get_by_label("Anthropic").click();
    settle(&mut h);
    assert!(h.get_by_label("Create connection").accesskit_node().is_disabled());
    assert!(h.query_by_label("Default model").is_none());
    h.get_by_label("Cancel").click();
    settle(&mut h);

    assert!(h.state().settings.ai_connections().is_empty());
    assert!(h.query_by_label("Create connection").is_none());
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
        "Load testing",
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
fn catalog_full_rows_keep_the_page_gutter() {
    for (width, columns) in [(1104.0, 3), (1440.0, 4), (1740.0, 5)] {
        let mut h = harness(width, 720.0);
        let entry = h.state().catalog.clusters[0].clone();
        h.state_mut().catalog.clusters = (0..columns * 6)
            .map(|i| {
                let mut cluster = entry.clone();
                cluster.id = format!("cluster-{i}");
                cluster.context = format!("cluster-{i}");
                cluster
            })
            .collect();
        on_catalog(&mut h);
        let name = format!("cluster-{}", columns - 1);
        let y = h.get_by_label(&name).rect().center().y as u32;
        let card = h.state().palette.card.to_array();
        let image = h.render().expect("render catalog grid");
        // Scan inward from the page background to the lighter card outline.
        let right = (0..image.width())
            .rev()
            .find(|&x| image.get_pixel(x, y).0[0] > card[0])
            .expect("right card border");
        let gutter = (image.width() - right - 1) as f32 / h.ctx.pixels_per_point();
        assert!(
            (gutter - kaleido::ui::pad::PAGE_X).abs() <= 1.0,
            "width {width}, right gutter {gutter}"
        );
    }
}

#[test]
fn catalog_name_opens_on_one_click() {
    let mut h = harness(1440.0, 900.0);
    on_catalog(&mut h);
    let _runtime = runtime().enter();
    let name = h
        .get_all_by_label("demo-cluster")
        .max_by(|a, b| a.rect().width().total_cmp(&b.rect().width()))
        .expect("cluster name");
    name.click();
    settle(&mut h);
    assert!(screen_is_cluster(&h), "one click on the cluster name must open it");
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
fn logs_from_drawer_resume_follow_on_back_to_bottom_and_clear() {
    use kaleido::ui::dock::DockKind;

    let _runtime = runtime().enter();
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "grafana");
    h.get_all_by_label("Logs").next().expect("drawer Logs button").click();
    settle(&mut h);

    let query = |h: &Harness<'_, App>| {
        let dock = &h.state().clusters[kaleido::demo::CLUSTER_ID].dock;
        let DockKind::Logs(tab) = &dock.tabs[dock.active].kind else {
            panic!("expected logs dock");
        };
        (tab.query.follow, tab.query.previous)
    };
    h.get_by_label("Follow").click();
    h.get_by_label("Previous container").click();
    settle(&mut h);
    assert_eq!(query(&h), (false, true));
    h.get_by_label("Back to bottom").click();
    settle(&mut h);
    assert_eq!(query(&h), (true, false));

    h.get_by_label("Follow").click();
    settle(&mut h);
    let search = h.get_by(|node| node.placeholder() == Some("Search logs"));
    search.focus();
    search.type_text("missing");
    settle(&mut h);
    assert_eq!(query(&h), (false, false));
    h.get_by_label("Clear").click();
    settle(&mut h);
    assert_eq!(query(&h), (true, false));
}

#[test]
fn logs_from_drawer_center_controls_in_each_toolbar_row() {
    let _runtime = runtime().enter();
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "grafana");
    h.get_all_by_label("Logs").next().expect("drawer Logs button").click();
    settle(&mut h);

    let tail_center = h.get_by(|node| node.role() == Role::SpinButton).rect().center().y;
    let bottom = h.get_by_label("Back to bottom").rect();
    for label in ["Follow", "Wrap", "Timestamps", "Previous container"] {
        let button = h.get_by_label(label).rect();
        assert!(button.right() <= bottom.left(), "{label} must be before Back to bottom");
    }
    for label in [
        "Follow",
        "Wrap",
        "Timestamps",
        "Previous container",
        "Back to bottom",
        "Save",
    ] {
        let button = h.get_by_label(label).rect();
        assert!((button.width() - button.height()).abs() <= 0.75, "{label}: {button:?}");
        assert!((tail_center - button.center().y).abs() <= 0.75, "{label}: {button:?}");
    }
    let tail_label = h.get_by_label("Tail lines").rect();
    assert!((tail_center - tail_label.center().y).abs() <= 0.75);

    let search_input_center = |h: &Harness<'_, App>| {
        h.get_by(|node| node.placeholder() == Some("Search logs"))
            .rect()
            .center()
            .y
    };
    let center = search_input_center(&h);
    for label in ["Filter", "Search"] {
        let button = h.get_by_label(label).rect();
        assert!((button.width() - button.height()).abs() <= 0.75, "{label}: {button:?}");
        assert!((center - button.center().y).abs() <= 0.75, "{label}: {button:?}");
    }

    h.get_by_label("Search").click();
    settle(&mut h);
    let center = search_input_center(&h);
    let field = h.get_by(|node| node.placeholder() == Some("Search logs")).rect();
    assert!(field.width() <= kaleido::ui::width::LOG_SEARCH);
    for label in ["Match case", "Whole word", "Regex"] {
        let button = h.get_by_label(label).rect();
        assert!((button.width() - button.height()).abs() <= 0.75, "{label}: {button:?}");
    }
    for label in [
        "Filter",
        "Search",
        "Match case",
        "Whole word",
        "Regex",
        "Previous match",
        "Next match",
        "0 matches",
    ] {
        let y = h.get_by_label(label).rect().center().y;
        assert!((center - y).abs() <= 0.75, "{label}: {y} vs {center}");
    }
}

#[test]
fn deployment_logs_from_drawer_open_an_all_pods_tab() {
    let _runtime = runtime().enter();
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "api-gateway");
    h.get_by_label("Logs").click();
    settle(&mut h);

    let view = &h.state().clusters[kaleido::demo::CLUSTER_ID];
    assert!(view.details.is_none());
    assert!(view.dock.open);
    let tab = &view.dock.tabs[view.dock.active];
    assert_eq!(tab.title, "Logs: api-gateway");
    for width in [1440.0, 1024.0] {
        h.set_size(egui::vec2(width, 720.0));
        settle(&mut h);
        let source = h.get_by_label("web/api-gateway").rect();
        let pods = h.get_by_label("All pods").rect();
        let follow = h.get_by_label("Follow").rect();
        let bottom = h.get_by_label("Back to bottom").rect();
        let save = h.get_by_label("Save").rect();
        let namespaces = h.get_by_label("All namespaces").rect();
        let search = h
            .get_by(|node| node.placeholder() == Some("Filter by name or label"))
            .rect();
        assert!(
            source.right() <= pods.left()
                && pods.right() <= follow.left()
                && follow.right() <= bottom.left()
                && bottom.right() <= save.left(),
            "width={width}"
        );
        assert_eq!(pods.center().y, save.center().y);
        assert_eq!(follow.center().y, save.center().y);
        assert_eq!(bottom.center().y, save.center().y);
        assert!(namespaces.right() <= search.left(), "width={width}");
        if width == 1440.0 {
            assert_eq!(pods.width(), kaleido::ui::width::LOG_SOURCE_PICKER);
            assert_eq!(namespaces.width(), kaleido::ui::width::NAMESPACE_PICKER);
        }
        assert!(h.query_by_label("Save…").is_none());
    }

    let pods = h.get_by_label("All pods");
    let picker_size = pods.rect().size();
    pods.click();
    settle(&mut h);
    let option = h.get_by(|node| node.role() == Role::Button && node.label().as_deref() == Some("All pods"));
    let option_size = option.rect().size();
    assert!(option_size.y < kaleido::ui::size::MENU_ROW);
    option.click();
    settle(&mut h);

    go(&mut h, Page::Kind("Pod".into()));
    open_details(&mut h, "Pod", "api-gateway");
    h.get_all_by_label("Logs").next().expect("drawer Logs button").click();
    settle(&mut h);
    h.get_by(|node| node.role() == Role::Button && node.label().as_deref() == Some("istio-proxy"))
        .click();
    settle(&mut h);

    let container = h.get_by(|node| node.role() == Role::ComboBox && node.label().as_deref() == Some("istio-proxy"));
    assert_eq!(container.rect().size(), picker_size);
    container.click();
    settle(&mut h);
    let option = h.get_by(|node| node.role() == Role::Button && node.label().as_deref() == Some("istio-init"));
    assert_eq!(option.rect().size(), option_size);
    option.click();
    settle(&mut h);
    assert!(
        h.query_by(|node| node.role() == Role::ComboBox && node.label().as_deref() == Some("istio-init"))
            .is_some()
    );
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
fn catalog_saved_compact_layout_uses_list() {
    let mut h = harness(1440.0, 900.0);
    h.state_mut().settings.catalog_layout = kaleido::settings::CatalogLayout::Compact;
    h.state_mut().screen = Screen::Catalog;
    settle(&mut h);
    assert!(h.query_all_by_label("Compact").next().is_none());
    assert!(h.query_all_by_label("Cards").next().is_none());
    h.snapshot("catalog_list");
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
            digest: None,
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
    let mut h = harness(1440.0, 900.0);
    demo_view_mut_ref(&h)
        .conn()
        .unwrap()
        .schemas
        .remember("apps/v1", Some(deployment_schema()));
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
    let mut h = harness(1440.0, 900.0);
    demo_view_mut_ref(&h)
        .conn()
        .unwrap()
        .schemas
        .remember("v1", Some(pod_schema()));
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
    let mut h = harness(1440.0, 900.0);
    demo_view_mut_ref(&h)
        .conn()
        .unwrap()
        .schemas
        .remember("v1", Some(pod_schema()));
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
    let mut h = harness(1440.0, 900.0);
    demo_view_mut_ref(&h)
        .conn()
        .unwrap()
        .schemas
        .remember("v1", Some(pod_schema()));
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
    let mut h = harness(1440.0, 900.0);
    demo_view_mut_ref(&h)
        .conn()
        .unwrap()
        .schemas
        .remember("v1", Some(pod_schema()));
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
    for label in [
        "Installed version",
        "Install updates automatically",
        "Check for updates",
    ] {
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
            digest: None,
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

    // The Errors chip keeps the 5xx, the 404 and the NXDOMAIN lookup.
    h.get_by_role_and_label(Role::CheckBox, "Errors").click();
    settle(&mut h);
    let errors = traffic_rows(&h);
    assert!(errors > 0 && errors < all, "{errors} of {all}");

    h.get_by_role_and_label(Role::CheckBox, "Errors").click();
    settle(&mut h);
    assert_eq!(traffic_rows(&h), all);

    // A query matches paths.
    ask(&mut h, "path:/v1/cart");
    let cart = traffic_rows(&h);
    assert!(cart > 0 && cart < all, "{cart} of {all}");
    // The same words without a field are looked for everywhere.
    ask(&mut h, "/v1/cart");
    assert_eq!(traffic_rows(&h), cart);
    // Terms narrow, OR widens, a minus leaves out.
    ask(&mut h, "path:/v1/cart error:true");
    let failed_cart = traffic_rows(&h);
    assert!(failed_cart < cart, "{failed_cart} of {cart}");
    ask(&mut h, "path:/v1/cart OR error:true");
    assert!(traffic_rows(&h) > cart);
    ask(&mut h, "-path:/v1/cart");
    assert_eq!(traffic_rows(&h), all - cart);
}

/// Types a query into the Traffic page's query bar.
fn ask(h: &mut Harness<'_, App>, query: &str) {
    demo_view_mut(h).network.set_query(query);
    settle(h);
}

#[test]
fn traffic_has_its_own_query_bar_instead_of_the_topbar_filters() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    let placeholder = |h: &Harness<'_, App>, start: &str| {
        h.query_by(|node| node.placeholder().is_some_and(|p| p.starts_with(start)))
            .is_some()
    };
    assert!(placeholder(&h, "Query the traffic"), "the page has a query bar");
    // Neither the topbar's search nor its namespaces reach the list below, so they are not there.
    assert!(!placeholder(&h, "Filter by name or label"));
    assert!(h.query_by_label("All namespaces").is_none());
    // The other pages keep them.
    go(&mut h, Page::Kind("Pod".into()));
    assert!(placeholder(&h, "Filter by name or label"));
}

#[test]
fn a_query_that_cannot_be_read_says_why_and_keeps_the_list() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    let all = traffic_rows(&h);
    ask(&mut h, "path:/v1/cart");
    let cart = traffic_rows(&h);
    assert!(cart < all);
    ask(&mut h, "path:/v1/cart status:oops");
    let problem = demo_view_mut(&mut h).network.query_problem().map(str::to_string);
    assert!(problem.is_some_and(|p| p.contains("isn't a number")));
    assert_eq!(traffic_rows(&h), cart, "the last query that worked still filters");
    assert!(
        h.query_all_by_label_contains("isn't a number").next().is_some(),
        "the bar shows the problem"
    );
    ask(&mut h, "path:/v1/cart");
    assert!(demo_view_mut(&mut h).network.query_problem().is_none());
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
    // The protocol and the database's name: the three queries and nothing else.
    ask(&mut h, "proto:postgres");
    assert_eq!(traffic_rows(&h), 3);
    ask(&mut h, "postgres");
    assert_eq!(traffic_rows(&h), 3);

    // A failed statement counts as an error.
    ask(&mut h, "proto:postgres error:true");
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
    ask(&mut h, "error:true");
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
    assert!(h.query_by_label("FROM IP ADDRESS").is_some());
    assert!(h.query_all_by_label_contains("10.42.").next().is_some());
    // The sidecar hands the call to the gateway from 127.0.0.6; the service account its
    // certificate names (storefront) says who it was.
    ask(&mut h, "limit=50");
    assert_eq!(traffic_rows(&h), 1);
    assert!(
        h.query_all_by_label_contains("127.0.0.6").next().is_none(),
        "the sidecar's address isn't shown as the caller"
    );
    // And on the map it is one line from storefront, not from an address nobody knows.
    ask(&mut h, "");
    demo_view_mut(&mut h).network.show_map();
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
    assert!(h.query_all_by_label_contains("Agents").next().is_some());
    h.snapshot("traffic_idle");
}

/// Presses at `from`, drags to `to` and reports whether the window was asked to start a resize.
fn resize_started(h: &mut Harness<'_, App>, from: egui::Pos2, to: egui::Pos2) -> Option<egui::ResizeDirection> {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut found = None;
    let mut look = |h: &Harness<'_, App>| {
        for output in h.output().viewport_output.values() {
            for command in &output.commands {
                if let egui::ViewportCommand::BeginResize(dir) = command {
                    found = Some(*dir);
                }
            }
        }
    };
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(button(from, true));
    h.step();
    look(h);
    for i in 1..=6 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
        h.step();
        look(h);
    }
    h.event(button(to, false));
    h.step();
    h.step();
    found
}

#[test]
fn the_window_resizes_from_every_edge_and_corner() {
    use egui::ResizeDirection as Dir;
    use kaleido::ui::titlebar::{RESIZE_CORNER_PX, RESIZE_EDGE_PX};
    let (w, hgt) = (1280.0, 800.0);
    let mut h = harness(w, hgt);
    // The zones are physical pixels; in points they depend on the scale.
    let ppp = h.ctx.pixels_per_point();
    let (edge, corner) = (RESIZE_EDGE_PX / ppp, RESIZE_CORNER_PX / ppp);
    let (mx, my) = (w / 2.0, hgt / 2.0);
    // A pointer just inside the far end of each zone still starts the resize, and each edge and
    // corner starts its own direction, the corners well away from the strips beside them.
    let cases = [
        // The strip along the top is thinner, so as not to cover the titlebar's buttons.
        (egui::pos2(mx, 2.0), egui::vec2(0.0, -20.0), Dir::North),
        (egui::pos2(mx, hgt - edge + 1.0), egui::vec2(0.0, 20.0), Dir::South),
        (egui::pos2(edge - 1.0, my), egui::vec2(-20.0, 0.0), Dir::West),
        (egui::pos2(w - edge + 1.0, my), egui::vec2(20.0, 0.0), Dir::East),
        (
            egui::pos2(corner - 2.0, corner - 2.0),
            egui::vec2(-20.0, -20.0),
            Dir::NorthWest,
        ),
        (
            egui::pos2(corner - 2.0, hgt - corner + 2.0),
            egui::vec2(-20.0, 20.0),
            Dir::SouthWest,
        ),
        (
            egui::pos2(w - corner + 2.0, hgt - corner + 2.0),
            egui::vec2(20.0, 20.0),
            Dir::SouthEast,
        ),
    ];
    // The top-right corner holds the Close button, so it resizes along the button's right side and
    // along the strip above it.
    if cfg!(target_os = "macos") {
        let ne = egui::pos2(w - corner + 2.0, corner - 2.0);
        assert_eq!(
            resize_started(&mut h, ne, ne + egui::vec2(20.0, -20.0)),
            Some(Dir::NorthEast)
        );
    } else {
        for ne in [egui::pos2(w - 2.0, 14.0), egui::pos2(w - corner + 2.0, 1.0)] {
            assert_eq!(
                resize_started(&mut h, ne, ne + egui::vec2(20.0, -20.0)),
                Some(Dir::NorthEast),
                "pressing at {ne:?}"
            );
        }
        // On the Close button itself a press is a click, not a resize.
        let on_close = egui::pos2(w - 8.0 - 14.0, 16.0);
        assert_eq!(resize_started(&mut h, on_close, on_close + egui::vec2(0.0, 6.0)), None);
    }
    for (from, drag, want) in cases {
        assert_eq!(
            resize_started(&mut h, from, from + drag),
            Some(want),
            "pressing at {from:?}"
        );
    }
    // The titlebar's buttons keep their clicks: a drag zone above a button would take them. The
    // ends of the bar start beyond the corner zones.
    let inset = kaleido::ui::titlebar::bar_inset(&h.ctx);
    assert!(inset >= corner, "the bar's content must start beyond the corner zones");
    if !cfg!(target_os = "macos") {
        // Three 28 x 22 point controls, 4 apart and 8 from the right edge, centred in the 32 point
        // bar: no resize zone lies over any of them below the thin strip above them (the sample
        // stays a point inside, as egui grows each area a little for the pointer).
        let (left, right) = (w - 8.0 - (3.0 * 28.0 + 2.0 * 4.0), w - 8.0);
        for step_x in 0..=12 {
            for step_y in 0..=6 {
                let x = (left + (right - left) * step_x as f32 / 12.0).clamp(left + 1.0, right - 2.0);
                let pos = egui::pos2(x, 7.0 + 18.0 * step_y as f32 / 6.0);
                let layer = h.ctx.layer_id_at(pos);
                assert!(
                    !format!("{layer:?}").contains("window-resize"),
                    "a resize zone covers a window control at {pos:?}"
                );
            }
        }
    }
    // Further in than the edge strip, a press is the app's own business, not a resize.
    let inside = egui::pos2(w - edge - 6.0, my);
    assert_eq!(resize_started(&mut h, inside, inside + egui::vec2(20.0, 0.0)), None);
}

/// Once the window system takes over a resize, the app never sees the button released. The edge
/// zone must not stay "dragged" and keep the resize arrow while the pointer is over the content.
#[test]
fn the_resize_cursor_goes_when_the_pointer_leaves_the_edge() {
    let (w, hgt) = (1280.0, 800.0);
    let mut h = harness(w, hgt);
    let edge = egui::pos2(w - 2.0, hgt / 2.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    h.event(egui::Event::PointerMoved(edge));
    h.step();
    h.event(button(edge, true));
    h.step();
    h.event(egui::Event::PointerMoved(edge - egui::vec2(3.0, 0.0)));
    h.step();
    assert_eq!(
        h.output().platform_output.cursor_icon,
        egui::CursorIcon::ResizeHorizontal
    );
    // No release: the window system has the pointer. Move into the content.
    for x in [w - 60.0, w - 300.0, w / 2.0] {
        h.event(egui::Event::PointerMoved(egui::pos2(x, hgt / 2.0)));
        h.step();
        h.step();
    }
    assert_ne!(
        h.output().platform_output.cursor_icon,
        egui::CursorIcon::ResizeHorizontal,
        "the resize cursor stayed over the content"
    );
}

/// Dragging the titlebar hands the pointer to the window system, and the app never sees the button
/// released. The window controls must still react once the pointer reaches them.
#[test]
fn window_controls_react_after_a_titlebar_drag() {
    if cfg!(target_os = "macos") {
        return; // The window controls are traffic lights on the left there.
    }
    let (w, hgt) = (1280.0, 800.0);
    let mut h = harness(w, hgt);
    let from = egui::pos2(w / 2.0, 16.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(button(from, true));
    h.step();
    let mut started = false;
    for i in 1..=6 {
        h.event(egui::Event::PointerMoved(from + egui::vec2(10.0 * i as f32, 0.0)));
        h.step();
        started |= h
            .output()
            .viewport_output
            .values()
            .any(|o| o.commands.iter().any(|c| matches!(c, egui::ViewportCommand::StartDrag)));
    }
    assert!(started, "dragging the titlebar should ask the window to start moving");
    // The window system carries the move out and the app is never told of the release; what the
    // app reports in its place (eframe asks it through `raw_input_hook`) is fed in here.
    let mut raw = egui::RawInput::default();
    kaleido::ui::titlebar::release_after_grab(&h.ctx, &mut raw);
    for event in raw.events {
        h.event(event);
    }
    // The pointer reaches Close.
    for step in 0..3 {
        h.event(egui::Event::PointerMoved(egui::pos2(w - 22.0 - step as f32, 16.0)));
        h.step();
        h.step();
    }
    assert_eq!(
        h.output().platform_output.cursor_icon,
        egui::CursorIcon::PointingHand,
        "Close did not react to the pointer"
    );
}

#[test]
fn titlebar_buttons_show_a_pointing_hand() {
    if cfg!(target_os = "macos") {
        return; // The window controls are traffic lights on the left there.
    }
    let (w, hgt) = (1280.0, 800.0);
    let mut h = harness(w, hgt);
    let cursor_at = |h: &mut Harness<'_, App>, pos: egui::Pos2| {
        h.event(egui::Event::PointerMoved(pos));
        h.step();
        h.step();
        h.output().platform_output.cursor_icon
    };
    // Each of the three window controls, 28 points wide and 4 apart, 8 from the right edge.
    for index in 0..3 {
        let centre = 8.0 + 14.0 + index as f32 * 32.0;
        let cursor = cursor_at(&mut h, egui::pos2(w - centre, 16.0));
        assert_eq!(
            cursor,
            egui::CursorIcon::PointingHand,
            "{centre} points from the right edge"
        );
    }
    // The bar itself, between the buttons, is only a place to drag.
    assert_eq!(cursor_at(&mut h, egui::pos2(w / 2.0, 16.0)), egui::CursorIcon::Default);
}

/// The window is named after the cluster on screen, and takes the app's own name again on the
/// catalog. The name is drawn in the titlebar, above the cluster's own header.
#[test]
fn titlebar_names_the_cluster_on_screen() {
    use egui_kittest::kittest::Queryable as _;
    let mut h = harness(1440.0, 900.0);
    let bar_height = kaleido::ui::titlebar::bar_height(&h.ctx);
    // How many nodes carry the name inside the bar, where the bar's own drag area is the one node
    // that does; the cluster page's header holds the same name further down.
    let in_bar = |h: &Harness<'_, App>, name: &str| {
        h.query_all_by_label(name)
            .filter(|node| node.rect().center().y < bar_height)
            .count()
    };

    assert_eq!(
        in_bar(&h, "demo-cluster"),
        1,
        "the bar should name the cluster on screen"
    );
    assert_eq!(in_bar(&h, kaleido::app::APP_NAME), 0);

    // A cluster the user renamed shows that name, exactly as the catalog does.
    h.state_mut()
        .settings
        .cluster_names
        .insert(kaleido::demo::CLUSTER_ID.into(), "Tagthai UAT".into());
    settle(&mut h);
    assert_eq!(in_bar(&h, "Tagthai UAT"), 1);
    assert_eq!(in_bar(&h, "demo-cluster"), 0);

    // Back on the catalog, the window is the app's own again.
    h.state_mut().screen = Screen::Catalog;
    settle(&mut h);
    assert_eq!(in_bar(&h, kaleido::app::APP_NAME), 1);
    assert_eq!(in_bar(&h, "Tagthai UAT"), 0);
}

/// While a cluster is open, the titlebar paints its avatar beside its name; on the catalog, the
/// app title appears without a cluster avatar.
#[test]
fn titlebar_shows_the_cluster_icon() {
    let mut h = harness(1440.0, 900.0);
    h.state_mut().settings.cluster_icons.insert(
        kaleido::demo::CLUSTER_ID.into(),
        kaleido::settings::ClusterIcon {
            color: Some("#EF4444".into()),
            image: None,
            mark: kaleido::settings::AvatarMark::Plain,
        },
    );
    settle(&mut h);

    let bar_height = kaleido::ui::titlebar::bar_height(&h.ctx);
    let count_red_in_title = |image: &image::RgbaImage| {
        let mid_x = image.width() / 2;
        let mut count = 0usize;
        for y in 4..(bar_height as u32).saturating_sub(4) {
            for x in mid_x.saturating_sub(150)..(mid_x + 150).min(image.width()) {
                let p = image.get_pixel(x, y);
                if p[0] > 220 && p[1] < 90 && p[2] < 90 {
                    count += 1;
                }
            }
        }
        count
    };

    let cluster_img = h.render().expect("render cluster");
    assert!(
        count_red_in_title(&cluster_img) >= 200,
        "expected cluster avatar pixels in titlebar"
    );

    h.state_mut().screen = Screen::Catalog;
    settle(&mut h);
    let catalog_img = h.render().expect("render catalog");
    assert_eq!(
        count_red_in_title(&catalog_img),
        0,
        "catalog titlebar should not show a cluster avatar"
    );
}

/// Middle of the list's header row, in points, at the window size the tests use.
const HEADER_Y: f32 = 155.0;

/// Where the column borders of the list can be grabbed, by the cursor that shows over the header.
fn column_borders(h: &mut Harness<'_, App>) -> Vec<f32> {
    let mut borders = Vec::new();
    let mut start = None;
    for x in (330..1430).step_by(2) {
        h.event(egui::Event::PointerMoved(egui::pos2(x as f32, HEADER_Y)));
        h.step();
        let on = h.output().platform_output.cursor_icon == egui::CursorIcon::ResizeColumn;
        match (on, start) {
            (true, None) => start = Some(x),
            (false, Some(from)) => {
                borders.push((from + x - 2) as f32 / 2.0);
                start = None;
            }
            _ => {}
        }
    }
    borders
}

fn drag_from_to(h: &mut Harness<'_, App>, from: egui::Pos2, to: egui::Pos2) {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(button(from, true));
    h.step();
    for i in 1..=10 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 10.0)));
        h.step();
    }
    h.event(button(to, false));
    h.step();
    h.step();
}

#[test]
fn a_column_border_follows_the_pointer_and_carries_the_columns_beyond_it() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    let initial = column_borders(&mut h);
    assert!(
        initial.len() >= 4,
        "expected a border between neighbouring columns, got {initial:?}"
    );
    // The border between two flexible columns (Name | Namespace here).
    let k = 1;
    // Dragged a little, the column keeps the width it was given while the stretchy ones give way,
    // so the border lands where it started and the table spans the card again.
    drag_from_to(
        &mut h,
        egui::pos2(initial[k], HEADER_Y),
        egui::pos2(initial[k] - 20.0, HEADER_Y),
    );
    let after = column_borders(&mut h);
    assert_eq!(after.len(), initial.len());
    let width = |b: &[f32]| b[1] - b[0];
    assert!(
        (width(&after) - (width(&initial) - 20.0)).abs() <= 3.0,
        "the column keeps the width it was dragged to: {initial:?} -> {after:?}"
    );
    assert!(
        (after[k] - initial[k]).abs() <= 3.0,
        "the stretchy columns give way so the table spans the card: {initial:?} -> {after:?}"
    );
    // Dragged far beyond what the stretchy columns can give, the table overflows — and there,
    // with nothing left to give, the border carries every column beyond it bodily.
    let now = column_borders(&mut h);
    drag_from_to(
        &mut h,
        egui::pos2(now[0], HEADER_Y),
        egui::pos2(now[0] + 400.0, HEADER_Y),
    );
    let overflowed = column_borders(&mut h);
    let far_before = h.query_by_label_contains("AGE").expect("the last header").rect();
    drag_from_to(
        &mut h,
        egui::pos2(overflowed[0], HEADER_Y),
        egui::pos2(overflowed[0] + 40.0, HEADER_Y),
    );
    let carried = column_borders(&mut h);
    let far_after = h.query_by_label_contains("AGE").expect("the last header").rect();
    assert!(
        far_before.right() > 1392.0,
        "the table overflows the card: {far_before:?}"
    );
    for (i, (b, a)) in overflowed.iter().zip(&carried).enumerate() {
        assert!(
            (a - (b + 40.0)).abs() <= 2.0,
            "border {i} follows the drag: {overflowed:?} -> {carried:?}"
        );
    }
    assert!(
        (far_after.right() - far_before.right() - 40.0).abs() <= 2.0,
        "the far end of the table is carried too: {far_before:?} -> {far_after:?}"
    );
}

#[test]
fn column_borders_can_only_be_grabbed_in_the_header() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    let borders = column_borders(&mut h);
    let x = borders[1];
    // Over the border in a row the pointer is a plain pointer, not a column resize.
    for y in [HEADER_Y + 40.0, HEADER_Y + 120.0, HEADER_Y + 250.0] {
        h.event(egui::Event::PointerMoved(egui::pos2(x, y)));
        h.step();
        h.step();
        assert_ne!(
            h.output().platform_output.cursor_icon,
            egui::CursorIcon::ResizeColumn,
            "no resize cursor over a row at y={y}"
        );
    }
    // And dragging from a row there leaves every border where it was.
    drag_from_to(
        &mut h,
        egui::pos2(x, HEADER_Y + 40.0),
        egui::pos2(x - 40.0, HEADER_Y + 40.0),
    );
    let after = column_borders(&mut h);
    assert_eq!(after.len(), borders.len());
    for (a, b) in after.iter().zip(&borders) {
        assert!(
            (a - b).abs() <= 2.0,
            "a drag in a row must not resize: {borders:?} -> {after:?}"
        );
    }
}

#[test]
fn dragging_a_border_to_the_extreme_never_collapses_the_columns() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    let k = 1;
    // Dragged far left the column stops at its least readable width; nothing collapses.
    let before = column_borders(&mut h);
    drag_from_to(
        &mut h,
        egui::pos2(before[k], HEADER_Y),
        egui::pos2((before[k] - 4000.0).max(1.0), HEADER_Y),
    );
    let after = column_borders(&mut h);
    assert_eq!(
        after.len(),
        before.len(),
        "no border may be lost: {before:?} -> {after:?}"
    );
    assert!(
        after.windows(2).all(|w| w[1] - w[0] > 12.0),
        "columns must not collapse: {before:?} -> {after:?}"
    );
    // Dragged far right the columns beyond the border are carried past the card's edge, where the
    // card's horizontal scroll bar takes over.
    let now = column_borders(&mut h);
    drag_from_to(
        &mut h,
        egui::pos2(now[k], HEADER_Y),
        egui::pos2((now[k] + 4000.0).min(1430.0), HEADER_Y),
    );
    let after = column_borders(&mut h);
    assert!(
        after.len() < now.len(),
        "the columns beyond the border were carried past the card's edge: {now:?} -> {after:?}"
    );
    assert!(
        (after[0] - now[0]).abs() <= 2.0,
        "the columns before the border stay put: {now:?} -> {after:?}"
    );
    assert!(
        after.windows(2).all(|w| w[1] - w[0] > 12.0),
        "columns must not collapse: {after:?}"
    );
}

#[test]
fn a_fresh_table_spans_the_card_so_the_actions_stay_on_screen() {
    // The Pods table at this size cannot keep every column at its default width. The defaults
    // give way instead, down to their least readable widths, so the whole table — the actions
    // column past STATUS included — fits the card and nothing needs the scroll bar.
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    let status = h.query_by_label_contains("STATUS").expect("the status header");
    assert!(
        status.rect().right() < 1392.0,
        "the actions column past STATUS is off screen: {:?}",
        status.rect()
    );
    // Drag a column far wider than the card and the table overflows instead: the width the user
    // asked for is kept, and the card's scroll bar takes over.
    let borders = column_borders(&mut h);
    let k = 2; // The border left of the Containers column.
    drag_from_to(
        &mut h,
        egui::pos2(borders[k], HEADER_Y),
        egui::pos2(borders[k] + 400.0, HEADER_Y),
    );
    let status = h.query_by_label_contains("STATUS").expect("the status header");
    assert!(
        status.rect().right() > 1392.0,
        "a table the user widened overflows the card: {:?}",
        status.rect()
    );
}

#[test]
fn a_double_click_on_a_border_restores_the_default_widths() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    let original = column_borders(&mut h);
    drag_from_to(
        &mut h,
        egui::pos2(original[1], HEADER_Y),
        egui::pos2(original[1] - 25.0, HEADER_Y),
    );
    let moved = column_borders(&mut h);
    // The column keeps the width it was dragged to, and Name stretches to keep the table spanning
    // the card, so the border itself lands close to where it began.
    assert!(
        (moved[1] - moved[0]) <= (original[1] - original[0]) - 22.0,
        "the column keeps its dragged width: {original:?} -> {moved:?}"
    );
    assert!(moved[0] >= original[0], "Name gives way: {original:?} -> {moved:?}");
    let at = egui::pos2(moved[1], HEADER_Y);
    h.event(egui::Event::PointerMoved(at));
    h.step();
    // The harness runs one frame per queued event, which would space the clicks too far apart for
    // a double click; handing both to egui in one frame keeps them together.
    for pressed in [true, false, true, false] {
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    }
    h.step();
    h.step();
    let restored = column_borders(&mut h);
    for (r, o) in restored.iter().zip(&original) {
        assert!(
            (r - o).abs() <= 2.0,
            "borders should be back: {original:?} -> {restored:?}"
        );
    }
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
        cni: false,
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
    assert!(h.query_by_label("Istio is not installed").is_some());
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
    let mut h = harness(1280.0, 1000.0);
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

fn demo_view_mut<'a>(h: &'a mut Harness<'_, App>) -> &'a mut kaleido::app::ClusterView {
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
}

fn namespaces_of(h: &Harness<'_, App>) -> Vec<String> {
    h.state().clusters[kaleido::demo::CLUSTER_ID]
        .namespaces
        .iter()
        .cloned()
        .collect()
}

/// Where the open namespace menu is: the smallest area holding its filter field, found by its
/// placeholder, or by `typed` once text is in it (the placeholder is gone then).
fn namespace_menu_rect(h: &Harness<'_, App>, typed: &str) -> egui::Rect {
    let field = h
        .get_by(|node| {
            node.role() == Role::TextInput
                && (node.placeholder() == Some("Filter namespaces…")
                    || (!typed.is_empty() && node.value().as_deref() == Some(typed)))
        })
        .rect();
    h.ctx
        .memory(|m| {
            m.areas()
                .visible_layer_ids()
                .into_iter()
                .filter_map(|layer| m.area_rect(layer.id))
                .filter(|rect| rect.contains_rect(field))
                .min_by(|a, b| a.area().total_cmp(&b.area()))
        })
        .expect("the namespace menu is open")
}

/// A namespace row in the menu, which is a checkbox labelled with the namespace.
fn namespace_row<'a>(h: &'a Harness<'_, App>, name: &str) -> egui_kittest::Node<'a> {
    let name = name.to_string();
    h.get_by(move |node| node.role() == Role::CheckBox && node.label().as_deref() == Some(name.as_str()))
}

#[test]
fn namespace_popup_matches_its_picker_width() {
    use kaleido::ui::width::{NAMESPACE_PICKER, NAMESPACE_PICKER_NARROW};

    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    for (width, expected) in [(1440.0, NAMESPACE_PICKER), (1024.0, NAMESPACE_PICKER_NARROW)] {
        h.set_size(egui::vec2(width, 720.0));
        settle(&mut h);
        let picker = h.get_by_label("All namespaces");
        let picker_width = picker.rect().width();
        assert!(
            (picker_width - expected).abs() <= 0.75,
            "window {width}: {picker_width} vs {expected}"
        );
        picker.click();
        settle(&mut h);
        let width_before = namespace_menu_rect(&h, "").width();
        assert!(
            (width_before - expected).abs() <= 0.75,
            "window {width}: {width_before} vs {expected}"
        );
        h.get_by(|node| node.placeholder() == Some("Filter namespaces…"))
            .type_text("sys");
        settle(&mut h);
        let width_after = namespace_menu_rect(&h, "sys").width();
        assert!(
            (width_after - expected).abs() <= 0.75,
            "window {width}: {width_after} vs {expected}"
        );
        h.key_press(egui::Key::Escape);
        settle(&mut h);
    }
}

#[test]
fn namespace_menu_lists_favorites_first_and_stars_them() {
    let mut h = harness(1280.0, 800.0);
    go(&mut h, Page::Kind("Pod".into()));
    let view = demo_view_mut(&mut h);
    view.favorite_namespaces = ["payments".to_string(), "web".to_string()].into();
    view.namespaces = ["payments".to_string()].into();
    settle(&mut h);
    h.get_by(|node| node.role() == Role::ComboBox && node.label().as_deref() == Some("payments"))
        .click();
    settle(&mut h);
    h.snapshot("namespace_menu");

    // The star moves a namespace into the favorites and back out.
    h.get_by_label("Add to favorites: monitoring").click();
    settle(&mut h);
    h.get_by_label("Remove from favorites: payments").click();
    settle(&mut h);
    let favorites: Vec<String> = h.state().clusters[kaleido::demo::CLUSTER_ID]
        .favorite_namespaces
        .iter()
        .cloned()
        .collect();
    assert_eq!(favorites, ["monitoring", "web"]);
    // Starring doesn't select.
    assert_eq!(namespaces_of(&h), ["payments"]);

    // A row adds or removes its namespace; "All namespaces" clears the choice.
    namespace_row(&h, "web").click();
    settle(&mut h);
    assert_eq!(namespaces_of(&h), ["payments", "web"]);
    namespace_row(&h, "payments").click();
    settle(&mut h);
    assert_eq!(namespaces_of(&h), ["web"]);
    namespace_row(&h, "All namespaces").click();
    settle(&mut h);
    assert!(namespaces_of(&h).is_empty());

    // The filter narrows the rows, and Enter shows just the first match. The menu keeps its size
    // while filtering, so it doesn't jump under the pointer.
    let full = namespace_menu_rect(&h, "");
    let filter = h.get_by(|node| node.placeholder() == Some("Filter namespaces…"));
    filter.focus();
    filter.type_text("sys");
    // Every frame, including the one that first sees the text: a menu that is the right size again
    // a frame later still flickers.
    for _ in 0..4 {
        h.step();
        let now = namespace_menu_rect(&h, "sys");
        assert!(
            (now.width() - full.width()).abs() < 0.5 && (now.height() - full.height()).abs() < 0.5,
            "the menu changed size while filtering: {full:?} -> {now:?}"
        );
    }
    assert!(
        h.query_by(|node| node.role() == Role::CheckBox && node.label().as_deref() == Some("argocd"))
            .is_none()
    );
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(namespaces_of(&h), ["kube-system"]);
    // The menu closed, and opens again with an empty filter.
    assert!(
        h.query_by(|node| node.placeholder() == Some("Filter namespaces…"))
            .is_none()
    );
    assert!(demo_view_mut(&mut h).namespace_filter.is_empty());
}

/// The drawer's shadow falls on the page to its left only: the top bar just above the drawer and
/// the status bar just below it look exactly as they do with no drawer open.
#[test]
fn the_drawer_shadow_stays_off_the_top_and_status_bars() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    let without = h.render().expect("render");
    open_details(&mut h, "Pod", "api-gateway");
    // Let the drawer finish sliding in.
    for _ in 0..40 {
        h.step();
    }
    let with = h.render().expect("render");
    let drawer = h
        .ctx
        .memory(|m| {
            m.areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|layer| layer.order == egui::Order::Middle)
                .filter_map(|layer| m.area_rect(layer.id))
                .max_by(|a, b| a.area().total_cmp(&b.area()))
        })
        .expect("the drawer is open");
    let ppp = h.ctx.pixels_per_point();
    let px = |v: f32| (v * ppp).round() as u32;
    let (left, right) = (px(drawer.left()), px(drawer.right()).min(with.width()) - 1);
    // Rows a little way above the drawer's top edge and below its bottom edge, clear of the
    // hairlines the drawer itself meets.
    let rows = (2..12)
        .map(|d| px(drawer.top()) - d)
        .chain((2..8).map(|d| px(drawer.bottom()) + d))
        .filter(|&y| y < with.height());
    for y in rows {
        for x in (left.saturating_sub(px(32.0))..right).step_by(3) {
            assert_eq!(
                with.get_pixel(x, y),
                without.get_pixel(x, y),
                "pixel ({x}, {y}) changed: drawer {drawer:?} casts a shadow on a bar"
            );
        }
    }
}

// The Create menu and its smart form.

fn smart_form<'a>(h: &'a Harness<'_, App>) -> &'a kaleido::ui::create::SmartForm {
    h.state().clusters[kaleido::demo::CLUSTER_ID]
        .smart_form
        .as_ref()
        .expect("the smart form is open")
}

fn smart_form_mut<'a>(h: &'a mut Harness<'_, App>) -> &'a mut kaleido::ui::create::SmartForm {
    demo_view_mut(h).smart_form.as_mut().expect("the smart form is open")
}

fn open_smart_form(h: &mut Harness<'_, App>) {
    h.get_by_label("Create").click();
    settle(h);
    h.get_by_label("Smart form").click();
    settle(h);
    assert!(smart_form(h).open, "Smart form must open the form");
}

fn field<'a>(h: &'a Harness<'_, App>, placeholder: &'a str) -> egui_kittest::Node<'a> {
    h.get_by(|node| node.placeholder() == Some(placeholder))
}

#[test]
fn create_menu_offers_a_form_or_yaml() {
    let _runtime = runtime().enter();
    let mut h = harness(1440.0, 900.0);
    h.get_by_label("Create").click();
    settle(&mut h);
    assert!(h.query_by_label("Smart form").is_some());
    h.snapshot("create_menu");
    h.get_by_label("YAML editor").click();
    settle(&mut h);
    let view = &h.state().clusters[kaleido::demo::CLUSTER_ID];
    assert!(view.smart_form.is_none());
    assert_eq!(
        view.dock.tabs.last().map(|t| t.title.as_str()),
        Some("Create resource"),
        "YAML editor opens the Create tab in the dock"
    );
}

#[test]
fn smart_form_starts_on_the_kind_of_the_page() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Service".into()));
    open_smart_form(&mut h);
    assert_eq!(smart_form(&h).draft.kind, kaleido::ui::create::FormKind::Service);
}

#[test]
fn smart_form_suggests_images_running_in_the_cluster() {
    let mut h = harness(1440.0, 900.0);
    open_smart_form(&mut h);
    smart_form_mut(&mut h).draft.namespace = "web".into();
    // The name field has the caret when the form opens.
    field(&h, "e.g. web").type_text("shop");
    settle(&mut h);
    field(&h, "e.g. nginx:1.27").click();
    settle(&mut h);
    field(&h, "e.g. nginx:1.27").type_text("acme/st");
    settle(&mut h);
    assert!(
        h.query_by_label("ghcr.io/acme/storefront:5.2.1").is_some(),
        "the image in use should be offered"
    );
    h.snapshot("smart_form_suggestions");
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    let draft = &smart_form(&h).draft;
    assert_eq!(draft.workload.image, "ghcr.io/acme/storefront:5.2.1");
    assert!(draft.manifest().contains("image: ghcr.io/acme/storefront:5.2.1"));
    h.snapshot("smart_form");
}

#[test]
fn smart_form_points_a_service_at_a_workload() {
    let mut h = harness(1024.0, 640.0);
    open_smart_form(&mut h);
    smart_form_mut(&mut h).draft.namespace = "web".into();
    h.get_by_label("Service").click();
    settle(&mut h);
    field(&h, "a workload").click();
    settle(&mut h);
    // A click on the field lists everything; a click on a suggestion takes it.
    h.get_by_label("storefront").click();
    settle(&mut h);
    let draft = &smart_form(&h).draft;
    assert_eq!(draft.service.target, "storefront");
    assert_eq!(draft.name, "storefront", "an empty name takes the workload's");
    let yaml = draft.manifest();
    assert!(yaml.contains("selector:\n    app: storefront\n"), "{yaml}");
    assert!(yaml.contains("port: 3000\n    targetPort: 3000\n"), "{yaml}");
    h.snapshot("smart_form_service");
}

#[test]
fn smart_form_hands_the_manifest_to_the_yaml_editor() {
    let _runtime = runtime().enter();
    let mut h = harness(1440.0, 900.0);
    open_smart_form(&mut h);
    let form = smart_form_mut(&mut h);
    form.draft.name = "shop".into();
    form.draft.workload.image = "nginx:stable".into();
    let manifest = form.draft.manifest();
    settle(&mut h);
    h.get_by_label("Edit as YAML").click();
    settle(&mut h);
    let view = &h.state().clusters[kaleido::demo::CLUSTER_ID];
    assert!(!view.smart_form.as_ref().unwrap().open, "the form steps aside");
    let editor = h
        .get_by(|node| node.role() == Role::MultilineTextInput)
        .value()
        .unwrap_or_default();
    assert_eq!(editor, manifest);
    // Opening the form again brings the draft back. (The Create tab has a Create button of its
    // own now, so the form is opened directly.)
    kaleido::ui::create::open(demo_view_mut(&mut h));
    settle(&mut h);
    assert!(smart_form(&h).open);
    assert_eq!(smart_form(&h).draft.name, "shop");
}

/// Before the agent is installed, the Traffic page is the install card, which leads with the feature.
#[test]
fn traffic_install_card_leads_with_the_feature() {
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
    h.snapshot("traffic_install_card");
}

/// With a newer release found, the top bar offers the update next to Terminal.
#[test]
fn update_button_sits_in_the_top_bar() {
    use kaleido::update::{Asset, Release, State};
    let mut h = harness(1440.0, 900.0);
    h.state_mut().update = State::Available(Release {
        version: semver::Version::new(1, 0, 31),
        page: "https://github.com/pattaradol9/kaleido/releases".into(),
        notes: "Traffic page highlights and breadcrumb sizing.".into(),
        archive: Some(Asset {
            name: "kaleido-1.0.31-x86_64-unknown-linux-gnu.tar.gz".into(),
            url: "https://example.invalid/kaleido.tar.gz".into(),
            digest: Some("sha256:0".into()),
        }),
    });
    go(&mut h, Page::Traffic);
    h.snapshot("update_button");
}

#[test]
fn the_wizard_shows_which_installer_is_chosen() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 1000.0);
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.istio = IstioState::pinned(istio_mesh());
    view.istio.open_wizard();
    go(&mut h, Page::IstioUpgrade);
    settle(&mut h);
    use egui_kittest::kittest::NodeT as _;
    let chosen = |h: &Harness<'_, App>, label: &str| {
        h.get_by_role_and_label(Role::RadioButton, label)
            .accesskit_node()
            .toggled()
            == Some(egui::accesskit::Toggled::True)
    };
    // The mesh of these tests was installed with istioctl; it starts out chosen.
    assert!(chosen(&h, "istioctl"));
    assert!(!chosen(&h, "Helm"));
    h.get_by_role_and_label(Role::RadioButton, "Helm").click();
    settle(&mut h);
    assert!(chosen(&h, "Helm"));
    assert!(!chosen(&h, "istioctl"));
}

#[test]
fn preferences_can_install_istioctl() {
    let mut h = harness(1440.0, 900.0);
    open_prefs_section(&mut h, "Istio");
    for label in [
        "Istioctl binary",
        "ISTIOCTL ON THIS COMPUTER",
        "Install istioctl",
        "Install",
    ] {
        assert!(h.query_by_label(label).is_some(), "the Istio page has no {label:?}");
    }
    // With no path set, Kaleido finds istioctl by itself: the field says so rather than "from PATH".
    assert!(h.state().settings.istioctl_path.is_empty());
}

/// The query bar: found by its hint while it is empty, and by its text once something is typed
/// (the hint is gone then).
fn query_bar_node<'a>(h: &'a Harness<'_, App>) -> egui_kittest::Node<'a> {
    let typed = demo_view_mut_ref(h).network.query_text().to_string();
    h.get_by(move |node| {
        node.role() == Role::TextInput
            && if typed.is_empty() {
                node.placeholder().is_some_and(|p| p.starts_with("Query the traffic"))
            } else {
                node.value().as_deref() == Some(typed.as_str())
            }
    })
}

fn demo_view_mut_ref<'a>(h: &'a Harness<'_, App>) -> &'a kaleido::app::ClusterView {
    &h.state().clusters[kaleido::demo::CLUSTER_ID]
}

#[test]
fn the_query_bar_suggests_fields_and_values_as_you_type() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    let bar = query_bar_node;
    bar(&h).click();
    settle(&mut h);
    bar(&h).type_text("sta");
    settle(&mut h);
    assert!(
        h.query_by_label("Suggestion status:").is_some(),
        "typing `sta` suggests status:"
    );
    assert!(h.query_by_label("Suggestion method:").is_none());

    // Tab takes the first suggestion, and the caret goes after it.
    h.key_press(egui::Key::Tab);
    settle(&mut h);
    assert_eq!(demo_view_mut(&mut h).network.query_text(), "status:");
    // Values follow the field, and a click takes one.
    bar(&h).type_text("4");
    settle(&mut h);
    assert!(h.query_by_label("Suggestion status:4xx").is_some());
    h.get_by_label("Suggestion status:4xx").click();
    settle(&mut h);
    assert_eq!(demo_view_mut(&mut h).network.query_text(), "status:4xx ");
    assert!(traffic_rows(&h) > 0 && demo_view_mut(&mut h).network.query_problem().is_none());

    // Names in the capture are offered too.
    bar(&h).type_text("dst:chec");
    settle(&mut h);
    assert!(
        h.query_all_by_label_contains("Suggestion dst:checkout")
            .next()
            .is_some(),
        "the capture's own names are suggested"
    );
}

#[test]
fn traffic_filter_columns_align_and_leave_room_for_the_table() {
    for width in [1024.0, 1440.0, 1920.0] {
        let mut h = harness(width, 800.0);
        go(&mut h, Page::Traffic);
        let action = h.get_by_label("Agents").rect();
        let label = h.get_by_label("Capture session").rect();
        for (name, button) in [
            ("Filter traffic", "Syntax"),
            ("Quick filters", "Build filter"),
            ("Ask AI", "Suggest query"),
        ] {
            let left = h.get_by_label(name).rect();
            let right = h.get_by_label(button).rect();
            assert!(
                (left.left() - label.left()).abs() < 1.0,
                "{name} at {width}: {left:?} {label:?}"
            );
            assert!(
                (right.left() - action.left()).abs() < 1.0 && (right.right() - action.right()).abs() < 1.0,
                "{button} at {width}: {right:?} {action:?}"
            );
            assert!(right.right() <= width);
        }
        let query = query_bar_node(&h).rect();
        let ask = h
            .get_by(|n| n.placeholder().is_some_and(|v| v.starts_with("Ask in plain language")))
            .rect();
        assert!(
            (query.left() - ask.left()).abs() < 1.0 && (query.right() - ask.right()).abs() < 1.0,
            "{width}: {query:?} {ask:?}"
        );
        let details = h.get_by_label("Agent details").rect();
        let inbound = h.get_by_label("Inbound only").rect();
        assert!(inbound.right() < details.left() || inbound.bottom() <= details.top());
        assert!(h.get_by_label("METHOD").rect().top() > details.bottom());
        h.get_by_label("Build filter").click();
        settle(&mut h);
        assert!(h.get_by_role_and_label(Role::Button, "Add condition").rect().right() <= width);
    }
}

#[test]
fn traffic_header_actions_align_at_every_window_size() {
    for width in [1024.0, 1440.0, 1920.0] {
        let mut h = harness(width, 900.0);
        go(&mut h, Page::Traffic);
        let syntax = h.get_by_label("Syntax").rect();
        let agents = h.get_by_label("Agents").rect();
        assert!(
            (syntax.width() - agents.width()).abs() < 0.1,
            "unequal actions at {width}"
        );
        assert!(
            (syntax.right() - agents.right()).abs() < 0.1,
            "unaligned actions at {width}"
        );
        assert!(syntax.right() <= width && agents.right() <= width);
        assert!(h.get_by_label("Pause capture").rect().left() > h.get_by_label("Capture session").rect().right());
        assert!(h.query_by_label("Filter traffic").is_some());
        h.get_by_label("Agents").click();
        settle(&mut h);
        assert!(h.query_by_label("Agents by node").is_some());
        assert!(h.get_by_label("Upgrade").rect().right() <= width);
        assert!(h.query_by_label("3 of 3 nodes ready").is_some());
        for node in ["node-a", "node-b", "node-c"] {
            assert!(h.get_by_label(node).rect().right() <= width);
        }
        if width == 1440.0 {
            h.snapshot("traffic_agents");
        }
        h.get_by_label("Uninstall").click();
        settle(&mut h);
        assert!(h.get_by_label("Remove agent").rect().right() <= width);
        h.get_by_label("Cancel").click();
        settle(&mut h);
        assert!(h.query_by_label("Remove agent").is_none());
        h.get_by_label("Back to traffic").click();
        settle(&mut h);
        assert!(h.query_by_label("Pause capture").is_some());
    }
}

#[test]
fn traffic_header_query_completion_opens_on_focus_and_accepts_enter() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Traffic);
    query_bar_node(&h).click();
    settle(&mut h);
    assert!(h.query_by_label("Suggestion status:").is_some());
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(demo_view_mut_ref(&h).network.query_text(), "status:");
    query_bar_node(&h).type_text("4");
    settle(&mut h);
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(demo_view_mut_ref(&h).network.query_text(), "status:4xx ");
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    assert!(h.query_by_label("Suggestion method:").is_none());
    h.key_press_modifiers(egui::Modifiers::CTRL, egui::Key::Space);
    settle(&mut h);
    assert!(h.query_by_label("Suggestion method:").is_some());
    h.key_press(egui::Key::ArrowDown);
    h.key_press(egui::Key::Tab);
    settle(&mut h);
    assert_eq!(demo_view_mut_ref(&h).network.query_text(), "status:4xx method:");
    h.snapshot("traffic_header_autocomplete");
}

#[test]
fn istio_steps_survive_navigation_and_resume_keeps_prerequisites_blocked() {
    use egui_kittest::kittest::NodeT as _;
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1440.0, 1800.0);
    let view = h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap();
    view.istio = IstioState::pinned(istio_mesh());
    view.istio.open_wizard_at_steps("1.31.4", "spec: {}");
    go(&mut h, Page::IstioUpgrade);
    let assert_steps = |h: &Harness<'_, App>| {
        assert!(h.query_by_label("istioctl x precheck").is_some());
        assert!(h.query_by_label("Skip").is_none(), "prerequisites cannot be skipped");
        assert_eq!(
            h.query_all_by_label("Run")
                .filter(|n| !n.accesskit_node().is_disabled())
                .count(),
            1,
            "only the first step may run"
        );
    };
    assert_steps(&h);
    // Only the step in progress is open; opening a later one shows it cannot run yet.
    h.query_by(|n| n.label().is_some_and(|l| l.starts_with("Step 2:")))
        .expect("the second step is listed")
        .click();
    settle(&mut h);
    assert!(h.query_all_by_label("Run").any(|n| n.accesskit_node().is_disabled()));
    go(&mut h, Page::ClusterOverview);
    go(&mut h, Page::IstioUpgrade);
    assert_steps(&h);
    h.get_by_role_and_label(Role::Button, "Close").click();
    settle(&mut h);
    assert!(h.query_by_label("Resume upgrade").is_some());
    go(&mut h, Page::Kind("Pod".into()));
    go(&mut h, Page::IstioUpgrade);
    h.get_by_label("Resume upgrade").click();
    settle(&mut h);
    assert_steps(&h);
}

#[test]
fn istio_configuration_is_reviewed_before_run_and_shows_seven_substeps() {
    use kaleido::k8s::istio::{Binding, NamespaceInfo};
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 1000.0);
    let mut mesh = istio_mesh();
    mesh.planes.retain(|plane| plane.revision != "default");
    mesh.namespaces.push(NamespaceInfo {
        name: "direct".into(),
        binding: Binding::Revision("1-30-1".into()),
        revision: Some("1-30-1".into()),
    });
    let view = h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap();
    view.istio = IstioState::pinned(mesh);
    view.istio.open_wizard_at_review(
        "1.31.4",
        "spec:\n  meshConfig:\n    holdApplicationUntilProxyStarts: true\n",
    );
    go(&mut h, Page::IstioUpgrade);
    assert!(h.query_by_label("Step 3: Review · Current").is_some());
    assert!(h.query_by_label("Step 4: Run · Waiting").is_some());
    assert!(h.query_by_label("Review Istio configuration").is_some());
    assert!(h.query_by_label("Configuration to apply").is_some());
    assert!(
        h.get_by_role(Role::MultilineTextInput).rect().height() >= 280.0,
        "the YAML editor must reserve enough height to read a configuration"
    );
    save_istio_preview(&mut h, "review");
    assert!(
        h.query_by(|node| node.role() == Role::MultilineTextInput
            && node
                .value()
                .is_some_and(|text| text.contains("holdApplicationUntilProxyStarts: true")))
            .is_some()
    );
    assert!(
        h.query_by_role_and_label(Role::Button, "Run").is_none(),
        "review must not execute steps"
    );
    // Closing and navigating during review keeps the draft and its configuration.
    h.get_by_role_and_label(Role::Button, "Close").click();
    settle(&mut h);
    go(&mut h, Page::ClusterOverview);
    go(&mut h, Page::IstioUpgrade);
    h.get_by_label("Resume upgrade").click();
    settle(&mut h);
    assert!(h.query_by_label("Review Istio configuration").is_some());
    h.get_by_label("Continue to run").click();
    settle(&mut h);
    assert!(
        h.query_by(|n| n
            .label()
            .is_some_and(|l| l.starts_with("Step 1:") && l.ends_with("· Ready")))
            .is_some()
    );
    assert!(h.query_by_label("0 of 7 done").is_some());
    let is_run_step = |label: &str| {
        label.starts_with("Step ")
            && !["Method", "Settings", "Review", "Run"]
                .iter()
                .any(|name| label[7..].starts_with(name))
    };
    assert_eq!(
        h.query_all_by(|n| n.label().is_some_and(|l| is_run_step(&l))).count(),
        7,
        "every step is listed, one line each"
    );
    save_istio_preview(&mut h, "run");
    // Before starting a command, Back returns to the same review.
    h.get_by_label("Back").click();
    settle(&mut h);
    assert!(h.query_by_label("Review Istio configuration").is_some());
    assert!(
        h.query_by(|node| node.role() == Role::MultilineTextInput
            && node
                .value()
                .is_some_and(|text| text.contains("holdApplicationUntilProxyStarts: true")))
            .is_some()
    );
}

/// Optional visual artifacts for inspecting the wizard at the same drawer width as the app.
fn save_istio_preview(h: &mut Harness<'_, App>, name: &str) {
    if let Ok(directory) = std::env::var("KALEIDO_UI_PREVIEW_DIR") {
        std::fs::create_dir_all(&directory).unwrap();
        h.render()
            .unwrap()
            .save(std::path::Path::new(&directory).join(format!("istio-{name}.png")))
            .unwrap();
    }
}

#[test]
fn istio_history_is_accessible_and_cancelling_before_changes_keeps_a_record() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 1000.0);
    let view = h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap();
    view.istio = IstioState::pinned(istio_mesh());
    view.istio.open_wizard_at_steps("1.31.4", "spec: {}");
    go(&mut h, Page::IstioUpgrade);
    h.get_by_label("History").click();
    settle(&mut h);
    assert!(
        h.query_by_label("Resume").is_some(),
        "the active run is listed without scrolling past namespaces"
    );
    h.get_by_label("Resume").click();
    settle(&mut h);
    h.get_by_label("Cancel upgrade").click();
    settle(&mut h);
    assert!(
        h.query_by_label("Confirm cancellation").is_none(),
        "no cluster change needs confirmation yet"
    );
    assert!(h.query_by_label("Cancelled").is_some());
    assert!(
        h.query_by_label("Resume upgrade").is_none(),
        "a cancelled run must not be offered for resume"
    );
    h.get_by_label("Open").click();
    settle(&mut h);
    assert!(h.query_by_label("Upgrade cancelled").is_some());
    assert!(h.query_all_by_role_and_label(Role::Button, "Run").count() == 0);
    save_istio_preview(&mut h, "cancelled");
}

#[test]
fn istio_dashboard_without_a_control_plane_shows_the_setup_instead() {
    let mut h = harness(1280.0, 800.0);
    go(&mut h, Page::IstioDashboard);
    assert_eq!(page(&h), Page::IstioDashboard);
    assert!(h.query_by_label("Istio is not installed").is_some());
    assert!(h.query_by_label("Setup").is_some());
    assert!(
        h.query_all_by_role_and_label(Role::Button, "Dashboard").count() == 0,
        "the sidebar offers a dashboard for a mesh that is not installed"
    );
}

#[test]
fn istio_without_a_control_plane_offers_only_the_first_install() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 800.0);
    h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap().istio = IstioState::pinned(Default::default());
    go(&mut h, Page::IstioUpgrade);
    assert!(h.query_by_label("Istio is not installed").is_some());
    for label in ["Upgrade", "Resume upgrade", "Upgrade history"] {
        assert!(
            h.query_all_by_role_and_label(Role::Button, label).count() == 0,
            "an uninstalled mesh offers {label:?}"
        );
    }
}

#[test]
fn bulk_scale_dialog_is_readable_and_a_finished_bulk_action_unchecks_its_rows() {
    let mut h = harness(1280.0, 800.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    let view = h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap();
    let list = view.lists.entry("Deployment.apps".into()).or_default();
    list.checked.insert(("web".into(), "api-gateway".into()));
    list.checked.insert(("web".into(), "storefront".into()));
    settle(&mut h);
    h.get_by_label("Scale").click();
    settle(&mut h);
    assert!(h.query_by_label("Scale 2 Deployments").is_some());
    save_istio_preview(&mut h, "scale-many");
    h.get_by_role_and_label(Role::Button, "Cancel").click();
    settle(&mut h);

    // A bulk restart is confirmed, run side by side, and once it has ended the rows are unchecked.
    h.get_by_label("Rollout restart").click();
    settle(&mut h);
    // A row checked after the action took its objects is not one of its rows.
    let view = h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap();
    let list = view.lists.get_mut("Deployment.apps").unwrap();
    list.checked.insert(("argocd".into(), "argocd-server".into()));
    let _runtime = runtime().enter();
    h.get_by_label("Restart").hover();
    settle(&mut h);
    h.get_by_label("Restart").click();
    settle(&mut h);
    // The demo cluster can't take writes, so both restarts come back as failed.
    for _ in 0..200 {
        h.step();
        if !h.state().toasts.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let toast = h.state().toasts.first().expect("the bulk restart must finish");
    assert!(toast.text.contains("Restart 2 workloads failed"), "{}", toast.text);
    assert!(
        toast.text.contains("web/api-gateway") && toast.text.contains("web/storefront"),
        "{}",
        toast.text
    );
    let checked = &h.state().clusters[kaleido::demo::CLUSTER_ID].lists["Deployment.apps"].checked;
    assert_eq!(
        checked.iter().collect::<Vec<_>>(),
        [&("argocd".to_string(), "argocd-server".to_string())],
        "the action unchecks the rows it worked on, and only those"
    );
}

#[test]
fn one_checked_workload_is_restarted_as_a_single_workload() {
    let mut h = harness(1280.0, 800.0);
    go(&mut h, Page::Kind("Deployment.apps".into()));
    let view = h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap();
    let list = view.lists.entry("Deployment.apps".into()).or_default();
    list.checked.insert(("web".into(), "api-gateway".into()));
    settle(&mut h);
    h.get_by_label("Rollout restart").click();
    settle(&mut h);
    assert!(h.query_by_label("Restart workload?").is_some());
    assert!(
        matches!(
            &h.state().dialog,
            Some(kaleido::app::Dialog::Confirm {
                op: kaleido::app::Op::Restart(obj),
                ..
            }) if obj.name == "api-gateway"
        ),
        "one row is not asked about as \"1 Deployments\""
    );
}

#[test]
fn mcp_preferences_tabs_are_accessible_at_small_window_sizes() {
    let mut h = harness(1024.0, 640.0);
    open_prefs_section(&mut h, "MCP");
    assert!(h.query_by_label("Copy Claude Code configuration").is_some());
    for (tab, content) in [
        ("Access methods", "Version"),
        ("Permissions", "Allowed actions"),
        ("Capabilities", "List clusters"),
        ("Activity", "RECENT CALLS"),
    ] {
        h.get_by_label(tab).click();
        settle(&mut h);
        assert!(h.query_all_by_label(content).count() > 0, "{tab} should show {content}");
    }
}

#[test]
fn mcp_client_search_filters_installable_and_manual_clients() {
    let mut h = harness(1024.0, 640.0);
    open_prefs_section(&mut h, "MCP");
    let input = field(&h, "Search clients");
    input.click();
    input.type_text("Antigravity");
    settle(&mut h);
    assert!(h.query_by_label("Copy Google Antigravity configuration").is_some());
    assert!(h.query_by_label("Install Google Antigravity").is_some());
    assert!(h.query_by_label("Copy Claude Code configuration").is_none());
}

#[test]
fn mcp_permissions_keep_long_cluster_names_inside_the_window() {
    let mut h = harness(1024.0, 640.0);
    let name = "gke_example-development_asia-southeast1_example-development-standard-istio-cluster";
    h.state_mut().catalog.clusters[0].context = name.into();
    open_prefs_section(&mut h, "MCP");
    h.get_by_label("Permissions").click();
    settle(&mut h);
    let rectangles: Vec<_> = h.get_all_by_label(name).map(|node| node.rect()).collect();
    assert!(!rectangles.is_empty());
    assert!(rectangles.iter().all(|rect| rect.right() <= 1024.0));
}

#[cfg(target_os = "linux")]
#[test]
fn mcp_permissions_save_cluster_and_access_mode() {
    if std::env::var_os("KALEIDO_MCP_UI_TEST_CHILD").is_none() {
        let directory = std::env::temp_dir().join(format!(
            "kaleido-mcp-ui-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mcp_permissions_save_cluster_and_access_mode", "--nocapture"])
            .env("KALEIDO_MCP_UI_TEST_CHILD", "1")
            .env("XDG_CONFIG_HOME", &directory)
            .output()
            .unwrap();
        std::fs::remove_dir_all(directory).unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let config_dir = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("isolated config directory"));
    assert!(config_dir.starts_with(std::env::temp_dir()));
    assert!(
        config_dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("kaleido-mcp-ui-")
    );
    let mut h = harness(1024.0, 640.0);
    h.state_mut().settings.read_only = false;
    open_prefs_section(&mut h, "MCP");
    h.get_by_label("Permissions").click();
    settle(&mut h);
    h.get_by_label("Allow demo-cluster").click();
    settle(&mut h);
    let policy = kaleido::mcp::policy::Policy::load().unwrap();
    assert!(policy.allowed_clusters.contains(kaleido::demo::CLUSTER_ID));
    h.get_by_label("Read only").click();
    settle(&mut h);
    h.get_by_label("Read and change").click();
    settle(&mut h);
    assert_eq!(
        kaleido::mcp::policy::Policy::load().unwrap().mode,
        kaleido::mcp::policy::Mode::ReadWrite
    );
    h.get_by_label("Restrict demo-cluster to selected namespaces").click();
    settle(&mut h);
    h.get_by_label("Add namespace").click();
    settle(&mut h);
    for name in ["web", "payments"] {
        h.get_by_label(name).click();
        settle(&mut h);
    }
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    let policy = kaleido::mcp::policy::Policy::load().unwrap();
    let namespaces = &policy.namespaces[kaleido::demo::CLUSTER_ID];
    assert!(namespaces.contains("web") && namespaces.contains("payments"));
    h.get_by_label("Capabilities").click();
    settle(&mut h);
    h.get_by_label("Enable Read pod logs").click();
    settle(&mut h);
    assert!(
        kaleido::mcp::policy::Policy::load()
            .unwrap()
            .disabled_tools
            .contains("kaleido_get_logs")
    );
}

/// Marks the demo cluster's connection as lost, as the background check does once every retry
/// has failed.
fn lose_connection(h: &mut Harness<'_, App>) {
    let view = &h.state().clusters[kaleido::demo::CLUSTER_ID];
    let conn = view.conn().expect("demo connection").clone();
    *conn.link.write().unwrap() =
        kaleido::k8s::conn::Link::Lost("reaching the API server: tcp connect error: Connection refused".into());
    settle(h);
}

#[test]
fn a_lost_connection_covers_the_cluster_until_disconnected() {
    let mut h = harness(1440.0, 900.0);
    lose_connection(&mut h);
    h.get_by_label("CONNECTION LOST");
    h.get_by_label("The cluster isn't running");
    // The page under the overlay takes no clicks.
    let before = page(&h);
    for node in h.get_all_by_label("Nodes") {
        node.click();
    }
    settle(&mut h);
    assert_eq!(page(&h), before, "the page under the overlay must take no clicks");
    h.get_by_label("Disconnect").click();
    settle(&mut h);
    assert!(!screen_is_cluster(&h), "Disconnect must leave the cluster");
    assert!(h.state().clusters.is_empty());
}

/// "Ask AI" in the drawer opens the assistant on the object: its snapshot is in the prompt, the
/// question is drafted in the composer, and the drawer steps aside for the conversation.
#[test]
fn ask_ai_opens_the_assistant_on_the_object_in_the_drawer() {
    let mut h = harness(1440.0, 900.0);
    let mut connection = kaleido::ai::Connection::new(kaleido::ai::Provider::OpenAi);
    connection.has_key = true;
    h.state_mut().settings.ai_connections = Some(vec![connection]);
    // An earlier exchange, so the click's own session is told apart from what was on screen.
    let before = {
        let view = h
            .state_mut()
            .clusters
            .get_mut(kaleido::demo::CLUSTER_ID)
            .expect("demo view");
        view.chat.messages.push(kaleido::ui::chat::ChatMessage {
            role: kaleido::ui::chat::Role::User,
            text: "earlier question".into(),
            summary: String::new(),
            call: None,
            ok: None,
            pending: false,
            denied: false,
            images: Vec::new(),
            reasoning: None,
            usage: None,
        });
        view.chat.session.clone()
    };
    go(&mut h, Page::Kind("Deployment.apps".into()));
    open_details(&mut h, "Deployment.apps", "payment-worker");

    let ask_ai = h.get_by_label("Ask AI");
    let ask_rect = ask_ai.rect();
    let close_rect = h.get_by_label("Close (Esc)").rect();
    assert!(ask_rect.right() <= close_rect.left());
    assert!((ask_rect.center().y - close_rect.center().y).abs() <= 0.75);
    assert!((ask_rect.width() - ask_rect.height()).abs() <= 0.75);
    ask_ai.click();
    settle(&mut h);

    let view = &h.state().clusters[kaleido::demo::CLUSTER_ID];
    assert_eq!(page(&h), Page::Chat, "Ask AI opens the assistant");
    assert!(view.details.is_none(), "the drawer gives way to the conversation");
    // Every click opens a new chat: the earlier exchange is archived, not carried along.
    assert_ne!(view.chat.session, before, "Ask AI starts a new session");
    assert!(view.chat.messages.is_empty(), "the new session starts empty");
    let focus = view
        .chat
        .focus
        .as_ref()
        .expect("the conversation is focused on the object");
    assert_eq!(focus.label, "Deployment payments/payment-worker");
    assert!(focus.unhealthy, "the demo's payment-worker is crash-looping");
    assert!(
        view.chat.input.as_str().contains("payment-worker"),
        "the composer holds a drafted question about the object"
    );

    // The chip names the object and can be dropped, so a follow-up can be about the cluster again.
    assert!(h.query_by_label("Deployment payments/payment-worker").is_some());
}

/// A fenced block indented under a list item, the shape of an answer that pastes a patch after a
/// numbered finding. It must draw as a card at the transcript's width, below the item's text —
/// the markdown viewer would lay it out inside the list item's row instead.
const NESTED_FENCE_MARKDOWN: &str = r#"1. No requests on any container. A reasonable patch would be:

   ```json
   { "requests": { "cpu": "50m" } }
   ```

   (apply per container).

2. One replica and no PodDisruptionBudget, so any drain is an outage for this service.
"#;

#[test]
fn a_code_block_under_a_list_item_draws_as_a_card_below_the_text() {
    let mut h = harness(1280.0, 900.0);
    go(&mut h, Page::Chat);
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .chat
        .messages
        .push(kaleido::ui::chat::ChatMessage {
            role: kaleido::ui::chat::Role::Assistant,
            text: NESTED_FENCE_MARKDOWN.into(),
            summary: String::new(),
            call: None,
            ok: None,
            pending: false,
            denied: false,
            images: Vec::new(),
            reasoning: None,
            usage: None,
        });
    settle(&mut h);

    // The card's own chrome: the fence's language where a tool result shows RESULT, and its copy
    // button — the same card code and results use.
    let label = h.get_by_label("JSON").rect();
    let copy = h.get_by_label("Copy code").rect();
    let code = h.get_by_label_contains("\"cpu\"").rect();
    // The card spans the transcript; the code sits inside its padding, not squeezed into the list
    // item's row (which used to put it on top of the item's own text).
    assert!(
        copy.left() - label.left() > 400.0,
        "the card spans the transcript: label {label:?}, copy {copy:?}"
    );
    // The code starts at the card's own left padding, on the card's line grid — not off to the
    // right of the transcript in the list item's row, where it used to land on the item's text.
    assert!(
        (code.left() - label.left()).abs() < 2.0,
        "the code starts at the card's left edge: code {code:?}, label {label:?}"
    );
    assert!(
        code.top() > label.bottom(),
        "the code sits below the card's header: code {code:?}, label {label:?}"
    );
}

/// A tool result long enough to scroll: its scroll bar must sit at the card's right edge, not in
/// the middle of the card (a horizontally shrunk scroll area hugs its widest line).
#[test]
fn a_scrolling_tool_result_puts_its_bar_at_the_card_edge() {
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Chat);
    let call = kaleido::ai::ToolCall {
        id: "t-big".into(),
        name: "get_resource".into(),
        arguments: serde_json::json!({"kind": "Pod", "namespace": "shop", "name": "api"}),
    };
    // Lines far wider than the card: a shrunk scroll area would let the label run past the card
    // instead of wrapping inside it, which is the same defect seen from the text's side.
    let long = "value ".repeat(60);
    let body: String = (0..40).map(|n| format!("  \"line-{n}\": \"{long}\",\n")).collect();
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.chat.messages.push(kaleido::ui::chat::ChatMessage {
        role: kaleido::ui::chat::Role::Tool,
        text: format!("{{\n{body}}}\n"),
        summary: "Read Pod shop/api".into(),
        call: Some(call.clone()),
        ok: Some(true),
        pending: false,
        denied: false,
        images: Vec::new(),
        reasoning: None,
        usage: None,
    });
    view.chat.expanded.insert(call.id, true);
    settle(&mut h);

    // The card's body must span its frame. A horizontally shrunk scroll area hugs its widest line,
    // which puts the bar — shown on hover — in the middle of the card instead of at its edge.
    let body = h.get_by_label_contains("\"line-0\"").rect();
    let label = h.get_by_label("RESULT").rect();
    let copy = h.get_by_label("Copy result").rect();
    // The body spans from the card's padded left edge to its padded right edge: no shrink, and no
    // run past the card. Before the fix a shrunk area followed its widest line, so a bar shown on
    // hover sat in the middle of the card and long lines ran out of it.
    assert!(
        body.left() >= label.left() - 1.0 && body.right() <= copy.right() + 1.0,
        "the body spans the card: body {body:?}, label {label:?}, copy {copy:?}"
    );
    assert!(
        body.width() > 600.0,
        "the body fills the card's width, got {}",
        body.width()
    );
}

/// The expanded tool result card, for checking its own width against the transcript's.
#[test]
fn tool_result_card_fills_its_container() {
    let mut h = harness(1920.0, 1000.0);
    go(&mut h, Page::Chat);
    let call = kaleido::ai::ToolCall {
        id: "t-endpoints".into(),
        name: "get_resource".into(),
        arguments: serde_json::json!({"kind": "Endpoints", "namespace": "shop", "name": "api"}),
    };
    let view = h
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.chat.messages.push(kaleido::ui::chat::ChatMessage {
        role: kaleido::ui::chat::Role::Tool,
        text: "{\n  \"metadata\": {\n    \"annotations\": {\n      \"endpoints.kubernetes.io/last-change-trigger-time\": \"2026-11-24T01:53:38Z\"\n    }\n  }\n}".into(),
        summary: "Read Endpoints shop/api".into(),
        call: Some(call.clone()),
        ok: Some(true),
        pending: false,
        denied: false,
        images: Vec::new(),
        reasoning: None,
        usage: None,
    });
    view.chat.expanded.insert(call.id, true);
    settle(&mut h);
}

#[test]
fn shared_controls_align_with_their_row_labels() {
    use kaleido::ui::size;
    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Kind("Pod".into()));
    let picker = h.get_by_label("All namespaces").rect();
    for label in ["Terminal", "Port Forwarding", "Create"] {
        let button = h.get_by_label(label).rect();
        assert!((button.height() - size::CONTROL).abs() < 0.1);
        assert!((button.center().y - picker.center().y).abs() < 0.75);
    }
    let search = h.get_by(|n| n.placeholder() == Some("Filter by name or label")).rect();
    assert!((search.center().y - picker.center().y).abs() < 0.75);
    go(&mut h, Page::Traffic);
    for (label, control) in [
        ("Capture session", "Pause capture"),
        ("Quick filters", "Errors"),
        ("Ask AI", "Suggest query"),
    ] {
        let a = h.get_by_label(label).rect();
        let b = h.get_by_label(control).rect();
        assert!(
            (a.center().y - b.center().y).abs() < 0.75,
            "{label}: {a:?}, {control}: {b:?}"
        );
    }
}

#[test]
fn istio_profile_and_service_survive_back_navigation() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 1000.0);
    let view = demo_view_mut(&mut h);
    view.istio = IstioState::pinned(istio_mesh());
    view.istio.open_wizard();
    go(&mut h, Page::IstioUpgrade);
    h.get_by_label("Continue").click();
    settle(&mut h);
    for (initial, choice) in [("minimal", "demo"), ("No service override", "ClusterIP")] {
        h.get_by_role_and_label(Role::ComboBox, initial).click();
        settle(&mut h);
        h.get_by_role_and_label(Role::Button, choice).click();
        settle(&mut h);
    }
    h.get_by_label("Back").click();
    settle(&mut h);
    h.get_by_label("Continue").click();
    settle(&mut h);
    for choice in ["demo", "ClusterIP"] {
        assert!(h.query_by_role_and_label(Role::ComboBox, choice).is_some());
    }
    save_istio_preview(&mut h, "profile-upgrade");
}

#[test]
fn istio_upgrade_auto_selects_the_detected_profile() {
    use kaleido::k8s::istio::Components;
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 1000.0);
    let mut mesh = istio_mesh();
    mesh.components = Components {
        ingress: true,
        egress: true,
        ..Default::default()
    };
    let view = h.state_mut().clusters.get_mut(kaleido::demo::CLUSTER_ID).unwrap();
    view.istio = IstioState::pinned(mesh);
    view.istio.open_wizard();
    go(&mut h, Page::IstioUpgrade);
    h.get_by_label("Continue").click();
    settle(&mut h);
    assert!(h.query_by_role_and_label(Role::ComboBox, "demo").is_some());
    assert!(
        h.query_by_label("Detected from the cluster (istio-ingressgateway, istio-egressgateway): the demo profile.")
            .is_some()
    );
}

#[test]
fn istio_install_can_choose_the_ingress_service() {
    use kaleido::ui::istio::IstioState;
    let mut h = harness(1280.0, 900.0);
    demo_view_mut(&mut h).istio = IstioState::pinned(Default::default());
    go(&mut h, Page::IstioUpgrade);
    h.get_by_role_and_label(Role::Button, "Install").click();
    settle(&mut h);
    h.get_by_role_and_label(Role::ComboBox, "Profile / YAML default")
        .click();
    settle(&mut h);
    h.get_by_role_and_label(Role::Button, "NodePort").click();
    settle(&mut h);
    assert!(h.query_by_role_and_label(Role::ComboBox, "NodePort").is_some());
    save_istio_preview(&mut h, "profile-install");
}

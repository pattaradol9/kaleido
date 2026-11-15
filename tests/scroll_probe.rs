//! Diagnostic drive of the real demo app's chat page with a REAL saved session: wheel up, wheel
//! back down to the bottom with idle repaint frames interleaved between wheel ticks (like the
//! live app's 60 ms background repaints), then park and read
//! [`kaleido::ui::chat::SCROLL_PROBE`] frame by frame. A transcript that rests put has one
//! viewport top for the whole parked phase.

use eframe::egui::{self, Pos2, Vec2};
use egui_kittest::Harness;
use kaleido::app::App;
use kaleido::k8s::kinds::Page;

/// The session recorded during the bouncing videos, loaded verbatim.
const SESSION: &str = "/home/ixdev/.config/kaleido/chats/_home_ixdev__kube_config_gke_tagthai_uat_asia_so-7a2668b83afa5b62/1794631832214.json";

/// kube's client needs a Tokio runtime even though the demo connection never sends a request.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("tokio runtime"))
}

fn harness(width: f32, height: f32) -> Harness<'static, App> {
    let _runtime = runtime().enter();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(width, height))
        .with_pixels_per_point(1.0)
        .wgpu()
        .build_eframe(|cc| App::demo(&cc.egui_ctx).expect("demo cluster"));
    for _ in 0..4 {
        harness.step();
    }
    harness
}

fn go(harness: &mut Harness<'_, App>, page: Page) {
    let view = harness
        .state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view");
    view.set_page(page);
    for _ in 0..4 {
        harness.step();
    }
}

#[derive(serde::Deserialize)]
struct ProbeSession {
    messages: Vec<kaleido::ui::chat::ChatMessage>,
}

fn wheel(harness: &mut Harness<'_, App>, delta: f32, idle_frames: usize) {
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, delta),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();
    for _ in 0..idle_frames {
        harness.step();
    }
}

#[test]
fn the_real_session_rests_at_the_bottom_after_wheeling_down() {
    let _runtime = runtime().enter();
    let raw = std::fs::read_to_string(SESSION).expect("session file");
    let session: ProbeSession = serde_json::from_str(&raw).expect("session json");
    let count = session.messages.len();

    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Chat);
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .chat
        .messages
        .extend(session.messages);
    for _ in 0..4 {
        h.step();
    }
    eprintln!("loaded {count} messages");

    // The user's flow: up away from the bottom, then down to it — idle frames interleaved
    // between ticks like the live app's background repaints — then park.
    kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clear();
    h.hover_at(Pos2::new(720.0, 400.0));
    h.step();
    for _ in 0..10 {
        wheel(&mut h, 70.0, 2);
    }
    for _ in 0..24 {
        wheel(&mut h, -70.0, 2);
    }
    let wheel_samples = kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clone();
    kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clear();
    for _ in 0..300 {
        h.hover_at(Pos2::new(720.0, 400.0));
        h.step();
    }
    let park_samples = kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clone();

    eprintln!("wheel phase (view_top, content_height): {wheel_samples:?}");
    eprintln!(
        "park phase: {} entries; first 12: {:?}",
        park_samples.len(),
        &park_samples[..park_samples.len().min(12)]
    );
    let park_tops: Vec<f32> = park_samples.iter().map(|(top, _)| *top).collect();
    let park_heights: Vec<f32> = park_samples.iter().map(|(_, height)| *height).collect();
    let stable_tops = park_tops.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.001);
    let stable_heights = park_heights.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.001);
    assert!(
        stable_tops && stable_heights,
        "the transcript drifted while parked: tops {park_tops:?} heights {park_heights:?}"
    );
}

#[test]
fn the_real_session_rests_after_a_scrollbar_drag_to_the_bottom() {
    let _runtime = runtime().enter();
    let raw = std::fs::read_to_string(SESSION).expect("session file");
    let session: ProbeSession = serde_json::from_str(&raw).expect("session json");

    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Chat);
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .chat
        .messages
        .extend(session.messages);
    for _ in 0..4 {
        h.step();
    }

    // Drag the scrollbar thumb to the bottom of its track, then let go and park. The track runs
    // down the transcript's right margin; the thumb starts at the top after opening the page.
    kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clear();
    h.drag_at(Pos2::new(1429.0, 180.0));
    h.step();
    for y in [240.0, 320.0, 400.0, 480.0, 560.0, 640.0, 700.0, 735.0] {
        h.hover_at(Pos2::new(1429.0, y));
        h.step();
    }
    h.drop_at(Pos2::new(1429.0, 735.0));
    h.step();
    let drag_samples = kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clone();
    eprintln!("drag phase (view_top, content_height): {drag_samples:?}");

    kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clear();
    for _ in 0..300 {
        h.hover_at(Pos2::new(720.0, 400.0));
        h.step();
    }
    let park_samples = kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clone();
    eprintln!(
        "park phase: {} entries; first 12: {:?}",
        park_samples.len(),
        &park_samples[..park_samples.len().min(12)]
    );

    let park_tops: Vec<f32> = park_samples.iter().map(|(top, _)| *top).collect();
    let park_heights: Vec<f32> = park_samples.iter().map(|(_, height)| *height).collect();
    let stable_tops = park_tops.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.001);
    let stable_heights = park_heights.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.001);
    assert!(
        stable_tops && stable_heights,
        "the transcript drifted after a scrollbar drag: tops {park_tops:?} heights {park_heights:?}"
    );
}

#[test]
fn dragging_the_transcript_content_does_not_glide_after_release() {
    let _runtime = runtime().enter();
    let raw = std::fs::read_to_string(SESSION).expect("session file");
    let session: ProbeSession = serde_json::from_str(&raw).expect("session json");

    let mut h = harness(1440.0, 900.0);
    go(&mut h, Page::Chat);
    h.state_mut()
        .clusters
        .get_mut(kaleido::demo::CLUSTER_ID)
        .expect("demo view")
        .chat
        .messages
        .extend(session.messages);
    for _ in 0..4 {
        h.step();
    }

    // A flick on the transcript's body (a trackpad-style drag, or a user grabbing text to
    // select it): press mid-content, sweep down, release. Whatever egui's kinetic scrolling
    // thinks the velocity was, the view must stay exactly where the release left it.
    kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clear();
    h.drag_at(Pos2::new(700.0, 400.0));
    h.step();
    for y in [420.0, 450.0, 480.0, 510.0, 540.0] {
        h.hover_at(Pos2::new(700.0, y));
        h.step();
    }
    h.drop_at(Pos2::new(700.0, 540.0));
    h.step();
    let after_release = kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().last().copied();
    kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clear();

    for _ in 0..120 {
        h.step();
    }
    let park_samples = kaleido::ui::chat::SCROLL_PROBE.lock().unwrap().clone();
    eprintln!("after release (view_top, content_height): {after_release:?}");
    eprintln!("glide phase (view_top, content_height): {park_samples:?}");

    let tops: Vec<f32> = park_samples.iter().map(|(top, _)| *top).collect();
    let heights: Vec<f32> = park_samples.iter().map(|(_, height)| *height).collect();
    let stable_tops = tops.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.001);
    let stable_heights = heights.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.001);
    assert!(
        stable_tops && stable_heights,
        "the transcript glided after a content flick: tops {tops:?} heights {heights:?}"
    );
}

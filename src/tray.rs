//! The tray icon: the way back to the window once it is hidden, and the only menu item that quits.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// What the user asked for from the tray.
pub enum Command {
    Show,
    CheckUpdates,
    ResourceUsage,
    Quit,
}

/// Whether closing the window can hide it to the tray. Wayland cannot hide a window, and a
/// minimized window stops getting frames, so there the tray could neither show the window nor
/// quit. On Wayland the close button quits instead.
pub fn can_hide_window() -> bool {
    !cfg!(target_os = "linux") || std::env::var_os("WAYLAND_DISPLAY").is_none()
}

#[derive(Default)]
struct Queue {
    menu: VecDeque<MenuId>,
    tray: VecDeque<TrayIconEvent>,
}

fn queue() -> &'static Mutex<Queue> {
    static QUEUE: OnceLock<Mutex<Queue>> = OnceLock::new();
    QUEUE.get_or_init(Default::default)
}

/// Routes menu and tray events into a queue and wakes the UI for each one. A menu click or a
/// hidden window gets no frame of its own, so without the wake-up the click would sit unread
/// until the next mouse move. Call once, before creating the tray or the menu bar.
pub fn wake_on_events(ctx: &eframe::egui::Context) {
    let wake = ctx.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        queue().lock().unwrap().menu.push_back(event.id);
        wake.request_repaint();
    }));
    let wake = ctx.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        queue().lock().unwrap().tray.push_back(event);
        wake.request_repaint();
    }));
}

/// The menu items picked since the last call, from the tray menu and the menu bar alike.
pub fn menu_events() -> Vec<MenuId> {
    queue().lock().unwrap().menu.drain(..).collect()
}

pub struct Tray {
    _icon: TrayIcon,
    show: MenuId,
    updates: MenuId,
    resources: MenuId,
    quit: MenuId,
}

impl Tray {
    /// Creates the icon on the calling thread, which must be the UI thread.
    pub fn new() -> Result<Self> {
        // On Linux the tray menu is a GTK widget, so GTK has to be initialised first.
        #[cfg(target_os = "linux")]
        gtk::init()?;

        let show = MenuItem::new("Open Kaleido", true, None);
        let updates = MenuItem::new("Check for updates", true, None);
        let resources = MenuItem::new("Resource usage", true, None);
        let quit = MenuItem::new("Quit Kaleido", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &show,
            &PredefinedMenuItem::separator(),
            &updates,
            &resources,
            &PredefinedMenuItem::separator(),
            &quit,
        ])?;

        // On Linux the panel shows the icon as a bare picture, with no tile around it: the app tile
        // of the 32 px icon turns into a small blob there, so the Linux icon is the flower alone.
        #[cfg(target_os = "linux")]
        let png: &[u8] = include_bytes!("../assets/icons/tray-64x64.png");
        #[cfg(not(target_os = "linux"))]
        let png: &[u8] = include_bytes!("../assets/icons/32x32.png");
        let image = eframe::icon_data::from_png_bytes(png)?;
        let icon = Icon::from_rgba(image.rgba, image.width, image.height)?;
        let tray = TrayIconBuilder::new()
            .with_tooltip("Kaleido")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(true)
            .build()?;
        Ok(Self {
            _icon: tray,
            show: show.id().clone(),
            updates: updates.id().clone(),
            resources: resources.id().clone(),
            quit: quit.id().clone(),
        })
    }

    /// On Linux, lets GTK deliver the menu's events. Call once per frame, before `menu_events`.
    pub fn pump(&self) {
        #[cfg(target_os = "linux")]
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
    }

    /// Returns the commands picked since the last call, given the menu events of this frame.
    pub fn poll(&self, events: &[MenuId]) -> Vec<Command> {
        let mut commands = Vec::new();
        for id in events {
            if *id == self.show {
                commands.push(Command::Show);
            } else if *id == self.updates {
                commands.push(Command::CheckUpdates);
            } else if *id == self.resources {
                commands.push(Command::ResourceUsage);
            } else if *id == self.quit {
                commands.push(Command::Quit);
            }
        }
        // A left click opens the menu (with "Show Kaleido" in it); other tray events are ignored.
        queue().lock().unwrap().tray.clear();
        commands
    }
}

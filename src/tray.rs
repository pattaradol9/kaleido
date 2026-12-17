//! The tray icon: the way back to the window once it is hidden, and the only menu item that quits.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "linux")]
use anyhow::Context as _;
use anyhow::Result;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::app_icon::AppIcon;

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
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        queue().lock().unwrap().menu.push_back(event.id);
        wake.request_repaint();
    })));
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
    /// On Linux the icon lives on the GTK thread instead; see [`Tray::new`].
    #[cfg(not(target_os = "linux"))]
    icon: TrayIcon,
    ids: Ids,
}

#[cfg(target_os = "linux")]
thread_local! {
    /// The icon, on the GTK thread that made it.
    static ICON: std::cell::RefCell<Option<TrayIcon>> = const { std::cell::RefCell::new(None) };
}

/// The picture for `style`. On Linux the panel shows the app's tile, with no margin around it, at 64
/// px; elsewhere the tray's own picture.
fn picture(style: &AppIcon) -> Result<Icon> {
    #[cfg(target_os = "linux")]
    {
        let logo = eframe::icon_data::from_png_bytes(style.logo)?;
        let tile = image::RgbaImage::from_raw(logo.width, logo.height, logo.rgba)
            .context("the app logo has the wrong size")?;
        let small = image::imageops::resize(&tile, 64, 64, image::imageops::FilterType::Lanczos3);
        Ok(Icon::from_rgba(small.into_raw(), 64, 64)?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let image = eframe::icon_data::from_png_bytes(style.tray)?;
        Ok(Icon::from_rgba(image.rgba, image.width, image.height)?)
    }
}

/// The menu items of the tray, by the id their events carry.
struct Ids {
    show: MenuId,
    updates: MenuId,
    resources: MenuId,
    quit: MenuId,
}

impl Ids {
    /// The same ids for every icon built, so an icon rebuilt for a new style keeps its menu events.
    fn fixed() -> Self {
        Self {
            show: MenuId::new("kaleido.show"),
            updates: MenuId::new("kaleido.updates"),
            resources: MenuId::new("kaleido.resources"),
            quit: MenuId::new("kaleido.quit"),
        }
    }
}

impl Tray {
    /// Creates the icon on the calling thread, which must be the UI thread.
    #[cfg(not(target_os = "linux"))]
    pub fn new(style: &'static AppIcon) -> Result<Self> {
        let (icon, ids) = Self::build(style)?;
        Ok(Self { icon, ids })
    }

    /// Redraws the icon in another style.
    #[cfg(not(target_os = "linux"))]
    pub fn set_icon(&self, style: &'static AppIcon) -> Result<()> {
        Ok(self.icon.set_icon(Some(picture(style)?))?)
    }

    /// Creates the icon. On Linux the tray menu is a GTK widget, and winit does not run GTK: a
    /// thread of its own does, so a click is delivered at once and an idle app draws no frames
    /// just to look for one.
    #[cfg(target_os = "linux")]
    pub fn new(style: &'static AppIcon) -> Result<Self> {
        let (sender, built) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("kaleido-tray".into()).spawn(move || {
            match gtk::init()
                .map_err(anyhow::Error::from)
                .and_then(|()| Self::build(style))
            {
                Ok((icon, ids)) => {
                    ICON.set(Some(icon));
                    if sender.send(Ok(ids)).is_ok() {
                        gtk::main();
                    }
                }
                Err(err) => drop(sender.send(Err(err))),
            }
        })?;
        let ids = built.recv().context("the tray thread ended")??;
        Ok(Self { ids })
    }

    /// Shows the icon in another style, on the GTK thread; a failure there is only logged. The panel
    /// keeps the picture of an indicator it already shows, so the indicator is built again: the old
    /// one is dropped first, and the new one appears with the new picture.
    #[cfg(target_os = "linux")]
    pub fn set_icon(&self, style: &'static AppIcon) -> Result<()> {
        gtk::glib::idle_add_once(move || {
            ICON.with_borrow_mut(|icon| {
                *icon = None;
                match Self::build(style) {
                    Ok((tray, _)) => *icon = Some(tray),
                    Err(err) => tracing::warn!("changing the tray icon: {err}"),
                }
            });
        });
        Ok(())
    }

    fn build(style: &AppIcon) -> Result<(TrayIcon, Ids)> {
        let ids = Ids::fixed();
        let show = MenuItem::with_id(ids.show.clone(), "Open Kaleido", true, None);
        let updates = MenuItem::with_id(ids.updates.clone(), "Check for updates", true, None);
        let resources = MenuItem::with_id(ids.resources.clone(), "Resource usage", true, None);
        let quit = MenuItem::with_id(ids.quit.clone(), "Quit Kaleido", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &show,
            &PredefinedMenuItem::separator(),
            &updates,
            &resources,
            &PredefinedMenuItem::separator(),
            &quit,
        ])?;

        let icon = picture(style)?;
        let tray = TrayIconBuilder::new()
            .with_tooltip("Kaleido")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(true)
            .build()?;
        Ok((tray, ids))
    }

    /// Returns the commands picked since the last call, given the menu events of this frame.
    pub fn poll(&self, events: &[MenuId]) -> Vec<Command> {
        let mut commands = Vec::new();
        for id in events {
            if *id == self.ids.show {
                commands.push(Command::Show);
            } else if *id == self.ids.updates {
                commands.push(Command::CheckUpdates);
            } else if *id == self.ids.resources {
                commands.push(Command::ResourceUsage);
            } else if *id == self.ids.quit {
                commands.push(Command::Quit);
            }
        }
        // A left click opens the menu (with "Show Kaleido" in it); other tray events are ignored.
        queue().lock().unwrap().tray.clear();
        commands
    }
}

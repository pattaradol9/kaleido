//! The tray icon: the way back to the window once it is hidden, and the only menu item that quits.

use anyhow::Result;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// What the user asked for from the tray.
pub enum Command {
    Show,
    Quit,
}

/// Whether closing the window can hide it to the tray. Wayland cannot hide a window, and a
/// minimized window stops getting frames, so there the tray could neither show the window nor
/// quit. On Wayland the close button quits instead.
pub fn can_hide_window() -> bool {
    !cfg!(target_os = "linux") || std::env::var_os("WAYLAND_DISPLAY").is_none()
}

pub struct Tray {
    _icon: TrayIcon,
    show: MenuId,
    quit: MenuId,
}

impl Tray {
    /// Creates the icon on the calling thread, which must be the UI thread.
    pub fn new() -> Result<Self> {
        // On Linux the tray menu is a GTK widget, so GTK has to be initialised first.
        #[cfg(target_os = "linux")]
        gtk::init()?;

        let show = MenuItem::new("Show Kaleido", true, None);
        let quit = MenuItem::new("Quit Kaleido", true, None);
        let menu = Menu::new();
        menu.append_items(&[&show, &PredefinedMenuItem::separator(), &quit])?;

        let image = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/32x32.png"))?;
        let icon = Icon::from_rgba(image.rgba, image.width, image.height)?;
        let tray = TrayIconBuilder::new()
            .with_tooltip("Kaleido")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;
        Ok(Self {
            _icon: tray,
            show: show.id().clone(),
            quit: quit.id().clone(),
        })
    }

    /// Returns the commands picked since the last call. Call once per frame; on Linux this also
    /// lets GTK deliver the menu's events.
    pub fn poll(&self) -> Vec<Command> {
        #[cfg(target_os = "linux")]
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }

        let mut commands = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == self.show {
                commands.push(Command::Show);
            } else if event.id == self.quit {
                commands.push(Command::Quit);
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                commands.push(Command::Show);
            }
        }
        commands
    }
}

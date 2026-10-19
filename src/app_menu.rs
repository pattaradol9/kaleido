//! The macOS menu bar. The window has no native frame, so the menus live where macOS expects
//! them, at the top of the screen, instead of in Kaleido's own titlebar.

use anyhow::Result;
use tray_icon::menu::accelerator::{Accelerator, Code, Modifiers};
use tray_icon::menu::{Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu};

use crate::app::Action;

pub struct AppMenu {
    _menu: Menu,
    items: Vec<(MenuId, Action)>,
}

impl AppMenu {
    /// Installs the menu bar for the process. Call on the UI thread once the app is running.
    pub fn install() -> Result<Self> {
        let menu = Menu::new();
        let mut items = Vec::new();
        let mut item = |label: &str, shortcut: Option<Accelerator>, action: Action| {
            let item = MenuItem::new(label, true, shortcut);
            items.push((item.id().clone(), action));
            item
        };
        let cmd = |code| Some(Accelerator::new(Modifiers::META, code));
        let sep = PredefinedMenuItem::separator;

        let app = Submenu::with_items(
            "Kaleido",
            true,
            &[
                &item("About Kaleido", None, Action::ShowAbout),
                &sep(),
                &item("Preferences…", cmd(Code::Comma), Action::ShowPreferences),
                &sep(),
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::show_all(None),
                &sep(),
                &item("Quit Kaleido", cmd(Code::KeyQ), Action::Quit),
            ],
        )?;
        let file = Submenu::with_items(
            "File",
            true,
            &[
                &item("Add kubeconfig…", None, Action::AddKubeconfig),
                &sep(),
                &item("Hide to tray", cmd(Code::KeyW), Action::HideWindow),
            ],
        )?;
        let view = Submenu::with_items(
            "View",
            true,
            &[
                &item("Catalog", None, Action::ShowCatalog),
                &item("Command palette", None, Action::CommandPalette),
            ],
        )?;
        let window = Submenu::with_items("Window", true, &[&PredefinedMenuItem::minimize(None)])?;
        let help = Submenu::with_items("Help", true, &[&item("About Kaleido", None, Action::ShowAbout)])?;
        menu.append_items(&[&app, &file, &view, &window, &help])?;

        #[cfg(target_os = "macos")]
        {
            menu.init_for_nsapp();
            window.set_as_windows_menu_for_nsapp();
            help.set_as_help_menu_for_nsapp();
        }
        Ok(Self { _menu: menu, items })
    }

    /// The actions behind the menu items picked in `events`.
    pub fn actions(&self, events: &[MenuId]) -> Vec<Action> {
        events
            .iter()
            .filter_map(|id| self.items.iter().find(|(item, _)| item == id))
            .map(|(_, action)| action.clone())
            .collect()
    }
}

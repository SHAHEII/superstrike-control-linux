//! The icon next to the clock (StatusNotifierItem, over D-Bus).
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{Category, Icon, MenuItem, OfflineReason, ToolTip};
use superstrike_control::mouse::RATE_EXT_HZ;

use crate::app::DPI_PRESETS;
use crate::worker::{Message, Post};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// Left click: show or hide the window.
    Toggle,
    Open,
    Dpi(u16),
    Rate(u32),
    Restore,
    Quit,
    /// The desktop's tray appeared.
    Online,
}

/// What the menu shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub text: String,
    pub dpi: Option<u16>,
    pub rate: Option<u32>,
    /// Rates the mouse supports, empty = not known yet.
    pub rates: Vec<u32>,
}

pub struct Tray {
    status: Status,
    post: Post,
    online: Arc<AtomicBool>,
}

fn icon(size: i32, argb: &[u8]) -> Icon {
    Icon { width: size, height: size, data: argb.to_vec() }
}

fn action(label: &str, cmd: Command) -> MenuItem<Tray> {
    StandardItem { label: label.into(), activate: Box::new(move |t: &mut Tray| t.send(cmd)), ..Default::default() }
        .into()
}

fn check(label: String, checked: bool, cmd: Command) -> MenuItem<Tray> {
    CheckmarkItem { label, checked, activate: Box::new(move |t: &mut Tray| t.send(cmd)), ..Default::default() }.into()
}

impl Tray {
    fn send(&self, c: Command) {
        self.post.send(Message::Tray(c));
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "superstrike-gui".into()
    }
    fn title(&self) -> String {
        "SUPERSTRIKE Control".into()
    }
    fn category(&self) -> Category {
        Category::Hardware
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![icon(32, include_bytes!("tray-32.argb")), icon(64, include_bytes!("tray-64.argb"))]
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: "SUPERSTRIKE Control".into(), description: self.status.text.clone(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Command::Toggle);
    }
    fn watcher_online(&self) {
        self.online.store(true, Ordering::Relaxed);
        self.send(Command::Online);
    }
    fn watcher_offline(&self, _reason: OfflineReason) -> bool {
        self.online.store(false, Ordering::Relaxed);
        true // the desktop's panel may just be restarting
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let s = &self.status;
        let rates = if s.rates.is_empty() { &RATE_EXT_HZ[..] } else { &s.rates };
        vec![
            action("Open", Command::Open),
            MenuItem::Separator,
            StandardItem { label: s.text.clone(), enabled: false, ..Default::default() }.into(),
            SubMenu {
                label: "Pointer speed".into(),
                submenu: DPI_PRESETS
                    .iter()
                    .map(|&d| check(format!("{d} DPI"), s.dpi == Some(d), Command::Dpi(d)))
                    .collect(),
                ..Default::default()
            }
            .into(),
            SubMenu {
                label: "Responsiveness".into(),
                submenu: rates
                    .iter()
                    .map(|&r| check(format!("{r} Hz"), s.rate == Some(r), Command::Rate(r)))
                    .collect(),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            action("Restore my settings", Command::Restore),
            MenuItem::Separator,
            action("Quit", Command::Quit),
        ]
    }
}

pub struct TrayIcon {
    handle: Option<Handle<Tray>>,
    online: Arc<AtomicBool>,
}

impl TrayIcon {
    /// For tests: no icon, but behave as if there was one.
    #[cfg(test)]
    pub fn pretend() -> Self {
        Self { handle: None, online: Arc::new(AtomicBool::new(true)) }
    }

    pub fn start(post: Post) -> Self {
        let online = Arc::new(AtomicBool::new(false));
        let tray = |online| Tray {
            status: Status { text: "Not connected".into(), ..Default::default() },
            post: post.clone(),
            online,
        };
        let handle = match tray(online.clone()).spawn() {
            Ok(h) => {
                online.store(true, Ordering::Relaxed);
                Some(h)
            }
            // no tray (yet): at sign-in we can be faster than the desktop's panel, so stay ready for it
            Err(e) => {
                crate::log::info(&format!("no system tray yet: {e}"));
                tray(online.clone()).assume_sni_available(true).spawn().ok()
            }
        };
        Self { handle, online }
    }

    /// True if the user can see the icon.
    pub fn visible(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    pub fn update(&self, s: &Status) {
        if let Some(h) = &self.handle {
            h.update(|t| t.status = s.clone());
        }
    }

    pub fn close(&self) {
        if let Some(h) = &self.handle {
            h.shutdown().wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_shows_the_current_settings() {
        let (post, rx) = Post::new(|| {});
        let status = Status {
            text: "1600 DPI · 1000 Hz · Battery 72%".into(),
            dpi: Some(1600),
            rate: Some(1000),
            rates: vec![500, 1000],
        };
        let mut t = Tray { status, post, online: Arc::default() };
        let menu = ksni::Tray::menu(&t);
        let label = |m: &MenuItem<Tray>| match m {
            MenuItem::Standard(s) => s.label.clone(),
            MenuItem::SubMenu(s) => s.label.clone(),
            MenuItem::Checkmark(c) => format!("{}{}", if c.checked { "*" } else { "" }, c.label),
            _ => "-".into(),
        };
        let labels: Vec<_> = menu.iter().map(label).collect();
        assert_eq!(
            labels,
            [
                "Open",
                "-",
                "1600 DPI · 1000 Hz · Battery 72%",
                "Pointer speed",
                "Responsiveness",
                "-",
                "Restore my settings",
                "-",
                "Quit"
            ]
        );
        let sub = |i: usize| match &menu[i] {
            MenuItem::SubMenu(s) => s.submenu.iter().map(label).collect::<Vec<_>>(),
            _ => vec![],
        };
        assert_eq!(sub(3), ["400 DPI", "800 DPI", "1200 DPI", "*1600 DPI", "2400 DPI", "3200 DPI", "6400 DPI"]);
        assert_eq!(sub(4), ["500 Hz", "*1000 Hz"]);
        if let MenuItem::SubMenu(s) = &menu[3]
            && let MenuItem::Checkmark(c) = &s.submenu[4]
        {
            (c.activate)(&mut t);
        }
        assert!(matches!(rx.try_recv(), Ok(Message::Tray(Command::Dpi(2400)))));
        for i in ksni::Tray::icon_pixmap(&t) {
            assert_eq!(i.data.len() as i32, i.width * i.height * 4);
        }
    }
}

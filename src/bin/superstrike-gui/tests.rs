//! The real window, drawn off-screen (never on the desktop) and driven with a simulated mouse.
//! `SHOTS=folder cargo test --bin superstrike-gui screenshots` saves a picture of every page.
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::platform::PointerEventButton;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize, PlatformError, Rgb8Pixel};
use superstrike_control::config::Config;
use superstrike_control::hidpp::{Error, Kind};
use superstrike_control::mock::{MockMouse, Wake};
use superstrike_control::paths::Paths;

use crate::app::{App, Setup};
use crate::tray::{Command, TrayIcon};
use crate::worker::Post;
use crate::{Clicks, Link};

struct OffScreen(Rc<MinimalSoftwareWindow>, Instant);

impl Platform for OffScreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.1.elapsed()
    }
}

#[derive(Default)]
struct FakeSystemd {
    enabled: bool,
    calls: Vec<String>,
}

struct Gui {
    app: Rc<App>,
    screen: Rc<MinimalSoftwareWindow>,
    mock: MockMouse,
    systemd: Arc<Mutex<FakeSystemd>>,
    reachable: Arc<Mutex<bool>>,
    paths: Paths,
    _dir: tempfile::TempDir,
}

const SIZE: (u32, u32) = (960, 700);

impl Gui {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(prepare: impl FnOnce(&Paths)) -> Self {
        let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(OffScreen(screen.clone(), Instant::now()))).unwrap();
        screen.set_size(PhysicalSize::new(SIZE.0, SIZE.1));
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path());
        prepare(&paths);
        let mock = MockMouse::default();
        let systemd = Arc::new(Mutex::new(FakeSystemd::default()));
        let reachable = Arc::new(Mutex::new(true));
        let (post, messages) = Post::new(|| {});
        let app =
            App::new(Setup {
                paths: paths.clone(),
                systemctl: {
                    let s = systemd.clone();
                    Arc::new(move |args| {
                        let mut s = s.lock().unwrap();
                        s.calls.push(args.join(" "));
                        let watch = args.last().unwrap().contains("watch");
                        match args[0] {
                            "is-enabled" => (s.enabled, if s.enabled { "enabled" } else { "disabled" }.into()),
                            "is-active" => (s.enabled, if s.enabled { "active" } else { "inactive" }.into()),
                            verb => {
                                if watch {
                                    s.enabled = verb == "enable";
                                }
                                (true, String::new())
                            }
                        }
                    })
                },
                open: {
                    let (m, r) = (mock.clone(), reachable.clone());
                    Arc::new(move |_| {
                        if *r.lock().unwrap() { Ok(m.open()) } else { Err(Error::new(Kind::NotFound, "no mouse")) }
                    })
                },
                mock: true,
                post,
                messages,
                tray: TrayIcon::pretend(),
            })
            .unwrap();
        app.show_window();
        let g = Self { app, screen, mock, systemd, reachable, paths, _dir: dir };
        g.settle();
        g
    }

    fn step(&self) {
        slint::platform::update_timers_and_animations();
        self.app.drain();
        self.screen.request_redraw();
        self.pixels();
    }

    /// Until all jobs are answered and drawn.
    fn settle(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            self.app.drain();
            slint::platform::update_timers_and_animations();
            if self.app.waiting.get() == 0 {
                break;
            }
            assert!(Instant::now() < end, "still waiting for the mouse");
            std::thread::sleep(Duration::from_millis(1));
        }
        self.step();
    }

    /// Let real time pass, for the "wait until the user pauses" timers.
    fn wait(&self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.app.drain();
            slint::platform::update_timers_and_animations();
            std::thread::sleep(Duration::from_millis(5));
        }
        self.settle();
    }

    fn pixels(&self) -> (Vec<Rgb8Pixel>, u32, u32) {
        let s = self.screen.size();
        let mut buf = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        self.screen.draw_if_needed(|r| {
            r.render(&mut buf, s.width as usize);
        });
        (buf, s.width, s.height)
    }

    fn save(&self, dir: &Path, name: &str) {
        self.wait(150); // animations
        self.screen.request_redraw();
        let (buf, w, h) = self.pixels();
        let file = fs::File::create(dir.join(format!("screenshot-{name}.png"))).unwrap();
        let mut e = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        e.set_color(png::ColorType::Rgb);
        let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        e.write_header().unwrap().write_image_data(&bytes).unwrap();
    }

    fn pointer(&self, x: f32, y: f32, down: Option<bool>) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        let w = self.app.win.window();
        w.dispatch_event(match down {
            None => WindowEvent::PointerMoved { position },
            Some(true) => WindowEvent::PointerPressed { position, button },
            Some(false) => WindowEvent::PointerReleased { position, button },
        });
    }

    fn click(&self, x: f32, y: f32) {
        self.pointer(x, y, None);
        self.pointer(x, y, Some(true));
        self.pointer(x, y, Some(false));
        self.settle();
    }

    fn key(&self, text: impl Into<slint::SharedString>) {
        let text = text.into();
        self.app.win.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.app.win.window().dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn page(&self, page: i32, tab: i32) {
        self.app.ui().set_page(page);
        self.app.ui().set_tab(tab);
        self.step();
        self.step();
    }

    fn dpi(&self) -> (u16, u16, u8) {
        self.mock.look().dpi
    }
    fn saved(&self) -> Option<Config> {
        Config::load(&self.paths.conf)
    }
    fn toast(&self) -> String {
        self.app.ui().get_toast().to_string()
    }
    fn logged(&self, s: &str) -> bool {
        self.app.log_text().contains(s)
    }
}

fn clicks(act: i32, hap: i32, rt: i32) -> Clicks {
    Clicks { act, hap, rt }
}

#[test]
fn starts_by_reading_and_writes_nothing() {
    let g = Gui::new();
    let ui = g.app.ui();
    assert_eq!((ui.get_link(), ui.get_mouse_name().as_str()), (Link::Ok, "PRO X3"));
    assert_eq!((ui.get_dpi_text().as_str(), ui.get_rate_text().as_str()), ("800", "1000 Hz"));
    assert_eq!(ui.get_battery(), "Battery 72%");
    assert_eq!((ui.get_left(), ui.get_right(), ui.get_linked()), (clicks(5, 3, 2), clicks(5, 3, 2), true));
    assert_eq!(ui.get_mode_text(), "mode: onboard");
    let before = g.mock.look();
    g.app.read_all();
    g.wait(700);
    for p in 0..5 {
        g.page(p, p);
    }
    g.wait(600);
    let after = g.mock.look();
    assert!(after.sector_writes.is_empty() && after.clicks == before.clicks);
    let changes = |c: &&(u16, u8, [u8; 8])| {
        matches!((c.0, c.1), (0x1B0C, 1) | (0x2202, 6) | (0x8061, 3) | (0x8100, 1 | 3 | 6..))
    };
    assert_eq!(after.calls.iter().filter(changes).count(), 0);
}

/// Clicks at the places a user would click, on every page.
#[test]
fn real_clicks() {
    let g = Gui::new();
    let ui = g.app.ui();
    g.click(591.0, 287.0); // preset 1600
    assert_eq!((g.dpi(), ui.get_dpi_text().as_str()), ((1600, 1600, 2), "1600"));
    assert!(g.toast().contains("Saved to your mouse"));
    g.click(676.0, 471.0); // lift height: Low
    assert_eq!(g.dpi(), (1600, 1600, 0));
    g.click(120.0, 129.0); // side bar: Click feel
    assert_eq!(ui.get_page(), 1);
    g.settle();
    g.click(363.0, 141.0); // Fast
    assert_eq!(g.mock.look().clicks[..2], [[8, 5, 8], [8, 5, 8]]);
    g.click(120.0, 177.0); // Responsiveness
    g.click(862.0, 265.0); // 8000
    assert_eq!((g.mock.look().rate_idx, ui.get_rate_text().as_str()), (6, "8000 Hz"));
    g.click(120.0, 225.0); // Settings
    g.click(881.0, 201.0); // Start with my computer
    assert!(ui.get_autostart() && g.paths.autostart.exists());
    g.click(881.0, 201.0);
    assert!(!ui.get_autostart() && !g.paths.autostart.exists());
    g.click(120.0, 572.0); // Advanced
    assert_eq!(ui.get_page(), 4);
    g.click(429.0, 123.0); // Manual values
    assert_eq!(ui.get_tab(), 1);
}

#[test]
fn dragging_does_not_write_until_release() {
    let g = Gui::new();
    g.pointer(300.0, 215.0, None);
    g.pointer(300.0, 215.0, Some(true));
    g.pointer(500.0, 215.0, None);
    g.pointer(591.5, 215.0, None);
    g.wait(700);
    let ui = g.app.ui();
    assert_eq!((g.dpi().0, ui.get_dpi_text().as_str()), (800, "3300"));
    g.pointer(591.5, 215.0, Some(false));
    g.settle();
    assert_eq!(g.dpi().0, 3300);
    // the click sliders the same way
    g.page(1, 0);
    let before = g.mock.look().clicks;
    g.pointer(500.0, 262.0, None);
    g.pointer(500.0, 262.0, Some(true));
    g.pointer(890.0, 262.0, None);
    g.wait(700);
    assert_eq!(ui.get_left().act, 10);
    assert_eq!(g.mock.look().clicks, before);
    g.pointer(890.0, 262.0, Some(false));
    g.wait(700);
    assert_eq!((g.mock.look().clicks[0][0], g.mock.look().clicks[1][0]), (40, 40));
}

#[test]
fn typing_an_exact_number() {
    let g = Gui::new();
    g.click(850.0, 171.0);
    for _ in 0..5 {
        g.key(slint::platform::Key::Backspace);
        g.key(slint::platform::Key::Delete);
    }
    for c in ["3", "2", "1", "0"] {
        g.key(c);
    }
    assert_eq!(g.dpi().0, 800);
    g.key(slint::platform::Key::Return);
    g.settle();
    assert_eq!((g.dpi().0, g.app.ui().get_dpi_x()), (3200, 3200)); // snapped to what the mouse allows
    let n = g.mock.look().sector_writes.len();
    g.click(590.0, 620.0); // leaving the box without a change writes nothing
    assert_eq!(g.mock.look().sector_writes.len(), n);
}

#[test]
fn keyboard_only() {
    let g = Gui::new();
    for _ in 0..40 {
        if g.app.ui().get_dpi_x() != 800 {
            break;
        }
        g.key(slint::platform::Key::Tab);
        g.key(slint::platform::Key::RightArrow); // moves the slider once it has the focus
    }
    assert_eq!(g.app.ui().get_dpi_x(), 850);
    assert_eq!(g.dpi().0, 800);
    g.wait(700);
    assert_eq!(g.dpi().0, 850);
}

#[test]
fn separate_directions() {
    let g = Gui::new();
    let ui = g.app.ui();
    ui.invoke_dpi_same_clicked(false);
    ui.set_dpi_x(3210);
    ui.set_dpi_y(1234);
    ui.invoke_dpi_edited();
    g.settle();
    assert_eq!((g.dpi(), ui.get_dpi_text().as_str()), ((3200, 1250, 2), "3200 × 1250"));
    assert!(ui.get_dpi_presets().iter().all(|c| !c.checked));
    ui.invoke_dpi_same_clicked(true);
    g.settle();
    assert_eq!(g.dpi(), (3200, 3200, 2));
}

#[test]
fn separate_buttons() {
    let g = Gui::new();
    let ui = g.app.ui();
    ui.invoke_linked_clicked(false);
    ui.set_side(1);
    ui.invoke_clicks_changed(clicks(9, 3, 2));
    g.wait(600);
    assert_eq!((g.mock.look().clicks[0][0], g.mock.look().clicks[1][0]), (20, 36));
    assert!(!ui.get_linked() && ui.get_side() == 1);
    ui.invoke_linked_clicked(true);
    g.settle();
    assert_eq!((g.mock.look().clicks[0][0], g.mock.look().clicks[1][0]), (20, 20));
}

#[test]
fn raw_values_and_modes() {
    let g = Gui::new();
    let ui = g.app.ui();
    ui.set_raw_act(0x10);
    ui.set_raw_hap(0x0C);
    ui.set_raw_button(1);
    ui.invoke_write_raw();
    g.settle();
    assert_eq!((g.mock.look().clicks[0], g.mock.look().clicks[1][0]), ([0x10, 0x09, 0x0C], 0x14));
    ui.set_raw_act(0x11);
    ui.invoke_write_raw();
    g.settle();
    assert_eq!(g.mock.look().clicks[0][0], 0x10);
    assert!(g.logged("multiple of 4") && g.toast().starts_with('!'));
    ui.invoke_use_host();
    g.settle();
    assert_eq!((g.mock.look().mode, ui.get_mode_text().as_str(), ui.get_can_onboard()), (2, "mode: host", true));
    ui.invoke_use_onboard();
    g.settle();
    assert_eq!(g.mock.look().mode, 1);
    ui.invoke_read_features();
    g.settle();
    assert_eq!(ui.get_features().row_count(), 16);
}

#[test]
fn custom_rate() {
    let g = Gui::new();
    let ui = g.app.ui();
    g.page(4, 1);
    ui.set_custom_rate(3000);
    g.step();
    assert_eq!(ui.get_snap_text(), "snapped 3000 → 2000 Hz   (supported neighbours: 2000 / 4000)");
    ui.invoke_apply_custom_rate();
    g.settle();
    assert_eq!(g.mock.look().rate_idx, 4);
    assert!(g.logged("3000 Hz isn't a hardware rate → using 2000 Hz"));
    ui.set_custom_rate(8000);
    g.step();
    assert_eq!(ui.get_snap_text(), "8000 Hz is a supported rate ✔");
}

#[test]
fn failed_change_shows_the_real_value_and_a_plain_message() {
    let g = Gui::new();
    let ui = g.app.ui();
    ui.set_store_onboard(false); // the mouse refuses live writes in onboard mode
    g.app.dpi_preset(3200);
    g.settle();
    assert_eq!((g.dpi().0, ui.get_dpi_text().as_str(), ui.get_dpi_x()), (800, "800", 800));
    assert!(!g.toast().contains("hid") && g.logged("hid++ error 5"));
}

#[test]
fn autosave_only_touches_what_changed() {
    let g = Gui::with(|p| {
        fs::write(&p.conf, r#"{"dpi": {"x": 1600, "y": 1600, "lod": 2}, "polling_hz": 1000}"#).unwrap();
        fs::write(&p.autoapply, "").unwrap();
    });
    assert_eq!(g.dpi().0, 800); // the mouse fell back to its default
    g.app.clicks_changed(clicks(7, 3, 2));
    g.app.apply_clicks();
    g.settle();
    let c = g.saved().unwrap();
    assert_eq!((c.dpi.unwrap().x, c.left.unwrap().actuation), (1600, Some(7)));
}

#[test]
fn nothing_is_saved_unless_asked() {
    let g = Gui::new();
    g.app.dpi_preset(1600);
    g.settle();
    assert!(g.saved().is_none());
    g.app.save_config();
    g.settle();
    assert_eq!(g.saved().unwrap().dpi.unwrap().x, 1600);
    assert!(g.app.ui().get_config_text().contains("1600"));
}

#[test]
fn remember_my_settings() {
    let g = Gui::new();
    let ui = g.app.ui();
    assert!(!ui.get_remember());
    ui.invoke_remember_clicked(true);
    g.settle();
    assert!(ui.get_remember() && ui.get_keep() && ui.get_auto_apply() && g.paths.autoapply.exists());
    assert!(g.saved().is_some()); // saved first, so the service has something to restore
    let calls = g.systemd.lock().unwrap().calls.clone();
    assert!(calls.contains(&"enable --now superstrike-watch.service".to_string()));
    assert!(calls.contains(&"enable superstrike-apply.service".to_string()));
    g.app.dpi_preset(2400);
    g.settle();
    assert_eq!(g.saved().unwrap().dpi.unwrap().x, 2400);
    fs::write(
        &g.paths.watch_status,
        r#"{"state": "ok", "last_apply": {"time": 0, "reason": "mouse reconnected"}, "last_error": null}"#,
    )
    .unwrap();
    g.app.refresh_service();
    g.settle();
    let text = ui.get_service_text();
    assert!(text.contains("active, enabled · watcher: ok") && text.contains("mouse reconnected"), "{text}");
    ui.invoke_remember_clicked(false);
    g.settle();
    assert!(!(ui.get_remember() || ui.get_keep() || ui.get_auto_apply() || g.paths.autoapply.exists()));
}

#[test]
fn restore_and_repeated_clicks() {
    let g = Gui::new();
    g.app.restore();
    g.settle();
    assert!(g.toast().contains("no saved settings yet"));
    g.app.dpi_preset(1600);
    g.app.save_config();
    g.settle();
    g.mock.fw().dpi = (800, 800, 2);
    for _ in 0..6 {
        g.app.restore();
    }
    g.settle();
    assert_eq!(g.dpi().0, 1600);
    assert_eq!(g.app.log_text().matches("Applied saved config").count(), 1);
}

#[test]
fn missing_mouse_and_back() {
    let g = Gui::new();
    let ui = g.app.ui();
    *g.reachable.lock().unwrap() = false;
    g.app.connect_mouse(false);
    g.settle();
    assert_eq!((ui.get_link(), ui.get_battery().as_str()), (Link::Missing, ""));
    assert_eq!(g.app.tray_status().text, "Not connected");
    let before = g.mock.look();
    g.click(591.0, 383.0); // everything is disabled
    g.app.apply_clicks();
    g.settle();
    assert_eq!((g.dpi(), g.mock.look().clicks), (before.dpi, before.clicks));
    *g.reachable.lock().unwrap() = true;
    g.click(866.0, 56.0); // Try again
    assert_eq!((ui.get_link(), ui.get_battery().as_str()), (Link::Ok, "Battery 72%"));
}

#[test]
fn mouse_falls_asleep_while_the_window_is_open() {
    let g = Gui::new();
    g.mock.fw().asleep = true;
    g.app.dpi_preset(1600);
    g.settle();
    assert!(g.toast().contains("Give it a wiggle"));
    assert_eq!(g.app.ui().get_dpi_text(), "800");
    g.mock.fw().asleep = false;
    g.app.dpi_preset(1600);
    g.settle();
    assert_eq!(g.dpi().0, 1600);
    g.mock.fw().sleep_and_wake(Wake::Silent);
    assert_eq!(g.dpi().0, 1600);
}

#[test]
fn tray_menu_commands() {
    let g = Gui::new();
    assert_eq!(g.app.tray_status().text, "800 DPI · 1000 Hz · Battery 72%");
    g.app.tray_command(Command::Dpi(1600));
    g.app.tray_command(Command::Rate(8000));
    g.settle();
    assert_eq!((g.dpi().0, g.mock.look().rate_idx), (1600, 6));
    let s = g.app.tray_status();
    assert_eq!((s.text.as_str(), s.dpi, s.rate), ("1600 DPI · 8000 Hz · Battery 72%", Some(1600), Some(8000)));
}

#[test]
fn close_to_tray_and_quit() {
    let g = Gui::new();
    let ui = g.app.ui();
    assert!(ui.get_close_to_tray()); // on by default
    g.app.close();
    assert!(!g.app.visible.get() && !g.app.quitting.get());
    let n = g.systemd.lock().unwrap().calls.len();
    g.wait(300);
    assert_eq!(g.systemd.lock().unwrap().calls.len(), n); // nothing is polled while hidden
    g.app.tray_command(Command::Toggle);
    assert!(g.app.visible.get());
    g.settle();
    ui.invoke_close_to_tray_clicked(false);
    assert!(!crate::system::close_to_tray(&g.paths));
    g.app.close();
    assert!(g.app.quitting.get());
}

#[test]
fn preferences_of_the_python_version_are_read() {
    let g = Gui::with(|p| fs::write(&p.gui_conf, "[General]\nclose_to_tray=false\nstart_tray_login=true\n").unwrap());
    assert!(!g.app.ui().get_close_to_tray());
}

#[test]
fn autostart_entry() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_dir(dir.path());
    crate::system::set_autostart(&paths, true).unwrap();
    let text = fs::read_to_string(&paths.autostart).unwrap();
    let exec = text.lines().find_map(|l| l.strip_prefix("Exec=")).unwrap();
    assert!(exec.starts_with('/') && exec.ends_with(" --tray"));
    if let Ok(o) = std::process::Command::new("desktop-file-validate").arg(&paths.autostart).output() {
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    }
    crate::system::set_autostart(&paths, false).unwrap();
    crate::system::set_autostart(&paths, false).unwrap();
    assert!(!paths.autostart.exists());
}

#[test]
fn diagnose_never_fails() {
    let dir = tempfile::tempdir().unwrap();
    let mut text = String::new();
    crate::system::diagnose(&Paths::in_dir(dir.path()), |l| text += &(l + "\n"));
    for s in ["diagnostics", "superstrike-watch.service", "udev rule", "  mouse "] {
        assert!(text.contains(s), "{text}");
    }
}

/// Every page at the normal and at the smallest size.
#[test]
fn screenshots() {
    let shots = std::env::var_os("SHOTS").map(std::path::PathBuf::from);
    let tmp = tempfile::tempdir().unwrap();
    let dir = shots.as_deref().unwrap_or(tmp.path());
    let g = Gui::new();
    let ui = g.app.ui();
    g.app.dpi_preset(1600);
    ui.invoke_lod_picked(0);
    ui.invoke_click_style(1);
    g.app.save_config();
    ui.invoke_read_features();
    ui.set_custom_rate(3000);
    g.settle();
    g.app.apply_rate(1000);
    g.settle();
    for (size, tag) in [(SIZE, ""), ((880, 560), "-small")] {
        g.screen.set_size(PhysicalSize::new(size.0, size.1));
        for (i, name) in ["speed", "click", "rate", "settings"].iter().enumerate() {
            g.page(i as i32, 0);
            g.save(dir, &format!("{name}{tag}"));
        }
        for (i, name) in ["connection", "manual", "saved", "features", "log"].iter().enumerate() {
            g.page(4, i as i32);
            g.save(dir, &format!("advanced-{name}{tag}"));
        }
    }
    g.screen.set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    ui.invoke_linked_clicked(false);
    g.page(1, 0);
    g.save(dir, "click-separate");
    *g.reachable.lock().unwrap() = false;
    g.app.connect_mouse(false);
    g.settle();
    g.page(0, 0);
    g.save(dir, "missing");
    assert!(fs::read_dir(dir).unwrap().count() >= 20);
}

//! What happens when something is clicked, and what is shown when the mouse answers.
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use superstrike_control::VERSION;
use superstrike_control::config::{Config, Part};
use superstrike_control::hidpp::{self, Error, Kind, Result, hex};
use superstrike_control::mouse::*;
use superstrike_control::paths::{APPLY_UNIT, Paths, WATCH_UNIT};

use crate::system::{self, Service, Systemctl};
use crate::tray::{Command, Status, TrayIcon};
use crate::worker::{self, Job, Link as Connection, Message, Open, Post, Then};
use crate::{AppWindow, Choice, Clicks, Feature, Link, Mood, Numbers, Ui, log};

pub const DPI_PRESETS: [u16; 7] = [400, 800, 1200, 1600, 2400, 3200, 6400];

/// name, hint, (click depth, click vibration, click release)
const CLICK_STYLES: [(&str, &str, Clicks); 3] = [
    ("Fast", "Light touch, quick shots", Clicks { act: 2, hap: 3, rt: 1 }),
    ("Balanced", "Good for everything", Clicks { act: 5, hap: 3, rt: 3 }),
    ("Firm", "Fewer accidental clicks", Clicks { act: 8, hap: 5, rt: 4 }),
];

fn rate_hint(hz: u32) -> &'static str {
    match hz {
        125 => "Longest battery life. Fine for everyday use.",
        250 => "Very long battery life. Fine for everyday use.",
        500 => "Long battery life with smooth movement.",
        1000 => "Recommended. Smooth in games and easy on the battery.",
        2000 => "Extra smooth for fast games. Uses more battery.",
        4000 => "For competitive play on a fast monitor. Uses a lot more battery.",
        8000 => "The fastest your mouse can go. Drains the battery quickest.",
        _ => "",
    }
}

const LOG_LINES: usize = 1000;
const HOST_MODE_NOTE: &str = "Host mode can freeze the SUPERSTRIKE pointer and is lost on power-off.";

type Clicked = ([ButtonRaw; 2], [u8; 6]);

#[derive(Default)]
struct Timers {
    clicks: Timer,
    dpi: Timer,
    toast: Timer,
    reconnect: Timer,
    service: Timer,
    battery: Timer,
}

pub struct App {
    pub win: AppWindow,
    pub paths: Paths,
    systemctl: Systemctl,
    tray: TrayIcon,
    mock: bool,
    jobs: Sender<Job>,
    side_jobs: Sender<Job>,
    messages: RefCell<Receiver<Message>>,
    post: Post,
    /// Jobs not answered yet.
    pub waiting: Cell<usize>,
    busy: RefCell<HashSet<&'static str>>,
    timers: Timers,
    pub connected: Cell<bool>,
    pub visible: Cell<bool>,
    /// Counts connection attempts and changes, so that an old answer can not overwrite a newer choice.
    toggles: Cell<u32>,
    dpi: RefCell<Option<DpiInfo>>,
    rate: RefCell<Option<RateInfo>>,
    clicks: RefCell<Option<Clicked>>,
    battery: RefCell<Option<Battery>>,
    devices: RefCell<Vec<Option<PathBuf>>>,
    lines: RefCell<VecDeque<String>>,
    tray_hint_shown: Cell<bool>,
    pub quitting: Cell<bool>,
}

pub struct Setup {
    pub paths: Paths,
    pub systemctl: Systemctl,
    pub open: Open,
    pub mock: bool,
    pub post: Post,
    pub messages: Receiver<Message>,
    pub tray: TrayIcon,
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn plain(b: ButtonRaw) -> Clicks {
    Clicks { act: b.actuation().into(), hap: b.haptics().into(), rt: b.rapid_trigger().into() }
}

impl App {
    pub fn new(s: Setup) -> std::result::Result<Rc<Self>, slint::PlatformError> {
        let win = AppWindow::new()?;
        let jobs = worker::start(s.open.clone(), Some(s.paths.lock.clone()), s.post.clone());
        let side_jobs = worker::start(s.open, None, s.post.clone());
        let app = Rc::new(Self {
            win,
            paths: s.paths,
            systemctl: s.systemctl,
            tray: s.tray,
            mock: s.mock,
            jobs,
            side_jobs,
            messages: RefCell::new(s.messages),
            post: s.post,
            waiting: Cell::new(0),
            busy: RefCell::default(),
            timers: Timers::default(),
            connected: Cell::new(false),
            visible: Cell::new(false),
            toggles: Cell::new(0),
            dpi: RefCell::default(),
            rate: RefCell::default(),
            clicks: RefCell::default(),
            battery: RefCell::default(),
            devices: RefCell::default(),
            lines: RefCell::default(),
            tray_hint_shown: Cell::new(false),
            quitting: Cell::new(false),
        });
        app.connect_callbacks();
        app.start_timers();
        app.first_look();
        let warnings = app.post.clone();
        hidpp::set_warn(Some(Arc::new(move |m| warnings.send(Message::Warning(m.into())))));
        app.connect_mouse(false);
        Ok(app)
    }

    pub fn ui(&self) -> Ui<'_> {
        self.win.global::<Ui>()
    }

    /// Make a callback that calls `f` while the app exists.
    fn on(self: &Rc<Self>, f: impl Fn(&Rc<Self>) + 'static) -> impl Fn() + 'static {
        let me: Weak<Self> = Rc::downgrade(self);
        move || {
            if let Some(a) = me.upgrade() {
                f(&a);
            }
        }
    }

    fn on1<T: 'static>(self: &Rc<Self>, f: impl Fn(&Rc<Self>, T) + 'static) -> impl Fn(T) + 'static {
        let me: Weak<Self> = Rc::downgrade(self);
        move |v| {
            if let Some(a) = me.upgrade() {
                f(&a, v);
            }
        }
    }

    fn connect_callbacks(self: &Rc<Self>) {
        let n = self.win.global::<Numbers>();
        n.on_format(|v, hex| if hex { format!("0x{v:x}") } else { v.to_string() }.into());
        n.on_parse(|s, hex| {
            let s = s.trim().to_lowercase();
            let v = if hex { i32::from_str_radix(s.trim_start_matches("0x"), 16) } else { s.parse() };
            v.ok().filter(|v| *v >= 0).unwrap_or(-1)
        });
        let ui = self.ui();
        ui.on_connect(self.on(|a| a.connect_mouse(false)));
        ui.on_dpi_moved(self.on1(|a, v| a.dpi_moved(v)));
        ui.on_dpi_released(self.on(|a| a.dpi_released()));
        ui.on_dpi_edited(self.on(|a| a.dpi_edited()));
        ui.on_dpi_preset(self.on1(|a, v| a.dpi_preset(v)));
        ui.on_dpi_same_clicked(self.on1(|a, on| {
            a.ui().set_dpi_same(on);
            if on {
                a.apply_dpi();
            }
        }));
        ui.on_lod_picked(self.on1(|a, v| {
            a.ui().set_lod(v);
            a.apply_dpi();
        }));
        ui.on_clicks_changed(self.on1(|a, c| a.clicks_changed(c)));
        ui.on_click_style(self.on1(|a, i: i32| {
            let c = CLICK_STYLES[i as usize].2.clone();
            a.set_clicks(c.clone(), c);
            a.apply_clicks();
        }));
        ui.on_linked_clicked(self.on1(|a, on| a.linked_clicked(on)));
        ui.on_rate_picked(self.on1(|a, hz: i32| a.apply_rate(hz as u32)));
        ui.on_remember_clicked(self.on1(|a, on| {
            a.set_auto_apply(on);
            a.set_keep(on);
        }));
        ui.on_autostart_clicked(self.on1(|a, on| a.set_autostart(on)));
        ui.on_close_to_tray_clicked(self.on1(|a, on| {
            a.ui().set_close_to_tray(on);
            if let Err(e) = system::set_close_to_tray(&a.paths, on) {
                a.say_error(&format!("Could not save the preference: {e}"));
            }
        }));
        ui.on_restore(self.on(|a| a.restore()));
        ui.on_use_host(self.on(|a| a.set_mode(Mode::Host)));
        ui.on_use_onboard(self.on(|a| a.set_mode(Mode::Onboard)));
        ui.on_write_raw(self.on(|a| a.write_raw()));
        ui.on_custom_rate_changed(self.on(|a| a.update_snap()));
        ui.on_apply_custom_rate(self.on(|a| a.apply_rate(a.ui().get_custom_rate() as u32)));
        ui.on_save_config(self.on(|a| a.save_config()));
        ui.on_auto_apply_clicked(self.on1(|a, on| a.set_auto_apply(on)));
        ui.on_keep_clicked(self.on1(|a, on| a.set_keep(on)));
        ui.on_read_features(self.on(|a| a.read_features()));
        ui.on_trace_clicked(self.on1(|a, on| a.set_trace(on)));
        ui.on_log_shown(self.on(|a| a.show_log(true)));
        ui.on_log_copied(self.on(|a| a.toast("Log copied", Mood::Ok)));
        self.win.window().on_close_requested({
            let me = Rc::downgrade(self);
            move || {
                if let Some(a) = me.upgrade() {
                    a.close();
                }
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    fn start_timers(self: &Rc<Self>) {
        let every =
            |t: &Timer, secs, f: fn(&Rc<Self>)| t.start(TimerMode::Repeated, Duration::from_secs(secs), self.on(f));
        every(&self.timers.reconnect, 5, |a| a.reconnect_quietly());
        every(&self.timers.service, 15, |a| {
            if a.visible.get() {
                a.refresh_service();
            }
        });
        every(&self.timers.battery, 120, |a| {
            if a.visible.get() && a.connected.get() {
                a.read_battery();
            }
        });
    }

    fn first_look(self: &Rc<Self>) {
        let ui = self.ui();
        ui.set_version(VERSION.into());
        ui.set_config_path(self.paths.conf.display().to_string().into());
        ui.set_autostart(self.paths.autostart.exists());
        ui.set_close_to_tray(system::close_to_tray(&self.paths));
        ui.set_auto_apply(self.paths.autoapply.exists());
        let mut names: Vec<SharedString> = vec!["Find automatically".into()];
        let mut devices = vec![None];
        for (p, pid) in if self.mock { vec![] } else { hidpp::logitech_nodes() } {
            let tag = if hidpp::is_hidpp_node(&p) { ", HID++" } else { "" };
            names.push(format!("{} (046d:{pid:04x}{tag})", p.display()).into());
            devices.push(Some(p));
        }
        ui.set_devices(model(names));
        *self.devices.borrow_mut() = devices;
        self.mark_dpi_presets();
        self.mark_click_styles();
        self.show_config();
        self.refresh_service();
    }

    // ---------------------------------------------------------------- jobs
    /// Do `work` on the mouse's thread, then `then` here. Jobs with a key are not queued twice (impatient clicks).
    /// Quiet jobs keep their errors to the log file.
    fn run<T: Send + 'static>(
        self: &Rc<Self>,
        key: Option<&'static str>,
        quiet: bool,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        then: impl FnOnce(&Rc<Self>, T) + Send + 'static,
    ) {
        self.queue(&self.jobs, key, quiet, work, then);
    }

    fn queue<T: Send + 'static>(
        &self,
        to: &Sender<Job>,
        key: Option<&'static str>,
        quiet: bool,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        then: impl FnOnce(&Rc<Self>, T) + Send + 'static,
    ) {
        if key.is_some_and(|k| !self.busy.borrow_mut().insert(k)) {
            return;
        }
        let work =
            Box::new(move |c: &mut Connection| work(c).map(|v| Box::new(move |a: &Rc<Self>| then(a, v)) as Then));
        if to.send(Job { work, key, quiet }).is_ok() {
            self.waiting.set(self.waiting.get() + 1);
        }
    }

    /// Like [`run`](Self::run), for things that need the mouse.
    fn with_mouse<T: Send + 'static>(
        self: &Rc<Self>,
        key: Option<&'static str>,
        quiet: bool,
        work: impl FnOnce(&Mouse) -> Result<T> + Send + 'static,
        then: impl FnOnce(&Rc<Self>, T) + Send + 'static,
    ) {
        if !self.connected.get() {
            self.say_error("Not connected");
            if self.ui().get_link() != Link::Searching {
                self.show_link(Link::Missing);
            }
            return;
        }
        self.run(key, quiet, move |c| work(c.mouse()?), then);
    }

    /// Handle everything that arrived from the other threads.
    pub fn drain(self: &Rc<Self>) {
        loop {
            let Ok(m) = self.messages.borrow().try_recv() else { break };
            match m {
                Message::Done { result, key, quiet } => {
                    self.waiting.set(self.waiting.get().saturating_sub(1));
                    if let Some(k) = key {
                        self.busy.borrow_mut().remove(k);
                    }
                    match result {
                        Ok(then) => then(self),
                        Err(e) => self.failed(e, quiet),
                    }
                }
                Message::Trace(l) => self.add_line(format!("   {l}")),
                Message::Warning(w) => self.say_error(&w),
                Message::Tray(c) => self.tray_command(c),
                Message::Show => self.show_window(),
            }
        }
    }

    fn failed(self: &Rc<Self>, e: Error, quiet: bool) {
        if e.kind == Kind::Gone && self.connected.get() {
            self.say("The receiver went away (sleep/replug?) - reconnecting…");
            return self.connect_mouse(false);
        }
        if quiet {
            // a mouse that is still asleep is looked for every few seconds: not worth a line each time
            if !matches!(e.kind, Kind::NotFound | Kind::Busy) {
                log::info(&e.msg);
            }
            return;
        }
        self.say_error(&e.msg);
        if self.connected.get() {
            self.toast(friendly(&e), Mood::Bad);
            // show what the mouse really uses, not the change that failed
            self.show_dpi();
            self.show_clicks();
        } else if !self.busy.borrow().contains("connect") {
            self.show_link(Link::Missing);
        }
    }

    // ---------------------------------------------------------------- texts
    /// Technical log (Advanced > Activity log, and gui.log). What the user should notice goes through toast().
    fn say(&self, msg: &str) {
        log::info(msg);
        self.add_line(format!("• {msg}"));
    }

    fn say_error(&self, msg: &str) {
        log::error(msg);
        self.add_line(format!("✖ {msg}"));
    }

    fn add_line(&self, line: String) {
        let mut l = self.lines.borrow_mut();
        l.push_back(line);
        if l.len() > LOG_LINES {
            l.pop_front();
        }
        drop(l);
        self.show_log(false);
    }

    pub fn log_text(&self) -> String {
        self.lines.borrow().iter().cloned().collect::<Vec<_>>().join("\n")
    }

    /// Only while the log is on screen: laying out a long text for nobody is a waste.
    fn show_log(&self, now: bool) {
        let ui = self.ui();
        if now || (self.visible.get() && ui.get_page() == 4 && ui.get_tab() == 4) {
            ui.set_log(self.log_text().into());
        }
    }

    fn toast(self: &Rc<Self>, msg: &str, mood: Mood) {
        let mark = match mood {
            Mood::Ok => "✓  ",
            Mood::Bad => "!  ",
            Mood::Warn => "",
        };
        self.ui().set_toast(format!("{mark}{msg}").into());
        self.ui().set_toast_mood(mood);
        let time = Duration::from_millis(if mood == Mood::Ok { 4000 } else { 9000 });
        self.timers.toast.start(TimerMode::SingleShot, time, self.on(|a| a.ui().set_toast("".into())));
    }

    /// Tell what a change did, in the log and to the user.
    fn report<T>(self: &Rc<Self>, c: &Changed<T>, what: &str, done: &str) {
        if c.wrote_onboard {
            self.say(&format!("Wrote {what} into the onboard profile (stays after sleep; pointer keeps working)."));
        }
        if c.switched_to_host {
            self.say(&format!("Switched the mouse to host mode so {what} can be changed. {HOST_MODE_NOTE}"));
        }
        self.say(done);
        if c.switched_to_host {
            self.toast("Changed, but your mouse may forget it when it sleeps", Mood::Warn);
        } else {
            self.toast("Saved to your mouse", Mood::Ok);
        }
    }

    // ---------------------------------------------------------------- connection
    fn show_link(&self, link: Link) {
        let ui = self.ui();
        ui.set_link(link);
        if link != Link::Ok {
            ui.set_battery("".into());
            *self.battery.borrow_mut() = None;
        }
        if link == Link::Missing {
            ui.set_mouse_name("Your mouse".into());
            ui.set_toast("".into());
        }
        self.update_tray();
    }

    /// Not connected (mouse asleep at sign-in?): keep looking instead of waiting for a click.
    fn reconnect_quietly(self: &Rc<Self>) {
        if !self.connected.get() && self.busy.borrow().is_empty() && !self.mock && !hidpp::hidpp_nodes().is_empty() {
            self.connect_mouse(true);
        }
    }

    pub fn connect_mouse(self: &Rc<Self>, quiet: bool) {
        let device = self.devices.borrow().get(self.ui().get_device() as usize).cloned().flatten();
        self.connected.set(false);
        if !quiet {
            self.show_link(Link::Searching);
        }
        self.run(
            Some("connect"),
            quiet,
            move |c| {
                c.mouse = None;
                let m = (c.open)(device)?;
                let name = m.name().unwrap_or("PRO X2 SUPERSTRIKE".into());
                let info = (name, m.dev.path.clone(), m.idx, m.hits);
                c.mouse = Some(m);
                Ok(info)
            },
            |a, (name, path, idx, hits)| {
                a.connected.set(true);
                let link =
                    if idx == hidpp::DIRECT { "wired / direct".into() } else { format!("wireless, slot {idx}") };
                let short = name.replace(" SUPERSTRIKE", "").replace(" Superstrike", "");
                a.ui().set_mouse_name(short.into());
                a.ui().set_device_line(format!("{path}  ·  {link}  ·  HITS feature index 0x{hits:02x}").into());
                a.show_link(Link::Ok);
                a.say(&format!("Connected to {name} on {path}"));
                a.read_all();
            },
        );
    }

    pub fn read_all(self: &Rc<Self>) {
        self.read_clicks();
        self.read_dpi();
        self.read_rate();
        self.read_battery();
    }

    fn read_battery(self: &Rc<Self>) {
        self.with_mouse(
            Some("battery"),
            true,
            |m| m.battery(),
            |a, b| {
                let text = b.as_ref().map_or(String::new(), |b| {
                    let level = b.percent.map_or(b.level.to_string(), |p| format!("{p}%"));
                    format!("Battery {level}{}", if b.charging { " · charging" } else { "" })
                });
                a.ui().set_battery(text.into());
                a.ui().set_battery_low(b.as_ref().is_some_and(|b| b.low && !b.charging));
                *a.battery.borrow_mut() = b;
                a.update_tray();
            },
        );
    }

    // ---------------------------------------------------------------- pointer speed
    /// The slider moved. While it is held only the number changes: the pointer would jump under the user's hand.
    fn dpi_moved(self: &Rc<Self>, step: i32) {
        let ui = self.ui();
        ui.set_dpi_x(step * 50);
        if ui.get_dpi_same() {
            ui.set_dpi_y(step * 50);
        }
        ui.set_dpi_text((step * 50).to_string().into());
        if !ui.get_dpi_dragging() {
            self.timers.dpi.start(TimerMode::SingleShot, Duration::from_millis(500), self.on(|a| a.apply_dpi()));
        }
    }

    fn dpi_released(self: &Rc<Self>) {
        self.dpi_edited();
    }

    /// Apply the number boxes if they differ from what the mouse uses.
    fn dpi_edited(self: &Rc<Self>) {
        let Some(d) = self.dpi.borrow().clone() else { return };
        let ui = self.ui();
        let x = nearest_dpi(&d.xs, ui.get_dpi_x() as u32);
        let y = d.ys.as_ref().map(|ys| if ui.get_dpi_same() { x } else { nearest_dpi(ys, ui.get_dpi_y() as u32) });
        if (x, y) != (d.x, d.y) {
            self.apply_dpi();
        } else {
            self.show_dpi();
        }
    }

    pub fn dpi_preset(self: &Rc<Self>, dpi: i32) {
        let ui = self.ui();
        ui.set_dpi_same(true);
        ui.set_dpi_x(dpi);
        ui.set_dpi_y(dpi);
        self.apply_dpi();
    }

    fn via(&self) -> Via {
        if self.ui().get_store_onboard() { Via::Auto } else { Via::Live }
    }

    pub fn apply_dpi(self: &Rc<Self>) {
        self.timers.dpi.stop();
        let Some(d) = self.dpi.borrow().clone() else {
            self.say_error("DPI not available on this device");
            return self.toast("Your mouse isn't ready yet. Give it a wiggle and try again.", Mood::Bad);
        };
        let ui = self.ui();
        let x = nearest_dpi(&d.xs, ui.get_dpi_x() as u32);
        let y = d.ys.as_ref().map(|ys| if ui.get_dpi_same() { x } else { nearest_dpi(ys, ui.get_dpi_y() as u32) });
        let lod = d.lod.map(|_| ui.get_lod() as u8);
        let via = self.via();
        self.with_mouse(
            None,
            false,
            move |m| m.set_dpi(x, y, lod, via),
            move |a, c| {
                let both = y.filter(|&y| y != x).map_or(String::new(), |y| format!(" / {y}"));
                a.report(&c, "DPI", &format!("DPI set to {x}{both}"));
                a.read_dpi();
                a.autosave(&[Part::Dpi]);
            },
        );
    }

    pub fn read_dpi(self: &Rc<Self>) {
        self.with_mouse(
            None,
            false,
            |m| Ok((m.dpi()?, m.mode()?)),
            |a, (dpi, mode)| {
                a.show_mode(mode);
                if dpi.is_some() {
                    a.say(&DpiInfo::describe(dpi.as_ref()));
                }
                *a.dpi.borrow_mut() = dpi;
                a.show_dpi();
                a.update_tray();
            },
        );
    }

    fn show_dpi(&self) {
        let ui = self.ui();
        // the user is already changing it again
        if self.timers.dpi.running() || ui.get_dpi_dragging() {
            return;
        }
        let dpi = self.dpi.borrow();
        let Some(d) = dpi.as_ref() else { return ui.set_dpi_text("–".into()) };
        let last = |l: &[u16]| i32::from(l[l.len() - 1]);
        ui.set_dpi_min(d.xs[0].into());
        ui.set_dpi_max(last(&d.xs));
        ui.set_dpi_step(d.xs.get(1).map_or(50, |b| i32::from(*b) - i32::from(d.xs[0])));
        ui.set_dpi_x(d.x.into());
        ui.set_dpi_y(d.y.unwrap_or(d.x).into());
        ui.set_dpi_same(d.y.is_none_or(|y| y == d.x));
        ui.set_has_y(d.ys.is_some());
        ui.set_has_lod(d.lod.is_some());
        if let Some(l) = d.lod {
            ui.set_lod(l.into());
        }
        let y = d.y.filter(|&y| y != d.x).map_or(String::new(), |y| format!(" × {y}"));
        ui.set_dpi_text(format!("{}{y}", d.x).into());
        ui.set_dpi_range(
            format!("allowed {}–{} ({} steps) via HID++ 0x{:04X}", d.xs[0], last(&d.xs), d.xs.len(), d.feature)
                .into(),
        );
        drop(dpi);
        self.mark_dpi_presets();
    }

    fn mark_dpi_presets(&self) {
        let dpi = self.dpi.borrow();
        let choice = |&n: &u16| Choice {
            label: n.to_string().into(),
            hint: format!("{n} DPI").into(),
            value: n.into(),
            checked: dpi.as_ref().is_some_and(|d| d.x == n && d.y.is_none_or(|y| y == n)),
            enabled: dpi.as_ref().is_none_or(|d| (d.xs[0]..=d.xs[d.xs.len() - 1]).contains(&n)),
        };
        self.ui().set_dpi_presets(model(DPI_PRESETS.iter().map(choice).collect()));
    }

    // ---------------------------------------------------------------- click feel
    fn set_clicks(&self, left: Clicks, right: Clicks) {
        self.ui().set_left(left);
        self.ui().set_right(right);
        self.mark_click_styles();
    }

    fn mark_click_styles(&self) {
        let ui = self.ui();
        let (l, r) = (ui.get_left(), ui.get_right());
        let styles = CLICK_STYLES.iter().enumerate().map(|(i, (name, hint, c))| Choice {
            label: (*name).into(),
            hint: (*hint).into(),
            value: i as i32,
            checked: l == r && l == *c,
            enabled: true,
        });
        ui.set_click_styles(model(styles.collect()));
    }

    /// A click slider moved: write it once the user pauses.
    pub fn clicks_changed(self: &Rc<Self>, c: Clicks) {
        let ui = self.ui();
        let (left, right) = if ui.get_linked() {
            (c.clone(), c)
        } else if ui.get_side() == 0 {
            (c, ui.get_right())
        } else {
            (ui.get_left(), c)
        };
        self.set_clicks(left, right);
        self.wait_for_clicks();
    }

    fn wait_for_clicks(self: &Rc<Self>) {
        let done = self.on(|a| {
            if a.ui().get_click_dragging() {
                a.wait_for_clicks();
            } else if a.connected.get() {
                a.apply_clicks();
            }
        });
        self.timers.clicks.start(TimerMode::SingleShot, Duration::from_millis(450), done);
    }

    fn linked_clicked(self: &Rc<Self>, on: bool) {
        let ui = self.ui();
        ui.set_linked(on);
        ui.set_side(0);
        if on && ui.get_left() != ui.get_right() {
            self.set_clicks(ui.get_left(), ui.get_left());
            self.apply_clicks();
        }
    }

    pub fn apply_clicks(self: &Rc<Self>) {
        self.timers.clicks.stop();
        let both = [self.ui().get_left(), self.ui().get_right()];
        let work = move |m: &Mouse| {
            for (btn, c) in (0u8..).zip(both) {
                m.set_button(btn, Some(act_to_raw(c.act as u8)), Some(hap_to_raw(c.hap as u8)), Some(c.rt as u8))?;
            }
            Ok(())
        };
        self.with_mouse(None, false, work, |a, ()| {
            a.say("Saved click settings to the mouse");
            a.toast("Saved to your mouse", Mood::Ok);
            a.read_clicks();
            a.autosave(&[Part::Left, Part::Right]);
        });
    }

    fn read_clicks(self: &Rc<Self>) {
        self.with_mouse(
            None,
            false,
            |m| Ok(([m.read_button(0)?, m.read_button(1)?], m.hits_info()?)),
            |a, c: Clicked| {
                let raw = |i: usize| hex(&[i as u8, c.0[i].act, c.0[i].x, c.0[i].hap]);
                a.say(&format!("Read HITS: left {} / right {}  (getInfo {})", raw(0), raw(1), hex(&c.1)));
                a.ui().set_raw_line(format!("left {}   right {}", raw(0), raw(1)).into());
                *a.clicks.borrow_mut() = Some(c);
                a.show_clicks();
            },
        );
    }

    fn show_clicks(&self) {
        let ui = self.ui();
        if self.timers.clicks.running() || ui.get_click_dragging() {
            return; // the user is already changing it again
        }
        let Some(([l, r], info)) = *self.clicks.borrow() else { return };
        // two equal buttons are only "linked" if the user did not just separate them
        if l != r {
            ui.set_linked(false);
        }
        self.set_clicks(plain(l), plain(r));
        ui.set_raw_act_max(if info[2] == 0 { 0x28 } else { info[2].into() });
        ui.set_raw_act(l.act.into());
        ui.set_raw_hap(l.hap.into());
    }

    fn write_raw(self: &Rc<Self>) {
        let ui = self.ui();
        let (act, hap) = (ui.get_raw_act() as u8, ui.get_raw_hap() as u8);
        let (buttons, which): (&'static [u8], _) = match ui.get_raw_button() {
            1 => (&[0], "left"),
            2 => (&[1], "right"),
            _ => (&[0, 1], "both"),
        };
        let work = move |m: &Mouse| {
            check_raw("actuation", act, m.hits_info()?[2])?;
            check_raw("haptics", hap, HAP_RAW_MAX)?;
            for &b in buttons {
                m.set_button(b, Some(act), Some(hap), None)?;
            }
            Ok(())
        };
        self.with_mouse(None, false, work, move |a, ()| {
            a.say(&format!("Wrote raw actuation 0x{act:02x} / haptics 0x{hap:02x} to {which}"));
            a.toast("Saved to your mouse", Mood::Ok);
            a.read_clicks();
            a.autosave(&[Part::Left, Part::Right]);
        });
    }

    // ---------------------------------------------------------------- responsiveness
    fn read_rate(self: &Rc<Self>) {
        self.with_mouse(
            None,
            false,
            |m| m.rate(),
            |a, rate| {
                if rate.is_some() {
                    a.say(&RateInfo::describe(rate.as_ref()));
                }
                *a.rate.borrow_mut() = rate;
                a.show_rate();
                a.update_snap();
                a.update_tray();
            },
        );
    }

    fn show_rate(&self) {
        let ui = self.ui();
        let rate = self.rate.borrow();
        let Some(r) = rate.as_ref() else {
            ui.set_rate_text("–".into());
            ui.set_rate_hint("Your mouse doesn't let this be changed.".into());
            return ui.set_rates(model(vec![]));
        };
        ui.set_rate_text(r.hz.map_or("–".into(), |h| format!("{h} Hz")).into());
        ui.set_rate_hint(r.hz.map_or("", rate_hint).into());
        let list = r.supported.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        let link = if r.wired { "wired" } else { "wireless" };
        ui.set_rate_info(format!("{link} link · supported: {list} Hz · HID++ 0x{:04X}", r.feature).into());
        let choice = |&hz: &u32| Choice {
            label: hz.to_string().into(),
            hint: format!("{hz} times per second").into(),
            value: hz as i32,
            checked: r.hz == Some(hz),
            enabled: true,
        };
        ui.set_rates(model(r.supported.iter().map(choice).collect()));
    }

    fn update_snap(&self) {
        let want = self.ui().get_custom_rate() as u32;
        let snap = self.rate.borrow().as_ref().and_then(|r| snap_rate(&r.supported, want).ok());
        let text = match snap {
            None => String::new(),
            Some((hz, _, _)) if hz == want => format!("{want} Hz is a supported rate ✔"),
            Some((hz, lo, hi)) => {
                let near: Vec<_> = [lo, hi].into_iter().flatten().map(|r| r.to_string()).collect();
                format!("snapped {want} → {hz} Hz   (supported neighbours: {})", near.join(" / "))
            }
        };
        self.ui().set_snap_text(text.into());
    }

    pub fn apply_rate(self: &Rc<Self>, want: u32) {
        let snap = self.rate.borrow().as_ref().and_then(|r| snap_rate(&r.supported, want).ok());
        let Some((hz, _, _)) = snap else {
            self.say_error("Polling rate not available on this device");
            return self.toast("Your mouse isn't ready yet. Give it a wiggle and try again.", Mood::Bad);
        };
        if hz != want {
            self.say(&format!("{want} Hz isn't a hardware rate → using {hz} Hz"));
        }
        let via = self.via();
        self.with_mouse(
            None,
            false,
            move |m| m.set_rate(hz, via),
            move |a, c| {
                a.report(&c, "the polling rate", &format!("Polling rate set to {hz} Hz"));
                a.read_rate();
                a.read_dpi();
                a.autosave(&[Part::PollingRate]);
            },
        );
    }

    // ---------------------------------------------------------------- profile mode, feature list
    fn show_mode(&self, mode: Option<Mode>) {
        let ui = self.ui();
        ui.set_mode_text(format!("mode: {}", mode.map_or("not supported".into(), |m| m.to_string())).into());
        ui.set_can_host(mode == Some(Mode::Onboard));
        ui.set_can_onboard(mode == Some(Mode::Host));
    }

    fn set_mode(self: &Rc<Self>, mode: Mode) {
        self.with_mouse(
            None,
            false,
            move |m| m.set_mode(mode),
            |a, m| {
                a.show_mode(m);
                let name = m.map_or("not supported".into(), |m| m.to_string());
                let note = if m == Some(Mode::Host) { format!(" Warning: {HOST_MODE_NOTE}") } else { String::new() };
                a.say(&format!("Profile mode is now: {name}.{note}"));
                a.read_all();
            },
        );
    }

    fn read_features(self: &Rc<Self>) {
        self.with_mouse(
            Some("features"),
            false,
            |m| m.features(),
            |a, rows| {
                a.say(&format!("Feature table: {} features", rows.len()));
                let row = |f: &superstrike_control::mouse::FeatureRow| {
                    let flags: Vec<_> = [(0x80, "obsolete"), (0x40, "hidden"), (0x20, "internal")]
                        .iter()
                        .filter(|(bit, _)| f.flags & bit != 0)
                        .map(|(_, n)| *n)
                        .collect();
                    let flags = if flags.is_empty() { "-".into() } else { flags.join(", ") };
                    Feature {
                        index: format!("0x{:02x}", f.index).into(),
                        id: format!("0x{:04X}", f.id).into(),
                        name: feature_name(f.id).into(),
                        info: format!("{flags} / v{}", f.version).into(),
                        ours: f.id == ANALOG_FEATURE_ID,
                    }
                };
                a.ui().set_features(model(rows.iter().map(row).collect()));
            },
        );
    }

    fn set_trace(self: &Rc<Self>, on: bool) {
        let post = self.post.clone();
        hidpp::set_trace(on.then(|| Arc::new(move |l: &str| post.send(Message::Trace(l.into()))) as _));
        self.ui().set_trace(on);
        self.say(if on {
            "Raw HID++ frame logging ON - reproduce the problem, then press Copy log"
        } else {
            "Raw HID++ frame logging off"
        });
    }

    // ---------------------------------------------------------------- saved settings
    fn show_config(&self) {
        let text = fs::read_to_string(&self.paths.conf);
        let none = "(no saved config yet. Set things up, then press Save.)";
        self.ui().set_config_text(text.unwrap_or(none.into()).into());
    }

    pub fn save_config(self: &Rc<Self>) {
        let path = self.paths.conf.clone();
        self.with_mouse(
            None,
            false,
            move |m| Config::save(m, &path, None),
            |a, _| {
                a.say(&format!("Saved config -> {}", a.paths.conf.display()));
                a.toast("Settings saved", Mood::Ok);
                a.show_config();
            },
        );
    }

    pub fn restore(self: &Rc<Self>) {
        let path = self.paths.conf.clone();
        let work = move |m: &Mouse| {
            if !path.exists() {
                return Err(Error::other("no saved config yet: press Save first"));
            }
            let cfg = Config::load(&path).ok_or_else(|| {
                Error::other(format!("{} is not a valid settings file: press Save to write it again", path.display()))
            })?;
            cfg.apply(m)?;
            Ok(cfg)
        };
        self.with_mouse(Some("apply"), false, work, |a, cfg| {
            a.say(&format!("Applied saved config: {}", cfg.to_line()));
            a.toast("Your settings are back", Mood::Ok);
            a.read_all();
        });
    }

    /// The saved settings are what comes back at sign-in / wake-up, so keep them in step with what the user sets.
    /// Only the part that was just changed: the rest of the mouse may be on fallback values at this moment.
    fn autosave(self: &Rc<Self>, changed: &'static [Part]) {
        if !(self.ui().get_keep() || self.ui().get_auto_apply()) {
            return;
        }
        let path = self.paths.conf.clone();
        self.with_mouse(
            None,
            false,
            move |m| Config::save(m, &path, Some(changed)),
            move |a, _| {
                let names: Vec<_> = changed.iter().map(|p| p.name()).collect();
                log::info(&format!("auto-saved config ({})", names.join(", ")));
                a.show_config();
            },
        );
    }

    // ---------------------------------------------------------------- remembering
    fn sync_remember(&self) {
        let ui = self.ui();
        ui.set_remember(ui.get_auto_apply() && ui.get_keep());
    }

    fn set_auto_apply(self: &Rc<Self>, on: bool) {
        let f = &self.paths.autoapply;
        let r = if on {
            fs::create_dir_all(f.parent().unwrap_or(f)).and_then(|()| fs::write(f, "enabled by superstrike-gui\n"))
        } else if f.exists() {
            fs::remove_file(f)
        } else {
            Ok(())
        };
        match r {
            Ok(()) => self.say(&format!("Auto-apply {}", if on { "enabled" } else { "disabled" })),
            Err(e) => {
                self.say_error(&format!("Could not change auto-apply: {e}"));
                self.toast("Couldn't change that. See Advanced → Activity log for details.", Mood::Bad);
            }
        }
        self.ui().set_auto_apply(f.exists());
        self.sync_remember();
        // packages install the sign-in service switched off
        let (ctl, verb) = (self.systemctl.clone(), if on { "enable" } else { "disable" });
        let work = move |_: &mut Connection| {
            let (ok, out) = ctl(&[verb, APPLY_UNIT]);
            if ok { Ok(()) } else { Err(Error::other(format!("could not {verb} {APPLY_UNIT}: {out}"))) }
        };
        self.queue(&self.side_jobs, None, true, work, |_, ()| {});
    }

    fn set_keep(self: &Rc<Self>, on: bool) {
        if on && !self.paths.conf.exists() {
            if !self.connected.get() {
                self.say_error("No saved config and no mouse to read one from");
                self.toast("Connect your mouse first", Mood::Bad);
                self.ui().set_keep(false);
                return self.sync_remember();
            }
            self.say("No saved config yet - saving the mouse's current settings first");
            let path = self.paths.conf.clone();
            return self.with_mouse(
                None,
                false,
                move |m| Config::save(m, &path, None),
                |a, _| {
                    a.show_config();
                    a.switch_service(true);
                },
            );
        }
        self.switch_service(on);
    }

    fn switch_service(self: &Rc<Self>, on: bool) {
        self.ui().set_keep(on); // at once; corrected below if it did not work
        self.sync_remember();
        self.toggles.set(self.toggles.get() + 1);
        let (ctl, paths, turn) = (self.systemctl.clone(), self.paths.clone(), self.toggles.get());
        let verb = if on { "enable" } else { "disable" };
        let work = move |_: &mut Connection| {
            let result = ctl(&[verb, "--now", WATCH_UNIT]);
            Ok((result, system::service(&ctl, &paths)))
        };
        self.queue(&self.side_jobs, None, false, work, move |a, ((ok, out), service)| {
            if ok {
                a.say(if on {
                    "Keep settings after sleep: ON - the background service re-applies your saved config on wake/reconnect/resume"
                } else {
                    "Keep settings after sleep: off"
                });
            } else {
                a.say_error(&format!("Could not {verb} {WATCH_UNIT}: {out}"));
                a.toast("Couldn't change that. See Advanced → Activity log for details.", Mood::Bad);
            }
            a.show_service(service, turn);
        });
    }

    pub fn refresh_service(self: &Rc<Self>) {
        let (ctl, paths, turn) = (self.systemctl.clone(), self.paths.clone(), self.toggles.get());
        self.queue(
            &self.side_jobs,
            Some("service"),
            true,
            move |_| Ok(system::service(&ctl, &paths)),
            move |a, s| {
                a.show_service(s, turn);
            },
        );
    }

    fn show_service(&self, s: Service, turn: u32) {
        if turn != self.toggles.get() {
            return; // asked before the user flipped the switch again
        }
        self.ui().set_service_text(s.text.into());
        self.ui().set_keep(s.enabled);
        self.sync_remember();
    }

    fn set_autostart(self: &Rc<Self>, on: bool) {
        match system::set_autostart(&self.paths, on) {
            Ok(()) if on => {
                self.say(&format!("Start in the tray at sign-in: on ({})", self.paths.autostart.display()))
            }
            Ok(()) => self.say("Start in the tray at sign-in: off"),
            Err(e) => {
                self.say_error(&format!("Could not change the sign-in entry: {e}"));
                self.toast("Couldn't change that. See Advanced → Activity log for details.", Mood::Bad);
            }
        }
        self.ui().set_autostart(self.paths.autostart.exists());
    }

    // ---------------------------------------------------------------- tray and window
    pub fn tray_status(&self) -> Status {
        let (dpi, rate) = (self.dpi.borrow(), self.rate.borrow());
        let (dpi, rate) = (dpi.as_ref().filter(|_| self.connected.get()), rate.as_ref());
        let mut parts = Vec::new();
        if self.connected.get() {
            parts.extend(dpi.map(|d| format!("{} DPI", d.x)));
            parts.extend(rate.and_then(|r| r.hz).map(|h| format!("{h} Hz")));
            parts.extend(self.battery.borrow().as_ref().and_then(|b| b.percent).map(|p| format!("Battery {p}%")));
            if parts.is_empty() {
                parts.push("Connected".into());
            }
        } else {
            parts.push("Not connected".into());
        }
        Status {
            text: parts.join(" · "),
            dpi: dpi.map(|d| d.x),
            rate: rate.filter(|_| self.connected.get()).and_then(|r| r.hz),
            rates: rate.map_or(vec![], |r| r.supported.clone()),
        }
    }

    fn update_tray(&self) {
        self.tray.update(&self.tray_status());
    }

    pub fn tray_command(self: &Rc<Self>, c: Command) {
        match c {
            Command::Toggle if self.visible.get() => self.hide_window(),
            Command::Toggle | Command::Open => self.show_window(),
            Command::Dpi(_) | Command::Rate(_) | Command::Restore if !self.connected.get() => {
                self.say_error("Not connected");
                self.connect_mouse(false);
            }
            Command::Dpi(d) => self.dpi_preset(d.into()),
            Command::Rate(r) => self.apply_rate(r),
            Command::Restore => self.restore(),
            Command::Quit => self.quit(),
            Command::Online => self.update_tray(),
        }
    }

    pub fn tray_visible(&self) -> bool {
        self.tray.visible()
    }

    pub fn show_window(self: &Rc<Self>) {
        if self.visible.get() {
            // Wayland has no "bring to front" for a window that is already open; opening it again does that
            let _ = self.win.hide();
        } else {
            self.refresh_service();
            if self.connected.get() {
                self.read_all(); // the background service may have changed things while we were hidden
            }
        }
        self.visible.set(true);
        self.win.window().set_minimized(false);
        if let Err(e) = self.win.show() {
            self.say_error(&format!("Could not open the window: {e}"));
        }
        self.show_log(false);
    }

    fn hide_window(&self) {
        self.visible.set(false);
        let _ = self.win.hide();
    }

    /// The window's close button.
    pub fn close(&self) {
        if !self.ui().get_close_to_tray() || !self.tray.visible() {
            return self.quit();
        }
        self.hide_window();
        if !self.tray_hint_shown.replace(true) && !self.mock {
            let text = "Still running here. Right-click the icon for quick settings, or to quit.";
            system::notify("SUPERSTRIKE Control", text);
        }
    }

    pub fn quit(&self) {
        self.quitting.set(true);
        self.hide_window();
        self.tray.close();
        let _ = slint::quit_event_loop();
    }
}

fn friendly(e: &Error) -> &'static str {
    match e.kind {
        Kind::NoReply | Kind::Gone | Kind::NotFound => "Your mouse didn't answer. Give it a wiggle and try again.",
        Kind::Busy | Kind::Refused(8) => "Another app is using your mouse. Wait a moment and try again.",
        _ if e.msg.contains("no saved config") => "There are no saved settings yet.",
        _ => "That didn't work. See Advanced → Activity log for details.",
    }
}

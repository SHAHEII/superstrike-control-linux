//! Background service: simulated sleep / wake must bring the saved settings back.
use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use superstrike_control::config::Config;
use superstrike_control::hidpp::{Error, Kind, Result, device_lock, is_reconnect_notification};
use superstrike_control::mock::*;
use superstrike_control::mouse::{Mouse, Via, parse_ext_profile};
use superstrike_control::paths::Paths;
use superstrike_control::watch::{Pending, Watcher, World};

struct Fake {
    mock: MockMouse,
    plugged: Cell<bool>,
    reachable: Cell<bool>,
    clocks: Cell<(f64, f64)>,
    log: RefCell<Vec<String>>,
}

impl World for Fake {
    fn nodes(&self) -> Vec<PathBuf> {
        if self.plugged.get() { vec!["/dev/hidraw4".into()] } else { vec![] }
    }
    fn listen(&self, _: &Path) -> std::io::Result<OwnedFd> {
        Ok(self.mock.listen())
    }
    fn open_mouse(&self) -> Result<Mouse> {
        if self.reachable.get() { Ok(self.mock.open()) } else { Err(Error::new(Kind::NotFound, "no device")) }
    }
    fn clocks(&self) -> (f64, f64) {
        self.clocks.get()
    }
    fn log(&self, msg: &str) {
        self.log.borrow_mut().push(msg.into());
    }
}

struct Env {
    w: Watcher<Rc<Fake>>,
    fake: Rc<Fake>,
    mock: MockMouse,
    _dir: tempfile::TempDir,
}

/// The user set 1600 DPI / 8000 Hz / click settings and saved them.
fn env_via(via: Via) -> Env {
    let mock = MockMouse::default();
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_dir(dir.path());
    let m = mock.open();
    m.set_dpi(1600, Some(1600), Some(2), via).unwrap();
    m.set_rate(8000, via).unwrap();
    m.set_button(0, Some(0x08), Some(0), Some(1)).unwrap();
    Config::save(&m, &paths.conf, None).unwrap();
    let fake = Rc::new(Fake {
        mock: mock.clone(),
        plugged: Cell::new(true),
        reachable: Cell::new(true),
        clocks: Cell::new((100.0, 100.0)),
        log: RefCell::default(),
    });
    let mut w = Watcher::new(fake.clone(), paths, None);
    w.settle = Duration::from_millis(50);
    w.rescan();
    Env { w, fake, mock, _dir: dir }
}

fn env() -> Env {
    let mut e = env_via(Via::Auto);
    e.w.pending = None;
    e
}

impl Env {
    fn run_until(&mut self, cond: impl Fn(&Self) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(4);
        while Instant::now() < end && !cond(self) {
            self.w.step(Duration::from_millis(50));
        }
        cond(self)
    }
    fn dpi(&self) -> u16 {
        self.mock.look().dpi.0
    }
    fn logged(&self, s: &str) -> bool {
        self.fake.log.borrow().iter().any(|l| l.contains(s))
    }
    fn due_now(&mut self) {
        self.w.pending.as_mut().expect("something scheduled").due = Instant::now();
    }
    fn reason(&self) -> String {
        self.w.pending.as_ref().map(|p| p.reason.clone()).unwrap_or_default()
    }
}

#[test]
fn applies_when_the_receiver_is_there_at_start() {
    let mut e = env_via(Via::Auto);
    assert!(e.reason().contains("appeared"));
    e.mock.fw().dpi = (800, 800, 2);
    e.due_now();
    assert!(e.run_until(|e| e.dpi() == 1600));
    assert_eq!((e.mock.look().mode, e.mock.look().rate_idx), (1, 6));
}

fn reconnect(how: Wake) {
    let mut e = env();
    e.w.status_feature = Some(e.mock.look().feature_index(0x1D4B));
    e.mock.fw().sleep_and_wake(how);
    assert_eq!((e.dpi(), e.mock.look().clicks[0][0]), (1600, 0x14)); // DPI is in the profile, click feel is not
    assert!(e.run_until(|e| e.w.applies >= 1));
    assert_eq!((e.mock.look().mode, e.dpi(), e.mock.look().rate_idx, e.mock.look().clicks[0][0]), (1, 1600, 6, 0x08));
    assert!(e.logged("mouse reconnected"));
    let status: serde_json::Value = serde_json::from_slice(&std::fs::read(&e.w.paths.watch_status).unwrap()).unwrap();
    assert_eq!(status["state"], "ok");
    assert!(status["last_apply"]["reason"].as_str().unwrap().contains("reconnected"));
}

#[test]
fn reconnect_hidpp2_notification() {
    reconnect(Wake::Status);
}

#[test]
fn reconnect_receiver_notification() {
    reconnect(Wake::Connection);
}

#[test]
fn learns_the_status_feature() {
    let mut e = env();
    assert!(e.w.apply_now("test"));
    assert_eq!(e.w.status_feature, Some(e.mock.look().feature_index(0x1D4B)));
}

#[test]
fn receiver_unplugged_and_back() {
    let mut e = env();
    e.fake.plugged.set(false);
    e.w.rescan();
    assert!(e.w.listeners.is_empty());
    e.fake.plugged.set(true);
    e.mock.fw().dpi = (800, 800, 2);
    e.w.rescan();
    assert_eq!(e.w.listeners.len(), 1);
    e.due_now();
    assert!(e.run_until(|e| e.dpi() == 1600));
}

#[test]
fn end_of_file_drops_the_node() {
    let mut e = env();
    e.fake.plugged.set(false);
    e.mock.fw().unplug_listeners();
    assert!(e.run_until(|e| e.w.listeners.is_empty()));
    assert!(e.logged("EOF"));
}

#[test]
fn resume_from_suspend() {
    let mut e = env();
    e.mock.fw().dpi = (800, 800, 2);
    e.fake.clocks.set((101.0, 701.0)); // 10 minutes suspended
    e.w.step(Duration::ZERO);
    assert!(e.reason().contains("resumed"));
    e.due_now();
    assert!(e.run_until(|e| e.dpi() == 1600));
}

#[test]
fn check_finds_drift_and_only_drift() {
    let mut e = env();
    e.w.verify();
    assert!(e.w.pending.is_none());
    e.mock.fw().dpi = (800, 800, 2);
    e.w.verify();
    assert!(e.reason().contains("dpi drifted"), "{}", e.reason());
    e.w.pending = None;
    e.mock.fw().dpi = (1600, 1600, 2);
    e.mock.fw().clicks[0] = [0x14, 0x09, 0x08];
    e.w.verify();
    assert!(e.reason().contains("left"));
}

#[test]
fn periodic_check_runs_by_itself() {
    let mut e = env();
    e.w.verify_every = Some(Duration::from_millis(100));
    e.w.step(Duration::from_millis(10));
    e.mock.fw().dpi = (800, 800, 2);
    assert!(e.run_until(|e| e.dpi() == 1600));
}

#[test]
fn host_only_settings_become_a_profile_write() {
    let mut e = env_via(Via::Host);
    assert_eq!((e.mock.look().mode, e.dpi()), (2, 1600));
    e.mock.fw().sleep_and_wake(Wake::Silent);
    assert_eq!((e.dpi(), e.mock.look().rate_idx, e.mock.look().mode), (800, 3, 1));
    e.due_now();
    assert!(e.run_until(|e| e.w.applies == 1));
    assert_eq!((e.dpi(), e.mock.look().rate_idx, e.mock.look().mode), (1600, 6, 1));
    assert_eq!(parse_ext_profile(&e.mock.look().profile).unwrap().dpi_index, 1);
}

#[test]
fn without_saved_settings_nothing_is_written() {
    let mut e = env();
    std::fs::remove_file(&e.w.paths.conf).unwrap();
    let n = e.mock.look().calls.len();
    assert!(e.w.apply_now("x"));
    e.w.verify();
    assert_eq!(e.mock.look().calls.len(), n);
}

#[test]
fn only_one_program_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let held = device_lock(&path, Duration::from_secs(1)).unwrap();
    assert_eq!(device_lock(&path, Duration::from_millis(200)).err().unwrap().kind, Kind::Busy);
    let t = std::thread::spawn({
        let path = path.clone();
        move || device_lock(&path, Duration::from_secs(5)).map(|_| Instant::now())
    });
    std::thread::sleep(Duration::from_millis(200));
    let released = Instant::now();
    drop(held);
    assert!(t.join().unwrap().unwrap() >= released);
}

#[test]
fn notification_parser() {
    let long = |b: [u8; 7]| [&b[..], &[0; 13]].concat();
    assert!(is_reconnect_notification(&[0x10, 1, 0x41, 0x0C, 0x00, 0xBE, 0x40], None));
    assert!(!is_reconnect_notification(&[0x10, 1, 0x41, 0x0C, 0x40, 0xBE, 0x40], None)); // link lost
    let wake = long([0x11, 1, 4, 0, 1, 1, 1]);
    assert!(is_reconnect_notification(&wake, Some(4)));
    assert!(!is_reconnect_notification(&wake, None) && !is_reconnect_notification(&wake, Some(0)));
    assert!(!is_reconnect_notification(&long([0x11, 1, 4, 5, 1, 1, 1]), Some(4))); // a reply to us
    assert!(!is_reconnect_notification(&long([0x11, 1, 4, 0, 1, 0, 1]), Some(4))); // no request
    assert!(!is_reconnect_notification(&[0x11, 1], Some(4)));
}

/// Mouse asleep at sign-in: every retry fails, then any normal frame from it triggers the re-apply.
#[test]
fn owed_apply_runs_when_the_mouse_wakes_up() {
    let mut e = env();
    e.mock.fw().dpi = (800, 800, 2);
    e.fake.reachable.set(false);
    e.w.pending = Some(Pending { due: Instant::now(), reason: "login".into(), attempts: 1 });
    e.w.step(Duration::ZERO);
    assert!(e.w.owed && e.w.pending.is_none());
    e.mock.fw().notify(&[0x10, 1, 0x8F, 0, 0, 9, 0]); // an error: still asleep
    e.w.step(Duration::from_millis(50));
    assert!(e.w.pending.is_none());
    e.fake.reachable.set(true);
    e.mock.fw().notify(&[0x11, 1, 6, 0, 50, 0, 0]); // e.g. a battery report
    assert!(e.run_until(|e| e.dpi() == 1600) && !e.w.owed);
}

#[test]
fn failed_apply_is_retried() {
    let mut e = env();
    e.mock.fw().dpi = (800, 800, 2);
    e.fake.reachable.set(false);
    e.w.pending = Some(Pending { due: Instant::now(), reason: "login".into(), attempts: 3 });
    e.w.step(Duration::ZERO);
    assert_eq!((e.reason().as_str(), e.w.pending.as_ref().unwrap().attempts), ("login (retry)", 2));
    e.fake.reachable.set(true);
    e.due_now();
    assert!(e.run_until(|e| e.dpi() == 1600));
}

#[test]
fn recheck_after_apply_catches_another_program() {
    let mut e = env();
    assert!(e.w.apply_now("x") && e.w.recheck.is_some());
    e.mock.fw().dpi = (800, 800, 2); // Solaar pushes its own value right after us
    e.w.recheck = Some(Instant::now());
    assert!(e.run_until(|e| e.dpi() == 1600));
}

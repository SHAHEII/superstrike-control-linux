//! The background service: keeps the saved settings after the mouse sleeps / reconnects or the PC resumes.
//!
//! DPI and polling rate are stored in the mouse, so they normally survive sleep. This is the safety net (and what
//! brings the click feel back). It re-applies the saved settings when
//!  * the receiver reports that the mouse (re)connected,
//!  * a receiver node appears (plug-in, USB reset after resume),
//!  * the PC resumes from suspend (CLOCK_BOOTTIME jumps ahead of CLOCK_MONOTONIC),
//!  * a check finds other settings on the mouse than the saved ones (every 30 s, and a few seconds after each
//!    re-apply, because Solaar may push its own values on the same wake-up),
//!  * the mouse shows signs of life after a re-apply could not reach it.
//!
//! It only sleeps in poll() (no busy waiting), listens read-only and takes the shared lock while writing.
use std::collections::BTreeMap;
use std::fs;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{Mode as FileMode, OFlags};
use rustix::io::Errno;
use rustix::time::{ClockId, clock_gettime};
use serde_json::json;

use crate::config::{Config, Part};
use crate::hidpp::{
    Result, device_lock, find_mouse, hex, hidpp_nodes, is_reconnect_notification, is_sign_of_life, timespec,
};
use crate::mouse::{Mouse, WIRELESS_STATUS_FEATURE_ID};
use crate::paths::Paths;

/// The outside world, replaceable so the tests can use the simulated mouse.
pub trait World {
    fn nodes(&self) -> Vec<PathBuf>;
    fn listen(&self, node: &Path) -> std::io::Result<OwnedFd>;
    fn open_mouse(&self) -> Result<Mouse>;
    /// (monotonic, boot time) in seconds; only the second one counts time spent suspended.
    fn clocks(&self) -> (f64, f64);
    fn log(&self, msg: &str);
}

pub struct RealWorld;

impl World for RealWorld {
    fn nodes(&self) -> Vec<PathBuf> {
        hidpp_nodes()
    }
    fn listen(&self, node: &Path) -> std::io::Result<OwnedFd> {
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        Ok(rustix::fs::open(node, flags, FileMode::empty())?)
    }
    /// Always search: after a USB reset the node we listened on can be a different device.
    fn open_mouse(&self) -> Result<Mouse> {
        find_mouse(None)
    }
    fn clocks(&self) -> (f64, f64) {
        let get = |c| {
            let t = clock_gettime(c);
            t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
        };
        (get(ClockId::Monotonic), get(ClockId::Boottime))
    }
    fn log(&self, msg: &str) {
        println!("{msg}");
    }
}

impl<T: World + ?Sized> World for std::rc::Rc<T> {
    fn nodes(&self) -> Vec<PathBuf> {
        (**self).nodes()
    }
    fn listen(&self, node: &Path) -> std::io::Result<OwnedFd> {
        (**self).listen(node)
    }
    fn open_mouse(&self) -> Result<Mouse> {
        (**self).open_mouse()
    }
    fn clocks(&self) -> (f64, f64) {
        (**self).clocks()
    }
    fn log(&self, msg: &str) {
        (**self).log(msg)
    }
}

pub struct Pending {
    pub due: Instant,
    pub reason: String,
    pub attempts: u32,
}

pub struct LastApply {
    pub at: Instant,
    unix: f64,
    reason: String,
}

pub struct Watcher<W: World> {
    pub world: W,
    pub paths: Paths,
    /// Time between checks of the live settings, None = never.
    pub verify_every: Option<Duration>,
    /// Wait this long after a reconnect before writing (the mouse is still starting up).
    pub settle: Duration,
    pub listeners: BTreeMap<PathBuf, OwnedFd>,
    /// Index of the "wireless status" feature, once known.
    pub status_feature: Option<u8>,
    /// A re-apply failed (mouse asleep): do it at the first sign of life.
    pub owed: bool,
    /// One extra check shortly after an apply.
    pub recheck: Option<Instant>,
    pub pending: Option<Pending>,
    pub last_apply: Option<LastApply>,
    pub applies: u32,
    last_error: Option<String>,
    last_verify: Option<Instant>,
    clocks: (f64, f64),
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

impl<W: World> Watcher<W> {
    pub fn new(world: W, paths: Paths, verify_every: Option<Duration>) -> Self {
        let clocks = world.clocks();
        Self {
            world,
            paths,
            verify_every,
            settle: Duration::from_millis(1500),
            listeners: BTreeMap::new(),
            status_feature: None,
            owed: false,
            recheck: None,
            pending: None,
            last_apply: None,
            applies: 0,
            last_error: None,
            last_verify: None,
            clocks,
        }
    }

    pub fn write_status(&self, state: &str) {
        let nodes: Vec<_> = self.listeners.keys().map(|p| p.display().to_string()).collect();
        let last = self.last_apply.as_ref().map(|a| json!({"time": a.unix, "reason": a.reason}));
        let status = json!({"state": state, "time": unix_now(), "applies": self.applies,
                            "last_apply": last, "last_error": self.last_error, "nodes": nodes});
        if let Some(dir) = self.paths.watch_status.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(&self.paths.watch_status, status.to_string()); // only informative
    }

    fn schedule(&mut self, reason: String, delay: Duration, attempts: u32) {
        self.world.log(&format!("event: {reason} -> re-apply in {:.1}s", delay.as_secs_f64()));
        let due = Instant::now() + delay;
        if self.pending.as_ref().is_none_or(|p| due < p.due) {
            self.pending = Some(Pending { due, reason, attempts });
        }
    }

    // ---- nodes
    pub fn rescan(&mut self) {
        let nodes = self.world.nodes();
        let gone: Vec<_> = self.listeners.keys().filter(|p| !nodes.contains(p)).cloned().collect();
        for p in gone {
            self.drop_node(&p, "node gone");
        }
        for p in nodes {
            if self.listeners.contains_key(&p) {
                continue;
            }
            match self.world.listen(&p) {
                Ok(fd) => {
                    self.world.log(&format!("listening on {}", p.display()));
                    let reason = format!("receiver node {} appeared", p.display());
                    self.listeners.insert(p, fd);
                    self.schedule(reason, Duration::from_secs(2), 4);
                }
                Err(e) => self.world.log(&format!("cannot open {}: {e}", p.display())),
            }
        }
    }

    fn drop_node(&mut self, path: &Path, why: &str) {
        if self.listeners.remove(path).is_some() {
            self.world.log(&format!("stopped listening on {} ({why})", path.display()));
        }
    }

    // ---- the actual work
    /// Put the saved settings on the mouse. True if that worked or there is nothing to do.
    pub fn apply_now(&mut self, reason: &str) -> bool {
        let Some(cfg) = Config::load(&self.paths.conf) else {
            self.world.log("no saved config - nothing to re-apply (save one in the GUI)");
            return true;
        };
        let result = device_lock(&self.paths.lock, Duration::from_secs(15)).and_then(|_lock| {
            let m = self.world.open_mouse()?;
            cfg.apply(&m)?;
            Ok((m.dev.path.clone(), m.feature(WIRELESS_STATUS_FEATURE_ID).ok()))
        });
        match result {
            Ok((node, feature)) => {
                self.status_feature = feature.or(self.status_feature);
                self.applies += 1;
                self.last_apply = Some(LastApply { at: Instant::now(), unix: unix_now(), reason: reason.into() });
                self.last_error = None;
                self.owed = false;
                self.recheck = Some(Instant::now() + Duration::from_secs(5));
                self.world.log(&format!("re-applied saved settings ({reason}) on {node}"));
                self.write_status("ok");
                true
            }
            Err(e) => {
                self.owed = true;
                self.world.log(&format!("re-apply failed ({reason}): {e}"));
                self.last_error = Some(e.msg);
                self.write_status("waiting for mouse");
                false
            }
        }
    }

    /// Compare the live settings to the saved ones.
    pub fn verify(&mut self) {
        if self.listeners.is_empty() {
            return;
        }
        let Some(cfg) = Config::load(&self.paths.conf) else { return };
        let diff = device_lock(&self.paths.lock, Duration::from_secs(2))
            .and_then(|_lock| cfg.drifted(&self.world.open_mouse()?));
        let Ok(diff) = diff else { return }; // asleep or busy: fine, it is checked again later
        self.owed = false;
        if !diff.is_empty() {
            let names: Vec<_> = diff.into_iter().map(Part::name).collect();
            self.schedule(format!("check: {} drifted from saved config", names.join(", ")), Duration::ZERO, 4);
        }
    }

    fn handle_frame(&mut self, data: &[u8]) {
        if is_reconnect_notification(data, self.status_feature) {
            if self.last_apply.as_ref().is_some_and(|a| a.at.elapsed() < Duration::from_secs(3)) {
                return; // echo of our own re-apply
            }
            self.schedule(format!("mouse reconnected ({})", hex(&data[..7])), self.settle, 4);
        } else if self.owed && self.pending.is_none() && is_sign_of_life(data) {
            self.owed = false;
            self.schedule("mouse woke up".into(), self.settle, 4);
        }
    }

    /// One round: wait for an event or the next deadline, then handle it.
    pub fn step(&mut self, max_wait: Duration) {
        let clocks = self.world.clocks();
        if (clocks.1 - self.clocks.1) - (clocks.0 - self.clocks.0) > 5.0 {
            self.schedule("PC resumed from suspend".into(), Duration::from_secs(4), 6);
        }
        self.clocks = clocks;
        if self.listeners.is_empty() {
            self.rescan();
        }

        let now = Instant::now();
        let mut wait = max_wait;
        if let Some(every) = self.verify_every {
            wait = wait.min(self.last_verify.map_or(Duration::ZERO, |t| (t + every).saturating_duration_since(now)));
        }
        for due in [self.pending.as_ref().map(|p| p.due), self.recheck].into_iter().flatten() {
            wait = wait.min(due.saturating_duration_since(now));
        }
        if self.listeners.is_empty() {
            wait = wait.min(Duration::from_secs(3)); // look for the receiver again soon
        }

        let ready: Vec<PathBuf> = {
            let mut fds: Vec<_> = self.listeners.values().map(|fd| PollFd::new(fd, PollFlags::IN)).collect();
            let _ = poll(&mut fds, Some(&timespec(wait))); // interrupted = nothing ready
            self.listeners.keys().zip(&fds).filter(|(_, f)| !f.revents().is_empty()).map(|(p, _)| p.clone()).collect()
        };
        for path in ready {
            let mut buf = [0u8; 64];
            match rustix::io::read(&self.listeners[&path], &mut buf) {
                Ok(0) => self.drop_node(&path, "EOF"),
                Ok(n) => self.handle_frame(&buf[..n]),
                Err(Errno::AGAIN | Errno::INTR) => {}
                Err(e) => self.drop_node(&path, &e.to_string()),
            }
        }

        let now = Instant::now();
        if let Some(p) = self.pending.take_if(|p| now >= p.due)
            && !self.apply_now(&p.reason)
            && p.attempts > 1
        {
            let reason = if p.reason.ends_with("(retry)") { p.reason } else { p.reason + " (retry)" };
            self.pending =
                Some(Pending { due: Instant::now() + Duration::from_secs(2), reason, attempts: p.attempts - 1 });
        }
        if self.verify_every.is_some_and(|every| self.last_verify.is_none_or(|t| now >= t + every)) {
            self.last_verify = Some(now);
            self.recheck = None;
            self.rescan();
            self.verify();
        } else if self.recheck.is_some_and(|t| now >= t) {
            self.recheck = None;
            self.verify();
        }
    }

    pub fn run(&mut self) -> ! {
        self.world.log("superstrike-watch started");
        self.write_status("starting");
        self.rescan();
        if self.listeners.is_empty() {
            self.write_status("waiting for receiver");
        }
        loop {
            self.step(Duration::from_secs(3600));
        }
    }
}

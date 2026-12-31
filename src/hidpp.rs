//! HID++ transport over /dev/hidraw, device discovery and the lock shared by all our programs.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{FlockOperation, Mode, OFlags, flock};
use rustix::io::Errno;

use crate::mouse::{ANALOG_FEATURE_ID, Mouse};

pub const LOGITECH_VID: u32 = 0x046D;
/// PRO X2 / PRO X3 LIGHTSPEED receivers.
pub const RECEIVER_PIDS: [u32; 2] = [0xC54D, 0xC54F];
/// Unifying / Bolt: a SUPERSTRIKE can not be paired to these.
const OTHER_RECEIVER_PIDS: [u32; 3] = [0xC52B, 0xC532, 0xC548];
/// The mouse connected by cable instead of through a receiver.
pub const DIRECT: u8 = 0xFF;

const REPORT_SHORT: u8 = 0x10;
const REPORT_LONG: u8 = 0x11;
const LONG_LEN: usize = 20;
/// Software ids: replies carry the id of their question back. Every question gets the next one, so that a late answer
/// (a mouse that is waking up) is not taken for the answer to a later question. 0 = events, 1 = the kernel driver.
const SWIDS: std::ops::RangeInclusive<u8> = 2..=15;
const FEAT_IROOT: u8 = 0x00;

// ---------------------------------------------------------------- errors
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The mouse answered with an error code.
    Refused(u8),
    /// The mouse did not answer (asleep, out of range).
    NoReply,
    /// The hidraw node does not accept writes or is gone.
    Gone,
    /// Another of our programs is using the mouse.
    Busy,
    /// No SUPERSTRIKE found.
    NotFound,
    /// Anything else, e.g. a value that is out of range.
    Other,
}

#[derive(Clone, Debug)]
pub struct Error {
    pub kind: Kind,
    pub msg: String,
}

impl Error {
    pub fn new(kind: Kind, msg: impl Into<String>) -> Self {
        Self { kind, msg: msg.into() }
    }
    pub fn other(msg: impl Into<String>) -> Self {
        Self::new(Kind::Other, msg)
    }
    pub fn code(&self) -> Option<u8> {
        if let Kind::Refused(c) = self.kind { Some(c) } else { None }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.msg)
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::other(e.to_string())
    }
}
pub type Result<T> = std::result::Result<T, Error>;

fn error_name(code: u8) -> &'static str {
    match code {
        1 => "UNKNOWN",
        2 => "INVALID_ARGUMENT",
        3 => "OUT_OF_RANGE",
        4 => "HW_ERROR",
        5 => "LOGITECH_INTERNAL",
        6 => "INVALID_FEATURE_INDEX",
        7 => "INVALID_FUNCTION_ID",
        8 => "BUSY (is G HUB/Solaar using it?)",
        9 => "UNSUPPORTED",
        _ => "?",
    }
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------- hooks: raw frame trace, warnings
type Sink = Arc<dyn Fn(&str) + Send + Sync>;
static TRACING: AtomicBool = AtomicBool::new(false);
static TRACE: Mutex<Option<Sink>> = Mutex::new(None);
static WARN: Mutex<Option<Sink>> = Mutex::new(None);

/// See every raw HID++ frame (`--trace`, or the switch on the Activity log page).
pub fn set_trace(sink: Option<Sink>) {
    TRACING.store(sink.is_some(), Ordering::Relaxed);
    *TRACE.lock().unwrap() = sink;
}

/// Where [`warn`] goes besides stderr (the window's log).
pub fn set_warn(sink: Option<Sink>) {
    *WARN.lock().unwrap() = sink;
}

pub fn warn(msg: &str) {
    eprintln!("WARNING: {msg}");
    let sink = WARN.lock().unwrap().clone();
    if let Some(f) = sink {
        f(msg);
    }
}

fn trace(direction: &str, data: &[u8]) {
    if TRACING.load(Ordering::Relaxed) {
        let sink = TRACE.lock().unwrap().clone();
        if let Some(f) = sink {
            f(&format!("{direction} {}", hex(data)));
        }
    }
}

// ---------------------------------------------------------------- transport
pub(crate) fn timespec(d: Duration) -> Timespec {
    Timespec { tv_sec: d.as_secs() as _, tv_nsec: d.subsec_nanos() as _ }
}

fn readable(fd: BorrowedFd, wait: Duration) -> bool {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    matches!(poll(&mut fds, Some(&timespec(wait))), Ok(n) if n > 0)
}

/// How long to wait for a reply, and how often to ask again.
#[derive(Clone, Copy)]
pub struct Patience {
    pub timeout: Duration,
    pub tries: u32,
}
const NORMAL: Patience = Patience { timeout: Duration::from_millis(600), tries: 4 };
/// Same total time, but asked only once: for questions that must not reach the mouse twice.
const ONCE: Patience = Patience { timeout: Duration::from_millis(2400), tries: 1 };
const PROBE: Patience = Patience { timeout: Duration::from_millis(250), tries: 2 };

/// Reply parameters, zero-padded, so reading any byte of a short reply is safe.
pub type Reply = [u8; 16];

/// Values that never change while the node is open.
#[derive(Default)]
pub(crate) struct Cache {
    features: HashMap<(u8, u16), u8>,
    pub dpi_caps: HashMap<u8, u8>,
    pub dpi_lists: HashMap<(u8, u8), Arc<[u16]>>,
}

pub struct Device {
    pub path: String,
    fd: OwnedFd,
    swid: Cell<u8>,
    pub(crate) cache: RefCell<Cache>,
}

impl Device {
    pub fn open(path: &Path) -> Result<Self> {
        let fd = rustix::fs::open(path, OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| Error::new(Kind::Gone, format!("cannot open {}: {e}", path.display())))?;
        Ok(Self::from_fd(path.display().to_string(), fd))
    }

    pub fn from_fd(path: String, fd: OwnedFd) -> Self {
        // start anywhere: the program that used the mouse just before us may have left an answer on its way
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() / 1000);
        let swid = Cell::new(SWIDS.start() + (nanos % SWIDS.len() as u32) as u8);
        Self { path, fd, swid, cache: RefCell::default() }
    }

    fn gone(&self, e: impl fmt::Display) -> Error {
        Error::new(Kind::Gone, format!("write failed on {}: {e}", self.path))
    }

    /// Throw away anything that arrived before our question.
    fn drain(&self) {
        let mut buf = [0u8; 64];
        while readable(self.fd.as_fd(), Duration::ZERO) {
            if !matches!(rustix::io::read(&self.fd, &mut buf), Ok(n) if n > 0) {
                break;
            }
        }
    }

    /// Ask feature `feat` (index) for function `func` and wait for the answer.
    pub fn call(&self, idx: u8, feat: u8, func: u8, params: &[u8]) -> Result<Reply> {
        self.call_with(idx, feat, func, params, None, NORMAL)
    }

    /// Like [`call`](Self::call), but never sent a second time.
    pub fn call_once(&self, idx: u8, feat: u8, func: u8, params: &[u8]) -> Result<Reply> {
        self.call_with(idx, feat, func, params, None, ONCE)
    }

    /// Like [`call`](Self::call), but only accept an answer that starts with `first` (the button we asked about).
    pub fn call_echo(&self, idx: u8, feat: u8, func: u8, params: &[u8], first: u8) -> Result<Reply> {
        self.call_with(idx, feat, func, params, Some(first), NORMAL)
    }

    fn call_with(&self, idx: u8, feat: u8, func: u8, params: &[u8], first: Option<u8>, p: Patience) -> Result<Reply> {
        assert!(params.len() <= 16, "HID++ long reports carry 16 parameter bytes");
        let swid = self.swid.get();
        self.swid.set(if swid == *SWIDS.end() { *SWIDS.start() } else { swid + 1 });
        let tag = (func << 4) | swid;
        let mut pkt = [0u8; LONG_LEN];
        pkt[..4].copy_from_slice(&[REPORT_LONG, idx, feat, tag]);
        pkt[4..4 + params.len()].copy_from_slice(params);
        for _ in 0..p.tries {
            self.drain();
            trace(">>", &pkt);
            rustix::io::write(&self.fd, &pkt).map_err(|e| self.gone(e))?;
            let end = Instant::now() + p.timeout;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                if !readable(self.fd.as_fd(), left) {
                    continue;
                }
                let mut buf = [0u8; 64];
                let n = match rustix::io::read(&self.fd, &mut buf) {
                    Ok(0) => return Err(self.gone("the device was unplugged")),
                    Ok(n) => n,
                    Err(Errno::AGAIN | Errno::INTR) => continue,
                    Err(e) => return Err(self.gone(e)),
                };
                let data = &buf[..n];
                trace("<<", data);
                if n < 6 || data[1] != idx {
                    continue;
                }
                // error frames: [id][dev][FF][feature][func|swid][code] (HID++ 2.0), 8F instead of FF for
                // HID++ 1.0 (e.g. an empty receiver slot). Byte 3 is the feature index there, not func|swid.
                if matches!(data[2], 0xFF | 0x8F) && data[3] == feat && data[4] == tag {
                    let code = data[5];
                    return Err(Error::new(
                        Kind::Refused(code),
                        format!("hid++ error {code} ({}) feat=0x{feat:02x} fn={func}", error_name(code)),
                    ));
                }
                if data[2] == feat && data[3] == tag {
                    let mut body = [0u8; 16];
                    let len = (n - 4).min(16);
                    body[..len].copy_from_slice(&data[4..4 + len]);
                    if first.is_none_or(|f| body[0] == f) {
                        return Ok(body);
                    }
                }
            }
            sleep(Duration::from_millis(40));
        }
        Err(Error::new(Kind::NoReply, format!("no/err response feat=0x{feat:02x} fn={func}")))
    }

    pub fn ping(&self, idx: u8) -> Result<(u8, u8)> {
        let r = self.call_with(idx, FEAT_IROOT, 1, &[0, 0, 0x5A], None, PROBE)?;
        Ok((r[0], r[1]))
    }

    /// Index of a HID++ feature on this mouse, 0 = not supported.
    pub fn feature(&self, idx: u8, id: u16) -> Result<u8> {
        if let Some(&f) = self.cache.borrow().features.get(&(idx, id)) {
            return Ok(f);
        }
        let f = self.call(idx, FEAT_IROOT, 0, &id.to_be_bytes())?[0];
        if f != 0 {
            // "not there" may just be a mouse that is still waking up, so only remember a real answer
            self.cache.borrow_mut().features.insert((idx, id), f);
        }
        Ok(f)
    }
}

// ---------------------------------------------------------------- lock
/// Held while talking to the mouse. The window, the command line and the background service would not block
/// each other, but two programs writing at the same moment could mix up each other's steps.
pub struct DeviceLock(#[allow(dead_code)] fs::File);

pub fn device_lock(path: &Path, timeout: Duration) -> Result<DeviceLock> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path)?;
    let end = Instant::now() + timeout;
    loop {
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(DeviceLock(file)),
            Err(Errno::WOULDBLOCK | Errno::INTR) => {
                if Instant::now() >= end {
                    return Err(Error::new(
                        Kind::Busy,
                        "mouse is busy (another superstrike program holds the device lock)",
                    ));
                }
                sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(Error::other(format!("device lock: {e}"))),
        }
    }
}

// ---------------------------------------------------------------- discovery
fn sysfs(name: &str, file: &str) -> PathBuf {
    Path::new("/sys/class/hidraw").join(name).join("device").join(file)
}

fn node_name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// (vendor, product) of a hidraw node.
pub fn usb_id(path: &Path) -> Option<(u32, u32)> {
    let text = fs::read_to_string(sysfs(node_name(path), "uevent")).ok()?;
    let id = text.lines().find_map(|l| l.strip_prefix("HID_ID="))?;
    let mut parts = id.split(':').skip(1).map(|p| u32::from_str_radix(p, 16).ok());
    Some((parts.next()??, parts.next()??))
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// HID++ = a vendor page (0xFF00, or 0xFF43 on newer receivers like the PRO X3 dongle) that carries report
/// 0x10 / 0x11. The page alone is not enough: the X3 dongle's plain mouse interface has 0xFF00 too.
pub fn is_hidpp_descriptor(rd: &[u8]) -> bool {
    (contains(rd, b"\x06\x00\xff") || contains(rd, b"\x06\x43\xff"))
        && (contains(rd, b"\x85\x10") || contains(rd, b"\x85\x11"))
}

/// True if this hidraw node is a HID++ control interface.
pub fn is_hidpp_node(path: &Path) -> bool {
    fs::read(sysfs(node_name(path), "report_descriptor")).is_ok_and(|rd| is_hidpp_descriptor(&rd))
}

/// True for the per-device nodes the kernel (hid-logitech-dj) adds below a receiver, e.g. a keyboard.
fn is_receiver_child(path: &Path) -> bool {
    fs::read_to_string(sysfs(node_name(path), "uevent")).is_ok_and(|text| {
        text.lines()
            .filter_map(|l| l.strip_prefix("HID_PHYS="))
            .any(|phys| phys.rsplit('/').next().is_some_and(|last| last.contains(':')))
    })
}

/// All Logitech hidraw nodes, sorted by path.
pub fn logitech_nodes() -> Vec<(PathBuf, u32)> {
    let mut out: Vec<_> = fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| node_name(p).starts_with("hidraw"))
        .filter_map(|p| usb_id(&p).filter(|id| id.0 == LOGITECH_VID).map(|id| (p, id.1)))
        .collect();
    out.sort();
    out
}

/// Nodes worth asking: SUPERSTRIKE receivers first, then other HID++ nodes, then the rest.
fn candidates() -> Vec<PathBuf> {
    let mut out: Vec<_> = logitech_nodes()
        .into_iter()
        .filter(|(p, pid)| !OTHER_RECEIVER_PIDS.contains(pid) && !is_receiver_child(p))
        .map(|(p, pid)| (!is_hidpp_node(&p), !RECEIVER_PIDS.contains(&pid), p))
        .collect();
    out.sort();
    out.into_iter().map(|c| c.2).collect()
}

/// HID++ control interfaces a SUPERSTRIKE can be behind.
pub fn hidpp_nodes() -> Vec<PathBuf> {
    candidates().into_iter().filter(|p| is_hidpp_node(p)).collect()
}

/// -> (device index, click-settings feature index). An idle node must not cost more than about a second:
/// other Logitech devices simply never answer.
pub fn probe(dev: &Device) -> Option<(u8, u8)> {
    let mut silent = 0;
    for idx in [1, 2, 3, 4, 5, 6, DIRECT] {
        match dev.ping(idx).and_then(|_| dev.feature(idx, ANALOG_FEATURE_ID)) {
            Ok(0) => {}
            Ok(f) => return Some((idx, f)),
            Err(e) => match e.kind {
                Kind::Gone => return None, // not a HID++ control interface
                Kind::NoReply => {
                    silent += 1;
                    if silent >= 2 {
                        return None;
                    }
                }
                _ => {}
            },
        }
    }
    None
}

pub fn find_mouse(explicit: Option<&Path>) -> Result<Mouse> {
    let paths = explicit.map_or_else(candidates, |p| vec![p.to_path_buf()]);
    for path in paths {
        let Ok(dev) = Device::open(&path) else { continue };
        if let Some((idx, hits)) = probe(&dev) {
            return Ok(Mouse::new(dev, idx, hits));
        }
    }
    Err(Error::new(
        Kind::NotFound,
        "no SUPERSTRIKE HID++ (0x1B0C) device found. Is the mouse powered on and connected? \
         Do you have root / the udev rule installed?",
    ))
}

// ---------------------------------------------------------------- notifications
/// True if a raw report says the mouse (re)connected and wants its settings again.
///
/// * HID++ 1.0 receiver notification 0x41: `[10 idx 41 proto flags ..]`, link is up when flag 0x40 is clear.
/// * HID++ 2.0 feature 0x1D4B event 0: `[11 idx feat 00 status request ..]`, request 1 = "configure me again".
///   Its index differs per device, so it has to be known first.
pub fn is_reconnect_notification(f: &[u8], status_feature: Option<u8>) -> bool {
    if f.len() < 7 || !matches!(f[0], REPORT_SHORT | REPORT_LONG) {
        return false;
    }
    if f[0] == REPORT_SHORT && f[2] == 0x41 {
        return f[4] & 0x40 == 0;
    }
    status_feature.is_some_and(|s| s != 0 && f[2] == s) && f[3] == 0 && f[5] == 1
}

/// A frame that only a connected, awake mouse can cause (not an error, not "link lost").
pub fn is_sign_of_life(f: &[u8]) -> bool {
    f.len() >= 7
        && matches!(f[0], REPORT_SHORT | REPORT_LONG)
        && (1..=6).contains(&f[1])
        && !matches!(f[2], 0x8F | 0xFF)
        && !(f[2] == 0x41 && f[4] & 0x40 != 0)
}

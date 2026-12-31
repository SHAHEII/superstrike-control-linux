//! A simulated SUPERSTRIKE, for the tests and `superstrike-gui --mock`.
//!
//! The fake firmware sits at the other end of a socket pair, so the real transport code is exercised. It enforces
//! the rules seen on real mice: values out of range or with reserved bits are refused, live DPI / rate writes are
//! refused in onboard mode, and a broken profile directory makes it fall back to the factory profile.
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, MutexGuard};

use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};

use crate::hidpp::{DIRECT, Device};
use crate::mouse::{ANALOG_FEATURE_ID, Mouse, RATE_EXT_HZ, crc16, seal};

const FEATURES: [u16; 16] = [
    0x0000, 0x0001, 0x0003, 0x0005, 0x1D4B, 0x0020, 0x1004, 0x2250, 0x2251, 0x2202, 0x8090, 0x80E0, 0x1B0C, 0x8061,
    0x8100, 0x8110,
];
pub const ROM_SECTOR: u16 = 0x101;
const SECTOR_SIZE: usize = 255;
const PROFILE_CLICKS: [u8; 3] = [0x14, 0x09, 0x08];

/// Profile of a mouse as it leaves the factory: 1000 Hz, 800 DPI.
pub fn factory_sector() -> Vec<u8> {
    let mut d = vec![0; SECTOR_SIZE];
    d[0] = 3;
    d[1] = 3;
    for (i, dpi) in [800u16, 1600, 1600, 2400, 3200].into_iter().enumerate() {
        let s = &mut d[4 + i * 5..];
        s[..2].copy_from_slice(&dpi.to_le_bytes());
        s[2..4].copy_from_slice(&dpi.to_le_bytes());
        s[4] = 2;
    }
    seal(&mut d);
    d
}

/// Sector 0: the list of profiles. Only profile 1 is enabled.
pub fn factory_directory() -> Vec<u8> {
    let mut d = vec![0xFF; SECTOR_SIZE];
    for i in 0..5 {
        d[i * 4..i * 4 + 4].copy_from_slice(&[0, i as u8 + 1, u8::from(i == 0), 0xFF]);
    }
    seal(&mut d);
    d
}

/// Which parts the simulated mouse has.
#[derive(Clone, Copy)]
pub struct Model {
    pub idx: u8,
    pub dpi_feature: Option<u16>,
    pub rate_feature: Option<u16>,
    pub profile_format: u8,
}

impl Default for Model {
    fn default() -> Self {
        Self { idx: 1, dpi_feature: Some(0x2202), rate_feature: Some(0x8061), profile_format: 8 }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Wake {
    /// No notification at all.
    Silent,
    /// HID++ 2.0 "wireless device status".
    Status,
    /// HID++ 1.0 "device connection" from the receiver.
    Connection,
}

#[derive(Clone)]
pub struct Firmware {
    model: Model,
    pub features: Vec<u16>,
    pub clicks: [[u8; 3]; 3],
    pub dpi: (u16, u16, u8),
    pub rate_idx: u8,
    pub rate_ms: u8,
    /// Supported rates by cable / wireless.
    pub rate_flags: [u16; 2],
    pub mode: u8,
    pub directory: Vec<u8>,
    pub profile: Vec<u8>,
    pub sector_writes: Vec<u16>,
    pub battery: u8,
    /// (feature, function, first 8 parameters) of every request.
    pub calls: Vec<(u16, u8, [u8; 8])>,
    /// Do not answer at all, like a sleeping mouse.
    pub asleep: bool,
    /// Stop answering after this many requests.
    pub sleep_after: Option<u32>,
    selected: u16,
    write: (u16, usize, Vec<u8>),
    listeners: Vec<Arc<OwnedFd>>,
}

type Answer = Result<Vec<u8>, u8>;
const INVALID: u8 = 2;
const NOT_IN_ONBOARD_MODE: u8 = 5;

impl Firmware {
    fn new(model: Model) -> Self {
        let swap = |f: u16| match f {
            0x2202 => model.dpi_feature,
            0x8061 => model.rate_feature,
            f => Some(f),
        };
        Self {
            model,
            features: FEATURES.into_iter().filter_map(swap).collect(),
            clicks: [PROFILE_CLICKS; 3],
            dpi: (800, 800, 2),
            rate_idx: 3,
            rate_ms: 1,
            rate_flags: [0x7F; 2],
            mode: 1,
            directory: factory_directory(),
            profile: factory_sector(),
            sector_writes: vec![],
            battery: 72,
            calls: vec![],
            asleep: false,
            sleep_after: None,
            selected: 1,
            write: (0, 0, vec![]),
            listeners: vec![],
        }
    }

    pub fn feature_index(&self, id: u16) -> u8 {
        self.features.iter().position(|&f| f == id).unwrap_or(0) as u8
    }

    fn selectable(&self, sector: u16) -> bool {
        self.directory[..20]
            .chunks_exact(4)
            .take_while(|e| e[..2] != [0xFF, 0xFF])
            .find(|e| u16::from_be_bytes([e[0], e[1]]) == sector)
            .is_some_and(|e| e[2] == 1)
    }

    /// As measured on a PRO X3: 0 in host mode, the factory profile if the directory has no usable entry.
    pub fn current_sector(&self) -> u16 {
        match self.mode {
            2 => 0,
            _ if self.selectable(self.selected) => self.selected,
            _ => ROM_SECTOR,
        }
    }

    fn sector(&self, n: u16) -> Vec<u8> {
        match n {
            0 => self.directory.clone(),
            1 => self.profile.clone(),
            ROM_SECTOR => factory_sector(),
            _ => vec![0; SECTOR_SIZE],
        }
    }

    fn load_profile(&mut self) {
        let sector = self.current_sector();
        if self.model.profile_format != 8 || !matches!(sector, 1 | ROM_SECTOR) {
            return;
        }
        let d = self.sector(sector);
        let s = &d[4 + usize::from(d[2]) * 5..];
        self.dpi = (u16::from_le_bytes([s[0], s[1]]), u16::from_le_bytes([s[2], s[3]]), s[4]);
        self.clicks = [PROFILE_CLICKS; 3]; // the profile carries its own click settings
        self.rate_idx = d[usize::from(self.model.idx == DIRECT)];
        if let Some(&hz) = RATE_EXT_HZ.get(usize::from(self.rate_idx))
            && hz <= 1000
        {
            self.rate_ms = (1000 / hz) as u8;
        }
    }

    /// The mouse slept and came back: onboard mode, everything loaded from the profile again.
    pub fn sleep_and_wake(&mut self, how: Wake) {
        self.mode = 1;
        self.load_profile();
        match how {
            Wake::Silent => {}
            Wake::Status => {
                let f = self.feature_index(0x1D4B);
                self.notify(&[0x11, self.model.idx, f, 0, 1, 1, 1]);
            }
            Wake::Connection => self.notify(&[0x10, self.model.idx, 0x41, 0x0C, 0, 0xBE, 0x40]),
        }
    }

    /// Send a frame to everyone who listens (like the background service).
    pub fn notify(&self, frame: &[u8]) {
        let mut f = frame.to_vec();
        f.resize(if frame[0] == 0x11 { 20 } else { 7 }, 0);
        for l in &self.listeners {
            let _ = rustix::io::write(l, &f);
        }
    }

    pub fn unplug_listeners(&mut self) {
        self.listeners.clear();
    }

    fn answer(&mut self, d: &[u8]) -> Option<Vec<u8>> {
        if let Some(n) = &mut self.sleep_after {
            if *n == 0 {
                self.asleep = true;
            } else {
                *n -= 1;
            }
        }
        if self.asleep {
            return None;
        }
        let (idx, feat, tag) = (d[1], d[2], d[3]);
        if idx != self.model.idx {
            return Some(vec![0x10, idx, 0x8F, feat, tag, 0x09]); // empty receiver slot
        }
        let mut p = [0u8; 16];
        let n = (d.len() - 4).min(16);
        p[..n].copy_from_slice(&d[4..4 + n]);
        let result = match self.features.get(usize::from(feat)) {
            None => Err(6),
            Some(&id) => {
                let mut head = [0; 8];
                head.copy_from_slice(&p[..8]);
                self.calls.push((id, tag >> 4, head));
                self.handle(id, tag >> 4, &p)
            }
        };
        let mut out = match result {
            Ok(body) => [vec![0x11, idx, feat, tag], body].concat(),
            Err(code) => vec![0x11, idx, 0xFF, feat, tag, code],
        };
        out.resize(20, 0);
        Some(out)
    }

    fn handle(&mut self, id: u16, func: u8, p: &[u8; 16]) -> Answer {
        let be = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
        let onboard = self.mode == 1;
        Ok(match (id, func) {
            (0x0000, 0) => vec![self.feature_index(be(0))],
            (0x0000, 1) => vec![4, 2, p[2]],
            (0x0001, 0) => vec![self.features.len() as u8 - 1],
            (0x0001, 1) => self.features[usize::from(p[0])].to_be_bytes().to_vec(),
            (0x0005, 0) => vec![NAME.len() as u8],
            (0x0005, 1) => NAME.iter().skip(p[0].into()).take(16).copied().collect(),
            (0x1004, 1) => vec![self.battery, 4, 0],
            (0x1B0C, 0) => vec![0x00, 0x03, 0x28, 0x14, 0x14, 0x01],
            (0x1B0C, 2) => {
                let c = self.clicks.get(usize::from(p[0])).ok_or(INVALID)?;
                vec![p[0], c[0], c[1], c[2]]
            }
            (0x1B0C, 1) => {
                let [b, a, x, h] = [p[0], p[1], p[2], p[3]];
                let ok = b <= 2
                    && a & 3 == 0
                    && (4..=0x28).contains(&a)
                    && h & 3 == 0
                    && h <= 0x14
                    && x & 2 == 0
                    && (4..=0x14).contains(&(x & 0xFC));
                if !ok {
                    return Err(INVALID);
                }
                self.clicks[usize::from(b)] = [a, x, h];
                vec![b, a, x, h]
            }
            (0x2202, 1) => vec![0, 0, 3],
            (0x2202, 2) => [&p[..3], &words(&[100, 0xE000 | 50, 32000, 0])].concat(),
            (0x2202, 5) => {
                let (x, y, lod) = self.dpi;
                [vec![0], words(&[x, 0, y, 0]), vec![lod]].concat()
            }
            (0x2202, 6) => {
                if onboard {
                    return Err(NOT_IN_ONBOARD_MODE);
                }
                let (x, y, lod) = (be(1), be(3), p[5]);
                let ok = |v: u16| v % 50 == 0 && (100..=32000).contains(&v);
                if !ok(x) || !ok(y) || lod > 2 {
                    return Err(INVALID);
                }
                self.dpi = (x, y, lod);
                vec![]
            }
            (0x2201, 1) => [vec![0], words(&[200, 400, 800, 1600, 0])].concat(),
            (0x2201, 2) => [vec![0], words(&[self.dpi.0, 800])].concat(),
            (0x2201, 3) => {
                if onboard {
                    return Err(NOT_IN_ONBOARD_MODE);
                }
                if ![200, 400, 800, 1600].contains(&be(1)) {
                    return Err(INVALID);
                }
                self.dpi.0 = be(1);
                vec![]
            }
            (0x8061, 1) => self.rate_flags.get(usize::from(p[0])).copied().unwrap_or(0).to_be_bytes().to_vec(),
            // asked about the other link: that one runs at 1000 Hz (Solaar PR #3352)
            (0x8061, 2) if p[0] != u8::from(self.model.idx != DIRECT) => vec![3],
            (0x8061, 2) => vec![self.rate_idx],
            (0x8061, 3) => {
                if onboard {
                    return Err(NOT_IN_ONBOARD_MODE);
                }
                if p[0] > 6 || self.rate_flags[usize::from(self.model.idx != DIRECT)] & (1 << p[0]) == 0 {
                    return Err(INVALID);
                }
                self.rate_idx = p[0];
                vec![]
            }
            (0x8060, 0) => vec![0x8B], // 1, 2, 4, 8 ms
            (0x8060, 1) => vec![self.rate_ms],
            (0x8060, 2) => {
                if onboard {
                    return Err(NOT_IN_ONBOARD_MODE);
                }
                if ![1, 2, 4, 8].contains(&p[0]) {
                    return Err(INVALID);
                }
                self.rate_ms = p[0];
                vec![]
            }
            (0x8100, 0) => {
                let [h, l] = (SECTOR_SIZE as u16).to_be_bytes();
                vec![1, self.model.profile_format, 1, 5, 1, 5, 16, h, l, 0x0A, 0x04]
            }
            (0x8100, 1) => {
                if ![1, 2].contains(&p[0]) {
                    return Err(INVALID);
                }
                self.mode = p[0];
                if p[0] == 1 {
                    self.load_profile();
                }
                vec![]
            }
            (0x8100, 2) => vec![self.mode],
            (0x8100, 3) => {
                if !self.selectable(be(0)) {
                    return Err(INVALID);
                }
                self.selected = be(0);
                self.load_profile();
                vec![]
            }
            (0x8100, 4) => self.current_sector().to_be_bytes().to_vec(),
            (0x8100, 5) => {
                let off = usize::from(be(2));
                self.sector(be(0)).get(off..off + 16).ok_or(INVALID)?.to_vec()
            }
            (0x8100, 6) => {
                self.write = (be(0), be(4).into(), vec![]);
                vec![]
            }
            (0x8100, 7) => {
                let (_, len, buf) = &mut self.write;
                buf.extend(p.iter().take(*len - buf.len()));
                vec![]
            }
            (0x8100, 8) => {
                let (sector, len, data) = self.write.clone();
                let good = data.len() == SECTOR_SIZE
                    && len == SECTOR_SIZE
                    && crc16(&data[..len - 2]).to_be_bytes() == data[len - 2..];
                match sector {
                    0 if good => self.directory = data,
                    1 if good => self.profile = data,
                    _ => return Err(INVALID),
                }
                self.sector_writes.push(sector);
                if sector == self.current_sector() {
                    // seen on a real X3: the click settings are reset as soon as the active profile is written
                    self.clicks = [PROFILE_CLICKS; 3];
                }
                vec![]
            }
            _ => return Err(7),
        })
    }
}

const NAME: &[u8] = b"PRO X3 SUPERSTRIKE";

fn words(w: &[u16]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn pair() -> (OwnedFd, OwnedFd) {
    socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).expect("socketpair")
}

#[derive(Clone)]
pub struct MockMouse(Arc<Mutex<Firmware>>);

impl Default for MockMouse {
    fn default() -> Self {
        Self::new(Model::default())
    }
}

impl MockMouse {
    pub fn new(model: Model) -> Self {
        Self(Arc::new(Mutex::new(Firmware::new(model))))
    }

    /// A copy of the simulated mouse's current state.
    pub fn look(&self) -> Firmware {
        self.fw().clone()
    }

    /// Change the simulated mouse. It can not answer while this is held.
    pub fn fw(&self) -> MutexGuard<'_, Firmware> {
        self.0.lock().unwrap()
    }

    pub fn open_device(&self) -> Device {
        let (ours, theirs) = pair();
        let fw = self.0.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while let Ok(n) = rustix::io::read(&theirs, &mut buf)
                && n >= 4
            {
                let reply = fw.lock().unwrap().answer(&buf[..n]);
                if let Some(r) = reply
                    && rustix::io::write(&theirs, &r).is_err()
                {
                    break;
                }
            }
        });
        Device::from_fd("mock://superstrike".into(), ours)
    }

    pub fn open(&self) -> Mouse {
        let (idx, hits) = {
            let fw = self.fw();
            (fw.model.idx, fw.feature_index(ANALOG_FEATURE_ID))
        };
        Mouse::new(self.open_device(), idx, hits)
    }

    /// A second reader of the receiver, which gets the mouse's notifications.
    pub fn listen(&self) -> OwnedFd {
        let (ours, theirs) = pair();
        self.fw().listeners.push(theirs.into());
        ours
    }
}

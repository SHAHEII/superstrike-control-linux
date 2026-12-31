//! What the mouse can do: click settings, DPI, polling rate, onboard profiles, battery.
//!
//! Click settings are kazehana99k's reverse engineering (see PROTOCOL.md). The DPI, polling-rate and onboard
//! profile formats come from Solaar and libratbag.
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use crate::hidpp::{DIRECT, Device, Error, Kind, Reply, Result, hex, warn};
use crate::paths::Paths;

pub const ANALOG_FEATURE_ID: u16 = 0x1B0C;
pub const WIRELESS_STATUS_FEATURE_ID: u16 = 0x1D4B;
const FEATURESET_ID: u16 = 0x0001;
const NAME_FEATURE_ID: u16 = 0x0005;
const BATTERY_FEATURE_ID: u16 = 0x1004;
const ONBOARD_FEATURE_ID: u16 = 0x8100;
const DPI_EXT_FEATURE_ID: u16 = 0x2202;
const DPI_FEATURE_ID: u16 = 0x2201;
const RATE_EXT_FEATURE_ID: u16 = 0x8061;
const RATE_FEATURE_ID: u16 = 0x8060;

pub const ACT_MIN: u8 = 1;
pub const ACT_MAX: u8 = 10;
pub const HAP_MIN: u8 = 1;
pub const HAP_MAX: u8 = 6;
pub const RT_MIN: u8 = 1;
pub const RT_MAX: u8 = 5;
pub const HAP_RAW_MAX: u8 = 0x14;
pub const RATE_MAX_HZ: u32 = 8000;
pub const RATE_EXT_HZ: [u32; 7] = [125, 250, 500, 1000, 2000, 4000, 8000];
pub const LOD_NAMES: [&str; 3] = ["LOW", "MEDIUM", "HIGH"];

pub struct Mouse {
    pub dev: Device,
    /// HID++ device index: 1..6 behind a receiver, 0xFF by cable.
    pub idx: u8,
    /// Index of the click-settings feature.
    pub hits: u8,
    /// Where a damaged profile directory is backed up before it is repaired.
    pub backup_dir: PathBuf,
}

// ---------------------------------------------------------------- click settings (HITS, 0x1B0C)
/// One button's settings exactly as the mouse stores them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonRaw {
    pub act: u8,
    /// Rapid trigger: bits 7..2 = level, bit 0 = a firmware flag that must be kept.
    pub x: u8,
    pub hap: u8,
}

impl ButtonRaw {
    pub fn actuation(self) -> u8 {
        self.act / 4
    }
    pub fn haptics(self) -> u8 {
        self.hap / 4 + 1
    }
    pub fn rapid_trigger(self) -> u8 {
        self.x >> 2
    }
}

pub fn act_to_raw(level: u8) -> u8 {
    level * 4
}
pub fn hap_to_raw(level: u8) -> u8 {
    (level - 1) * 4
}

/// Raw bytes must be a multiple of 4 (the low 2 bits are reserved) and within the mouse's maximum.
pub fn check_raw(name: &str, val: u8, max: u8) -> Result<()> {
    if val > max || val & 3 != 0 {
        return Err(Error::other(format!(
            "raw {name} 0x{val:02x} invalid: must be a multiple of 4 between 0x00 and 0x{max:02x}"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------- types
#[derive(Clone, Debug)]
pub struct DpiInfo {
    pub feature: u16,
    pub x: u16,
    pub y: Option<u16>,
    pub lod: Option<u8>,
    pub xs: Arc<[u16]>,
    pub ys: Option<Arc<[u16]>>,
}

#[derive(Clone, Debug)]
pub struct RateInfo {
    pub feature: u16,
    pub hz: Option<u32>,
    pub supported: Vec<u32>,
    pub wired: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The profile in the mouse owns DPI and polling rate.
    Onboard,
    /// Software owns them. Lost on power-off, and can freeze the SUPERSTRIKE's pointer.
    Host,
    Unknown(u8),
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Mode::Onboard => f.write_str("onboard"),
            Mode::Host => f.write_str("host"),
            Mode::Unknown(m) => write!(f, "unknown({m})"),
        }
    }
}

/// How to change DPI / polling rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// Write the onboard profile; if that is not possible, use host mode.
    Auto,
    /// Live write without changing the mode (refused with error 5 in onboard mode).
    Live,
    /// Switch to host mode, then write live.
    Host,
}

/// Result of a DPI / polling-rate change.
#[derive(Clone, Debug)]
pub struct Changed<T> {
    pub now: T,
    pub wrote_onboard: bool,
    pub switched_to_host: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct OnboardInfo {
    pub format: u8,
    pub count: u8,
    pub sector_size: usize,
    index: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtProfile {
    pub wireless_idx: u8,
    pub wired_idx: u8,
    pub dpi_index: u8,
    pub slots: [(u16, u16, u8); PROFILE_SLOTS],
}

#[derive(Clone, Copy, Debug)]
pub struct FeatureRow {
    pub index: u8,
    pub id: u16,
    pub flags: u8,
    pub version: u8,
}

#[derive(Clone, Debug)]
pub struct Battery {
    pub percent: Option<u8>,
    pub level: &'static str,
    pub low: bool,
    pub charging: bool,
}

pub fn feature_name(id: u16) -> &'static str {
    match id {
        0x0000 => "IRoot",
        0x0001 => "IFeatureSet",
        0x0003 => "device info / fw",
        0x0005 => "device name & type",
        0x0020 => "config change",
        0x1004 => "unified battery",
        0x1805 => "OOB state",
        0x1830 => "power modes",
        0x1B0C => "analog / HITS",
        0x1D4B => "wireless device status",
        0x1E00 => "enable hidden features",
        0x2201 => "adjustable DPI",
        0x2202 => "extended adjustable DPI",
        0x8060 => "report rate",
        0x8061 => "extended report rate",
        0x8100 => "onboard profiles",
        0x8110 => "mouse button spy",
        _ => "",
    }
}

fn be16(r: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([r[i], r[i + 1]])
}

/// The value closest to `want` (the first one on a tie). `choices` is never empty.
pub fn nearest_dpi(choices: &[u16], want: u32) -> u16 {
    choices.iter().copied().min_by_key(|&v| u32::from(v).abs_diff(want)).unwrap_or(0)
}

/// Nearest supported rate (ties go to the lower one) -> (snapped, lower neighbour, upper neighbour).
pub fn snap_rate(supported: &[u32], want: u32) -> Result<(u32, Option<u32>, Option<u32>)> {
    let want = want.clamp(1, RATE_MAX_HZ);
    let snapped = supported
        .iter()
        .copied()
        .min_by_key(|&r| (r.abs_diff(want), r))
        .ok_or_else(|| Error::other("the mouse reported no supported polling rates"))?;
    let lower = supported.iter().copied().filter(|&r| r <= want).max();
    let upper = supported.iter().copied().filter(|&r| r >= want).min();
    Ok((snapped, lower, upper))
}

impl DpiInfo {
    pub fn describe(info: Option<&Self>) -> String {
        let Some(d) = info else { return "DPI: not available (no 0x2202/0x2201 feature)".into() };
        let mut s = format!("DPI: X {}", d.x);
        if let Some(y) = d.y {
            s += &format!("  Y {y}");
        }
        if let Some(l) = d.lod {
            s += &format!("  lift-off {}", LOD_NAMES.get(usize::from(l)).unwrap_or(&"?"));
        }
        s + &format!(
            "   (allowed {}..{}, {} values, feature 0x{:04x})",
            d.xs[0],
            d.xs[d.xs.len() - 1],
            d.xs.len(),
            d.feature
        )
    }
}

impl RateInfo {
    pub fn describe(info: Option<&Self>) -> String {
        let Some(r) = info else { return "Polling rate: not available (no 0x8061/0x8060 feature)".into() };
        let list = r.supported.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        format!(
            "Polling rate: {} Hz ({})   supported: {list}   (feature 0x{:04x})",
            r.hz.map_or("?".into(), |h| h.to_string()),
            if r.wired { "wired" } else { "wireless" },
            r.feature
        )
    }
}

// ---------------------------------------------------------------- onboard profile data
// The mouse starts from an onboard profile, where live DPI / rate writes are refused (HID++ error 5). Host mode
// accepts them, but on this firmware it can stop the pointer and is lost on sleep. So, like G HUB, we change the
// profile itself (read, patch, write) and stay in onboard mode.
const MODE_ONBOARD: u8 = 1;
const MODE_HOST: u8 = 2;
const PROFILE_FORMAT_EXT: u8 = 8;
const PROFILE_SLOTS: usize = 5;
const PROFILE_HEADER_LEN: usize = 29;
/// Lists the profiles, 4 bytes each: sector (BE16), enabled, 0xFF; ends with FF FF. Never profile data!
const DIRECTORY_SECTOR: u16 = 0;

/// CRC-16/CCITT-FALSE.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0xFFFF, |mut crc, &b| {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
        crc
    })
}

/// Write the checksum into the last two bytes.
pub fn seal(data: &mut [u8]) {
    let n = data.len() - 2;
    let crc = crc16(&data[..n]).to_be_bytes();
    data[n..].copy_from_slice(&crc);
}

pub fn parse_ext_profile(d: &[u8]) -> Result<ExtProfile> {
    if d.len() < PROFILE_HEADER_LEN {
        return Err(Error::other("onboard sector shorter than the format-8 header"));
    }
    let slots = std::array::from_fn(|i| {
        let s = &d[4 + i * 5..];
        (u16::from_le_bytes([s[0], s[1]]), u16::from_le_bytes([s[2], s[3]]), s[4])
    });
    Ok(ExtProfile { wireless_idx: d[0], wired_idx: d[1], dpi_index: d[2], slots })
}

/// A DPI / rate change for the onboard profile.
#[derive(Clone, Copy, Debug, Default)]
struct Patch {
    /// x, y (default: x), lift-off (default: keep).
    dpi: Option<(u16, Option<u16>, Option<u8>)>,
    rate_hz: Option<u32>,
}

/// Copy the sector and change only DPI / rate in its header; buttons, macros etc. stay as they are.
fn patch_profile(sector: &[u8], p: Patch, wired: bool) -> Result<Vec<u8>> {
    let mut data = sector.to_vec();
    if let Some(hz) = p.rate_hz {
        let i = RATE_EXT_HZ
            .iter()
            .position(|&r| r == hz)
            .ok_or_else(|| Error::other(format!("{hz} Hz has no format-8 rate index")))?;
        data[usize::from(wired)] = i as u8;
    }
    if let Some((x, y, lod)) = p.dpi {
        let cur = parse_ext_profile(&data)?;
        let slot = usize::from(cur.dpi_index);
        if slot >= PROFILE_SLOTS {
            return Err(Error::other(format!("onboard default DPI slot {slot} out of range")));
        }
        let want = (x, y.unwrap_or(x), lod.unwrap_or(cur.slots[slot].2));
        if let Some(i) = cur.slots.iter().position(|&s| s == want) {
            data[2] = i as u8;
        } else {
            let off = 4 + slot * 5;
            data[off..off + 2].copy_from_slice(&want.0.to_le_bytes());
            data[off + 2..off + 4].copy_from_slice(&want.1.to_le_bytes());
            data[off + 4] = want.2;
        }
    }
    seal(&mut data);
    Ok(data)
}

/// -> [(sector, enabled)] or None if the directory is not well-formed.
fn parse_directory(data: &[u8], count: u8) -> Option<Vec<(u16, bool)>> {
    let mut out: Vec<(u16, bool)> = Vec::new();
    for e in data[..data.len() - 2].chunks_exact(4) {
        let sector = be16(e, 0);
        if sector == 0xFFFF {
            break;
        }
        if !(1..=u16::from(count)).contains(&sector) || e[2] > 1 || out.iter().any(|o| o.0 == sector) {
            return None;
        }
        out.push((sector, e[2] == 1));
    }
    (!out.is_empty()).then_some(out)
}

/// Undo the damage done by superstrike-hits 1.0.1, or return None if it is anything else.
///
/// In host mode the mouse reports "current sector" 0, and 1.0.1 patched rate / DPI into that sector as if it were
/// a profile. That is the directory, so the firmware lost its profiles and used the ROM one (800 DPI) after every
/// wake-up. Those writes touch only bytes 0, 1, 2 and 9..13; every other byte must still match a standard
/// directory, otherwise the sector is left alone.
fn rebuild_directory(data: &[u8], count: u8) -> Option<Vec<u8>> {
    let mut std = vec![0xFF; data.len()];
    for i in 0..usize::from(count) {
        std[i * 4..i * 4 + 4].copy_from_slice(&[0, i as u8 + 1, u8::from(i == 0), 0xFF]);
    }
    for i in 0..data.len() - 2 {
        if matches!(i, 0..=2 | 9..=13) || std[i] == data[i] {
            continue;
        }
        if i % 4 == 2 && i < usize::from(count) * 4 && data[i] <= 1 {
            std[i] = data[i]; // the user's own enabled flag
            continue;
        }
        return None;
    }
    seal(&mut std);
    Some(std)
}

// ---------------------------------------------------------------- talking to the mouse
impl Mouse {
    pub fn new(dev: Device, idx: u8, hits: u8) -> Self {
        Self { dev, idx, hits, backup_dir: Paths::from_env().cache }
    }

    fn call(&self, feat: u8, func: u8, params: &[u8]) -> Result<Reply> {
        self.dev.call(self.idx, feat, func, params)
    }

    pub fn feature(&self, id: u16) -> Result<u8> {
        self.dev.feature(self.idx, id)
    }

    /// First feature of the list the mouse has -> (id, index).
    fn first_feature(&self, ids: [u16; 2]) -> Option<(u16, u8)> {
        ids.into_iter().find_map(|id| self.feature(id).ok().filter(|&i| i != 0).map(|i| (id, i)))
    }

    pub fn wired(&self) -> bool {
        self.idx == DIRECT
    }

    pub fn name(&self) -> Result<String> {
        let f = self.feature(NAME_FEATURE_ID)?;
        if f == 0 {
            return Err(Error::other("the mouse has no name feature"));
        }
        let n = usize::from(self.call(f, 0, &[])?[0]);
        let mut s = Vec::new();
        while s.len() < n {
            s.extend(self.call(f, 1, &[s.len() as u8])?);
        }
        s.truncate(n);
        Ok(String::from_utf8_lossy(&s).trim_end_matches('\0').to_string())
    }

    // ---- click settings
    /// Raw getInfo bytes: `[00, buttons, act_max, hap_max, ?, flags]`.
    pub fn hits_info(&self) -> Result<[u8; 6]> {
        let r = self.call(self.hits, 0, &[])?;
        Ok([r[0], r[1], r[2], r[3], r[4], r[5]])
    }

    pub fn read_button(&self, btn: u8) -> Result<ButtonRaw> {
        let r = self.dev.call_echo(self.idx, self.hits, 2, &[btn], btn)?;
        Ok(ButtonRaw { act: r[1], x: r[2], hap: r[3] })
    }

    fn write_button(&self, btn: u8, b: ButtonRaw) -> Result<ButtonRaw> {
        let r = self.dev.call_echo(self.idx, self.hits, 1, &[btn, b.act, b.x, b.hap], btn)?;
        Ok(ButtonRaw { act: r[1], x: r[2], hap: r[3] })
    }

    /// Change one button (0 = left, 1 = right); None = leave as it is.
    pub fn set_button(&self, btn: u8, act: Option<u8>, hap: Option<u8>, rapid: Option<u8>) -> Result<ButtonRaw> {
        let mut b = self.read_button(btn)?;
        if let Some(a) = act {
            b.act = a;
        }
        if let Some(h) = hap {
            b.hap = h;
        }
        if let Some(level) = rapid {
            if !(RT_MIN..=RT_MAX).contains(&level) {
                return Err(Error::other(format!("rapid trigger must be {RT_MIN}..{RT_MAX}")));
            }
            b.x = (level << 2) | (b.x & 1);
        }
        self.write_button(btn, b)
    }

    /// Writing or (re)entering a profile resets the click settings to the ones stored in it. Put the current ones
    /// back afterwards, so that changing DPI, rate or mode does not silently change the click feel. The write
    /// itself already resets them, so `f` has to include it.
    fn keeping_clicks<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let before = [self.read_button(0)?, self.read_button(1)?];
        let out = f()?;
        for (btn, want) in (0u8..).zip(before) {
            if self.read_button(btn)? != want {
                self.write_button(btn, want)?;
            }
        }
        Ok(out)
    }

    // ---- feature table, battery
    pub fn features(&self) -> Result<Vec<FeatureRow>> {
        let fs = self.feature(FEATURESET_ID)?;
        let count = self.call(fs, 0, &[])?[0];
        let mut out = vec![FeatureRow { index: 0, id: 0, flags: 0, version: 0 }];
        for index in 1..=count {
            let r = self.call(fs, 1, &[index])?;
            out.push(FeatureRow { index, id: be16(&r, 0), flags: r[2], version: r[3] });
        }
        Ok(out)
    }

    pub fn battery(&self) -> Result<Option<Battery>> {
        let f = self.feature(BATTERY_FEATURE_ID)?;
        if f == 0 {
            return Ok(None);
        }
        let r = self.call(f, 1, &[])?;
        let (pct, level, status) = (r[0], r[1], r[2]);
        Ok(Some(Battery {
            percent: (pct > 0).then_some(pct),
            level: match level {
                8 => "full",
                4 => "good",
                2 => "low",
                1 => "very low",
                _ => "unknown",
            },
            low: matches!(level, 1 | 2) || (1..=15).contains(&pct),
            charging: (1..=4).contains(&status),
        }))
    }

    // ---- DPI
    fn dpi_list(&self, f: u8, func: u8, skip: usize, axis: u8) -> Result<Arc<[u16]>> {
        let key = (self.idx, axis);
        if let Some(l) = self.dev.cache.borrow().dpi_lists.get(&key) {
            return Ok(l.clone());
        }
        let bad = || Error::other("invalid DPI list from device");
        let mut data = Vec::new();
        for page in 0..0x40 {
            data.extend_from_slice(&self.call(f, func, &[0, axis, page])?[skip..]);
            if data.ends_with(&[0, 0]) {
                break;
            }
        }
        let mut words = data.chunks_exact(2).map(|w| be16(w, 0));
        let mut out: Vec<u16> = Vec::new();
        while let Some(v) = words.next().filter(|&v| v != 0) {
            if v >> 13 == 0b111 {
                // a range: step, then its last value
                let (step, last) = (v & 0x1FFF, words.next().ok_or_else(bad)?);
                let first = *out.last().ok_or_else(bad)?;
                if step == 0 || last <= first {
                    return Err(bad());
                }
                out.extend((u32::from(first)..=u32::from(last)).step_by(step.into()).skip(1).map(|d| d as u16));
            } else {
                out.push(v);
            }
        }
        if out.is_empty() {
            return Err(bad());
        }
        let list: Arc<[u16]> = out.into();
        self.dev.cache.borrow_mut().dpi_lists.insert(key, list.clone());
        Ok(list)
    }

    /// None if the mouse has no DPI feature.
    pub fn dpi(&self) -> Result<Option<DpiInfo>> {
        let Some((feature, f)) = self.first_feature([DPI_EXT_FEATURE_ID, DPI_FEATURE_ID]) else { return Ok(None) };
        if feature == DPI_FEATURE_ID {
            // one value for both axes
            let xs = self.dpi_list(f, 1, 1, 0)?;
            let r = self.call(f, 2, &[0])?;
            let x = if be16(&r, 1) != 0 { be16(&r, 1) } else { be16(&r, 3) }; // 0 = the default DPI
            return Ok(Some(DpiInfo { feature, x, y: None, lod: None, xs, ys: None }));
        }
        let cached = self.dev.cache.borrow().dpi_caps.get(&self.idx).copied();
        let caps = match cached {
            Some(c) => c,
            None => {
                let c = self.call(f, 1, &[0])?[2];
                self.dev.cache.borrow_mut().dpi_caps.insert(self.idx, c);
                c
            }
        };
        let (has_y, has_lod) = (caps & 1 != 0, caps & 2 != 0);
        let xs = self.dpi_list(f, 2, 3, 0)?;
        let ys = if has_y { Some(self.dpi_list(f, 2, 3, 1)?) } else { None };
        let r = self.call(f, 5, &[0])?;
        Ok(Some(DpiInfo {
            feature,
            x: be16(&r, 1),
            y: has_y.then(|| be16(&r, 5)),
            lod: has_lod.then_some(r[9]),
            xs,
            ys,
        }))
    }

    /// x / y must be exact values from the mouse's own list (use [`nearest_dpi`] to snap).
    fn checked_dpi(&self, x: u16, y: Option<u16>, lod: Option<u8>) -> Result<DpiInfo> {
        let info = self.dpi()?.ok_or_else(|| Error::other("this device has no DPI feature (0x2202 / 0x2201)"))?;
        if !info.xs.contains(&x) {
            return Err(Error::other(format!(
                "DPI {x} not allowed (range {}..{}, nearest {})",
                info.xs[0],
                info.xs[info.xs.len() - 1],
                nearest_dpi(&info.xs, x.into())
            )));
        }
        let y = y.unwrap_or(x);
        if info.ys.as_ref().is_some_and(|ys| !ys.contains(&y)) {
            return Err(Error::other(format!("Y DPI {y} not allowed")));
        }
        if info.lod.is_some() && lod.is_some_and(|l| l > 2) {
            return Err(Error::other("LOD must be 0 (LOW), 1 (MEDIUM) or 2 (HIGH)"));
        }
        Ok(info)
    }

    pub fn set_dpi(&self, x: u16, y: Option<u16>, lod: Option<u8>, via: Via) -> Result<Changed<DpiInfo>> {
        let info = self.checked_dpi(x, y, lod)?;
        let wrote_onboard = self.try_onboard(via, Patch { dpi: Some((x, y, lod)), rate_hz: None })?;
        let mut switched_to_host = false;
        if !wrote_onboard {
            let f = self.feature(info.feature)?;
            switched_to_host = self.ensure_host(via)?;
            let [xh, xl] = x.to_be_bytes();
            if info.feature == DPI_FEATURE_ID {
                self.live_write(f, 3, &[0, xh, xl], "DPI")?;
            } else {
                let [yh, yl] = if info.ys.is_some() { y.unwrap_or(x).to_be_bytes() } else { [0, 0] };
                let l = info.lod.map_or(0, |cur| lod.unwrap_or(cur));
                self.live_write(f, 6, &[0, xh, xl, yh, yl, l], "DPI")?;
            }
        }
        let now = self.dpi()?.ok_or_else(|| Error::other("the DPI feature went away"))?;
        Ok(Changed { now, wrote_onboard, switched_to_host })
    }

    // ---- polling rate
    /// None if the mouse has no report-rate feature.
    pub fn rate(&self) -> Result<Option<RateInfo>> {
        let Some((feature, f)) = self.first_feature([RATE_EXT_FEATURE_ID, RATE_FEATURE_ID]) else { return Ok(None) };
        let (hz, supported) = if feature == RATE_EXT_FEATURE_ID {
            // The link type must be sent: the X3 dongle otherwise answers for the cable (Solaar PR #3352).
            let conn = u8::from(!self.wired());
            let flags = be16(&self.call(f, 1, &[conn])?, 0);
            let cur = self.call(f, 2, &[conn])?[0];
            let list = RATE_EXT_HZ.iter().enumerate().filter(|(i, _)| flags & (1 << i) != 0).map(|(_, &h)| h);
            (RATE_EXT_HZ.get(usize::from(cur)).copied(), list.collect())
        } else {
            let flags = self.call(f, 0, &[])?[0];
            let ms = u32::from(self.call(f, 1, &[])?[0]);
            let list: BTreeSet<u32> = (0..8).filter(|i| flags & (1 << i) != 0).map(|i| 1000 / (i + 1)).collect();
            (1000u32.checked_div(ms), list.into_iter().collect())
        };
        Ok(Some(RateInfo { feature, hz, supported, wired: self.wired() }))
    }

    fn checked_rate(&self, hz: u32) -> Result<RateInfo> {
        let info =
            self.rate()?.ok_or_else(|| Error::other("this device has no report-rate feature (0x8061 / 0x8060)"))?;
        if !info.supported.contains(&hz) {
            return Err(Error::other(format!(
                "{hz} Hz is not a rate this mouse supports (supported: {:?})",
                info.supported
            )));
        }
        Ok(info)
    }

    /// Set an exact supported rate (use [`snap_rate`] for other numbers).
    pub fn set_rate(&self, hz: u32, via: Via) -> Result<Changed<RateInfo>> {
        let info = self.checked_rate(hz)?;
        let wrote_onboard = self.try_onboard(via, Patch { dpi: None, rate_hz: Some(hz) })?;
        let mut switched_to_host = false;
        if !wrote_onboard {
            let f = self.feature(info.feature)?;
            switched_to_host = self.ensure_host(via)?;
            if info.feature == RATE_EXT_FEATURE_ID {
                let i = RATE_EXT_HZ.iter().position(|&r| r == hz).unwrap_or(3) as u8;
                self.live_write(f, 3, &[i], "polling rate")?;
            } else {
                self.live_write(f, 2, &[(1000 / hz) as u8], "polling rate")?;
            }
        }
        let now = self.rate()?.ok_or_else(|| Error::other("the polling-rate feature went away"))?;
        if now.hz != Some(hz) {
            let got = now.hz.map_or("an unknown rate".into(), |h| format!("{h} Hz"));
            return Err(Error::other(if wrote_onboard {
                format!("onboard profile wrote {hz} Hz but the mouse still reports {got}")
            } else {
                format!("mouse accepted the command but still reports {got}")
            }));
        }
        Ok(Changed { now, wrote_onboard, switched_to_host })
    }

    fn live_write(&self, f: u8, func: u8, params: &[u8], what: &str) -> Result<()> {
        match self.call(f, func, params) {
            Ok(_) => Ok(()),
            Err(e) if e.code() == Some(5) && self.mode()? == Some(Mode::Onboard) => Err(Error::new(
                e.kind,
                format!(
                    "{e} - the mouse is in onboard-profile mode, which owns {what}. \
                     Switch to host mode (GUI button, or --onboard host) and retry."
                ),
            )),
            Err(e) => Err(e),
        }
    }

    // ---- onboard profiles
    fn onboard_index(&self) -> Result<u8> {
        match self.feature(ONBOARD_FEATURE_ID)? {
            0 => Err(Error::other("this device has no onboard profiles feature (0x8100)")),
            i => Ok(i),
        }
    }

    /// None if the mouse has no onboard profiles.
    pub fn mode(&self) -> Result<Option<Mode>> {
        let f = self.feature(ONBOARD_FEATURE_ID)?;
        if f == 0 {
            return Ok(None);
        }
        Ok(Some(match self.call(f, 2, &[])?[0] {
            MODE_ONBOARD => Mode::Onboard,
            MODE_HOST => Mode::Host,
            m => Mode::Unknown(m),
        }))
    }

    pub fn set_mode(&self, mode: Mode) -> Result<Option<Mode>> {
        let f = self.onboard_index()?;
        let m = if mode == Mode::Host { MODE_HOST } else { MODE_ONBOARD };
        self.keeping_clicks(|| self.call(f, 1, &[m]))?;
        self.mode()
    }

    /// Switch to host mode if `via` allows it. True if it was switched just now.
    fn ensure_host(&self, via: Via) -> Result<bool> {
        if via == Via::Live || self.mode()? != Some(Mode::Onboard) {
            return Ok(false);
        }
        self.set_mode(Mode::Host)?;
        Ok(true)
    }

    pub fn onboard_info(&self) -> Result<OnboardInfo> {
        let index = self.onboard_index()?;
        let r = self.call(index, 0, &[])?;
        let info = OnboardInfo { format: r[1], count: r[3], sector_size: be16(&r, 7).into(), index };
        if !(PROFILE_HEADER_LEN + 2..=4096).contains(&info.sector_size)
            || info.count == 0
            || usize::from(info.count) * 4 + 2 > info.sector_size
        {
            return Err(Error::other("the mouse's onboard memory layout makes no sense; not touching it"));
        }
        Ok(info)
    }

    /// 0 in host mode, 0x01xx = a read-only factory profile.
    pub fn current_sector(&self) -> Result<u16> {
        Ok(be16(&self.call(self.onboard_index()?, 4, &[])?, 0))
    }

    pub fn read_sector(&self, sector: u16, size: usize) -> Result<Vec<u8>> {
        let f = self.onboard_index()?;
        let [sh, sl] = sector.to_be_bytes();
        let mut data = Vec::with_capacity(size);
        while data.len() < size {
            // the last read overlaps the one before: the mouse refuses to read past the end
            let off = data.len().min(size - 16);
            let [oh, ol] = (off as u16).to_be_bytes();
            let chunk = self.call(f, 5, &[sh, sl, oh, ol])?;
            data.extend_from_slice(&chunk[data.len() - off..]);
        }
        let stored = be16(&data, size - 2);
        if crc16(&data[..size - 2]) != stored {
            return Err(Error::other(format!("onboard sector CRC mismatch (stored 0x{stored:04x})")));
        }
        Ok(data)
    }

    /// Write a user profile. Sector 0 is the profile directory and 0x01xx is read-only: profile data must never
    /// go there, so both are refused.
    pub fn write_profile(&self, sector: u16, data: &[u8]) -> Result<()> {
        if !(1..0x100).contains(&sector) {
            return Err(Error::other(format!(
                "refusing to write profile data to sector 0x{sector:04x} (not a user profile)"
            )));
        }
        self.write_sector(sector, data)
    }

    fn write_sector(&self, sector: u16, data: &[u8]) -> Result<()> {
        let f = self.onboard_index()?;
        let ([sh, sl], [nh, nl]) = (sector.to_be_bytes(), (data.len() as u16).to_be_bytes());
        self.call(f, 6, &[sh, sl, 0, 0, nh, nl])?;
        for chunk in data.chunks(16) {
            self.dev.call_once(self.idx, f, 7, chunk)?; // sent twice, it would be stored twice
        }
        self.call(f, 8, &[])?;
        if self.read_sector(sector, data.len())? != data {
            return Err(Error::other("onboard memory write did not stick (read-back mismatch)"));
        }
        Ok(())
    }

    fn backup(&self, name: &str, data: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.backup_dir)?;
        let time = chrono::Local::now().format("%Y%m%d-%H%M%S");
        fs::write(self.backup_dir.join(format!("{name}-{time}.hex")), hex(data) + "\n")?;
        Ok(())
    }

    /// The user profile that DPI / rate belong in, repairing a directory damaged by 1.0.1 first.
    ///
    /// Only onboard mode reports a real current sector; host mode reports 0 and a factory fallback 0x01xx. In
    /// those cases use the first enabled profile of the directory.
    fn writable_profile(&self, info: OnboardInfo) -> Result<u16> {
        let raw = self.read_sector(DIRECTORY_SECTOR, info.sector_size)?;
        let entries = match parse_directory(&raw, info.count) {
            Some(e) => e,
            None => {
                let fixed = rebuild_directory(&raw, info.count).ok_or_else(|| {
                    Error::other("the onboard profile directory is not in a known format; not touching it")
                })?;
                self.backup("profile-directory", &raw)?;
                self.write_sector(DIRECTORY_SECTOR, &fixed)?;
                parse_directory(&fixed, info.count).unwrap_or_default()
            }
        };
        let cur = self.current_sector()?;
        let mut enabled = entries.iter().filter(|e| e.1).map(|e| e.0);
        if entries.contains(&(cur, true)) {
            return Ok(cur);
        }
        enabled.next().ok_or_else(|| Error::other("no onboard profile is enabled"))
    }

    fn update_profile(&self, patch: Patch) -> Result<()> {
        let info = self.onboard_info()?;
        if info.format != PROFILE_FORMAT_EXT {
            return Err(Error::other(format!("onboard profile format {} is not the verified format 8", info.format)));
        }
        self.keeping_clicks(|| self.write_and_load(info, patch))
    }

    fn write_and_load(&self, info: OnboardInfo, patch: Patch) -> Result<()> {
        let sector = self.writable_profile(info)?;
        let raw = self.read_sector(sector, info.sector_size)?;
        let patched = patch_profile(&raw, patch, self.wired())?;
        if patched != raw {
            // already right: do not wear the flash on every re-apply
            self.write_profile(sector, &patched)?;
        }
        // always go (back) to onboard mode; this also makes the mouse load the profile again
        self.set_mode(Mode::Onboard)?;
        if self.current_sector()? != sector {
            let [sh, sl] = sector.to_be_bytes();
            self.call(info.index, 3, &[sh, sl])?;
            if self.current_sector()? != sector {
                return Err(Error::other(format!("the mouse did not switch to onboard profile {sector}")));
            }
        }
        Ok(())
    }

    /// True if DPI / rate are now stored in the onboard profile, false if host mode has to be used.
    fn try_onboard(&self, via: Via, patch: Patch) -> Result<bool> {
        if via != Via::Auto {
            return Ok(false);
        }
        match self.update_profile(patch) {
            Ok(()) => Ok(true),
            // It fell asleep or was unplugged: try again later. Host mode would not help and is lost on sleep.
            Err(e) if matches!(e.kind, Kind::NoReply | Kind::Gone) => Err(e),
            Err(e) => {
                warn(&format!(
                    "could not store DPI/rate in the onboard profile ({e}); \
                     using host mode, which is lost when the mouse sleeps"
                ));
                Ok(false)
            }
        }
    }

    /// DPI and polling rate in one profile write. Everything is checked before anything is written.
    pub fn restore(&self, dpi: Option<(u16, Option<u16>, Option<u8>)>, rate_hz: Option<u32>) -> Result<()> {
        if let Some((x, y, lod)) = dpi {
            self.checked_dpi(x, y, lod)?;
        }
        if let Some(hz) = rate_hz {
            self.checked_rate(hz)?;
        }
        if (dpi.is_none() && rate_hz.is_none()) || self.try_onboard(Via::Auto, Patch { dpi, rate_hz })? {
            return Ok(());
        }
        if let Some((x, y, lod)) = dpi {
            self.set_dpi(x, y, lod, Via::Host)?;
        }
        if let Some(hz) = rate_hz {
            self.set_rate(hz, Via::Host)?;
        }
        Ok(())
    }
}

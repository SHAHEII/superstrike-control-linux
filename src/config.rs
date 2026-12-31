//! The saved settings (~/.config/superstrike-hits.conf, JSON) and putting them back on the mouse.
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::hidpp::{Error, Result};
use crate::mouse::{ACT_MAX, ACT_MIN, ButtonRaw, HAP_MAX, HAP_MIN, Mouse, RATE_MAX_HZ, act_to_raw, hap_to_raw};

/// All parts are optional, so files written by older versions still work.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<Button>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<Button>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpi: Option<Dpi>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polling_hz: Option<u32>,
    /// Keys we do not know are kept.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Button {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actuation: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub haptics: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rapid_trigger: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dpi {
    pub x: u16,
    pub y: Option<u16>,
    pub lod: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Left,
    Right,
    Dpi,
    PollingRate,
}

impl Part {
    pub fn name(self) -> &'static str {
        match self {
            Part::Left => "left",
            Part::Right => "right",
            Part::Dpi => "dpi",
            Part::PollingRate => "polling_hz",
        }
    }
}

impl From<ButtonRaw> for Button {
    fn from(b: ButtonRaw) -> Self {
        Self { actuation: Some(b.actuation()), haptics: Some(b.haptics()), rapid_trigger: Some(b.rapid_trigger()) }
    }
}

/// True unless both are known and different.
fn agrees<T: PartialEq>(saved: Option<T>, live: Option<T>) -> bool {
    match (saved, live) {
        (Some(s), Some(l)) => s == l,
        _ => true,
    }
}

impl Config {
    /// The saved settings, or None if the file is missing, unreadable or empty.
    pub fn load(path: &Path) -> Option<Self> {
        let cfg: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        (cfg != Self::default()).then_some(cfg)
    }

    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// What the mouse is using right now.
    pub fn read(m: &Mouse) -> Result<Self> {
        Ok(Self {
            left: Some(m.read_button(0)?.into()),
            right: Some(m.read_button(1)?.into()),
            dpi: m.dpi().ok().flatten().map(|d| Dpi { x: d.x, y: d.y, lod: d.lod }),
            polling_hz: m.rate().ok().flatten().and_then(|r| r.hz),
            extra: Default::default(),
        })
    }

    /// Save the mouse's settings. `only` = what the user just changed; the rest keeps its saved value. Without it,
    /// changing the click feel while the mouse had fallen back to its default DPI would save that wrong DPI over
    /// the user's own.
    pub fn save(m: &Mouse, path: &Path, only: Option<&[Part]>) -> Result<Self> {
        let mut cfg = Self::read(m)?;
        if let (Some(only), Some(old)) = (only, Self::load(path)) {
            let keep = |p| !only.contains(&p);
            if keep(Part::Left) {
                cfg.left = old.left.or(cfg.left);
            }
            if keep(Part::Right) {
                cfg.right = old.right.or(cfg.right);
            }
            if keep(Part::Dpi) {
                cfg.dpi = old.dpi.or(cfg.dpi);
            }
            if keep(Part::PollingRate) {
                cfg.polling_hz = old.polling_hz.or(cfg.polling_hz);
            }
            cfg.extra = old.extra;
        }
        cfg.write(path)?;
        Ok(cfg)
    }

    /// Replace the file in one step, so a crash can not leave half of it.
    pub fn write(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()); // keep a symlink a symlink
        let mut tmp = real.clone().into_os_string();
        tmp.push(format!(".tmp{}", std::process::id()));
        let text = serde_json::to_string_pretty(self).map_err(|e| Error::other(e.to_string()))?;
        let written = fs::File::create(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
            .and_then(|()| fs::rename(&tmp, &real));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        Ok(written?)
    }

    /// Saved settings that differ from what the mouse is using right now.
    pub fn drifted(&self, m: &Mouse) -> Result<Vec<Part>> {
        let mut out = Vec::new();
        for (btn, saved, part) in [(0, self.left, Part::Left), (1, self.right, Part::Right)] {
            if let Some(s) = saved {
                let live = Button::from(m.read_button(btn)?);
                if !(agrees(s.actuation, live.actuation)
                    && agrees(s.haptics, live.haptics)
                    && agrees(s.rapid_trigger, live.rapid_trigger))
                {
                    out.push(part);
                }
            }
        }
        if let Some(s) = self.dpi
            && !m.dpi()?.is_some_and(|d| s.x == d.x && agrees(s.y, d.y) && agrees(s.lod, d.lod))
        {
            out.push(Part::Dpi);
        }
        if let Some(hz) = self.polling_hz
            && m.rate()?.and_then(|r| r.hz) != Some(hz)
        {
            out.push(Part::PollingRate);
        }
        Ok(out)
    }

    /// Put the settings on the mouse.
    pub fn apply(&self, m: &Mouse) -> Result<()> {
        for b in [self.left, self.right].into_iter().flatten() {
            if b.actuation.is_some_and(|a| !(ACT_MIN..=ACT_MAX).contains(&a)) {
                return Err(Error::other("actuation in config must be 1..10"));
            }
            if b.haptics.is_some_and(|h| !(HAP_MIN..=HAP_MAX).contains(&h)) {
                return Err(Error::other("haptics in config must be 1..6"));
            }
        }
        if self.polling_hz.is_some_and(|hz| !(1..=RATE_MAX_HZ).contains(&hz)) {
            return Err(Error::other("polling_hz in config must be 1..8000"));
        }
        m.restore(self.dpi.map(|d| (d.x, d.y, d.lod)), self.polling_hz)?;
        // Click settings last: (re)entering the onboard profile reloads the profile's own click settings.
        for (btn, saved) in [(0, self.left), (1, self.right)] {
            if let Some(b) = saved {
                m.set_button(btn, b.actuation.map(act_to_raw), b.haptics.map(hap_to_raw), b.rapid_trigger)?;
            }
        }
        Ok(())
    }
}

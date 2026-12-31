//! superstrike-hits: the command line.
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use clap::{Parser, ValueEnum};
use superstrike_control::config::Config;
use superstrike_control::hidpp::{Error, Result, device_lock, find_mouse, set_trace};
use superstrike_control::mouse::*;
use superstrike_control::paths::Paths;

/// Like std's, but a reader that stops early (`superstrike-hits | head -1`) is not an error.
macro_rules! println {
    ($($arg:tt)*) => {
        let _ = writeln!(std::io::stdout(), $($arg)*);
    };
}

fn byte(s: &str) -> std::result::Result<u8, String> {
    let r = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u8::from_str_radix(h, 16),
        None => s.parse(),
    };
    r.map_err(|e| e.to_string())
}

#[derive(Clone, Copy, ValueEnum)]
enum Lod {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Onboard {
    Status,
    Host,
    Onboard,
}

#[derive(Parser)]
#[command(
    name = "superstrike-hits",
    version,
    about = "Logitech G PRO X2/X3 SUPERSTRIKE control for Linux: click feel, DPI, polling rate"
)]
struct Args {
    /// Read the current settings (also the default)
    #[arg(long)]
    get: bool,
    /// Set click-haptics level (1 = off)
    #[arg(long, value_name = "1-6")]
    haptics: Option<u8>,
    /// Set actuation-point level
    #[arg(long, value_name = "1-10")]
    actuation: Option<u8>,
    /// Set rapid-trigger level (1 = fastest reset)
    #[arg(long, value_name = "1-5")]
    rapid_trigger: Option<u8>,
    /// Set raw haptics byte (advanced)
    #[arg(long, value_name = "0xNN", value_parser = byte)]
    raw_haptics: Option<u8>,
    /// Set raw actuation byte (advanced)
    #[arg(long, value_name = "0xNN", value_parser = byte)]
    raw_actuation: Option<u8>,
    /// Apply to the left main button only
    #[arg(long)]
    left: bool,
    /// Apply to the right main button only
    #[arg(long)]
    right: bool,
    /// Set DPI (snapped to the nearest value the mouse allows)
    #[arg(long, value_name = "N")]
    dpi: Option<u32>,
    /// Separate Y-axis DPI (if the mouse supports it)
    #[arg(long, value_name = "N")]
    dpi_y: Option<u32>,
    /// Lift-off distance (with 0x2202)
    #[arg(long)]
    lod: Option<Lod>,
    /// Set polling rate (max 8000); other numbers snap to the nearest rate the mouse supports
    #[arg(long, value_name = "HZ")]
    rate: Option<u32>,
    /// Show current + supported polling rates
    #[arg(long)]
    rate_list: bool,
    /// Print every DPI value the mouse accepts
    #[arg(long)]
    dpi_list: bool,
    /// Show / switch onboard-profile mode (host = live writes, lost on sleep, can freeze the pointer)
    #[arg(long)]
    onboard: Option<Onboard>,
    /// Live HID++ write only (do not write the onboard profile or change the mode)
    #[arg(long)]
    no_host_switch: bool,
    /// Print every raw HID++ frame (for bug reports)
    #[arg(long)]
    trace: bool,
    /// Print the whole HID++ feature table
    #[arg(long)]
    dump_features: bool,
    /// Explicit /dev/hidrawN (normally auto-detected)
    #[arg(long, value_name = "PATH")]
    device: Option<PathBuf>,
    /// Also remember the resulting settings in ~/.config/superstrike-hits.conf
    #[arg(long)]
    save: bool,
    /// Read the saved settings and apply them (for sign-in / plug-in)
    #[arg(long)]
    apply: bool,
    /// Keep looking for the mouse for up to SEC seconds (it may be asleep or still linking up)
    #[arg(long, value_name = "SEC", default_value_t = 0.0)]
    wait: f64,
}

/// Values that are wrong whatever the mouse says.
fn validate(a: &Args) -> Result<()> {
    let bad = |v: Option<u32>, lo: u32, hi: u32| v.is_some_and(|v| !(lo..=hi).contains(&v));
    let msg = if bad(a.actuation.map(u32::from), ACT_MIN.into(), ACT_MAX.into()) {
        "actuation must be 1..10"
    } else if bad(a.haptics.map(u32::from), HAP_MIN.into(), HAP_MAX.into()) {
        "haptics must be 1..6"
    } else if bad(a.rapid_trigger.map(u32::from), RT_MIN.into(), RT_MAX.into()) {
        "rapid trigger must be 1..5"
    } else if bad(a.dpi, 1, 0xFFFF) || bad(a.dpi_y, 1, 0xFFFF) {
        "dpi out of range"
    } else if bad(a.rate, 1, RATE_MAX_HZ) {
        "polling rate must be 1..8000 Hz"
    } else {
        return Ok(());
    };
    Err(Error::other(msg))
}

fn mode_line(m: &Mouse) -> Result<String> {
    Ok(format!("onboard-profile mode: {}", m.mode()?.map_or("not supported".into(), |m| m.to_string())))
}

fn button_line(label: &str, b: ButtonRaw) -> String {
    format!(
        "{label}: actuation L{} (0x{:02x})  click-haptics L{} (0x{:02x})  rapid-trigger L{} [x=0x{:02x}]",
        b.actuation(),
        b.act,
        b.haptics(),
        b.hap,
        b.rapid_trigger(),
        b.x
    )
}

fn stored_note<T>(c: &Changed<T>, what: &str) {
    if c.wrote_onboard {
        println!("  note: stored {what} in the onboard profile; it stays after sleep.");
    }
    if c.switched_to_host {
        println!(
            "  note: switched the mouse to host mode so {what} can be set.\n        \
             Host mode can freeze the SUPERSTRIKE pointer and is lost on power-off."
        );
    }
}

fn run(a: &Args) -> Result<()> {
    validate(a)?;
    let paths = Paths::from_env();
    if a.trace {
        set_trace(Some(Arc::new(|line| eprintln!("  {line}"))));
    }
    let end = Instant::now() + Duration::try_from_secs_f64(a.wait.min(86400.0)).unwrap_or_default();
    // the lock is held until we are done, so the window and the background service can not interfere
    let (_lock, m) = loop {
        let found = device_lock(&paths.lock, Duration::from_secs(15))
            .and_then(|lock| Ok((lock, find_mouse(a.device.as_deref())?)));
        match found {
            Ok(f) => break f,
            Err(e) if Instant::now() >= end => return Err(e),
            Err(_) => sleep(Duration::from_secs(1)),
        }
    };

    let clicks = a.actuation.is_some()
        || a.haptics.is_some()
        || a.rapid_trigger.is_some()
        || a.raw_actuation.is_some()
        || a.raw_haptics.is_some();
    let dpi = a.dpi.is_some() || a.dpi_y.is_some() || a.lod.is_some();
    let changes = clicks || dpi || a.rate.is_some();

    if let Some(o) = a.onboard {
        if o != Onboard::Status {
            m.set_mode(if o == Onboard::Host { Mode::Host } else { Mode::Onboard })?;
        }
        println!("{}", mode_line(&m)?);
        if !changes && !a.save && !a.apply {
            return Ok(());
        }
    }
    if a.apply {
        if !paths.conf.exists() {
            println!("no config file, skipping");
            return Ok(());
        }
        let cfg = Config::load(&paths.conf)
            .ok_or_else(|| Error::other(format!("{} is not a valid settings file", paths.conf.display())))?;
        cfg.apply(&m)?;
        println!("applied config: {}", cfg.to_line());
        return Ok(());
    }
    if a.dump_features {
        for f in m.features()? {
            let hidden = if f.flags & 0x40 != 0 { " [hidden]" } else { "" };
            let mark = if f.id == ANALOG_FEATURE_ID { "  <<<<< analog / HITS" } else { "" };
            let name = feature_name(f.id);
            println!("  index 0x{:02x} -> ID 0x{:04x}  v{}  {name}{hidden}{mark}", f.index, f.id, f.version);
        }
        return Ok(());
    }
    if a.rate_list {
        println!("  {}", RateInfo::describe(m.rate()?.as_ref()));
        return Ok(());
    }
    if a.dpi_list {
        let d = m.dpi()?;
        println!("  {}", DpiInfo::describe(d.as_ref()));
        if let Some(d) = d {
            println!("  {}", d.xs.iter().map(u16::to_string).collect::<Vec<_>>().join(" "));
        }
        return Ok(());
    }

    if clicks {
        let info = m.hits_info()?;
        if let Some(r) = a.raw_actuation {
            check_raw("actuation", r, info[2])?;
        }
        if let Some(r) = a.raw_haptics {
            check_raw("haptics", r, HAP_RAW_MAX)?;
        }
        let act = a.raw_actuation.or(a.actuation.map(act_to_raw));
        let hap = a.raw_haptics.or(a.haptics.map(hap_to_raw));
        let both = a.left == a.right;
        for (btn, label, on) in [(0, "left ", a.left || both), (1, "right", a.right || both)] {
            if on {
                println!("  set {}  OK", button_line(label, m.set_button(btn, act, hap, a.rapid_trigger)?));
            }
        }
    }
    let via = if a.no_host_switch { Via::Live } else { Via::Auto };
    if dpi {
        let cur = m.dpi()?.ok_or_else(|| Error::other("this device has no DPI feature"))?;
        let x = a.dpi.map_or(cur.x, |d| nearest_dpi(&cur.xs, d));
        // a new DPI is for both directions unless --dpi-y says otherwise; --lod alone changes neither
        let y = match (&cur.ys, a.dpi_y) {
            (Some(ys), Some(want)) => Some(nearest_dpi(ys, want)),
            (Some(_), None) => {
                if a.dpi.is_some() {
                    Some(x)
                } else {
                    cur.y
                }
            }
            (None, _) => None,
        };
        let res = m.set_dpi(x, y, a.lod.map(|l| l as u8), via)?;
        stored_note(&res, "DPI");
        println!("  set {}", DpiInfo::describe(Some(&res.now)));
    }
    if let Some(want) = a.rate {
        let cur = m.rate()?.ok_or_else(|| Error::other("this device has no polling-rate feature"))?;
        let (hz, lo, hi) = snap_rate(&cur.supported, want)?;
        if hz != want {
            let show = |n: Option<u32>| n.map_or("-".into(), |n| n.to_string());
            println!(
                "  note: {want} Hz is not a hardware rate; snapped to {hz} Hz (nearest supported: {} / {})",
                show(lo),
                show(hi)
            );
        }
        let res = m.set_rate(hz, via)?;
        stored_note(&res, "the polling rate");
        println!("  set {}", RateInfo::describe(Some(&res.now)));
    }
    if a.save {
        let cfg = Config::save(&m, &paths.conf, None)?;
        println!("saved config -> {} {}", paths.conf.display(), cfg.to_line());
    } else if !changes {
        println!("  {}", button_line("left ", m.read_button(0)?));
        println!("  {}", button_line("right", m.read_button(1)?));
        println!("  {}", DpiInfo::describe(m.dpi()?.as_ref()));
        println!("  {}", RateInfo::describe(m.rate()?.as_ref()));
        println!("  {}", mode_line(&m)?);
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ERROR: {e}");
            ExitCode::FAILURE
        }
    }
}

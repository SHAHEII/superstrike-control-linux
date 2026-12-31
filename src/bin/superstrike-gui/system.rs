//! The desktop around the window: systemd user services, sign-in entry, preferences, notifications.
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use superstrike_control::hidpp;
use superstrike_control::mouse::Mouse;
use superstrike_control::paths::{APPLY_UNIT, Paths, WATCH_UNIT, home};

/// `systemctl --user ...` -> (worked, output). Replaceable for the tests.
pub type Systemctl = Arc<dyn Fn(&[&str]) -> (bool, String) + Send + Sync>;

pub fn systemctl(args: &[&str]) -> (bool, String) {
    match Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).output() {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
            (o.status.success(), text.trim().to_string())
        }
        Err(e) => (false, format!("systemctl: {e}")),
    }
}

/// What the Settings and Saved settings pages show about the background service.
#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub enabled: bool,
    pub text: String,
}

fn last_line(s: &str) -> &str {
    s.lines().last().unwrap_or("?")
}

pub fn service(ctl: &Systemctl, paths: &Paths) -> Service {
    let enabled = ctl(&["is-enabled", WATCH_UNIT]).1;
    let active = ctl(&["is-active", WATCH_UNIT]).1;
    let (enabled, active) = (last_line(&enabled), last_line(&active));
    if matches!(enabled, "not-found" | "?") || enabled.contains("not found") || enabled.contains("No such file") {
        return Service { enabled: false, text: "service: not installed - install the package again".into() };
    }
    let mut text = format!("service: {active}, {enabled}");
    let status =
        fs::read(&paths.watch_status).ok().and_then(|s| serde_json::from_slice::<serde_json::Value>(&s).ok());
    if let Some(st) = status {
        if let Some(s) = st["state"].as_str() {
            text += &format!(" · watcher: {s}");
        }
        let last = &st["last_apply"];
        if let (Some(t), Some(why)) = (last["time"].as_f64(), last["reason"].as_str()) {
            let time = chrono::DateTime::from_timestamp(t as i64, 0).map(|t| t.with_timezone(&chrono::Local));
            let time = time.map_or("?".into(), |t| t.format("%H:%M:%S").to_string());
            text += &format!(" · last re-apply {time} ({why})");
        }
        if let Some(e) = st["last_error"].as_str() {
            text += &format!(" · last error: {e}");
        }
    }
    // "enabled-runtime", "static", "linked" etc. are not what our switch does; an enabled link anywhere is
    Service { enabled: enabled == "enabled", text }
}

// ---------------------------------------------------------------- sign-in entry
fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Absolute command for this program (menu and sign-in entries must not depend on PATH).
fn launcher() -> String {
    if let Some(l) = std::env::var_os("SUPERSTRIKE_LAUNCHER") {
        return l.to_string_lossy().into_owned();
    }
    let me = std::env::current_exe().unwrap_or_else(|_| "superstrike-gui".into());
    // NixOS: the store path changes with every update, /run/current-system/sw/bin does not
    let stable = me.starts_with("/nix/store").then(|| on_path("superstrike-gui")).flatten();
    let p = stable.filter(|p| !p.starts_with("/nix/store")).unwrap_or(me).display().to_string();
    if p.contains([' ', '"', '$', '`', '\\']) {
        let escaped: String =
            p.chars().flat_map(|c| if "\"$`\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
        return format!("\"{escaped}\"");
    }
    p
}

pub fn set_autostart(paths: &Paths, on: bool) -> io::Result<()> {
    let f = &paths.autostart;
    if !on {
        return match fs::remove_file(f) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    fs::create_dir_all(f.parent().unwrap_or(Path::new("/")))?;
    fs::write(
        f,
        format!(
            "[Desktop Entry]\nType=Application\nName=SUPERSTRIKE Control (tray)\n\
             Comment=Start SUPERSTRIKE Control minimized to the system tray\nExec={} --tray\n\
             Icon=superstrike-gui\nTerminal=false\nX-GNOME-Autostart-enabled=true\nX-KDE-autostart-after=panel\n",
            launcher()
        ),
    )
}

// ---------------------------------------------------------------- preferences
/// "Keep running when I close the window". The file format is the one the Python version (Qt) used.
pub fn close_to_tray(paths: &Paths) -> bool {
    fs::read_to_string(&paths.gui_conf)
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("close_to_tray=").map(|v| v.trim() != "false")))
        .unwrap_or(true)
}

pub fn set_close_to_tray(paths: &Paths, on: bool) -> io::Result<()> {
    fs::create_dir_all(paths.gui_conf.parent().unwrap_or(Path::new("/")))?;
    fs::write(&paths.gui_conf, format!("[General]\nclose_to_tray={on}\n"))
}

// ---------------------------------------------------------------- notifications
fn spawn<S: AsRef<OsStr>>(program: &str, args: &[S]) -> bool {
    let child =
        Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    match child {
        Ok(mut c) => {
            std::thread::spawn(move || c.wait()); // no zombie
            true
        }
        Err(_) => false,
    }
}

pub fn notify(title: &str, body: &str) -> bool {
    spawn("notify-send", &["-a", "SUPERSTRIKE Control", "-i", "superstrike-gui", title, body])
}

/// A visible error even when started from the app menu, where nobody sees a terminal.
pub fn notify_failure(msg: &str, log: &Path) {
    crate::log::error(msg);
    eprintln!("{msg}");
    let body = format!("{msg}\n\nDetails: {}\nRun 'superstrike-gui --diagnose' in a terminal.", log.display());
    let title = "SUPERSTRIKE Control failed to start";
    let _ = notify(title, &body)
        || spawn("kdialog", &["--title", title, "--error", &body])
        || spawn("zenity", &["--error", "--title", title, "--text", &body]);
}

// ---------------------------------------------------------------- --diagnose
/// Plain-text report for when something does not work. Needs no display.
pub fn diagnose(paths: &Paths, mut out: impl FnMut(String)) {
    let ok = |b: bool| if b { "OK  " } else { "FAIL" };
    out("SUPERSTRIKE Control diagnostics".into());
    out(format!("  app           {} (Rust)", superstrike_control::VERSION));
    out(format!("  program       {}", std::env::current_exe().map_or("?".into(), |p| p.display().to_string())));
    for k in
        ["XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP", "WAYLAND_DISPLAY", "DISPLAY", "SLINT_BACKEND", "XDG_RUNTIME_DIR"]
    {
        out(format!("  {k:<20}{}", std::env::var(k).unwrap_or("(unset)".into())));
    }
    for name in ["superstrike-gui", "superstrike-hits", "superstrike-watch"] {
        out(format!("  {name:<20}{}", on_path(name).map_or("not in PATH".into(), |p| p.display().to_string())));
    }
    let mut entries: Vec<PathBuf> = std::env::var("XDG_DATA_DIRS")
        .unwrap_or("/usr/local/share:/usr/share".into())
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join("applications/superstrike-gui.desktop"))
        .chain([home().join(".local/share/applications/superstrike-gui.desktop"), paths.autostart.clone()])
        .filter(|f| f.exists())
        .collect();
    entries.dedup();
    if entries.is_empty() {
        out("  desktop file  (none found)".into());
    }
    for f in entries {
        let text = fs::read_to_string(&f).unwrap_or_default();
        let exec = text.lines().find_map(|l| l.strip_prefix("Exec=")).unwrap_or("");
        let program = exec.split_whitespace().next().unwrap_or("").trim_matches('"');
        let found =
            if program.starts_with('/') { is_executable(Path::new(program)) } else { on_path(program).is_some() };
        out(format!("  desktop file  {}  Exec={exec}  -> {} launchable", f.display(), ok(found)));
    }
    let log = crate::log::path(&paths.cache);
    match fs::read(&log) {
        Ok(t) => {
            out(format!("  log file      {}", log.display()));
            let t = String::from_utf8_lossy(&t).into_owned();
            let lines: Vec<_> = t.lines().collect();
            for l in &lines[lines.len().saturating_sub(8)..] {
                out(format!("                | {l}"));
            }
        }
        Err(_) => out(format!("  log file      {} (none yet)", log.display())),
    }
    let nodes = hidpp::logitech_nodes();
    if nodes.is_empty() {
        out("  hidraw        no Logitech hidraw nodes (receiver unplugged?)".into());
    }
    for (p, pid) in nodes {
        let access = fs::OpenOptions::new().read(true).write(true).open(&p).is_ok();
        out(format!(
            "  hidraw        {} 046d:{pid:04x} HID++={} read/write={}",
            p.display(),
            hidpp::is_hidpp_node(&p),
            ok(access)
        ));
    }
    for r in ["42-logitech-superstrike.rules", "43-superstrike-autoapply.rules"] {
        let dirs = ["/etc/udev/rules.d", "/usr/lib/udev/rules.d", "/lib/udev/rules.d"];
        let found = dirs.iter().map(|d| Path::new(d).join(r)).find(|p| p.exists());
        out(format!(
            "  udev rule     {} {}",
            ok(found.is_some()),
            found.map_or(r.into(), |p| p.display().to_string())
        ));
    }
    for u in [WATCH_UNIT, APPLY_UNIT] {
        let (en, ac) = (systemctl(&["is-enabled", u]).1, systemctl(&["is-active", u]).1);
        out(format!("  {u:<27} enabled={} active={}", last_line(&en), last_line(&ac)));
    }
    let read = |p: &Path| fs::read_to_string(p).map_or("(none)".into(), |s| s.trim().to_string());
    out(format!("  watcher status {}", read(&paths.watch_status)));
    out(format!("  saved config  {}: {}", paths.conf.display(), read(&paths.conf)));
    match hidpp::device_lock(&paths.lock, std::time::Duration::from_secs(5)).and_then(|_l| read_mouse()) {
        Ok(s) => out(format!("  mouse         OK   {s}")),
        Err(e) => out(format!("  mouse         FAIL {e}")),
    }
}

fn read_mouse() -> hidpp::Result<String> {
    let m: Mouse = hidpp::find_mouse(None)?;
    let name = m.name().unwrap_or("?".into());
    let mode = m.mode()?.map_or("none".into(), |m| m.to_string());
    let dpi = m.dpi()?.map_or("?".into(), |d| d.x.to_string());
    let rate = m.rate()?.and_then(|r| r.hz).map_or("?".into(), |h| h.to_string());
    Ok(format!("{name}, {} slot {:#x}, profile mode {mode}, DPI {dpi}, rate {rate} Hz", m.dev.path, m.idx))
}

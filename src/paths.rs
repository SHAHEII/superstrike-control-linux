//! Every file the programs use, in one place (so tests can point them at a temporary folder).
//! The names are the same as in the Python versions, so existing settings keep working.
use std::env;
use std::path::PathBuf;

pub const WATCH_UNIT: &str = "superstrike-watch.service";
pub const APPLY_UNIT: &str = "superstrike-apply.service";

#[derive(Clone, Debug)]
pub struct Paths {
    /// Saved settings (JSON).
    pub conf: PathBuf,
    /// Exists = superstrike-apply.service may re-apply the settings at sign-in / plug-in.
    pub autoapply: PathBuf,
    /// Logs and backups of anything we repair on the mouse.
    pub cache: PathBuf,
    /// "Start with my computer" entry.
    pub autostart: PathBuf,
    /// Window preferences.
    pub gui_conf: PathBuf,
    /// One HID++ transaction at a time, across all our programs.
    pub lock: PathBuf,
    /// Written by the background service, shown in the window.
    pub watch_status: PathBuf,
    /// Second start of the window -> show the first one.
    pub gui_socket: PathBuf,
}

pub fn home() -> PathBuf {
    env::var_os("HOME").filter(|h| !h.is_empty()).map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

impl Paths {
    pub fn from_env() -> Self {
        let home = home();
        let cache = home.join(".cache/superstrike");
        let config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let runtime = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_dir());
        let run = runtime.clone().unwrap_or_else(|| cache.clone());
        Self {
            conf: home.join(".config/superstrike-hits.conf"),
            autoapply: home.join(".config/superstrike-hits.autoapply"),
            autostart: config_home.join("autostart/superstrike-gui.desktop"),
            gui_conf: config_home.join("superstrike/superstrike-gui.conf"),
            lock: if runtime.is_some() { run.join("superstrike.lock") } else { cache.join("device.lock") },
            watch_status: run.join("superstrike-watch.status"),
            gui_socket: run.join("superstrike-gui.sock"),
            cache,
        }
    }

    /// Everything below one folder, for tests.
    pub fn in_dir(dir: &std::path::Path) -> Self {
        Self {
            conf: dir.join("superstrike-hits.conf"),
            autoapply: dir.join("autoapply"),
            cache: dir.join("cache"),
            autostart: dir.join("autostart/superstrike-gui.desktop"),
            gui_conf: dir.join("superstrike-gui.conf"),
            lock: dir.join("lock"),
            watch_status: dir.join("watch.status"),
            gui_socket: dir.join("gui.sock"),
        }
    }
}

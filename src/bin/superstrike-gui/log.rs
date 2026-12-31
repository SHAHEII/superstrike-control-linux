//! ~/.cache/superstrike/gui.log, with two old copies kept.
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX: u64 = 512 * 1024;

static LOG: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);

fn open(path: &Path) -> Option<File> {
    OpenOptions::new().create(true).append(true).open(path).ok()
}

pub fn path(cache: &Path) -> PathBuf {
    cache.join("gui.log")
}

pub fn init(cache: &Path) {
    let _ = fs::create_dir_all(cache);
    let p = path(cache);
    *LOG.lock().unwrap() = open(&p).map(|f| (p, f));
}

pub fn write(level: &str, msg: &str) {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some((path, file)) = log.as_mut() else { return };
    if file.metadata().is_ok_and(|m| m.len() > MAX) {
        let old = |n: u8| path.with_extension(format!("log.{n}"));
        let _ = fs::rename(old(1), old(2));
        let _ = fs::rename(&*path, old(1));
        match open(path) {
            Some(f) => *file = f,
            None => return,
        }
    }
    let _ = writeln!(file, "{} {level} {msg}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f"));
}

pub fn info(msg: &str) {
    write("INFO", msg);
}

pub fn error(msg: &str) {
    write("ERROR", msg);
}

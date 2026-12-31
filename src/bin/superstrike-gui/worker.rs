//! Slow work (the mouse, systemctl) on background threads, so the window never freezes.
//!
//! A job runs on the worker and gives back a closure, which then runs on the window's thread.
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use superstrike_control::hidpp::{self, Error, Kind, Result};
use superstrike_control::mouse::Mouse;

use crate::app::App;
use crate::tray::Command;

pub type Then = Box<dyn FnOnce(&Rc<App>) + Send>;

/// What arrives on the window's thread.
pub enum Message {
    Done {
        result: Result<Then>,
        key: Option<&'static str>,
        quiet: bool,
    },
    Trace(String),
    Warning(String),
    Tray(Command),
    /// A second start of the program: show the window of this one.
    Show,
}

/// Sends messages to the window's thread and wakes it up.
#[derive(Clone)]
pub struct Post {
    tx: Sender<Message>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Post {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> (Self, Receiver<Message>) {
        let (tx, rx) = channel();
        (Self { tx, wake: Arc::new(wake) }, rx)
    }
    pub fn send(&self, m: Message) {
        if self.tx.send(m).is_ok() {
            (self.wake)();
        }
    }
}

pub type Open = Arc<dyn Fn(Option<PathBuf>) -> Result<Mouse> + Send + Sync>;

/// The worker's side of the connection.
pub struct Link {
    pub mouse: Option<Mouse>,
    pub open: Open,
}

impl Link {
    pub fn mouse(&self) -> Result<&Mouse> {
        self.mouse.as_ref().ok_or_else(|| Error::new(Kind::NotFound, "Not connected"))
    }
}

pub struct Job {
    pub work: Box<dyn FnOnce(&mut Link) -> Result<Then> + Send>,
    pub key: Option<&'static str>,
    pub quiet: bool,
}

fn panic_text(e: Box<dyn Any + Send>) -> String {
    e.downcast_ref::<String>().cloned().or(e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or("?".into())
}

/// One thread, one job at a time. `lock` = the file that keeps our other programs off the mouse meanwhile.
pub fn start(open: Open, lock: Option<PathBuf>, post: Post) -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    std::thread::spawn(move || {
        let mut link = Link { mouse: None, open };
        for job in rx {
            let run = AssertUnwindSafe(|| {
                let _guard = match &lock {
                    Some(l) => Some(hidpp::device_lock(l, Duration::from_secs(15))?),
                    None => None,
                };
                (job.work)(&mut link)
            });
            let result =
                catch_unwind(run).unwrap_or_else(|e| Err(Error::other(format!("internal error: {}", panic_text(e)))));
            post.send(Message::Done { result, key: job.key, quiet: job.quiet });
        }
    });
    tx
}

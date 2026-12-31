//! superstrike-gui: the window and the tray icon.
//!
//!   --tray      start hidden in the system tray (used by "Start with my computer")
//!   --mock      use a simulated mouse
//!   --diagnose  print a report about the program, the mouse and the services, then exit
mod app;
mod log;
mod system;
#[cfg(test)]
mod tests;
mod tray;
mod worker;

use std::cell::RefCell;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use superstrike_control::hidpp::find_mouse;
use superstrike_control::mock::MockMouse;
use superstrike_control::paths::Paths;

use app::{App, Setup};
use tray::TrayIcon;
use worker::{Message, Post};

slint::include_modules!();

#[derive(Parser)]
#[command(
    name = "superstrike-gui",
    version,
    about = "SUPERSTRIKE Control: settings for the Logitech G PRO X2/X3 SUPERSTRIKE"
)]
struct Args {
    /// Start hidden in the system tray
    #[arg(long)]
    tray: bool,
    /// Use a simulated mouse (settings go to a temporary folder)
    #[arg(long)]
    mock: bool,
    /// Print a report about the program, the mouse and the services, then exit
    #[arg(long)]
    diagnose: bool,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn drain() {
    if let Some(app) = APP.with(|a| a.borrow().clone()) {
        app.drain();
    }
}

/// True if another copy is running; it was asked to show its window.
fn already_running(paths: &Paths, tray: bool) -> bool {
    let Ok(mut s) = UnixStream::connect(&paths.gui_socket) else { return false };
    s.write_all(if tray { b"tray" } else { b"show" }).is_ok()
}

fn listen_for_second_start(paths: &Paths, post: Post) {
    let _ = fs::remove_file(&paths.gui_socket); // left over from a crash: nobody answered
    let Ok(listener) = UnixListener::bind(&paths.gui_socket) else { return };
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 4];
            if s.read_exact(&mut buf).is_ok() && &buf == b"show" {
                post.send(Message::Show);
            }
        }
    });
}

fn start(args: &Args, paths: Paths) -> Result<(), slint::PlatformError> {
    let (post, messages) = Post::new(|| {
        let _ = slint::invoke_from_event_loop(drain);
    });
    let mock = args.mock.then(MockMouse::default);
    if mock.is_none() {
        listen_for_second_start(&paths, post.clone());
    }
    slint::BackendSelector::new().select()?;
    slint::set_xdg_app_id("superstrike-gui")?;
    let app = App::new(Setup {
        systemctl: if args.mock { Arc::new(|_| (true, "disabled".into())) } else { Arc::new(system::systemctl) },
        mock: args.mock,
        open: match mock {
            Some(m) => Arc::new(move |_| Ok(m.open())),
            None => Arc::new(|device| find_mouse(device.as_deref())),
        },
        tray: TrayIcon::start(post.clone()),
        paths: paths.clone(),
        post,
        messages,
    })?;
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    if !args.tray {
        app.show_window();
    } else if !app.tray_visible() {
        // The desktop's panel may still be starting. Without any tray nobody could find us, so open the window.
        slint::Timer::single_shot(Duration::from_secs(20), || {
            if let Some(app) = APP.with(|a| a.borrow().clone())
                && !app.tray_visible()
            {
                app.show_window();
            }
        });
    }
    let result = slint::run_event_loop_until_quit();
    APP.with(|a| a.borrow_mut().take());
    if !args.mock {
        let _ = fs::remove_file(&paths.gui_socket);
    }
    result
}

fn main() -> ExitCode {
    let args = Args::parse();
    let mut paths = Paths::from_env();
    if args.diagnose {
        system::diagnose(&paths, |l| println!("{l}"));
        return ExitCode::SUCCESS;
    }
    if args.mock {
        // never the user's real settings
        paths = Paths::in_dir(&std::env::temp_dir().join(format!("superstrike-mock-{}", std::process::id())));
    }
    log::init(&paths.cache);
    let version = superstrike_control::VERSION;
    log::info(&format!("starting superstrike-gui {version}{}", if args.tray { " in the tray" } else { "" }));
    std::panic::set_hook(Box::new(|p| {
        log::error(&format!("panic: {p}"));
        eprintln!("{p}");
    }));
    if !args.mock && already_running(&paths, args.tray) {
        log::info("already running - asked the existing window to show itself");
        println!("SUPERSTRIKE Control is already running.");
        return ExitCode::SUCCESS;
    }
    match start(&args, paths.clone()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            system::notify_failure(&format!("The window could not be opened: {e}"), &log::path(&paths.cache));
            ExitCode::FAILURE
        }
    }
}

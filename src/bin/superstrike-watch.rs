//! superstrike-watch: re-apply the saved settings after sleep / reconnect / resume (systemd user service).
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use superstrike_control::paths::Paths;
use superstrike_control::watch::{RealWorld, Watcher};

#[derive(Parser)]
#[command(
    name = "superstrike-watch",
    version,
    about = "Re-apply saved SUPERSTRIKE settings after sleep/reconnect/resume"
)]
struct Args {
    /// Seconds between safety-net checks of the live settings against the saved ones (0 = off)
    #[arg(long, value_name = "SEC", default_value_t = 30.0)]
    verify_interval: f64,
    /// Apply the saved config once and exit
    #[arg(long)]
    once: bool,
    /// Print the last status written by the running service
    #[arg(long)]
    status: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let paths = Paths::from_env();
    if args.status {
        match std::fs::read_to_string(&paths.watch_status) {
            Ok(s) => println!("{s}"),
            Err(_) => println!("no status yet (service not running?)"),
        }
        return ExitCode::SUCCESS;
    }
    let every = Duration::try_from_secs_f64(args.verify_interval).ok().filter(|d| !d.is_zero());
    let mut w = Watcher::new(RealWorld, paths, every);
    if args.once {
        return if w.apply_now("manual --once") { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    w.run()
}

//! SUPERSTRIKE Control: everything except the window.
//!
//! * [`hidpp`]  finding the mouse and talking HID++ 2.0 to it over hidraw
//! * [`mouse`]  the features we use: click settings, DPI, polling rate, onboard profiles, battery
//! * [`config`] the saved settings file and re-applying it
//! * [`watch`]  the background service that puts settings back after sleep / reconnect
//! * [`mock`]   a simulated mouse for the tests and `superstrike-gui --mock`

pub mod config;
pub mod hidpp;
pub mod mock;
pub mod mouse;
pub mod paths;
pub mod watch;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

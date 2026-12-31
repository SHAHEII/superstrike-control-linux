//! The backend against the simulated mouse (real transport code over a socket pair).
use std::fs;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use superstrike_control::config::{Button, Config, Dpi, Part};
use superstrike_control::hidpp::{Device, Kind, is_hidpp_descriptor, probe, set_trace};
use superstrike_control::mock::*;
use superstrike_control::mouse::*;

fn setup() -> (MockMouse, Mouse) {
    let mock = MockMouse::default();
    let m = mock.open();
    (mock, m)
}

fn with(model: Model) -> (MockMouse, Mouse) {
    let mock = MockMouse::new(model);
    let m = mock.open();
    (mock, m)
}

fn calls(mock: &MockMouse, id: u16, func: u8) -> Vec<[u8; 8]> {
    mock.look().calls.iter().filter(|c| c.0 == id && c.1 == func).map(|c| c.2).collect()
}

fn dpi_cfg(x: u16, hz: Option<u32>) -> Config {
    Config { dpi: Some(Dpi { x, y: Some(x), lod: Some(2) }), polling_hz: hz, ..Default::default() }
}

fn unhex(s: &str) -> Vec<u8> {
    let s: String = s.split_whitespace().collect();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn levels_and_mapping() {
    let (mock, m) = setup();
    assert_eq!(m.hits, 0x0C);
    assert_eq!(m.hits_info().unwrap(), [0x00, 0x03, 0x28, 0x14, 0x14, 0x01]);
    let b = m.read_button(0).unwrap();
    assert_eq!((b.actuation(), b.haptics(), b.rapid_trigger()), (5, 3, 2));
    m.set_button(0, Some(act_to_raw(1)), Some(hap_to_raw(1)), Some(1)).unwrap();
    assert_eq!(mock.look().clicks[0], [0x04, 0x05, 0x00]); // rapid level 1 keeps flag bit 0 of x=0x09
    m.set_button(1, Some(act_to_raw(10)), Some(hap_to_raw(6)), Some(5)).unwrap();
    assert_eq!(mock.look().clicks[1], [0x28, 0x15, 0x14]);
    assert_eq!(m.name().unwrap(), "PRO X3 SUPERSTRIKE");
}

#[test]
fn range_checks() {
    let (_mock, m) = setup();
    assert!(m.set_button(0, None, None, Some(0)).is_err());
    assert!(m.set_button(0, None, None, Some(6)).is_err());
    assert!(check_raw("actuation", 0x2C, 0x28).is_err());
    assert!(check_raw("haptics", 0x05, 0x14).is_err());
    assert!(check_raw("haptics", 0x14, 0x14).is_ok());
}

#[test]
fn error_replies_are_fast() {
    let (_mock, m) = setup();
    let t = Instant::now();
    let e = m.set_button(0, Some(0x30), None, None).unwrap_err();
    assert_eq!(e.kind, Kind::Refused(2));
    assert!(e.msg.contains("INVALID_ARGUMENT"));
    assert!(m.dev.ping(3).is_err()); // empty receiver slot -> HID++ 1.0 error
    assert!(t.elapsed() < Duration::from_millis(500));
}

#[test]
fn dpi_extended() {
    let (mock, m) = setup();
    let d = m.dpi().unwrap().unwrap();
    assert_eq!((d.feature, d.x, d.y, d.lod), (0x2202, 800, Some(800), Some(2)));
    assert_eq!((d.xs[0], d.xs[d.xs.len() - 1], d.xs.len()), (100, 32000, 639));
    assert!(d.xs.contains(&1650));
    let r = m.set_dpi(1600, Some(3200), Some(0), Via::Auto).unwrap();
    assert_eq!(mock.look().dpi, (1600, 3200, 0));
    assert_eq!(r.now.y, Some(3200));
    for bad in [1234, 50, 40000] {
        assert!(m.set_dpi(bad, None, None, Via::Auto).unwrap_err().msg.contains("not allowed"));
    }
    assert!(m.set_dpi(800, Some(1234), None, Via::Auto).is_err());
    assert!(m.set_dpi(800, Some(800), Some(5), Via::Auto).is_err());
    assert_eq!(nearest_dpi(&d.xs, 1234), 1250);
    assert_eq!(nearest_dpi(&d.xs, 0xFFFF), 32000);
}

#[test]
fn dpi_legacy_2201() {
    let (mock, m) = with(Model { dpi_feature: Some(0x2201), ..Default::default() });
    let d = m.dpi().unwrap().unwrap();
    assert_eq!((d.feature, &d.xs[..], d.y), (0x2201, &[200, 400, 800, 1600][..], None));
    m.set_dpi(400, None, None, Via::Auto).unwrap();
    assert_eq!(mock.look().dpi.0, 400);
    assert!(m.set_dpi(500, None, None, Via::Auto).is_err());
}

#[test]
fn missing_features_are_reported() {
    let (_mock, m) = with(Model { dpi_feature: None, rate_feature: None, ..Default::default() });
    assert!(m.dpi().unwrap().is_none() && m.rate().unwrap().is_none());
    assert!(m.set_dpi(800, None, None, Via::Auto).is_err());
    assert!(m.set_rate(1000, Via::Auto).is_err());
}

#[test]
fn config_roundtrip() {
    let (mock, m) = setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new/folder/c.conf");
    m.set_button(0, Some(0x0C), Some(0x10), Some(4)).unwrap();
    m.set_dpi(2400, Some(2400), Some(1), Via::Auto).unwrap();
    let cfg = Config::save(&m, &path, None).unwrap();
    let b = Button { actuation: Some(3), haptics: Some(5), rapid_trigger: Some(4) };
    assert_eq!((cfg.left, cfg.dpi.unwrap().x), (Some(b), 2400));
    mock.fw().clicks[0] = [0x28, 0x09, 0x00];
    mock.fw().dpi = (800, 800, 2);
    Config::load(&path).unwrap().apply(&m).unwrap();
    assert_eq!((mock.look().clicks[0], mock.look().dpi), ([0x0C, 0x11, 0x10], (2400, 2400, 1)));
    // an old upstream config (no rapid_trigger / dpi) still applies
    let old = r#"{"left": {"actuation": 7, "haptics": 2}, "right": {"actuation": 7, "haptics": 2}}"#;
    fs::write(&path, old).unwrap();
    Config::load(&path).unwrap().apply(&m).unwrap();
    assert_eq!((mock.look().clicks[0][0], mock.look().clicks[0][2], mock.look().dpi), (0x1C, 0x04, (2400, 2400, 1)));
    fs::write(&path, r#"{"left": {"actuation": 11}}"#).unwrap();
    assert!(Config::load(&path).unwrap().apply(&m).is_err());
}

/// Written by the Python version 1.1.0; must load and come out the same.
#[test]
fn python_config_is_compatible() {
    let text = "{\n  \"left\": {\n    \"actuation\": 7,\n    \"haptics\": 5,\n    \"rapid_trigger\": 2\n  },\n  \"right\": {\n    \"actuation\": 7,\n    \"haptics\": 5,\n    \"rapid_trigger\": 2\n  },\n  \"dpi\": {\n    \"x\": 1600,\n    \"y\": null,\n    \"lod\": 1\n  },\n  \"polling_hz\": 1000\n}";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.conf");
    fs::write(&path, text).unwrap();
    let cfg = Config::load(&path).unwrap();
    cfg.write(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    for bad in ["", "{}", "[]", "{\"dpi\": 5}", "{\"polling_hz\": "] {
        fs::write(&path, bad).unwrap();
        assert!(Config::load(&path).is_none(), "{bad:?}");
    }
}

#[test]
fn saving_keeps_a_symlink_and_unknown_keys() {
    let (_mock, m) = setup();
    let dir = tempfile::tempdir().unwrap();
    let (real, link) = (dir.path().join("dotfiles.conf"), dir.path().join("c.conf"));
    fs::write(&real, r#"{"dpi": {"x": 1600, "y": 1600, "lod": 2}, "note": "mine"}"#).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    Config::save(&m, &link, Some(&[Part::Left])).unwrap();
    assert!(link.is_symlink());
    assert!(fs::read_to_string(&real).unwrap().contains("\"note\": \"mine\""));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2); // no temporary file left
}

#[test]
fn feature_table() {
    let (mock, m) = setup();
    let ids: Vec<_> = m.features().unwrap().iter().map(|f| f.id).collect();
    assert_eq!(ids, mock.look().features);
}

#[test]
fn battery() {
    let (mock, m) = setup();
    let b = m.battery().unwrap().unwrap();
    assert_eq!((b.percent, b.low, b.charging), (Some(72), false, false));
    mock.fw().battery = 9;
    assert!(m.battery().unwrap().unwrap().low);
}

#[test]
fn checksum() {
    assert_eq!(crc16(b"123456789"), 0x29B1);
}

/// Live 0x2202 fn6 is refused with error 5 in onboard mode; Auto writes the format-8 profile instead.
#[test]
fn x3_dpi_error5_reproduced_and_fixed() {
    let (mock, m) = setup();
    assert_eq!(m.mode().unwrap(), Some(Mode::Onboard));
    let e = m.set_dpi(1600, Some(1600), Some(2), Via::Live).unwrap_err();
    assert_eq!(e.code(), Some(5));
    assert!(e.msg.contains("onboard-profile mode"));
    assert_eq!(mock.look().dpi.0, 800);
    let before = calls(&mock, 0x2202, 6).len();
    let r = m.set_dpi(1600, Some(1600), Some(2), Via::Auto).unwrap();
    assert!(r.wrote_onboard && !r.switched_to_host);
    assert_eq!((r.now.x, m.mode().unwrap()), (1600, Some(Mode::Onboard)));
    assert_eq!(calls(&mock, 0x2202, 6).len(), before);
    assert_eq!(parse_ext_profile(&mock.look().profile).unwrap().dpi_index, 1);
    mock.fw().sleep_and_wake(Wake::Silent);
    assert_eq!((mock.look().dpi.0, mock.look().mode), (1600, 1));
}

#[test]
fn host_mode_live_writes_and_is_lost_on_sleep() {
    let (mock, m) = setup();
    let r = m.set_dpi(1600, Some(1600), Some(2), Via::Host).unwrap();
    assert!(r.switched_to_host && !r.wrote_onboard);
    assert_eq!((mock.look().mode, r.now.x), (2, 1600));
    assert_eq!(calls(&mock, 0x2202, 6).last().unwrap()[..6], [0x00, 0x06, 0x40, 0x06, 0x40, 0x02]);
    assert!(!m.set_dpi(800, None, None, Via::Host).unwrap().switched_to_host);
    m.set_dpi(1600, None, None, Via::Host).unwrap();
    mock.fw().sleep_and_wake(Wake::Silent);
    assert_eq!((mock.look().dpi.0, mock.look().mode), (800, 1)); // the profile was not changed
}

#[test]
fn unknown_profile_format_falls_back_to_host() {
    let (mock, m) = with(Model { profile_format: 3, ..Default::default() });
    let r = m.set_dpi(1600, Some(1600), Some(2), Via::Auto).unwrap();
    assert!(r.switched_to_host && !r.wrote_onboard);
    assert_eq!((mock.look().mode, mock.look().dpi.0), (2, 1600));
    assert!(mock.look().sector_writes.is_empty());
}

#[test]
fn trace_shows_raw_frames() {
    let (_mock, m) = setup();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    set_trace(Some(Arc::new(move |l| sink.lock().unwrap().push(l.to_string()))));
    m.read_button(0).unwrap();
    set_trace(None);
    let lines = lines.lock().unwrap();
    assert!(lines.iter().any(|l| l.starts_with(">> 11 01 0c 2")));
    assert!(lines.iter().any(|l| l.starts_with("<< 11 01 0c 2")));
}

#[test]
fn rate_read_uses_the_wireless_link() {
    let (mock, m) = setup();
    mock.fw().rate_idx = 6; // really at 8000 Hz
    let r = m.rate().unwrap().unwrap();
    assert_eq!((r.feature, r.wired, r.hz), (0x8061, false, Some(8000)));
    assert_eq!(r.supported, RATE_EXT_HZ);
    assert!(calls(&mock, 0x8061, 2).contains(&[1, 0, 0, 0, 0, 0, 0, 0]));
}

#[test]
fn wired_mouse_uses_the_wired_rate() {
    let (mock, m) = with(Model { idx: 0xFF, ..Default::default() });
    m.set_rate(4000, Via::Auto).unwrap();
    let p = parse_ext_profile(&mock.look().profile).unwrap();
    assert_eq!((p.wired_idx, p.wireless_idx), (5, 3));
    assert!(m.rate().unwrap().unwrap().wired);
}

#[test]
fn rate_is_stored_in_the_profile() {
    let (mock, m) = setup();
    let e = m.set_rate(8000, Via::Live).unwrap_err();
    assert!(e.msg.contains("onboard-profile mode, which owns polling rate"));
    assert_eq!(mock.look().rate_idx, 3);
    let before = calls(&mock, 0x8061, 3).len();
    let r = m.set_rate(8000, Via::Auto).unwrap();
    assert!(r.now.hz == Some(8000) && r.wrote_onboard && !r.switched_to_host);
    assert_eq!((mock.look().rate_idx, mock.look().mode), (6, 1));
    assert_eq!(parse_ext_profile(&mock.look().profile).unwrap().wireless_idx, 6);
    assert_eq!(calls(&mock, 0x8061, 3).len(), before);
    for bad in [400, 3000, 9000, 0] {
        assert!(m.set_rate(bad, Via::Auto).unwrap_err().msg.contains("not a rate"));
    }
}

#[test]
fn rate_snapping() {
    let all = RATE_EXT_HZ;
    assert_eq!(snap_rate(&all, 3000).unwrap(), (2000, Some(2000), Some(4000))); // tie -> lower
    assert_eq!(snap_rate(&all, 3500).unwrap(), (4000, Some(2000), Some(4000)));
    assert_eq!(snap_rate(&all, 400).unwrap(), (500, Some(250), Some(500)));
    assert_eq!(snap_rate(&all, 99999).unwrap(), (8000, Some(8000), Some(8000)));
    assert_eq!(snap_rate(&all[..4], 8000).unwrap(), (1000, Some(1000), None));
    assert!(snap_rate(&[], 1000).is_err());
}

#[test]
fn rate_unsupported_on_this_link() {
    let (mock, m) = setup();
    mock.fw().rate_flags[1] = 0x0F;
    assert_eq!(m.rate().unwrap().unwrap().supported, [125, 250, 500, 1000]);
    assert!(m.set_rate(8000, Via::Auto).unwrap_err().msg.contains("not a rate"));
}

#[test]
fn rate_legacy_8060() {
    let (mock, m) = with(Model { rate_feature: Some(0x8060), ..Default::default() });
    let r = m.rate().unwrap().unwrap();
    assert_eq!((r.feature, &r.supported[..], r.hz), (0x8060, &[125, 250, 500, 1000][..], Some(1000)));
    m.set_rate(250, Via::Auto).unwrap();
    assert_eq!(mock.look().rate_ms, 4);
}

#[test]
fn rate_in_config() {
    let (mock, m) = setup();
    m.set_rate(4000, Via::Auto).unwrap();
    let cfg = Config::read(&m).unwrap();
    assert_eq!(cfg.polling_hz, Some(4000));
    mock.fw().rate_idx = 3;
    mock.fw().profile = factory_sector();
    cfg.apply(&m).unwrap();
    assert_eq!((mock.look().rate_idx, mock.look().mode), (5, 1));
    assert!(Config { polling_hz: Some(9000), ..Default::default() }.apply(&m).is_err());
}

// ---- 1.0.1 wrote profile data into the profile directory (sector 0) when the mouse was in host mode

/// Byte for byte what 1.0.1 left on a real PRO X3 SUPERSTRIKE.
fn damaged_directory() -> Vec<u8> {
    let mut d = factory_directory();
    d[0] = 3;
    d[2] = 1;
    d[9..14].copy_from_slice(&[0x40, 0x06, 0x40, 0x06, 0x02]);
    seal(&mut d);
    assert_eq!(d[..20], unhex("030101ff000200ff00400640060200ff000500ff"));
    assert_eq!(d[253..], [0xE8, 0x3A]);
    d
}

#[test]
fn write_from_host_mode_goes_to_the_profile_not_the_directory() {
    let (mock, m) = setup();
    m.set_mode(Mode::Host).unwrap();
    assert_eq!(m.current_sector().unwrap(), 0);
    m.set_dpi(1600, Some(1600), Some(2), Via::Auto).unwrap();
    assert_eq!(mock.look().directory, factory_directory());
    assert_eq!(mock.look().sector_writes, [1]);
    mock.fw().sleep_and_wake(Wake::Silent);
    assert_eq!(mock.look().dpi.0, 1600);
}

#[test]
fn damaged_directory_is_repaired_and_dpi_survives_sleep() {
    let (mock, mut m) = setup();
    let dir = tempfile::tempdir().unwrap();
    m.backup_dir = dir.path().join("backups");
    mock.fw().directory = damaged_directory();
    mock.fw().sleep_and_wake(Wake::Silent);
    assert_eq!((mock.look().current_sector(), mock.look().dpi.0), (ROM_SECTOR, 800)); // the bug
    dpi_cfg(1600, Some(1000)).apply(&m).unwrap();
    assert_eq!((mock.look().directory.clone(), mock.look().current_sector()), (factory_directory(), 1));
    mock.fw().sleep_and_wake(Wake::Silent);
    assert_eq!(mock.look().dpi.0, 1600);
    let backups: Vec<_> = fs::read_dir(&m.backup_dir).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(unhex(&fs::read_to_string(&backups[0]).unwrap()), damaged_directory());
}

#[test]
fn unknown_directory_is_left_alone() {
    let (mock, m) = setup();
    let mut d = factory_directory();
    d[5] = 0x42;
    seal(&mut d);
    mock.fw().directory = d;
    m.set_dpi(1600, Some(1600), Some(2), Via::Auto).unwrap();
    assert!(mock.look().sector_writes.is_empty());
    assert_eq!((mock.look().dpi.0, mock.look().mode), (1600, 2));
}

#[test]
fn profile_write_refuses_directory_and_rom() {
    let (mock, m) = setup();
    for sector in [0, 0x100, 0x101] {
        assert!(m.write_profile(sector, &factory_sector()).unwrap_err().msg.contains("refusing"));
    }
    assert!(mock.look().sector_writes.is_empty());
}

#[test]
fn reapply_does_not_rewrite_flash() {
    let (mock, m) = setup();
    let cfg = dpi_cfg(1600, Some(2000));
    cfg.apply(&m).unwrap();
    cfg.apply(&m).unwrap();
    assert_eq!(mock.look().sector_writes, [1]);
}

#[test]
fn profile_change_touches_nothing_else() {
    let (mock, m) = setup();
    let mut p = factory_sector();
    for (i, b) in p.iter_mut().enumerate().take(253).skip(29) {
        *b = i as u8; // buttons, macros, lights
    }
    seal(&mut p);
    mock.fw().profile = p.clone();
    m.set_dpi(5000, Some(4000), Some(1), Via::Auto).unwrap();
    m.set_rate(500, Via::Auto).unwrap();
    let new = mock.look().profile.clone();
    let changed: Vec<_> = (0..253).filter(|&i| new[i] != p[i]).collect();
    assert_eq!(changed, [0, 4, 5, 6, 7, 8]); // wireless rate + the default DPI slot
}

/// The mouse dozing off in the middle must be an error to retry, not a switch to host mode.
#[test]
fn falling_asleep_midway_never_switches_to_host() {
    let runs = [6, 12, 20, 30, 45].map(|n| {
        let (mock, m) = setup();
        mock.fw().sleep_after = Some(n);
        let r = std::thread::spawn(move || dpi_cfg(3200, Some(2000)).apply(&m).map_err(|e| e.kind));
        (n, mock, r)
    });
    for (n, mock, r) in runs {
        assert_eq!(r.join().unwrap(), Err(Kind::NoReply), "after {n} requests");
        let fw = mock.fw();
        assert_eq!(fw.mode, 1);
        assert_eq!(fw.directory, factory_directory());
    }
}

#[test]
fn partial_save_keeps_saved_dpi() {
    let (mock, m) = setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.conf");
    m.set_dpi(1600, Some(1600), Some(2), Via::Auto).unwrap();
    Config::save(&m, &path, None).unwrap();
    mock.fw().dpi = (800, 800, 2); // the mouse fell back, then the user changes the click feel
    m.set_button(0, Some(0x08), Some(0), Some(1)).unwrap();
    Config::save(&m, &path, Some(&[Part::Left, Part::Right])).unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!((cfg.dpi.unwrap().x, cfg.left.unwrap().actuation), (1600, Some(2)));
}

#[test]
fn drift() {
    let (mock, m) = setup();
    let cfg = Config::read(&m).unwrap();
    assert_eq!(cfg.drifted(&m).unwrap(), []);
    mock.fw().dpi = (900, 900, 2);
    mock.fw().clicks[1][0] = 0x08;
    mock.fw().rate_idx = 5;
    assert_eq!(cfg.drifted(&m).unwrap(), [Part::Right, Part::Dpi, Part::PollingRate]);
}

/// A keyboard on a Unifying receiver never answered and used to cost about 15 s per scan.
#[test]
fn silent_devices_are_skipped_fast() {
    let mock = MockMouse::default();
    mock.fw().asleep = true;
    let t = Instant::now();
    assert!(probe(&mock.open_device()).is_none());
    assert!(t.elapsed() < Duration::from_millis(1500));
    mock.fw().asleep = false;
    assert_eq!(probe(&mock.open_device()), Some((1, 0x0C)));
}

/// Real PRO X3 dongle: HID++ is on page 0xFF43; the plain mouse interface mentions 0xFF00.
#[test]
fn hidpp_descriptor_x3_dongle() {
    let ctl = unhex("0643ff0a0103a101851095067508150026ff000901810009019100c0");
    let mouse = unhex(
        "05010902a1010901a1009510750115002501050919012910810295027510160080\
         26ff7f0501093009318106950175081580257f09388106050c0a38028106c0950575\
         08150026ff000600ff09f18100c0",
    );
    let old = unhex("0600ff0901a101851095067508150026ff000901810009019100c0");
    assert!(is_hidpp_descriptor(&ctl) && is_hidpp_descriptor(&old) && !is_hidpp_descriptor(&mouse));
}

#[test]
fn changing_dpi_keeps_click_settings() {
    let (mock, m) = setup();
    m.set_button(0, Some(0x1C), Some(0x10), Some(2)).unwrap();
    m.set_dpi(2400, Some(2400), Some(2), Via::Auto).unwrap();
    assert_eq!((mock.look().dpi.0, m.read_button(0).unwrap().act), (2400, 0x1C));
    m.set_rate(500, Via::Auto).unwrap();
    m.set_mode(Mode::Host).unwrap();
    m.set_mode(Mode::Onboard).unwrap();
    assert_eq!(
        m.read_button(0).unwrap(),
        ButtonRaw { act: 0x1C, x: 0x08 | (m.read_button(0).unwrap().x & 1), hap: 0x10 }
    );
}

#[test]
fn command_line() {
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_superstrike-hits")).args(args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let help = run(&["--help"]).1;
    for opt in [
        "--get",
        "--haptics",
        "--actuation",
        "--rapid-trigger",
        "--raw-haptics",
        "--raw-actuation",
        "--left",
        "--right",
        "--dpi",
        "--dpi-y",
        "--lod",
        "--rate",
        "--rate-list",
        "--dpi-list",
        "--onboard",
        "--no-host-switch",
        "--trace",
        "--dump-features",
        "--device",
        "--save",
        "--apply",
        "--wait",
    ] {
        assert!(help.contains(opt), "{opt}");
    }
    // refused before the mouse is even looked for
    for (args, msg) in [
        (["--haptics", "7"], "haptics must be 1..6"),
        (["--actuation", "0"], "actuation must be 1..10"),
        (["--rate", "9000"], "1..8000"),
        (["--rapid-trigger", "6"], "1..5"),
    ] {
        let (ok, out) = run(&args);
        assert!(!ok && out.contains(msg), "{out}");
    }
}

/// Seen on a real X3 that was just waking up: the answer to an earlier question arrives after the next one is asked.
#[test]
fn late_answers_are_not_mixed_up() {
    use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
    let (ours, theirs) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::empty(), None).unwrap();
    let mouse = std::thread::spawn(move || {
        let (mut late, mut buf) = (None::<[u8; 20]>, [0u8; 20]);
        while matches!(rustix::io::read(&theirs, &mut buf), Ok(20)) {
            if let Some(l) = late {
                let _ = rustix::io::write(&theirs, &l);
            }
            let _ = rustix::io::write(&theirs, &buf);
            late = Some(buf);
        }
    });
    let dev = Device::from_fd("test".into(), ours);
    for n in 0..40 {
        assert_eq!(dev.call(1, 7, 1, &[n]).unwrap()[0], n, "got the answer to an earlier question");
    }
    drop(dev);
    mouse.join().unwrap();
}

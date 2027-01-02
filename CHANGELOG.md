# Changelog

## Unreleased

- The licence is now GPL-3.0 instead of MIT: anyone who passes on this app must share its source code too. 2.0.0 stays under MIT.

## 2.0.0

Rewritten in Rust, with the same window, features and settings files. New home: superstrike-control-linux.

- Native programs: no Python or Qt needed. Packages for Debian, Arch and NixOS.
- If the mouse falls asleep in the middle of a change, the change is tried again later. Before, it could end up in host mode, where settings are lost on sleep.
- The command line holds the shared lock for the whole change, so the background service can not interfere halfway.
- Changing DPI or polling rate no longer resets the click feel. The mouse does this by itself when its profile is written; the older versions put the settings back too late (found on a real PRO X3).
- A mouse that is just waking up answers late. Such an answer is no longer taken for the answer to a later question.
- A new DPI slider position is applied when you let go, anywhere on the slider.
- Checking the background service no longer blocks the window for a moment.

Versions below are the older Python app, a fork of [kazehana99k's project](https://github.com/kazehana99k/Logitech-PRO-X2-SUPERSTRIKE-Linux-haptics-actuation-control-).

## 1.1.0

New interface, made for everyday use.

- Four simple pages: Pointer speed, Click feel, Responsiveness and Settings, in plain language.
- Changes save by themselves; no Apply buttons. A slider is applied when you let go of it.
- One-click click styles (Fast / Balanced / Firm), battery level, and a clear message when the mouse isn't found.
- "Remember my settings" is one switch (it turns on both auto-apply and the background service).
- All technical tools (profile mode, raw values, feature list, log) are still there, under Advanced.
- Tests never open a window on the real desktop.

## 1.0.2

Fixes the mouse going back to 800 DPI after sleep, power-off or reboot.

- **Root cause:** in host mode the mouse reports "current profile sector" 0. 1.0.1 took that at face value and wrote DPI / polling rate into sector 0, which is the profile *directory*. The firmware then no longer found its profiles and used the read-only factory one (800 DPI) after every wake-up. The app now looks up the real profile, refuses to write profile data to sector 0 or ROM, and repairs a directory damaged by 1.0.1 (only that exact damage; the old sector is backed up to `~/.cache/superstrike/`).
- PRO X3 dongle: its control channel is on vendor page `0xFF43`, so the watcher listened to the wrong device and missed wake-ups. Fixed.
- Auto-saving no longer copies the mouse's fallback DPI over your saved DPI when you change something else. It now also works when only auto-apply is on.
- Changing DPI, polling rate or profile mode no longer resets the click settings.
- Watcher: also restores click settings, retries as soon as a sleeping mouse wakes up, and checks again 5 s after a re-apply (Solaar can push its own values). `install.sh` turns it on if auto-apply is on.
- `--apply --wait SEC`: the login service waits for the mouse instead of failing.
- Falling back to host mode now prints a warning instead of being silent.
- Faster: other Logitech devices are skipped when searching for the mouse, fixed device data is cached, and the profile is only written when it changes.
- GUI: reconnects by itself, ignores repeated Apply clicks, and does not poll systemd while hidden in the tray.

## 1.0.1

Write DPI and polling rate into the format-8 onboard profile and stay in onboard mode, instead of switching to host mode. On SUPERSTRIKE firmware, host mode can freeze the pointer while leaving the control channel up, so the app looked successful while the cursor was dead.

- Persist DPI and polling rate with a read-modify-write of the active format-8 onboard profile (HID++ `0x8100`, CRC-16/CCITT-FALSE with init `0xFFFF`), then stay onboard — the same approach G HUB uses. Only format 8 is written; the rest of the sector (buttons / macros) is copied unchanged.
- Host mode is only a fallback when the profile layout is not format 8 (or a profile write fails) and `host_mode=auto`, or when host mode is requested explicitly.
- `superstrike-watch` is a safety net, not the persistence design. It re-applies if live DPI/rate drifted from the saved config, and no longer treats onboard mode itself as a failure. It scans for the HID++ node instead of opening the reconnect listener path (which after USB re-enumeration can be a non-HID++ hidraw device).
- GUI checkbox (still on by default): "Write DPI and polling rate into the onboard profile". Unticked is a live HID++ write only (`host_mode=never`).

## 0.4.0

Previous GUI fork release: DPI, polling rate up to 8000 Hz, system tray, keep-settings watcher, Arch/CachyOS installer and NixOS module.

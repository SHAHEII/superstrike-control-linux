# SUPERSTRIKE Control for Linux

Settings for the **Logitech G PRO X2 / X3 SUPERSTRIKE** mouse on Linux, without G HUB: click feel, pointer speed (DPI)
and polling rate up to 8000 Hz. It has a simple window, a tray icon and a command line, and your settings stay after
the mouse sleeps. Written in Rust.

> [!IMPORTANT]
> **Tested on the PRO X3 SUPERSTRIKE only.** It has **not** been tested on the PRO X2 SUPERSTRIKE. The X2 uses the same
> protocol, so it should work, but nobody has confirmed it with this app yet. If you have an X2, please
> [tell us how it went](https://github.com/SHAHEII/superstrike-control-linux/issues).

![Pointer speed](screenshots/screenshot-speed.png)
![Click feel](screenshots/screenshot-click.png)

## Credits

This app is built on the work of **[kazehana99k](https://github.com/kazehana99k)**, who reverse-engineered how the
SUPERSTRIKE's click settings work and wrote the original tool:
**[Logitech-PRO-X2-SUPERSTRIKE-Linux-haptics-actuation-control-](https://github.com/kazehana99k/Logitech-PRO-X2-SUPERSTRIKE-Linux-haptics-actuation-control-)**.
Without that project this one would not exist. [docs/PROTOCOL.md](docs/PROTOCOL.md) is kazehana99k's write-up.

Details about DPI, polling rate, rapid trigger and the X3 receiver come from
[Solaar](https://github.com/pwr-Solaar/Solaar) (PRs #3132, #3207, #3352) and
[libratbag](https://github.com/libratbag/libratbag).

Made by [SHAHEII](https://github.com/SHAHEII). The earlier Python version was coded with Grok, this Rust version with
Claude.

## Install

### Arch Linux, CachyOS, Manjaro, EndeavourOS

```bash
git clone https://github.com/SHAHEII/superstrike-control-linux.git
cd superstrike-control-linux/packaging/arch
makepkg -si
```

### Debian, Ubuntu, Linux Mint

Download the `.deb` from the [releases page](https://github.com/SHAHEII/superstrike-control-linux/releases), then:

```bash
sudo apt install ./superstrike-control_*_amd64.deb
```

Needs Debian 12, Ubuntu 24.04 or newer.

### NixOS

Add the flake and turn it on:

```nix
{
  inputs.superstrike.url = "github:SHAHEII/superstrike-control-linux";

  outputs = { nixpkgs, superstrike, ... }: {
    nixosConfigurations.my-pc = nixpkgs.lib.nixosSystem {
      modules = [
        ./configuration.nix
        superstrike.nixosModules.default
        { programs.superstrike.enable = true; }
      ];
    };
  };
}
```

<details>
<summary>Without flakes, and all options</summary>

```nix
imports = [ "${builtins.fetchTarball "https://github.com/SHAHEII/superstrike-control-linux/archive/main.tar.gz"}/nix/nixos.nix" ];
programs.superstrike.enable = true;
```

| Option in `programs.superstrike` | Default | What it does |
|---|---|---|
| `enable` | `false` | installs the app, the menu entry and the permissions for the mouse |
| `udevRules` | `true` | lets you use the mouse settings without root |
| `watcher.enable` | `true` | installs the background service |
| `watcher.autoStart` | `false` | starts it for every user, instead of with the switch in the app |
| `trayAtLogin` | `false` | starts the app in the tray for every user |

</details>

### After installing

1. **Unplug the USB receiver and plug it back in once.**
2. Open **SUPERSTRIKE Control** from the app menu.
3. In **Settings**, turn on **Remember my settings**.

<details>
<summary>Coming from the older Python version?</summary>

Remove it first, or it will be started instead of this one. In its folder, run `./install.sh --uninstall`. Your saved
settings are kept and used by this version. Then turn on *Remember my settings* and *Start with my computer* again.

</details>

## What you can change

| Page | |
|---|---|
| **Pointer speed** | DPI with a slider, one-click presets or an exact number; separate up/down speed; lift height |
| **Click feel** | *Fast*, *Balanced* or *Firm* with one click, or set click depth, vibration and release yourself, for both buttons or each one |
| **Responsiveness** | polling rate, up to 8000 Hz. Higher is smoother but uses more battery |
| **Settings** | remember my settings, start with my computer, keep running in the tray, restore |
| **Advanced** | connection, raw values, saved file, feature list and log, for troubleshooting |

Changes are saved to the mouse by themselves. Right-click the tray icon for quick settings.

## Something doesn't work?

* **"We can't find your mouse":** wake it up, and replug the receiver once after installing.
* **A setting changes back by itself:** turn on *Remember my settings*. If you also use Solaar, it can push its own saved
  values to the mouse; set the same values there or let it ignore this mouse.
* **Anything else:** run `superstrike-gui --diagnose` and put the output in an
  [issue](https://github.com/SHAHEII/superstrike-control-linux/issues).

## Command line

```bash
superstrike-hits                                 # show the current settings
superstrike-hits --dpi 1600 --rate 1000          # pointer speed and polling rate
superstrike-hits --actuation 5 --haptics 3       # click depth 1-10, vibration 1-6 (1 = off)
superstrike-hits --rapid-trigger 1 --left        # quickest release, left button only
superstrike-hits --save                          # remember what is on the mouse now
superstrike-hits --help                          # everything else
```

## How it works

DPI and polling rate are written into the profile stored in the mouse, like G HUB does, so they survive sleep. Click
settings are lost when the mouse sleeps, so a small background service (`superstrike-watch`) puts them back when the
mouse wakes up. It waits without using the processor and also repairs settings another program changed.

The service, the window and the command line take turns with the mouse, so they never get in each other's way. If the
mouse's list of profiles was damaged by version 1.0.1 of the older app (it then went back to 800 DPI after every sleep),
it is backed up and repaired the first time a setting is saved.

## Building

```bash
cargo build --release      # Rust 1.95 or newer, and the fontconfig development files
cargo test                 # uses a simulated mouse, not yours
cargo run --bin superstrike-gui -- --mock     # try the window without a mouse
```

Packages: `packaging/arch` (makepkg), `packaging/debian/build.sh` (also works in Docker), `nix build`.

## License

[GPL-3.0](LICENSE). Copyright (c) 2026 SHAHEII.

Anyone can use, share and change this app. Anyone who passes on a copy, changed or not, free or paid, must also offer the source code under the same licence. It can't be turned into a closed-source app.

The original project by kazehana99k is under the MIT licence, and its notice is kept in [NOTICE](NOTICE). Version 2.0.0 was released under MIT.

The window is made with [Slint](https://slint.dev), used under the GPL-3.0.

[![#MadeWithSlint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg)](https://madewithslint.com)

This is an independent community project. It is **not affiliated with or endorsed by Logitech**; "Logitech", "G PRO",
"SUPERSTRIKE" and "LIGHTSPEED" are trademarks of their owners. Use it at your own risk.

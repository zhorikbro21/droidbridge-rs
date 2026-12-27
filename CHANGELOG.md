# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Search button in the Pair device dialog: discovers the phone over Wi-Fi
  via mDNS (`adb mdns services` plus a native mdns-sd browse). Pairing
  services (`_adb-tls-pairing._tcp`, visible while the pairing-code dialog
  is open on the phone) fill the IP/port fields automatically — only the
  6-digit code is left to type; already-connectable services
  (`_adb-tls-connect._tcp`) get a one-click direct `adb connect`.
- Background auto-discovery: while nothing is connected, the tray quietly
  re-finds the phone every 30 s via mDNS + port cache and reconnects it
  when it changed network paths (new Wi-Fi, hotspot, fresh adb port). The
  full port scan stays exclusive to explicit Connect/Mirror. Toggle: the
  `autoDiscovery` config key or «Discover phone in background (mDNS)» in
  Settings, default on.
- Call operator («Голосовой оператор», `--call-operator` / tray item):
  voice-call bridge for an already connected phone — Python/Tk desktop UI
  plus a small Android call-audio helper (staged by
  `installer/stage-call-operator.ps1`, bundled by both the installer and
  the portable zip). Optional OpenAI gpt-live session; see
  `call_operator/README.md` and `call_operator/LIVE_PROTOCOL.md`.

### Changed

- Bundled scrcpy updated to v5.2 — hardware decoding on by default
  (d3d11va on Windows). Installer version now comes from the release tag
  (`ISCC /DMyAppVersion`) instead of the value hardcoded in the script.

### Fixed

- No more flashing console windows: release builds are now the Windows
  GUI subsystem (the tray autostart, the BT scheduled task and the
  Pair/Settings dialogs spawned from the tray no longer flash a console),
  and the scrcpy-process check launches tasklist.exe hidden. Debug
  builds and `cargo test` stay console, so CLI output remains visible
  in development.
- Tray-launched dialogs (`--settings`, `--pair`, `--call-operator`) spawn
  the exe with `CREATE_NO_WINDOW`, so debug builds (console subsystem)
  no longer pop a console window with the service log for every dialog
  opened from the tray.

## [0.1.2] - 2026-09-17

### Added

- Windows installer (Inno Setup): installs to Program Files with bundled
  adb + scrcpy, registers the Bluetooth auto-connect task, optional tray
  autostart and desktop shortcut; proper uninstaller.

## [0.1.3] - 2026-10-27

### Fixed

- scrcpy launch now passes `-s <serial>`: when the phone is listed twice
  in `adb devices` at once (our explicit `connect host:port` plus adb's
  own mDNS auto-connect `adb-…_adb-tls-connect._tcp`), scrcpy used to
  abort with "Multiple ADB devices" and the mirror never opened. The
  explicit IP:port serial is preferred, falling back to any device entry.

### Added

- Tray mirror watcher: when *Mirror automatically on every connect* is
  enabled, the mirror opens by itself whenever the phone appears on adb
  (covers adb's own mDNS auto-connect path). Max 2 tries per appearance;
  a manually closed mirror is never re-opened until the phone returns.
  (Shipped in 0.1.2, documented here.)

## [0.1.1] - 2026-09-17

### Added

- Self-installation: `--install` / `--uninstall` register and remove the
  Bluetooth auto-connect scheduled task for the running exe (no admin
  needed); also available as buttons in the Settings dialog.
- Portable distribution: the release now ships a zip with
  `droidbridge_rs.exe + adb.exe + scrcpy.exe`; the exe looks for
  adb/scrcpy in its own folder first.
- First-run convenience: starting the tray with no phone configured
  opens the Settings dialog automatically.
- UI: clearer Mirror toggle label; ASCII arrows (bundled egui font has
  no "→" glyph).

## [0.1.0] - 2026-09-17

### Added

- Project scaffold: tokio, serde, serde_json, anyhow, mdns-sd dependencies.
- CI pipeline (fmt, clippy, test, release build) and release workflow.
- Repository infrastructure: README, CHANGELOG, CONTRIBUTING, SECURITY,
  issue/PR templates, Dependabot, EditorConfig, rust-toolchain.
- PS-compatible config module (autocreates `%APPDATA%\DroidBridge\config.json`).
- adb layer: adb.exe autodetect (scrcpy-sibling first), devices parser,
  connect flow with cache → mDNS → range-scan tiers, zombie-port rejection.
- Async ephemeral-range TCP scanner (chunked, per-connect timeout, retry).
- Port cache `portcache.json` (accepts both PS JSON shapes).
- Headless CLI: `--connect`, `--mirror` (single scrcpy instance),
  `--bt-check` (Kernel-PnP event 410 guard via wevtutil, MAC filter,
  network wait up to `waitForWifiSeconds`).
- Rotating log `droidbridge.log` shared with the PowerShell original.
- Tray: menu parity, double-click = Mirror, tooltip status updates,
  named-mutex single instance.
- Pair and Settings dialogs (egui), one dialog process each; the tray
  hot-reloads the config before every action.
- Size-optimized release profile (LTO, strip, opt-level=z): ~9 MB exe.

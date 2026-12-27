//! Start the operator with the configured ADB, without connecting or scanning.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use crate::{adb, config::Config, log};

fn ui_script() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let bin = exe.parent().context("Не найдена папка DroidBridge")?;
    let relative = Path::new("call_operator").join("operator_ui.py");
    let installed = bin.join(&relative);
    if installed.is_file() {
        return Ok(installed);
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    if bin.starts_with(source.join("target")) && source.join(&relative).is_file() {
        return Ok(source.join(relative));
    }
    anyhow::bail!(
        "Не найден файл {}. Проверьте комплект установки DroidBridge.",
        installed.display()
    )
}

fn python(folder: &Path) -> Result<PathBuf> {
    for rel in ["runtime/pythonw.exe", ".venv/Scripts/pythonw.exe"] {
        let path = folder.join(rel);
        if path.is_file() {
            return Ok(path);
        }
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    for name in ["pythonw.exe", "pyw.exe"] {
        for dir in std::env::split_paths(&search).filter(|p| p.is_absolute()) {
            // Windows Store execution aliases can open the Store instead of Python.
            if dir.ends_with("Microsoft/WindowsApps") {
                continue;
            }
            let path = dir.join(name);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    anyhow::bail!("Не найден pythonw.exe. Установите полный комплект DroidBridge либо Python с Tk.")
}

/// These two queries have small output. A stale transport must not keep the UI
/// closed indefinitely. A timeout never authorizes selecting another phone.
fn query(adb: &Path, args: &[&str], deadline: Instant) -> Option<String> {
    use std::os::windows::process::CommandExt;
    if Instant::now() >= deadline {
        return None;
    }
    let mut child = Command::new(adb)
        .args(args)
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output().ok()?;
                return out
                    .status
                    .success()
                    .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned());
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn mac(value: &str) -> Option<String> {
    let compact = value.trim().replace([':', '-'], "").to_ascii_uppercase();
    (compact.len() == 12
        && compact.bytes().all(|c| c.is_ascii_hexdigit())
        && !["000000000000", "020000000000"].contains(&compact.as_str()))
    .then_some(compact)
}

fn matches_host(serial: &str, host: &str) -> bool {
    let Some((address, port)) = serial.rsplit_once(':') else {
        return false;
    };
    !host.is_empty()
        && port.parse::<u16>().is_ok()
        && address
            .trim_matches(['[', ']'])
            .eq_ignore_ascii_case(host.trim_matches(['[', ']']))
}

fn selected_serial(adb_path: &Path, cfg: &Config) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(4);
    let devices = query(adb_path, &["devices"], deadline)?;
    let candidates = adb::parse_devices(&devices)
        .into_iter()
        .filter(|(_, state)| *state == adb::DeviceState::Device);
    if cfg.device_bt_mac.trim().is_empty() {
        let mut matches =
            candidates.filter(|(serial, _)| matches_host(serial, cfg.device_host.trim()));
        let (serial, _) = matches.next()?;
        return matches.next().is_none().then_some(serial);
    }
    let target = mac(&cfg.device_bt_mac)?;
    for (serial, _) in candidates {
        let query_deadline = deadline.min(Instant::now() + Duration::from_millis(1200));
        let address = query(
            adb_path,
            &[
                "-s",
                &serial,
                "shell",
                "settings",
                "get",
                "secure",
                "bluetooth_address",
            ],
            query_deadline,
        );
        if address.as_deref().and_then(mac).as_ref() == Some(&target) {
            return Some(serial);
        }
    }
    None
}

pub fn launch(cfg: &Config) -> Result<()> {
    let script = ui_script()?;
    let folder = script.parent().context("Не найдена папка оператора")?;
    let interpreter = python(folder)?;
    if !cfg.adb_path.is_empty() {
        ensure!(
            Path::new(&cfg.adb_path).is_file(),
            "Не найден adb.exe из настроек DroidBridge: {}",
            cfg.adb_path
        );
    }
    let adb_path =
        adb::resolve_adb(cfg).context("Задайте путь к adb.exe в настройках DroidBridge")?;
    let mut cmd = Command::new(&interpreter);
    if interpreter
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(OsStr::new("pyw.exe")))
    {
        cmd.arg("-3");
    }
    cmd.arg(&script).arg("--adb").arg(&adb_path);
    if let Some(serial) = selected_serial(&adb_path, cfg) {
        cmd.arg("--serial").arg(serial);
    }
    cmd.current_dir(folder)
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
        .spawn()
        .with_context(|| format!("Не удалось запустить {}", interpreter.display()))?;
    Ok(())
}

pub fn show_error(err: &anyhow::Error) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let text = format!("{err:#}");
    log::write(&format!("call-operator: {text}"));
    let msg: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "DroidBridge — Оператор звонков"
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            msg.as_ptr(),
            title.as_ptr(),
            MB_ICONERROR | MB_OK,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_hosts_and_identifiable_mac_addresses_match() {
        assert!(matches_host("192.0.2.130:36537", "192.0.2.130"));
        assert!(!matches_host("192.0.2.130:36537", "192.0.2.13"));
        assert!(!matches_host("emulator-5554", "emulator-5554"));
        assert!(matches_host("[fd00::5]:5555", "fd00::5"));
        assert_eq!(mac("1a:2b:3c:4d:5e:6f"), mac("1A2B3C4D5E6F"));
        assert!(mac("02:00:00:00:00:00").is_none());
        assert!(mac("null").is_none());
    }
}

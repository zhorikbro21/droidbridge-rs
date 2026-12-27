//! adb.exe discovery + command wrappers + the connect flow
//! (cache → mDNS → full scan), mirroring the PowerShell original.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::Config;
use crate::portcache;
use crate::scanner;

/// A candidate adb endpoint discovered via mDNS.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

/// Which adb mDNS service a discovery result advertises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ServiceKind {
    /// `_adb-tls-pairing` — the phone shows a pairing code right now.
    Pairing,
    /// `_adb-tls-connect` — wireless debugging on, connectable directly.
    Connect,
}

/// One discovery result from either the adb mDNS backend or the
/// native mdns-sd browse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredService {
    pub kind: ServiceKind,
    /// Instance name (`adb-<id>`), for telling multiple phones apart.
    pub name: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Device,
    Offline,
    Unauthorized,
}

/// Parse `adb devices` output into (serial, state) pairs.
/// Unknown states and junk lines are skipped, like the PS original
/// (which only matches lines ending in `device`).
pub fn parse_devices(out: &str) -> Vec<(String, DeviceState)> {
    out.lines()
        .filter_map(|line| {
            let line = line.trim_end();
            if line.is_empty() || line.starts_with("List of devices") {
                return None;
            }
            let mut parts = line.split_whitespace();
            let serial = parts.next()?.to_string();
            match parts.next()? {
                "device" => Some((serial, DeviceState::Device)),
                "offline" => Some((serial, DeviceState::Offline)),
                "unauthorized" => Some((serial, DeviceState::Unauthorized)),
                _ => None,
            }
        })
        .collect()
}

/// First serial currently in `device` state (e.g. `192.168.1.5:12345`),
/// or None.
pub fn connected_device(adb: &Path) -> Result<Option<String>> {
    let out = run_adb(adb, &["devices"])?;
    Ok(parse_devices(&out)
        .into_iter()
        .find(|(_, st)| *st == DeviceState::Device)
        .map(|(serial, _)| serial))
}

/// Parse all `_adb-tls-*` services from `adb mdns services` output.
/// Deliberately not filtered by deviceHost: the phone may advertise on
/// a hotspot IP while the config names its tailnet IP.
pub fn parse_mdns_services(out: &str) -> Vec<DiscoveredService> {
    out.lines()
        .filter_map(|l| {
            let kind = if l.contains("_adb-tls-connect") {
                ServiceKind::Connect
            } else if l.contains("_adb-tls-pairing") {
                ServiceKind::Pairing
            } else {
                return None;
            };
            let mut cols = l.split_whitespace();
            let name = cols.next()?.to_string();
            // last token looks like 10.0.0.5:12345
            let tail = cols.last()?;
            let (host, port) = tail.rsplit_once(':')?;
            let port: u16 = port.parse().ok()?;
            host.parse::<std::net::IpAddr>().ok()?;
            Some(DiscoveredService {
                kind,
                name,
                host: host.to_string(),
                port,
            })
        })
        .collect()
}

/// Extract all `_adb-tls-connect` endpoints from `adb mdns services`
/// output (see [`parse_mdns_services`]).
pub fn parse_mdns_endpoints(out: &str) -> Vec<Endpoint> {
    parse_mdns_services(out)
        .into_iter()
        .filter(|s| s.kind == ServiceKind::Connect)
        .map(|s| Endpoint {
            host: s.host,
            port: s.port,
        })
        .collect()
}

/// All adb services visible via the local mdns-sd daemon — both
/// `_adb-tls-connect` and `_adb-tls-pairing` — bounded by `deadline`.
/// The adb mDNS backend is unhealthy on many Windows setups, so this
/// native browse is the reliable source. Two browses share one daemon;
/// the receivers are drained in turn.
pub fn native_mdns_browse(deadline: Duration) -> Vec<DiscoveredService> {
    let mut found = Vec::new();
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else {
        return found;
    };
    let rx_connect = daemon.browse("_adb-tls-connect._tcp.local.");
    let rx_pairing = daemon.browse("_adb-tls-pairing._tcp.local.");
    if rx_connect.is_err() && rx_pairing.is_err() {
        let _ = daemon.shutdown();
        return found;
    }
    let deadline = std::time::Instant::now() + deadline;
    while std::time::Instant::now() < deadline {
        let slice = deadline
            .saturating_duration_since(std::time::Instant::now())
            .min(Duration::from_millis(200));
        for rx in [&rx_connect, &rx_pairing] {
            let Ok(rx) = rx else { continue };
            // a closed channel just yields Err immediately: nothing left
            if let Ok(event) = rx.recv_timeout(slice) {
                push_resolved(event, &mut found);
            }
        }
    }
    let _ = daemon.shutdown();
    found
}

/// Fold one resolved mDNS event into `found`, keeping usable IPv4
/// addresses only (link-local skipped).
fn push_resolved(event: mdns_sd::ServiceEvent, found: &mut Vec<DiscoveredService>) {
    if let mdns_sd::ServiceEvent::ServiceResolved(info) = event {
        let kind = if info.get_fullname().contains("_adb-tls-pairing") {
            ServiceKind::Pairing
        } else {
            ServiceKind::Connect
        };
        for addr in info.get_addresses_v4() {
            if !addr.is_link_local() {
                found.push(DiscoveredService {
                    kind,
                    name: info
                        .get_fullname()
                        .split('.')
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    host: addr.to_string(),
                    port: info.get_port(),
                });
            }
        }
    }
}

/// Endpoints via the local mdns-sd daemon (fallback when the adb mDNS
/// backend is unhealthy). Bounded by `deadline`; unfiltered by IP for
/// the same reason as [`parse_mdns_endpoints`].
pub fn native_mdns_endpoints(deadline: Duration) -> Vec<Endpoint> {
    native_mdns_browse(deadline)
        .into_iter()
        .filter(|s| s.kind == ServiceKind::Connect)
        .map(|s| Endpoint {
            host: s.host,
            port: s.port,
        })
        .collect()
}

/// Everything the phone-side mDNS currently advertises: `adb mdns
/// services` plus a native browse, merged and deduped. Pairing services
/// sort first — they only exist while the phone's pairing dialog is
/// open, so they are the fleeting, actionable ones. Works without any
/// configured phone.
pub fn discover_services(adb: Option<&Path>, deadline: Duration) -> Vec<DiscoveredService> {
    let mut found = Vec::new();
    if let Some(adb) = adb {
        let out = run_adb(adb, &["mdns", "services"]).unwrap_or_default();
        found.extend(parse_mdns_services(&out));
    }
    found.extend(native_mdns_browse(deadline));
    found.sort_by(|a, b| {
        (a.kind, &a.host, a.port, &a.name).cmp(&(b.kind, &b.host, b.port, &b.name))
    });
    found.dedup_by(|a, b| a.kind == b.kind && a.host == b.host && a.port == b.port);
    found
}

fn run_adb(adb: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new(adb);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .with_context(|| format!("running {}", adb.display()))?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `adb pair ip:port code` — returns the combined stdout/stderr message.
pub fn pair(adb: &Path, ip: &str, port: u16, code: &str) -> Result<String> {
    let target = format!("{ip}:{port}");
    let mut cmd = Command::new(adb);
    cmd.args(["pair", &target, code]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .with_context(|| format!("running {} pair", adb.display()))?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }
    if !out.status.success() {
        anyhow::bail!("{text}");
    }
    Ok(text)
}

/// `adb connect host:port`, then verify it reached `device` state
/// (an open-but-wrong port parks as `offline` and is rejected).
/// Disconnects on failure so zombie entries do not accumulate.
/// `Ok(None)` = endpoint answered but never became a usable device.
pub fn connect_endpoint(adb: &Path, host: &str, port: u16) -> Result<Option<String>> {
    let target = format!("{host}:{port}");
    run_adb(adb, &["connect", &target])?;
    std::thread::sleep(Duration::from_secs(2));
    match connected_device(adb)? {
        Some(serial) => Ok(Some(serial)),
        None => {
            let _ = run_adb(adb, &["disconnect", &target]);
            Ok(None)
        }
    }
}

/// The cheap candidate tier shared by the interactive connect flow and
/// background auto-discovery: cached ports on the configured host plus
/// every mDNS-advertised endpoint (the phone may live on another
/// interface than deviceHost).
fn mdns_candidates(adb: &Path, cfg: &Config) -> Vec<Endpoint> {
    let mut candidates: Vec<Endpoint> = Vec::new();
    if !cfg.device_host.is_empty() {
        let host = cfg.device_host.clone();
        candidates.extend(portcache::load().into_iter().map(|port| Endpoint {
            host: host.clone(),
            port,
        }));
    }
    let mdns_out = run_adb(adb, &["mdns", "services"]).unwrap_or_default();
    candidates.extend(parse_mdns_endpoints(&mdns_out));
    candidates.extend(native_mdns_endpoints(Duration::from_secs(3)));
    candidates.sort_unstable();
    candidates.dedup();
    candidates
}

/// The full connect flow: existing device → cached port → mDNS →
/// (optionally) full range scan. Returns the connected serial on success.
pub fn connect_phone(adb: &Path, cfg: &Config, allow_scan: bool) -> Result<Option<String>> {
    if let Some(serial) = connected_device(adb)? {
        return Ok(Some(serial));
    }

    if cfg.device_host.is_empty() {
        anyhow::bail!("no phone IP configured - set deviceHost in config");
    }
    let host = cfg.device_host.clone();

    let _ = run_adb(adb, &["disconnect"]);

    let candidates = mdns_candidates(adb, cfg);
    crate::log::write(&format!(
        "candidates from cache+mdns: {}",
        candidates
            .iter()
            .map(|e| format!("{}:{}", e.host, e.port))
            .collect::<Vec<_>>()
            .join(", ")
    ));

    for ep in &candidates {
        if let Some(serial) = connect_endpoint(adb, &ep.host, ep.port)? {
            portcache::save(&[ep.port])?;
            return Ok(Some(serial));
        }
    }

    // Tier 3: full ephemeral-range scan on the configured host — but
    // only if the host is even reachable; a dead host must fail in
    // seconds, not after two full 28k-port sweeps.
    if allow_scan {
        let probe_port = portcache::load().first().copied().unwrap_or(53);
        let reachable = scanner::tcp_probe(&host, probe_port, Duration::from_millis(1200));
        if reachable {
            crate::log::write(&format!(
                "full port scan on {host} ({}-{}) started",
                cfg.port_min, cfg.port_max
            ));
            for port in scanner::scan_open_ports_blocking(&host, cfg.port_min, cfg.port_max) {
                if let Some(serial) = connect_endpoint(adb, &host, port)? {
                    portcache::save(&[port])?;
                    return Ok(Some(serial));
                }
            }
        } else {
            crate::log::write(&format!("host {host} unreachable, skipping scan"));
        }
    }

    Ok(None)
}

/// Background auto-discovery: connect to any visible phone via the
/// cheap candidate tier only — mDNS + port cache, never the full port
/// scan, and no blanket `adb disconnect` touching other jobs' state.
/// `Ok(None)` covers both "already connected" and "nothing found";
/// callers stay quiet either way.
pub fn discover_and_connect(adb: &Path, cfg: &Config) -> Result<Option<(String, Endpoint)>> {
    if connected_device(adb)?.is_some() {
        return Ok(None);
    }
    for ep in mdns_candidates(adb, cfg) {
        if let Some(serial) = connect_endpoint(adb, &ep.host, ep.port)? {
            portcache::save(&[ep.port])?;
            return Ok(Some((serial, ep)));
        }
    }
    Ok(None)
}

/// Is a scrcpy.exe process already running?
pub fn scrcpy_running() -> bool {
    let mut cmd = Command::new("tasklist.exe");
    cmd.args(["/FI", "IMAGENAME eq scrcpy.exe", "/FO", "CSV", "/NH"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(out) = cmd.output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    text.to_lowercase().contains("scrcpy.exe")
}

/// Serial to hand to `scrcpy -s`. The phone can be listed twice in
/// `adb devices` at once — our explicit host:port connect plus adb's own
/// mDNS auto-connect (`adb-<id>._adb-tls-connect._tcp`) — and then scrcpy
/// aborts with "Multiple ADB devices". Prefer the explicit IP:port entry,
/// fall back to any device entry, give up silently if adb is unreachable.
fn mirror_serial(adb: &Path) -> Option<String> {
    let devices: Vec<String> = parse_devices(&run_adb(adb, &["devices"]).ok()?)
        .into_iter()
        .filter(|(_, st)| *st == DeviceState::Device)
        .map(|(serial, _)| serial)
        .collect();
    devices
        .iter()
        .find(|s| s.contains(':') && !s.starts_with("adb-"))
        .cloned()
        .or_else(|| devices.first().cloned())
}

/// Launch scrcpy unless an instance is already up (never spawn a second
/// mirror window).
pub fn launch_scrcpy_once(cfg: &Config) -> Result<()> {
    if scrcpy_running() {
        return Ok(());
    }
    let Some(scrcpy) = resolve_scrcpy(cfg) else {
        anyhow::bail!("scrcpy.exe not found - set scrcpyPath in config");
    };
    let mut cmd = Command::new(&scrcpy);
    if let Some(adb) = resolve_adb(cfg)
        && let Some(serial) = mirror_serial(&adb)
    {
        cmd.arg("-s").arg(serial);
    }
    cmd.spawn()
        .with_context(|| format!("launching {}", scrcpy.display()))?;
    Ok(())
}

/// The folder containing the running exe — first stop for portable
/// setups where adb/scrcpy ship next to droidbridge_rs.exe.
fn own_dir(exe_name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join(exe_name);
    candidate.is_file().then_some(candidate)
}

/// Locate adb.exe: config path → own folder (portable zip) → sibling of
/// scrcpy (version-compatible with the running scrcpy adb server) → SDK
/// platform-tools → PATH → common install globs.
pub fn resolve_adb(cfg: &Config) -> Option<PathBuf> {
    if !cfg.adb_path.is_empty() {
        let p = PathBuf::from(&cfg.adb_path);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(p) = own_dir("adb.exe") {
        return Some(p);
    }
    if let Some(scrcpy) = resolve_scrcpy(cfg)
        && let Some(dir) = scrcpy.parent()
    {
        let sibling = dir.join("adb.exe");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local).join(r"Android\Sdk\platform-tools\adb.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(p) = find_in_path("adb.exe") {
        return Some(p);
    }
    find_by_globs("adb.exe", &["scrcpy", "scrcpy-win"])
}

/// Locate scrcpy.exe: config path → own folder (portable zip) → PATH →
/// common install globs.
pub fn resolve_scrcpy(cfg: &Config) -> Option<PathBuf> {
    if !cfg.scrcpy_path.is_empty() {
        let p = PathBuf::from(&cfg.scrcpy_path);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(p) = own_dir("scrcpy.exe") {
        return Some(p);
    }
    if let Some(p) = find_in_path("scrcpy.exe") {
        return Some(p);
    }
    find_by_globs("scrcpy.exe", &["scrcpy", "scrcpy-win"])
}

fn find_in_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

/// Match patterns like `%USERPROFILE%\Downloads\scrcpy*\adb.exe` and
/// `C:\scrcpy*\adb.exe`: the `prefixes` are directory-name prefixes tried
/// one and two levels deep under Downloads and `C:\`.
fn find_by_globs(exe: &str, prefixes: &[&str]) -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        roots.push(PathBuf::from(home).join("Downloads"));
    }
    roots.push(PathBuf::from(r"C:\"));

    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !prefixes.iter().any(|p| name.starts_with(p)) {
                continue;
            }
            for candidate in [
                entry.path().join(exe),
                entry.path().join("scrcpy").join(exe),
            ] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "List of devices attached\r\n\
        192.0.2.10:12345\tdevice\r\n\
        10.0.0.8:40000\toffline\r\n\
        10.0.0.9:40001\tunauthorized\r\n\
        emulator-5554\tdevice\r\n\
        \r\n";

    #[test]
    fn parses_device_states() {
        let devs = parse_devices(SAMPLE);
        assert_eq!(devs.len(), 4);
        assert_eq!(devs[0], ("192.0.2.10:12345".into(), DeviceState::Device));
        assert_eq!(devs[1], ("10.0.0.8:40000".into(), DeviceState::Offline));
        assert_eq!(
            devs[2],
            ("10.0.0.9:40001".into(), DeviceState::Unauthorized)
        );
        assert_eq!(devs[3], ("emulator-5554".into(), DeviceState::Device));
    }

    #[test]
    fn skips_junk_lines() {
        let out = "List of devices attached\r\n\r\nbogus line without state\r\n";
        assert!(parse_devices(out).is_empty());
    }

    #[test]
    fn first_device_serial() {
        let devs = parse_devices(SAMPLE);
        let first = devs
            .iter()
            .find(|(_, st)| *st == DeviceState::Device)
            .map(|(s, _)| s.clone());
        assert_eq!(first.as_deref(), Some("192.0.2.10:12345"));
    }

    #[test]
    fn parses_mdns_endpoints_unfiltered() {
        let out = "List of discovered mdns services\r\n\
            \tadb-XXX\t_adb-tls-connect._tcp\t12512\t192.168.1.5:12512\r\n\
            \tadb-XXX\t_adb-tls-pairing._tcp\t36623\t192.168.1.5:36623\r\n\
            \tadb-YYY\t_adb-tls-connect._tcp\t39001\t192.0.2.20:39001\r\n";
        let eps = parse_mdns_endpoints(out);
        assert_eq!(
            eps,
            vec![
                Endpoint {
                    host: "192.168.1.5".into(),
                    port: 12512
                },
                Endpoint {
                    host: "192.0.2.20".into(),
                    port: 39001
                },
            ]
        );
        // pairing services must never appear
        assert!(!eps.iter().any(|e| e.port == 36623));
    }

    #[test]
    fn parses_mdns_services_both_kinds() {
        let out = "List of discovered mdns services\r\n\
            \tadb-XXX\t_adb-tls-connect._tcp\t12512\t192.168.1.5:12512\r\n\
            \tadb-YYY\t_adb-tls-pairing._tcp\t36623\t192.168.1.5:36623\r\n";
        let svcs = parse_mdns_services(out);
        assert_eq!(svcs.len(), 2);
        assert_eq!(svcs[0].kind, ServiceKind::Connect);
        assert_eq!(svcs[0].name, "adb-XXX");
        assert_eq!(svcs[1].kind, ServiceKind::Pairing);
        assert_eq!(svcs[1].host, "192.168.1.5");
        assert_eq!(svcs[1].port, 36623);
        // discover_services sorts pairing first: it is the fleeting,
        // actionable service (only visible while the pairing dialog is up)
        let mut sorted = svcs;
        sorted.sort_by_key(|s| s.kind);
        assert_eq!(sorted[0].kind, ServiceKind::Pairing);
    }

    #[test]
    fn mdns_services_reject_non_ip_tail() {
        let out = "\tadb-ZZZ\t_adb-tls-pairing._tcp\t36623\tAndroid.local:36623\r\n";
        assert!(parse_mdns_services(out).is_empty());
    }
}

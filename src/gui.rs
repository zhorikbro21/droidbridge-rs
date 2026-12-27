//! Pair and Settings dialogs (egui/eframe), each in its own process:
//! the tray launches `droidbridge_rs --pair` / `--settings` so the Win32
//! message loop and the winit loop never fight over the main thread.
//! Dialogs write the shared config directly; the tray re-reads it before
//! every action, so changes apply without a restart.

use eframe::egui;

use crate::adb;
use crate::config::Config;

pub fn run_pair() -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([400.0, 430.0])
            .with_title("DroidBridge — Pair device"),
        ..Default::default()
    };
    eframe::run_native(
        "droidbridge-pair",
        options,
        Box::new(|_cc| Ok(Box::new(PairApp::default()))),
    )
    .map_err(|e| anyhow::anyhow!("eframe: {e}"))
}

pub fn run_settings() -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([430.0, 360.0])
            .with_title("DroidBridge — Settings"),
        ..Default::default()
    };
    eframe::run_native(
        "droidbridge-settings",
        options,
        Box::new(|_cc| {
            let cfg = Config::load_or_create().unwrap_or_default();
            Ok(Box::new(SettingsApp::from(cfg)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe: {e}"))
}

// ------------------------------------------------------------------ pair ---

#[derive(Default)]
struct PairApp {
    ip: String,
    port: String,
    code: String,
    busy: bool,
    result: String,
    search_busy: bool,
    found: Vec<adb::DiscoveredService>,
}

thread_local! {
    static RESULT: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    static SEARCH_RESULT: std::cell::RefCell<Option<Vec<adb::DiscoveredService>>> =
        const { std::cell::RefCell::new(None) };
}

impl eframe::App for PairApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Pair device");
            ui.add_space(6.0);
            ui.label("Phone: Settings -> Developer options -> Wireless debugging");
            ui.label("-> Pair device with pairing code, then enter the values:");
            ui.add_space(6.0);
            egui::Grid::new("pair").num_columns(2).show(ui, |ui| {
                ui.label("Phone IP:");
                ui.text_edit_singleline(&mut self.ip);
                ui.end_row();
                ui.label("Pairing port:");
                ui.text_edit_singleline(&mut self.port);
                ui.end_row();
                ui.label("6-digit code:");
                ui.text_edit_singleline(&mut self.code);
                ui.end_row();
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.busy, egui::Button::new("Pair"))
                    .clicked()
                {
                    self.busy = true;
                    self.result.clear();
                    let (ip, port, code) = (self.ip.clone(), self.port.clone(), self.code.clone());
                    let repaint_ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let out = pair_blocking(&ip, &port, &code);
                        RESULT.with(|r| *r.borrow_mut() = Some(out));
                        repaint_ctx.request_repaint();
                    });
                }
                if ui.button("Close").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            if self.busy {
                ui.spinner();
            }
            // consume finished background results (pair / direct connect)
            if let Some(res) = RESULT.with(|r| r.borrow_mut().take()) {
                self.busy = false;
                self.result = res;
            }
            if !self.result.is_empty() {
                ui.add_space(6.0);
                ui.label(&self.result);
            }

            // ---- search --------------------------------------------------
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.search_busy, egui::Button::new("Search"))
                    .on_hover_text(
                        "Find the phone on Wi-Fi via mDNS: fills IP/port for pairing, \
                         or connects directly if the phone is already paired",
                    )
                    .clicked()
                {
                    self.search_busy = true;
                    self.found.clear();
                    self.result.clear();
                    let repaint_ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let cfg = Config::load_or_create().unwrap_or_default();
                        let adb_path = adb::resolve_adb(&cfg);
                        let services = adb::discover_services(
                            adb_path.as_deref(),
                            std::time::Duration::from_secs(6),
                        );
                        SEARCH_RESULT.with(|r| *r.borrow_mut() = Some(services));
                        repaint_ctx.request_repaint();
                    });
                }
                if self.search_busy {
                    ui.spinner();
                    ui.label("searching (mDNS, up to 6 s)…");
                }
            });
            // search finished: a lone pairing service fills the fields itself
            if let Some(services) = SEARCH_RESULT.with(|r| r.borrow_mut().take()) {
                self.search_busy = false;
                self.found = services;
                let pairing: Vec<_> = self
                    .found
                    .iter()
                    .filter(|s| s.kind == adb::ServiceKind::Pairing)
                    .collect();
                if pairing.len() == 1 {
                    self.ip = pairing[0].host.clone();
                    self.port = pairing[0].port.to_string();
                    self.result = "Phone found — enter the 6-digit code and press Pair".into();
                } else if self.found.is_empty() {
                    self.result =
                        "Nothing found — is the phone on Wi-Fi with Wireless debugging on?".into();
                } else {
                    self.result.clear();
                }
            }
            if !self.found.is_empty() {
                egui::ScrollArea::vertical()
                    .max_height(140.0)
                    .show(ui, |ui| {
                        for svc in &self.found {
                            ui.horizontal(|ui| match svc.kind {
                                adb::ServiceKind::Pairing => {
                                    let label = format!("Pairing: {}:{}", svc.host, svc.port);
                                    if ui
                                        .small_button(label)
                                        .on_hover_text("Fill IP/port, then enter the 6-digit code")
                                        .clicked()
                                    {
                                        self.ip = svc.host.clone();
                                        self.port = svc.port.to_string();
                                        self.result =
                                            "IP/port filled — enter the code and press Pair".into();
                                    }
                                }
                                adb::ServiceKind::Connect => {
                                    let label = format!("Connectable: {}:{}", svc.host, svc.port);
                                    if ui
                                        .small_button(label)
                                        .on_hover_text("Connect right now, no pairing code needed")
                                        .clicked()
                                    {
                                        let (host, port) = (svc.host.clone(), svc.port);
                                        let repaint_ctx = ctx.clone();
                                        std::thread::spawn(move || {
                                            let out = connect_from_search(&host, port);
                                            RESULT.with(|r| *r.borrow_mut() = Some(out));
                                            repaint_ctx.request_repaint();
                                        });
                                    }
                                }
                            });
                        }
                    });
            }
        });
    }
}

fn pair_blocking(ip: &str, port: &str, code: &str) -> String {
    let (Ok(port), false) = (port.trim().parse::<u16>(), code.trim().is_empty()) else {
        return "Enter a valid port and code".into();
    };
    let cfg = Config::load_or_create().unwrap_or_default();
    let Some(adb_path) = adb::resolve_adb(&cfg) else {
        return "adb.exe not found - set adbPath in Settings".into();
    };
    match adb::pair(&adb_path, ip.trim(), port, code.trim()) {
        Ok(out) => {
            crate::log::write(&format!("paired with {ip}:{port}"));
            format!("Success: {out}")
        }
        Err(e) => format!("Failed: {e}"),
    }
}

/// Direct `adb connect` from a Search result, caching the port so the
/// tray's auto-flows find it later.
fn connect_from_search(host: &str, port: u16) -> String {
    let cfg = Config::load_or_create().unwrap_or_default();
    let Some(adb_path) = adb::resolve_adb(&cfg) else {
        return "adb.exe not found - set adbPath in Settings".into();
    };
    match adb::connect_endpoint(&adb_path, host, port) {
        Ok(Some(serial)) => {
            let _ = crate::portcache::save(&[port]);
            crate::log::write(&format!("search: connected {serial} via {host}:{port}"));
            format!("Connected: {serial} — you can close this and press Mirror")
        }
        Ok(None) => format!("{host}:{port} answered but never reached device state"),
        Err(e) => format!("Failed: {e}"),
    }
}

// --------------------------------------------------------------- settings ---

struct SettingsApp {
    adb_path: String,
    scrcpy_path: String,
    device_host: String,
    device_bt_mac: String,
    port_min: String,
    port_max: String,
    wait_for_wifi_seconds: String,
    bt_trigger_enabled: bool,
    scrcpy_on_connect: bool,
    auto_discovery: bool,
    saved: String,
    task_busy: bool,
    task_status: String,
}

thread_local! {
    static TASK_RESULT: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Run install/uninstall off-thread, then wake the UI.
fn spawn_task_op(ctx: &egui::Context, install: bool) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let msg = if install {
            crate::installer::install().unwrap_or_else(|e| format!("Error: {e}"))
        } else {
            crate::installer::uninstall().unwrap_or_else(|e| format!("Error: {e}"))
        };
        TASK_RESULT.with(|r| *r.borrow_mut() = Some(msg));
        ctx.request_repaint();
    });
}

impl From<Config> for SettingsApp {
    fn from(c: Config) -> Self {
        Self {
            adb_path: c.adb_path,
            scrcpy_path: c.scrcpy_path,
            device_host: c.device_host,
            device_bt_mac: c.device_bt_mac,
            port_min: c.port_min.to_string(),
            port_max: c.port_max.to_string(),
            wait_for_wifi_seconds: c.wait_for_wifi_seconds.to_string(),
            bt_trigger_enabled: c.bt_trigger_enabled,
            scrcpy_on_connect: c.scrcpy_on_connect,
            auto_discovery: c.auto_discovery,
            saved: String::new(),
            task_busy: false,
            task_status: if crate::installer::is_installed() {
                "Bluetooth auto-connect: installed".into()
            } else {
                "Bluetooth auto-connect: not installed".into()
            },
        }
    }
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Settings");
            ui.add_space(6.0);
            egui::Grid::new("settings").num_columns(2).show(ui, |ui| {
                ui.label("adb.exe full path (empty = autodetect):");
                ui.text_edit_singleline(&mut self.adb_path);
                ui.end_row();
                ui.label("scrcpy.exe full path (empty = autodetect):");
                ui.text_edit_singleline(&mut self.scrcpy_path);
                ui.end_row();
                ui.label("Phone IP (Tailscale IP recommended):");
                ui.text_edit_singleline(&mut self.device_host);
                ui.end_row();
                ui.label("Phone BT MAC (empty = any BT device):");
                ui.text_edit_singleline(&mut self.device_bt_mac);
                ui.end_row();
                ui.label("Scan range (port min / max):");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.port_min).desired_width(70.0));
                    ui.add(egui::TextEdit::singleline(&mut self.port_max).desired_width(70.0));
                });
                ui.end_row();
                ui.label("Wi-Fi wait after BT connect (seconds):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.wait_for_wifi_seconds).desired_width(70.0),
                );
                ui.end_row();
                ui.label("Bluetooth trigger task enabled:");
                ui.checkbox(&mut self.bt_trigger_enabled, "");
                ui.end_row();
                ui.label("Mirror (scrcpy) automatically on every connect:");
                ui.checkbox(&mut self.scrcpy_on_connect, "");
                ui.end_row();
                ui.label("Discover phone in background (mDNS):");
                ui.checkbox(&mut self.auto_discovery, "");
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.separator();
            ui.label("Bluetooth auto-connect (fires after every phone BT connect):");
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.task_busy, egui::Button::new("Install task"))
                    .clicked()
                {
                    self.task_busy = true;
                    spawn_task_op(&ctx, true);
                }
                if ui
                    .add_enabled(!self.task_busy, egui::Button::new("Remove task"))
                    .clicked()
                {
                    self.task_busy = true;
                    spawn_task_op(&ctx, false);
                }
                if self.task_busy {
                    ui.spinner();
                }
                if let Some(msg) = TASK_RESULT.with(|r| r.borrow_mut().take()) {
                    self.task_status = msg;
                    self.task_busy = false;
                }
                if !self.task_status.is_empty() {
                    ui.label(&self.task_status);
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    self.saved = match self.to_config().and_then(|c| c.save().map(|_| c)) {
                        Ok(_) => {
                            crate::log::write("settings saved");
                            "Saved".into()
                        }
                        Err(e) => format!("Error: {e}"),
                    };
                }
                if ui.button("Close").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if !self.saved.is_empty() {
                    ui.label(&self.saved);
                }
            });
        });
    }
}

impl SettingsApp {
    fn to_config(&self) -> anyhow::Result<Config> {
        Ok(Config {
            adb_path: self.adb_path.trim().to_string(),
            scrcpy_path: self.scrcpy_path.trim().to_string(),
            device_host: self.device_host.trim().to_string(),
            device_bt_mac: self.device_bt_mac.trim().to_string(),
            port_min: self.port_min.trim().parse()?,
            port_max: self.port_max.trim().parse()?,
            wait_for_wifi_seconds: self.wait_for_wifi_seconds.trim().parse()?,
            bt_trigger_enabled: self.bt_trigger_enabled,
            scrcpy_on_connect: self.scrcpy_on_connect,
            auto_discovery: self.auto_discovery,
        })
    }
}

//! fh_loader GUI (Rust) - dark service-tool front end for Qualcomm's QSaharaServer.exe + fh_loader.exe.
//! Loader "Auto": HWID + PK hash are read with Sahara and the loader is taken from the Loaders folder.
//!
//!   gui.exe                     the window
//!   gui.exe --cli ...           same work without a window (used by the tests), see cli()
#![windows_subsystem = "windows"]

mod engine;
mod flash;
mod sahara;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use engine::{size_text, Device, Engine, Lvl, Msg, CRITICAL};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use serde_json::{json, Map, Value};

const BG: Color32 = Color32::from_rgb(0x1e, 0x1f, 0x24);
const PANEL: Color32 = Color32::from_rgb(0x2a, 0x2c, 0x33);
const FG: Color32 = Color32::from_rgb(0xe6, 0xe6, 0xe6);
const DIM: Color32 = Color32::from_rgb(0x8a, 0x8f, 0x98);
const ACCENT: Color32 = Color32::from_rgb(0xff, 0x8c, 0x1a);
const OK: Color32 = Color32::from_rgb(0x4c, 0xd9, 0x64);
const ERR: Color32 = Color32::from_rgb(0xff, 0x5c, 0x5c);
const LOGBG: Color32 = Color32::from_rgb(0x15, 0x16, 0x1a);
const TITLE: &str = "fh_loader GUI";

/// Folder with fh_loader.exe + QSaharaServer.exe (+ Loaders, work): the exe's own folder, else one of
/// its parent folders, the folder above the source (fh_loader\src\fh_gui_rs\..\..) or the current folder.
fn here() -> PathBuf {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."));
    let mut places: Vec<PathBuf> = exe_dir.ancestors().map(Path::to_path_buf).collect();
    places.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."));
    places.extend(std::env::current_dir().ok());
    places.into_iter().find(|d| d.join("fh_loader.exe").is_file() && d.join("QSaharaServer.exe").is_file())
        .map(|d| d.canonicalize().map(|c| PathBuf::from(c.to_string_lossy().trim_start_matches(r"\\?\"))).unwrap_or(d))
        .unwrap_or(exe_dir)
}

fn color(l: Lvl) -> Color32 {
    match l {
        Lvl::Normal => FG,
        Lvl::Ok => OK,
        Lvl::Err => ERR,
        Lvl::Dim => DIM,
        Lvl::Acc => ACCENT,
    }
}

fn now() -> String {
    // local time HH:MM:SS without extra crates
    let mut st = unsafe { std::mem::zeroed::<SystemTime>() };
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.hour, st.minute, st.second)
}

#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    dow: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    ms: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLocalTime(st: *mut SystemTime);
}

fn ask(text: &str, warn: bool) -> bool {
    MessageDialog::new().set_title(TITLE).set_description(text)
        .set_level(if warn { MessageLevel::Warning } else { MessageLevel::Info })
        .set_buttons(MessageButtons::YesNo).show() == MessageDialogResult::Yes
}

fn tell(text: &str, level: MessageLevel) {
    MessageDialog::new().set_title(TITLE).set_description(text).set_level(level).set_buttons(MessageButtons::Ok).show();
}

fn confirm(action: &str, names: &[String]) -> bool {
    let crit: Vec<&str> = names.iter().map(String::as_str).filter(|n| CRITICAL.contains(n)).collect();
    let mut text = format!("{action} {} partition(s):\n\n{}{}", names.len(),
                           names.iter().take(25).cloned().collect::<Vec<_>>().join(", "), if names.len() > 25 { " …" } else { "" });
    if !crit.is_empty() {
        text += &format!("\n\nWARNING: {} hold phone-unique data (IMEI, calibration, boot).\nLosing them can make the phone \
                          unusable. Keep a backup!", crit.join(", "));
    }
    ask(&(text + "\n\nContinue?"), true)
}

/// What a finished job tells the window.
enum Done {
    Nothing,
    Connected(Device),
    Disconnect,
}

enum Event {
    Msg(Msg),
    Done(Done),
}

struct App {
    eng: Engine,
    rx: Receiver<Event>,
    tx: Sender<Event>,
    cfg: Map<String, Value>,
    ports: Vec<String>,
    port: String,
    memory: String,
    connected: bool,
    busy: bool,
    dev: Device,
    checked: HashSet<String>,
    files: HashMap<String, PathBuf>,
    log: Vec<(String, Lvl)>,
    progress: f32,
    xfer: Option<engine::Transfer>, // file %, files, speed of the running read / write
    full_log: bool,
    reset_after_flash: bool,
    readsec: Option<String>, // "Read sectors" dialog text
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> App {
        style(&cc.egui_ctx);
        let (tx, rx) = channel::<Event>();
        let ctx = cc.egui_ctx.clone();
        let t2 = tx.clone();
        let sink: engine::Sink = Arc::new(move |m| {
            let _ = t2.send(Event::Msg(m));
            ctx.request_repaint();
        });
        let here = here();
        let eng = Engine::new(here.clone(), here.join("work"), sink);
        // settings live only while the program runs (nothing is saved to disk)
        let cfg: Map<String, Value> = Map::new();
        let memory = "Auto".to_string();
        let reset_after_flash = false;
        let mut app = App { eng, rx, tx, cfg, ports: vec![], port: String::new(), memory, connected: false,
                            busy: false, dev: Device::default(), checked: HashSet::new(), files: HashMap::new(), log: vec![],
                            progress: 0.0, xfer: None, full_log: false, reset_after_flash, readsec: None };
        app.refresh_ports();
        app.say("Ready. Put the phone in EDL mode (Vol+ and Vol-, plug USB), press CONNECT.", Lvl::Dim);
        let tools = app.eng.here.display().to_string();
        app.say(&format!("Tools: {tools}\\fh_loader.exe, QSaharaServer.exe, Loaders"), Lvl::Dim);
        for exe in [app.eng.fh_loader(), app.eng.sahara()] {
            if !exe.is_file() {
                app.say(&format!("Missing: {} (put gui.exe next to fh_loader.exe and QSaharaServer.exe)", exe.display()),
                        Lvl::Err);
            }
        }
        if !app.eng.loaders().is_dir() {
            app.say(&format!("No Loaders folder next to gui.exe ({}): choose the loader with …", app.eng.loaders().display()),
                    Lvl::Err);
        }
        app
    }

    fn say(&mut self, text: &str, lvl: Lvl) {
        for l in text.trim_end().lines() {
            self.log.push((format!("{}  {l}", now()), lvl));
        }
        if self.log.len() > 5000 {
            self.log.drain(..1000);
        }
    }

    fn cfg_str(&self, k: &str) -> String {
        self.cfg.get(k).and_then(Value::as_str).unwrap_or("").to_string()
    }

    fn dir_or_here(&self, k: &str) -> PathBuf {
        let d = PathBuf::from(self.cfg_str(k));
        if d.is_dir() { d } else { self.eng.here.clone() }
    }

    fn refresh_ports(&mut self) {
        let all = serialport::available_ports().unwrap_or_default();
        let edl: Vec<String> = all.iter().filter(|p| matches!(&p.port_type,
            serialport::SerialPortType::UsbPort(u) if u.vid == 0x05C6 && u.pid == 0x9008)).map(|p| p.port_name.clone()).collect();
        let mut present = edl.clone();
        present.extend(all.iter().map(|p| p.port_name.clone()).filter(|n| !edl.contains(n)));
        if !present.contains(&self.port) {
            let saved = self.cfg_str("port");
            self.port = edl.first().cloned().unwrap_or(if present.contains(&saved) { saved } else { String::new() });
        }
        self.ports = present;
        match edl.first() {
            Some(p) => self.say(&format!("Qualcomm 9008 found on {p}"), Lvl::Ok),
            None => self.say("No 9008 device yet. Put the phone in EDL mode, plug USB, press the refresh button.", Lvl::Dim),
        }
    }

    /// Run a job in a worker thread; buttons are locked until it ends.
    fn run(&mut self, title: &str, job: impl FnOnce(Engine) -> Result<Done, String> + Send + 'static) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.progress = 0.0;
        self.xfer = None;
        self.eng.show_all = self.full_log;
        self.say(&format!("── {title} ──"), Lvl::Acc);
        let eng = self.eng.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let sink = eng.sink.clone();
            let done = match job(eng) {
                Ok(d) => d,
                Err(e) => {
                    sink(Msg::Log(format!("FAILED: {e}"), Lvl::Err));
                    Done::Nothing
                }
            };
            let _ = tx.send(Event::Done(done));
            sink(Msg::Progress(-1.0)); // only wakes the window up
        });
    }

    fn disconnect(&mut self) {
        self.connected = false;
        self.eng.parts.clear();
        self.dev.parts.clear();
    }

    fn selected(&self) -> Vec<String> {
        self.eng.parts.iter().filter(|p| self.checked.contains(&p.name)).map(|p| p.name.clone()).collect()
    }

    // ------------------------------------------------------------ actions
    fn connect(&mut self) {
        if self.connected {
            self.disconnect();
            return;
        }
        let port = self.port.trim().to_string();
        if port.is_empty() {
            return tell("No COM port.\nPut the phone in EDL mode (Vol+ and Vol-, plug USB) and press the refresh button.",
                        MessageLevel::Warning);
        }
        self.cfg.insert("port".into(), json!(port));
        self.cfg.insert("memory".into(), json!(self.memory));
        self.eng.port = port;
        let manual = Some(self.cfg_str("manual_loader")).filter(|s| !s.is_empty()).map(PathBuf::from);
        let mem = self.memory.to_lowercase();
        self.run("Connect", move |mut e| Ok(Done::Connected(e.connect(manual, &mem)?)));
    }

    fn pick_loader(&mut self) {
        let start = PathBuf::from(self.cfg_str("manual_loader")).parent().map(Path::to_path_buf)
            .filter(|d| d.is_dir()).unwrap_or(self.eng.loaders());
        let f = FileDialog::new().set_title("Firehose loader (Cancel = Auto from the Loaders folder)").set_directory(start)
            .add_filter("Loader", &["bin", "elf", "mbn", "melf"]).add_filter("All", &["*"]).pick_file();
        self.cfg.insert("manual_loader".into(), json!(f.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()));
    }

    fn read_selected(&mut self) {
        let sel = self.selected();
        if sel.is_empty() {
            return tell("Select partitions first (tick the box).", MessageLevel::Info);
        }
        let Some(out) = FileDialog::new().set_title("Save the partitions in this folder").set_directory(self.dir_or_here("out_dir"))
            .pick_folder() else { return };
        self.cfg.insert("out_dir".into(), json!(out.to_string_lossy()));
        self.run(&format!("Read {} partition(s)", sel.len()), move |e| e.read_parts(&sel, &out).map(|_| Done::Nothing));
    }

    fn write_jobs(&mut self, jobs: Vec<(String, PathBuf)>, title: String) {
        let bad = self.eng.check_write(&jobs);
        if !bad.is_empty() {
            return tell(&format!("Nothing written:\n\n{}", bad.join("\n")), MessageLevel::Error);
        }
        if !confirm(&title, &jobs.iter().map(|j| j.0.clone()).collect::<Vec<_>>()) {
            return;
        }
        self.run(&title, move |e| e.write_jobs(&jobs).map(|_| Done::Nothing));
    }

    fn write_selected(&mut self) {
        let jobs: Vec<(String, PathBuf)> = self.selected().into_iter()
            .filter_map(|n| self.files.get(&n).map(|f| (n, f.clone()))).collect();
        if jobs.is_empty() {
            return tell("Double-click the File column of a partition to choose its image.", MessageLevel::Info);
        }
        let t = format!("Write {} partition(s)", jobs.len());
        self.write_jobs(jobs, t);
    }

    fn restore(&mut self) {
        let Some(d) = FileDialog::new().set_title("Folder with <partition>.img files").set_directory(self.dir_or_here("out_dir"))
            .pick_folder() else { return };
        let jobs = self.eng.restore_jobs(&d);
        if jobs.is_empty() {
            return tell(&format!("No <partition>.img in {} matches this phone's partitions.", d.display()), MessageLevel::Info);
        }
        let t = format!("Restore {} partition(s)", jobs.len());
        self.write_jobs(jobs, t);
    }

    fn erase_selected(&mut self) {
        let sel = self.selected();
        if sel.is_empty() {
            return tell("Select partitions first (tick the box).", MessageLevel::Info);
        }
        if !confirm("ERASE", &sel) {
            return;
        }
        self.run(&format!("Erase {} partition(s)", sel.len()), move |e| e.erase(&sel).map(|_| Done::Nothing));
    }

    fn read_sectors(&mut self, text: &str) {
        let nums: Vec<u64> = text.split_whitespace().filter_map(|x| {
            x.strip_prefix("0x").map(|h| u64::from_str_radix(h, 16).ok()).unwrap_or_else(|| x.parse().ok())
        }).collect();
        if nums.len() != 3 || text.split_whitespace().count() != 3 {
            return tell("Give three numbers: LUN start count", MessageLevel::Error);
        }
        let (lun, start, count) = (nums[0], nums[1], nums[2]);
        let Some(f) = FileDialog::new().set_title("Save as").set_file_name(format!("lun{lun}_{start}_{count}.bin"))
            .add_filter("bin", &["bin"]).save_file() else { return };
        self.run("Read sectors", move |e| e.read_sectors(lun, start, count, &f).map(|_| Done::Nothing));
    }

    fn send_xml(&mut self) {
        let Some(f) = FileDialog::new().set_title("XML file with Firehose commands").add_filter("XML", &["xml"])
            .add_filter("All", &["*"]).pick_file() else { return };
        if !ask(&format!("Send every command in\n{}\nto the phone?", f.display()), true) {
            return;
        }
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.run(&format!("Send {name}"), move |e| e.send_xml(&f).map(|_| Done::Nothing));
    }

    fn power(&mut self, mode: &'static str) {
        let text = match mode {
            "reset" => "Reboot the phone",
            "off" => "Power the phone off",
            _ => "Reboot the phone to EDL",
        };
        if !ask(&format!("{text}?"), false) {
            return;
        }
        self.run(text, move |e| e.power(mode).map(|_| Done::Disconnect));
    }

    fn flash(&mut self) {
        let Some(d) = FileDialog::new().set_title("Firmware folder (with rawprogramN.xml / patchN.xml, e.g. ...\\images)")
            .set_directory(self.dir_or_here("flash_dir")).pick_folder() else { return };
        self.cfg.insert("flash_dir".into(), json!(d.to_string_lossy()));
        let job = match self.eng.flash_prepare(&d) {
            Ok(j) => j,
            Err(e) => return tell(&format!("Nothing written:\n\n{e}"), MessageLevel::Error),
        };
        for x in &job.xmls {
            let rel = x.strip_prefix(&d).unwrap_or(x).display().to_string();
            self.say(&format!("  {rel}"), Lvl::Dim);
        }
        if !confirm(&format!("FLASH {}.\n\nWrite", job.summary), &job.labels) {
            return;
        }
        let reset = self.reset_after_flash;
        self.run("Flash", move |e| e.flash(&job, reset).map(|_| if reset { Done::Disconnect } else { Done::Nothing }));
    }

    // ------------------------------------------------------------ window
    fn events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Msg(Msg::Log(t, l)) => self.say(&t, l),
                Event::Msg(Msg::Transfer(t)) => self.xfer = Some(t),
                Event::Msg(Msg::Progress(p)) => {
                    if p >= 0.0 {
                        self.progress = p;
                    }
                }
                Event::Done(d) => {
                    self.busy = false;
                    match d {
                        Done::Nothing => {}
                        Done::Disconnect => self.disconnect(),
                        Done::Connected(dev) => {
                            self.eng.memory = dev.memory.clone();
                            self.eng.s = dev.sector;
                            self.eng.luns = dev.luns;
                            self.eng.parts = dev.parts.clone();
                            self.checked.retain(|n| dev.parts.iter().any(|p| &p.name == n));
                            self.dev = dev;
                            self.connected = true;
                        }
                    }
                }
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let ops = self.connected && !self.busy;
        group(ui, "CONNECTION", |ui| {
            egui::Grid::new("conn").num_columns(3).spacing([6.0, 6.0]).show(ui, |ui| {
                ui.label(RichText::new("Port").color(DIM));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.port).desired_width(110.0));
                    ui.menu_button("▾", |ui| {
                        if self.ports.is_empty() {
                            ui.label(RichText::new("no COM port").color(DIM));
                        }
                        for p in self.ports.clone() {
                            if ui.button(&p).clicked() {
                                self.port = p;
                                ui.close();
                            }
                        }
                    });
                });
                if ui.button("⟳").on_hover_text("Look for the phone again").clicked() {
                    self.refresh_ports();
                }
                ui.end_row();
                ui.label(RichText::new("Storage").color(DIM));
                egui::ComboBox::from_id_salt("mem").selected_text(&self.memory).width(132.0).show_ui(ui, |ui| {
                    for m in ["Auto", "ufs", "emmc"] {
                        ui.selectable_value(&mut self.memory, m.to_string(), m);
                    }
                });
                ui.label("");
                ui.end_row();
                ui.label(RichText::new("Loader").color(DIM));
                let l = self.cfg_str("manual_loader");
                let shown = if l.is_empty() { "Auto (Loaders)".to_string() } else {
                    Path::new(&l).file_name().unwrap_or_default().to_string_lossy().into_owned()
                };
                ui.add(egui::Label::new(shown.chars().take(22).collect::<String>()).truncate()).on_hover_text(
                    if l.is_empty() { "Chosen from the Loaders folder by the phone's HWID + PK hash".to_string() } else { l.clone() });
                if ui.add_enabled(!self.busy, egui::Button::new("…")).on_hover_text("Choose a loader (Cancel = Auto)").clicked() {
                    self.pick_loader();
                }
                ui.end_row();
            });
        });
        ui.add_space(6.0);
        let text = if self.connected { "DISCONNECT" } else { "CONNECT" };
        if ui.add_enabled(!self.busy, egui::Button::new(RichText::new(text).strong().color(Color32::BLACK)).fill(ACCENT)
            .min_size(egui::vec2(ui.available_width(), 30.0))).clicked() {
            self.connect();
        }
        ui.add_space(6.0);
        group(ui, "DEVICE", |ui| {
            let d = &self.dev;
            let rows: [(&str, String); 7] = if self.connected {
                [("HWID", d.hwid.clone()), ("Loader", d.loader.clone()), ("Storage", d.memory.to_uppercase()),
                 ("LUNs", d.luns.to_string()), ("Sector", format!("{} bytes", d.sector)), ("Payload", d.payload.clone()),
                 ("Target", d.target.clone())]
            } else {
                ["HWID", "Loader", "Storage", "LUNs", "Sector", "Payload", "Target"].map(|k| (k, "-".to_string()))
            };
            egui::Grid::new("dev").num_columns(2).spacing([8.0, 2.0]).show(ui, |ui| {
                for (k, v) in rows {
                    ui.label(RichText::new(k).color(DIM));
                    ui.add(egui::Label::new(v.clone()).truncate()).on_hover_text(v);
                    ui.end_row();
                }
            });
        });
        ui.add_space(6.0);
        group(ui, "OPERATIONS", |ui| {
            let w = ui.available_width();
            let btn = |ui: &mut egui::Ui, t: &str, danger: bool| {
                ui.add_enabled(ops, egui::Button::new(RichText::new(t).color(if danger { ERR } else { FG }))
                    .min_size(egui::vec2(w, 24.0))).clicked()
            };
            if btn(ui, "Read selected", false) { self.read_selected(); }
            if btn(ui, "Write selected", true) { self.write_selected(); }
            if btn(ui, "Erase selected", true) { self.erase_selected(); }
            if btn(ui, "Restore from folder", true) { self.restore(); }
            if btn(ui, "Flash (rawprogram / patch)", true) { self.flash(); }
            ui.horizontal(|ui| {
                let half = egui::vec2((w - 6.0) / 2.0, 24.0);
                if ui.add_enabled(ops, egui::Button::new("Read sectors…").min_size(half)).clicked() {
                    self.readsec = Some(String::new());
                }
                if ui.add_enabled(ops, egui::Button::new("Send XML…").min_size(half)).clicked() {
                    self.send_xml();
                }
            });
            ui.checkbox(&mut self.reset_after_flash, "Reboot after flash");
        });
        ui.add_space(6.0);
        group(ui, "POWER", |ui| {
            ui.horizontal(|ui| {
                let third = egui::vec2((ui.available_width() - 12.0) / 3.0, 24.0);
                for (t, m) in [("Reboot", "reset"), ("Off", "off"), ("EDL", "reset_to_edl")] {
                    if ui.add_enabled(ops, egui::Button::new(t).min_size(third)).clicked() {
                        self.power(m);
                    }
                }
            });
        });
    }

    fn table(&mut self, ui: &mut egui::Ui, height: f32) {
        let (mut toggle, mut pick) = (None, None);
        let parts = &self.eng.parts;
        let s = self.eng.s;
        TableBuilder::new(ui).striped(true).max_scroll_height(height).min_scrolled_height(height)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(30.0)).column(Column::initial(170.0).resizable(true)).column(Column::exact(44.0))
            .column(Column::initial(110.0).resizable(true)).column(Column::initial(100.0).resizable(true))
            .column(Column::remainder())
            .header(22.0, |mut h| {
                for t in ["", "Name", "LUN", "Start sector", "Size", "File (write)"] {
                    h.col(|ui| { ui.label(RichText::new(t).color(DIM)); });
                }
            })
            .body(|body| {
                body.rows(22.0, parts.len(), |mut row| {
                    let p = &parts[row.index()];
                    let crit = CRITICAL.contains(&p.name.as_str());
                    row.col(|ui| {
                        let mut on = self.checked.contains(&p.name);
                        if ui.checkbox(&mut on, "").changed() {
                            toggle = Some(p.name.clone());
                        }
                    });
                    row.col(|ui| { ui.label(RichText::new(&p.name).color(if crit { ACCENT } else { FG })); });
                    row.col(|ui| { ui.label(p.lun.to_string()); });
                    row.col(|ui| { ui.label(p.first.to_string()); });
                    row.col(|ui| { ui.label(size_text(p.count * s)); });
                    row.col(|ui| {
                        let f = self.files.get(&p.name).map(|f| f.display().to_string()).unwrap_or_default();
                        let shown = if f.is_empty() { RichText::new("double-click to choose…").color(Color32::from_gray(80)) }
                                    else { RichText::new(&f) };
                        let r = ui.add(egui::Label::new(shown).truncate().sense(egui::Sense::click()));
                        if r.double_clicked() {
                            pick = Some(p.name.clone());
                        }
                    });
                });
            });
        if let Some(n) = toggle {
            if !self.checked.remove(&n) {
                self.checked.insert(n);
            }
        }
        if let Some(n) = pick {
            if let Some(f) = FileDialog::new().set_title(format!("Image file to write to '{n}'"))
                .set_directory(self.dir_or_here("img_dir")).add_filter("Image", &["img", "bin", "mbn", "elf"])
                .add_filter("All", &["*"]).pick_file() {
                if let Some(d) = f.parent() {
                    self.cfg.insert("img_dir".into(), json!(d.to_string_lossy()));
                }
                self.files.insert(n.clone(), f);
                self.checked.insert(n);
            }
        }
    }
}

fn group(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x3a, 0x3d, 0x46))).corner_radius(4.0)
        .inner_margin(8.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).color(ACCENT).strong().size(11.0));
            ui.add_space(2.0);
            add(ui);
        });
}

fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let win = std::env::var("WINDIR").unwrap_or("C:\\Windows".into());
    for (name, file, family) in [("segoe", "segoeui.ttf", egui::FontFamily::Proportional),
                                 ("consolas", "consola.ttf", egui::FontFamily::Monospace),
                                 ("symbols", "seguisym.ttf", egui::FontFamily::Proportional)] {
        if let Ok(data) = std::fs::read(format!("{win}\\Fonts\\{file}")) {
            fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(data)));
            let list = fonts.families.entry(family).or_default();
            if name == "symbols" { list.push(name.into()) } else { list.insert(0, name.into()) }
        }
    }
    ctx.set_fonts(fonts);
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.extreme_bg_color = LOGBG;
    v.faint_bg_color = Color32::from_rgb(0x25, 0x27, 0x2d);
    v.override_text_color = Some(FG);
    v.selection.bg_fill = Color32::from_rgb(0x3d, 0x42, 0x50);
    v.hyperlink_color = ACCENT;
    let (btn, line) = (Color32::from_rgb(0x36, 0x39, 0x42), Color32::from_rgb(0x44, 0x47, 0x52));
    v.widgets.inactive.weak_bg_fill = btn; // buttons
    v.widgets.inactive.bg_fill = BG; // checkboxes, combo boxes
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, line);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, line);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x42, 0x46, 0x50);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x4c, 0x50, 0x5c);
    ctx.set_theme(egui::Theme::Dark); // always dark, even when Windows uses the light theme
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        for (t, size) in [(egui::TextStyle::Body, 13.5), (egui::TextStyle::Button, 13.5), (egui::TextStyle::Monospace, 12.5)] {
            if let Some(f) = s.text_styles.get_mut(&t) {
                f.size = size;
            }
        }
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.events();
        if self.busy {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
        egui::Panel::top("title").frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(12, 10))).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("fh_loader").color(ACCENT).size(20.0).strong());
                ui.label(RichText::new("  Qualcomm QSaharaServer + fh_loader  |  COM port").color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (t, c) = if self.connected { (format!("● Connected  {}", self.eng.port), OK) }
                                 else if self.busy { ("● Working…".to_string(), ACCENT) } else { ("● Disconnected".to_string(), ERR) };
                    ui.label(RichText::new(t).color(c).strong());
                });
            });
        });
        egui::Panel::bottom("progress").frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(12, 6))).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.full_log, RichText::new("full fh_loader output").color(DIM));
                let mut text = format!("{:.0}%", self.progress);
                if let Some(t) = &self.xfer {
                    let file = if t.file_pct >= 0.0 { format!("{}  {:.0}%", t.file, t.file_pct) } else { t.file.clone() };
                    let files = if t.total > 0 { format!("{} / {} files", t.done, t.total) } else { format!("{} file(s) done", t.done) };
                    text += &format!("     ·     {file}     ·     {files}     ·     {}/s", engine::size_text(t.speed as u64));
                }
                ui.add(egui::ProgressBar::new(self.progress / 100.0).fill(ACCENT).text(text));
            });
        });
        egui::Panel::left("side").exact_size(280.0).resizable(false)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(10.0)).show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.sidebar(ui));
            });
        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(10, 4))).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("PARTITIONS").color(ACCENT).strong());
                ui.label(RichText::new(format!("{} found · {} selected", self.eng.parts.len(), self.checked.len())).color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("None").clicked() {
                        self.checked.clear();
                    }
                    if ui.button("All").on_hover_text("Every partition except userdata").clicked() {
                        self.checked = self.eng.parts.iter().filter(|p| p.name != "userdata").map(|p| p.name.clone()).collect();
                    }
                    ui.label(RichText::new("tick to select · double-click File to choose image").color(DIM));
                });
            });
            let log_h = 210.0;
            let table_h = (ui.available_height() - log_h - 30.0).max(120.0);
            egui::Frame::new().fill(PANEL).inner_margin(4.0).show(ui, |ui| {
                ui.set_min_height(table_h);
                ui.push_id("parts", |ui| self.table(ui, table_h - 30.0));
            });
            ui.add_space(6.0);
            egui::Frame::new().fill(LOGBG).inner_margin(6.0).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("log").stick_to_bottom(true).auto_shrink([false, false])
                    .max_height(log_h).show(ui, |ui| {
                        for (t, l) in &self.log {
                            ui.add(egui::Label::new(RichText::new(t).monospace().color(color(*l))).wrap());
                        }
                    });
            });
        });
        if let Some(mut text) = self.readsec.take() {
            let mut open = true;
            let mut go = false;
            egui::Window::new("Read sectors").collapsible(false).resizable(false).open(&mut open)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ui.ctx(), |ui| {
                    ui.label("LUN  start  count   (e.g. 0 0 6 = GPT of LUN 0)");
                    let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(260.0));
                    r.request_focus();
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        go = true;
                    }
                    if ui.button("Read…").clicked() {
                        go = true;
                    }
                });
            if go {
                self.read_sectors(&text.clone());
            } else if open {
                self.readsec = Some(text);
            }
        }
    }
}

// ---------------------------------------------------------------- --cli (tests, scripts)
/// gui.exe --cli --port P [--loader FILE] [--memory ufs|emmc] [--work DIR] [--full] CMD ...
///   connect | read DIR NAME... | write NAME=FILE... | erase NAME... | restore DIR |
///   readsec LUN START COUNT FILE | sendxml FILE | power MODE | flash DIR [--reset]
/// Every command connects first (Sahara / Firehose check, GPT). Exit code 0 = OK.
fn cli(args: Vec<String>) -> i32 {
    let mut a = args.into_iter().skip_while(|x| x != "--cli").skip(1).peekable();
    let (mut port, mut loader, mut memory, mut work, mut full) = (String::new(), None, "auto".to_string(), None, false);
    let mut rest = Vec::new();
    while let Some(x) = a.next() {
        match x.as_str() {
            "--port" => port = a.next().unwrap_or_default(),
            "--loader" => loader = a.next().map(PathBuf::from),
            "--memory" => memory = a.next().unwrap_or_default().to_lowercase(),
            "--work" => work = a.next().map(PathBuf::from),
            "--full" => full = true,
            _ => rest.push(x),
        }
    }
    let sink: engine::Sink = Arc::new(|m| {
        match m {
            Msg::Log(t, l) => println!("{}{t}", match l { Lvl::Ok => "[ok] ", Lvl::Err => "[err] ", Lvl::Dim => "[dim] ", _ => "" }),
            Msg::Transfer(t) => println!("[xfer] {} {:.0}% {}/{} files {}/s", t.file, t.file_pct, t.done, t.total,
                                         size_text(t.speed as u64)),
            Msg::Progress(_) => {}
        }
    });
    let here = here();
    let mut e = Engine::new(here.clone(), work.unwrap_or(here.join("work")), sink);
    e.port = port;
    e.show_all = full;
    let result = (|| -> Result<(), String> {
        let cmd = rest.first().cloned().unwrap_or("connect".into());
        let dev = e.connect(loader, &memory)?;
        println!("DEVICE hwid={} loader={} memory={} luns={} sector={} target={}", dev.hwid, dev.loader, dev.memory, dev.luns,
                 dev.sector, dev.target);
        let args = &rest[1.min(rest.len())..];
        match cmd.as_str() {
            "connect" => {
                for p in &dev.parts {
                    println!("PART {} {} {} {}", p.name, p.lun, p.first, p.count);
                }
                Ok(())
            }
            "read" => e.read_parts(&args[1..], Path::new(args.first().ok_or("read DIR NAME...")?)),
            "write" => e.write_jobs(&args.iter().filter_map(|j| j.split_once('=')).map(|(n, f)| (n.to_string(), PathBuf::from(f)))
                                    .collect::<Vec<_>>()),
            "erase" => e.erase(args),
            "restore" => {
                let jobs = e.restore_jobs(Path::new(args.first().ok_or("restore DIR")?));
                if jobs.is_empty() { Err("No <partition>.img matches".into()) } else { e.write_jobs(&jobs) }
            }
            "readsec" => {
                let n: Vec<u64> = args.iter().take(3).filter_map(|x| x.parse().ok()).collect();
                if n.len() != 3 || args.len() < 4 { return Err("readsec LUN START COUNT FILE".into()); }
                e.read_sectors(n[0], n[1], n[2], Path::new(&args[3]))
            }
            "sendxml" => e.send_xml(Path::new(args.first().ok_or("sendxml FILE")?)),
            "power" => e.power(args.first().map(String::as_str).unwrap_or("reset")),
            "flash" => {
                let job = e.flash_prepare(Path::new(args.first().ok_or("flash DIR")?))?;
                println!("FLASH {}", job.summary.replace('\n', " "));
                e.flash(&job, args.iter().any(|x| x == "--reset"))
            }
            c => Err(format!("unknown command {c}")),
        }
    })();
    match result {
        Ok(()) => 0,
        Err(err) => {
            println!("[err] FAILED: {err}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--cli") {
        std::process::exit(cli(args));
    }
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("fh_loader GUI - Qualcomm Firehose")
            .with_inner_size([1180.0, 800.0]).with_min_inner_size([960.0, 700.0]),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native("fh_gui", opts, Box::new(|cc| Ok(Box::new(App::new(cc))))) {
        tell(&format!("Cannot start the window: {e}"), MessageLevel::Error);
    }
}

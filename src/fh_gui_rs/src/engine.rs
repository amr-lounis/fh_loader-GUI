//! Everything that talks to the phone: QSaharaServer.exe / fh_loader.exe runs, Auto Sahara, GPT,
//! read / write / erase / flash. Used by the GUI (worker thread) and by the --cli test mode.

use std::collections::HashSet;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::flash::{self, Part};
use crate::sahara;

pub type R<T> = Result<T, String>;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lvl {
    Normal,
    Ok,
    Err,
    Dim,
    Acc,
}

pub enum Msg {
    Log(String, Lvl),
    Progress(f32),
}

pub type Sink = Arc<dyn Fn(Msg) + Send + Sync>;

pub const CRITICAL: &[&str] = &["modemst1", "modemst2", "fsg", "fsc", "persist", "xbl_a", "xbl_b", "xbl_config_a",
    "xbl_config_b", "abl_a", "abl_b", "tz_a", "tz_b", "ddr", "cdt", "devinfo", "sec"];

static SHOW: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)TARGET SAID|ERROR|Sahara protocol|transferred successfully|<program> FILE|<read> \(|Finished|\{SUCCESS\}|Could not|Failed|percent files").unwrap());
static PCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"percent files transferred\s+([\d.]+)%").unwrap());
static ONE_FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{<program> FILE:|<read> \(").unwrap());
static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d\d:\d\d:\d\d: (INFO: )?").unwrap());
static JUNK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[=_|\\/ ()`',.-]*$").unwrap());
static ERRS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ERROR|FAIL|Could not|NAK").unwrap());
static OKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)SUCCESS|Finished Successfully|completed|successfully").unwrap());

pub fn size_text(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.2} GB", b as f64 / 1073741824.0)
    } else if b >= 1 << 20 {
        format!("{:.2} MB", b as f64 / 1048576.0)
    } else {
        format!("{} KB", b / 1024)
    }
}

pub fn port_path(p: &str) -> String {
    if p.starts_with("\\\\") { p.to_string() } else { format!("\\\\.\\{p}") }
}

fn q(v: &str) -> String {
    format!("\"{}\"", v.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;"))
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Result of CONNECT, shown in the DEVICE box.
#[derive(Clone, Default)]
pub struct Device {
    pub hwid: String,
    pub loader: String,
    pub memory: String,
    pub luns: u32,
    pub sector: u64,
    pub payload: String,
    pub target: String,
    pub parts: Vec<Part>,
}

pub struct FlashJob {
    pub xmls: Vec<PathBuf>,
    pub labels: Vec<String>,
    pub summary: String,
    pub boot: Option<u32>,
}

#[derive(Clone)]
pub struct Engine {
    pub here: PathBuf,
    pub work: PathBuf,
    pub runner: Vec<String>,
    pub port: String,
    pub memory: String,
    pub s: u64,
    pub luns: u32,
    pub parts: Vec<Part>,
    pub show_all: bool,
    pub sink: Sink,
}

impl Engine {
    pub fn new(here: PathBuf, work: PathBuf, sink: Sink) -> Engine {
        let runner = std::env::var("FH_GUI_RUNNER").ok().filter(|v| !v.is_empty())
            .map(|v| v.split('|').map(String::from).collect()).unwrap_or_default();
        let _ = std::fs::create_dir_all(&work);
        Engine { here, work, runner, port: String::new(), memory: "ufs".into(), s: 4096, luns: 0, parts: vec![],
                 show_all: false, sink }
    }

    pub fn fh_loader(&self) -> PathBuf { self.here.join("fh_loader.exe") }
    pub fn sahara(&self) -> PathBuf { self.here.join("QSaharaServer.exe") }
    pub fn loaders(&self) -> PathBuf { self.here.join("Loaders") }

    pub fn say(&self, text: &str, lvl: Lvl) {
        (self.sink)(Msg::Log(text.to_string(), lvl));
    }

    pub fn progress(&self, pct: f32) {
        (self.sink)(Msg::Progress(pct.clamp(0.0, 100.0)));
    }

    /// Run QSaharaServer / fh_loader, show the useful lines, return (exit code, all output lines).
    pub fn tool(&self, exe: &Path, args: &[String], cwd: Option<&Path>, total_files: usize) -> (i32, Vec<String>) {
        let line = format!("> {} {}", file_name(exe), args.join(" "));
        self.say(&line.chars().take(300).collect::<String>(), Lvl::Dim);
        let mut full: Vec<String> = self.runner.clone();
        full.push(exe.to_string_lossy().into_owned());
        full.extend(args.iter().cloned());
        let (mut reader, writer) = match std::io::pipe() {
            Ok(p) => p,
            Err(e) => {
                self.say(&format!("Cannot start {}: {e}", file_name(exe)), Lvl::Err);
                return (-1, vec![]);
            }
        };
        let mut cmd = Command::new(&full[0]);
        cmd.args(&full[1..]).current_dir(cwd.unwrap_or(&self.work)).stdin(Stdio::null())
            .stdout(writer.try_clone().expect("pipe")).stderr(writer).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let child = cmd.spawn();
        drop(cmd); // closes our copy of the pipe's write end, so reading ends with the program
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                self.say(&format!("Cannot start {}: {e}", exe.display()), Lvl::Err);
                return (-1, vec![]);
            }
        };
        let (mut lines, mut done, mut pending) = (Vec::new(), 0usize, Vec::<u8>::new());
        let mut buf = [0u8; 8192];
        let handle = |raw: &[u8], lines: &mut Vec<String>, done: &mut usize| {
            let line: String = raw.iter().map(|&b| b as char).collect::<String>().trim_end().to_string(); // latin-1
            if let Some(c) = PCT.captures(&line) {
                self.progress(c[1].parse().unwrap_or(0.0));
            } else if total_files > 0 && ONE_FILE.is_match(&line) {
                *done += 1;
                self.progress(100.0 * (*done - 1) as f32 / total_files as f32);
            }
            if self.show_all || SHOW.is_match(&line) {
                let text = STAMP.replace(&line, "").trim().to_string();
                if !text.is_empty() && !JUNK.is_match(&text) {
                    let lvl = if ERRS.is_match(&text) { Lvl::Err } else if OKS.is_match(&text) { Lvl::Ok } else { Lvl::Normal };
                    self.say(&text, lvl);
                }
            }
            lines.push(line);
        };
        loop {
            let n = reader.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&buf[..n]);
            while let Some(i) = pending.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = pending.drain(..=i).collect();
                handle(&raw, &mut lines, &mut done);
            }
        }
        if !pending.is_empty() {
            let raw = std::mem::take(&mut pending);
            handle(&raw, &mut lines, &mut done);
        }
        let rc = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
        let _ = std::fs::write(self.work.join("last_tool_output.txt"), format!("{}\n{}", full.join(" "), lines.join("\n")));
        (rc, lines)
    }

    pub fn fh(&self, args: &[String], cwd: Option<&Path>, total_files: usize, memory: Option<&str>) -> (i32, Vec<String>) {
        let mut a = vec![format!("--port={}", port_path(&self.port)), format!("--memoryname={}", memory.unwrap_or(&self.memory)),
                         "--noprompt".into(), "--zlpawarehost=1".into()];
        a.extend(args.iter().cloned());
        self.tool(&self.fh_loader(), &a, cwd, total_files)
    }

    /// Write an XML of commands to the work folder and send it with fh_loader.
    pub fn fh_xml(&self, body: &str, name: &str, args: &[String], cwd: Option<&Path>, total_files: usize) -> R<Vec<String>> {
        let path = self.work.join(name);
        std::fs::write(&path, format!("<?xml version=\"1.0\" ?>\n<data>\n{body}</data>\n")).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut a = vec![format!("--sendxml={}", path.display())];
        a.extend(args.iter().cloned());
        let (rc, lines) = self.fh(&a, cwd, total_files, None);
        if rc != 0 {
            let said = lines.iter().filter_map(|l| l.split_once("TARGET SAID:").map(|x| x.1.trim().trim_matches(|c| c == ' ' || c == '\'').to_string())).last();
            return Err(format!("{}  (details: work\\last_tool_output.txt)", said.unwrap_or("fh_loader returned an error".into())));
        }
        Ok(lines)
    }

    // ------------------------------------------------------------ connect
    pub fn connect(&mut self, manual_loader: Option<PathBuf>, mem_choice: &str) -> R<Device> {
        let mut dev = Device { hwid: "-".into(), loader: "-".into(), ..Default::default() };
        match &manual_loader {
            Some(l) => {
                dev.loader = file_name(l);
                let (rc, _) = self.tool(&self.sahara(), &["-p".into(), port_path(&self.port), "-s".into(),
                                                         format!("13:{}", l.display())], None, 0);
                if rc == 0 {
                    self.say("Loader sent. Phone is in Firehose mode.", Lvl::Ok);
                } else {
                    self.say("Sahara did not work - checking if the phone is already in Firehose mode…", Lvl::Dim);
                }
            }
            None => {
                self.say("Loader: Auto - reading HWID and PK hash from the phone…", Lvl::Dim);
                let name = self.port.strip_prefix("\\\\.\\").unwrap_or(&self.port).to_string();
                let me = self.clone();
                let out = sahara::auto_connect(&name, &self.loaders(), &move |t: &str| me.say(t, Lvl::Normal))?;
                match &out.loader {
                    Some(_) => self.say("Loader sent. Phone is in Firehose mode.", Lvl::Ok),
                    None => self.say("Phone is already in Firehose mode.", Lvl::Ok),
                }
                dev.hwid = out.hwid.unwrap_or("-".into());
                dev.loader = out.loader.unwrap_or("(already loaded)".into());
            }
        }
        let mems: Vec<&str> = if mem_choice == "ufs" || mem_choice == "emmc" { vec![mem_choice] } else { vec!["ufs", "emmc"] };
        let mut found = None;
        for mem in mems {
            let (rc, lines) = self.fh(&["--getstorageinfo=0".into()], None, 0, Some(mem));
            if rc == 0 {
                found = Some((mem, lines));
                break;
            }
        }
        let Some((mem, lines)) = found else {
            return Err("The phone did not answer in Firehose mode. Check the loader, the port and the storage type, \
                        then unplug / replug the phone in EDL mode.".into());
        };
        self.memory = mem.to_string();
        let text = lines.join(" ").replace("&quot;", "\"");
        let num = |re: &str| Regex::new(re).unwrap().captures(&text).and_then(|c| c[1].parse::<u64>().ok());
        let luns = num(r#""num_physical"\s*:\s*(\d+)"#);
        let block = num(r#""block_size"\s*:\s*(\d+)"#);
        let payload = num(r"MaxPayloadSizeToTargetInBytes = (\d+)");
        let target = Regex::new(r#""prod_name"\s*:\s*"([^"]*)""#).unwrap().captures(&text).map(|c| c[1].to_string());
        self.s = block.unwrap_or(if mem == "ufs" { 4096 } else { 512 });
        self.luns = if mem == "emmc" { 1 } else { luns.unwrap_or(6) as u32 };
        self.parts = flash::keyed(&self.read_gpts());
        self.say(&format!("Found {} partitions on {} LUN(s).", self.parts.len(), self.luns),
                 if self.parts.is_empty() { Lvl::Err } else { Lvl::Ok });
        self.progress(100.0);
        dev.memory = mem.to_string();
        dev.luns = self.luns;
        dev.sector = self.s;
        dev.payload = payload.map(size_text).unwrap_or("-".into());
        dev.target = target.unwrap_or("-".into());
        dev.parts = self.parts.clone();
        Ok(dev)
    }

    /// Read the GPT of every LUN with one fh_loader run, then parse it here.
    fn read_gpts(&self) -> Vec<(String, u32, u64, u64)> {
        let s = self.s;
        let first = if s == 4096 { 6 } else { 34 }; // MBR + header + 128 entries
        let read = |l: u32, n: u64| format!("  <read SECTOR_SIZE_IN_BYTES=\"{s}\" filename=\"gpt_lun{l}.bin\" \
            physical_partition_number=\"{l}\" num_partition_sectors=\"{n}\" start_sector=\"0\" />\n");
        let body: String = (0..self.luns).map(|l| read(l, first)).collect();
        for l in 0..self.luns {
            let _ = std::fs::remove_file(self.work.join(format!("gpt_lun{l}.bin")));
        }
        if let Err(e) = self.fh_xml(&body, "read_gpt.xml", &[], None, 0) {
            self.say(&format!("Not every LUN could be read ({e})."), Lvl::Dim);
        }
        let mut parts = Vec::new();
        for l in 0..self.luns {
            let path = self.work.join(format!("gpt_lun{l}.bin"));
            let Ok(mut d) = std::fs::read(&path) else { continue };
            let Some((mut p, need)) = flash::parse_gpt(&d, s as usize, l) else {
                self.say(&format!("LUN {l}: no GPT"), Lvl::Dim);
                continue;
            };
            if need > d.len() {
                // bigger table: read it again in full
                let n = (need as u64).div_ceil(s);
                if self.fh_xml(&read(l, n), "read_gpt_big.xml", &[], None, 0).is_ok() {
                    d = std::fs::read(&path).unwrap_or(d);
                    p = flash::parse_gpt(&d, s as usize, l).map(|x| x.0).unwrap_or(p);
                }
            }
            parts.extend(p);
        }
        parts
    }

    fn part(&self, name: &str) -> R<&Part> {
        self.parts.iter().find(|p| p.name == name).ok_or(format!("Partition not found: {name}"))
    }

    // ------------------------------------------------------------ partitions
    pub fn read_parts(&self, names: &[String], out: &Path) -> R<()> {
        let s = self.s;
        let mut body = String::new();
        for n in names {
            let p = self.part(n)?;
            body += &format!("  <read SECTOR_SIZE_IN_BYTES=\"{s}\" filename={} physical_partition_number=\"{}\" \
                num_partition_sectors=\"{}\" start_sector=\"{}\" label={} />\n", q(&format!("{n}.img")), p.lun, p.count, p.first, q(n));
        }
        self.fh_xml(&body, "read.xml", &[], Some(out), names.len())?;
        self.progress(100.0);
        self.say(&format!("{} partition(s) saved in {}", names.len(), out.display()), Lvl::Ok);
        Ok(())
    }

    /// Checks before writing: size, sparse, same file name twice. Empty list = all good.
    pub fn check_write(&self, jobs: &[(String, PathBuf)]) -> Vec<String> {
        let mut bad = Vec::new();
        for (name, path) in jobs {
            let Ok(p) = self.part(name) else {
                bad.push(format!("Partition not found: {name}"));
                continue;
            };
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            if !path.is_file() {
                bad.push(format!("{name}: file not found: {}", path.display()));
            } else if size > p.count * self.s {
                bad.push(format!("{name}: file {} > partition {}", size_text(size), size_text(p.count * self.s)));
            }
            if flash::is_sparse(path) {
                bad.push(format!("{name}: {} is an Android sparse image - use Flash for it", file_name(path)));
            }
        }
        let names: Vec<String> = jobs.iter().map(|(_, p)| file_name(p).to_lowercase()).collect();
        if names.iter().collect::<HashSet<_>>().len() != names.len() {
            bad.push("Two files have the same name in different folders.\nfh_loader finds files by name: rename one of them.".into());
        }
        bad
    }

    /// jobs = [(partition, file)] -> one fh_loader run with <program> for each, files found via --search_path.
    pub fn write_jobs(&self, jobs: &[(String, PathBuf)]) -> R<()> {
        let bad = self.check_write(jobs);
        if !bad.is_empty() {
            return Err(format!("Nothing written:\n{}", bad.join("\n")));
        }
        let s = self.s;
        let (mut folders, mut body) = (Vec::<String>::new(), String::new());
        for (name, path) in jobs {
            let p = self.part(name)?;
            let dir = path.parent().unwrap_or(Path::new(".")).to_string_lossy().into_owned();
            if !folders.contains(&dir) {
                folders.push(dir);
            }
            let n = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0).div_ceil(s);
            body += &format!("  <program SECTOR_SIZE_IN_BYTES=\"{s}\" filename={} physical_partition_number=\"{}\" \
                num_partition_sectors=\"{n}\" start_sector=\"{}\" label={} />\n", q(&file_name(path)), p.lun, p.first, q(name));
        }
        self.fh_xml(&body, "write.xml", &[format!("--search_path={}", folders.join(",")), "--showpercentagecomplete".into()],
                    None, jobs.len())?;
        self.progress(100.0);
        self.say(&format!("{} partition(s) written.", jobs.len()), Lvl::Ok);
        Ok(())
    }

    /// <partition>.img files of a folder that match this phone's partitions.
    pub fn restore_jobs(&self, dir: &Path) -> Vec<(String, PathBuf)> {
        let mut files = std::collections::HashMap::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.to_lowercase().ends_with(".img") {
                    files.insert(n[..n.len() - 4].to_string(), e.path());
                }
            }
        }
        self.parts.iter().filter_map(|p| files.get(&p.name).map(|f| (p.name.clone(), f.clone()))).collect()
    }

    pub fn erase(&self, names: &[String]) -> R<()> {
        let s = self.s;
        let mut body = String::new();
        for n in names {
            let p = self.part(n)?;
            body += &format!("  <erase SECTOR_SIZE_IN_BYTES=\"{s}\" physical_partition_number=\"{}\" \
                num_partition_sectors=\"{}\" start_sector=\"{}\" label={} />\n", p.lun, p.count, p.first, q(n));
        }
        self.fh_xml(&body, "erase.xml", &[], None, 0)?;
        self.progress(100.0);
        self.say(&format!("{} partition(s) erased.", names.len()), Lvl::Ok);
        Ok(())
    }

    pub fn read_sectors(&self, lun: u64, start: u64, count: u64, file: &Path) -> R<()> {
        let body = format!("  <read SECTOR_SIZE_IN_BYTES=\"{}\" filename={} physical_partition_number=\"{lun}\" \
            num_partition_sectors=\"{count}\" start_sector=\"{start}\" />\n", self.s, q(&file_name(file)));
        self.fh_xml(&body, "read_sectors.xml", &[], file.parent(), 0)?;
        self.progress(100.0);
        self.say(&format!("Saved {}", file.display()), Lvl::Ok);
        Ok(())
    }

    pub fn send_xml(&self, f: &Path) -> R<()> {
        let dir = f.parent().unwrap_or(Path::new("."));
        let (rc, _) = self.fh(&[format!("--sendxml={}", f.display()), format!("--search_path={}", dir.display()),
                                "--showpercentagecomplete".into()], Some(dir), 0, None);
        if rc != 0 {
            return Err("fh_loader returned an error (details: work\\last_tool_output.txt)".into());
        }
        self.say("Done.", Lvl::Ok);
        Ok(())
    }

    pub fn power(&self, mode: &str) -> R<()> {
        self.fh_xml(&format!("  <power value=\"{mode}\" />\n"), "power.xml", &[], None, 0)?;
        self.say(if mode == "reset_to_edl" { "Done. Press CONNECT again when the phone is back in EDL mode." } else { "Done." },
                 Lvl::Ok);
        Ok(())
    }

    // ------------------------------------------------------------ flash
    /// Every check BEFORE anything is written.
    pub fn flash_prepare(&self, dir: &Path) -> R<FlashJob> {
        let xmls = flash::find_flash_xml(dir)?;
        if xmls.is_empty() {
            return Err(format!("No rawprogramN.xml / patchN.xml in\n{}\nor its subfolders.", dir.display()));
        }
        let (writes, patches) = flash::flash_plan(&xmls, self.s)?;
        let (labels, mut summary) = flash::flash_summary(&writes, patches, self.s);
        let sparse = flash::sparse_programs(&xmls);
        if !sparse.is_empty() {
            let mut names: Vec<String> = sparse.iter().map(|p| file_name(p)).collect();
            names.sort();
            names.dedup();
            summary += &format!("\n\n{} sparse image(s) ({}) will be unpacked into pieces first (fh_loader cannot write \
                                 sparse images).", sparse.len(), names.join(", "));
        }
        let boot = if self.memory == "ufs" {
            writes.iter().filter(|w| w.label.to_lowercase().starts_with("xbl") && (w.lun == 1 || w.lun == 2)).map(|w| w.lun).min()
        } else {
            None
        };
        if let Some(b) = boot {
            summary += &format!("\n\nBoot LUN will be set to {b} (xbl), like MiFlash / QFIL.");
        }
        Ok(FlashJob { xmls, labels, summary, boot })
    }

    pub fn flash(&self, job: &FlashJob, reset: bool) -> R<()> {
        let folder = job.xmls[0].parent().unwrap_or(Path::new(".")).to_path_buf();
        let pieces = self.work.join("unsparse");
        let _ = std::fs::remove_dir_all(&pieces);
        std::fs::create_dir_all(&pieces).map_err(|e| format!("{}: {e}", pieces.display()))?;
        let run = || -> R<(i32, Vec<String>)> {
            let me = self.clone();
            let log = move |t: &str| me.say(t, Lvl::Dim);
            let mut send = Vec::new();
            for x in &job.xmls {
                if file_name(x).to_lowercase().starts_with("rawprogram") {
                    send.push(flash::unsparse_xml(x, &pieces, self.s, &log)?);
                } else {
                    send.push(x.clone());
                }
            }
            let mut args = vec![format!("--sendxml={}", send.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join(",")),
                                format!("--search_path={},{}", pieces.display(), folder.display()),
                                "--showpercentagecomplete".into()];
            if let Some(b) = job.boot {
                args.push(format!("--setactivepartition={b}"));
            }
            if reset {
                args.push("--reset".into());
            }
            Ok(self.fh(&args, None, 0, None))
        };
        let result = run();
        let _ = std::fs::remove_dir_all(&pieces);
        let (rc, lines) = result?;
        if rc != 0 {
            let said = lines.iter().filter(|l| l.contains("TARGET SAID") && l.contains("ERROR"))
                .filter_map(|l| l.split_once("TARGET SAID:").map(|x| x.1.trim().trim_matches('\'').to_string())).last();
            return Err(format!("{}\nFLASH NOT COMPLETE: the phone will probably not boot. Fix the problem and flash ALL \
                                files again.  (details: work\\last_tool_output.txt)",
                               said.unwrap_or("fh_loader stopped with an error".into())));
        }
        self.progress(100.0);
        self.say(&format!("Flash done.{}", if reset { " The phone reboots now." } else { "" }), Lvl::Ok);
        Ok(())
    }
}

//! Sahara (Qualcomm EDL first stage): read Serial / HWID / PK hash, choose the loader from the
//! Loaders folder and upload it. Works on a COM port and, for the tests, on a named pipe.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::Communication::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

pub type R<T> = Result<T, String>;

/// COM port (or named pipe) with a pushback buffer, so packets are never lost or mixed.
pub struct Port {
    h: HANDLE,
    pipe: bool,
    buf: Vec<u8>,
}

unsafe impl Send for Port {}

impl Drop for Port {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.h) };
    }
}

impl Port {
    /// `name`: COM6, \\.\COM6 or \\.\pipe\x
    pub fn open(name: &str) -> R<Port> {
        let path = if name.starts_with("\\\\") { name.to_string() } else { format!("\\\\.\\{name}") };
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let h = unsafe {
            CreateFileW(wide.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0,
                        std::ptr::null_mut())
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(format!("Cannot open {name}: {}\nIs the port used by another program, or was the phone unplugged?",
                               std::io::Error::last_os_error()));
        }
        let pipe = unsafe { GetFileType(h) } == FILE_TYPE_PIPE;
        if !pipe {
            unsafe {
                let mut dcb: DCB = std::mem::zeroed();
                dcb.DCBlength = std::mem::size_of::<DCB>() as u32;
                if GetCommState(h, &mut dcb) != 0 {
                    dcb.BaudRate = 115200;
                    dcb.ByteSize = 8;
                    dcb._bitfield = 1 | (1 << 4); // fBinary, fDtrControl = DTR_CONTROL_ENABLE
                    SetCommState(h, &dcb);
                }
                EscapeCommFunction(h, SETDTR);
                PurgeComm(h, PURGE_RXCLEAR | PURGE_TXCLEAR);
            }
        }
        Ok(Port { h, pipe, buf: Vec::new() })
    }

    pub fn write(&mut self, data: &[u8]) -> R<()> {
        let mut done = 0usize;
        while done < data.len() {
            let mut n = 0u32;
            let ok = unsafe {
                WriteFile(self.h, data[done..].as_ptr(), (data.len() - done).min(1 << 20) as u32, &mut n,
                          std::ptr::null_mut())
            };
            if ok == 0 || n == 0 {
                return Err(format!("Write to the port failed: {}", std::io::Error::last_os_error()));
            }
            done += n as usize;
        }
        Ok(())
    }

    /// Read what arrives within `timeout` (returns as soon as some bytes are there). 0 = nothing.
    fn fill(&mut self, timeout: f64) -> usize {
        let mut tmp = vec![0u8; 1 << 16];
        let mut n = 0u32;
        if self.pipe {
            let end = Instant::now() + Duration::from_secs_f64(timeout);
            loop {
                let mut avail = 0u32;
                let ok = unsafe {
                    PeekNamedPipe(self.h, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut())
                };
                if ok == 0 {
                    return 0;
                }
                if avail > 0 {
                    let want = avail.min(tmp.len() as u32);
                    unsafe { ReadFile(self.h, tmp.as_mut_ptr(), want, &mut n, std::ptr::null_mut()) };
                    break;
                }
                if Instant::now() >= end {
                    return 0;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        } else {
            unsafe {
                let t = COMMTIMEOUTS {
                    ReadIntervalTimeout: u32::MAX,
                    ReadTotalTimeoutMultiplier: u32::MAX,
                    ReadTotalTimeoutConstant: ((timeout * 1000.0) as u32).max(1),
                    WriteTotalTimeoutMultiplier: 0,
                    WriteTotalTimeoutConstant: 10000,
                };
                SetCommTimeouts(self.h, &t);
                if ReadFile(self.h, tmp.as_mut_ptr(), tmp.len() as u32, &mut n, std::ptr::null_mut()) == 0 {
                    return 0;
                }
            }
        }
        self.buf.extend_from_slice(&tmp[..n as usize]);
        n as usize
    }

    pub fn read(&mut self, n: usize, timeout: f64) -> Vec<u8> {
        while self.buf.len() < n && self.fill(timeout) > 0 {}
        let k = n.min(self.buf.len());
        self.buf.drain(..k).collect()
    }

    pub fn read_xml(&mut self, timeout: f64) -> String {
        let find = |b: &[u8]| b.windows(7).position(|w| w == b"</data>");
        while find(&self.buf).is_none() && self.fill(timeout) > 0 {}
        let i = find(&self.buf).map(|i| i + 7).unwrap_or(self.buf.len());
        let out: Vec<u8> = self.buf.drain(..i).collect();
        String::from_utf8_lossy(&out).into_owned()
    }

    pub fn drain(&mut self) -> Vec<u8> {
        let mut data: Vec<u8> = std::mem::take(&mut self.buf);
        while self.fill(0.3) > 0 {
            data.append(&mut self.buf);
        }
        data
    }
}

fn u32le(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}

fn u64le(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}

fn pack(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn pkt(p: &mut Port, timeout: f64) -> (Option<u32>, Vec<u8>) {
    let hdr = p.read(8, timeout);
    if hdr.len() < 8 {
        return (None, vec![]);
    }
    let (cmd, ln) = (u32le(&hdr, 0), u32le(&hdr, 4) as usize);
    let mut all = hdr;
    all.extend(p.read(ln.saturating_sub(8), 5.0));
    (Some(cmd), all)
}

fn is_hello(b: &[u8]) -> bool {
    b.len() >= 0x30 && u32le(b, 0) == 1 && u32le(b, 4) == 0x30
}

fn hello_rsp(p: &mut Port, hello: &[u8], mode: u32) -> R<()> {
    let version = u32le(hello, 8).max(2);
    p.write(&pack(&[2, 0x30, version, 1, 0, mode, 1, 2, 3, 4, 5, 6]))
}

fn execute(p: &mut Port, cmd: u32) -> R<Option<Vec<u8>>> {
    p.write(&pack(&[0x0D, 0x0C, cmd]))?;
    let (rc, rsp) = pkt(p, 3.0);
    if rc != Some(0x0E) || rsp.len() < 16 {
        return Ok(None);
    }
    p.write(&pack(&[0x0F, 0x0C, cmd]))?;
    Ok(Some(p.read(u32le(&rsp, 12) as usize, 5.0)))
}

pub struct Info {
    pub serial: String,
    pub hwid: String,
    pub pkhash: String,
}

/// Serial, HWID, PK hash (Sahara v2 and v3). Returns the info and the new HELLO, or None.
fn device_info(p: &mut Port, hello: &[u8]) -> R<Option<(Info, Vec<u8>)>> {
    hello_rsp(p, hello, 3)?;
    if pkt(p, 3.0).0 != Some(0x0B) {
        return Ok(None);
    }
    let v3 = u32le(hello, 8) >= 3;
    let serial = execute(p, 0x01)?;
    let mut pk = execute(p, 0x03)?.unwrap_or_default();
    pk = if pk.len() >= 64 && pk[32..64] == pk[..32] { pk[..32].to_vec() } else { pk[..pk.len().min(48)].to_vec() };
    let hwid = if v3 {
        let cid = execute(p, 0x0A)?.unwrap_or_default();
        if cid.len() >= 44 {
            format!("{:08x}{:04x}{:04x}", u32le(&cid, 36), u16::from_le_bytes([cid[40], cid[41]]),
                    u16::from_le_bytes([cid[42], cid[43]]))
        } else {
            "0".repeat(16)
        }
    } else {
        format!("{:016x}", u64le(&execute(p, 0x02)?.unwrap_or_default(), 0))
    };
    let info = Info {
        serial: serial.filter(|s| s.len() >= 4).map(|s| format!("{:08x}", u32le(&s, 0))).unwrap_or("?".into()),
        hwid,
        pkhash: pk.iter().map(|b| format!("{b:02x}")).collect(),
    };
    p.write(&pack(&[0x0C, 0x0C, 0]))?; // back to image transfer mode
    let (cmd, new_hello) = pkt(p, 3.0);
    Ok(if cmd == Some(0x01) { Some((info, new_hello)) } else { None })
}

/// Loader for this phone: exact HWID + PK hash first, then chip id (first 8 hex digits) + PK hash.
pub fn find_loader(dir: &Path, hwid: &str, pkhash: &str) -> R<PathBuf> {
    let mut files = Vec::new();
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(d) {
            let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            v.sort();
            for p in v {
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().and_then(|e| e.to_str()).map(|e| {
                    matches!(e.to_ascii_lowercase().as_str(), "bin" | "elf" | "mbn" | "melf")
                }) == Some(true) {
                    out.push(p);
                }
            }
        }
    }
    walk(dir, &mut files);
    let pk = &pkhash[..pkhash.len().min(16)];
    for prefix in [hwid, &hwid[..hwid.len().min(8)]] {
        for f in &files {
            let name = f.file_name().unwrap().to_string_lossy().to_lowercase();
            if !pk.is_empty() && name.starts_with(prefix) && name.contains(pk) {
                return Ok(f.clone());
            }
        }
    }
    Err(format!("No loader for HWID {hwid} PK_HASH {pk} in the Loaders folder.\nChoose the loader by hand with the … button."))
}

fn reset_sahara(p: &mut Port) -> R<Option<Vec<u8>>> {
    p.drain();
    p.write(&pack(&[0x13, 8]))?; // phone restarts Sahara and sends HELLO
    let (cmd, hello) = pkt(p, 3.0);
    Ok(if cmd == Some(0x01) { Some(hello) } else { None })
}

pub struct Outcome {
    pub hwid: Option<String>,
    pub loader: Option<String>, // None = phone was already in Firehose mode
}

fn upload(p: &mut Port, hello: Vec<u8>, loaders: &Path, log: &dyn Fn(&str)) -> R<Outcome> {
    if u32le(&hello, 20) == 2 {
        return Err("Phone is in crash-dump (memory debug) mode, not EDL. Reboot it into EDL.".into());
    }
    let (hello, info) = match device_info(p, &hello)? {
        Some((info, h)) => {
            log(&format!("Serial 0x{}  HWID 0x{}  PK_HASH {}", info.serial, info.hwid, info.pkhash));
            (h, info)
        }
        None => {
            log("Phone did not report its HWID (command mode not supported).");
            let _ = reset_sahara(p)?;
            return Err("Choose the loader by hand with the … button.".into());
        }
    };
    let loader = find_loader(loaders, &info.hwid, &info.pkhash)?;
    let name = loader.file_name().unwrap().to_string_lossy().into_owned();
    log(&format!("Loader: {name}"));
    let data = std::fs::read(&loader).map_err(|e| format!("Cannot read {}: {e}", loader.display()))?;
    hello_rsp(p, &hello, 0)?;
    loop {
        let (cmd, pk) = pkt(p, 10.0);
        let (off, ln) = match cmd {
            Some(0x03) => (u32le(&pk, 12) as usize, u32le(&pk, 16) as usize),
            Some(0x12) => (u64le(&pk, 16) as usize, u64le(&pk, 24) as usize),
            Some(0x04) => {
                let status = u32le(&pk, 12);
                if status != 0 {
                    return Err(format!("Loader rejected by phone (Sahara status 0x{status:x}). Wrong loader for this \
                                        phone, or the phone needs a signed/authorized loader."));
                }
                p.write(&pack(&[0x05, 8]))?; // DONE
                pkt(p, 3.0);
                log("Loader uploaded.");
                std::thread::sleep(Duration::from_millis(500));
                return Ok(Outcome { hwid: Some(info.hwid), loader: Some(name) });
            }
            None => return Err("Phone stopped answering during loader upload. Re-enter EDL and try again.".into()),
            Some(c) => return Err(format!("Unexpected Sahara packet 0x{c:x}")),
        };
        let mut chunk = data.get(off..(off + ln).min(data.len())).unwrap_or(&[]).to_vec();
        chunk.resize(ln, 0xff);
        p.write(&chunk)?; // whole chunk in ONE write
    }
}

/// Bring the phone to Firehose mode with the loader chosen from `loaders`, whatever state it is in.
pub fn auto_connect(port: &str, loaders: &Path, log: &dyn Fn(&str)) -> R<Outcome> {
    let mut p = Port::open(port)?;
    let first = p.drain();
    if is_hello(&first) {
        return upload(&mut p, first[..0x30].to_vec(), loaders, log);
    }
    p.write(b"<?xml version=\"1.0\" ?><data><nop /></data>")?;
    if p.read_xml(1.0).contains("<?xml") {
        p.drain();
        return Ok(Outcome { hwid: None, loader: None }); // already in Firehose
    }
    match reset_sahara(&mut p)? {
        Some(h) => upload(&mut p, h, loaders, log),
        None => Err("Phone not responding. Re-enter EDL (hold Vol+ and Vol-, plug USB).".into()),
    }
}

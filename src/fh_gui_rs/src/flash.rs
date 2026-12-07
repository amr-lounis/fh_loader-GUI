//! GPT, rawprogram / patch checks and Android sparse images (same rules as qedl.py).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use regex::Regex;

pub type R<T> = Result<T, String>;
pub const SPARSE: [u8; 4] = 0xED26FF3Au32.to_le_bytes();

#[derive(Clone, Debug)]
pub struct Part {
    pub name: String, // unique, file-safe
    pub lun: u32,
    pub first: u64,
    pub count: u64,
}

pub fn is_sparse(path: &Path) -> bool {
    let mut b = [0u8; 4];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b == SPARSE
}

/// GPT partitions of one LUN from the bytes of its first sectors. Returns (parts, bytes needed for the full table).
pub fn parse_gpt(d: &[u8], s: usize, lun: u32) -> Option<(Vec<(String, u32, u64, u64)>, usize)> {
    let hdr = d.get(s..s + 92)?;
    if &hdr[..8] != b"EFI PART" {
        return None;
    }
    let lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap()) as usize;
    let num = u32::from_le_bytes(hdr[80..84].try_into().unwrap()) as usize;
    let size = u32::from_le_bytes(hdr[84..88].try_into().unwrap()) as usize;
    let need = lba * s + num * size;
    let mut parts = Vec::new();
    for i in 0..num {
        let at = lba * s + i * size;
        let Some(e) = d.get(at..at + 128) else { continue };
        if e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let f = u64::from_le_bytes(e[32..40].try_into().unwrap());
        let last = u64::from_le_bytes(e[40..48].try_into().unwrap());
        let u16s: Vec<u16> = e[56..128].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let name = String::from_utf16_lossy(&u16s).split('\0').next().unwrap_or("").trim().to_string();
        if last >= f {
            parts.push((name, lun, f, last - f + 1));
        }
    }
    Some((parts, need))
}

/// Every partition gets a unique, file-safe name: duplicates get _lunN, empty names get partN.
pub fn keyed(parts: &[(String, u32, u64, u64)]) -> Vec<Part> {
    let bad = Regex::new(r"[^\w.-]").unwrap();
    let mut out: Vec<Part> = Vec::new();
    let mut used = std::collections::HashSet::new();
    for (i, (name, lun, first, count)) in parts.iter().enumerate() {
        let mut key = bad.replace_all(name, "_").into_owned();
        if key.is_empty() {
            key = format!("part{i}");
        }
        if !name.is_empty() && parts.iter().filter(|p| &p.0 == name).count() > 1 {
            key += &format!("_lun{lun}");
        }
        let (base, mut n) = (key.clone(), 2);
        while used.contains(&key) {
            key = format!("{base}_{n}");
            n += 1;
        }
        used.insert(key.clone());
        out.push(Part { name: key, lun: *lun, first: *first, count: *count });
    }
    out
}

/// Sector values may only hold digits and + - * / ( ) ('.' marks decimal in Qualcomm XML).
pub fn check_expr(expr: &str) -> R<String> {
    let e = expr.replace('.', "");
    let e = e.trim();
    if e.is_empty() || !e.chars().all(|c| c.is_ascii_digit() || " \t+-*/()".contains(c)) {
        return Err(format!("Bad sector value in XML: {expr}"));
    }
    Ok(e.to_string())
}

fn num_attr(v: Option<&str>) -> R<u64> {
    let v = v.filter(|v| !v.trim().is_empty()).unwrap_or("0");
    let e = check_expr(v)?;
    e.trim().parse::<u64>().map_err(|_| format!("Bad number in XML: {e}"))
}

/// rawprogramN.xml / patchN.xml in a folder or its subfolders (first folder level that has any, max 2 deep).
pub fn find_flash_xml(folder: &Path) -> R<Vec<PathBuf>> {
    let re = Regex::new(r"(?i)^(rawprogram|patch)\d+\.xml$").unwrap();
    let mut level_dirs = vec![folder.to_path_buf()];
    for _ in 0..=2 {
        let mut found = Vec::new();
        let mut next = Vec::new();
        for d in &level_dirs {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    next.push(p);
                } else if re.is_match(&e.file_name().to_string_lossy()) {
                    found.push(p);
                }
            }
        }
        if !found.is_empty() {
            let mut seen: std::collections::BTreeMap<String, Vec<PathBuf>> = Default::default();
            for f in &found {
                seen.entry(f.file_name().unwrap().to_string_lossy().to_lowercase()).or_default().push(f.clone());
            }
            let twice: Vec<String> = seen.values().filter(|v| v.len() > 1).flatten()
                .map(|p| format!("  {}", p.display())).collect();
            if !twice.is_empty() {
                return Err(format!("More than one firmware in this folder, choose the right subfolder:\n{}",
                                   twice.join("\n")));
            }
            found.sort_by_key(|f| {
                let n = f.file_name().unwrap().to_string_lossy().to_lowercase();
                (n.starts_with("patch"), f.to_string_lossy().to_lowercase())
            });
            return Ok(found);
        }
        next.sort();
        level_dirs = next;
    }
    Ok(vec![])
}

pub enum Data {
    Raw { off: u64, len: u64 },
    Fill { pattern: [u8; 4], len: u64 },
}

pub struct SparseOp {
    pub sector: u64, // offset inside the partition, in sectors
    pub sectors: u64,
    pub data: Data,
}

/// Android sparse image -> pieces with data (DONT_CARE skipped), unpacked size.
pub fn sparse_ops(path: &Path, s: u64) -> R<(Vec<SparseOp>, u64)> {
    let name = path.display();
    let mut f = File::open(path).map_err(|e| format!("{name}: {e}"))?;
    let fsize = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut h = [0u8; 28];
    f.read_exact(&mut h).map_err(|_| format!("{name}: sparse image is truncated."))?;
    let fhdr = u16::from_le_bytes([h[8], h[9]]) as u64;
    let chdr = u16::from_le_bytes([h[10], h[11]]) as u64;
    let blk = u32::from_le_bytes(h[12..16].try_into().unwrap()) as u64;
    let blocks = u32::from_le_bytes(h[16..20].try_into().unwrap()) as u64;
    let chunks = u32::from_le_bytes(h[20..24].try_into().unwrap());
    if blk == 0 || blk % s != 0 {
        return Err(format!("{name}: sparse block size {blk} does not match sector size {s}."));
    }
    let mut ops = Vec::new();
    let mut pos = 0u64;
    let mut at_hdr = fhdr;
    for _ in 0..chunks {
        f.seek(SeekFrom::Start(at_hdr)).ok();
        let mut c = [0u8; 12];
        f.read_exact(&mut c).map_err(|_| format!("{name}: sparse image is truncated."))?;
        let ctype = u16::from_le_bytes([c[0], c[1]]);
        let nblk = u32::from_le_bytes(c[4..8].try_into().unwrap()) as u64;
        let size = u32::from_le_bytes(c[8..12].try_into().unwrap()) as u64;
        let (at, n) = (at_hdr + chdr, nblk * blk);
        match ctype {
            0xCAC1 => {
                if at + n > fsize {
                    return Err(format!("{name}: sparse image is truncated."));
                }
                ops.push(SparseOp { sector: pos * blk / s, sectors: n / s, data: Data::Raw { off: at, len: n } });
            }
            0xCAC2 => {
                let mut p = [0u8; 4];
                f.seek(SeekFrom::Start(at)).ok();
                f.read_exact(&mut p).map_err(|_| format!("{name}: sparse image is truncated."))?;
                ops.push(SparseOp { sector: pos * blk / s, sectors: n / s, data: Data::Fill { pattern: p, len: n } });
            }
            0xCAC3 | 0xCAC4 => {}
            t => return Err(format!("{name}: bad sparse chunk type 0x{t:x}.")),
        }
        at_hdr = at_hdr + size;
        pos += nblk;
    }
    Ok((ops, blocks * blk))
}

pub struct Write1 {
    pub label: String,
    pub lun: u32,
    pub sectors: u64,
}

fn order_key(f: &Path) -> (u64, String) {
    let n = f.to_string_lossy().to_string();
    let m = Regex::new(r"(?i)(\d+)\.xml$").unwrap();
    (m.captures(&n).and_then(|c| c[1].parse().ok()).unwrap_or(1 << 30), n)
}

/// Check rawprogram / patch files BEFORE anything is written. Returns (writes, number of DISK patches).
pub fn flash_plan(xml_files: &[PathBuf], s: u64) -> R<(Vec<Write1>, usize)> {
    let mut files = xml_files.to_vec();
    files.sort_by_key(|f| order_key(f));
    let (mut writes, mut patches) = (Vec::new(), 0usize);
    for xf in &files {
        let text = std::fs::read_to_string(xf).map_err(|e| format!("Cannot read {}: {e}", xf.display()))?;
        let doc = roxmltree::Document::parse(&text).map_err(|e| format!("Cannot read {}: {e}", xf.display()))?;
        let folder = xf.parent().unwrap_or(Path::new("."));
        let xname = xf.file_name().unwrap().to_string_lossy();
        let elems: Vec<_> = doc.root_element().children().filter(|e| e.is_element()).collect();
        let mut pieces = std::collections::HashSet::new();
        for e in &elems {
            if e.tag_name().name() == "program" && num_attr(e.attribute("file_sector_offset"))? != 0 {
                pieces.insert(e.attribute("filename").unwrap_or("").to_string());
            }
        }
        for e in &elems {
            let tag = e.tag_name().name();
            if tag != "program" && tag != "patch" {
                continue;
            }
            if let Some(ss) = e.attribute("SECTOR_SIZE_IN_BYTES") {
                if ss.trim().parse::<u64>().ok() != Some(s) {
                    return Err(format!("{xname} is for {ss}-byte sectors, this phone uses {s} ({}). These files are \
                                        not for this phone.", if s == 4096 { "UFS" } else { "eMMC" }));
                }
            }
            check_expr(&e.attribute("start_sector").unwrap_or("0").replace("NUM_DISK_SECTORS", "1"))?;
            let fname = e.attribute("filename").unwrap_or("");
            let label = e.attribute("label").unwrap_or("");
            if tag == "patch" {
                if fname.eq_ignore_ascii_case("DISK") {
                    patches += 1;
                }
                continue;
            }
            if fname.is_empty() {
                continue; // filename="" means: leave this one alone
            }
            let path = folder.join(fname);
            if !path.is_file() {
                return Err(format!("File not found for '{label}': {}", path.display()));
            }
            let lun: u32 = e.attribute("physical_partition_number").unwrap_or("0").trim().parse().unwrap_or(0);
            let num = num_attr(e.attribute("num_partition_sectors"))?;
            let off = num_attr(e.attribute("file_sector_offset"))? * s;
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let (counts, full): (Vec<u64>, u64) = if off == 0 && is_sparse(&path) {
                let (ops, full) = sparse_ops(&path, s)?;
                (ops.iter().map(|o| o.sectors).collect(), full)
            } else {
                if off > size {
                    return Err(format!("file_sector_offset is past the end of {}", path.display()));
                }
                let rest = size - off;
                let length = if num > 0 && pieces.contains(fname) { rest.min(num * s) } else { rest };
                (vec![length.div_ceil(s)], length)
            };
            if num > 0 && full > num * s {
                return Err(format!("Image for '{label}' is bigger than the partition: {}", path.display()));
            }
            let l = if label.is_empty() { fname } else { label };
            writes.extend(counts.into_iter().filter(|&c| c > 0).map(|c| Write1 { label: l.to_string(), lun, sectors: c }));
        }
    }
    if writes.is_empty() && patches == 0 {
        return Err("Nothing to flash: no <program> with a filename and no DISK <patch> in the selected files.".into());
    }
    Ok((writes, patches))
}

pub fn flash_summary(writes: &[Write1], patches: usize, s: u64) -> (Vec<String>, String) {
    let mut labels: Vec<String> = Vec::new();
    for w in writes {
        if !labels.contains(&w.label) {
            labels.push(w.label.clone());
        }
    }
    let mib = writes.iter().map(|w| w.sectors).sum::<u64>() as f64 * s as f64 / 1048576.0;
    let mut text = format!("{} partitions, {mib:.1} MiB, {patches} patches", labels.len());
    if labels.iter().any(|l| l == "PrimaryGPT" || l == "BackupGPT") {
        text += ". The partition table (GPT) will be replaced";
    }
    (labels, text)
}

/// Images in <program> of these XML files that are Android sparse.
pub fn sparse_programs(xmls: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for x in xmls {
        let Ok(text) = std::fs::read_to_string(x) else { continue };
        let Ok(doc) = roxmltree::Document::parse(&text) else { continue };
        for e in doc.descendants().filter(|e| e.has_tag_name("program")) {
            let f = e.attribute("filename").unwrap_or("");
            let p = x.parent().unwrap().join(f);
            if !f.is_empty() && p.is_file() && is_sparse(&p) {
                found.push(p);
            }
        }
    }
    found
}

fn esc(v: &str) -> String {
    v.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

fn elem(tag: &str, attrs: &[(String, String)]) -> String {
    let a: String = attrs.iter().map(|(k, v)| format!(" {k}=\"{}\"", esc(v))).collect();
    format!("  <{tag}{a} />\n")
}

fn set(attrs: &mut Vec<(String, String)>, k: &str, v: String) {
    match attrs.iter_mut().find(|(n, _)| n == k) {
        Some(a) => a.1 = v,
        None => attrs.push((k.to_string(), v)),
    }
}

/// Copy of rawprogramN.xml where every sparse image is replaced by plain pieces (RAW / FILL runs);
/// DONT_CARE parts are skipped. Like QFIL's rawprogram_unsparse.xml.
pub fn unsparse_xml(xml_path: &Path, pieces: &Path, s: u64, log: &dyn Fn(&str)) -> R<PathBuf> {
    let folder = xml_path.parent().unwrap_or(Path::new("."));
    let text = std::fs::read_to_string(xml_path).map_err(|e| format!("Cannot read {}: {e}", xml_path.display()))?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| format!("Cannot read {}: {e}", xml_path.display()))?;
    let root = doc.root_element();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    let ra: String = root.attributes().map(|a| format!(" {}=\"{}\"", a.name(), esc(a.value()))).collect();
    out += &format!("<{}{ra}>\n", root.tag_name().name());
    let digits = Regex::new(r"^\s*\d+\.?\s*$").unwrap();
    for e in root.children().filter(|e| e.is_element()) {
        let tag = e.tag_name().name();
        let mut attrs: Vec<(String, String)> = e.attributes().map(|a| (a.name().to_string(), a.value().to_string())).collect();
        let fname = e.attribute("filename").unwrap_or("");
        let path = folder.join(fname);
        if !(tag == "program" && !fname.is_empty() && path.is_file() && is_sparse(&path)) {
            out += &elem(tag, &attrs);
            continue;
        }
        let (ops, _) = sparse_ops(&path, s)?;
        let mut runs: Vec<(u64, u64, Vec<&SparseOp>)> = Vec::new(); // merge touching chunks into one piece
        for o in &ops {
            match runs.last_mut() {
                Some(r) if r.0 + r.1 == o.sector => {
                    r.1 += o.sectors;
                    r.2.push(o);
                }
                _ => runs.push((o.sector, o.sectors, vec![o])),
            }
        }
        let base = path.file_stem().unwrap().to_string_lossy().into_owned();
        let start = e.attribute("start_sector").unwrap_or("0").to_string();
        log(&format!("Unpacking sparse {} into {} piece(s)…", path.file_name().unwrap().to_string_lossy(), runs.len()));
        let mut src = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        for (i, (off, cnt, list)) in runs.iter().enumerate() {
            let name = format!("{base}_{}.img", i + 1);
            let mut w = std::io::BufWriter::new(File::create(pieces.join(&name)).map_err(|e| format!("{name}: {e}"))?);
            for o in list {
                match &o.data {
                    Data::Raw { off, len } => {
                        src.seek(SeekFrom::Start(*off)).map_err(|e| e.to_string())?;
                        std::io::copy(&mut (&mut src).take(*len), &mut w).map_err(|e| format!("{name}: {e}"))?;
                    }
                    Data::Fill { pattern, len } => {
                        let block: Vec<u8> = pattern.iter().copied().cycle().take(1 << 20).collect();
                        let mut left = *len;
                        while left > 0 {
                            let k = left.min(block.len() as u64) as usize;
                            w.write_all(&block[..k]).map_err(|e| format!("{name}: {e}"))?;
                            left -= k as u64;
                        }
                    }
                }
            }
            w.flush().map_err(|e| format!("{name}: {e}"))?;
            let mut a = attrs.clone();
            set(&mut a, "filename", name);
            set(&mut a, "num_partition_sectors", cnt.to_string());
            set(&mut a, "file_sector_offset", "0".into());
            set(&mut a, "sparse", "false".into());
            let st = if *off == 0 {
                start.clone()
            } else if digits.is_match(&start) {
                (start.trim().trim_end_matches('.').parse::<u64>().unwrap_or(0) + off).to_string()
            } else {
                format!("{}+{off}", start.trim()) // e.g. NUM_DISK_SECTORS-5. : the phone computes it
            };
            set(&mut a, "start_sector", st);
            set(&mut a, "start_byte_hex", "0x0".into());
            set(&mut a, "size_in_KB", format!("{:.1}", (*cnt * s) as f64 / 1024.0));
            out += &elem(tag, &a);
        }
        attrs.clear();
    }
    out += &format!("</{}>\n", root.tag_name().name());
    let new = pieces.join(format!("unsparse_{}", xml_path.file_name().unwrap().to_string_lossy()));
    std::fs::write(&new, out).map_err(|e| format!("{}: {e}", new.display()))?;
    Ok(new)
}

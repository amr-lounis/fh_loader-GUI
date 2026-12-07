//! Minimal stand-in for GNU dlltool, for Rust's windows-gnu toolchain when MinGW binutils (as.exe) is not
//! installed. rustc calls it for `raw-dylib` imports:
//!   dlltool -d X.def -D X.dll -l out.lib -m i386:x86-64 -f --64 --no-leading-underscore --temp-prefix P
//! The import library is written by `ar_archive_writer` (the same code rustc uses for MSVC targets).

use std::fs::File;
use std::io::BufWriter;

use ar_archive_writer::{write_import_library, COFFShortExport, MachineTypes};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut def, mut dll, mut out, mut machine) = (None, None, None, MachineTypes::AMD64);
    let mut i = 0;
    while i < args.len() {
        let v = args.get(i + 1).cloned();
        match args[i].as_str() {
            "-d" | "--input-def" => def = v,
            "-D" | "--dllname" => dll = v,
            "-l" | "--output-lib" => out = v,
            "-m" | "--machine" => {
                machine = match v.as_deref().unwrap_or("") {
                    "i386" => MachineTypes::I386,
                    "arm64" | "aarch64" => MachineTypes::ARM64,
                    "arm" => MachineTypes::ARMNT,
                    _ => MachineTypes::AMD64,
                }
            }
            "-f" | "--as-flags" | "--temp-prefix" | "-S" | "--as" => {}
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    let (Some(def), Some(out)) = (def, out) else {
        eprintln!("dlltool (fh_gui helper): need -d file.def and -l out.lib");
        std::process::exit(1);
    };
    let text = std::fs::read_to_string(&def).unwrap_or_else(|e| {
        eprintln!("dlltool: cannot read {def}: {e}");
        std::process::exit(1)
    });
    let mut library = dll.unwrap_or_default();
    let mut exports = Vec::new();
    let mut in_exports = false;
    for line in text.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut words = line.split_whitespace();
        let first = words.next().unwrap();
        match first.to_ascii_uppercase().as_str() {
            "LIBRARY" | "NAME" => {
                if library.is_empty() {
                    library = words.next().unwrap_or("").trim_matches('"').to_string();
                }
                in_exports = false;
                continue;
            }
            "EXPORTS" => {
                in_exports = true;
                continue;
            }
            _ if !in_exports => continue,
            _ => {}
        }
        let (name, internal) = match first.split_once('=') {
            Some((a, b)) => (a.to_string(), Some(b.to_string())),
            None => (first.to_string(), None),
        };
        let mut e = COFFShortExport {
            name: name.trim_matches('"').to_string(),
            ext_name: internal,
            symbol_name: None,
            import_name: None,
            export_as: None,
            ordinal: 0,
            noname: false,
            data: false,
            private: false,
            constant: false,
        };
        for w in words {
            match w.to_ascii_uppercase().as_str() {
                "NONAME" => e.noname = true,
                "DATA" => e.data = true,
                "PRIVATE" => e.private = true,
                "CONSTANT" => e.constant = true,
                o if o.starts_with('@') => e.ordinal = o[1..].parse().unwrap_or(0),
                _ => {}
            }
        }
        exports.push(e);
    }
    let file = File::create(&out).unwrap_or_else(|e| {
        eprintln!("dlltool: cannot create {out}: {e}");
        std::process::exit(1)
    });
    if let Err(e) = write_import_library(&mut BufWriter::new(file), &library, &exports, machine, true, false, &[]) {
        eprintln!("dlltool: {e}");
        std::process::exit(1);
    }
}

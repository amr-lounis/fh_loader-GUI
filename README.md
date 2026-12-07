# fh_loader GUI

`gui.exe` is a window around Qualcomm's own tools in this folder, with the same look as qedl:
**QSaharaServer.exe** sends the Firehose loader, **fh_loader.exe** does every read, write, erase and flash.

- **`gui.exe`** (Rust, no Python needed): double-click it. It uses `fh_loader.exe`, `QSaharaServer.exe`
  and the `Loaders` folder **in its own folder** (the log shows the folder on start), so keep it next to them.
  Work files in `work\`. Nothing is saved between runs; "Reboot after flash" starts unticked.
  Source: `src\fh_gui_rs\`. Build with `src\fh_gui_rs\build.bat`. It needs Rust (windows-gnu), found through the
  environment variables `CARGO_HOME`, `RUSTUP_HOME` and `%CARGO_HOME%\bin` in `PATH` (set by the Rust installer),
  and it puts the new `gui.exe` here.
  `gui.exe --cli --port COM6 connect|read|write|erase|restore|readsec|sendxml|power|flash …` does the
  same work without a window (used by the tests).

Folder:

```
gui.exe             window (Rust)          fh_loader.exe       Qualcomm Firehose tool
QSaharaServer.exe   Qualcomm Sahara tool   Loaders\            loaders, chosen by HWID + PK hash
work\               work files and logs    _archive.bat        git commit + zip
src\                fh_gui_rs\ (Rust + build.bat), fh_loader\fh_loader.c, QSaharaServer\src, build_c_tools.bat
```

## Building the C tools (w64devkit)

`fh_loader.exe` and `QSaharaServer.exe` can be built from `src` with [w64devkit](https://github.com/skeeto/w64devkit)
(gcc + make for Windows).

**First add the `bin` folder of w64devkit to the `PATH` environment variable** (for example
`D:\Program_Files\_DEV\w64devkit\bin`: Windows Settings → "Edit the system environment variables" →
Environment Variables → `Path` → New). It must be the `bin` folder, where `gcc.exe` and `make.exe` are; the
w64devkit folder itself is not enough. Open a new window afterwards and check with `gcc --version`.

- **Both tools:** double-click `src\build_c_tools.bat`. The new `fh_loader.exe` and `QSaharaServer.exe` go to
  `src\build\` (the Qualcomm exes here are not replaced; copy them here yourself to use them).
- **QSaharaServer with make:** in `src\QSaharaServer\src` run `make` (→ `QSaharaServer.exe`), `make clean` to clean.
  The original Makefile was for Linux (`-D LINUXPC`, needs `termios.h`, so it failed on Windows with
  "termios.h: No such file or directory"); it now picks `-D WINDOWSPC` + `windows_utils.c` on Windows and builds `ks` on Linux.

Flags used with gcc: `-std=gnu11` (the code has `typedef int bool`), `-fcommon` (`LOG_LEVEL` is defined in a
header, else "multiple definition of LOG_LEVEL"), `-static -s` (the exe needs no extra DLL).
The sources have small changes for gcc (they still build with Visual Studio): `windows_utils.h` skips its own
`mode_t`, `kickstart_log.h` and `fh_loader.c` use the GNU form of the `dbg` macro, and `fh_loader.c` uses
`_WIN32` instead of `_MSC_VER`, includes `stdafx.h` only with Visual Studio, and calls `_mkdir`.
The source of `fh_loader.c` is the 2015 release (15.06.03), so it may know fewer options than the Qualcomm
`fh_loader.exe`.

## Using the GUI

1. Put the phone in EDL mode (Vol+ and Vol-, plug USB). The **Port** shows the Qualcomm 9008 COM port.
2. **Loader**: **Auto (Loaders)** is the default: on CONNECT the GUI reads the phone's HWID and PK hash
   (Sahara command mode) and takes the matching file from the `Loaders` folder (exact HWID + PK hash,
   then chip id + PK hash). The DEVICE box shows the HWID and the loader used.
   To force one loader, choose it with `…` (it is sent with QSaharaServer, for this run only);
   press `…` and **Cancel** to go back to Auto.
3. **CONNECT**: the loader is sent (skipped if the phone is already in Firehose mode),
   fh_loader reads the storage info and the GPT of every LUN. Storage **Auto** tries UFS, then eMMC.
4. Tick partitions (☐) and use **Read selected** (`<name>.img` in a folder), **Write selected**
   (double-click the File column), **Erase selected**, **Restore from folder** (`<name>.img` files),
   **Read sectors…**, **Send XML…** (any XML of Firehose commands).
5. **Flash (rawprogram / patch)**: choose the firmware folder (its `images` subfolder is found by itself).
   - Every file is checked first (missing, too big, wrong sector size): nothing is written if one is wrong.
   - Android **sparse** images (super, userdata, cache… in Xiaomi firmware) are unpacked into pieces in
     `work\unsparse` first, because fh_loader.exe writes files as they are. The pieces are deleted afterwards.
   - UFS: the boot LUN is set to the LUN with `xbl` (`--setactivepartition`), like MiFlash and QFIL.
   - **Reboot after flash** adds `--reset`.

The full output of the last fh_loader / QSaharaServer run is in `work\last_tool_output.txt`
(tick **full fh_loader output** to see every line in the window).

Tests on a simulated phone (no real phone needed): `..\test\test_fh_gui_exe.bat`.

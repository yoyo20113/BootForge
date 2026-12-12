//! Linux side: drives (lsblk), erasing (wipefs), partitioning (sfdisk), formatting (mkfs.*),
//! mounting, and the write helper started as root with pkexec.
//!
//! The window runs as the normal user: downloads never run as root. Only the write
//! (`bootforge --helper`) runs as root, after the usual polkit password window.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Value};

use crate::report::{Msg, Reporter};
use crate::shell;
use crate::usb::{Fs, FormatOpts, Scheme, UsbDisk, WriteJob, MIB};

/// Mount points of the system Linux runs from: a disk holding one is never listed.
const SYSTEM_MOUNTS: [&str; 8] = ["/", "/boot", "/boot/efi", "/efi", "/home", "/usr", "/var", "[SWAP]"];

pub fn is_root() -> bool {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::geteuid() == 0 }
}

// ---------------------------------------------------------------------------
//  Drives
// ---------------------------------------------------------------------------

/// lsblk prints booleans and sizes differently depending on its version.
fn flag(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => s == "1" || s == "true",
        Value::Number(n) => n.as_u64() == Some(1),
        _ => false,
    }
}
fn num(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}
fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").trim().to_string()
}

fn mounts_of(dev: &Value, out: &mut Vec<String>) {
    let mut add = |m: &Value| {
        if let Some(s) = m.as_str().filter(|s| !s.is_empty())
            && !out.iter().any(|o| o == s)
        {
            out.push(s.to_string());
        }
    };
    add(&dev["mountpoint"]);
    for m in dev["mountpoints"].as_array().into_iter().flatten() {
        add(m);
    }
    for c in dev["children"].as_array().into_iter().flatten() {
        mounts_of(c, out);
    }
}

/// USB / SD disks from `lsblk -J` output, without any disk holding the running system.
pub fn parse_lsblk(json: &str) -> Result<Vec<UsbDisk>, String> {
    // lsblk may print warnings after the JSON (stderr is appended): read the first value only.
    let v: Value = serde_json::Deserializer::from_str(json)
        .into_iter::<Value>()
        .next()
        .ok_or("empty lsblk output")?
        .map_err(|e| format!("Unreadable lsblk output: {e}"))?;
    let mut disks = Vec::new();
    for d in v["blockdevices"].as_array().into_iter().flatten() {
        if text(&d["type"]) != "disk" || flag(&d["ro"]) {
            continue;
        }
        let name = text(&d["name"]);
        let tran = text(&d["tran"]);
        let size = num(&d["size"]);
        let usb_or_sd = tran == "usb" || tran == "mmc" || name.starts_with("mmcblk");
        if size == 0 || !(usb_or_sd || flag(&d["rm"]) || flag(&d["hotplug"])) {
            continue;
        }
        let mut mounts = Vec::new();
        mounts_of(d, &mut mounts);
        if mounts.iter().any(|m| SYSTEM_MOUNTS.contains(&m.as_str())) {
            continue;
        }
        let (maj, min) = text(&d["maj:min"]).split_once(':').map(|(a, b)| (a.parse().unwrap_or(0), b.parse().unwrap_or(0))).unwrap_or((0u32, 0u32));
        let path = Some(text(&d["path"])).filter(|p| p.starts_with("/dev/")).unwrap_or_else(|| format!("/dev/{name}"));
        let model = format!("{} {}", text(&d["vendor"]), text(&d["model"])).trim().to_string();
        disks.push(UsbDisk {
            number: maj * 1000 + min,
            name: if model.is_empty() { name.clone() } else { model },
            size,
            letters: name,
            is_hdd: tran == "usb" && !flag(&d["rm"]),
            path,
            mounts,
        });
    }
    disks.sort_by_key(|d| d.number);
    Ok(disks)
}

const LSBLK_COLUMNS: &str = "NAME,PATH,MAJ:MIN,SIZE,TRAN,RM,HOTPLUG,RO,TYPE,VENDOR,MODEL,MOUNTPOINT";

pub fn list_disks() -> Result<Vec<UsbDisk>, String> {
    let (code, out) = shell::run("lsblk", &["-J", "-b", "-o", LSBLK_COLUMNS], |_| {})?;
    if code != 0 {
        return Err(format!("Disk detection failed (lsblk): {}", out.trim()));
    }
    parse_lsblk(&out)
}

/// Current mount points of the disk's partitions (read again: they may have changed).
fn current_mounts(disk: &UsbDisk) -> Vec<String> {
    let Ok((0, out)) = shell::run("lsblk", &["-J", "-o", "PATH,MOUNTPOINT", &disk.path], |_| {}) else { return vec![] };
    let mut v = Vec::new();
    if let Some(Ok(j)) = serde_json::Deserializer::from_str(&out).into_iter::<Value>().next() {
        for d in j["blockdevices"].as_array().into_iter().flatten() {
            mounts_of(d, &mut v);
        }
    }
    v
}

fn unmount_all(disk: &UsbDisk) -> Result<(), String> {
    for m in current_mounts(disk) {
        if m == "[SWAP]" {
            return Err(format!("{} is used as swap: not erased.", disk.path));
        }
        let (code, out) = shell::run("umount", &[&m], |_| {})?;
        if code != 0 {
            return Err(format!("Cannot unmount {m}: {}", out.trim()));
        }
    }
    Ok(())
}

fn settle() {
    if shell::has_tool("udevadm") {
        let _ = shell::run("udevadm", &["settle", "--timeout=10"], |_| {});
    }
}

pub fn reread_partitions(disk: &UsbDisk) {
    let _ = shell::run("blockdev", &["--rereadpt", &disk.path], |_| {});
    settle();
}

/// Opens the whole disk. O_EXCL: refused by the kernel if a partition is still mounted.
pub fn open_raw(disk: &UsbDisk, direct: bool) -> Result<File, String> {
    let mut flags = libc::O_EXCL | libc::O_SYNC;
    if direct {
        flags |= libc::O_DIRECT;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(flags)
        .open(&disk.path)
        .map_err(|e| format!("Cannot open {}: {e}", disk.path))
}

pub fn clean(disk: &UsbDisk, r: &crate::report::Reporter) -> Result<(), String> {
    r.log(format!("Erasing {}…", disk.path));
    unmount_all(disk)?;
    let (code, out) = shell::run("wipefs", &["-a", "-f", &disk.path], |_| {})?;
    if code != 0 {
        return Err(format!("wipefs failed: {}", out.trim()));
    }
    // Also zero the first and last MiB (partition tables, GPT backup header).
    {
        let mut dev = open_raw(disk, false)?;
        let zeros = vec![0u8; MIB as usize];
        for off in [0, disk.size.saturating_sub(MIB)] {
            dev.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            dev.write_all(&zeros).map_err(|e| format!("Cannot erase {}: {e}", disk.path))?;
        }
        dev.sync_all().map_err(|e| e.to_string())?;
    }
    reread_partitions(disk);
    Ok(())
}

/// /dev/sdb + 1 = /dev/sdb1; /dev/mmcblk0 + 1 = /dev/mmcblk0p1.
pub fn part_path(disk: &str, n: u32) -> String {
    if disk.ends_with(|c: char| c.is_ascii_digit()) { format!("{disk}p{n}") } else { format!("{disk}{n}") }
}

fn wait_for(path: &str) -> Result<(), String> {
    for _ in 0..30 {
        if Path::new(path).exists() {
            return Ok(());
        }
        settle();
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!("{path} did not appear after partitioning."))
}

/// A new private folder (root only) to mount something in.
fn new_mount_dir(prefix: &str) -> Result<PathBuf, String> {
    use std::hash::{BuildHasher, Hasher};
    for _ in 0..5 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        let dir = std::env::temp_dir().join(format!("{prefix}-{:016x}", h.finish()));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    Err("Cannot create a mount folder.".into())
}

/// The mkfs tool, its arguments and the package that provides it.
fn mkfs_command(o: &FormatOpts, part: &str) -> (&'static str, Vec<String>, &'static str) {
    let label = o.fs.clean_label(&o.label);
    let mut a: Vec<String> = Vec::new();
    let (tool, package) = match o.fs {
        Fs::Fat32 => {
            a.extend(["-F".into(), "32".into()]);
            if !label.is_empty() {
                a.extend(["-n".into(), label]);
            }
            if o.cluster > 0 {
                a.extend(["-s".into(), (o.cluster / 512).to_string()]);
            }
            ("mkfs.vfat", "dosfstools")
        }
        Fs::Ntfs => {
            a.push("-F".into());
            if o.quick {
                a.push("-Q".into());
            }
            if !label.is_empty() {
                a.extend(["-L".into(), label]);
            }
            if o.cluster > 0 {
                a.extend(["-c".into(), o.cluster.to_string()]);
            }
            ("mkfs.ntfs", "ntfs-3g")
        }
        Fs::Exfat => {
            if !label.is_empty() {
                a.extend(["-L".into(), label]);
            }
            if o.cluster > 0 {
                a.extend(["-c".into(), o.cluster.to_string()]);
            }
            ("mkfs.exfat", "exfatprogs")
        }
    };
    a.push(part.to_string());
    (tool, a, package)
}

/// The sfdisk script: one partition (bootable flag on MBR), plus the 1 MiB UEFI:NTFS
/// partition at the end when needed.
pub fn sfdisk_script(o: &FormatOpts, disk_size: u64) -> String {
    let gpt = o.scheme == Scheme::Gpt;
    let basic = if gpt {
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7" // Microsoft basic data
    } else if o.fs == Fs::Fat32 {
        "c" // FAT32 (LBA)
    } else {
        "7" // NTFS / exFAT
    };
    let esp = if gpt { "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" } else { "ef" };
    let bootable = if gpt { "" } else { ", bootable" };
    let mut s = String::from(if gpt { "label: gpt\n" } else { "label: dos\n" });
    if o.uefi_ntfs.is_some() {
        s += &format!("size={}MiB, type={basic}{bootable}\n", (disk_size / MIB).saturating_sub(4));
        s += &format!("size=1MiB, type={esp}\n");
    } else {
        s += &format!("type={basic}{bootable}\n");
    }
    s
}

pub fn format(disk: &UsbDisk, o: &FormatOpts, r: &crate::report::Reporter) -> Result<PathBuf, String> {
    clean(disk, r)?;
    let (tool, args, package) = mkfs_command(o, &part_path(&disk.path, 1));
    if !shell::has_tool(tool) {
        return Err(format!("{tool} is not installed: install the \"{package}\" package (or choose another file system)."));
    }
    r.log(format!(
        "Partitioning {} and formatting {}{}…",
        if o.scheme == Scheme::Gpt { "GPT" } else { "MBR" },
        o.fs.name(),
        if o.cluster > 0 { format!(" ({} bytes per cluster)", o.cluster) } else { String::new() },
    ));
    let script = sfdisk_script(o, disk.size);
    let (code, out) = shell::run_with_input("sfdisk", &["--wipe", "always", "--wipe-partitions", "always", &disk.path], Some(&script), |_| {})?;
    if code != 0 {
        return Err(format!("sfdisk failed: {}", out.trim()));
    }
    let part1 = part_path(&disk.path, 1);
    wait_for(&part1)?;

    r.progress("Formatting", 0.0, || o.fs.name().to_string());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, out) = shell::run(tool, &args, |_| {})?;
    if code != 0 {
        return Err(format!("{tool} failed: {}", out.trim()));
    }

    if let Some(img) = &o.uefi_ntfs {
        r.log("Writing the UEFI:NTFS partition…");
        let part2 = part_path(&disk.path, 2);
        wait_for(&part2)?;
        let data = crate::usb::read_uefi_ntfs(img)?;
        let mut p = OpenOptions::new().write(true).custom_flags(libc::O_EXCL).open(&part2).map_err(|e| format!("{part2}: {e}"))?;
        p.write_all(&data).map_err(|e| format!("Cannot write UEFI:NTFS: {e}"))?;
        p.sync_all().map_err(|e| e.to_string())?;
    }

    let dir = new_mount_dir("bootforge-usb")?;
    let types: &[&str] = match o.fs {
        Fs::Fat32 => &["vfat"],
        Fs::Ntfs => &["ntfs3", "ntfs-3g", "ntfs"],
        Fs::Exfat => &["exfat"],
    };
    let d = dir.to_string_lossy().to_string();
    let mut last = String::new();
    for t in types {
        let (code, out) = shell::run("mount", &["-t", t, &part1, &d], |_| {})?;
        if code == 0 {
            return Ok(dir);
        }
        last = out;
    }
    let _ = fs::remove_dir(&dir);
    Err(format!("Cannot mount the new {} volume: {}", o.fs.name(), last.trim()))
}

/// Writes everything to the drive and unmounts it.
pub fn release(root: &Path) -> Result<(), String> {
    let _ = shell::run("sync", &[], |_| {});
    let (code, out) = shell::run("umount", &[&root.to_string_lossy()], |_| {})?;
    if code != 0 {
        return Err(format!("Cannot unmount {}: {}", root.display(), out.trim()));
    }
    let _ = fs::remove_dir(root);
    Ok(())
}

/// install.wim larger than 4 GB on FAT32: split with wimlib.
pub fn split_wim(wim: &Path, swm: &Path, r: &crate::report::Reporter) -> Result<(), String> {
    if !shell::has_tool("wimlib-imagex") {
        return Err("install.wim is larger than 4 GB: install wimlib (package \"wimtools\" or \"wimlib\") \
                    to split it, or choose NTFS as the file system."
            .into());
    }
    r.log("install.wim is larger than 4 GB: splitting into install.swm with wimlib…");
    let pct = Regex::new(r"(\d+)%").unwrap();
    let (code, out) = shell::run("wimlib-imagex", &["split", &wim.to_string_lossy(), &swm.to_string_lossy(), "3800"], |chunk| {
        if let Some(c) = pct.captures_iter(chunk).last()
            && let Ok(p) = c[1].parse::<f64>()
        {
            r.progress("Splitting install.wim", p / 100.0, || format!("{p} %"));
        }
    })?;
    if code != 0 {
        return Err(format!("wimlib failed: {}", out.trim()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
//  ISO mounting
// ---------------------------------------------------------------------------

struct Mounted {
    dir: PathBuf,
    /// Mounted by udisks (normal user): its loop device.
    loop_dev: Option<String>,
}

static MOUNTED: LazyLock<Mutex<HashMap<PathBuf, Mounted>>> = LazyLock::new(Default::default);

/// Mounts the ISO read-only: as root with a loop device, otherwise through udisks
/// (allowed to the desktop user without a password). Returns (root, volume label).
pub fn mount_iso(iso: &Path) -> Result<(PathBuf, String), String> {
    let label = crate::image::iso_label(iso);
    let m = if is_root() { mount_loop(iso)? } else { mount_udisks(iso)? };
    let dir = m.dir.clone();
    MOUNTED.lock().unwrap().insert(iso.to_path_buf(), m);
    Ok((dir, label))
}

fn mount_loop(iso: &Path) -> Result<Mounted, String> {
    let dir = new_mount_dir("bootforge-iso")?;
    let (i, d) = (iso.to_string_lossy().to_string(), dir.to_string_lossy().to_string());
    // Windows ISOs keep their files in UDF; Linux ones in ISO 9660.
    let mut last = String::new();
    for t in ["udf", "iso9660"] {
        let (code, out) = shell::run("mount", &["-o", "loop,ro", "-t", t, &i, &d], |_| {})?;
        if code == 0 {
            return Ok(Mounted { dir, loop_dev: None });
        }
        last = out;
    }
    let _ = fs::remove_dir(&dir);
    Err(format!("Cannot mount the ISO: {}", last.trim()))
}

fn mount_udisks(iso: &Path) -> Result<Mounted, String> {
    if !shell::has_tool("udisksctl") {
        return Err("udisksctl not found".into());
    }
    let i = iso.to_string_lossy().to_string();
    let (code, out) = shell::run("udisksctl", &["loop-setup", "-r", "-f", &i, "--no-user-interaction"], |_| {})?;
    let loop_dev = Regex::new(r"/dev/loop\d+").unwrap().find(&out).map(|m| m.as_str().to_string());
    let Some(loop_dev) = loop_dev.filter(|_| code == 0) else {
        return Err(format!("udisks: {}", out.trim()));
    };
    let mount_point = || -> Option<PathBuf> {
        let (_, out) = shell::run("lsblk", &["-J", "-o", "MOUNTPOINT", &loop_dev], |_| {}).ok()?;
        let j: Value = serde_json::Deserializer::from_str(&out).into_iter::<Value>().next()?.ok()?;
        let mut v = Vec::new();
        mounts_of(&j["blockdevices"][0], &mut v);
        v.into_iter().next().map(PathBuf::from)
    };
    // The desktop often mounts it by itself.
    for _ in 0..6 {
        if let Some(dir) = mount_point() {
            return Ok(Mounted { dir, loop_dev: Some(loop_dev) });
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let _ = shell::run("udisksctl", &["mount", "-b", &loop_dev, "--no-user-interaction"], |_| {});
    match mount_point() {
        Some(dir) => Ok(Mounted { dir, loop_dev: Some(loop_dev) }),
        None => {
            let _ = shell::run("udisksctl", &["loop-delete", "-b", &loop_dev, "--no-user-interaction"], |_| {});
            Err("udisks could not mount the ISO".into())
        }
    }
}

pub fn dismount_iso(iso: &Path) {
    let Some(m) = MOUNTED.lock().unwrap().remove(iso) else { return };
    match m.loop_dev {
        Some(dev) => {
            let _ = shell::run("udisksctl", &["unmount", "-b", &dev, "--no-user-interaction"], |_| {});
            let _ = shell::run("udisksctl", &["loop-delete", "-b", &dev, "--no-user-interaction"], |_| {});
        }
        None => {
            let _ = shell::run("umount", &[&m.dir.to_string_lossy()], |_| {});
            let _ = fs::remove_dir(&m.dir);
        }
    }
}

// ---------------------------------------------------------------------------
//  Write helper (pkexec)
// ---------------------------------------------------------------------------

/// Window side: runs the write as root through pkexec, relays its log and progress,
/// and passes on a cancellation.
pub fn run_elevated(job: &WriteJob, r: &Reporter) -> Result<(), String> {
    if is_root() {
        return crate::usb::run_write(job, r);
    }
    let pkexec = shell::system_tool("pkexec");
    if !pkexec.is_file() {
        return Err("Writing to a drive needs administrator rights: install polkit (pkexec), \
                    or start BootForge with sudo."
            .into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    r.log("Asking for administrator rights (polkit)…");
    let mut child = Command::new(pkexec)
        .arg(&exe)
        .arg("--helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start pkexec: {e}"))?;

    let mut stdin = child.stdin.take().unwrap();
    let line = serde_json::to_string(job).map_err(|e| e.to_string())?;
    writeln!(stdin, "{line}").map_err(|e| format!("Write helper: {e}"))?;

    // Keeps the helper's input open; sends "cancel" when the user cancels.
    let finished = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (finished, r) = (finished.clone(), r.clone());
        std::thread::spawn(move || {
            while !finished.load(Ordering::Relaxed) {
                if r.cancelled() {
                    let _ = writeln!(stdin, "cancel");
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            drop(stdin);
        })
    };
    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });

    let mut result: Option<Result<(), String>> = None;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            r.log(line);
            continue;
        };
        if let Some(s) = v["log"].as_str() {
            r.log(s);
        } else if let Some(p) = v.get("progress") {
            let detail = p["detail"].as_str().unwrap_or("").to_string();
            r.progress(p["stage"].as_str().unwrap_or(""), p["fraction"].as_f64().unwrap_or(0.0), || detail);
        } else if v.get("done").is_some() {
            result = Some(Ok(()));
        } else if let Some(e) = v["error"].as_str() {
            result = Some(Err(e.to_string()));
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    finished.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    let errors = err_thread.join().unwrap_or_default();
    match result {
        Some(res) => res,
        None => Err(match status.code() {
            Some(126) => "Administrator authorization cancelled: nothing was written.".to_string(),
            Some(127) => "Not authorized to write to drives (polkit refused).".to_string(),
            _ => format!("The write helper stopped unexpectedly ({status}). {}", errors.trim()),
        }),
    }
}

/// Helper side (`bootforge --helper`, as root): reads the job on stdin, writes the drive,
/// reports on stdout as JSON lines.
pub fn helper_main() -> ! {
    let code = match helper() {
        Ok(()) => {
            println!("{}", json!({ "done": true }));
            0
        }
        Err(e) => {
            println!("{}", json!({ "error": e }));
            1
        }
    };
    std::process::exit(code)
}

fn helper() -> Result<(), String> {
    if !is_root() {
        return Err("The write helper must run as root (through pkexec).".into());
    }
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
    let job: WriteJob = serde_json::from_str(&line).map_err(|e| format!("Invalid job: {e}"))?;

    // "cancel", or the window closed (end of input): stop.
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            for l in std::io::stdin().lock().lines() {
                match l {
                    Ok(s) if s.trim() == "cancel" => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            cancel.store(true, Ordering::Relaxed);
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let printer = std::thread::spawn(move || {
        for m in rx {
            let v = match m {
                Msg::Log(s) => json!({ "log": s }),
                Msg::Progress { stage, fraction, detail } => json!({ "progress": { "stage": stage, "fraction": fraction, "detail": detail } }),
            };
            println!("{v}");
        }
    });
    let rep = Reporter::new(tx, cancel, Arc::new(|| {}));
    let res = crate::usb::run_write(&job, &rep);
    drop(rep);
    let _ = printer.join();
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    const LSBLK: &str = r#"{"blockdevices": [
        {"name":"sda","path":"/dev/sda","maj:min":"8:0","size":512110190592,"tran":"sata","rm":false,"hotplug":false,"ro":false,"type":"disk","vendor":"ATA","model":"Samsung SSD","mountpoint":null,
         "children":[{"name":"sda1","path":"/dev/sda1","mountpoint":"/boot/efi"},{"name":"sda2","path":"/dev/sda2","mountpoint":"/"}]},
        {"name":"sdb","path":"/dev/sdb","maj:min":"8:16","size":"61530439680","tran":"usb","rm":"1","hotplug":"1","ro":"0","type":"disk","vendor":"SanDisk ","model":"Ultra","mountpoint":null,
         "children":[{"name":"sdb1","path":"/dev/sdb1","mountpoint":"/media/me/STICK"}]},
        {"name":"sdc","path":"/dev/sdc","maj:min":"8:32","size":2000398934016,"tran":"usb","rm":false,"hotplug":true,"ro":false,"type":"disk","vendor":"WD","model":"Elements","mountpoint":null},
        {"name":"sdd","path":"/dev/sdd","maj:min":"8:48","size":31914983424,"tran":"usb","rm":true,"hotplug":true,"ro":false,"type":"disk","vendor":"Kingston","model":"Boot","mountpoint":null,
         "children":[{"name":"sdd1","path":"/dev/sdd1","mountpoint":"/"}]},
        {"name":"mmcblk0","path":"/dev/mmcblk0","maj:min":"179:0","size":63864569856,"tran":null,"rm":false,"hotplug":false,"ro":false,"type":"disk","vendor":null,"model":null,"mountpoint":null},
        {"name":"sr0","path":"/dev/sr0","maj:min":"11:0","size":1073741312,"tran":"sata","rm":true,"hotplug":true,"ro":false,"type":"rom","mountpoint":null},
        {"name":"loop0","path":"/dev/loop0","maj:min":"7:0","size":4096,"tran":null,"rm":false,"hotplug":false,"ro":true,"type":"loop","mountpoint":"/snap/core"}
    ]}
    lsblk: a warning after the JSON"#;

    #[test]
    fn only_usb_and_sd_drives_without_the_system() {
        let d = parse_lsblk(LSBLK).unwrap();
        let names: Vec<&str> = d.iter().map(|d| d.letters.as_str()).collect();
        assert_eq!(names, ["sdb", "sdc", "mmcblk0"], "{d:?}");
        let stick = &d[0];
        assert_eq!((stick.path.as_str(), stick.size, stick.name.as_str()), ("/dev/sdb", 61530439680, "SanDisk Ultra"));
        assert_eq!(stick.mounts, ["/media/me/STICK"]);
        assert!(!stick.is_hdd && d[1].is_hdd, "USB hard drive flagged");
        assert_eq!(stick.number, 8016);
    }

    #[test]
    fn partition_names() {
        assert_eq!(part_path("/dev/sdb", 1), "/dev/sdb1");
        assert_eq!(part_path("/dev/mmcblk0", 2), "/dev/mmcblk0p2");
        assert_eq!(part_path("/dev/nvme0n1", 1), "/dev/nvme0n1p1");
    }

    #[test]
    fn partition_scripts() {
        let mut o = FormatOpts { scheme: Scheme::Gpt, fs: Fs::Fat32, cluster: 0, label: "x".into(), quick: true, uefi_ntfs: None };
        assert_eq!(sfdisk_script(&o, 64 << 30), "label: gpt\ntype=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7\n");
        o.scheme = Scheme::Mbr;
        assert_eq!(sfdisk_script(&o, 64 << 30), "label: dos\ntype=c, bootable\n");
        o.fs = Fs::Ntfs;
        o.uefi_ntfs = Some("u.img".into());
        assert_eq!(sfdisk_script(&o, 8 << 30), "label: dos\nsize=8188MiB, type=7, bootable\nsize=1MiB, type=ef\n");
        let (tool, args, _) = mkfs_command(&o, "/dev/sdb1");
        assert_eq!(tool, "mkfs.ntfs");
        assert_eq!(args, ["-F", "-Q", "-L", "x", "/dev/sdb1"]);
    }

    #[test]
    fn tools_only_from_system_folders() {
        let p = shell::system_tool("lsblk");
        assert!(p.starts_with("/usr") || p.starts_with("/sbin") || p.starts_with("/bin"), "{}", p.display());
        assert!(!shell::system_tool("no-such-tool-bootforge").exists());
    }
}

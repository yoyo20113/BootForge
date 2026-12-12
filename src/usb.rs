//! USB drive detection, formatting and image writing.

use std::alloc::{alloc_zeroed, dealloc, Layout};
#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::image;
use crate::report::{fmt_size, Reporter};
#[cfg(windows)]
use crate::shell;

pub const FAT32_MAX_FILE: u64 = 4 * 1024 * 1024 * 1024 - 1;
pub const MIB: u64 = 1024 * 1024;

#[cfg(windows)]
const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
#[cfg(windows)]
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
#[cfg(windows)]
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;

/// A removable disk (USB / SD card). System or boot disks are never listed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct UsbDisk {
    /// Windows: disk number. Linux: major × 1000 + minor device number.
    pub number: u32,
    pub name: String,
    pub size: u64,
    /// Windows: drive letters ("F: G:"). Linux: the device name ("sdb").
    #[serde(default)]
    pub letters: String,
    /// USB hard drive / SSD (hidden by default, as in Rufus).
    #[serde(default)]
    pub is_hdd: bool,
    /// Device to write: \\.\PhysicalDriveN or /dev/sdX.
    #[serde(default)]
    pub path: String,
    /// Linux: where its partitions are mounted.
    #[serde(default)]
    pub mounts: Vec<String>,
}

impl UsbDisk {
    pub fn label(&self) -> String {
        let l = if self.letters.is_empty() { String::new() } else { format!("{}  ", self.letters) };
        format!("{l}{}  [{}]", self.name.trim(), fmt_size(self.size))
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Scheme {
    Gpt,
    Mbr,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Fs {
    Fat32,
    Ntfs,
    Exfat,
}

impl Fs {
    pub fn name(self) -> &'static str {
        match self {
            Fs::Fat32 => "FAT32",
            Fs::Ntfs => "NTFS",
            Fs::Exfat => "exFAT",
        }
    }
    #[cfg(windows)]
    fn diskpart(self) -> &'static str {
        match self {
            Fs::Fat32 => "fat32",
            Fs::Ntfs => "ntfs",
            Fs::Exfat => "exfat",
        }
    }
    /// Volume label accepted by this file system.
    pub fn clean_label(self, s: &str) -> String {
        match self {
            Fs::Ntfs => s.chars().filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | '/' | '*' | '?' | '<' | '>' | '|')).take(32).collect(),
            Fs::Fat32 | Fs::Exfat => s
                .to_ascii_uppercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
                .take(11)
                .collect::<String>()
                .trim()
                .to_string(),
        }
    }
}

/// Format options (Rufus's "Format Options").
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FormatOpts {
    pub scheme: Scheme,
    pub fs: Fs,
    /// Cluster size in bytes, 0 = default.
    pub cluster: u32,
    pub label: String,
    pub quick: bool,
    /// Adds a small UEFI:NTFS partition to boot in UEFI mode from an NTFS partition.
    pub uefi_ntfs: Option<PathBuf>,
}

/// Lists USB / SD disks (never the system or boot disk).
pub fn list_disks() -> Result<Vec<UsbDisk>, String> {
    #[cfg(windows)]
    return list_disks_windows();
    #[cfg(not(windows))]
    return crate::linux::list_disks();
}

/// MSFT_Disk BusType: 7 = USB, 12 = SD, 13 = MMC.
#[cfg(windows)]
fn list_disks_windows() -> Result<Vec<UsbDisk>, String> {
    let script = r#"
$ns = 'root/Microsoft/Windows/Storage'
$media = @{}
Get-CimInstance Win32_DiskDrive | ForEach-Object { $media[[int]$_.Index] = [string]$_.MediaType }
$disks = @(Get-CimInstance -Namespace $ns -ClassName MSFT_Disk |
  Where-Object { $_.BusType -in 7,12,13 -and -not $_.IsSystem -and -not $_.IsBoot -and $_.Size -gt 0 } |
  ForEach-Object {
    $n = [int]$_.Number
    $letters = @(Get-CimInstance -Namespace $ns -ClassName MSFT_Partition -Filter "DiskNumber=$n" |
      Where-Object { [int]$_.DriveLetter -ne 0 } | ForEach-Object { "$($_.DriveLetter):" }) -join ' '
    $hdd = ($media[$n] -match 'hard disk|fixed') -and ($media[$n] -notmatch 'removable')
    [pscustomobject]@{ Number = $n; Name = [string]$_.FriendlyName; Size = [uint64]$_.Size; Letters = $letters; IsHdd = [bool]$hdd }
  })
ConvertTo-Json -InputObject $disks -Compress
"#;
    let (code, out) = shell::powershell(script)?;
    if code != 0 {
        return Err(format!("Disk detection failed: {}", out.trim()));
    }
    let json = out.trim();
    if json.is_empty() {
        return Ok(vec![]);
    }
    let mut v: Vec<UsbDisk> = serde_json::from_str(json).map_err(|e| format!("Unreadable response ({e}): {json}"))?;
    for d in &mut v {
        d.path = format!(r"\\.\PhysicalDrive{}", d.number);
    }
    v.sort_by_key(|d| d.number);
    Ok(v)
}

/// Checks again right before erasing that disk number X is still the same USB drive.
pub fn ensure_same_disk(disk: &UsbDisk) -> Result<(), String> {
    let still = list_disks()?
        .iter()
        .any(|d| d.number == disk.number && d.path == disk.path && d.size == disk.size && d.name == disk.name);
    if still { Ok(()) } else { Err("The USB drive changed or was unplugged. Refresh the list and try again.".into()) }
}

/// True when `path` is on one of the drive's volumes (it would be erased with it).
#[cfg(not(windows))]
pub fn is_on_disk(path: &Path, disk: &UsbDisk) -> bool {
    let full = fs::canonicalize(path).unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    disk.mounts.iter().filter(|m| m.starts_with('/')).any(|m| full.starts_with(m))
}

/// True when `path` is on one of the drive's volumes (it would be erased with it).
#[cfg(windows)]
pub fn is_on_disk(path: &Path, disk: &UsbDisk) -> bool {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = full.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let Some(letter) = s.get(..2).filter(|l| l.ends_with(':')) else { return false };
    disk.letters.split_whitespace().any(|l| l.eq_ignore_ascii_case(letter))
}

// ---------------------------------------------------------------------------
//  The whole write (what needs administrator / root rights)
// ---------------------------------------------------------------------------

/// Everything the destructive part needs. On Linux it is passed to the helper started
/// as root with pkexec (the window stays a normal program).
#[derive(Serialize, Deserialize, Debug)]
pub struct WriteJob {
    pub disk: UsbDisk,
    /// None: format only (non bootable drive).
    pub iso: Option<PathBuf>,
    pub dd: bool,
    pub format: FormatOpts,
    pub unattend: Option<crate::unattend::Answer>,
    pub extended_label: bool,
    /// Bad block check passes (0 = none).
    pub passes: usize,
    /// Expected SHA-256 / SHA-512 of the image, checked again during a DD write.
    pub checksum: Option<String>,
}

pub fn run_write(j: &WriteJob, r: &Reporter) -> Result<(), String> {
    ensure_same_disk(&j.disk)?;
    if j.passes > 0 {
        clean(&j.disk, r)?;
        let bad = check_bad_blocks(&j.disk, j.passes, r)?;
        if bad > 0 {
            return Err(format!(
                "{bad} bad sector(s) found ({}). This drive is unreliable, or its real capacity \
                 is lower than advertised (fake drive). Operation stopped.",
                fmt_size(bad * 512)
            ));
        }
        r.log("No bad blocks.");
    }
    match &j.iso {
        None => {
            let root = format(&j.disk, &j.format, r)?;
            if j.extended_label {
                write_extended_label(&root, &j.format.label, r);
            }
            release(&root)
        }
        Some(iso) if j.dd => write_dd(&j.disk, iso, j.checksum.as_deref(), r),
        Some(iso) => write_iso(
            IsoWrite {
                disk: &j.disk,
                iso,
                format: j.format.clone(),
                unattend: j.unattend.clone(),
                extended_label: j.extended_label,
            },
            r,
        ),
    }
}

/// Runs the write with the rights it needs: directly on Windows (BootForge is already
/// administrator), through the pkexec helper on Linux.
pub fn run_write_elevated(j: &WriteJob, r: &Reporter) -> Result<(), String> {
    #[cfg(windows)]
    return run_write(j, r);
    #[cfg(not(windows))]
    return crate::linux::run_elevated(j, r);
}

/// Erases the partition table (volumes disappear, the system no longer blocks raw access).
pub fn clean(disk: &UsbDisk, r: &Reporter) -> Result<(), String> {
    #[cfg(windows)]
    return clean_windows(disk, r);
    #[cfg(not(windows))]
    return crate::linux::clean(disk, r);
}

#[cfg(windows)]
fn clean_windows(disk: &UsbDisk, r: &Reporter) -> Result<(), String> {
    r.log(format!("Erasing disk {}…", disk.number));
    shell::diskpart(&format!("select disk {}\nattributes disk clear readonly noerr\nclean\nrescan\n", disk.number), |s| r.log(s))?;
    std::thread::sleep(Duration::from_millis(1500));
    Ok(())
}

// ---------------------------------------------------------------------------
//  Formatting
// ---------------------------------------------------------------------------

/// Partitions and formats the drive; returns the root of the new volume ("X:\" on Windows,
/// a mount point on Linux: give it back with `release`).
pub fn format(disk: &UsbDisk, o: &FormatOpts, r: &Reporter) -> Result<PathBuf, String> {
    #[cfg(windows)]
    return format_windows(disk, o, r);
    #[cfg(not(windows))]
    return crate::linux::format(disk, o, r);
}

/// Done with the new volume: Linux unmounts it (all data written); nothing to do on Windows.
pub fn release(root: &Path) -> Result<(), String> {
    #[cfg(not(windows))]
    return crate::linux::release(root);
    #[cfg(windows)]
    {
        let _ = root;
        Ok(())
    }
}

#[cfg(windows)]
fn format_windows(disk: &UsbDisk, o: &FormatOpts, r: &Reporter) -> Result<PathBuf, String> {
    let total_mb = disk.size / MIB;
    let size = if o.uefi_ntfs.is_some() {
        // Leave ~2 MiB at the end for the UEFI:NTFS partition (1 MiB).
        format!(" size={}", total_mb.saturating_sub(4))
    } else if o.fs == Fs::Fat32 && disk.size > 32_000 * MIB {
        // diskpart refuses to format FAT32 above 32 GB: limit the partition.
        r.log("FAT32: partition limited to 32 GB (Windows limit).");
        " size=32000".to_string()
    } else {
        String::new()
    };
    let label = o.fs.clean_label(&o.label);
    let letter = free_drive_letter()?;
    let mut script = format!(
        "select disk {n}\nattributes disk clear readonly noerr\nclean\n{conv}\ncreate partition primary{size}\n",
        n = disk.number,
        conv = if o.scheme == Scheme::Gpt { "convert gpt" } else { "convert mbr" },
    );
    if o.scheme == Scheme::Mbr {
        script.push_str("active\n");
    }
    script.push_str(&format!(
        "format fs={}{} label=\"{}\"{}\nassign letter={letter}\n",
        o.fs.diskpart(),
        if o.cluster > 0 { format!(" unit={}", o.cluster) } else { String::new() },
        label.replace('"', ""),
        if o.quick { " quick" } else { "" },
    ));
    if o.uefi_ntfs.is_some() {
        script.push_str("create partition primary\n");
    }

    r.log(format!(
        "Partitioning {} and formatting {}{}{} → {letter}:",
        if o.scheme == Scheme::Gpt { "GPT" } else { "MBR" },
        o.fs.name(),
        if o.cluster > 0 { format!(" ({} bytes per cluster)", o.cluster) } else { String::new() },
        if o.quick { ", quick" } else { ", full (may take a while)" },
    ));
    // diskpart prints its progress in the system language.
    let pct = Regex::new(r"(\d+)\s*(?:%|percent|pour cent|pourcent)").unwrap();
    shell::diskpart_with(&script, |s| r.log(s), |chunk| {
        if let Some(c) = pct.captures_iter(chunk).last()
            && let Ok(p) = c[1].parse::<f64>()
        {
            r.progress("Formatage", p / 100.0, || format!("{p} %"));
        }
    })?;

    let root = PathBuf::from(format!("{letter}:\\"));
    for _ in 0..20 {
        if root.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !root.exists() {
        return Err(format!("Drive {} did not appear after formatting.", root.display()));
    }

    if let Some(img) = &o.uefi_ntfs {
        r.log("Writing the UEFI:NTFS partition…");
        write_last_partition(disk.number, img)?;
    }
    Ok(root)
}

/// Writes an image to the disk's last partition (the small UEFI:NTFS partition).
#[cfg(windows)]
fn write_last_partition(disk_number: u32, img: &Path) -> Result<(), String> {
    let mut data = read_uefi_ntfs(img)?;
    let (code, out) = shell::powershell(&format!(
        "$p = Get-Partition -DiskNumber {disk_number} | Sort-Object Offset | Select-Object -Last 1; \
         $v = @($p.AccessPaths | Where-Object {{ $_ -like '*Volume{{*' }})[0]; \
         \"$($p.Offset)|$($p.Size)|$v\""
    ))?;
    let line = out.trim().lines().last().unwrap_or("").to_string();
    let parts: Vec<&str> = line.split('|').collect();
    if code != 0 || parts.len() != 3 {
        return Err(format!("UEFI:NTFS partition not found: {}", out.trim()));
    }
    let offset: u64 = parts[0].parse().map_err(|_| format!("Unreadable offset: {line}"))?;
    let size: u64 = parts[1].parse().map_err(|_| format!("Unreadable size: {line}"))?;
    if size < data.len() as u64 {
        return Err(format!("UEFI:NTFS partition too small ({}).", fmt_size(size)));
    }
    data.resize(data.len().div_ceil(4096) * 4096, 0);

    let volume = parts[2].trim().trim_end_matches('\\').replacen(r"\\?\", r"\\.\", 1);
    if !volume.is_empty() {
        // Windows created a (RAW) volume for this partition: lock it, dismount it,
        // and write through it.
        let mut v = open_device(&volume, 0)?;
        lock_and_dismount(&v)?;
        v.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        v.write_all(&data).map_err(|e| format!("Cannot write UEFI:NTFS: {e}"))?;
        v.sync_all().map_err(|e| e.to_string())?;
    } else {
        let mut dev = open_device(&format!(r"\\.\PhysicalDrive{disk_number}"), FILE_FLAG_WRITE_THROUGH)?;
        dev.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        dev.write_all(&data).map_err(|e| format!("Cannot write UEFI:NTFS: {e}"))?;
        dev.sync_all().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Pete Batard's UEFI:NTFS image, pinned to one commit of the Rufus repository and checked
/// against its SHA-256: a changed file (repository, network or cache) is never written.
const UEFI_NTFS_URL: &str =
    "https://raw.githubusercontent.com/pbatard/rufus/2350489fe902bdc71d37f255a7684fe06a0ab2d0/res/uefi/uefi-ntfs.img";
const UEFI_NTFS_SHA256: &str = "72683fa1250eeea772d3399277b434d4e55ba8dd0dc926e52d817e701fc2eb9e";

fn uefi_ntfs_ok(bytes: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes)) == UEFI_NTFS_SHA256
}

/// Reads the cached UEFI:NTFS image and checks it again just before it is written.
pub fn read_uefi_ntfs(img: &Path) -> Result<Vec<u8>, String> {
    let data = fs::read(img).map_err(|e| format!("{} : {e}", img.display()))?;
    if uefi_ntfs_ok(&data) { Ok(data) } else { Err("The UEFI:NTFS image changed since it was checked, not written.".into()) }
}

/// Downloads (once) the UEFI:NTFS image; the cached copy is checked again each time.
pub fn fetch_uefi_ntfs(http: &reqwest::blocking::Client, cache_dir: &Path, r: &Reporter) -> Result<PathBuf, String> {
    let dest = cache_dir.join("uefi-ntfs.img");
    if fs::read(&dest).is_ok_and(|b| uefi_ntfs_ok(&b)) {
        return Ok(dest);
    }
    r.log("Downloading the UEFI:NTFS driver (Rufus repository, 1 MB)…");
    let bytes = http
        .get(UEFI_NTFS_URL)
        .send()
        .and_then(|x| x.error_for_status())
        .and_then(|x| x.bytes())
        .map_err(|e| format!("UEFI:NTFS unavailable ({e}). Choose FAT32 instead."))?;
    if !uefi_ntfs_ok(&bytes) {
        return Err("The UEFI:NTFS image does not match its SHA-256, not used. Choose FAT32 instead.".into());
    }
    r.log(format!("UEFI:NTFS SHA-256 OK: {UEFI_NTFS_SHA256}"));
    fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    fs::write(&dest, &bytes).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// autorun.inf file: long, readable volume label in Explorer (like Rufus).
pub fn write_extended_label(root: &Path, label: &str, r: &Reporter) {
    let path = root.join("autorun.inf");
    if path.exists() || label.trim().is_empty() {
        return; // a Windows ISO already ships its own autorun.inf
    }
    // One line only: a line break in the label must not add other autorun.inf commands.
    let label: String = label.trim().chars().filter(|c| !c.is_control()).take(64).collect();
    let text = format!("; Created by BootForge\r\n[autorun]\r\nlabel={label}\r\n");
    match fs::write(&path, text) {
        Ok(()) => r.log("Extended label created (autorun.inf)."),
        Err(e) => r.log(format!("Cannot create extended label: {e}")),
    }
}

// ---------------------------------------------------------------------------
//  Bad block check
// ---------------------------------------------------------------------------

/// Writes then reads back the whole drive with a pattern. Each sector also holds its own number,
/// so a fake drive (inflated capacity that "wraps around" onto itself) is detected.
/// Returns the number of failing 512-byte sectors.
pub fn check_bad_blocks(disk: &UsbDisk, passes: usize, r: &Reporter) -> Result<u64, String> {
    const PATTERNS: [u8; 4] = [0xAA, 0x55, 0xFF, 0x00];
    const BLOCK: usize = 1 << 20;
    let passes = passes.clamp(1, 4);
    let mut dev = open_raw(disk, true)?;
    let mut buf = AlignedBuf::new(BLOCK);
    let mut expected = vec![0u8; BLOCK];
    let mut bad = 0u64;
    let total_work = disk.size as f64 * 2.0 * passes as f64;
    let mut work = 0f64;

    for (pass, &pattern) in PATTERNS.iter().enumerate().take(passes) {
        let stage = format!("Bad blocks — pass {}/{passes}", pass + 1);
        r.log(format!("{stage}: writing pattern 0x{pattern:02X}…"));
        let mut off = 0u64;
        while off < disk.size {
            r.check()?;
            let len = (disk.size - off).min(BLOCK as u64) as usize;
            fill_pattern(&mut buf.as_mut()[..len], off, pattern);
            dev.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            if dev.write_all(&buf.as_mut()[..len]).is_err() {
                bad += (len / 512) as u64;
            }
            off += len as u64;
            work += len as f64;
            r.progress(&stage, work / total_work, || format!("writing {} / {}", fmt_size(off), fmt_size(disk.size)));
        }

        r.log(format!("{stage}: reading back…"));
        let mut off = 0u64;
        while off < disk.size {
            r.check()?;
            let len = (disk.size - off).min(BLOCK as u64) as usize;
            fill_pattern(&mut expected[..len], off, pattern);
            dev.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            match dev.read_exact(&mut buf.as_mut()[..len]) {
                Ok(()) => {
                    bad += buf.as_mut()[..len]
                        .chunks(512)
                        .zip(expected[..len].chunks(512))
                        .filter(|(a, b)| a != b)
                        .count() as u64;
                }
                Err(_) => bad += (len / 512) as u64,
            }
            off += len as u64;
            work += len as f64;
            r.progress(&stage, work / total_work, || {
                format!("reading back {} / {} — {bad} bad sector(s)", fmt_size(off), fmt_size(disk.size))
            });
        }
    }
    Ok(bad)
}

fn fill_pattern(buf: &mut [u8], offset: u64, pattern: u8) {
    buf.fill(pattern);
    for (i, sector) in buf.chunks_mut(512).enumerate() {
        let lba = offset / 512 + i as u64;
        let n = sector.len().min(8);
        sector[..n].copy_from_slice(&(lba ^ u64::from_ne_bytes([pattern; 8])).to_le_bytes()[..n]);
    }
}

/// Buffer aligned to 4096 bytes (required by FILE_FLAG_NO_BUFFERING).
struct AlignedBuf {
    ptr: *mut u8,
    layout: Layout,
}

impl AlignedBuf {
    fn new(len: usize) -> Self {
        let layout = Layout::from_size_align(len, 4096).unwrap();
        // SAFETY: non-zero size, valid alignment.
        let ptr = unsafe { alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "out of memory");
        Self { ptr, layout }
    }
    fn as_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` points to `layout.size()` allocated and initialized bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: allocated with this same layout.
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

// ---------------------------------------------------------------------------
//  DD mode: sector-by-sector copy
// ---------------------------------------------------------------------------

/// `checksum`: when known, the image is hashed again AS IT IS WRITTEN, and a mismatch
/// (file changed since its verification) erases what was written and fails.
pub fn write_dd(disk: &UsbDisk, iso: &Path, checksum: Option<&str>, r: &Reporter) -> Result<(), String> {
    const CHUNK: usize = 4 << 20; // 4 MiB, a multiple of every sector size
    let iso_size = fs::metadata(iso).map_err(|e| e.to_string())?.len();
    if iso_size > disk.size {
        return Err("The USB drive is too small for this image.".into());
    }
    clean(disk, r)?;
    r.log("Writing the image sector by sector (DD mode)…");

    let mut dev = open_raw(disk, false)?;
    let mut src = File::open(iso).map_err(|e| e.to_string())?;
    let mut hash = checksum.map(crate::net::StreamHash::new);
    let mut first = vec![0u8; CHUNK];
    let first_len = read_full(&mut src, &mut first)?;
    if let Some(h) = &mut hash {
        h.update(&first[..first_len]);
    }
    let mut buf = vec![0u8; CHUNK];

    // The first block (partition table) is written LAST: otherwise Windows detects the partitions
    // midway, mounts them, and blocks writing the following sectors.
    let mut offset = first_len as u64;
    loop {
        r.check()?;
        let n = read_full(&mut src, &mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(h) = &mut hash {
            h.update(&buf[..n]);
        }
        write_at(&mut dev, &mut buf, n, offset)?;
        offset += n as u64;
        r.progress("Writing to the drive", offset as f64 / iso_size as f64, || {
            format!("{} / {}", fmt_size(offset), fmt_size(iso_size))
        });
    }
    if hash.is_some_and(|h| !h.matches()) {
        // The partition table was not written yet: the drive is left without one.
        let _ = dev.sync_all();
        return Err("The image changed after its checksum was verified: write stopped, drive left blank.".into());
    }
    write_at(&mut dev, &mut first, first_len, 0)?;
    dev.sync_all().map_err(|e| format!("Cannot flush the disk cache: {e}"))?;
    drop(dev);
    r.progress("Writing to the drive", 1.0, || "Done".into());
    if checksum.is_some() {
        r.log("Checksum verified again while writing: OK.");
    }
    rescan(disk);
    r.log("Write complete.");
    Ok(())
}

/// Opens the whole disk for raw writing. `direct`: no cache (bad block check reads).
fn open_raw(disk: &UsbDisk, direct: bool) -> Result<File, String> {
    #[cfg(windows)]
    return open_device(
        &disk.path,
        if direct { FILE_FLAG_WRITE_THROUGH | FILE_FLAG_NO_BUFFERING } else { FILE_FLAG_WRITE_THROUGH },
    );
    #[cfg(not(windows))]
    return crate::linux::open_raw(disk, direct);
}

/// Makes the system read the new partition table.
fn rescan(disk: &UsbDisk) {
    #[cfg(windows)]
    {
        let _ = disk;
        let _ = shell::diskpart("rescan\n", |_| {});
    }
    #[cfg(not(windows))]
    crate::linux::reread_partitions(disk);
}

/// Writes `len` bytes at `offset`, zero-padded to a multiple of 4096.
fn write_at(dev: &mut File, buf: &mut [u8], len: usize, offset: u64) -> Result<(), String> {
    let padded = len.div_ceil(4096) * 4096;
    buf[len..padded].fill(0);
    dev.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    dev.write_all(&buf[..padded]).map_err(|e| format!("Write failed at byte {offset}: {e}"))
}

fn read_full(f: &mut File, buf: &mut [u8]) -> Result<usize, String> {
    let mut total = 0;
    while total < buf.len() {
        let n = f.read(&mut buf[total..]).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

// ---------------------------------------------------------------------------
//  ISO mode: format + file copy (Windows, or Linux in ISO mode)
// ---------------------------------------------------------------------------

pub struct IsoWrite<'a> {
    pub disk: &'a UsbDisk,
    pub iso: &'a Path,
    pub format: FormatOpts,
    /// Windows options: autounattend.xml at the root, plus the anti-bloatware script.
    pub unattend: Option<crate::unattend::Answer>,
    pub extended_label: bool,
}

pub fn write_iso(w: IsoWrite, r: &Reporter) -> Result<(), String> {
    r.log("Mounting the ISO…");
    let (src, iso_label) = image::mount(w.iso)?;
    let res = write_iso_mounted(&w, &src, &iso_label, r);
    image::dismount(w.iso);
    res
}

fn write_iso_mounted(w: &IsoWrite, src: &Path, iso_label: &str, r: &Reporter) -> Result<(), String> {
    let files = walk_files(src)?;
    let total: u64 = files.iter().map(|(_, s)| s).sum();
    if total > w.disk.size {
        return Err("The USB drive is too small for this ISO.".into());
    }

    let wim = image::find_ci(src, &["sources", "install.wim"]).unwrap_or_default();
    let fat = w.format.fs == Fs::Fat32;
    let split = fat && fs::metadata(&wim).map(|m| m.len() > FAT32_MAX_FILE).unwrap_or(false);
    if fat && let Some((p, _)) = files.iter().find(|(p, s)| *s > FAT32_MAX_FILE && !(split && *p == wim)) {
        return Err(format!(
            "{} is larger than 4 GB: not possible on FAT32. Choose NTFS as the file system.",
            p.display()
        ));
    }

    let mut opts = w.format.clone();
    if opts.label.trim().is_empty() {
        opts.label = iso_label.to_string();
    }
    let dst = format(w.disk, &opts, r)?;
    let res = fill_volume(w, src, &dst, &files, total, &wim, split, &opts, r);
    // Linux: unmount (writes everything) even after an error.
    let released = release(&dst);
    res.and(released)
}

#[allow(clippy::too_many_arguments)]
fn fill_volume(
    w: &IsoWrite,
    src: &Path,
    dst: &Path,
    files: &[(PathBuf, u64)],
    total: u64,
    wim: &Path,
    split: bool,
    opts: &FormatOpts,
    r: &Reporter,
) -> Result<(), String> {
    let dst = dst.to_path_buf();
    r.log(format!("Copying files ({})…", fmt_size(total)));
    copy_all(src, &dst, files, if split { Some(wim) } else { None }, total, r)?;

    if split {
        let swm = dst.join("sources").join("install.swm");
        #[cfg(not(windows))]
        crate::linux::split_wim(wim, &swm, r)?;
        #[cfg(windows)]
        split_wim_dism(wim, &swm, r)?;
    }

    if w.format.scheme == Scheme::Mbr {
        #[cfg(windows)]
        if let Some(bootsect) = image::find_ci(src, &["boot", "bootsect.exe"]) {
            r.log("Installing the BIOS boot sector (bootsect)…");
            let target = dst.to_string_lossy().trim_end_matches('\\').to_string();
            let (code, out) = shell::run(&bootsect.to_string_lossy(), &["/nt60", &target, "/force", "/mbr"], |_| {})?;
            if code != 0 {
                r.log(format!("Warning, bootsect failed: {}", out.trim()));
            }
        }
        #[cfg(not(windows))]
        if image::find_ci(src, &["boot", "bootsect.exe"]).is_some() {
            r.log("Note: Windows' BIOS boot sector (bootsect) cannot be written from Linux: this drive boots in UEFI mode.");
        }
    }

    if let Some(a) = &w.unattend {
        fs::write(dst.join("autounattend.xml"), &a.xml).map_err(|e| format!("autounattend.xml: {e}"))?;
        r.log("Windows options applied (autounattend.xml).");
        if let Some(script) = &a.script {
            let path = dst.join(crate::unattend::SCRIPT_ON_DRIVE.replace('\\', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            fs::write(&path, script).map_err(|e| format!("{}: {e}", path.display()))?;
            r.log("Anti-bloatware script added (runs during Windows Setup).");
        }
    }
    if w.extended_label {
        write_extended_label(&dst, &opts.label, r);
    }
    Ok(())
}

#[cfg(windows)]
fn split_wim_dism(wim: &Path, swm: &Path, r: &Reporter) -> Result<(), String> {
    r.log("install.wim is larger than 4 GB: splitting into install.swm with DISM…");
    // DISM prints its progress as "12.3%" (or "12,3%" depending on the language).
    let pct = Regex::new(r"(\d+(?:[.,]\d+)?)%").unwrap();
    let image = format!("/ImageFile:{}", wim.display());
    let swm = format!("/SWMFile:{}", swm.display());
    let (code, out) = shell::run("dism.exe", &["/Split-Image", &image, &swm, "/FileSize:3800"], |chunk| {
        if let Some(c) = pct.captures_iter(chunk).last()
            && let Ok(p) = c[1].replace(',', ".").parse::<f64>()
        {
            r.progress("Splitting install.wim", p / 100.0, || format!("{p:.1} %"));
        }
    })?;
    if code != 0 {
        r.log(out.trim());
        return Err(format!("DISM failed (code {code})."));
    }
    Ok(())
}

pub fn walk_files(dir: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64)>) -> Result<(), String> {
        for e in fs::read_dir(dir).map_err(|e| format!("{} : {e}", dir.display()))? {
            let e = e.map_err(|e| e.to_string())?;
            let md = e.metadata().map_err(|e| e.to_string())?;
            if md.is_dir() {
                walk(&e.path(), out)?;
            } else {
                out.push((e.path(), md.len()));
            }
        }
        Ok(())
    }
    let mut v = Vec::new();
    walk(dir, &mut v)?;
    Ok(v)
}

fn copy_all(src: &Path, dst: &Path, files: &[(PathBuf, u64)], skip: Option<&Path>, total: u64, r: &Reporter) -> Result<(), String> {
    let mut done = 0u64;
    let mut buf = vec![0u8; 4 << 20];
    for (path, size) in files {
        r.check()?;
        if Some(path.as_path()) == skip {
            done += size;
            continue;
        }
        let rel = path.strip_prefix(src).map_err(|e| e.to_string())?;
        let target = dst.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let name = rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut i = File::open(path).map_err(|e| format!("{} : {e}", path.display()))?;
        let mut o = File::create(&target).map_err(|e| format!("{} : {e}", target.display()))?;
        loop {
            r.check()?;
            let n = i.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            o.write_all(&buf[..n]).map_err(|e| format!("{} : {e}", target.display()))?;
            done += n as u64;
            r.progress("Copying files", done as f64 / total.max(1) as f64, || {
                format!("{} / {} — {name}", fmt_size(done), fmt_size(total))
            });
        }
        drop(o);
        // Files from an ISO are read-only: clear the attribute on the drive.
        if let Ok(md) = fs::metadata(&target) {
            let mut p = md.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            let _ = fs::set_permissions(&target, p);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
//  Win32
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn open_device(path: &str, flags: u32) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ_WRITE)
        .custom_flags(flags)
        .open(path)
        .map_err(|e| format!("Cannot open {path}: {e}"))
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLogicalDrives() -> u32;
    fn DeviceIoControl(
        device: *mut c_void,
        code: u32,
        in_buf: *const c_void,
        in_size: u32,
        out_buf: *mut c_void,
        out_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}

#[cfg(windows)]
fn lock_and_dismount(f: &File) -> Result<(), String> {
    const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
    const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
    for (code, what) in [(FSCTL_LOCK_VOLUME, "lock"), (FSCTL_DISMOUNT_VOLUME, "dismount")] {
        let mut ret = 0u32;
        // SAFETY: handle valid for the duration of the call, no input/output buffer.
        let ok = unsafe {
            DeviceIoControl(f.as_raw_handle(), code, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut ret, std::ptr::null_mut())
        };
        if ok == 0 {
            return Err(format!("Cannot {what} the volume: {}", std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn free_drive_letter() -> Result<char, String> {
    // SAFETY: parameterless Win32 function returning a bit mask.
    let used = unsafe { GetLogicalDrives() };
    (b'D'..=b'Z')
        .rev()
        .find(|c| used & (1 << (c - b'A')) == 0)
        .map(|c| c as char)
        .ok_or_else(|| "No free drive letter.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without admin rights, touches no disk: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn list_disks_works() {
        let d = list_disks().expect("disk list");
        println!("{} removable disk(s): {d:?}", d.len());
    }

    #[cfg(windows)]
    #[test]
    fn free_letter_exists() {
        assert!(('D'..='Z').contains(&free_drive_letter().unwrap()));
    }

    #[cfg(not(windows))]
    #[test]
    fn image_on_target_drive_linux() {
        let d = UsbDisk { number: 8016, name: "USB".into(), size: 1, letters: "sdb".into(), is_hdd: false, path: "/dev/sdb".into(), mounts: vec!["/media/me/STICK".into()] };
        assert!(is_on_disk(Path::new("/media/me/STICK/linux.iso"), &d));
        assert!(!is_on_disk(Path::new("/media/me/STICK2/linux.iso"), &d));
        assert!(!is_on_disk(Path::new("/home/me/Downloads/linux.iso"), &d));
    }

    #[cfg(windows)]
    #[test]
    fn image_on_target_drive() {
        let d = UsbDisk { number: 3, name: "USB".into(), size: 1, letters: "F: G:".into(), is_hdd: false, path: String::new(), mounts: vec![] };
        assert!(is_on_disk(Path::new(r"F:\isos\a.iso"), &d));
        assert!(is_on_disk(Path::new(r"g:\a.iso"), &d));
        assert!(!is_on_disk(Path::new(r"C:\Users\a.iso"), &d));
        let none = UsbDisk { letters: String::new(), ..d };
        assert!(!is_on_disk(Path::new(r"F:\a.iso"), &none));
    }

    #[test]
    fn uefi_ntfs_hash_checked() {
        assert!(!uefi_ntfs_ok(&vec![0u8; MIB as usize]));
        assert_eq!(UEFI_NTFS_SHA256.len(), 64);
    }

    #[test]
    fn labels() {
        assert_eq!(Fs::Fat32.clean_label("Ubuntu 26.04 LTS amd64"), "UBUNTU 26_0");
        assert_eq!(Fs::Ntfs.clean_label("CCCOMA_X64FRE_FR-FR_DV9"), "CCCOMA_X64FRE_FR-FR_DV9");
    }

    #[test]
    fn pattern_has_sector_number() {
        let mut a = vec![0u8; 1024];
        let mut b = vec![0u8; 1024];
        fill_pattern(&mut a, 0, 0xAA);
        fill_pattern(&mut b, 1 << 30, 0xAA);
        assert_ne!(a, b, "two different areas must have different content");
        assert!(a[8..512].iter().all(|&x| x == 0xAA));
    }
}

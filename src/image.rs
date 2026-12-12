//! Disk image analysis (as Rufus does after "SELECT") and checksum computation.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use crate::report::{fmt_size, Reporter};
use crate::shell;
use crate::usb::{walk_files, FAT32_MAX_FILE};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Arch {
    X64,
    Arm64,
    Other,
}

#[derive(Clone, Debug)]
pub struct ImageInfo {
    pub size: u64,
    /// The ISO's volume label (suggested as the drive label).
    pub label: String,
    /// Windows installer (sources\install.wim / .esd).
    pub windows: bool,
    pub arch: Arch,
    /// Has UEFI boot (EFI\BOOT folder).
    pub efi: bool,
    /// "Hybrid" image: contains a partition table, can be written in DD mode.
    pub hybrid: bool,
    /// The image could be mounted as an ISO (otherwise: raw .img image, DD mode only).
    pub mountable: bool,
    /// A file is larger than 4 GB (except install.wim, which can be split).
    pub big_file: Option<String>,
}

impl ImageInfo {
    pub fn summary(&self) -> String {
        let kind = if self.windows {
            format!("Windows {}", if self.arch == Arch::Arm64 { "ARM64" } else { "x64" })
        } else if !self.mountable {
            "raw disk image".into()
        } else if self.hybrid {
            "hybrid ISO (ISO or DD)".into()
        } else {
            "ISO".into()
        };
        let label = if self.label.is_empty() { String::new() } else { format!(" \"{}\"", self.label) };
        format!("{kind}{label}, {}{}", fmt_size(self.size), if self.efi { ", UEFI" } else { "" })
    }
}

/// Mounts the ISO read-only; returns (root "X:\", volume label).
pub fn mount(iso: &Path) -> Result<(PathBuf, String), String> {
    let p = shell::ps_literal(&absolute(iso).to_string_lossy());
    let script = format!(
        "$i = Get-DiskImage -ImagePath {p}; if (-not $i.Attached) {{ $i = Mount-DiskImage -ImagePath {p} -Access ReadOnly -PassThru }}; \
         for ($k = 0; $k -lt 20; $k++) {{ $v = $i | Get-Volume; if ($v.DriveLetter) {{ break }}; Start-Sleep -Milliseconds 500 }}; \
         \"$($v.DriveLetter)|$($v.FileSystemLabel)\""
    );
    let (code, out) = shell::powershell(&script)?;
    let line = out.trim().lines().last().unwrap_or("").to_string();
    let (letter, label) = line.split_once('|').unwrap_or(("", ""));
    match letter.chars().next() {
        Some(c) if code == 0 && c.is_ascii_alphabetic() => Ok((PathBuf::from(format!("{c}:\\")), label.trim().to_string())),
        _ => Err(format!("Cannot mount the ISO: {}", out.trim())),
    }
}

pub fn dismount(iso: &Path) {
    let p = shell::ps_literal(&absolute(iso).to_string_lossy());
    let _ = shell::powershell(&format!("Dismount-DiskImage -ImagePath {p} | Out-Null"));
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

pub fn analyze(path: &Path) -> Result<ImageInfo, String> {
    let mut f = File::open(path).map_err(|e| format!("{} : {e}", path.display()))?;
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut mbr = [0u8; 512];
    let hybrid = f.read_exact(&mut mbr).is_ok()
        && mbr[510] == 0x55
        && mbr[511] == 0xAA
        && mbr[446..510].iter().any(|&b| b != 0);
    drop(f);

    let mut info = ImageInfo {
        size,
        label: String::new(),
        windows: false,
        arch: Arch::Other,
        efi: false,
        hybrid,
        mountable: false,
        big_file: None,
    };
    let is_iso = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso"));
    if !is_iso {
        return Ok(info); // .img, .raw…: raw copy only
    }

    let (root, label) = mount(path)?;
    let res = (|| -> Result<(), String> {
        info.mountable = true;
        info.label = label;
        let sources = root.join("sources");
        let wim = sources.join("install.wim");
        info.windows = wim.exists() || sources.join("install.esd").exists();
        let boot = root.join("efi").join("boot");
        info.efi = boot.is_dir();
        info.arch = if boot.join("bootaa64.efi").exists() {
            Arch::Arm64
        } else if boot.join("bootx64.efi").exists() {
            Arch::X64
        } else {
            Arch::Other
        };
        info.big_file = walk_files(&root)?
            .into_iter()
            .find(|(p, s)| *s > FAT32_MAX_FILE && *p != wim)
            .map(|(p, _)| p.strip_prefix(&root).unwrap_or(&p).display().to_string());
        Ok(())
    })();
    dismount(path);
    res.map(|_| info)
}

/// MD5, SHA-1, SHA-256 and SHA-512 in a single pass (Rufus's ✓ button).
pub fn hashes(path: &Path, r: &Reporter) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("{} : {e}", path.display()))?;
    let total = f.metadata().map(|m| m.len()).unwrap_or(0).max(1);
    let (mut md5, mut sha1, mut sha256, mut sha512) = (Md5::new(), Sha1::new(), Sha256::new(), Sha512::new());
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        r.check()?;
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        std::thread::scope(|s| {
            s.spawn(|| md5.update(chunk));
            s.spawn(|| sha1.update(chunk));
            s.spawn(|| sha256.update(chunk));
            sha512.update(chunk);
        });
        done += n as u64;
        r.progress("Computing checksums", done as f64 / total as f64, || {
            format!("{} / {}", fmt_size(done), fmt_size(total))
        });
    }
    Ok(format!(
        "File: {}\n\nMD5     : {}\nSHA-1   : {}\nSHA-256 : {}\nSHA-512 : {}",
        path.display(),
        hex::encode(md5.finalize()),
        hex::encode(sha1.finalize()),
        hex::encode(sha256.finalize()),
        hex::encode(sha512.finalize()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `BOOTFORGE_TEST_ISO=path.iso` (containing sources\install.wim), `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn analyze_and_hash_test_iso() {
        let Some(p) = std::env::var_os("BOOTFORGE_TEST_ISO") else { return };
        let p = PathBuf::from(p);
        let info = analyze(&p).unwrap();
        println!("{info:?}\n{}", info.summary());
        assert!(info.windows && info.mountable);
        let (tx, _rx) = std::sync::mpsc::channel();
        let rep = Reporter::new(tx, Default::default(), std::sync::Arc::new(|| {}));
        println!("{}", hashes(&p, &rep).unwrap());
    }
}

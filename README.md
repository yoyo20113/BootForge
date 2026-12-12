# BootForge (Rust)

Creates a bootable USB drive like Rufus, but **without hunting for the ISO yourself**:
pick the OS and its version from a list, and BootForge finds them on the official site,
downloads the image, verifies its checksum (SHA-256 or SHA-512) and writes it to the drive.

Windows 10/11 x64 and Linux x64. Build it with `cargo build --release` (see "Build and
run"), or make a self-contained exe and a zip to share with `package.ps1` (see "Share it").

## Available OSes (36)

| Family | OS | Versions offered |
|---|---|---|
| Windows | Windows 11, Windows 10 22H2 | every language (Microsoft API) |
| Ubuntu and derivatives | Ubuntu Desktop, Ubuntu Server, Kubuntu, Xubuntu, Lubuntu, Ubuntu MATE, Ubuntu Budgie | the latest 5 (LTS releases tagged, the newest LTS selected by default) |
| Debian and derivatives | Linux Mint Cinnamon / MATE / Xfce, LMDE, Debian netinst, Debian Live GNOME / KDE / Xfce / Cinnamon, Kali Linux | Mint: latest 4; LMDE: 3; Debian: stable and oldstable; Kali: latest 2 |
| Fedora and Red Hat | Fedora Workstation / KDE Plasma / Server, Rocky Linux, AlmaLinux, CentOS Stream | Fedora: latest 3; Rocky and Alma: 10, 9, 8; CentOS: 10, 9 |
| Other Linux | Arch Linux, Manjaro KDE / GNOME / Xfce, openSUSE Tumbleweed, openSUSE Leap, NixOS, Alpine Linux | Arch: last 4 months; Leap: 16.x; NixOS: 3; Alpine: 4 |
| BSD | FreeBSD (memstick, DD mode) | latest 4 |
| Tools and servers | Proxmox VE, SystemRescue, Clonezilla Live | Proxmox: latest 4 |

Versions are not hard-coded: on each selection, BootForge reads the official folders,
lists the published versions and checks that each one has its checksum file (a version
announced but not yet published is dropped). The catalog comes **from this repository**: at startup BootForge downloads
[`catalog.json`](catalog.json) from the `main` branch (HTTPS, checked before use) and uses it
instead of the copy built into the exe. Editing `catalog.json` on GitHub therefore updates every
BootForge at its next start, without a new release; if GitHub cannot be reached, the built-in copy
is used. To try a catalog locally: `BootForge.exe --catalog my-catalog.json` (its `_info` field
explains the format).

You can also use a **local ISO** ("SELECT" button), format a **non bootable** drive, or
just **download the ISO** ("…" menu).

## Options (like Rufus)

| Rufus | BootForge |
|---|---|
| Device | Device (USB drives and SD cards; system disks excluded) |
| Boot selection + SELECT / DOWNLOAD | Boot selection: local image, non bootable, or an OS to download, with a version choice |
| ✓ (hash) | ✔: MD5, SHA-1, SHA-256, SHA-512 of the image |
| ISO / DD image mode | Image write mode for hybrid ISOs |
| Partition scheme / Target system | GPT or MBR; target system derived from it |
| List USB Hard Drives | Same |
| Volume label | Volume label (suggested from the ISO) |
| File system | FAT32, NTFS (with a UEFI:NTFS partition for UEFI), exFAT (non bootable) |
| Cluster size | Same |
| Quick format | Same (otherwise full, with progress) |
| Create extended label and icon files | Extended label (autorun.inf) |
| Check device for bad blocks (1–4 passes) | Same; each sector also carries its own number, which detects fake drives with inflated capacity |
| Windows User Experience | Remove TPM / Secure Boot / 4 GB RAM requirements, optional Microsoft account, local account, regional options, privacy, BitLocker (via `autounattend.xml`) |
| *(not in Rufus)* | Remove bloatware: preinstalled apps, Xbox apps, ads and suggestions, Copilot and Recall, Bing web search, Widgets, OneDrive (see below) |
| Log / About / status bar | Log (copyable), About, device count and timer |

Not included: fixes for old BIOSes, Rufus MBR with BIOS ID, Windows To Go,
Linux persistent partition, UI languages, update check.

## Themes

Besides **Dark** (Rufus-like), BootForge has three themes with a background picture:
**Beach**, **Library** and **Pink**. The picture is cropped to the window around its focus point,
a dark veil keeps the text readable, and each theme has its own accent color. On the first launch
a dialog shows the themes as preview cards (a click tries one, OK keeps it); afterwards the
"Theme" button (bottom left) switches between them. The choice is remembered in
`%APPDATA%\BootForge\theme.txt`.

**The pictures are not in this repository** (illustrations owned by their authors): a build from
a fresh clone only has the Dark theme. To get the others, put your own images in `assets/themes/`
(see [its README](assets/themes/README.md)); each one present is built into the exe.

## Remove bloatware (Windows)

When a Windows image is written, the "Customize Windows installation?" dialog also offers:

| Option | Default | What it does |
|---|---|---|
| Remove preinstalled apps | on | Clipchamp, News, Weather, Solitaire, Teams, new Outlook, To Do, Microsoft 365 hub, Tips, Get Help, Feedback Hub, Maps, Phone Link, Dev Home, Power Automate, Family, Cortana… Store, Photos, Calculator, Notepad, Paint, Terminal and Media Player are kept (full list on hover). |
| Also remove the Xbox apps and Game Bar | off | Xbox app, Game Bar and their components |
| Disable ads, tips, suggestions and auto-installed apps | on | Start menu recommendations, lock screen tips, silently installed "suggested" apps (Candy Crush, Spotify…), advertising ID, OneDrive ads in Explorer |
| Remove Copilot and turn off Recall | on | removes the Copilot app, hides its button, Recall policies off |
| Disable Bing web results in Start menu search | on | Start search only shows local results |
| Remove Widgets | on | removes the Widgets app (news and weather on the taskbar) |
| Don't install OneDrive | off | OneDrive is not installed for new accounts |

How it works: BootForge writes a PowerShell script to `sources\$OEM$\$$\Setup\Scripts\BootForge-debloat.ps1`
on the drive. Windows Setup copies that folder into `C:\Windows`, and `autounattend.xml` runs the
script during the *specialize* pass, before any account exists: apps are removed for every user and
marked so feature updates do not bring them back, and per-user settings go into the default
profile. Its log is `C:\Windows\Setup\Scripts\BootForge-debloat.log`.

## Security

BootForge runs as administrator and erases drives, so:

- **Downloads**: HTTPS only (TLS 1.2 or newer), redirects to plain HTTP refused. Every Linux/BSD
  ISO is checked against the SHA-256 or SHA-512 published by its project; a mismatch deletes
  the file. Windows ISOs come only from a `microsoft.com` link given by Microsoft's own API
  (Microsoft publishes no checksum there: the log says the file cannot be verified).
- **Verified = written**: the image is locked (no other program can change, replace or delete
  it) before its checksum is checked and until the end of the write.
- **File names** given by servers are accepted only as plain names (no folder, `..`, drive or
  reserved name): nothing is written outside the download folder.
- **UEFI:NTFS driver**: pinned to one commit of the Rufus repository and checked against its
  SHA-256, the cached copy included.
- **Windows tools** (diskpart, PowerShell, DISM, Explorer) are started by their full System32
  path, never a copy placed next to the exe. The diskpart script is written by the elevated
  process in `C:\Windows\Temp` under a new random name, so a program without admin rights
  cannot change it before diskpart reads it.
- **Drives**: only USB/SD drives are listed, never the system or boot disk; the drive is checked
  again just before it is erased, and BootForge refuses to erase the drive holding the image or
  the download folder.
- **Labels**: line breaks and control characters are removed (diskpart script, autorun.inf).
- **Catalog**: the one of this repository (fetched over HTTPS from `raw.githubusercontent.com`,
  at most 1 MB, every address in HTTPS, ids unique), else the built-in one; a local file only
  with `--catalog <file>`. Whoever can push to this repository decides what BootForge
  downloads: keep two-factor authentication on the GitHub account.

## How the drive is written

- **DD mode** (Linux hybrid ISOs, .img images): sector-by-sector copy.
- **ISO mode** (Windows, or Linux if chosen): GPT or MBR partition, format, file copy.
  On FAT32, `install.wim` is split with DISM if it is larger than 4 GB. On NTFS, a small
  UEFI:NTFS partition (Pete Batard's driver, downloaded from the Rufus repository) enables
  UEFI boot. On MBR, `bootsect` adds BIOS boot for Windows ISOs.
- For a local ISO, the type is detected when it is selected (Windows, hybrid, architecture,
  files larger than 4 GB) and the options are set accordingly.

Only USB / SD disks that are neither the system disk nor the boot disk are offered, and the
program checks again that it is still the same drive right before erasing it.

## Linux

The same program, built on Linux. The window runs as the normal user (downloads are never
done as root); only the write runs as root, in `bootforge --helper` started with **pkexec**
(the usual password window). The job goes to it as JSON on its input, and its log and
progress come back the same way. Started with `sudo`, BootForge writes directly.

| Windows | Linux |
|---|---|
| PowerShell (MSFT_Disk) | `lsblk` (USB / SD; a disk holding `/`, `/boot`, `/home`… is never listed) |
| diskpart clean | `wipefs` + first and last MiB zeroed |
| diskpart partition / format | `sfdisk`, then `mkfs.vfat`, `mkfs.ntfs` or `mkfs.exfat` |
| Mount-DiskImage | `udisksctl loop-setup` (user), `mount -o loop` (root) |
| DISM /Split-Image | `wimlib-imagex split` |
| bootsect (BIOS boot) | not available: a Windows drive made on Linux boots in UEFI mode |

Tools are only taken from `/usr/sbin`, `/usr/bin`, `/sbin` and `/bin`, never from `PATH`.
The whole disk is opened with `O_EXCL` (refused while a partition is mounted). Linux has no
file lock like Windows: in DD mode the image is hashed again while it is written, and a
mismatch stops before the partition table is written.

Packages needed for the write (names on Debian / Ubuntu): `util-linux`, `fdisk`, `dosfstools`,
`ntfs-3g` (NTFS), `exfatprogs` (exFAT), `wimtools` (Windows ISO with a large install.wim on
FAT32), `udisks2` and `policykit-1` (pkexec). Settings go in `~/.config/bootforge`, downloads
in the Downloads folder (`XDG_DOWNLOAD_DIR`). Building needs only Rust (TLS is rustls: no
OpenSSL).

## Build and run

Requires Rust (MSVC toolchain). The program asks for administrator rights
(required to write to a disk).

```powershell
cargo build --release
.\target\release\bootforge.exe
```

On Linux: `cargo build --release`, then `./target/release/bootforge`.

The exe is self-contained (built-in catalog): sharing `BootForge.exe` is enough. After a rebuild, the new exe is in `target\release\bootforge.exe`.

## Share it

```powershell
powershell -ExecutionPolicy Bypass -File .\package.ps1
```

builds `dist\BootForge-<version>.zip` (BootForge.exe + `LISEZMOI.txt`, a short guide in
French for whoever receives it) and its SHA-256. The exe:

- runs on any Windows 10/11 x64 PC with nothing to install (C runtime built in);
- contains no path of the build PC (user name, folders: replaced at build time, then checked);
- is not signed: Windows SmartScreen warns on first launch ("More info" → "Run anyway").

The exe at the root is replaced by the same clean version.

## Tests

```powershell
cargo test
```

Tests that query the real servers and the machine (without writing anything to a disk)
need a build without an elevation prompt, otherwise Windows refuses to start the test exe.

```powershell
$env:BOOTFORGE_NO_ADMIN = "1"; $env:CARGO_TARGET_DIR = "target/noadmin"; cargo test -- --include-ignored --nocapture
```

## Code layout

| File | Role |
|---|---|
| `src/main.rs` | UI (egui) and the sequence of steps |
| `src/catalog.rs` | Catalog, version listing, "natural" sort |
| `src/net.rs` | Resumable download, SHA-256 / SHA-512, Microsoft API |
| `src/usb.rs` | Drive listing, formatting, DD mode, ISO mode, UEFI:NTFS, bad blocks |
| `src/image.rs` | Image analysis, ISO mounting, checksums |
| `src/unattend.rs` | Windows options (autounattend.xml) |
| `src/shell.rs` | Runs system tools (diskpart, DISM, PowerShell / lsblk, mkfs…) by full path |
| `src/linux.rs` | Linux: drives, erase, partitions, mkfs, ISO mounting, pkexec write helper |
| `src/theme.rs` | Themes (dark, background pictures), status bar |
| `src/report.rs` | Log, progress and cancellation between threads |
| `build.rs` | Admin manifest, file properties, theme pictures found in `assets/themes` |
| `package.ps1` | Builds the zip to share (`packaging/LISEZMOI.txt`: guide in French) |

## Known limitations

- Microsoft sometimes blocks automated downloads from an IP address
  ("Sentinel", error 715-123130), especially after several requests in a short time. In that
  case, try again later, or download the ISO on microsoft.com and use "Disk or ISO image".
- Windows edition IDs (`editionId` in `catalog.json`) change with each major Windows
  update; they will need updating then.
- The Windows options (autounattend.xml, anti-bloatware script) and writing to a drive have not yet been tried on a real installation.
- Linux: built and unit-tested (WSL, Ubuntu 24.04), but not yet tried on a real Linux PC with
  a USB drive (pkexec, udisks, mkfs). "Same regional settings" only works on Windows.

## License

MIT, see [LICENSE](LICENSE). BootForge downloads the UEFI:NTFS driver from the
[Rufus](https://github.com/pbatard/rufus) repository at run time; it is not included here.

### Credits

- **Windows download identifiers** (`ORG_ID`, `PROFILE_ID`, `INSTANCE_ID` and the
  `software-download-connector` API address in `src/net.rs`), and the method that uses them,
  come from [Fido](https://github.com/pbatard/Fido) by Pete Batard, the author of Rufus.
  The identifiers are the ones Microsoft's own download page uses.
- **UEFI:NTFS** © Pete Batard (GPLv2), downloaded from the Rufus repository when needed.

//! BootForge — creates a bootable USB drive by downloading the chosen OS from its official source.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalog;
mod image;
mod net;
#[cfg(target_os = "linux")]
mod linux;
mod report;
mod shell;
mod theme;
mod unattend;
mod usb;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use reqwest::blocking::Client;
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use catalog::{Entry, ResolvedIso};
use image::{Arch, ImageInfo};
use net::{Microsoft, WindowsLanguage};
use report::{fmt_duration, Msg, Reporter, CANCELLED};
use unattend::WinOptions;
use usb::{Fs, FormatOpts, Scheme, UsbDisk};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> eframe::Result {
    // Linux: the same program, started as root by pkexec, does only the write.
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some("--helper") {
        linux::helper_main();
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("BootForge {VERSION}"))
            .with_inner_size([500.0, 640.0])
            .with_min_inner_size([460.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native("BootForge", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

// ---------------------------------------------------------------------------
//  State
// ---------------------------------------------------------------------------

/// "Boot selection" (Rufus's drop-down), plus the downloadable OSes.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Boot {
    Image,
    NonBootable,
    Download(usize),
}

/// How to write a hybrid image: file copy (ISO) or raw copy (DD).
#[derive(Clone, Copy, PartialEq, Debug)]
enum WriteMode {
    Iso,
    Dd,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    NoImage,
    NonBootable,
    Windows,
    /// Hybrid ISO (Linux…): ISO or DD mode, user's choice.
    Hybrid,
    /// Non-hybrid ISO: ISO mode only.
    IsoOnly,
    /// Raw image (.img): DD mode only.
    DdOnly,
}

type MsSession = Arc<Mutex<Microsoft>>;

enum Lookup {
    Mirror(Result<Vec<ResolvedIso>, String>),
    Microsoft(Result<(Microsoft, Vec<WindowsLanguage>), String>),
}

#[derive(PartialEq)]
enum JobKind {
    Write,
    DownloadOnly,
    Hash,
}

struct Job {
    kind: JobKind,
    cancel: Arc<AtomicBool>,
    msgs: Receiver<Msg>,
    done: Receiver<Result<String, String>>,
}

/// "Customize Windows installation" dialog.
struct WinDialog {
    opts: WinOptions,
    use_account: bool,
    account: String,
}

/// Where the image comes from when the job starts.
enum Source {
    None,
    Local(PathBuf),
    Mirror(ResolvedIso),
    Microsoft(MsSession, WindowsLanguage, Box<Entry>),
}

struct App {
    http: Client,
    ctx: egui::Context,
    entries: Vec<Entry>,
    /// Online catalog (GitHub): being downloaded, then waiting for a quiet moment to apply.
    catalog_rx: Option<Receiver<Result<catalog::Catalog, String>>>,
    catalog_pending: Option<catalog::Catalog>,
    download_dir: PathBuf,

    // Device
    disks: Vec<UsbDisk>,
    disk_sel: Option<u32>,
    disks_rx: Option<Receiver<Result<Vec<UsbDisk>, String>>>,
    list_hdd: bool,

    // Boot selection
    boot: Boot,
    image_path: Option<PathBuf>,
    image_info: Option<ImageInfo>,
    image_text: String,
    analyze_rx: Option<Receiver<(PathBuf, Result<ImageInfo, String>)>>,
    lookup_rx: Option<(usize, Receiver<Lookup>)>,
    /// Versions found for each entry, and the chosen one.
    resolved: HashMap<String, Vec<ResolvedIso>>,
    ver_idx: HashMap<String, usize>,
    ms: HashMap<String, (MsSession, Vec<WindowsLanguage>)>,
    lang_idx: usize,
    keep_iso: bool,

    // Drive properties and format options
    write_mode: WriteMode,
    scheme: Scheme,
    fs: Fs,
    cluster: u32,
    label: String,
    quick: bool,
    ext_label: bool,
    bad_blocks: bool,
    passes: usize,

    // Running job
    job: Option<Job>,
    log: Vec<String>,
    progress: f32,
    status: String,
    started: Option<Instant>,
    elapsed: Duration,

    // Windows
    show_log: bool,
    show_about: bool,
    themes: theme::Themes,
    /// First launch: no theme saved yet, ask which one to use.
    ask_theme: bool,
    hash_text: Option<String>,
    win_dialog: Option<WinDialog>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let saved_theme = theme::ThemeId::saved();
        let themes = theme::Themes::new(&cc.egui_ctx, saved_theme.unwrap_or(theme::ThemeId::Dark));
        let (catalog, note) = catalog::Catalog::load();
        let download_dir = downloads_folder().join("BootForge");
        let mut app = Self {
            http: net::client(),
            ctx: cc.egui_ctx.clone(),
            entries: catalog.entries,
            catalog_rx: None,
            catalog_pending: None,
            download_dir,
            disks: vec![],
            disk_sel: None,
            disks_rx: None,
            list_hdd: false,
            boot: Boot::Image,
            image_path: None,
            image_info: None,
            image_text: String::new(),
            analyze_rx: None,
            lookup_rx: None,
            resolved: HashMap::new(),
            ver_idx: HashMap::new(),
            ms: HashMap::new(),
            lang_idx: 0,
            keep_iso: true,
            write_mode: WriteMode::Dd,
            scheme: Scheme::Gpt,
            fs: Fs::Fat32,
            cluster: 0,
            label: String::new(),
            quick: true,
            ext_label: true,
            bad_blocks: false,
            passes: 1,
            job: None,
            log: vec![],
            progress: 0.0,
            status: String::new(),
            started: None,
            elapsed: Duration::ZERO,
            show_log: false,
            show_about: false,
            themes,
            // Only Dark in this build (no picture): nothing to choose.
            ask_theme: saved_theme.is_none() && theme::ThemeId::available().len() > 1,
            hash_text: None,
            win_dialog: None,
        };
        app.log.push(format!("BootForge {VERSION} — {note}"));
        if !catalog::Catalog::custom_requested() {
            let (tx, rx) = channel();
            let (http, ctx) = (app.http.clone(), app.ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(catalog::Catalog::fetch_online(&http));
                ctx.request_repaint();
            });
            app.catalog_rx = Some(rx);
        }
        app.refresh_disks();
        app
    }

    /// Replaces the catalog with the online one. Kept: what was found for the entries that
    /// did not change, and the OS selected (by its id).
    fn apply_catalog(&mut self, c: catalog::Catalog) {
        let selected = match self.boot {
            Boot::Download(i) => Some(self.entries[i].id.clone()),
            _ => None,
        };
        let old: HashMap<String, String> = self.entries.iter().map(|e| (e.id.clone(), format!("{e:?}"))).collect();
        let changed: Vec<String> =
            c.entries.iter().filter(|e| old.get(&e.id) != Some(&format!("{e:?}"))).map(|e| e.id.clone()).collect();
        for id in &changed {
            self.resolved.remove(id);
            self.ver_idx.remove(id);
            self.ms.remove(id);
        }
        self.entries = c.entries;
        self.log.push(if changed.is_empty() {
            format!("Online catalog (GitHub): {} entries, same as the built-in one.", self.entries.len())
        } else {
            format!("Online catalog (GitHub): {} entries, {} new or updated.", self.entries.len(), changed.len())
        });
        if let Some(id) = selected {
            match self.entries.iter().position(|e| e.id == id) {
                Some(j) => {
                    self.boot = Boot::Download(j);
                    if changed.contains(&id) {
                        self.start_lookup();
                    }
                }
                None => {
                    self.log.push(format!("\"{id}\" is no longer in the catalog."));
                    self.boot = Boot::Image;
                    self.image_text.clear();
                    self.apply_defaults();
                }
            }
        }
    }

    fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn visible_disks(&self) -> Vec<&UsbDisk> {
        self.disks.iter().filter(|d| self.list_hdd || !d.is_hdd).collect()
    }

    fn selected_disk(&self) -> Option<UsbDisk> {
        let n = self.disk_sel?;
        self.visible_disks().into_iter().find(|d| d.number == n).cloned()
    }

    fn kind(&self) -> Kind {
        match self.boot {
            Boot::NonBootable => Kind::NonBootable,
            Boot::Download(i) => {
                match self.entries[i].write_mode.as_str() {
                    "windows" => Kind::Windows,
                    "dd" => Kind::DdOnly,
                    _ => Kind::Hybrid,
                }
            }
            Boot::Image => match &self.image_info {
                None => Kind::NoImage,
                Some(i) if i.windows => Kind::Windows,
                Some(i) if !i.mountable => Kind::DdOnly,
                Some(i) if i.hybrid => Kind::Hybrid,
                Some(_) => Kind::IsoOnly,
            },
        }
    }

    fn dd(&self) -> bool {
        match self.kind() {
            Kind::DdOnly => true,
            Kind::Hybrid => self.write_mode == WriteMode::Dd,
            _ => false,
        }
    }

    fn allowed_fs(&self) -> &'static [Fs] {
        match self.kind() {
            Kind::NonBootable | Kind::NoImage => &[Fs::Fat32, Fs::Ntfs, Fs::Exfat],
            _ => &[Fs::Fat32, Fs::Ntfs],
        }
    }

    fn needs_uefi_ntfs(&self) -> bool {
        self.fs == Fs::Ntfs && !self.dd() && !matches!(self.kind(), Kind::NonBootable | Kind::NoImage)
    }

    fn target_system(&self) -> &'static str {
        if self.dd() {
            return "Depends on image";
        }
        match (self.scheme, self.kind()) {
            (Scheme::Gpt, _) => "UEFI (non CSM)",
            (Scheme::Mbr, Kind::Windows | Kind::NonBootable | Kind::NoImage) => "BIOS or UEFI",
            (Scheme::Mbr, _) => "UEFI",
        }
    }

    /// Default settings when the image type changes (like Rufus).
    fn apply_defaults(&mut self) {
        let disk_big = self.selected_disk().is_some_and(|d| d.size > 32_000 * 1024 * 1024);
        match self.kind() {
            Kind::Windows => {
                self.scheme = Scheme::Gpt;
                self.fs = Fs::Fat32;
            }
            Kind::Hybrid => {
                self.write_mode = WriteMode::Dd;
                self.scheme = Scheme::Gpt;
                self.fs = Fs::Fat32;
            }
            Kind::IsoOnly => {
                self.scheme = Scheme::Gpt;
                self.fs = if self.image_info.as_ref().is_some_and(|i| i.big_file.is_some()) { Fs::Ntfs } else { Fs::Fat32 };
            }
            Kind::NonBootable => {
                self.scheme = Scheme::Mbr;
                self.fs = if disk_big { Fs::Exfat } else { Fs::Fat32 };
                if self.label.is_empty() {
                    self.label = "USB".into();
                }
            }
            Kind::NoImage | Kind::DdOnly => {}
        }
        self.cluster = 0;
        match (&self.boot, &self.image_info) {
            (Boot::Image, Some(i)) => self.label = i.label.clone(),
            (Boot::Download(_), _) => self.label.clear(), // the ISO's volume label
            _ => {}
        }
    }

    // --- background ---------------------------------------------------------------

    fn refresh_disks(&mut self) {
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(usb::list_disks());
            ctx.request_repaint();
        });
        self.disks_rx = Some(rx);
    }

    fn select_image(&mut self, path: PathBuf) {
        self.boot = Boot::Image;
        self.image_path = Some(path.clone());
        self.image_info = None;
        self.image_text = "Analyzing image…".into();
        self.log.push(format!("Selected image: {}", path.display()));
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let res = image::analyze(&path);
            let _ = tx.send((path, res));
            ctx.request_repaint();
        });
        self.analyze_rx = Some(rx);
    }

    fn chosen_version(&self, id: &str) -> Option<&ResolvedIso> {
        let list = self.resolved.get(id)?;
        list.get(self.ver_idx.get(id).copied().unwrap_or(0)).or(list.first())
    }

    fn version_text(&self, id: &str) -> String {
        self.chosen_version(id).map(|r| format!("File: {}", r.file_name)).unwrap_or_default()
    }

    fn start_lookup(&mut self) {
        let Boot::Download(idx) = self.boot else { return };
        let e = self.entries[idx].clone();
        if e.is_microsoft() && self.ms.contains_key(&e.id) {
            self.image_text = "Official Microsoft image.".into();
            return;
        }
        if self.resolved.contains_key(&e.id) {
            self.image_text = self.version_text(&e.id);
            return;
        }
        self.image_text = "Looking for available versions…".into();
        let (tx, rx) = channel();
        let http = self.http.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let res = if e.is_microsoft() {
                let mut ms = Microsoft::new();
                Lookup::Microsoft(ms.languages(&e).map(|l| (ms, l)))
            } else {
                Lookup::Mirror(catalog::list_versions(&http, &e))
            };
            let _ = tx.send(res);
            ctx.request_repaint();
        });
        self.lookup_rx = Some((idx, rx));
    }

    fn poll_background(&mut self) {
        if let Some(rx) = &self.catalog_rx
            && let Ok(res) = rx.try_recv()
        {
            self.catalog_rx = None;
            match res {
                Ok(c) => self.catalog_pending = Some(c),
                Err(e) => self.log.push(format!("Online catalog unavailable ({e}): built-in catalog used.")),
            }
        }
        // Entries are referred to by position: swap only when nothing is using them.
        if self.catalog_pending.is_some() && !self.busy() && self.lookup_rx.is_none() {
            let c = self.catalog_pending.take().unwrap();
            self.apply_catalog(c);
        }

        if let Some(rx) = &self.disks_rx
            && let Ok(res) = rx.try_recv()
        {
            self.disks_rx = None;
            match res {
                Ok(d) => self.disks = d,
                Err(e) => {
                    self.disks.clear();
                    self.log.push(e);
                }
            }
            let visible: Vec<u32> = self.visible_disks().iter().map(|d| d.number).collect();
            if !self.disk_sel.is_some_and(|n| visible.contains(&n)) {
                self.disk_sel = visible.first().copied();
            }
        }

        if let Some(rx) = &self.analyze_rx
            && let Ok((path, res)) = rx.try_recv()
        {
            self.analyze_rx = None;
            if self.image_path.as_deref() == Some(path.as_path()) {
                match res {
                    Ok(info) => {
                        self.image_text = info.summary();
                        self.log.push(format!("Image: {}", info.summary()));
                        if let Some(f) = &info.big_file {
                            self.log.push(format!("File larger than 4 GB ({f}): NTFS required in ISO mode."));
                        }
                        self.image_info = Some(info);
                        self.apply_defaults();
                    }
                    Err(e) => {
                        self.image_text = format!("Error: {e}");
                        self.log.push(format!("Analysis failed: {e}"));
                    }
                }
            }
        }

        if let Some((idx, rx)) = &self.lookup_rx {
            let idx = *idx;
            if let Ok(res) = rx.try_recv() {
                self.lookup_rx = None;
                let id = self.entries[idx].id.clone();
                let current = self.boot == Boot::Download(idx);
                match res {
                    Lookup::Mirror(Ok(list)) => {
                        self.log.push(format!(
                            "{}: {} version(s) — {}",
                            self.entries[idx].name,
                            list.len(),
                            list.iter().map(|r| r.version_label.as_str()).collect::<Vec<_>>().join(", ")
                        ));
                        self.ver_idx.insert(id.clone(), recommended(&list));
                        self.resolved.insert(id.clone(), list);
                        if current {
                            self.image_text = self.version_text(&id);
                        }
                    }
                    Lookup::Microsoft(Ok((ms, langs))) => {
                        if current {
                            self.image_text = "Official Microsoft image.".into();
                            self.lang_idx = langs.iter().position(|l| l.name == "French").unwrap_or(0);
                        }
                        self.ms.insert(id, (Arc::new(Mutex::new(ms)), langs));
                    }
                    Lookup::Mirror(Err(e)) | Lookup::Microsoft(Err(e)) => {
                        if current {
                            self.image_text = format!("Error: {e}");
                        }
                    }
                }
                if !current {
                    self.start_lookup();
                }
            }
        }

        self.poll_job();
    }

    fn poll_job(&mut self) {
        let Some(job) = &self.job else { return };
        while let Ok(m) = job.msgs.try_recv() {
            match m {
                Msg::Log(s) => self.log.push(s),
                Msg::Progress { stage, fraction, detail } => {
                    self.progress = fraction;
                    self.status = format!("{stage} — {detail}");
                }
            }
        }
        if let Some(t) = self.started {
            self.elapsed = t.elapsed();
        }
        let res = match job.done.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("The job stopped unexpectedly.".into()),
        };
        let job = self.job.take().unwrap();
        while let Ok(m) = job.msgs.try_recv() {
            if let Msg::Log(s) = m {
                self.log.push(s);
            }
        }
        self.started = None;

        match (job.kind, res) {
            (_, Err(e)) if e == CANCELLED => {
                self.status = "CANCELLED".into();
                self.log.push("Operation cancelled. If writing had started, the drive is incomplete: run the operation again.".into());
            }
            (_, Err(e)) => {
                self.status = "ERROR".into();
                self.log.push(format!("ERROR: {e}"));
                MessageDialog::new().set_title("BootForge — error").set_description(&e).set_level(MessageLevel::Error).show();
            }
            (JobKind::Hash, Ok(text)) => {
                self.status = "READY".into();
                self.progress = 0.0;
                self.log.push(text.clone());
                self.hash_text = Some(text);
            }
            (JobKind::DownloadOnly, Ok(path)) => {
                self.status = "ISO DOWNLOADED".into();
                self.progress = 1.0;
                // Like Rufus's download: the downloaded image becomes the selected image.
                self.select_image(PathBuf::from(path));
            }
            (JobKind::Write, Ok(msg)) => {
                self.status = "READY — DONE".into();
                self.progress = 1.0;
                self.log.push(msg.clone());
                MessageDialog::new().set_title("BootForge").set_description(&msg).set_level(MessageLevel::Info).show();
            }
        }
        if !self.disks.is_empty() || self.disks_rx.is_none() {
            self.refresh_disks();
        }
    }

    // --- launch ------------------------------------------------------------------

    fn source(&self) -> Result<Source, String> {
        match self.boot {
            Boot::NonBootable => Ok(Source::None),
            Boot::Image => {
                let p = self.image_path.clone().ok_or("Click \"SELECT\" to choose a disk or ISO image.")?;
                if self.image_info.is_none() {
                    return Err("The image is still being analyzed.".into());
                }
                Ok(Source::Local(p))
            }
            Boot::Download(i) => {
                let e = &self.entries[i];
                if e.is_microsoft() {
                    let (ms, langs) = self.ms.get(&e.id).ok_or("The language list has not been loaded from Microsoft yet.")?;
                    let lang = langs.get(self.lang_idx).cloned().ok_or("Choose a language.")?;
                    Ok(Source::Microsoft(ms.clone(), lang, Box::new(e.clone())))
                } else {
                    let r = self.chosen_version(&e.id).cloned().ok_or("The available versions have not been found yet.")?;
                    Ok(Source::Mirror(r))
                }
            }
        }
    }

    fn spawn_job(&mut self, kind: JobKind, work: impl FnOnce(&Reporter) -> Result<String, String> + Send + 'static) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (mtx, mrx) = channel();
        let (dtx, drx) = channel();
        let ctx = self.ctx.clone();
        let rep = Reporter::new(mtx, cancel.clone(), Arc::new(move || ctx.request_repaint()));
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let res = work(&rep);
            let _ = dtx.send(res);
            ctx.request_repaint();
        });
        self.progress = 0.0;
        self.status = "IN PROGRESS…".into();
        self.started = Some(Instant::now());
        self.elapsed = Duration::ZERO;
        self.job = Some(Job { kind, cancel, msgs: mrx, done: drx });
    }

    /// START button: checks, Windows dialog if needed, confirmation.
    fn on_start(&mut self) {
        if self.selected_disk().is_none() {
            return warn("No device selected. Plug in a USB drive.");
        }
        if let Err(e) = self.source() {
            return warn(&e);
        }
        if self.kind() == Kind::Windows && self.image_info.as_ref().is_none_or(|i| i.arch != Arch::Other) {
            let account = std::env::var("USERNAME").unwrap_or_default();
            self.win_dialog = Some(WinDialog { opts: WinOptions::default(), use_account: false, account });
            return;
        }
        self.confirm_and_write(None);
    }

    fn confirm_and_write(&mut self, win: Option<WinOptions>) {
        let Some(disk) = self.selected_disk() else { return };
        let ok = MessageDialog::new()
            .set_title("BootForge")
            .set_description(format!(
                "WARNING: ALL DATA on the device\n\n{}\n\nwill be DESTROYED.\n\nContinue?",
                disk.label()
            ))
            .set_level(MessageLevel::Warning)
            .set_buttons(MessageButtons::OkCancel)
            .show();
        if ok != MessageDialogResult::Ok {
            return;
        }
        let source = match self.source() {
            Ok(s) => s,
            Err(e) => return warn(&e),
        };

        let kind = self.kind();
        let dd = self.dd();
        let fopts = FormatOpts {
            scheme: self.scheme,
            fs: self.fs,
            cluster: self.cluster,
            label: self.label.clone(),
            quick: self.quick,
            uefi_ntfs: None,
        };
        let uefi_ntfs = self.needs_uefi_ntfs();
        let ext_label = self.ext_label;
        let passes = if self.bad_blocks { self.passes } else { 0 };
        let keep = self.keep_iso;
        let arch = self.image_info.as_ref().map(|i| i.arch).unwrap_or(Arch::X64);
        let http = self.http.clone();
        let dir = self.download_dir.clone();
        self.log.push(format!(
            "Starting: {} → {}",
            match kind {
                Kind::NonBootable => "non bootable".to_string(),
                _ if dd => "DD mode".to_string(),
                _ => format!("ISO mode, {} {}", if self.scheme == Scheme::Gpt { "GPT" } else { "MBR" }, self.fs.name()),
            },
            disk.label()
        ));

        self.spawn_job(JobKind::Write, move |rep| {
            // Never erase the drive that holds the image (or the download folder).
            let on_target = match &source {
                Source::Local(p) => usb::is_on_disk(p, &disk),
                Source::None => false,
                _ => usb::is_on_disk(&dir, &disk),
            };
            if on_target {
                return Err("The image (or the download folder) is on the USB drive that would be erased. \
                            Move it to another drive first."
                    .into());
            }
            // `_lock`: the image stays locked (no change possible) until the end of the write.
            let (iso, downloaded, _lock, checksum) = match source {
                Source::None => (None, false, None, None),
                Source::Local(p) => {
                    let l = net::lock(&p)?;
                    (Some(p), false, Some(l), None)
                }
                other => {
                    let (p, l, sum) = fetch_source(&http, other, &dir, rep)?;
                    (Some(p), true, Some(l), sum)
                }
            };
            rep.check()?;
            let mut fopts = fopts;
            if uefi_ntfs {
                fopts.uefi_ntfs = Some(usb::fetch_uefi_ntfs(&http, &dir, rep)?);
            }
            let unattend = match (&iso, kind, dd) {
                (Some(_), k, false) if k != Kind::NonBootable => win.as_ref().and_then(|o| {
                    let regional = if o.same_regional_settings {
                        unattend::current_regional().map_err(|e| rep.log(e)).ok()
                    } else {
                        None
                    };
                    unattend::build(o, arch, regional.as_ref())
                }),
                _ => None,
            };
            let job = usb::WriteJob {
                disk,
                iso: if kind == Kind::NonBootable { None } else { iso.clone() },
                dd,
                format: fopts,
                unattend,
                extended_label: ext_label,
                passes,
                checksum: checksum.filter(|c| c.len() == 64 || c.len() == 128),
            };
            usb::run_write_elevated(&job, rep)?;
            if downloaded && !keep && !dd && let Some(iso) = &iso {
                drop(_lock);
                let _ = std::fs::remove_file(iso);
                rep.log("ISO deleted.");
            }
            Ok("Done! The USB drive is ready, you can remove it.".into())
        });
    }

    fn on_download_only(&mut self) {
        let source = match self.source() {
            Ok(s @ (Source::Mirror(..) | Source::Microsoft(..))) => s,
            Ok(_) => return warn("First choose an OS to download in \"Boot selection\"."),
            Err(e) => return warn(&e),
        };
        let http = self.http.clone();
        let dir = self.download_dir.clone();
        self.spawn_job(JobKind::DownloadOnly, move |rep| Ok(fetch_source(&http, source, &dir, rep)?.0.display().to_string()));
    }

    fn on_hash(&mut self) {
        let Some(p) = self.image_path.clone().filter(|_| self.boot == Boot::Image) else {
            return warn("Select an image first.");
        };
        self.spawn_job(JobKind::Hash, move |rep| image::hashes(&p, rep));
    }

    // --- UI ---------------------------------------------------------------------

    fn draw_main(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy();
        let kind = self.kind();
        let dd = self.dd();
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.spacing_mut().combo_width = ui.available_width();

        // ===== Drive properties =====
        section(ui, "Drive Properties");
        ui.add_enabled_ui(!busy, |ui| {
            ui.label("Device");
            let disks: Vec<UsbDisk> = self.visible_disks().into_iter().cloned().collect();
            let current = self.selected_disk().map(|d| d.label()).unwrap_or_else(|| {
                if self.disks_rx.is_some() { "Searching…".into() } else { String::new() }
            });
            let before = self.disk_sel;
            egui::ComboBox::from_id_salt("disk").width(ui.available_width()).truncate().selected_text(current).show_ui(ui, |ui| {
                for d in &disks {
                    ui.selectable_value(&mut self.disk_sel, Some(d.number), d.label());
                }
            });
            if before != self.disk_sel && kind == Kind::NonBootable {
                self.apply_defaults();
            }

            ui.label("Boot selection");
            // Right to left: buttons first, the list takes the remaining space
            // (otherwise the row overflows and the whole scroll area widens).
            let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
            ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("…", |ui| {
                    let dl = matches!(self.boot, Boot::Download(_));
                    if ui.add_enabled(dl, egui::Button::new("Download ISO only")).clicked() {
                        ui.close();
                        self.on_download_only();
                    }
                    if ui.button("Open ISO folder").clicked() {
                        ui.close();
                        let _ = std::fs::create_dir_all(&self.download_dir);
                        open_folder(&self.download_dir);
                    }
                })
                .response
                .on_hover_text("More actions");
                if ui.button("SELECT").on_hover_text("Choose a disk or ISO image").clicked()
                    && let Some(p) = rfd::FileDialog::new()
                        .add_filter("Disk images", &["iso", "img", "raw", "bin"])
                        .add_filter("All files", &["*"])
                        .pick_file()
                {
                    self.select_image(p);
                    self.apply_defaults();
                }
                let can_hash = self.boot == Boot::Image && self.image_path.is_some();
                if ui
                    .add_enabled(can_hash, egui::Button::new("✔"))
                    .on_hover_text("Compute the image checksums (MD5, SHA-1, SHA-256, SHA-512)")
                    .clicked()
                {
                    self.on_hash();
                }

                let boot_text = match self.boot {
                    Boot::Image => match &self.image_path {
                        Some(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        None => "Disk or ISO image (Please select)".into(),
                    },
                    Boot::NonBootable => "Non bootable".into(),
                    Boot::Download(i) => format!("Download: {}", self.entries[i].name),
                };
                let before = self.boot;
                egui::ComboBox::from_id_salt("boot")
                    .width(ui.available_width())
                    .height(520.0)
                    .truncate()
                    .selected_text(boot_text)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.boot, Boot::Image, "Disk or ISO image (Please select)");
                        ui.selectable_value(&mut self.boot, Boot::NonBootable, "Non bootable");
                        let mut category = "";
                        for (i, e) in self.entries.iter().enumerate() {
                            if e.category != category {
                                category = &e.category;
                                ui.add_space(4.0);
                                ui.label(egui::RichText::new(format!("Download — {category}")).weak().small());
                            }
                            ui.selectable_value(&mut self.boot, Boot::Download(i), format!("   {}", e.name));
                        }
                    });
                if before != self.boot {
                    match self.boot {
                        Boot::Download(_) => self.start_lookup(),
                        Boot::Image => {
                            self.image_text = self.image_info.as_ref().map(|i| i.summary()).unwrap_or_default();
                        }
                        Boot::NonBootable => self.image_text.clear(),
                    }
                    self.apply_defaults();
                }
            });

            // Language (Windows) and version found
            if let Boot::Download(i) = self.boot {
                let e = &self.entries[i];
                if let Some((_, langs)) = self.ms.get(&e.id).filter(|_| e.is_microsoft()) {
                    let langs = langs.clone();
                    ui.horizontal(|ui| {
                        ui.label("Language");
                        let text = langs.get(self.lang_idx).map(|l| l.display.clone()).unwrap_or_default();
                        egui::ComboBox::from_id_salt("lang").width(ui.available_width()).height(400.0).selected_text(text).show_ui(
                            ui,
                            |ui| {
                                for (i, l) in langs.iter().enumerate() {
                                    ui.selectable_value(&mut self.lang_idx, i, &l.display);
                                }
                            },
                        );
                    });
                }
            }
            if let Boot::Download(i) = self.boot
                && let Some(list) = self.resolved.get(&self.entries[i].id).filter(|_| !self.entries[i].is_microsoft())
            {
                let id = self.entries[i].id.clone();
                let labels: Vec<String> = list.iter().map(|r| r.version_label.clone()).collect();
                let rec = recommended(list);
                let mut sel = self.ver_idx.get(&id).copied().unwrap_or(0).min(labels.len() - 1);
                let before = sel;
                ui.horizontal(|ui| {
                    ui.label("Version");
                    egui::ComboBox::from_id_salt("version")
                        .width(ui.available_width())
                        .height(400.0)
                        .truncate()
                        .selected_text(labels[sel].clone())
                        .show_ui(ui, |ui| {
                            for (k, l) in labels.iter().enumerate() {
                                let text = match (k == 0, k == rec) {
                                    (true, true) => format!("{l}   (latest, recommended)"),
                                    (true, false) => format!("{l}   (latest)"),
                                    (false, true) => format!("{l}   (recommended)"),
                                    _ => l.clone(),
                                };
                                ui.selectable_value(&mut sel, k, text);
                            }
                        });
                });
                if sel != before {
                    self.ver_idx.insert(id.clone(), sel);
                    self.image_text = self.version_text(&id);
                }
            }
            if !self.image_text.is_empty() {
                ui.label(egui::RichText::new(&self.image_text).weak().small());
            }
            if matches!(self.boot, Boot::Download(_)) {
                ui.checkbox(&mut self.keep_iso, "Keep the downloaded ISO (reused next time)");
            }

            if kind == Kind::Hybrid {
                ui.label("Image write mode");
                egui::ComboBox::from_id_salt("mode").truncate()
                    .width(ui.available_width())
                    .selected_text(mode_label(self.write_mode))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.write_mode, WriteMode::Dd, mode_label(WriteMode::Dd));
                        ui.selectable_value(&mut self.write_mode, WriteMode::Iso, mode_label(WriteMode::Iso));
                    });
            }

            ui.columns(2, |c| {
                c[0].label("Partition scheme");
                c[0].add_enabled_ui(!dd, |ui| {
                    egui::ComboBox::from_id_salt("scheme")
                        .width(ui.available_width())
                        .selected_text(if dd { "—" } else { scheme_label(self.scheme) })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.scheme, Scheme::Mbr, scheme_label(Scheme::Mbr));
                            ui.selectable_value(&mut self.scheme, Scheme::Gpt, scheme_label(Scheme::Gpt));
                        });
                });
                c[1].label("Target system");
                let target = self.target_system();
                c[1].add_enabled_ui(false, |ui| {
                    egui::ComboBox::from_id_salt("target").width(ui.available_width()).selected_text(target).show_ui(ui, |_| {});
                });
            });

            egui::CollapsingHeader::new("Show advanced drive properties").id_salt("adv_drive").show(ui, |ui| {
                if ui.checkbox(&mut self.list_hdd, "List USB Hard Drives").changed() {
                    let visible: Vec<u32> = self.visible_disks().iter().map(|d| d.number).collect();
                    if !self.disk_sel.is_some_and(|n| visible.contains(&n)) {
                        self.disk_sel = visible.first().copied();
                    }
                }
            });
        });

        ui.add_space(6.0);

        // ===== Format options =====
        section(ui, "Format Options");
        ui.add_enabled_ui(!busy, |ui| {
            ui.label("Volume label");
            ui.add_enabled(
                !dd,
                egui::TextEdit::singleline(&mut self.label)
                    .desired_width(f32::INFINITY)
                    .hint_text(if matches!(self.boot, Boot::Download(_)) { "(the ISO's volume label)" } else { "" }),
            );

            // The file system depends on the image (FAT32, or NTFS for a file over 4 GB):
            // locked until an image is selected, and in DD mode (the image is copied as is).
            let no_image = kind == Kind::NoImage;
            let locked = dd || no_image;
            let why = if no_image { "Set by the image: select an image first." } else { "DD mode: the image is copied as is." };
            ui.columns(2, |c| {
                c[0].label("File system");
                let allowed = self.allowed_fs();
                if !allowed.contains(&self.fs) {
                    self.fs = allowed[0];
                }
                c[0].add_enabled_ui(!locked, |ui| {
                    egui::ComboBox::from_id_salt("fs")
                        .width(ui.available_width())
                        .selected_text(if locked { "—".to_string() } else { fs_label(self.fs, kind) })
                        .show_ui(ui, |ui| {
                            for &f in allowed {
                                ui.selectable_value(&mut self.fs, f, fs_label(f, kind));
                            }
                        })
                        .response
                        .on_disabled_hover_text(why);
                });
                c[1].label("Cluster size");
                c[1].add_enabled_ui(!locked, |ui| {
                    egui::ComboBox::from_id_salt("cluster")
                        .width(ui.available_width())
                        .selected_text(if locked { "—" } else { cluster_label(self.cluster) })
                        .show_ui(ui, |ui| {
                            for c in [0u32, 4096, 8192, 16384, 32768, 65536] {
                                ui.selectable_value(&mut self.cluster, c, cluster_label(c));
                            }
                        })
                        .response
                        .on_disabled_hover_text(why);
                });
            });
            if self.needs_uefi_ntfs() {
                ui.label(
                    egui::RichText::new("NTFS: a small UEFI:NTFS partition will be added to boot in UEFI mode.")
                        .weak()
                        .small(),
                );
            }

            egui::CollapsingHeader::new("Show advanced format options").id_salt("adv_fmt").show(ui, |ui| {
                ui.add_enabled(!dd, egui::Checkbox::new(&mut self.quick, "Quick format"));
                ui.add_enabled(!dd, egui::Checkbox::new(&mut self.ext_label, "Create extended label and icon files"));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.bad_blocks, "Check device for bad blocks");
                    ui.add_enabled_ui(self.bad_blocks, |ui| {
                        egui::ComboBox::from_id_salt("passes")
                            .width(90.0)
                            .selected_text(passes_label(self.passes))
                            .show_ui(ui, |ui| {
                                for p in 1..=4 {
                                    ui.selectable_value(&mut self.passes, p, passes_label(p));
                                }
                            });
                    });
                });
            });
        });

        ui.add_space(6.0);

        // ===== Status =====
        section(ui, "Status");
        let text = if self.status.is_empty() { "READY".to_string() } else { self.status.clone() };
        theme::status_bar(ui, self.progress, &text, busy);
    }

    fn draw_buttons(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy();
        ui.horizontal(|ui| {
            if ui.button("About").clicked() {
                self.show_about = !self.show_about;
            }
            if ui.button("Log").on_hover_text("Show the log").clicked() {
                self.show_log = !self.show_log;
            }
            let themes = theme::ThemeId::available();
            if themes.len() > 1 {
                ui.menu_button("Theme", |ui| {
                    for t in themes {
                        if ui.selectable_label(self.themes.current == t, t.name()).clicked() {
                            let ctx = ui.ctx().clone();
                            self.themes.set(&ctx, t);
                            t.save();
                            ui.close();
                        }
                    }
                });
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let big = |t: &str| egui::Button::new(egui::RichText::new(t).strong()).min_size(egui::vec2(96.0, 28.0));
                if busy {
                    if ui.add(big("CANCEL")).clicked()
                        && let Some(j) = &self.job
                    {
                        j.cancel.store(true, Ordering::Relaxed);
                        self.status = "Cancelling…".into();
                    }
                } else if ui.add(big("CLOSE")).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if ui.add_enabled(!busy, big("START")).clicked() {
                    self.on_start();
                }
            });
        });
    }

    fn draw_windows(&mut self, ctx: &egui::Context) {
        // First launch: theme choice
        if self.ask_theme {
            let modal = egui::Modal::new(egui::Id::unique("first_theme")).show(ctx, |ui| {
                ui.heading("Choose a theme");
                ui.add_space(2.0);
                ui.label("Click a theme to try it. You can change it later with the Theme button at the bottom left.");
                ui.add_space(10.0);
                self.themes.picker(ui);
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.button("  OK  ").clicked()).inner
            });
            // OK, Escape or a click outside: keep the theme shown and don't ask again.
            if modal.inner || modal.should_close() {
                self.themes.current.save();
                self.ask_theme = false;
            }
        }

        // Log
        let mut open = self.show_log;
        egui::Window::new("Log").open(&mut open).default_size([560.0, 360.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Copy").clicked() {
                    ctx.copy_text(self.log.join("\n"));
                }
                if ui.button("Clear").clicked() {
                    self.log.clear();
                }
            });
            ui.separator();
            egui::ScrollArea::both().stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
                for l in &self.log {
                    ui.label(egui::RichText::new(l).monospace().size(11.5));
                }
            });
        });
        self.show_log = open;

        // About
        let mut open = self.show_about;
        egui::Window::new("About BootForge").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.heading(format!("BootForge {VERSION}"));
            ui.label("Creates bootable USB drives, like Rufus, by downloading the chosen OS from its official source.");
            ui.add_space(6.0);
            ui.label("• Versions found live on the official mirrors, checksum verified (SHA-256 or SHA-512).");
            ui.label("• Windows ISOs: Microsoft's download API. Method and identifiers from Fido © Pete Batard (Rufus).");
            ui.label("• UEFI:NTFS © Pete Batard (GPLv2), downloaded from the Rufus repository when needed.");
            ui.add_space(6.0);
            ui.label(format!("ISO folder: {}", self.download_dir.display()));
        });
        self.show_about = open;

        // Checksums
        if let Some(text) = self.hash_text.clone() {
            let mut open = true;
            egui::Window::new("Image checksums").open(&mut open).default_width(620.0).show(ctx, |ui| {
                ui.add(egui::TextEdit::multiline(&mut text.as_str()).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
                if ui.button("Copy").clicked() {
                    ctx.copy_text(text.clone());
                }
            });
            if !open {
                self.hash_text = None;
            }
        }

        // Customize Windows installation
        let mut decision = None;
        if let Some(d) = &mut self.win_dialog {
            let modal = egui::Modal::new(egui::Id::unique("windows_options")).show(ctx, |ui| {
                ui.set_width(440.0);
                ui.heading("Customize Windows installation?");
                ui.add_space(6.0);
                ui.checkbox(&mut d.opts.bypass_hardware, "Remove requirement for 4GB+ RAM, Secure Boot and TPM 2.0");
                ui.checkbox(&mut d.opts.bypass_online_account, "Remove requirement for an online Microsoft account");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut d.use_account, "Create a local account with username:");
                    ui.add_enabled(d.use_account, egui::TextEdit::singleline(&mut d.account).desired_width(140.0));
                });
                ui.checkbox(&mut d.opts.same_regional_settings, "Set regional options to the same values as this user's");
                ui.checkbox(&mut d.opts.disable_data_collection, "Disable data collection (skip privacy questions)");
                ui.checkbox(&mut d.opts.disable_bitlocker, "Disable BitLocker automatic device encryption");

                ui.add_space(8.0);
                ui.label(egui::RichText::new("Remove bloatware").strong());
                ui.separator();
                let list = |apps: &[&str]| apps.join("\n");
                ui.checkbox(&mut d.opts.remove_bloatware, "Remove preinstalled apps (Clipchamp, News, Solitaire, Teams…)")
                    .on_hover_text(format!(
                        "Removed for every user (Store, Photos, Calculator, Notepad, Paint, Terminal and Media Player are kept):\n\n{}",
                        list(unattend::BLOATWARE)
                    ));
                ui.checkbox(&mut d.opts.remove_xbox, "Also remove the Xbox apps and Game Bar")
                    .on_hover_text(list(unattend::XBOX));
                ui.checkbox(&mut d.opts.disable_ads, "Disable ads, tips, suggestions and auto-installed apps")
                    .on_hover_text("Start menu recommendations, lock screen tips, \"suggested\" apps silently installed \
                                    (Candy Crush, Spotify…), advertising ID, OneDrive ads in Explorer.");
                ui.checkbox(&mut d.opts.disable_copilot, "Remove Copilot and turn off Recall");
                ui.checkbox(&mut d.opts.disable_web_search, "Disable Bing web results in Start menu search");
                ui.checkbox(&mut d.opts.disable_widgets, "Remove Widgets (news and weather on the taskbar)");
                ui.checkbox(&mut d.opts.no_onedrive, "Don't install OneDrive");
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "These settings only apply to installations started from this drive. \
                         The local account is created without a password; Windows will ask for one at first sign-in.",
                    )
                    .weak()
                    .small(),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("  OK  ").clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
            if modal.should_close() && decision.is_none() {
                decision = Some(false);
            }
        }
        if let Some(ok) = decision {
            let d = self.win_dialog.take().unwrap();
            if ok {
                let mut o = d.opts;
                let name = unattend::clean_account_name(&d.account);
                o.local_account = (d.use_account && !name.is_empty()).then_some(name);
                self.confirm_and_write(o.any().then_some(o));
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.themes.paint_background(ui.ctx(), ui.max_rect());
        self.poll_background();
        if self.busy() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }

        let count = self.visible_disks().len();
        let elapsed = fmt_duration(self.elapsed.as_secs_f64());
        egui::Panel::bottom("statusbar").resizable(false).exact_size(24.0).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let text = match count {
                    0 if self.disks_rx.is_some() => "Searching for devices…".to_string(),
                    0 => "No devices found".to_string(),
                    1 => "1 device found".to_string(),
                    n => format!("{n} devices found"),
                };
                ui.label(egui::RichText::new(text).small());
                if ui.small_button("Refresh").clicked() && !self.busy() {
                    self.refresh_disks();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(elapsed).small().monospace());
                });
            });
        });
        egui::Panel::bottom("buttons").resizable(false).exact_size(46.0).show(ui, |ui| {
            ui.add_space(8.0);
            self.draw_buttons(ui);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.draw_main(ui));
        });

        let ctx = ui.ctx().clone();
        self.draw_windows(&ctx);
    }
}

/// Downloads (or reuses) the ISO of a download source; returns its path and the file, locked.
/// The user's Downloads folder.
fn downloads_folder() -> PathBuf {
    #[cfg(windows)]
    return std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Downloads");
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        // XDG_DOWNLOAD_DIR from ~/.config/user-dirs.dirs (translated name, e.g. ~/Téléchargements).
        let configured = std::fs::read_to_string(home.join(".config").join("user-dirs.dirs")).ok().and_then(|t| {
            t.lines().find_map(|l| {
                let v = l.trim().strip_prefix("XDG_DOWNLOAD_DIR=")?.trim_matches('"');
                let p = match v.strip_prefix("$HOME/") {
                    Some(rest) => home.join(rest),
                    None => PathBuf::from(v),
                };
                (p.is_absolute() && p != home).then_some(p)
            })
        });
        configured.unwrap_or_else(|| home.join("Downloads"))
    }
}

/// Shows a folder in the file manager.
fn open_folder(dir: &Path) {
    #[cfg(windows)]
    let tool = shell::system_tool("explorer.exe");
    #[cfg(not(windows))]
    let tool = shell::system_tool("xdg-open");
    let _ = std::process::Command::new(tool).arg(dir).spawn();
}

/// Also returns the published checksum, when there is one.
fn fetch_source(http: &Client, source: Source, dir: &Path, rep: &Reporter) -> Result<(PathBuf, std::fs::File, Option<String>), String> {
    let r = match source {
        Source::Mirror(r) => r,
        Source::Microsoft(ms, lang, entry) => {
            rep.log("Requesting the download link from Microsoft…");
            let first = ms.lock().unwrap().download_link(&entry, &lang);
            first.or_else(|err| {
                if err.contains("715-123130") {
                    return Err(err); // IP block: retrying right away would make it worse
                }
                // The Microsoft session may have expired: create a new one.
                let mut fresh = Microsoft::new();
                let langs = fresh.languages(&entry)?;
                let l = langs.iter().find(|l| l.name == lang.name).ok_or("Language not found.")?;
                let link = fresh.download_link(&entry, l);
                *ms.lock().unwrap() = fresh;
                link
            })?
        }
        Source::Local(p) => {
            let l = net::lock(&p)?;
            return Ok((p, l, None));
        }
        Source::None => return Err("No image to download.".into()),
    };
    rep.log(format!("File: {}", r.file_name));
    rep.log(format!("Source: {}", r.url.split('?').next().unwrap_or(&r.url)));
    std::fs::create_dir_all(dir).map_err(|e| format!("{} : {e}", dir.display()))?;
    let dest = dir.join(catalog::safe_file_name(&r.file_name)?);
    let locked = net::download(http, &r, &dest, rep)?;
    rep.log(format!("ISO ready: {}", dest.display()));
    Ok((dest, locked, r.checksum.clone()))
}

/// Default version: the newest long-term support (LTS) release if any, otherwise the newest.
fn recommended(list: &[ResolvedIso]) -> usize {
    list.iter().position(|r| r.version_label.contains("LTS")).unwrap_or(0)
}

/// Rufus-style section title: bold text followed by a horizontal line.
fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(2.0);
    let resp = ui.label(egui::RichText::new(title).size(19.0).strong());
    let y = resp.rect.center().y;
    let x0 = resp.rect.right() + 10.0;
    let x1 = ui.max_rect().right();
    if x1 > x0 {
        ui.painter().hline(x0..=x1, y, ui.visuals().widgets.noninteractive.bg_stroke);
    }
}

fn scheme_label(s: Scheme) -> &'static str {
    match s {
        Scheme::Gpt => "GPT",
        Scheme::Mbr => "MBR",
    }
}

fn mode_label(m: WriteMode) -> &'static str {
    match m {
        WriteMode::Dd => "DD mode — exact copy of the image (recommended)",
        WriteMode::Iso => "ISO mode — file copy (UEFI, reusable drive)",
    }
}

fn fs_label(f: Fs, kind: Kind) -> String {
    match (f, kind) {
        (Fs::Fat32, Kind::NonBootable | Kind::NoImage) => "FAT32".into(),
        (Fs::Fat32, _) => "FAT32 (recommended)".into(),
        (f, _) => f.name().into(),
    }
}

fn cluster_label(c: u32) -> &'static str {
    match c {
        0 => "Default",
        4096 => "4096 bytes",
        8192 => "8 KB",
        16384 => "16 KB",
        32768 => "32 KB",
        65536 => "64 KB",
        _ => "?",
    }
}

fn passes_label(p: usize) -> String {
    if p == 1 { "1 pass".into() } else { format!("{p} passes") }
}

fn warn(msg: &str) {
    MessageDialog::new().set_title("BootForge").set_description(msg).set_level(MessageLevel::Warning).show();
}

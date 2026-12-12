//! OS catalog and version resolution from the official mirrors.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;

use regex::Regex;
use reqwest::blocking::Client;
use serde::Deserialize;

/// Catalog built into the exe: used at startup, and when the online one is unavailable.
const DEFAULT_CATALOG: &str = include_str!("../catalog.json");

/// The catalog of the GitHub repository: editing it there updates every BootForge
/// (new versions, fixed links) without a new exe. Fetched at startup over HTTPS.
pub const ONLINE_URL: &str = "https://raw.githubusercontent.com/yoyo20113/BootForge/main/catalog.json";
const ONLINE_MAX: u64 = 1 << 20;

#[derive(Deserialize, Clone, Debug)]
pub struct Catalog {
    pub entries: Vec<Entry>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct VersionIndex {
    pub url: String,
    pub pattern: String,
}

/// Fixed version of an entry (e.g. Debian stable / oldstable): overrides dir, checksum or file.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Variant {
    pub label: String,
    pub dir: Option<String>,
    pub checksum: Option<String>,
    pub checksum_pattern: Option<String>,
    pub file: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub category: String,
    /// "mirror" (HTTP mirror + checksum file), "page" (link found on an official page)
    /// or "microsoft" (Microsoft API).
    #[serde(rename = "type", default = "default_type")]
    pub kind: String,
    /// "raw" (hybrid ISO: DD or ISO), "dd" (disk image, DD only) or "windows".
    #[serde(default = "default_mode")]
    pub write_mode: String,

    // --- "mirror" ---
    /// List of available versions; each version replaces {version} in dir and checksum.
    pub version_index: Option<VersionIndex>,
    #[serde(default)]
    pub variants: Vec<Variant>,
    #[serde(default)]
    pub dir: String,
    pub checksum: Option<String>,
    pub checksum_pattern: Option<String>,
    #[serde(default)]
    pub file: String,
    /// Name to download instead of the file found (a redirecting "latest" link).
    pub download_name: Option<String>,

    // --- "page" ---
    #[serde(default)]
    pub page: String,
    #[serde(default)]
    pub link: String,
    #[serde(default = "default_suffix")]
    pub checksum_suffix: String,

    // --- version display ---
    /// Maximum number of versions offered.
    #[serde(default = "default_max")]
    pub max_versions: usize,
    /// Regex whose first capture gives the version number from the file name.
    pub label_pattern: Option<String>,
    /// Tags added when the number matches the regex (e.g. "LTS").
    #[serde(default)]
    pub notes: Vec<(String, String)>,

    // --- "microsoft" ---
    #[serde(default)]
    pub edition_id: u32,
    #[serde(default = "default_arch")]
    pub arch_type: i64,
    #[serde(default)]
    pub referer: String,
}

fn default_type() -> String {
    "mirror".into()
}
fn default_mode() -> String {
    "raw".into()
}
fn default_arch() -> i64 {
    1
}
fn default_suffix() -> String {
    ".sha256".into()
}
fn default_max() -> usize {
    5
}

impl Entry {
    pub fn is_microsoft(&self) -> bool {
        self.kind.eq_ignore_ascii_case("microsoft")
    }
}

impl Catalog {
    /// The built-in catalog, or the one given with `--catalog <file>`.
    /// A catalog.json simply lying next to the exe is NOT used: in a Downloads folder,
    /// anyone could drop one there to point downloads at other files.
    pub fn load() -> (Catalog, String) {
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        if let Some(i) = args.iter().position(|a| a == "--catalog")
            && let Some(path) = args.get(i + 1).map(std::path::PathBuf::from)
        {
            match Self::from_file(&path) {
                Ok(c) => return (c, format!("Custom catalog (--catalog): {}", path.display())),
                Err(e) => {
                    let c = serde_json::from_str(DEFAULT_CATALOG).expect("invalid built-in catalog");
                    return (c, format!("{} unreadable ({e}), using the built-in catalog.", path.display()));
                }
            }
        }
        let c = serde_json::from_str(DEFAULT_CATALOG).expect("invalid built-in catalog");
        (c, "Built-in catalog.".into())
    }

    pub fn from_file(path: &Path) -> Result<Catalog, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    /// True when a catalog was given with `--catalog`: the online one is then not used.
    pub fn custom_requested() -> bool {
        std::env::args_os().any(|a| a == "--catalog")
    }

    /// Downloads the catalog of the GitHub repository (HTTPS, 1 MB at most) and checks it.
    pub fn fetch_online(http: &Client) -> Result<Catalog, String> {
        use std::io::Read;
        let resp = http
            .get(ONLINE_URL)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?;
        let mut text = String::new();
        resp.take(ONLINE_MAX + 1).read_to_string(&mut text).map_err(|e| e.to_string())?;
        if text.len() as u64 > ONLINE_MAX {
            return Err("too large".into());
        }
        let c: Catalog = serde_json::from_str(&text).map_err(|e| format!("unreadable ({e})"))?;
        c.check()?;
        Ok(c)
    }

    /// Basic checks of a catalog that does not come from the exe itself.
    pub fn check(&self) -> Result<(), String> {
        if self.entries.is_empty() {
            return Err("no entry".into());
        }
        let mut ids = std::collections::HashSet::new();
        for e in &self.entries {
            if !ids.insert(e.id.as_str()) {
                return Err(format!("entry \"{}\" listed twice", e.id));
            }
            let urls = [Some(&e.dir), Some(&e.page), e.version_index.as_ref().map(|v| &v.url)]
                .into_iter()
                .flatten()
                .chain(e.variants.iter().filter_map(|v| v.dir.as_ref()));
            for u in urls {
                if !u.is_empty() && !u.starts_with("https://") {
                    return Err(format!("entry \"{}\": not an HTTPS address: {u}", e.id));
                }
            }
        }
        Ok(())
    }
}

/// A downloadable version: URL, file name, expected checksum (SHA-256 or SHA-512).
#[derive(Clone, Debug)]
pub struct ResolvedIso {
    pub url: String,
    pub file_name: String,
    pub checksum: Option<String>,
    pub version_label: String,
}

/// A file name given by a server (checksum file, link), accepted only if it is a plain
/// name: no folder, no "..", no drive, no reserved name. Otherwise a tampered checksum file
/// could make BootForge write outside the download folder.
pub fn safe_file_name(name: &str) -> Result<String, String> {
    let stem = name.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    let ok = !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.ends_with(['.', ' '])
        && !reserved
        && name.chars().all(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
    if ok { Ok(name.to_string()) } else { Err(format!("Unsafe file name from the server, refused: {name:?}")) }
}

fn get_text(http: &Client, url: &str) -> Result<String, String> {
    let resp = http.get(url).send().map_err(|e| format!("{url}: {e}"))?;
    let resp = resp.error_for_status().map_err(|e| format!("{url}: {e}"))?;
    resp.text().map_err(|e| format!("{url}: {e}"))
}

fn regex(p: &str) -> Result<Regex, String> {
    Regex::new(p).map_err(|e| format!("regex \"{p}\": {e}"))
}

/// A folder to explore: a version from the index, a variant, or the single folder.
struct Source {
    dir: String,
    checksum: Option<String>,
    checksum_pattern: Option<String>,
    file: String,
    note: String,
    /// Several files in the same folder can be different versions (e.g. Proxmox).
    all_files: bool,
}

/// Lists the available versions of an entry, newest first.
/// Each version is checked (checksum file read); those that do not exist are dropped.
pub fn list_versions(http: &Client, e: &Entry) -> Result<Vec<ResolvedIso>, String> {
    let results: Vec<Result<Vec<ResolvedIso>, String>> = if e.kind.eq_ignore_ascii_case("page") {
        let page = get_text(http, &e.page)?;
        let rx = regex(&e.link)?;
        let mut links: Vec<String> = rx.find_iter(&page).map(|m| m.as_str().to_string()).collect();
        links.sort_by(|a, b| natural_cmp(b, a));
        links.dedup();
        links.truncate(e.max_versions + 2);
        parallel(&links, |link| resolve_link(http, e, link).map(|r| vec![r]))
    } else {
        let sources = sources(http, e)?;
        parallel(&sources, |s| resolve_source(http, e, s))
    };

    let mut out: Vec<ResolvedIso> = Vec::new();
    let mut errors = Vec::new();
    for r in results {
        match r {
            Ok(list) => {
                for iso in list {
                    if !out.iter().any(|o| o.url == iso.url) {
                        out.push(iso);
                    }
                }
            }
            Err(x) => errors.push(x),
        }
    }
    out.truncate(e.max_versions);
    if out.is_empty() {
        return Err(errors.into_iter().next().unwrap_or_else(|| "No version found.".into()));
    }
    Ok(out)
}

/// Runs `f` on each item in its own thread and returns the results in order.
fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    std::thread::scope(|sc| {
        let handles: Vec<_> = items.iter().map(|it| sc.spawn(|| f(it))).collect();
        handles.into_iter().map(|h| h.join().expect("resolution thread")).collect()
    })
}

fn sources(http: &Client, e: &Entry) -> Result<Vec<Source>, String> {
    let base = |dir: &str, note: &str, all_files: bool| Source {
        dir: dir.to_string(),
        checksum: e.checksum.clone(),
        checksum_pattern: e.checksum_pattern.clone(),
        file: e.file.clone(),
        note: note.to_string(),
        all_files,
    };
    if !e.variants.is_empty() {
        return Ok(e
            .variants
            .iter()
            .map(|v| Source {
                dir: v.dir.clone().unwrap_or_else(|| e.dir.clone()),
                checksum: v.checksum.clone().or_else(|| e.checksum.clone()),
                checksum_pattern: v.checksum_pattern.clone().or_else(|| e.checksum_pattern.clone()),
                file: v.file.clone().unwrap_or_else(|| e.file.clone()),
                note: v.label.clone(),
                all_files: false,
            })
            .collect());
    }
    let Some(vi) = &e.version_index else {
        return Ok(vec![base(&e.dir, "", true)]);
    };
    let index = get_text(http, &vi.url)?;
    let rx = regex(&vi.pattern)?;
    let mut versions: Vec<String> = rx.captures_iter(&index).filter_map(|c| c.get(1).map(|m| m.as_str().to_string())).collect();
    versions.sort_by(|a, b| natural_cmp(b, a));
    versions.dedup();
    if versions.is_empty() {
        return Err(format!("No version found on {}", vi.url));
    }
    // A few extra versions: those not yet published will be dropped.
    versions.truncate(e.max_versions + 2);
    Ok(versions
        .iter()
        .map(|v| {
            let mut s = base(&e.dir.replace("{version}", v), "", false);
            s.checksum = s.checksum.map(|c| c.replace("{version}", v));
            s
        })
        .collect())
}

fn resolve_source(http: &Client, e: &Entry, s: &Source) -> Result<Vec<ResolvedIso>, String> {
    let mut dir = s.dir.clone();
    if !dir.ends_with('/') {
        dir.push('/');
    }
    let checksum_name = if let Some(c) = s.checksum.as_deref().filter(|c| !c.is_empty()) {
        c.to_string()
    } else if let Some(p) = s.checksum_pattern.as_deref().filter(|p| !p.is_empty()) {
        let listing = get_text(http, &dir)?;
        regex(p)?
            .find_iter(&listing)
            .map(|m| m.as_str().to_string())
            .max_by(|a, b| natural_cmp(a, b))
            .ok_or_else(|| format!("Checksum file not found in {dir}"))?
    } else {
        return Err(format!("'{}': neither 'checksum' nor 'checksumPattern'", e.id));
    };

    let sums = parse_checksums(&get_text(http, &format!("{dir}{checksum_name}"))?);
    let file_rx = regex(&format!("^(?:{})$", s.file))?;
    let mut files: Vec<&String> = sums.keys().filter(|k| file_rx.is_match(k)).collect();
    files.sort_by(|a, b| natural_cmp(b, a));
    if files.is_empty() {
        return Err(format!("No ISO matching '{}' in {dir}{checksum_name}", s.file));
    }
    if !s.all_files {
        files.truncate(1);
    }
    files
        .into_iter()
        .map(|f| {
            let file_name = safe_file_name(f)?;
            let name = e.download_name.clone().unwrap_or_else(|| file_name.clone());
            Ok(ResolvedIso {
                url: format!("{dir}{name}"),
                file_name,
                checksum: sums.get(f).cloned(),
                version_label: version_label(e, f, &s.note)?,
            })
        })
        .collect()
}

fn resolve_link(http: &Client, e: &Entry, link: &str) -> Result<ResolvedIso, String> {
    let file = safe_file_name(link.rsplit('/').next().unwrap_or(link))?;
    let sums = parse_checksums(&get_text(http, &format!("{link}{}", e.checksum_suffix))?);
    let checksum = sums.get(&file).cloned().or_else(|| (sums.len() == 1).then(|| sums.values().next().cloned()).flatten());
    if checksum.is_none() {
        return Err(format!("Checksum of {file} not found."));
    }
    Ok(ResolvedIso { url: link.to_string(), checksum, version_label: version_label(e, &file, "")?, file_name: file })
}

/// "24.04.3 LTS", "13.8.0 (stable)"… from the file name.
fn version_label(e: &Entry, file: &str, note: &str) -> Result<String, String> {
    let default = r"[-_](\d+(?:\.\d+)*)(?:[-_.]|$)";
    let rx = regex(e.label_pattern.as_deref().unwrap_or(default))?;
    let mut label = rx
        .captures(file)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| file.to_string());
    for (pattern, text) in &e.notes {
        if regex(pattern)?.is_match(&label) {
            label = format!("{label} {text}");
        }
    }
    if !note.is_empty() {
        label = format!("{label} ({note})");
    }
    Ok(label)
}

/// Accepts the GNU format ("hash  file") and the BSD one ("SHA256 (file) = hash"),
/// in SHA-256 or SHA-512.
pub fn parse_checksums(text: &str) -> HashMap<String, String> {
    let gnu = Regex::new(r"(?m)^([a-fA-F0-9]{128}|[a-fA-F0-9]{64})\s+\*?(\S+)\s*$").unwrap();
    let bsd = Regex::new(r"(?m)^SHA(?:256|512) \((.+?)\) = ([a-fA-F0-9]{128}|[a-fA-F0-9]{64})\s*$").unwrap();
    let base = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
    let mut d = HashMap::new();
    for c in gnu.captures_iter(text) {
        d.insert(base(&c[2]), c[1].to_ascii_lowercase());
    }
    for c in bsd.captures_iter(text) {
        d.insert(base(&c[1]), c[2].to_ascii_lowercase());
    }
    d
}

/// "Natural" sort: "24.04.10" > "24.04.9", and "26.04.1-desktop" > "26.04-desktop"
/// (a "." continuing the version number ranks above the rest of the name).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ta = tokens(a);
    let tb = tokens(b);
    for (x, y) in ta.iter().zip(tb.iter()) {
        let dx = x.as_bytes()[0].is_ascii_digit();
        let dy = y.as_bytes()[0].is_ascii_digit();
        let c = match (dx, dy) {
            (true, true) => {
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            (false, false) => match (x.starts_with('.'), y.starts_with('.')) {
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ => x.cmp(y),
            },
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
        };
        if c != Ordering::Equal {
            return c;
        }
    }
    ta.len().cmp(&tb.len())
}

fn tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = s.as_bytes();
    for i in 1..=bytes.len() {
        if i == bytes.len() || bytes[i].is_ascii_digit() != bytes[i - 1].is_ascii_digit() {
            out.push(&s[start..i]);
            start = i;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_catalog_passes_its_checks() {
        let c: Catalog = serde_json::from_str(DEFAULT_CATALOG).unwrap();
        c.check().unwrap();
        let mut bad = c.clone();
        bad.entries[0].dir = "http://example.com/".into();
        assert!(bad.check().is_err());
        let mut twice = c.clone();
        twice.entries.push(c.entries[0].clone());
        assert!(twice.check().is_err());
    }

    /// Online: the catalog published on GitHub. `cargo test -- --ignored online_catalog`
    #[test]
    #[ignore]
    fn online_catalog() {
        let c = Catalog::fetch_online(&crate::net::client()).unwrap();
        println!("{} entries online", c.entries.len());
    }

    #[test]
    fn file_names_from_servers() {
        assert!(safe_file_name("ubuntu-26.04.1-desktop-amd64.iso").is_ok());
        assert!(safe_file_name("Win11_25H2_English_x64.iso").is_ok());
        for bad in ["../evil.iso", "..\\evil.iso", "C:evil.iso", "a/b.iso", "..", ".", "", "x.iso ", "NUL.iso", "com1.iso", "a\nb.iso", ".hidden"] {
            assert!(safe_file_name(bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural_cmp("ubuntu-26.04.1-desktop-amd64.iso", "ubuntu-26.04-desktop-amd64.iso"), Ordering::Greater);
        assert_eq!(natural_cmp("ubuntu-24.04.5.1-desktop-amd64.iso", "ubuntu-24.04.4-desktop-amd64.iso"), Ordering::Greater);
        assert_eq!(natural_cmp("22.10", "22.9"), Ordering::Greater);
        assert_eq!(natural_cmp("45", "9"), Ordering::Greater);
    }

    #[test]
    fn checksum_formats() {
        let d = parse_checksums(
            "abc\n0123456789abcdef0123456789abcdef0123456789abcdef0123456789ABCDEF *a.iso\n\
             SHA256 (b.iso) = 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
        );
        assert_eq!(d.len(), 2);
        assert!(d["a.iso"].ends_with("abcdef"));
        assert!(d.contains_key("b.iso"));
        let long = "ab".repeat(64);
        let d = parse_checksums(&format!("{long}  c.iso\nSHA512 (d.iso) = {long}\n"));
        assert_eq!(d["c.iso"].len(), 128);
        assert_eq!(d["d.iso"].len(), 128);
    }

    #[test]
    fn labels() {
        let mut e: Entry = serde_json::from_str(r#"{"id":"x","name":"x","category":"x","notes":[["^\\d[02468]\\.04","LTS"]]}"#).unwrap();
        assert_eq!(version_label(&e, "ubuntu-24.04.3-desktop-amd64.iso", "").unwrap(), "24.04.3 LTS");
        assert_eq!(version_label(&e, "ubuntu-25.10-desktop-amd64.iso", "").unwrap(), "25.10");
        assert_eq!(version_label(&e, "debian-13.8.0-amd64-netinst.iso", "stable").unwrap(), "13.8.0 (stable)");
        assert_eq!(version_label(&e, "proxmox-ve_9.3-1.iso", "").unwrap(), "9.3");
        assert_eq!(version_label(&e, "archlinux-2026.12.01-x86_64.iso", "").unwrap(), "2026.12.01");
        assert_eq!(version_label(&e, "Fedora-Workstation-Live-45-1.4.x86_64.iso", "").unwrap(), "45");
        e.label_pattern = Some(r"Snapshot(\d+)".into());
        assert_eq!(version_label(&e, "openSUSE-Tumbleweed-DVD-x86_64-Snapshot20261210-Media.iso", "").unwrap(), "20261210");
    }

    /// Queries the real servers: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn every_entry_resolves_online() {
        let http = crate::net::client();
        let c: Catalog = serde_json::from_str(DEFAULT_CATALOG).unwrap();
        let mut failures = vec![];
        for e in &c.entries {
            let res = if e.is_microsoft() {
                let mut ms = crate::net::Microsoft::new();
                ms.languages(e).and_then(|langs| {
                    let fr = langs.iter().find(|l| l.name == "French").unwrap_or(&langs[0]).clone();
                    ms.download_link(e, &fr).map(|r| format!("{} languages, {}", langs.len(), r.file_name))
                })
            } else {
                list_versions(&http, e).and_then(|list| {
                    let mut parts = vec![];
                    for r in &list {
                        let head = http.head(&r.url).send().map_err(|x| x.to_string())?;
                        if !head.status().is_success() {
                            return Err(format!("HTTP {} on {}", head.status(), r.url));
                        }
                        let mo = head.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).unwrap_or(0) >> 20;
                        let algo = match r.checksum.as_ref().map(|c| c.len()) { Some(64) => "sha256", Some(128) => "sha512", _ => "NO CHECKSUM" };
                        parts.push(format!("{} [{} MB, {algo}]", r.version_label, mo));
                        if r.checksum.is_none() {
                            return Err(format!("{} has no checksum", r.file_name));
                        }
                    }
                    Ok(parts.join(" | "))
                })
            };
            match res {
                Ok(s) => println!("OK  {:22} {s}", e.id),
                Err(x) => {
                    println!("ERR {:22} {x}", e.id);
                    failures.push(e.id.clone());
                }
            }
        }
        assert!(failures.is_empty(), "failures: {failures:?}");
    }

    #[test]
    fn builtin_catalog_parses() {
        let c: Catalog = serde_json::from_str(DEFAULT_CATALOG).unwrap();
        assert!(c.entries.len() >= 10);
    }
}

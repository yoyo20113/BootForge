//! Downloading (with resume and checksum) and the Microsoft download API.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{RANGE, REFERER};
use reqwest::redirect::Policy;
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};

use crate::catalog::{Entry, ResolvedIso};
use crate::report::{fmt_duration, fmt_size, Reporter, CANCELLED};

pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) BootForge/0.1";

/// Common settings of every HTTP client: HTTPS only (redirects to plain HTTP included,
/// so nothing can be swapped on the way) and TLS 1.2 or newer.
fn secure(b: reqwest::blocking::ClientBuilder) -> reqwest::blocking::ClientBuilder {
    b.user_agent(USER_AGENT).https_only(true).min_tls_version(reqwest::tls::Version::TLS_1_2)
}

pub fn client() -> Client {
    secure(Client::builder())
        .connect_timeout(Duration::from_secs(30))
        .timeout(None) // ISOs are several GB: no global timeout
        .build()
        .expect("HTTP client")
}

/// Opens a file so that, as long as the returned handle lives, no other program can change,
/// replace or delete it (reading and mounting stay possible). The image is locked BEFORE
/// its checksum is verified and stays locked until it is written: what is written is exactly
/// what was verified.
#[cfg(windows)]
pub fn lock(path: &Path) -> Result<File, String> {
    const FILE_SHARE_READ: u32 = 1;
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|e| format!("{} : {e} (is it open in another program?)", path.display()))
}

/// Linux has no such lock: the file is only kept open. (The write helper verifies the
/// checksum again while writing in DD mode.)
#[cfg(not(windows))]
pub fn lock(path: &Path) -> Result<File, String> {
    File::open(path).map_err(|e| format!("{} : {e}", path.display()))
}

/// Downloads to `dest` (resumable via a `.part` file), then verifies the checksum when known.
/// Reuses a file that is already present and valid. Returns the file, locked (see `lock`).
pub fn download(http: &Client, iso: &ResolvedIso, dest: &Path, r: &Reporter) -> Result<File, String> {
    if dest.exists() {
        let locked = lock(dest)?;
        match &iso.checksum {
            None => {
                r.log(format!("ISO already present: {}", dest.display()));
                r.log("Warning: no checksum is published for this file, it cannot be verified.");
                return Ok(locked);
            }
            Some(h) => {
                r.log(format!("ISO already present, verifying {}…", algo_name(h)));
                if verify(dest, h, r)? {
                    r.log(format!("{} OK, no download needed.", algo_name(h)));
                    return Ok(locked);
                }
                r.log(format!("{} mismatch, downloading again.", algo_name(h)));
                drop(locked);
                fs::remove_file(dest).map_err(|e| e.to_string())?;
            }
        }
    }

    let part = dest.with_extension(format!(
        "{}.part",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("iso")
    ));
    let mut existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);

    let mut req = http.get(&iso.url);
    if existing > 0 {
        req = req.header(RANGE, format!("bytes={existing}-"));
    }
    let resp = req.send().map_err(|e| format!("Download failed: {e}"))?;
    if existing > 0 {
        if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            r.log(format!("Resuming download at {}.", fmt_size(existing)));
        } else {
            existing = 0; // the server does not support resume: start over
        }
    }
    let mut resp = resp.error_for_status().map_err(|e| format!("Download failed: {e}"))?;
    let total = existing + resp.content_length().unwrap_or(0);

    {
        let mut out = OpenOptions::new()
            .create(true)
            .write(true)
            .append(existing > 0)
            .truncate(existing == 0)
            .open(&part)
            .map_err(|e| format!("{} : {e}", part.display()))?;
        let mut buf = vec![0u8; 1 << 20];
        let mut done = existing;
        let start = Instant::now();
        let (mut last_t, mut last_b, mut speed) = (0.0f64, done, 0.0f64);
        loop {
            if r.cancelled() {
                return Err(CANCELLED.into());
            }
            let n = resp.read(&mut buf).map_err(|e| format!("Connection interrupted: {e} (start again to resume)"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            done += n as u64;
            let t = start.elapsed().as_secs_f64();
            if t - last_t >= 1.0 {
                speed = (done - last_b) as f64 / (t - last_t);
                (last_t, last_b) = (t, done);
            }
            let frac = if total > 0 { done as f64 / total as f64 } else { 0.0 };
            r.progress("Downloading", frac, || {
                let eta = if speed > 0.0 && total > done { fmt_duration((total - done) as f64 / speed) } else { "--".into() };
                format!("{} / {} — {}/s — {eta} left", fmt_size(done), fmt_size(total), fmt_size(speed as u64))
            });
        }
        out.flush().map_err(|e| e.to_string())?;
    }

    fs::rename(&part, dest).map_err(|e| e.to_string())?;
    let locked = lock(dest)?;
    match &iso.checksum {
        Some(h) => {
            let algo = algo_name(h);
            r.log(format!("Verifying {algo}…"));
            if !verify(dest, h, r)? {
                drop(locked);
                let _ = fs::remove_file(dest);
                return Err(format!("The {algo} of the downloaded ISO does not match. File deleted, try again."));
            }
            r.log(format!("{algo} OK: {h}"));
        }
        None => r.log("Warning: no checksum is published for this file, it cannot be verified."),
    }
    Ok(locked)
}

/// SHA-256 (64 hex characters) or SHA-512 (128).
pub fn algo_name(hex: &str) -> &'static str {
    if hex.len() == 128 { "SHA-512" } else { "SHA-256" }
}

enum Hasher {
    S256(Sha256),
    S512(Sha512),
}

/// SHA-256 or SHA-512 (chosen from the expected value) computed as data goes by.
pub struct StreamHash {
    h: Hasher,
    expected: String,
}

impl StreamHash {
    pub fn new(expected: &str) -> Self {
        let h = if expected.len() == 128 { Hasher::S512(Sha512::new()) } else { Hasher::S256(Sha256::new()) };
        Self { h, expected: expected.to_ascii_lowercase() }
    }
    pub fn update(&mut self, data: &[u8]) {
        match &mut self.h {
            Hasher::S256(x) => x.update(data),
            Hasher::S512(x) => x.update(data),
        }
    }
    pub fn matches(self) -> bool {
        let got = match self.h {
            Hasher::S256(x) => hex::encode(x.finalize()),
            Hasher::S512(x) => hex::encode(x.finalize()),
        };
        got == self.expected
    }
}

pub fn verify(path: &Path, expected: &str, r: &Reporter) -> Result<bool, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let total = f.metadata().map(|m| m.len()).unwrap_or(0).max(1);
    let algo = algo_name(expected);
    let mut h = if expected.len() == 128 { Hasher::S512(Sha512::new()) } else { Hasher::S256(Sha256::new()) };
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        r.check()?;
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        match &mut h {
            Hasher::S256(x) => x.update(&buf[..n]),
            Hasher::S512(x) => x.update(&buf[..n]),
        }
        done += n as u64;
        r.progress(&format!("Verifying {algo}"), done as f64 / total as f64, || {
            format!("{} / {}", fmt_size(done), fmt_size(total))
        });
    }
    let got = match h {
        Hasher::S256(x) => hex::encode(x.finalize()),
        Hasher::S512(x) => hex::encode(x.finalize()),
    };
    Ok(got.eq_ignore_ascii_case(expected))
}

// ---------------------------------------------------------------------------
//  Microsoft
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct WindowsLanguage {
    pub name: String,
    pub display: String,
    pub sku_id: String,
}

/// Gets the official Windows ISO links (same method as the Fido script):
/// the identifiers below come from Fido by Pete Batard, the author of Rufus
/// (https://github.com/pbatard/Fido).
/// 1) register a session id, 2) list the languages (SKUs),
/// 3) request the link for the chosen language. Links are valid for 24 h.
pub struct Microsoft {
    http: Client,
    no_redirect: Client,
    session: String,
    locale: String,
}

const ORG_ID: &str = "y6jn8c31";
const PROFILE_ID: &str = "606624d44113";
const INSTANCE_ID: &str = "560dc9f3-1aa5-4a2f-b63c-9e18f8d0e175";
const API: &str = "https://www.microsoft.com/software-download-connector/api/";

impl Microsoft {
    pub fn new() -> Self {
        // Microsoft sets cookies on the language request and requires them for the final link:
        // so this session has its own client with a cookie store.
        let http = secure(Client::builder())
            .cookie_store(true)
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("HTTP client");
        let no_redirect = secure(Client::builder())
            .redirect(Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .expect("HTTP client");
        Self { http, no_redirect, session: String::new(), locale: "en-US".into() }
    }

    fn whitelist_session(&mut self) -> Result<(), String> {
        self.session = uuid_v4();
        let s = &self.session;
        let e = |x: reqwest::Error| format!("Microsoft unreachable: {x}");
        // Step 1: register the session
        self.no_redirect.get(format!("https://vlscppe.microsoft.com/tags?org_id={ORG_ID}&session_id={s}")).send().map_err(e)?;
        // Step 2: exchange with ov-df.microsoft.com (Microsoft's anti-bot protection)
        let mdt = self
            .no_redirect
            .get(format!("https://ov-df.microsoft.com/mdt.js?instanceId={INSTANCE_ID}&PageId=si&session_id={s}"))
            .send()
            .and_then(|r| r.text())
            .map_err(e)?;
        let w = Regex::new(r"[?&]w=([A-F0-9]+)").unwrap().captures(&mdt).map(|c| c[1].to_string());
        let rticks = Regex::new(r#"rticks="\+?(\d+)"#).unwrap().captures(&mdt).map(|c| c[1].to_string());
        let (Some(w), Some(rticks)) = (w, rticks) else {
            return Err("Unexpected response from Microsoft (ov-df). The service may have changed.".into());
        };
        let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
        self.no_redirect
            .get(format!(
                "https://ov-df.microsoft.com/?session_id={s}&CustomerId={INSTANCE_ID}&PageId=si&w={w}&mdt={epoch}&rticks={rticks}"
            ))
            .send()
            .map_err(e)?;
        Ok(())
    }

    pub fn languages(&mut self, entry: &Entry) -> Result<Vec<WindowsLanguage>, String> {
        self.whitelist_session()?;
        let url = format!(
            "{API}getskuinformationbyproductedition?profile={PROFILE_ID}&productEditionId={}&SKU=undefined&friendlyFileName=undefined&Locale={}&sessionID={}",
            entry.edition_id, self.locale, self.session
        );
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(2));
            }
            let v: Value = match self.http.get(&url).send().and_then(|r| r.json_text()) {
                Ok(v) => v,
                Err(_) if attempt < 2 => continue,
                Err(e) => return Err(format!("Microsoft: {e}")),
            };
            if let Some((msg, _)) = api_error(&v) {
                if attempt < 2 {
                    continue;
                }
                return Err(format!("Microsoft rejected the request: {msg}"));
            }
            let mut list: Vec<WindowsLanguage> = v["Skus"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|s| WindowsLanguage {
                            name: s["Language"].as_str().unwrap_or_default().into(),
                            display: s["LocalizedLanguage"].as_str().unwrap_or_default().into(),
                            sku_id: json_str(&s["Id"]),
                        })
                        .collect()
                })
                .unwrap_or_default();
            if list.is_empty() {
                continue;
            }
            list.sort_by(|a, b| a.display.cmp(&b.display));
            return Ok(list);
        }
        Err("Microsoft returned no languages.".into())
    }

    pub fn download_link(&self, entry: &Entry, lang: &WindowsLanguage) -> Result<ResolvedIso, String> {
        let url = format!(
            "{API}GetProductDownloadLinksBySku?profile={PROFILE_ID}&productEditionId=undefined&SKU={}&friendlyFileName=undefined&Locale={}&sessionID={}",
            lang.sku_id, self.locale, self.session
        );
        let v: Value = self
            .http
            .get(&url)
            .header(REFERER, &entry.referer)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json_text())
            .map_err(|e| format!("Microsoft: {e}"))?;

        if let Some((msg, kind)) = api_error(&v) {
            if kind == 9 || msg.contains("Sentinel") {
                return Err("Microsoft is temporarily blocking automated downloads from your IP address \
                            (\"Sentinel\" protection, error 715-123130), often after several requests in a short time. \
                            Try again in a few hours, switch networks, or download the ISO on microsoft.com \
                            and use \"Disk or ISO image\"."
                    .into());
            }
            return Err(format!("Microsoft rejected the request: {msg}"));
        }
        for opt in v["ProductDownloadOptions"].as_array().into_iter().flatten() {
            if opt["DownloadType"].as_i64() != Some(entry.arch_type) {
                continue;
            }
            let uri = opt["Uri"].as_str().unwrap_or_default().to_string();
            if !is_microsoft_url(&uri) {
                return Err(format!("Microsoft returned an unexpected link, not used: {uri}"));
            }
            let name = uri.split('?').next().unwrap_or("").rsplit('/').next().unwrap_or("windows.iso");
            let name = crate::catalog::safe_file_name(name)?;
            // Microsoft does not publish the SHA-256 through this API: the file comes from its CDN over HTTPS.
            return Ok(ResolvedIso {
                version_label: format!("{} — {name}", lang.display),
                file_name: name,
                url: uri,
                checksum: None,
            });
        }
        Err("No link for this architecture.".into())
    }
}

/// The Windows ISO must come from Microsoft itself, over HTTPS.
fn is_microsoft_url(u: &str) -> bool {
    reqwest::Url::parse(u).is_ok_and(|x| {
        x.scheme() == "https" && x.host_str().is_some_and(|h| h == "microsoft.com" || h.ends_with(".microsoft.com"))
    })
}

/// Small helper: read the response as text, then parse it as JSON.
trait JsonText {
    fn json_text(self) -> reqwest::Result<Value>;
}
impl JsonText for reqwest::blocking::Response {
    fn json_text(self) -> reqwest::Result<Value> {
        let t = self.text()?;
        Ok(serde_json::from_str(&t).unwrap_or(Value::Null))
    }
}

fn api_error(v: &Value) -> Option<(String, i64)> {
    let first = v["Errors"].as_array()?.first()?;
    Some((json_str(&first["Value"]), first["Type"].as_i64().unwrap_or(-1)))
}

fn json_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Random UUID v4 without a dependency (seed: clock + address + counter, mixed with SHA-256).
fn uuid_v4() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let seed = format!(
        "{:?}{}{:p}",
        std::time::SystemTime::now(),
        N.fetch_add(1, Ordering::Relaxed),
        &N
    );
    let mut b: [u8; 16] = Sha256::digest(seed.as_bytes())[..16].try_into().unwrap();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_sha256_and_sha512() {
        let path = std::env::temp_dir().join("bootforge_verify_test.bin");
        fs::write(&path, b"abc").unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let r = Reporter::new(tx, Default::default(), std::sync::Arc::new(|| {}));
        let s256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let s512 = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
        assert!(verify(&path, s256, &r).unwrap());
        assert!(verify(&path, s512, &r).unwrap());
        assert!(!verify(&path, &s512.replace('d', "e"), &r).unwrap());
        assert_eq!(algo_name(s512), "SHA-512");
        let _ = fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn lock_blocks_changes() {
        let path = std::env::temp_dir().join("bootforge_lock_test.bin");
        fs::write(&path, b"image").unwrap();
        let l = lock(&path).unwrap();
        assert!(OpenOptions::new().write(true).open(&path).is_err(), "write while locked");
        assert!(fs::remove_file(&path).is_err(), "delete while locked");
        assert_eq!(fs::read(&path).unwrap(), b"image"); // reading stays possible
        drop(l);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn microsoft_links() {
        assert!(is_microsoft_url("https://software.download.prss.microsoft.com/dbazure/Win11.iso?t=1"));
        assert!(!is_microsoft_url("http://software.download.prss.microsoft.com/Win11.iso"));
        assert!(!is_microsoft_url("https://microsoft.com.evil.example/Win11.iso"));
        assert!(!is_microsoft_url("https://evilmicrosoft.com/Win11.iso"));
    }

    #[test]
    fn plain_http_refused() {
        let err = client().get("http://example.com/").send().unwrap_err();
        assert!(err.is_builder() || err.to_string().contains("https"), "{err}");
    }
}

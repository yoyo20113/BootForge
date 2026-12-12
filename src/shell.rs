//! Runs system tools (Windows: diskpart, dism, powershell…, without a console window;
//! Linux: lsblk, sfdisk, mkfs…), always by their full path in the system folders.

use std::io::{Read, Write};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
unsafe extern "system" {
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
}

/// The real System32 folder, from Windows itself (not from an environment variable).
#[cfg(windows)]
pub fn system32() -> PathBuf {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer and its length are valid; returns the number of characters written.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

/// Full path of a Windows tool. BootForge runs as administrator: a bare name would also be
/// looked up next to the exe (e.g. in Downloads), where anyone could drop a fake diskpart.exe.
#[cfg(windows)]
pub fn system_tool(name: &str) -> PathBuf {
    if name.contains(['\\', '/']) {
        return PathBuf::from(name);
    }
    if name.eq_ignore_ascii_case("powershell.exe") {
        return system32().join(r"WindowsPowerShell\v1.0\powershell.exe");
    }
    if name.eq_ignore_ascii_case("explorer.exe") {
        return system32().parent().map(|w| w.join("explorer.exe")).unwrap_or_else(|| PathBuf::from(r"C:\Windows\explorer.exe"));
    }
    system32().join(name)
}

/// Full path of a Linux tool, found only in the system folders: never through PATH or the
/// current folder (the write runs as root). An absent tool gives a path that does not exist.
#[cfg(not(windows))]
pub fn system_tool(name: &str) -> PathBuf {
    if name.contains('/') {
        return PathBuf::from(name);
    }
    let dirs = ["/usr/sbin", "/usr/bin", "/sbin", "/bin"];
    dirs.iter().map(|d| std::path::Path::new(d).join(name)).find(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("/usr/bin").join(name))
}

/// True when a system tool is installed.
#[cfg(not(windows))]
pub fn has_tool(name: &str) -> bool {
    system_tool(name).is_file()
}

/// Runs a program, returns (exit code, stdout + stderr). A bare name is a system tool.
/// `on_chunk` receives the output as it arrives (useful for `\r` progress bars).
pub fn run(exe: &str, args: &[&str], on_chunk: impl FnMut(&str)) -> Result<(i32, String), String> {
    run_with_input(exe, args, None, on_chunk)
}

/// Like `run`, with `input` written to the program's standard input.
pub fn run_with_input(exe: &str, args: &[&str], input: Option<&str>, mut on_chunk: impl FnMut(&str)) -> Result<(i32, String), String> {
    let mut cmd = Command::new(system_tool(exe));
    cmd.args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    cmd.env("LC_ALL", "C"); // messages and numbers in a fixed format
    let mut child = cmd.spawn().map_err(|e| format!("Cannot start {exe}: {e}"))?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(text.as_bytes()).map_err(|e| format!("{exe}: {e}"))?;
    }

    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = stderr.read_to_end(&mut v);
        v
    });

    let mut out = Vec::new();
    let mut stdout = child.stdout.take().unwrap();
    let mut buf = [0u8; 1024];
    loop {
        match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                on_chunk(&String::from_utf8_lossy(&buf[..n]));
                out.extend_from_slice(&buf[..n]);
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    out.extend(err_thread.join().unwrap_or_default());
    Ok((status.code().unwrap_or(-1), String::from_utf8_lossy(&out).into_owned()))
}

/// Runs a PowerShell script passed as Base64 (no quoting or encoding issues).
#[cfg(windows)]
pub fn powershell(script: &str) -> Result<(i32, String), String> {
    let full = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; $ProgressPreference = 'SilentlyContinue'; {script}");
    let utf16: Vec<u8> = full.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let encoded = base64(&utf16);
    run("powershell.exe", &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded], |_| {})
}

/// Single-quoted PowerShell string literal.
#[cfg(windows)]
pub fn ps_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(windows)]
pub fn diskpart(script: &str, log: impl Fn(String)) -> Result<(), String> {
    diskpart_with(script, log, |_| {})
}

/// Like `diskpart`, with streamed output (progress of a full format).
#[cfg(windows)]
pub fn diskpart_with(script: &str, log: impl Fn(String), on_chunk: impl FnMut(&str)) -> Result<(), String> {
    let path = script_file(script)?;
    let res = run("diskpart.exe", &["/s", &path.to_string_lossy()], on_chunk);
    let _ = std::fs::remove_file(&path);
    let (code, output) = res?;
    if code != 0 {
        log(output.trim().to_string());
        return Err(format!("diskpart failed (code {code}). See the log for details."));
    }
    Ok(())
}

/// Writes the diskpart script to the Windows temp folder under a new random name.
/// The file is created by this elevated process, so it belongs to the administrators:
/// a program without admin rights cannot change it (e.g. to select another disk)
/// between the moment it is written and the moment diskpart reads it.
/// The user's own temp folder would not do: every program of the user can write there.
#[cfg(windows)]
fn script_file(script: &str) -> Result<PathBuf, String> {
    use std::hash::{BuildHasher, Hasher};
    let dir = system32().parent().map(|w| w.join("Temp")).ok_or("Windows folder not found.")?;
    for _ in 0..5 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        let path = dir.join(format!("bootforge_{:016x}.txt", h.finish()));
        // create_new: never reuse (or follow) a file someone else created first.
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(script.as_bytes()).map_err(|e| e.to_string())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Cannot write the diskpart script in {}: {e}", dir.display())),
        }
    }
    Err("Cannot create the diskpart script.".into())
}

#[cfg(windows)]
fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn tools_come_from_system32() {
        let s32 = super::system32();
        assert!(s32.join("kernel32.dll").exists(), "{}", s32.display());
        assert!(super::system_tool("diskpart.exe").starts_with(&s32));
        assert!(super::system_tool("powershell.exe").exists());
        assert!(super::system_tool("explorer.exe").exists());
    }

    #[cfg(windows)]
    #[test]
    fn base64_ok() {
        assert_eq!(super::base64(b"Man"), "TWFu");
        assert_eq!(super::base64(b"Ma"), "TWE=");
        assert_eq!(super::base64(b"M"), "TQ==");
    }
}

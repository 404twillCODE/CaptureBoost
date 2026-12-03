//! The log file, and the report that "Copy log" puts on the clipboard.

use crate::install;
use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
use std::ffi::{c_char, c_int, CStr};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

/// "YYYY-MM-DD HH:MM:SS" in UTC.
fn stamp(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Howard Hinnant's civil-from-days.
    let z = days as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + (month <= 2) as i64;
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60)
}

#[derive(Default)]
struct Output {
    file: Option<std::fs::File>,
    last: String,
    repeats: u32,
}

struct Logger(Mutex<Output>);

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        // Only this program's messages and real errors from libraries.
        m.level() <= log::Level::Error || m.target().starts_with("captureboost")
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let line = format!("{} {}", r.level(), r.args());
        let Ok(mut out) = self.0.lock() else { return };
        // A failure that repeats every frame must not push everything else out of the log.
        if line == out.last {
            out.repeats += 1;
            if out.repeats % 1000 != 0 {
                return;
            }
        }
        let repeats = if line == out.last { out.repeats } else { std::mem::take(&mut out.repeats) };
        let changed = line != out.last;
        out.last = line.clone();
        let Some(f) = out.file.as_mut() else { return };
        if repeats > 0 {
            let _ = writeln!(f, "{} (previous line repeated {repeats} times)", stamp(seconds));
        }
        if changed {
            let _ = writeln!(f, "{} {line}", stamp(seconds));
        }
    }

    fn flush(&self) {}
}

pub fn start_log() {
    let dir = install::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("captureboost.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::rename(&path, dir.join("captureboost.log.1"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok();
    if log::set_boxed_logger(Box::new(Logger(Mutex::new(Output { file, ..Default::default() })))).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    std::panic::set_hook(Box::new(|info| log::error!("crash: {info}")));
}

fn system_library(name: &str) -> Option<Library> {
    unsafe { Library::load_with_flags(name, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()
}

fn text(buffer: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy().into_owned()
}

fn driver_version() -> Option<String> {
    let nvml = system_library("nvml.dll")?;
    unsafe {
        let init: unsafe extern "C" fn() -> c_int = *nvml.get(b"nvmlInit_v2\0").ok()?;
        let version: unsafe extern "C" fn(*mut c_char, u32) -> c_int = *nvml.get(b"nvmlSystemGetDriverVersion\0").ok()?;
        let shutdown: unsafe extern "C" fn() -> c_int = *nvml.get(b"nvmlShutdown\0").ok()?;
        if init() != 0 {
            return None;
        }
        let mut buffer = [0 as c_char; 96];
        let ok = version(buffer.as_mut_ptr(), buffer.len() as u32) == 0;
        shutdown();
        ok.then(|| text(&buffer))
    }
}

fn gpu() -> Option<String> {
    let cuda = system_library("nvcuda.dll")?;
    unsafe {
        let init: unsafe extern "C" fn(u32) -> c_int = *cuda.get(b"cuInit\0").ok()?;
        let get: unsafe extern "C" fn(*mut c_int, c_int) -> c_int = *cuda.get(b"cuDeviceGet\0").ok()?;
        let name: unsafe extern "C" fn(*mut c_char, c_int, c_int) -> c_int = *cuda.get(b"cuDeviceGetName\0").ok()?;
        let memory: unsafe extern "C" fn(*mut usize, c_int) -> c_int = *cuda.get(b"cuDeviceTotalMem_v2\0").ok()?;
        let (mut device, mut bytes) = (0, 0usize);
        let mut buffer = [0 as c_char; 96];
        if init(0) != 0 || get(&mut device, 0) != 0 || name(buffer.as_mut_ptr(), 96, device) != 0 {
            return None;
        }
        memory(&mut bytes, device);
        let found = format!("{}, {} MB", text(&buffer), bytes >> 20);
        // Unloading the CUDA driver after starting it is not supported.
        std::mem::forget(cuda);
        Some(found)
    }
}

fn windows_version() -> Option<String> {
    #[repr(C)]
    struct Version {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        pack: [u16; 128],
    }
    let ntdll = system_library("ntdll.dll")?;
    unsafe {
        let get: unsafe extern "system" fn(*mut Version) -> i32 = *ntdll.get(b"RtlGetVersion\0").ok()?;
        let mut v: Version = std::mem::zeroed();
        v.size = std::mem::size_of::<Version>() as u32;
        (get(&mut v) == 0).then(|| format!("{}.{} build {}", v.major, v.minor, v.build))
    }
}

fn memory_mb() -> Option<u64> {
    #[repr(C)]
    struct Memory {
        size: u32,
        load: u32,
        total: u64,
        other: [u64; 6],
    }
    let kernel = system_library("kernel32.dll")?;
    unsafe {
        let get: unsafe extern "system" fn(*mut Memory) -> i32 = *kernel.get(b"GlobalMemoryStatusEx\0").ok()?;
        let mut m: Memory = std::mem::zeroed();
        m.size = std::mem::size_of::<Memory>() as u32;
        (get(&mut m) != 0).then(|| m.total >> 20)
    }
}

/// The PC, in a few lines. Read once, at start: not while the GPU may be in a bad state.
pub fn system() -> &'static str {
    static SYSTEM: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SYSTEM.get_or_init(read_system)
}

fn read_system() -> String {
    let unknown = || "unknown".to_string();
    let files = install::find().map(|p| p.display().to_string()).unwrap_or_else(|| "not installed".into());
    format!(
        "CaptureBoost {}\nWindows {}\nProcessor: {} ({} threads), {} MB memory\nGPU: {}\nNVIDIA driver: {}\nNVIDIA files: {files}",
        env!("CARGO_PKG_VERSION"),
        windows_version().unwrap_or_else(unknown),
        std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| unknown()),
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        memory_mb().unwrap_or(0),
        gpu().unwrap_or_else(unknown),
        driver_version().unwrap_or_else(unknown),
    )
}

fn tail(path: &Path, bytes: u64) -> String {
    let read = || -> std::io::Result<String> {
        let mut f = std::fs::File::open(path)?;
        let length = f.metadata()?.len();
        f.seek(SeekFrom::Start(length.saturating_sub(bytes)))?;
        let mut data = Vec::new();
        f.read_to_end(&mut data)?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    };
    read().unwrap_or_default()
}

/// Removes the Windows account name, which appears in file paths.
fn redact(text: String, profile: &str) -> String {
    if profile.len() < 4 {
        return text;
    }
    text.replace(profile, "%USERPROFILE%").replace(&profile.replace('\\', "/"), "%USERPROFILE%")
}

/// Everything the developer needs, ready to paste. `state` is what the app is doing now.
pub fn report(state: &str) -> String {
    let dir = install::data_dir();
    let mut log = tail(&dir.join("captureboost.log"), 40_000);
    if log.len() < 20_000 {
        log = tail(&dir.join("captureboost.log.1"), 20_000) + &log;
    }
    let report = format!("=== CaptureBoost report (times are UTC) ===\n{}\n\n{state}\n\n=== log ===\n{log}", system());
    redact(report, &std::env::var("USERPROFILE").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates_and_hides_the_account_name() {
        assert_eq!(stamp(0), "1970-01-01 00:00:00");
        assert_eq!(stamp(1_709_251_199), "2024-02-29 23:59:59");
        let out = redact(r"at C:\Users\sam\AppData".into(), r"C:\Users\sam");
        assert_eq!(out, r"at %USERPROFILE%\AppData");
    }
}

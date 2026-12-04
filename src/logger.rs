//! Minimal file logger for the `log` facade. Never panics; write errors are ignored.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};
use windows::Win32::System::SystemInformation::GetLocalTime;

const MAX_BYTES: u64 = 1_000_000;

struct Sink {
    file: Option<File>,
    /// Bytes written to the current file.
    written: u64,
}

struct FileLogger {
    sink: Mutex<Sink>,
    path: Option<PathBuf>,
    level: LevelFilter,
}

fn open_log(path: &Path) -> Option<File> {
    OpenOptions::new().create(true).append(true).open(path).ok()
}

/// `2026-11-21 14:03:07 [INFO] text`
pub(crate) fn format_line(
    ymd_hms: (u16, u16, u16, u16, u16, u16),
    level: log::Level,
    text: &str,
) -> String {
    let (y, mo, d, h, mi, s) = ymd_hms;
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} [{level}] {text}")
}

fn now() -> (u16, u16, u16, u16, u16, u16) {
    // SAFETY: GetLocalTime has no preconditions.
    let t = unsafe { GetLocalTime() };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Renames `path` to `<stem>.old.log` when it is over the size limit.
pub(crate) fn rotate_if_big(path: &Path, max: u64) {
    let big = fs::metadata(path).map(|m| m.len() > max).unwrap_or(false);
    if big {
        rotate(path);
    }
}

fn rotate(path: &Path) {
    let old = path.with_extension("old.log");
    let _ = fs::remove_file(&old);
    let _ = fs::rename(path, old);
}

impl Log for FileLogger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= self.level
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let line = format_line(now(), r.level(), &r.args().to_string());
        if cfg!(debug_assertions) {
            eprintln!("{line}");
        }
        if let Ok(mut sink) = self.sink.lock() {
            if sink.written > MAX_BYTES
                && let Some(path) = &self.path
            {
                // Close first: Windows will not rename an open file we hold.
                sink.file = None;
                rotate(path);
                sink.file = open_log(path);
                sink.written = 0;
            }
            if let Some(f) = sink.file.as_mut()
                && writeln!(f, "{line}").is_ok()
            {
                sink.written += line.len() as u64 + 2; // +1 overcounts the newline, harmless
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut sink) = self.sink.lock()
            && let Some(f) = sink.file.as_mut()
        {
            let _ = f.flush();
        }
    }
}

/// Installs the logger once at startup. With no usable path, logs go to stderr only (debug builds).
/// Call it only after the single-instance check: it rotates the log.
pub fn init(path: Option<&Path>, level: LevelFilter) {
    let file = path.and_then(|p| {
        if let Some(dir) = p.parent() {
            let _ = fs::create_dir_all(dir);
        }
        rotate_if_big(p, MAX_BYTES);
        open_log(p)
    });
    let written = file
        .as_ref()
        .and_then(|f| f.metadata().ok())
        .map_or(0, |m| m.len());
    let logger = FileLogger {
        sink: Mutex::new(Sink { file, written }),
        path: path.map(Path::to_path_buf),
        level,
    };
    if log::set_logger(Box::leak(Box::new(logger))).is_ok() {
        log::set_max_level(level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_format() {
        assert_eq!(
            format_line((2026, 11, 21, 14, 3, 7), log::Level::Info, "hello"),
            "2026-11-21 14:03:07 [INFO] hello"
        );
        assert_eq!(
            format_line((2026, 1, 2, 3, 4, 5), log::Level::Warn, "x"),
            "2026-01-02 03:04:05 [WARN] x"
        );
    }

    #[test]
    fn size_rotation_while_running() {
        let dir = std::env::temp_dir()
            .join(format!("dialed-logger-run-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dialed.log");
        let logger = FileLogger {
            sink: Mutex::new(Sink { file: open_log(&path), written: 0 }),
            path: Some(path.clone()),
            level: LevelFilter::Info,
        };
        let long = "x".repeat(1000);
        for _ in 0..(MAX_BYTES / 1000 + 50) {
            logger.log(
                &Record::builder()
                    .args(format_args!("{long}"))
                    .level(log::Level::Info)
                    .build(),
            );
        }
        assert!(dir.join("dialed.old.log").exists());
        let len = fs::metadata(&path).unwrap().len();
        assert!(len > 0 && len < MAX_BYTES, "{len}");
        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_over_limit_only() {
        let dir = std::env::temp_dir()
            .join(format!("dialed-logger-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("dialed.log");
        fs::write(&log, vec![b'a'; 100]).unwrap();
        rotate_if_big(&log, 1000);
        assert!(log.exists());
        assert!(!dir.join("dialed.old.log").exists());
        rotate_if_big(&log, 50);
        assert!(!log.exists());
        assert_eq!(fs::read(dir.join("dialed.old.log")).unwrap().len(), 100);
        let _ = fs::remove_dir_all(&dir);
    }
}

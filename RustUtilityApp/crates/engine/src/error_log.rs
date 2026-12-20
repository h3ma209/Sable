use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

pub fn scan_error_log_path(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Sable/logs/file-finder-errors.log")
}

/// Appends timestamped error lines to the File Finder error log for issue reporting.
/// Rotates the file to `.old` once it exceeds 2 MB.
pub fn append_scan_error_log(home: &Path, lines: &[String]) -> Result<PathBuf, String> {
    let path = scan_error_log_path(home);
    if lines.is_empty() {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= MAX_LOG_BYTES {
            let backup = path.with_extension("log.old");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(&path, &backup);
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for line in lines {
        writeln!(file, "[{ts}] {line}").map_err(|e| e.to_string())?;
    }
    Ok(path)
}

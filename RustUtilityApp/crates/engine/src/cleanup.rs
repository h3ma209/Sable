use std::path::{Path, PathBuf};
use std::process::Command;

fn homebrew_cache(home: &Path) -> PathBuf {
    let opt_arm = PathBuf::from("/opt/homebrew/var/homebrew/cache");
    if opt_arm.is_dir() {
        return opt_arm;
    }
    let opt_intel = PathBuf::from("/usr/local/Homebrew/Homebrew/cache");
    if opt_intel.is_dir() {
        return opt_intel;
    }
    home.join("Library/Caches/Homebrew")
}

pub fn general_junk_candidates(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("User caches", home.join("Library/Caches")),
        ("User logs", home.join("Library/Logs")),
        ("Diagnostic reports", home.join("Library/Logs/DiagnosticReports")),
        (
            "Safari cache",
            home.join("Library/Caches/com.apple.Safari"),
        ),
        (
            "Mail downloads",
            home.join("Library/Containers/com.apple.mail/Data/Library/Mail Downloads"),
        ),
        (
            "Spotify cache",
            home.join("Library/Application Support/Spotify/PersistentCache/Storage"),
        ),
        (
            "Adobe media cache",
            home.join("Library/Application Support/Adobe/Common/Media Cache Files"),
        ),
        (
            "Xcode derived data",
            home.join("Library/Developer/Xcode/DerivedData"),
        ),
        ("pip cache", home.join("Library/Caches/pip")),
        ("npm cache", home.join(".npm/_cacache")),
        ("Homebrew cache", homebrew_cache(home)),
    ]
}

pub fn dev_junk_candidates(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        (
            "Xcode derived data",
            home.join("Library/Developer/Xcode/DerivedData"),
        ),
        (
            "Xcode Archives",
            home.join("Library/Developer/Xcode/Archives"),
        ),
        (
            "Xcode iOS DeviceSupport",
            home.join("Library/Developer/Xcode/iOS DeviceSupport"),
        ),
        (
            "CoreSimulator caches",
            home.join("Library/Developer/CoreSimulator/Caches"),
        ),
        ("Cargo registry", home.join(".cargo/registry")),
        ("Cargo git checkouts", home.join(".cargo/git")),
        ("Gradle caches", home.join(".gradle/caches")),
        ("Yarn cache", home.join("Library/Caches/Yarn")),
        ("pnpm store", home.join("Library/pnpm/store")),
        ("Go build cache", home.join("Library/Caches/go-build")),
        ("Docker local data", home.join(".docker")),
        ("Homebrew cache", homebrew_cache(home)),
        ("Node modules (Projects)", home.join("Projects")),
    ]
}

fn all_junk_candidates(home: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (label, path) in general_junk_candidates(home)
        .into_iter()
        .chain(dev_junk_candidates(home))
    {
        if seen.insert(path.clone()) {
            out.push((label, path));
        }
    }
    out
}

pub fn junk_candidates(home: &Path) -> Vec<(&'static str, PathBuf)> {
    general_junk_candidates(home)
}

fn survey_candidates(
    candidates: Vec<(&'static str, PathBuf)>,
    unlimited_resources: bool,
) -> Vec<JunkRoot> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let slots: Vec<std::sync::Mutex<Option<JunkRoot>>> =
        candidates.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let max_workers = if unlimited_resources { 64 } else { 8 };
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, max_workers))
        .unwrap_or(4)
        .min(candidates.len());

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= candidates.len() {
                        break;
                    }
                    let (label, ref path) = candidates[i];
                    let exists = path.is_dir();
                    let bytes = if exists {
                        directory_size_with_options(path, unlimited_resources)
                    } else {
                        0
                    };
                    let mut guard = match slots[i].lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    *guard = Some(JunkRoot {
                        label: label.to_string(),
                        path: path.clone(),
                        bytes,
                        exists,
                    });
                }
            });
        }
    });

    slots
        .into_iter()
        .filter_map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()))
        .collect()
}

/// User-level cache and log roots named in the cleanup notes.
/// Survey is read-only. Trash is a separate call and only accepts these roots.
pub fn junk_roots(home: &Path) -> Vec<JunkRoot> {
    junk_roots_with_options(home, false)
}

pub fn junk_roots_with_options(home: &Path, unlimited_resources: bool) -> Vec<JunkRoot> {
    survey_candidates(general_junk_candidates(home), unlimited_resources)
}

pub fn dev_junk_roots(home: &Path) -> Vec<JunkRoot> {
    dev_junk_roots_with_options(home, false)
}

pub fn dev_junk_roots_with_options(home: &Path, unlimited_resources: bool) -> Vec<JunkRoot> {
    survey_candidates(dev_junk_candidates(home), unlimited_resources)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JunkRoot {
    pub label: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub exists: bool,
}

pub fn directory_size(path: &Path) -> u64 {
    directory_size_with_options(path, false)
}

pub fn directory_size_with_options(path: &Path, unlimited_resources: bool) -> u64 {
    let max_seen = if unlimited_resources { usize::MAX } else { 80_000 };
    if unlimited_resources {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Condvar, Mutex};

        struct State {
            stack: Vec<PathBuf>,
            active: usize,
        }
        struct ActiveGuard<'a> {
            state: &'a Mutex<State>,
            cvar: &'a Condvar,
        }
        impl Drop for ActiveGuard<'_> {
            fn drop(&mut self) {
                let mut g = match self.state.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                g.active = g.active.saturating_sub(1);
                if (g.stack.is_empty() && g.active == 0) || !g.stack.is_empty() {
                    self.cvar.notify_all();
                }
            }
        }

        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 32))
            .unwrap_or(4);
        let state = Mutex::new(State {
            stack: vec![path.to_path_buf()],
            active: 0,
        });
        let cvar = Condvar::new();
        let total = AtomicU64::new(0);

        std::thread::scope(|s| {
            for _ in 0..workers {
                let state_ref = &state;
                let cvar_ref = &cvar;
                let total_ref = &total;
                s.spawn(move || {
                    let mut local_total = 0u64;
                    loop {
                        let dir = {
                            let mut g = match state_ref.lock() {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                            loop {
                                if let Some(d) = g.stack.pop() {
                                    g.active += 1;
                                    break d;
                                }
                                if g.active == 0 {
                                    total_ref.fetch_add(local_total, Ordering::Relaxed);
                                    cvar_ref.notify_all();
                                    return;
                                }
                                g = match cvar_ref.wait(g) {
                                    Ok(g) => g,
                                    Err(p) => p.into_inner(),
                                };
                            }
                        };
                        let _guard = ActiveGuard {
                            state: state_ref,
                            cvar: cvar_ref,
                        };
                        let entries = match std::fs::read_dir(&dir) {
                            Ok(e) => e,
                            Err(_) => continue,
                        };
                        let mut subdirs = Vec::new();
                        for entry in entries.flatten() {
                            let p = entry.path();
                            let meta = match std::fs::symlink_metadata(&p) {
                                Ok(m) => m,
                                Err(_) => continue,
                            };
                            if meta.file_type().is_symlink() {
                                continue;
                            }
                            if meta.is_dir() {
                                subdirs.push(p);
                            } else {
                                local_total = local_total.saturating_add(meta.len());
                            }
                        }
                        if !subdirs.is_empty() {
                            let mut g = match state_ref.lock() {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                            g.stack.extend(subdirs);
                            cvar_ref.notify_all();
                        }
                    }
                });
            }
        });
        return total.load(Ordering::Relaxed);
    }

    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > max_seen {
                return total;
            }
            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Finder trash, matching `trashItemAtURL`. Refuses anything outside the surveyed roots.
pub fn move_root_to_trash(home: &Path, path: &Path) -> Result<(), String> {
    let allowed = all_junk_candidates(home)
        .into_iter()
        .any(|(_, root)| root == path && path.is_dir());
    if !allowed {
        return Err("only a surveyed cache or log root can be moved to the Trash".into());
    }
    finder_trash(path)
}

/// Moves one file that lives under `~/Downloads`. Refuses the Downloads folder itself.
pub fn move_download_to_trash(home: &Path, path: &Path) -> Result<(), String> {
    let downloads = home.join("Downloads");
    let under = path.starts_with(&downloads) && path != downloads;
    let file = path.is_file();
    if !under || !file {
        return Err("only a file inside Downloads can be moved to the Trash".into());
    }
    finder_trash(path)
}

/// Moves a user-selected file or folder to Finder Trash. Refuses system-protected paths.
pub fn move_user_path_to_trash(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("path does not exist".into());
    }
    if crate::space::is_system_protected_path(path) {
        return Err("system-protected paths cannot be moved to the Trash".into());
    }
    finder_trash(path)
}

pub(crate) fn finder_trash(path: &Path) -> Result<(), String> {
    let text = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(r#"tell application "Finder" to delete POSIX file "{text}""#);
    let output = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .output()
        .map_err(|err| err.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

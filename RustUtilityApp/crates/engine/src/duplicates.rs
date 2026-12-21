use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::hash::sha256_file;
use crate::space::shallow_dir_basename_match;

/// Only skip dependency/cache trees — unlike Space Lens we still walk build/, vendor/, Library/, etc.
const DUPLICATE_SKIP_DIR_NAMES: &[&str] = &["node_modules", ".git", "target", ".gradle", ".npm", ".pnpm-store"];

const MAX_FILES: usize = 120_000;
const MAX_DUPLICATE_GROUPS: usize = 150;
const MIN_BYTES: u64 = 64 * 1024;
const MAX_HASH_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub hash: String,
    pub bytes: u64,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuplicateReport {
    pub root: PathBuf,
    pub groups: Vec<DuplicateGroup>,
    pub scanned: u64,
    pub hashed: u64,
    pub skipped_dirs: u64,
    pub wasted_bytes: u64,
    /// Hit file scan cap before finishing the tree — narrow the folder or rescan after cleanup.
    pub cap_hit: bool,
}

/// Expand `~`, then canonicalize when possible so scans always walk the full directory tree.
pub fn resolve_duplicate_scan_root(input: &str) -> PathBuf {
    let trimmed = input.trim();
    let expanded = if trimmed == "~" {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(trimmed))
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        home.join(rest)
    } else {
        PathBuf::from(trimmed)
    };
    std::fs::canonicalize(&expanded).unwrap_or(expanded)
}

fn duplicate_skip_dir_names() -> Vec<String> {
    DUPLICATE_SKIP_DIR_NAMES
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

fn should_skip_dir(path: &Path) -> bool {
    shallow_dir_basename_match(path, &duplicate_skip_dir_names())
}

/// Recursively finds duplicate files under `root` (all descendants, not only the top level).
pub fn find_duplicates(root: &Path) -> DuplicateReport {
    find_duplicates_with_options(root, false)
}

pub fn find_duplicates_with_options(root: &Path, unlimited_resources: bool) -> DuplicateReport {
    let root = if root.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
    };
    let mut report = DuplicateReport {
        root: root.clone(),
        ..Default::default()
    };
    if !root.is_dir() {
        return report;
    }
    let max_files = if unlimited_resources { usize::MAX } else { MAX_FILES };
    let max_groups = if unlimited_resources { 10_000 } else { MAX_DUPLICATE_GROUPS };
    let skip_names = duplicate_skip_dir_names();

    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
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
            stack: vec![root.clone()],
            active: 0,
        });
        let cvar = Condvar::new();
        let scanned_total = AtomicU64::new(0);
        let skipped_total = AtomicU64::new(0);
        let merged = Mutex::new(Vec::<HashMap<u64, Vec<PathBuf>>>::new());

        std::thread::scope(|s| {
            for _ in 0..workers {
                let state_ref = &state;
                let cvar_ref = &cvar;
                let scanned_ref = &scanned_total;
                let skipped_ref = &skipped_total;
                let merged_ref = &merged;
                let skip_ref = &skip_names;
                s.spawn(move || {
                    let mut local_map: HashMap<u64, Vec<PathBuf>> = HashMap::new();
                    let mut local_scanned = 0u64;
                    let mut local_skipped = 0u64;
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
                                    cvar_ref.notify_all();
                                    scanned_ref.fetch_add(local_scanned, Ordering::Relaxed);
                                    skipped_ref.fetch_add(local_skipped, Ordering::Relaxed);
                                    let mut mg = match merged_ref.lock() {
                                        Ok(g) => g,
                                        Err(p) => p.into_inner(),
                                    };
                                    mg.push(local_map);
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
                            let path = entry.path();
                            let meta = match std::fs::symlink_metadata(&path) {
                                Ok(m) => m,
                                Err(_) => continue,
                            };
                            if meta.file_type().is_symlink() {
                                continue;
                            }
                            if meta.is_dir() {
                                if shallow_dir_basename_match(&path, skip_ref) {
                                    local_skipped += 1;
                                } else {
                                    subdirs.push(path);
                                }
                                continue;
                            }
                            if !meta.is_file() {
                                continue;
                            }
                            let size = meta.len();
                            local_scanned += 1;
                            if size >= MIN_BYTES {
                                local_map.entry(size).or_default().push(path);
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
        report.scanned = scanned_total.load(Ordering::Relaxed);
        report.skipped_dirs = skipped_total.load(Ordering::Relaxed);
        for local_map in merged.into_inner().unwrap_or_else(|p| p.into_inner()) {
            for (size, paths) in local_map {
                by_size.entry(size).or_default().extend(paths);
            }
        }
    } else {
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            if report.scanned as usize >= max_files {
                report.cap_hit = true;
                break;
            }
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                if report.scanned as usize >= max_files {
                    report.cap_hit = true;
                    stack.clear();
                    break;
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
                    if should_skip_dir(&path) {
                        report.skipped_dirs += 1;
                        continue;
                    }
                    stack.push(path);
                    continue;
                }
                if !meta.is_file() {
                    continue;
                }
                let size = meta.len();
                report.scanned += 1;
                if size < MIN_BYTES {
                    continue;
                }
                by_size.entry(size).or_default().push(path);
            }
        }
    }

    let candidates: Vec<(PathBuf, u64)> = by_size
        .into_iter()
        .filter(|(_, paths)| paths.len() >= 2)
        .flat_map(|(size, paths)| {
            paths
                .into_iter()
                .filter(move |_| unlimited_resources || size <= MAX_HASH_BYTES)
                .map(move |p| (p, size))
        })
        .collect();

    let mut by_hash: HashMap<String, Vec<(PathBuf, u64)>> = HashMap::new();
    if unlimited_resources && candidates.len() > 1 {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use std::sync::Mutex;

        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 32))
            .unwrap_or(4)
            .min(candidates.len());
        let next_idx = AtomicUsize::new(0);
        let hashed_total = AtomicU64::new(0);
        let merged = Mutex::new(Vec::<HashMap<String, Vec<(PathBuf, u64)>>>::new());
        let cand_ref = &candidates;

        std::thread::scope(|s| {
            for _ in 0..workers {
                let next_ref = &next_idx;
                let hashed_ref = &hashed_total;
                let merged_ref = &merged;
                s.spawn(move || {
                    let mut local_map: HashMap<String, Vec<(PathBuf, u64)>> = HashMap::new();
                    let mut local_hashed = 0u64;
                    loop {
                        let i = next_ref.fetch_add(1, Ordering::Relaxed);
                        if i >= cand_ref.len() {
                            break;
                        }
                        let (ref path, size) = cand_ref[i];
                        if let Ok(hash) = sha256_file(path) {
                            local_hashed += 1;
                            local_map
                                .entry(hash)
                                .or_default()
                                .push((path.clone(), size));
                        }
                    }
                    hashed_ref.fetch_add(local_hashed, Ordering::Relaxed);
                    let mut mg = match merged_ref.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    mg.push(local_map);
                });
            }
        });
        report.hashed = hashed_total.load(Ordering::Relaxed);
        for local_map in merged.into_inner().unwrap_or_else(|p| p.into_inner()) {
            for (hash, items) in local_map {
                by_hash.entry(hash).or_default().extend(items);
            }
        }
    } else {
        for (path, size) in candidates {
            let Ok(hash) = sha256_file(&path) else { continue };
            report.hashed += 1;
            by_hash.entry(hash).or_default().push((path, size));
        }
    }

    for (hash, items) in by_hash {
        if items.len() < 2 {
            continue;
        }
        let bytes = items.first().map(|(_, s)| *s).unwrap_or(0);
        let paths: Vec<PathBuf> = items.into_iter().map(|(p, _)| p).collect();
        let copies = paths.len().saturating_sub(1) as u64;
        report.wasted_bytes = report.wasted_bytes.saturating_add(bytes.saturating_mul(copies));
        report.groups.push(DuplicateGroup {
            hash,
            bytes,
            paths,
        });
    }
    report.groups.sort_by(|a, b| {
        let wa = a.bytes.saturating_mul(a.paths.len() as u64);
        let wb = b.bytes.saturating_mul(b.paths.len() as u64);
        wb.cmp(&wa)
    });
    report.groups.truncate(max_groups);
    report
}

/// Move a duplicate file to Finder Trash. Refuses directories and system-protected paths.
pub fn trash_duplicate_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|err| err.to_string())?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err("only a regular file can be moved to the Trash".into());
    }
    if crate::space::is_system_protected_path(path) {
        return Err("system files cannot be moved to the Trash".into());
    }
    crate::cleanup::finder_trash(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_equal_files() {
        let dir = std::env::temp_dir().join(format!("sable_dup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let payload = vec![b'x'; 70_000];
        fs::write(dir.join("a.bin"), &payload).unwrap();
        fs::write(dir.join("b.bin"), &payload).unwrap();
        let report = find_duplicates(&dir);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].paths.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_inside_build_not_space_shallow_skip() {
        let dir = std::env::temp_dir().join(format!("sable_dup_build_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("build/release")).unwrap();
        let payload = vec![b'z'; 75_000];
        fs::write(dir.join("build/release/a.bin"), &payload).unwrap();
        fs::write(dir.join("build/release/b.bin"), &payload).unwrap();
        let report = find_duplicates(&dir);
        assert_eq!(report.groups.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_duplicates_in_nested_subfolders() {
        let dir = std::env::temp_dir().join(format!("sable_dup_nested_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Desktop")).unwrap();
        fs::create_dir_all(dir.join("Documents/deep")).unwrap();
        let payload = vec![b'y'; 80_000];
        fs::write(dir.join("Desktop/one.bin"), &payload).unwrap();
        fs::write(dir.join("Documents/deep/two.bin"), &payload).unwrap();
        let report = find_duplicates(&dir);
        assert_eq!(report.groups.len(), 1, "expected dup across nested paths");
        assert_eq!(report.groups[0].paths.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_tilde_home_root() {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        if home.as_os_str().is_empty() {
            return;
        }
        let resolved = resolve_duplicate_scan_root("~");
        assert_eq!(resolved, std::fs::canonicalize(&home).unwrap_or(home));
    }

    #[test]
    fn unlimited_mode_finds_equal_files_safely() {
        let dir = std::env::temp_dir().join(format!("sable_dup_unlim_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/sub")).unwrap();
        fs::create_dir_all(dir.join("b/sub")).unwrap();
        let payload = vec![b'q'; 70_000];
        fs::write(dir.join("a/sub/one.bin"), &payload).unwrap();
        fs::write(dir.join("b/sub/two.bin"), &payload).unwrap();
        let report = find_duplicates_with_options(&dir, true);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].paths.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}

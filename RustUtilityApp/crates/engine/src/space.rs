use std::collections::HashSet;
use std::os::darwin::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::access::{folder_access, AccessStatus};
use crate::cleanup::finder_trash;
use crate::control::ExecutionControl;

/// `SF_DATALESS`. The scan tests this bit of `st_flags` after `lstat`.
const SF_DATALESS: u32 = 0x40000000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudStatus {
    NotCloud,
    CloudLocal,
    CloudEvicted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudScannerStrategy {
    UrlUbiquitousKeys,
    DatalessFlag,
}

#[derive(Clone, Debug)]
struct PathFilter {
    custom_ignore_paths: HashSet<PathBuf>,
    reminders_path: Option<PathBuf>,
}

/// Only one blocking scan at a time — avoids several full trees in RAM when rescanning quickly.
static SPACE_SCAN_SERIAL: Mutex<()> = Mutex::new(());

/// Stop mapping individual children deeper than this in normal mode (folder still gets total size via fast_dir_sum).
const SPACE_MAP_MAX_DEPTH: usize = 32;
/// Higher depth cap when unlimited resources mode is enabled.
const SPACE_MAP_UNLIMITED_MAX_DEPTH: usize = 128;
/// Cap mapped directory nodes in normal mode so home / “This Mac” scans stay bounded in memory.
const SPACE_MAP_MAX_DIRECTORY_NODES: usize = 400_000;
/// Cap for iterative `dir_sum_walk` stack in normal mode.
const SPACE_SUM_MAX_STACK: usize = 16_384;

#[derive(Clone, Debug, Default)]
pub struct SpaceScanOptions {
    pub shallow_dirs: Vec<String>,
    pub unlimited_resources: bool,
    /// When false and `shallow_dirs` is empty, nothing is excluded as size-only.
    pub use_default_excludes_when_empty: bool,
}

impl SpaceScanOptions {
    pub fn with_defaults(shallow_dirs: Vec<String>) -> Self {
        Self {
            shallow_dirs,
            unlimited_resources: false,
            use_default_excludes_when_empty: true,
        }
    }
}

/// Always size-only — never map individual children (merged with the UI exclude field).
pub const DEFAULT_SPACE_SHALLOW_DIR_NAMES: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "build",
    ".gradle",
    ".npm",
    "npm",
    ".next",
    ".turbo",
    "Pods",
    "DerivedData",
    ".venv",
    "venv",
    "vendor",
    ".cargo",
    ".pnpm-store",
    ".m2",
    ".rustup",
    ".docker",
];

struct ScanTask {
    filter: PathFilter,
    strategy: CloudScannerStrategy,
    shallow_dirs: Vec<String>,
    mapped_dirs: Arc<AtomicUsize>,
    max_depth: usize,
    max_mapped_dirs: usize,
    max_sum_stack: usize,
    unlimited_resources: bool,
}

/// Full tree node. Sable keeps one `rootNode` on the representation view model
/// and drills down via `navigationHistory` without rescanning each folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceEntity {
    pub path: PathBuf,
    pub bytes: u64,
    pub is_directory: bool,
    /// Measured as one blob; scanner did not map children (excluded folder names).
    pub size_only: bool,
    pub is_purgeable: bool,
    pub cloud: CloudStatus,
    pub leaves: u64,
    pub modified: Option<u64>,
    pub children: Vec<SpaceEntity>,
}

/// One volume scan. Navigation reuses `root` and walks path components without a duplicate HashMap.
#[derive(Clone, Debug)]
pub struct SpaceVolumeScan {
    pub scan_root: PathBuf,
    root: SpaceEntity,
}

/// One level in the UI. Sizes include descendants; no nested `children` in the list row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceNode {
    pub path: PathBuf,
    pub bytes: u64,
    pub is_directory: bool,
    pub size_only: bool,
    pub is_purgeable: bool,
    pub cloud: CloudStatus,
    pub leaves: u64,
    pub modified: Option<u64>,
}

/// Real-time scan progress emitted during volume mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpaceProgress {
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub items_done: u64,
    pub current_path: String,
}

pub fn volume_used_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: MaybeUninit<libc::statvfs> = MaybeUninit::uninit();
    let res = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if res == 0 {
        let stat = unsafe { stat.assume_init() };
        let total = (stat.f_blocks as u64).saturating_mul(stat.f_frsize as u64);
        let free = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
        Some(total.saturating_sub(free))
    } else {
        None
    }
}

struct ProgressTracker {
    control: Option<Arc<ExecutionControl>>,
    tx: Option<tokio::sync::mpsc::UnboundedSender<SpaceProgress>>,
    bytes_done: AtomicU64,
    items_done: AtomicU64,
    bytes_total: AtomicU64,
    last_emit: Mutex<std::time::Instant>,
}

impl ProgressTracker {
    fn new(
        control: Option<Arc<ExecutionControl>>,
        tx: Option<tokio::sync::mpsc::UnboundedSender<SpaceProgress>>,
        initial_total: u64,
    ) -> Self {
        Self {
            control,
            tx,
            bytes_done: AtomicU64::new(0),
            items_done: AtomicU64::new(0),
            bytes_total: AtomicU64::new(initial_total),
            last_emit: Mutex::new(std::time::Instant::now()),
        }
    }

    fn is_canceled(&self) -> bool {
        self.control.as_ref().map(|c| c.is_canceled()).unwrap_or(false)
    }

    fn record_item(&self, bytes: u64, path: &Path) {
        let done = self.bytes_done.fetch_add(bytes, Ordering::Relaxed) + bytes;
        let items = self.items_done.fetch_add(1, Ordering::Relaxed) + 1;

        if (items & 0x7F) == 0 {
            if let Some(ref tx) = self.tx {
                let mut should_emit = false;
                if let Ok(mut last) = self.last_emit.try_lock() {
                    if last.elapsed() >= std::time::Duration::from_millis(50) {
                        *last = std::time::Instant::now();
                        should_emit = true;
                    }
                }
                if should_emit {
                    let mut total = self.bytes_total.load(Ordering::Relaxed);
                    if done >= total {
                        total = done.saturating_mul(105) / 100;
                        self.bytes_total.store(total, Ordering::Relaxed);
                    }
                    let _ = tx.send(SpaceProgress {
                        bytes_done: done,
                        bytes_total: total,
                        items_done: items,
                        current_path: path.display().to_string(),
                    });
                }
            }
        }
    }

    fn finish(&self, final_bytes: u64) {
        if let Some(ref tx) = self.tx {
            let items = self.items_done.load(Ordering::Relaxed);
            let _ = tx.send(SpaceProgress {
                bytes_done: final_bytes,
                bytes_total: final_bytes,
                items_done: items,
                current_path: "Complete".into(),
            });
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceReport {
    pub root: PathBuf,
    pub total: u64,
    pub children: Vec<SpaceNode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletionUnit {
    pub path: PathBuf,
    pub size: u64,
    pub removable_leaves_count: u64,
}

pub const SPACE_LENS_BUBBLE_THRESHOLD: f32 = 0.02;

pub fn computer_root() -> PathBuf {
    let data = PathBuf::from("/System/Volumes/Data");
    if data.is_dir() {
        data
    } else {
        PathBuf::from("/")
    }
}

pub fn normalize_space_path(path: &str) -> String {
    let trimmed = path.trim();
    let candidate = PathBuf::from(trimmed);
    std::fs::canonicalize(&candidate)
        .map(|resolved| resolved.display().to_string())
        .unwrap_or_else(|_| trimmed.to_string())
}

/// Builds the full entity tree under `scan_root` once (up to four subtrees at a time).
pub async fn scan_space_volume(scan_root: PathBuf) -> SpaceVolumeScan {
    scan_space_volume_with_progress(scan_root, None, None).await
}

pub async fn scan_space_volume_with_progress(
    scan_root: PathBuf,
    control: Option<Arc<ExecutionControl>>,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<SpaceProgress>>,
) -> SpaceVolumeScan {
    scan_space_volume_with_options(scan_root, control, progress_tx, Vec::new()).await
}

pub async fn scan_space_volume_with_options(
    scan_root: PathBuf,
    control: Option<Arc<ExecutionControl>>,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<SpaceProgress>>,
    shallow_dirs: Vec<String>,
) -> SpaceVolumeScan {
    scan_space_volume_with_config(
        scan_root,
        control,
        progress_tx,
        SpaceScanOptions::with_defaults(shallow_dirs),
    )
    .await
}

pub async fn scan_space_volume_with_config(
    scan_root: PathBuf,
    control: Option<Arc<ExecutionControl>>,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<SpaceProgress>>,
    options: SpaceScanOptions,
) -> SpaceVolumeScan {
    let scan_root = PathBuf::from(normalize_space_path(&scan_root.display().to_string()));
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let shallow_dirs = if options.use_default_excludes_when_empty {
        effective_shallow_dir_names(&options.shallow_dirs)
    } else {
        options
            .shallow_dirs
            .iter()
            .map(|s| s.trim().trim_matches('/').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    };
    let task = Arc::new(create_scan_task_with_options(
        &home,
        shallow_dirs,
        options.unlimited_resources,
    ));
    let root_dev = std::fs::symlink_metadata(&scan_root).map(|meta| meta.st_dev()).unwrap_or(0);
    let seen = Arc::new(Mutex::new(HashSet::new()));
    let scan_for_task = scan_root.clone();
    let task_bg = Arc::clone(&task);
    let seen_bg = Arc::clone(&seen);
    let home_clone = home.clone();
    let root = tokio::task::spawn_blocking(move || {
        let _scan_serial = match SPACE_SCAN_SERIAL.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if control
            .as_ref()
            .map(|c| c.is_canceled())
            .unwrap_or(false)
        {
            return SpaceEntity {
                path: scan_for_task.clone(),
                bytes: 0,
                is_directory: true,
                size_only: false,
                is_purgeable: false,
                cloud: CloudStatus::NotCloud,
                leaves: 0,
                modified: None,
                children: Vec::new(),
            };
        }
        let vol_used = volume_used_bytes(&scan_for_task).unwrap_or(250 * 1024 * 1024 * 1024);
        let initial_total = if scan_for_task == Path::new("/") || scan_for_task == computer_root() {
            vol_used
        } else if scan_for_task.starts_with(&home_clone) {
            (vol_used * 60) / 100
        } else {
            vol_used / 3
        };
        let tracker = Arc::new(ProgressTracker::new(control, progress_tx, initial_total));
        let built = build_root_entity(scan_for_task.clone(), root_dev, &task_bg, seen_bg, &tracker);
        if tracker.is_canceled() {
            return SpaceEntity {
                path: scan_for_task,
                bytes: 0,
                is_directory: true,
                size_only: false,
                is_purgeable: false,
                cloud: CloudStatus::NotCloud,
                leaves: 0,
                modified: None,
                children: Vec::new(),
            };
        }
        built
    })
    .await
    .unwrap_or_else(|_| SpaceEntity {
        path: scan_root.clone(),
        bytes: 0,
        is_directory: true,
        size_only: false,
        is_purgeable: false,
        cloud: CloudStatus::NotCloud,
        leaves: 0,
        modified: None,
        children: Vec::new(),
    });
    new_volume(scan_root, root)
}

fn new_volume(scan_root: PathBuf, root: SpaceEntity) -> SpaceVolumeScan {
    SpaceVolumeScan { scan_root, root }
}

/// One folder already in the scanned tree. Children stay in the tree; the UI borrows them.
pub struct SpaceFolder<'a> {
    pub path: &'a Path,
    pub total: u64,
    pub children: &'a [SpaceEntity],
}

pub fn space_folder<'a>(volume: &'a SpaceVolumeScan, folder: &Path) -> Option<SpaceFolder<'a>> {
    let node = find_entity_in_volume(volume, folder)?;
    Some(SpaceFolder {
        path: &node.path,
        total: node.bytes,
        children: &node.children,
    })
}
pub fn space_report_at(volume: &SpaceVolumeScan, folder: &Path) -> Option<SpaceReport> {
    let node = find_entity_in_volume(volume, folder)?;
    let root = node.path.clone();
    let mut children: Vec<SpaceNode> = node.children.iter().map(entity_to_node).collect();
    children.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    children.retain(|entry| entry.bytes > 0 || entry.is_directory);
    let total = sum_bytes(&children);
    Some(SpaceReport {
        root,
        total,
        children,
    })
}

pub fn volume_contains(volume: &SpaceVolumeScan, folder: &Path) -> bool {
    find_entity_in_volume(volume, folder).is_some()
}

/// Desktop, Downloads, and Documents are TCC-protected even when FDA is off.
pub fn home_folder_access(home: &Path) -> AccessStatus {
    let mut status = AccessStatus::Granted;
    for name in ["Desktop", "Downloads", "Documents"] {
        match folder_access(&home.join(name)) {
            AccessStatus::Denied => return AccessStatus::Denied,
            AccessStatus::Unknown => status = AccessStatus::Unknown,
            AccessStatus::Granted => {}
        }
    }
    status
}

pub async fn scan_space(root: PathBuf) -> SpaceReport {
    let volume = scan_space_volume(root).await;
    let at = volume.scan_root.clone();
    space_report_at(&volume, &at).unwrap_or(SpaceReport {
        root: at,
        total: 0,
        children: Vec::new(),
    })
}

#[cfg(test)]
fn create_scan_task(home: &Path, shallow_dirs: Vec<String>) -> ScanTask {
    create_scan_task_with_options(home, shallow_dirs, false)
}

fn create_scan_task_with_options(
    home: &Path,
    shallow_dirs: Vec<String>,
    unlimited_resources: bool,
) -> ScanTask {
    let reminders = home.join("Library/Reminders");
    let fda_granted = folder_access(&reminders) == AccessStatus::Granted
        || folder_access(&home.join("Library/Mail")) == AccessStatus::Granted;
    ScanTask {
        filter: PathFilter {
            custom_ignore_paths: HashSet::new(),
            reminders_path: if fda_granted { None } else { Some(reminders) },
        },
        strategy: CloudScannerStrategy::UrlUbiquitousKeys,
        shallow_dirs,
        mapped_dirs: Arc::new(AtomicUsize::new(0)),
        max_depth: if unlimited_resources {
            SPACE_MAP_UNLIMITED_MAX_DEPTH
        } else {
            SPACE_MAP_MAX_DEPTH
        },
        max_mapped_dirs: if unlimited_resources {
            usize::MAX
        } else {
            SPACE_MAP_MAX_DIRECTORY_NODES
        },
        max_sum_stack: if unlimited_resources {
            usize::MAX
        } else {
            SPACE_SUM_MAX_STACK
        },
        unlimited_resources,
    }
}

fn map_budget_exhausted(task: &ScanTask) -> bool {
    task.max_mapped_dirs != usize::MAX
        && task.mapped_dirs.load(Ordering::Relaxed) >= task.max_mapped_dirs
}

fn note_mapped_directory(task: &ScanTask) -> bool {
    if task.max_mapped_dirs == usize::MAX {
        task.mapped_dirs.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    let n = task.mapped_dirs.fetch_add(1, Ordering::Relaxed);
    n < task.max_mapped_dirs
}

/// Comma-separated folder basenames from Space Lens ("node_modules, .gradle, …").
pub fn parse_shallow_dir_names(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().trim_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn effective_shallow_dir_names(user: &[String]) -> Vec<String> {
    if user.is_empty() {
        return DEFAULT_SPACE_SHALLOW_DIR_NAMES
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
    }
    let mut names: HashSet<String> = HashSet::new();
    for entry in user {
        let clean = entry.trim().trim_matches('/').to_ascii_lowercase();
        if !clean.is_empty() {
            names.insert(clean);
        }
    }
    names.into_iter().collect()
}

/// Matches path against exclusion patterns (bare folder name, relative subpath, or absolute path).
/// Strict match: only matches the target directory itself, NEVER its parents or siblings.
pub fn is_shallow_path(path: &Path, shallow_patterns: &[String]) -> bool {
    let name_lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());

    let path_str_lower = path.to_string_lossy().to_ascii_lowercase();

    shallow_patterns.iter().any(|pattern| {
        let clean = pattern.trim().trim_matches('/').to_ascii_lowercase();
        if clean.is_empty() {
            return false;
        }

        if clean.contains('/') {
            let suffix = format!("/{}", clean);
            if path_str_lower == clean
                || path_str_lower == suffix
                || path_str_lower.ends_with(&suffix)
            {
                return true;
            }
            false
        } else {
            name_lower.as_deref() == Some(&clean)
        }
    })
}

/// True when this directory's final name is in the exclude list.
pub fn shallow_dir_basename_match(path: &Path, shallow_dirs: &[String]) -> bool {
    is_shallow_path(path, shallow_dirs)
}

pub fn shallow_dir_name_match(name: &str, shallow_dirs: &[String]) -> bool {
    let name_lower = name.to_ascii_lowercase();
    shallow_dirs.iter().any(|sh| {
        let clean = sh.trim().trim_matches('/').to_ascii_lowercase();
        !clean.is_empty() && name_lower == clean
    })
}

pub fn space_entry_size_only(volume: &SpaceVolumeScan, folder: &Path) -> bool {
    find_entity_in_volume(volume, folder)
        .map(|e| e.size_only)
        .unwrap_or(false)
}

fn is_shallow_dir(task: &ScanTask, path: &Path) -> bool {
    is_shallow_path(path, &task.shallow_dirs)
}

/// Total size without listing or mapping inner paths (single progress tick per excluded folder).
fn opaque_dir_sum(dir: &Path, tracker: &ProgressTracker, task: &ScanTask) -> (u64, u64) {
    tracker.record_item(0, dir);
    if let Some(kb) = dir_disk_usage_kb(dir) {
        return (kb.saturating_mul(1024), 0);
    }
    dir_sum_walk(dir, tracker, task, true)
}

#[cfg(unix)]
fn dir_disk_usage_kb(dir: &Path) -> Option<u64> {
    let output = Command::new("/usr/bin/du")
        .arg("-sk")
        .arg(dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout);
    line.split_whitespace()
        .next()
        .and_then(|s| s.parse::<u64>().ok())
}

#[cfg(not(unix))]
fn dir_disk_usage_kb(_dir: &Path) -> Option<u64> {
    None
}

fn dir_sum_walk(
    dir: &Path,
    tracker: &ProgressTracker,
    task: &ScanTask,
    silent: bool,
) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut leaves = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        if tracker.is_canceled() {
            break;
        }
        if stack.len() > task.max_sum_stack {
            break;
        }
        let entries = match std::fs::read_dir(&current) {
            Ok(e) => e,
            Err(_) => continue,
        };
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
                if is_shallow_dir(task, &p) {
                    let (nested_bytes, nested_leaves) = opaque_dir_sum(&p, tracker, task);
                    bytes = bytes.saturating_add(nested_bytes);
                    leaves = leaves.saturating_add(nested_leaves);
                } else {
                    stack.push(p);
                }
            } else {
                let file_bytes = allocated_bytes(&meta);
                bytes = bytes.saturating_add(file_bytes);
                leaves = leaves.saturating_add(1);
                if !silent {
                    tracker.record_item(file_bytes, &p);
                }
            }
        }
    }
    (bytes, leaves)
}

fn fast_dir_sum(dir: &Path, tracker: &ProgressTracker, task: &ScanTask) -> (u64, u64) {
    if is_shallow_dir(task, dir) {
        return opaque_dir_sum(dir, tracker, task);
    }
    if !tracker.is_canceled() {
        tracker.record_item(0, dir);
    }
    dir_sum_walk(dir, tracker, task, false)
}

fn build_root_entity(
    scan_root: PathBuf,
    root_dev: u64,
    task: &Arc<ScanTask>,
    seen: Arc<Mutex<HashSet<(u64, u64)>>>,
    tracker: &Arc<ProgressTracker>,
) -> SpaceEntity {
    if let Ok(meta) = std::fs::symlink_metadata(&scan_root) {
        if let Ok(mut guard) = seen.lock() {
            guard.insert((meta.st_dev(), meta.st_ino()));
        }
    }
    tracker.record_item(0, &scan_root);
    let entries = directory_entries(task, &scan_root);
    let mut children = build_children(entries, root_dev, task, &seen, tracker, 0);
    children.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    children.retain(|node| node.bytes > 0 || node.is_directory);
    children.shrink_to_fit();
    let bytes = children.iter().fold(0u64, |sum, child| sum.saturating_add(child.bytes));
    let leaves = children.iter().fold(0u64, |sum, child| sum.saturating_add(child.leaves));
    tracker.finish(bytes);
    SpaceEntity {
        path: scan_root.clone(),
        bytes,
        is_directory: true,
        size_only: false,
        is_purgeable: false,
        cloud: CloudStatus::NotCloud,
        leaves,
        modified: std::fs::symlink_metadata(&scan_root)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs()),
        children,
    }
}

fn directory_entries(task: &ScanTask, directory: &Path) -> Vec<PathBuf> {
    match std::fs::read_dir(directory) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| !ignored(&task.filter, path))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Child build: uses a bounded `std::thread::scope` worker pool at shallow levels
/// when `unlimited_resources` is enabled, sequential otherwise.
/// Lock ordering: `seen` is only acquired briefly and never held across I/O or other locks.
fn build_children(
    entries: Vec<PathBuf>,
    root_dev: u64,
    task: &Arc<ScanTask>,
    seen: &Arc<Mutex<HashSet<(u64, u64)>>>,
    tracker: &Arc<ProgressTracker>,
    depth: usize,
) -> Vec<SpaceEntity> {
    if entries.is_empty() || tracker.is_canceled() {
        return Vec::new();
    }
    if task.unlimited_resources && depth <= 1 && entries.len() > 1 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 64))
            .unwrap_or(4)
            .min(entries.len());
        let slots: Vec<Mutex<Option<SpaceEntity>>> =
            entries.iter().map(|_| Mutex::new(None)).collect();
        let next_idx = AtomicUsize::new(0);
        let entries_ref = &entries;
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    if tracker.is_canceled() {
                        break;
                    }
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= entries_ref.len() {
                        break;
                    }
                    let path = entries_ref[i].clone();
                    let entity = build_entity(path, root_dev, task, seen, tracker, depth + 1);
                    if let Some(e) = entity {
                        let mut guard = match slots[i].lock() {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        *guard = Some(e);
                    }
                });
            }
        });
        return slots
            .into_iter()
            .filter_map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()))
            .collect();
    }
    entries
        .into_iter()
        .take_while(|_| !tracker.is_canceled())
        .filter_map(|path| {
            if tracker.is_canceled() {
                return None;
            }
            build_entity(path, root_dev, task, seen, tracker, depth + 1)
        })
        .collect()
}

fn build_entity(
    path: PathBuf,
    root_dev: u64,
    task: &Arc<ScanTask>,
    seen: &Arc<Mutex<HashSet<(u64, u64)>>>,
    tracker: &Arc<ProgressTracker>,
    depth: usize,
) -> Option<SpaceEntity> {
    if tracker.is_canceled() {
        return None;
    }
    let meta = std::fs::symlink_metadata(&path).ok()?;
    let same_volume = meta.st_dev() == root_dev;
    let is_link = meta.file_type().is_symlink();
    // Do not follow symlinks as directories: avoids loops and duplicated stats!
    let is_directory = same_volume && meta.is_dir() && !is_link;
    let nlink = meta.st_nlink();
    let cloud = cloud_status(
        task.strategy,
        path_is_ubiquitous(&path),
        meta.st_flags() & SF_DATALESS != 0,
        meta.st_flags(),
    );
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs());

    if !same_volume {
        tracker.record_item(0, &path);
        return Some(SpaceEntity {
            path,
            bytes: 0,
            is_directory,
            size_only: false,
            is_purgeable: false,
            cloud,
            leaves: 0,
            modified,
            children: Vec::new(),
        });
    }

    if is_directory {
        tracker.record_item(0, &path);
        let id = (meta.st_dev(), meta.st_ino());
        {
            let mut guard = match seen.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if !guard.insert(id) {
                return Some(SpaceEntity {
                    path,
                    bytes: 0,
                    is_directory: true,
                    size_only: false,
                    is_purgeable: false,
                    cloud,
                    leaves: 0,
                    modified,
                    children: Vec::new(),
                });
            }
        }

        // If directory matches exclusion list:
        // Record its total size but do not dive deeper into child trees.
        if is_shallow_dir(task, &path) {
            let (bytes, leaves) = fast_dir_sum(&path, tracker, task);
            return Some(SpaceEntity {
                path,
                bytes,
                is_directory: true,
                size_only: true,
                is_purgeable: false,
                cloud,
                leaves,
                modified,
                children: Vec::new(),
            });
        }

        let collapse_depth = depth >= task.max_depth;
        let collapse_budget = map_budget_exhausted(task);
        if collapse_depth || collapse_budget {
            let (bytes, leaves) = fast_dir_sum(&path, tracker, task);
            return Some(SpaceEntity {
                path,
                bytes,
                is_directory: true,
                size_only: false,
                is_purgeable: false,
                cloud,
                leaves,
                modified,
                children: Vec::new(),
            });
        }

        if !note_mapped_directory(task) {
            let (bytes, leaves) = fast_dir_sum(&path, tracker, task);
            return Some(SpaceEntity {
                path,
                bytes,
                is_directory: true,
                size_only: false,
                is_purgeable: false,
                cloud,
                leaves,
                modified,
                children: Vec::new(),
            });
        }

        let entries = directory_entries(task, &path);
        let mut children = build_children(entries, root_dev, task, seen, tracker, depth);
        children.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        children.retain(|node| node.bytes > 0 || node.is_directory);
        children.shrink_to_fit();
        let bytes = children.iter().fold(0u64, |sum, child| sum.saturating_add(child.bytes));
        let leaves = children.iter().fold(0u64, |sum, child| sum.saturating_add(child.leaves));
        return Some(SpaceEntity {
            path,
            bytes,
            is_directory: true,
            size_only: false,
            is_purgeable: false,
            cloud,
            leaves,
            modified,
            children,
        });
    }

    // Only lock `seen` if file has hard links (nlink > 1) to avoid duplicate counting.
    // Files with nlink <= 1 cannot appear under multiple paths, skipping lock contention.
    if nlink > 1 {
        let id = (meta.st_dev(), meta.st_ino());
        let inserted = match seen.lock() {
            Ok(mut g) => g.insert(id),
            Err(poisoned) => poisoned.into_inner().insert(id),
        };
        if !inserted {
            return Some(SpaceEntity {
                path,
                bytes: 0,
                is_directory: false,
                size_only: false,
                is_purgeable: false,
                cloud,
                leaves: 0,
                modified,
                children: Vec::new(),
            });
        }
    }
    let (leaves, _) = leaf_count(false, cloud);
    let bytes = allocated_bytes(&meta);
    tracker.record_item(bytes, &path);
    Some(SpaceEntity {
        path,
        bytes,
        is_directory: false,
        size_only: false,
        is_purgeable: false,
        cloud,
        leaves,
        modified,
        children: Vec::new(),
    })
}

fn entity_to_node(entity: &SpaceEntity) -> SpaceNode {
    SpaceNode {
        path: entity.path.clone(),
        bytes: entity.bytes,
        is_directory: entity.is_directory,
        size_only: entity.size_only,
        is_purgeable: entity.is_purgeable,
        cloud: entity.cloud,
        leaves: entity.leaves,
        modified: entity.modified,
    }
}

fn push_alias(aliases: &mut Vec<PathBuf>, path: PathBuf) {
    if !aliases.iter().any(|existing| existing == &path) {
        aliases.push(path);
    }
}

fn home_data_context() -> (PathBuf, PathBuf) {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if home.as_os_str().is_empty() {
        return (PathBuf::new(), PathBuf::new());
    }
    let data = computer_root();
    let user = home.file_name().map(PathBuf::from).unwrap_or_default();
    let data_home = data.join("Users").join(&user);
    (home, data_home)
}

fn path_aliases(path: &Path) -> Vec<PathBuf> {
    let (home, data_home) = home_data_context();
    let mut aliases = vec![path.to_path_buf()];
    if !home.as_os_str().is_empty() {
        if let Ok(rest) = path.strip_prefix(&home) {
            push_alias(&mut aliases, data_home.join(rest));
        } else if let Ok(rest) = path.strip_prefix(&data_home) {
            push_alias(&mut aliases, home.join(rest));
        }
    }
    let computer = computer_root();
    if path == Path::new("/") {
        push_alias(&mut aliases, computer.clone());
    } else if path == computer {
        push_alias(&mut aliases, PathBuf::from("/"));
    } else if let Ok(rest) = path.strip_prefix(&computer) {
        push_alias(&mut aliases, Path::new("/").join(rest));
    } else if let Ok(rest) = path.strip_prefix("/") {
        push_alias(&mut aliases, computer.join(rest));
    }
    aliases
}

fn find_entity_in_volume<'a>(volume: &'a SpaceVolumeScan, folder: &Path) -> Option<&'a SpaceEntity> {
    let root_aliases = path_aliases(&volume.root.path);
    for alias in path_aliases(folder) {
        if alias == volume.scan_root || root_aliases.contains(&alias) {
            return Some(&volume.root);
        }
        for root_alias in &root_aliases {
            if let Ok(rel) = alias.strip_prefix(root_alias) {
                let mut cur = &volume.root;
                let mut matched = true;
                for comp in rel.components() {
                    if let Some(next) = cur
                        .children
                        .iter()
                        .find(|c| c.path.file_name() == Some(comp.as_os_str()))
                    {
                        cur = next;
                    } else {
                        matched = false;
                        break;
                    }
                }
                if matched {
                    return Some(cur);
                }
            }
        }
    }
    None
}

fn leaf_count(is_purgeable: bool, cloud: CloudStatus) -> (u64, u64) {
    if is_purgeable {
        return (0, 0);
    }
    let removable = u64::from(cloud != CloudStatus::CloudEvicted);
    (1, removable)
}

fn sum_bytes(children: &[SpaceNode]) -> u64 {
    children.iter().fold(0u64, |sum, node| sum.saturating_add(node.bytes))
}

pub fn cloud_status(
    strategy: CloudScannerStrategy,
    is_ubiquitous: bool,
    not_downloaded: bool,
    st_flags: u32,
) -> CloudStatus {
    if strategy == CloudScannerStrategy::DatalessFlag {
        return if st_flags & SF_DATALESS != 0 {
            CloudStatus::CloudEvicted
        } else {
            CloudStatus::CloudLocal
        };
    }
    if !is_ubiquitous {
        CloudStatus::NotCloud
    } else if not_downloaded || st_flags & SF_DATALESS != 0 {
        CloudStatus::CloudEvicted
    } else {
        CloudStatus::CloudLocal
    }
}

fn path_is_ubiquitous(path: &Path) -> bool {
    path.components().any(|component| component.as_os_str() == "Mobile Documents")
}

fn ignored(filter: &PathFilter, path: &Path) -> bool {
    if filter.custom_ignore_paths.contains(path) {
        return true;
    }
    if filter
        .reminders_path
        .as_ref()
        .is_some_and(|reminders| path.starts_with(reminders))
    {
        return true;
    }
    ignored_nofollow(path)
}

fn ignored_nofollow(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if text == "/.nofollow" || text.starts_with("/.nofollow/") {
        return true;
    }
    // Never traverse into /Volumes mount loop (mounts back to Macintosh HD / other disks)
    if text == "/Volumes" || text.starts_with("/Volumes/") {
        return true;
    }
    // Never traverse into /System/Volumes/Data/Volumes (contains mount points)
    if text == "/System/Volumes/Data/Volumes" || text.starts_with("/System/Volumes/Data/Volumes/") {
        return true;
    }
    // Never traverse into other /System/Volumes mount points (Preboot, VM, Update, etc.)
    // Note: /System/Volumes/Data itself is the primary data root on macOS
    if text == "/System/Volumes"
        || (text.starts_with("/System/Volumes/") && !text.starts_with("/System/Volumes/Data"))
    {
        return true;
    }
    // Pseudo filesystems and automounters
    if text == "/dev" || text.starts_with("/dev/")
        || text == "/net" || text.starts_with("/net/")
        || text == "/home" || text.starts_with("/home/")
    {
        return true;
    }
    // Internal volume mounts or firmlink loops anywhere in path
    if text.contains("/Volumes/Macintosh HD") || text.contains("/Data/Volumes") {
        return true;
    }
    // System index and metadata caches
    if text.starts_with("/.Spotlight-V100")
        || text.starts_with("/.DocumentRevisions-V100")
        || text.starts_with("/.fseventsd")
        || text.starts_with("/.PKInstallSandboxManager")
        || text.starts_with("/.vol")
        || text.starts_with("/.MobileBackups")
        || text.starts_with("/.timemachine")
    {
        return true;
    }
    false
}

fn allocated_bytes(meta: &std::fs::Metadata) -> u64 {
    meta.st_blocks().saturating_mul(512)
}

pub fn deletion_units(nodes: &[SpaceNode], should_spare: impl Fn(&SpaceNode) -> bool) -> Vec<DeletionUnit> {
    nodes
        .iter()
        .filter(|node| !should_spare(node) && !node.is_directory)
        .map(|node| DeletionUnit {
            path: node.path.clone(),
            size: node.bytes,
            removable_leaves_count: u64::from(node.cloud != CloudStatus::CloudEvicted && !node.is_purgeable),
        })
        .collect()
}

pub fn is_spared(path: &Path, home: &Path) -> bool {
    if path.is_dir() {
        return true;
    }
    let text = path.to_string_lossy();
    text.starts_with("/System")
        || text.starts_with("/usr")
        || text.starts_with("/bin")
        || text.starts_with("/sbin")
        || text.starts_with("/Library")
        || path.starts_with(home.join("Library"))
}

pub fn is_system_protected_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let blocked = [
        "/System", "/usr", "/bin", "/sbin", "/Library", "/private", "/dev", "/net", "/Volumes",
    ];
    if path == Path::new("/") {
        return true;
    }
    blocked
        .iter()
        .any(|prefix| text == *prefix || text.starts_with(&format!("{prefix}/")))
}

pub fn trash_selected(root: &Path, home: &Path, paths: &[PathBuf]) -> Result<usize, String> {
    let root_aliases = path_aliases(root);
    let home_aliases = path_aliases(home);
    let mut moved = 0usize;
    let mut last_err = None;
    for path in paths {
        if !path.exists() {
            continue;
        }
        let target_aliases = path_aliases(path);
        let under_root = target_aliases.iter().any(|t| {
            root_aliases
                .iter()
                .any(|r| t.starts_with(r) && t != r)
        });
        let is_home = target_aliases.iter().any(|t| home_aliases.contains(t));
        if !under_root || is_home || is_system_protected_path(path) {
            continue;
        }
        match finder_trash(path) {
            Ok(()) => moved += 1,
            Err(err) => last_err = Some(err),
        }
    }
    if moved == 0 {
        Err(last_err.unwrap_or_else(|| "nothing removable was selected".into()))
    } else {
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_alias_finds_data_volume_path() {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        if home.as_os_str().is_empty() {
            return;
        }
        let user = home.file_name().unwrap();
        let data_home = computer_root().join("Users").join(user);
        if !data_home.is_dir() {
            return;
        }
        let entity = SpaceEntity {
            path: data_home.join("Desktop"),
            bytes: 42,
            is_directory: true,
            size_only: false,
            is_purgeable: false,
            cloud: CloudStatus::NotCloud,
            leaves: 1,
            modified: None,
            children: vec![],
        };
        let root = SpaceEntity {
            path: data_home.clone(),
            bytes: 42,
            is_directory: true,
            size_only: false,
            is_purgeable: false,
            cloud: CloudStatus::NotCloud,
            leaves: 1,
            modified: None,
            children: vec![entity],
        };
        let desktop = data_home.join("Desktop");
        let volume = new_volume(data_home, root);
        let report = space_report_at(&volume, &home.join("Desktop")).expect("alias lookup");
        assert_eq!(report.root, desktop);
    }

    #[test]
    fn cached_report_matches_drill_down() {
        let dir = std::env::temp_dir().join(format!("rust_utility_space_cache_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/b.txt"), vec![b'x'; 4096]).unwrap();

        let root_dev = std::fs::symlink_metadata(&dir).unwrap().st_dev();
        let task = Arc::new(create_scan_task(Path::new("/tmp"), Vec::new()));
        let seen = Arc::new(Mutex::new(HashSet::new()));
        let tracker = Arc::new(ProgressTracker::new(None, None, 4096));
        let sub = build_entity(dir.join("sub"), root_dev, &task, &seen, &tracker, 0).unwrap();
        let root = SpaceEntity {
            path: dir.clone(),
            bytes: sub.bytes,
            is_directory: true,
            size_only: false,
            is_purgeable: false,
            cloud: CloudStatus::NotCloud,
            leaves: sub.leaves,
            modified: None,
            children: vec![sub],
        };
        let volume = new_volume(dir.clone(), root);
        let top = space_report_at(&volume, &dir).unwrap();
        assert_eq!(top.children.len(), 1);
        let nested = space_report_at(&volume, &dir.join("sub")).unwrap();
        assert_eq!(nested.children.len(), 1);
        assert!(nested.children[0].bytes >= 4096);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn scan_sums_a_nested_file_and_skips_root_nofollow() {
        let dir = std::env::temp_dir().join(format!("rust_utility_space_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/b.txt"), vec![b'x'; 8192]).unwrap();
        let report = scan_space(dir.clone()).await;
        let sub = report.children.iter().find(|node| node.path.ends_with("sub")).unwrap();
        assert!(sub.is_directory);
        assert!(sub.bytes >= 8192);
        assert_eq!(sub.leaves, 1);
        assert_eq!(report.total, sub.bytes);
        assert!(ignored_nofollow(Path::new("/.nofollow/item")));
        assert!(ignored_nofollow(Path::new("/Volumes")));
        assert!(ignored_nofollow(Path::new("/System/Volumes")));
        assert!(ignored_nofollow(Path::new("/System/Volumes/Data/Volumes/Macintosh HD")));
        assert!(!ignored_nofollow(Path::new("/System/Volumes/Data/Applications")));
        assert!(!ignored_nofollow(Path::new("/System/Volumes/Data/Users")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn symlink_directory_not_followed_as_directory() {
        let dir = std::env::temp_dir().join(format!("rust_utility_space_sym_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("file.txt"), b"hello").unwrap();
        // Symlink pointing back to dir
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&sub, dir.join("link_to_sub"));

        let root_dev = std::fs::symlink_metadata(&dir).unwrap().st_dev();
        let task = Arc::new(create_scan_task(Path::new("/tmp"), Vec::new()));
        let seen = Arc::new(Mutex::new(HashSet::new()));
        let tracker = Arc::new(ProgressTracker::new(None, None, 4096));
        let entity = build_entity(dir.join("link_to_sub"), root_dev, &task, &seen, &tracker, 0);
        if let Some(e) = entity {
            assert!(!e.is_directory, "Symlink to directory must not be marked as is_directory");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn scan_aborts_on_execution_control_cancellation() {
        let dir = std::env::temp_dir().join(format!("rust_utility_space_cancel_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..10 {
            std::fs::write(dir.join(format!("file_{i}.txt")), vec![b'a'; 1024]).unwrap();
        }

        let control = Arc::new(crate::ExecutionControl::new());
        control.cancel(); // Pre-cancel

        let volume = scan_space_volume_with_progress(dir.clone(), Some(control), None).await;
        // Even if some or no items got scanned, volume is returned safely without hanging
        let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        assert_eq!(volume.root.path, canonical);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn shallow_directory_sums_size_without_children() {
        let dir = std::env::temp_dir().join(format!("rust_utility_shallow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nm = dir.join("node_modules").join("nested");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(nm.join("file.bin"), vec![b'z'; 8192]).unwrap();

        let volume = scan_space_volume_with_options(
            dir.clone(),
            None,
            None,
            vec!["node_modules".to_string()],
        )
        .await;

        let nm_entity = volume.root.children.iter().find(|c| c.path.ends_with("node_modules")).expect("node_modules exists");
        assert!(nm_entity.bytes >= 8192, "node_modules should contain its full size");
        assert!(nm_entity.size_only);
        assert!(nm_entity.children.is_empty(), "node_modules should NOT have children in tree");
        assert!(
            effective_shallow_dir_names(&[]).iter().any(|n| n == "node_modules"),
            "defaults must always include node_modules"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn excluded_dir_does_not_exclude_parent_or_siblings() {
        let dir = std::env::temp_dir().join(format!("rust_utility_parent_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let parent = dir.join("parent1");
        let c1 = parent.join("c1");
        let c2 = parent.join("c2");
        let c3 = parent.join("c3");
        let nm = parent.join("node_modules");

        std::fs::create_dir_all(&c1).unwrap();
        std::fs::create_dir_all(&c2).unwrap();
        std::fs::create_dir_all(&c3).unwrap();
        std::fs::create_dir_all(&nm).unwrap();

        std::fs::write(c1.join("file1.bin"), vec![b'1'; 1024]).unwrap();
        std::fs::write(c2.join("file2.bin"), vec![b'2'; 2048]).unwrap();
        std::fs::write(c3.join("file3.bin"), vec![b'3'; 3072]).unwrap();
        std::fs::write(nm.join("pkg.bin"), vec![b'9'; 4096]).unwrap();

        let volume = scan_space_volume_with_options(
            dir.clone(),
            None,
            None,
            vec!["node_modules".to_string()],
        )
        .await;

        let parent_node = volume.root.children.iter().find(|c| c.path.ends_with("parent1")).expect("parent1 exists");
        assert!(!parent_node.size_only, "parent1 must NOT be labeled size_only");
        assert_eq!(parent_node.children.len(), 4, "parent1 must contain all 4 children (c1, c2, c3, node_modules)");

        let c1_node = parent_node.children.iter().find(|c| c.path.ends_with("c1")).expect("c1 exists");
        assert!(!c1_node.size_only, "c1 must NOT be size_only");
        assert!(!c1_node.children.is_empty(), "c1 children must be dived into");

        let c2_node = parent_node.children.iter().find(|c| c.path.ends_with("c2")).expect("c2 exists");
        assert!(!c2_node.size_only, "c2 must NOT be size_only");

        let c3_node = parent_node.children.iter().find(|c| c.path.ends_with("c3")).expect("c3 exists");
        assert!(!c3_node.size_only, "c3 must NOT be size_only");

        let nm_node = parent_node.children.iter().find(|c| c.path.ends_with("node_modules")).expect("node_modules exists");
        assert!(nm_node.size_only, "node_modules MUST be size_only");
        assert!(nm_node.children.is_empty(), "node_modules must NOT have children mapped");
        assert!(nm_node.bytes >= 4096, "node_modules size must be counted");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_shallow_path_matching_rules() {
        let patterns = vec!["node_modules".to_string(), "parent1/cache".to_string()];

        assert!(is_shallow_path(Path::new("/Users/test/node_modules"), &patterns));
        assert!(is_shallow_path(Path::new("/Users/test/parent1/node_modules"), &patterns));
        assert!(is_shallow_path(Path::new("/Users/test/parent1/cache"), &patterns));

        // Parent must NOT match
        assert!(!is_shallow_path(Path::new("/Users/test/parent1"), &patterns));
        // Siblings must NOT match
        assert!(!is_shallow_path(Path::new("/Users/test/parent1/c1"), &patterns));
        assert!(!is_shallow_path(Path::new("/Users/test/parent1/c2"), &patterns));
        assert!(!is_shallow_path(Path::new("/Users/test/parent1/c3"), &patterns));
        // Substrings must NOT match bare name
        assert!(!is_shallow_path(Path::new("/Users/test/node_modules_backup"), &patterns));
        assert!(!is_shallow_path(Path::new("/Users/test/my-node_modules"), &patterns));
        // Subpath pattern must enforce segment boundary
        assert!(!is_shallow_path(Path::new("/Users/test/myparent1/cache"), &patterns));
    }

    #[tokio::test]
    async fn empty_excludes_with_flag_maps_default_named_dirs() {
        let dir = std::env::temp_dir().join(format!("rust_utility_nodefault_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let build_dir = dir.join("build");
        std::fs::create_dir_all(&build_dir).unwrap();
        std::fs::write(build_dir.join("artifact.bin"), vec![b'a'; 4096]).unwrap();

        let opts = SpaceScanOptions {
            shallow_dirs: Vec::new(),
            unlimited_resources: true,
            use_default_excludes_when_empty: false,
        };
        let vol = scan_space_volume_with_config(dir.clone(), None, None, opts).await;
        let build_node = vol.root.children.iter().find(|c| c.path.ends_with("build")).expect("build exists");
        assert!(!build_node.size_only, "build must NOT be size_only when excludes are empty");
        assert!(!build_node.children.is_empty(), "build children must be mapped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lookup_builds_for_deep_chain_without_recursion() {
        let mut path = PathBuf::from("/tmp/space_deep_chain");
        let leaf_bytes = 4096u64;
        let mut entity = SpaceEntity {
            path: path.join("leaf"),
            bytes: leaf_bytes,
            is_directory: false,
            size_only: false,
            is_purgeable: false,
            cloud: CloudStatus::NotCloud,
            leaves: 1,
            modified: None,
            children: Vec::new(),
        };
        for i in (0..220).rev() {
            path = path.join(format!("seg{i}"));
            entity = SpaceEntity {
                path: path.clone(),
                bytes: entity.bytes,
                is_directory: true,
                size_only: false,
                is_purgeable: false,
                cloud: CloudStatus::NotCloud,
                leaves: entity.leaves,
                modified: None,
                children: vec![entity],
            };
        }
        let root_path = PathBuf::from("/tmp/space_deep_chain");
        let vol = new_volume(root_path.clone(), entity);
        assert!(find_entity_in_volume(&vol, &path).is_some());
    }

    #[test]
    fn computer_root_aliases_and_root_lookup() {
        let comp = computer_root();
        let slash_aliases = path_aliases(Path::new("/"));
        assert!(slash_aliases.contains(&comp));

        let comp_aliases = path_aliases(&comp);
        assert!(comp_aliases.contains(&PathBuf::from("/")));

        let dummy_root = SpaceEntity {
            path: comp.clone(),
            bytes: 1000,
            is_directory: true,
            size_only: false,
            is_purgeable: false,
            cloud: CloudStatus::NotCloud,
            leaves: 1,
            modified: None,
            children: Vec::new(),
        };
        let vol = new_volume(comp.clone(), dummy_root);
        assert!(find_entity_in_volume(&vol, &comp).is_some());
        assert!(find_entity_in_volume(&vol, Path::new("/")).is_some());

        let report_slash = space_report_at(&vol, Path::new("/"));
        assert!(report_slash.is_some());
        let report_comp = space_report_at(&vol, &comp);
        assert!(report_comp.is_some());
    }
}

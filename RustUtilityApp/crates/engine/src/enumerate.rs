use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::fs;
use tokio::sync::mpsc;

use crate::control::ExecutionControl;
use crate::error::ScanError;

#[derive(Clone, Debug)]
pub struct Chunk {
    pub paths: Vec<PathBuf>,
    pub finale: bool,
}

#[derive(Clone)]
pub struct WalkOptions {
    pub root: PathBuf,
    pub chunk_size: usize,
    pub follow_symlinks: bool,
    /// Return true to skip descending into a directory. Default behavior is to descend.
    pub skip_dir: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
}

impl WalkOptions {
    pub fn new(root: impl Into<PathBuf>, chunk_size: usize) -> Self {
        Self {
            root: root.into(),
            chunk_size: chunk_size.max(1),
            follow_symlinks: false,
            skip_dir: Arc::new(|_| false),
        }
    }
}

/// Depth-first walk. Directories are not emitted. Files are grouped into chunks.
/// The last chunk has `finale = true`, including an empty chunk when the tree has no files.
pub async fn walk(
    options: WalkOptions,
    control: &ExecutionControl,
    out: mpsc::Sender<Chunk>,
) -> Result<(), ScanError> {
    let mut stack = vec![options.root.clone()];
    let mut buf = Vec::with_capacity(options.chunk_size);
    let mut sent_any = false;

    while let Some(dir) = stack.pop() {
        control.checkpoint().await?;
        let mut entries = match fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(source) => return Err(ScanError::io(dir, source)),
        };
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|source| ScanError::io(&dir, source))?
        {
            control.checkpoint().await?;
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path).await {
                Ok(meta) => meta,
                Err(source) => return Err(ScanError::io(&path, source)),
            };
            let symlink = meta.file_type().is_symlink();
            if meta.is_dir() && (!symlink || options.follow_symlinks) {
                if !(options.skip_dir)(&path) {
                    stack.push(path);
                }
                continue;
            }
            buf.push(path);
            if buf.len() >= options.chunk_size {
                sent_any = true;
                out.send(Chunk {
                    paths: std::mem::take(&mut buf),
                    finale: false,
                })
                .await
                .map_err(|_| ScanError::Message("chunk channel closed".into()))?;
            }
        }
    }

    if !buf.is_empty() || !sent_any {
        out.send(Chunk {
            paths: buf,
            finale: true,
        })
        .await
        .map_err(|_| ScanError::Message("chunk channel closed".into()))?;
    } else {
        out.send(Chunk {
            paths: Vec::new(),
            finale: true,
        })
        .await
        .map_err(|_| ScanError::Message("chunk channel closed".into()))?;
    }
    Ok(())
}

/// Resilient depth-first walk that reports I/O errors via `on_error` and continues
/// traversing the remaining entries and directories. Only cancellation or a closed
/// chunk channel aborts the walk.
pub async fn walk_resilient<F>(
    options: WalkOptions,
    control: &ExecutionControl,
    out: mpsc::Sender<Chunk>,
    mut on_error: F,
) -> Result<(), ScanError>
where
    F: FnMut(ScanError),
{
    let mut stack = vec![options.root.clone()];
    let mut buf = Vec::with_capacity(options.chunk_size);
    let mut sent_any = false;

    while let Some(dir) = stack.pop() {
        control.checkpoint().await?;
        let mut entries = match fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(source) => {
                on_error(ScanError::io(&dir, source));
                continue;
            }
        };
        loop {
            control.checkpoint().await?;
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(source) => {
                    on_error(ScanError::io(&dir, source));
                    break;
                }
            };
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path).await {
                Ok(meta) => meta,
                Err(source) => {
                    on_error(ScanError::io(&path, source));
                    continue;
                }
            };
            let symlink = meta.file_type().is_symlink();
            if meta.is_dir() && (!symlink || options.follow_symlinks) {
                if !(options.skip_dir)(&path) {
                    stack.push(path);
                }
                continue;
            }
            buf.push(path);
            if buf.len() >= options.chunk_size {
                sent_any = true;
                out.send(Chunk {
                    paths: std::mem::take(&mut buf),
                    finale: false,
                })
                .await
                .map_err(|_| ScanError::Message("chunk channel closed".into()))?;
            }
        }
    }

    if !buf.is_empty() || !sent_any {
        out.send(Chunk {
            paths: buf,
            finale: true,
        })
        .await
        .map_err(|_| ScanError::Message("chunk channel closed".into()))?;
    } else {
        out.send(Chunk {
            paths: Vec::new(),
            finale: true,
        })
        .await
        .map_err(|_| ScanError::Message("chunk channel closed".into()))?;
    }
    Ok(())
}

/// Safe multi-core resilient walk using a bounded `std::thread::scope` worker pool,
/// `Mutex` + `Condvar` work queue, and an RAII active-worker guard so workers cannot
/// deadlock, leak, or hang on error/cancel/channel-close.
pub fn walk_resilient_parallel<F>(
    options: WalkOptions,
    control: Arc<ExecutionControl>,
    out: mpsc::Sender<Chunk>,
    workers: usize,
    on_error: F,
) -> Result<(), ScanError>
where
    F: Fn(ScanError) + Send + Sync,
{
    use std::sync::{Condvar, Mutex};

    struct QueueState {
        stack: Vec<PathBuf>,
        active: usize,
        aborted: bool,
    }

    struct ActiveGuard<'a> {
        state: &'a Mutex<QueueState>,
        cvar: &'a Condvar,
    }

    impl Drop for ActiveGuard<'_> {
        fn drop(&mut self) {
            let mut g = match self.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            g.active = g.active.saturating_sub(1);
            if g.stack.is_empty() && g.active == 0 {
                self.cvar.notify_all();
            } else if !g.stack.is_empty() || g.aborted {
                self.cvar.notify_all();
            }
        }
    }

    let worker_count = workers.max(1).min(64);
    let queue = Mutex::new(QueueState {
        stack: vec![options.root.clone()],
        active: 0,
        aborted: false,
    });
    let cvar = Condvar::new();
    let chunk_size = options.chunk_size.max(1);
    let follow_symlinks = options.follow_symlinks;
    let skip_dir = Arc::clone(&options.skip_dir);
    let on_error_ref = &on_error;

    std::thread::scope(|s| {
        for _ in 0..worker_count {
            let out_w = out.clone();
            let control_w = Arc::clone(&control);
            let skip_w = Arc::clone(&skip_dir);
            let queue_ref = &queue;
            let cvar_ref = &cvar;
            s.spawn(move || {
                let mut buf = Vec::with_capacity(chunk_size);
                loop {
                    let dir = {
                        let mut g = match queue_ref.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        loop {
                            if g.aborted || control_w.is_canceled() {
                                g.aborted = true;
                                cvar_ref.notify_all();
                                return;
                            }
                            if let Some(d) = g.stack.pop() {
                                g.active += 1;
                                break d;
                            }
                            if g.active == 0 {
                                cvar_ref.notify_all();
                                if !buf.is_empty() {
                                    let _ = out_w.blocking_send(Chunk {
                                        paths: std::mem::take(&mut buf),
                                        finale: false,
                                    });
                                }
                                return;
                            }
                            g = match cvar_ref.wait(g) {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                        }
                    };

                    let _guard = ActiveGuard {
                        state: queue_ref,
                        cvar: cvar_ref,
                    };

                    let entries = match std::fs::read_dir(&dir) {
                        Ok(e) => e,
                        Err(source) => {
                            on_error_ref(ScanError::io(&dir, source));
                            continue;
                        }
                    };

                    let mut subdirs = Vec::new();
                    for entry_res in entries {
                        if control_w.is_canceled() {
                            let mut g = match queue_ref.lock() {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                            g.aborted = true;
                            cvar_ref.notify_all();
                            return;
                        }
                        let entry = match entry_res {
                            Ok(e) => e,
                            Err(source) => {
                                on_error_ref(ScanError::io(&dir, source));
                                break;
                            }
                        };
                        let path = entry.path();
                        let meta = match std::fs::symlink_metadata(&path) {
                            Ok(m) => m,
                            Err(source) => {
                                on_error_ref(ScanError::io(&path, source));
                                continue;
                            }
                        };
                        let symlink = meta.file_type().is_symlink();
                        if meta.is_dir() && (!symlink || follow_symlinks) {
                            if !skip_w(&path) {
                                subdirs.push(path);
                            }
                            continue;
                        }
                        buf.push(path);
                        if buf.len() >= chunk_size {
                            if out_w
                                .blocking_send(Chunk {
                                    paths: std::mem::take(&mut buf),
                                    finale: false,
                                })
                                .is_err()
                            {
                                let mut g = match queue_ref.lock() {
                                    Ok(g) => g,
                                    Err(p) => p.into_inner(),
                                };
                                g.aborted = true;
                                cvar_ref.notify_all();
                                return;
                            }
                        }
                    }

                    if !subdirs.is_empty() {
                        let mut g = match queue_ref.lock() {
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

    if control.is_canceled() {
        return Err(ScanError::Canceled);
    }

    let _ = out
        .blocking_send(Chunk {
            paths: Vec::new(),
            finale: true,
        });
    Ok(())
}

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use crate::control::ExecutionControl;
use crate::detect::Detector;
use crate::enumerate::{self, WalkOptions};
use crate::error::ScanError;
use crate::event::ScanEvent;

#[derive(Clone, Debug)]
pub struct ScanConfig {
    pub root: PathBuf,
    pub chunk_size: usize,
    pub follow_symlinks: bool,
    pub check_concurrency: usize,
    pub exclude_dirs: Vec<String>,
    pub unlimited_resources: bool,
}

impl ScanConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            chunk_size: 64,
            follow_symlinks: false,
            check_concurrency: 8,
            exclude_dirs: Vec::new(),
            unlimited_resources: false,
        }
    }
}

/// Runs the walk, then checks each chunk. Does not delete anything.
pub async fn run_scan(
    config: ScanConfig,
    detector: Arc<dyn Detector>,
    control: Arc<ExecutionControl>,
    events: mpsc::Sender<ScanEvent>,
) {
    let mut scanned = 0u64;
    let mut detections = 0u64;
    let mut errors = 0u64;
    let walk_errors = Arc::new(AtomicU64::new(0));

    let unlimited = config.unlimited_resources;
    let effective_chunk = if unlimited {
        config.chunk_size.max(256)
    } else {
        config.chunk_size.max(1)
    };
    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let channel_cap = if unlimited { 32 } else { 4 };
    let (chunk_tx, mut chunk_rx) = mpsc::channel(channel_cap);
    let walk_control = Arc::clone(&control);
    let walk_events = events.clone();
    let walk_error_count = Arc::clone(&walk_errors);
    let exclude_dirs = config.exclude_dirs.clone();
    let walk_opts = WalkOptions {
        follow_symlinks: config.follow_symlinks,
        skip_dir: Arc::new(move |path: &std::path::Path| {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                let name_lower = name.to_ascii_lowercase();
                exclude_dirs.iter().any(|ex| {
                    let ex_clean = ex.trim().trim_matches('/').to_ascii_lowercase();
                    !ex_clean.is_empty() && name_lower == ex_clean
                })
            } else {
                false
            }
        }),
        ..WalkOptions::new(config.root.clone(), effective_chunk)
    };
    let walk = if unlimited {
        let workers = cpu_count.clamp(2, 64);
        tokio::task::spawn_blocking(move || {
            enumerate::walk_resilient_parallel(walk_opts, walk_control, chunk_tx, workers, |err| {
                walk_error_count.fetch_add(1, Ordering::Relaxed);
                let (path, message) = match err {
                    ScanError::Io { path, source } => (path, source.to_string()),
                    other => (PathBuf::new(), other.to_string()),
                };
                let _ = walk_events.try_send(ScanEvent::Error { path, message });
            })
        })
    } else {
        tokio::spawn(async move {
            enumerate::walk_resilient(walk_opts, &walk_control, chunk_tx, |err| {
                walk_error_count.fetch_add(1, Ordering::Relaxed);
                let (path, message) = match err {
                    ScanError::Io { path, source } => (path, source.to_string()),
                    other => (PathBuf::new(), other.to_string()),
                };
                let _ = walk_events.try_send(ScanEvent::Error { path, message });
            })
            .await
        })
    };

    let limit = if unlimited {
        (cpu_count * 4).clamp(16, 128)
    } else {
        config.check_concurrency.max(1)
    };
    let semaphore = Arc::new(Semaphore::new(limit));

    loop {
        let Some(chunk) = chunk_rx.recv().await else {
            break;
        };
        if chunk.paths.is_empty() {
            if chunk.finale {
                break;
            }
            continue;
        }

        let mut joins = JoinSet::new();
        for path in chunk.paths {
            if let Err(err) = control.checkpoint().await {
                let _ = events
                    .send(ScanEvent::Error {
                        path: config.root.clone(),
                        message: err.to_string(),
                    })
                    .await;
                joins.abort_all();
                let _ = walk.await;
                errors += walk_errors.load(Ordering::Relaxed);
                let _ = events
                    .send(ScanEvent::Finished {
                        scanned,
                        detections,
                        errors,
                    })
                    .await;
                return;
            }
            let permit = match semaphore.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => break,
            };
            let detector = Arc::clone(&detector);
            let control = Arc::clone(&control);
            let events = events.clone();
            joins.spawn(async move {
                let _permit = permit;
                check_one(path, detector, control, events).await
            });
        }

        while let Some(joined) = joins.join_next().await {
            match joined {
                Ok(Outcome {
                    scanned: s,
                    detections: d,
                    errors: e,
                    canceled,
                }) => {
                    scanned += s;
                    detections += d;
                    errors += e;
                    if canceled {
                        joins.abort_all();
                        let _ = walk.await;
                        errors += walk_errors.load(Ordering::Relaxed);
                        let _ = events
                            .send(ScanEvent::Finished {
                                scanned,
                                detections,
                                errors,
                            })
                            .await;
                        return;
                    }
                }
                Err(err) => {
                    errors += 1;
                    let _ = events
                        .send(ScanEvent::Error {
                            path: config.root.clone(),
                            message: err.to_string(),
                        })
                        .await;
                }
            }
        }
        if chunk.finale {
            break;
        }
    }

    match walk.await {
        Ok(Err(ScanError::Canceled)) => {}
        Ok(Err(err)) => {
            errors += 1;
            let _ = events
                .send(ScanEvent::Error {
                    path: config.root,
                    message: err.to_string(),
                })
                .await;
        }
        Err(join_err) => {
            errors += 1;
            let _ = events
                .send(ScanEvent::Error {
                    path: config.root,
                    message: format!("walk task failed: {join_err}"),
                })
                .await;
        }
        Ok(Ok(())) => {}
    }
    errors += walk_errors.load(Ordering::Relaxed);

    let _ = events
        .send(ScanEvent::Finished {
            scanned,
            detections,
            errors,
        })
        .await;
}

struct Outcome {
    scanned: u64,
    detections: u64,
    errors: u64,
    canceled: bool,
}

async fn check_one(
    path: PathBuf,
    detector: Arc<dyn Detector>,
    control: Arc<ExecutionControl>,
    events: mpsc::Sender<ScanEvent>,
) -> Outcome {
    if let Err(err) = control.checkpoint().await {
        let _ = events
            .send(ScanEvent::Error {
                path: path.clone(),
                message: err.to_string(),
            })
            .await;
        return Outcome {
            scanned: 0,
            detections: 0,
            errors: 0,
            canceled: true,
        };
    }
    match detector.check(&path).await {
        Ok(Some(hit)) => {
            let _ = events.send(ScanEvent::Detection(hit)).await;
            Outcome {
                scanned: 1,
                detections: 1,
                errors: 0,
                canceled: false,
            }
        }
        Ok(None) => {
            let _ = events
                .send(ScanEvent::Checked {
                    path,
                    size: 0,
                    extension: String::new(),
                })
                .await;
            Outcome {
                scanned: 1,
                detections: 0,
                errors: 0,
                canceled: false,
            }
        }
        Err(ScanError::Canceled) => Outcome {
            scanned: 0,
            detections: 0,
            errors: 0,
            canceled: true,
        },
        Err(err) => {
            let _ = events
                .send(ScanEvent::Error {
                    path: path.clone(),
                    message: err.to_string(),
                })
                .await;
            Outcome {
                scanned: 1,
                detections: 0,
                errors: 1,
                canceled: false,
            }
        }
    }
}

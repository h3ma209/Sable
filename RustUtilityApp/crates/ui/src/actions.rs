use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dioxus::prelude::*;
use engine::{
    append_scan_error_log, dev_junk_roots_with_options, find_duplicates_with_options,
    flush_dns_cache, folder_access, inspect_process_details, junk_roots_with_options,
    large_downloads_with_options, launch_agents, list_local_snapshots,
    local_cloud_folders_with_options, machine_sample, move_download_to_trash, move_root_to_trash,
    move_user_path_to_trash, prepare_and_scan_with_options, reindex_spotlight, remember_ignore,
    renice_process, resolve_duplicate_scan_root, run_care, run_scan,
    scan_space_volume_with_config, signal_process, signal_process_group, space_entry_size_only,
    space_report_at, spotlight_status, survey_leftovers, trash_duplicate_file, trash_selected,
    trash_threat as engine_trash_threat, volume_contains, computer_root, AccessStatus,
    ExecutionControl, MonitorAnalytics, ProcessSignal, TelemetryStore, ExtensionWatchDetector,
    ScanConfig, ScanEvent, SpaceProgress, SpaceReport, SpaceScanOptions,
};
use tokio::sync::mpsc;

use crate::state::{AppState, ConfirmKind, Notice, Screen, Tool};
use crate::util::{file_name, normalize_space_path, outcome};

pub fn arm(state: &mut AppState) {
    state.busy = true;
}

pub fn load(mut state: Signal<AppState>, screen: Screen) {
    state.write().loaded.insert(screen);
    match screen {
        Screen::Care => start_care(state),
        Screen::Cleanup => start_junk(state),
        Screen::Apps => load_apps(state),
        Screen::Performance => load_agents(state),
        Screen::Clutter => start_clutter(state),
        Screen::Cloud => start_cloud(state),
        Screen::Assistant => {
            refresh_monitor_meta(state);
            sample_machine(state);
        }
        Screen::Protection | Screen::Malware | Screen::Space => {}
        Screen::Duplicates => start_duplicates(state),
        Screen::Snapshots => start_snapshots(state),
    }
}

pub fn ensure_auto_load(state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let screen = state.read().screen;
    if screen.auto_loads() && !state.read().loaded.contains(&screen) {
        load(state, screen);
    }
}

pub fn finish_and_pump(mut state: Signal<AppState>) {
    state.write().finish();
    pump_care_queue(state);
}

#[allow(dead_code)]
pub fn dock_run(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let screen = state.read().screen;
    match screen {
        Screen::Care => run_checked_care(state),
        Screen::Clutter => {
            state.write().care_followups.clear();
            state.write().loaded.insert(Screen::Clutter);
            state.write().clutter.clear();
            start_clutter(state);
        }
        Screen::Apps => {
            state.write().care_followups.clear();
            load(state, Screen::Apps);
        }
        Screen::Performance => {
            state.write().care_followups.clear();
            load(state, Screen::Performance);
        }
        Screen::Space => {
            state.write().care_followups.clear();
            start_space(state, false);
        }
        _ => {}
    }
}

pub fn run_checked_care(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let picks = state.read().care_picks.clone();
    let threats_clear = state
        .read()
        .threat
        .as_ref()
        .is_some_and(|report| report.hits.is_empty());
    let mut jobs = Vec::new();
    if picks.contains(&Screen::Cleanup) {
        jobs.push(Screen::Cleanup);
    }
    if picks.contains(&Screen::Performance) {
        jobs.push(Screen::Performance);
    }
    if picks.contains(&Screen::Clutter) {
        jobs.push(Screen::Clutter);
    }
    if picks.contains(&Screen::Malware) && !threats_clear {
        jobs.push(Screen::Malware);
    }
    if jobs.is_empty() {
        state.write().notice = Some(Notice {
            ok: false,
            text: "Select at least one task.".into(),
            refresh: None,
        });
        return;
    }
    state.write().care_followups = jobs;
    pump_care_queue(state);
}

fn pump_care_queue(mut state: Signal<AppState>) {
    while !state.read().care_followups.is_empty() {
        let next = state.write().care_followups.remove(0);
        start_care_job(state, next);
        if state.read().busy {
            return;
        }
    }
}

fn start_care_job(mut state: Signal<AppState>, screen: Screen) {
    match screen {
        Screen::Cleanup => start_junk(state),
        Screen::Performance => load_agents(state),
        Screen::Apps => load_apps(state),
        Screen::Clutter => {
            state.write().loaded.insert(Screen::Clutter);
            state.write().clutter.clear();
            start_clutter(state);
        }
        Screen::Malware => start_threat(state),
        _ => {}
    }
}

pub fn start_care(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let report = run_care(home).await;
        {
            let mut s = state.write();
            if s.sample.is_none() {
                let mem_pct = if report.sample.total_memory > 0 {
                    report.sample.used_memory as f32 / report.sample.total_memory as f32
                } else {
                    0.0
                };
                crate::util::push_monitor_spark(
                    &mut s.monitor_spark_cpu,
                    report.sample.cpu_percent / 100.0,
                );
                crate::util::push_monitor_spark(&mut s.monitor_spark_mem, mem_pct);
                s.sample = Some(report.sample.clone());
            }
            s.access = report.access;
            s.care = Some(report);
        }
        finish_and_pump(state);
        if state.read().screen == Screen::Care
            && state.read().auto_poll_monitor
            && !state.read().busy
        {
            sample_machine(state);
        }
    });
}

pub fn start_junk(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    let unlimited = state.read().unlimited_resources;
    state.write().cleanup_selected.clear();
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let (general, dev) = tokio::task::spawn_blocking(move || {
            (
                junk_roots_with_options(&home, unlimited),
                dev_junk_roots_with_options(&home, unlimited),
            )
        })
        .await
        .unwrap_or_default();
        state.write().junk = general;
        state.write().dev_junk = dev;
        finish_and_pump(state);
    });
}

pub fn start_duplicates(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let root = resolve_duplicate_scan_root(&state.read().duplicates_root);
    let unlimited = state.read().unlimited_resources;
    state.write().duplicates_selected.clear();
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let report = tokio::task::spawn_blocking(move || find_duplicates_with_options(&root, unlimited))
            .await
            .unwrap_or_default();
        state.write().duplicates = Some(report);
        finish_and_pump(state);
    });
}

pub fn start_snapshots(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let report = tokio::task::spawn_blocking(|| list_local_snapshots(Path::new("/")))
            .await
            .unwrap_or_default();
        state.write().snapshots = Some(report);
        finish_and_pump(state);
    });
}

pub fn trash(mut state: Signal<AppState>, path: PathBuf) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let p = path.clone();
        let res = tokio::task::spawn_blocking(move || move_root_to_trash(&home, &p))
            .await
            .unwrap_or_else(|e| Err(format!("Task error: {e}")));
        let notice = match res {
            Ok(()) => {
                state.write().cleanup_selected.remove(&path);
                Notice {
                    ok: true,
                    text: format!(
                        "Moved \"{}\" to the Trash. Open the Trash to put it back.",
                        file_name(&path)
                    ),
                    refresh: Some(Screen::Cleanup),
                }
            }
            Err(err) => Notice {
                ok: false,
                text: err,
                refresh: None,
            },
        };
        apply_notice(state, notice);
    });
}

pub fn trash_roots(mut state: Signal<AppState>, paths: Vec<PathBuf>) {
    if state.read().busy || paths.is_empty() {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let (count, last_err) = tokio::task::spawn_blocking(move || {
            let mut count = 0;
            let mut last_err = None;
            for path in paths {
                match move_root_to_trash(&home, &path) {
                    Ok(()) => count += 1,
                    Err(e) => last_err = Some(e),
                }
            }
            (count, last_err)
        })
        .await
        .unwrap_or_else(|e| (0, Some(format!("Task error: {e}"))));
        let notice = if count > 0 {
            state.write().cleanup_selected.clear();
            Notice {
                ok: true,
                text: format!("Moved {count} folders to the Trash. Open Trash to put them back."),
                refresh: Some(Screen::Cleanup),
            }
        } else {
            Notice {
                ok: false,
                text: last_err.unwrap_or_else(|| "Failed to move folders to Trash.".into()),
                refresh: None,
            }
        };
        apply_notice(state, notice);
    });
}

pub fn load_agents(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let agents = tokio::task::spawn_blocking(move || launch_agents(&home))
            .await
            .unwrap_or_default();
        state.write().agents = agents;
        finish_and_pump(state);
    });
}

pub fn run_tool(mut state: Signal<AppState>, kind: Tool) {
    if state.read().busy {
        return;
    }
    arm(&mut state.write());
    state.write().status = "working";
    spawn(async move {
        let notice = match kind {
            Tool::Dns => outcome(flush_dns_cache(), "DNS cache cleared."),
            Tool::SpotlightStatus => outcome(spotlight_status(), "Spotlight status unavailable."),
            Tool::Reindex => outcome(reindex_spotlight(), "Spotlight is rebuilding its index."),
        };
        apply_notice(state, notice);
    });
}

pub fn start_clutter(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    let unlimited = state.read().unlimited_resources;
    state.write().clutter_selected.clear();
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let files = tokio::task::spawn_blocking(move || {
            large_downloads_with_options(&home, 50 * 1024 * 1024, unlimited)
        })
        .await
        .unwrap_or_default();
        state.write().clutter = files;
        finish_and_pump(state);
    });
}

pub fn trash_download(mut state: Signal<AppState>, path: PathBuf) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let p = path.clone();
        let res = tokio::task::spawn_blocking(move || move_download_to_trash(&home, &p))
            .await
            .unwrap_or_else(|e| Err(format!("Task error: {e}")));
        let notice = match res {
            Ok(()) => {
                let mut s = state.write();
                s.clutter.retain(|f| f.path != path);
                s.clutter_selected.remove(&path);
                Notice {
                    ok: true,
                    text: format!(
                        "Moved \"{}\" to the Trash. Open the Trash to put it back.",
                        file_name(&path)
                    ),
                    refresh: None,
                }
            }
            Err(err) => Notice {
                ok: false,
                text: err,
                refresh: None,
            },
        };
        apply_notice(state, notice);
    });
}

pub fn trash_downloads(mut state: Signal<AppState>, paths: Vec<PathBuf>) {
    if state.read().busy || paths.is_empty() {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let (removed, last_err) = tokio::task::spawn_blocking(move || {
            let mut removed = Vec::new();
            let mut last_err = None;
            for path in paths {
                match move_download_to_trash(&home, &path) {
                    Ok(()) => removed.push(path),
                    Err(e) => last_err = Some(e),
                }
            }
            (removed, last_err)
        })
        .await
        .unwrap_or_else(|e| (Vec::new(), Some(format!("Task error: {e}"))));
        let count = removed.len();
        let notice = if count > 0 {
            let mut s = state.write();
            s.clutter.retain(|f| !removed.contains(&f.path));
            for p in &removed {
                s.clutter_selected.remove(p);
            }
            Notice {
                ok: true,
                text: format!("Moved {count} download(s) to the Trash."),
                refresh: None,
            }
        } else {
            Notice {
                ok: false,
                text: last_err.unwrap_or_else(|| "Failed to move downloads to Trash.".into()),
                refresh: None,
            }
        };
        apply_notice(state, notice);
    });
}

pub fn trash_duplicates(mut state: Signal<AppState>, paths: Vec<PathBuf>) {
    if state.read().busy || paths.is_empty() {
        return;
    }
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let (removed, last_err) = tokio::task::spawn_blocking(move || {
            let mut removed = Vec::new();
            let mut last_err = None;
            for path in paths {
                match trash_duplicate_file(&path) {
                    Ok(()) => removed.push(path),
                    Err(e) => last_err = Some(e),
                }
            }
            (removed, last_err)
        })
        .await
        .unwrap_or_else(|e| (Vec::new(), Some(format!("Task error: {e}"))));
        let count = removed.len();
        let notice = if count > 0 {
            let mut s = state.write();
            if let Some(ref mut report) = s.duplicates {
                for group in &mut report.groups {
                    group.paths.retain(|p| !removed.contains(p));
                }
                report.groups.retain(|g| g.paths.len() > 1);
                report.wasted_bytes = report.groups.iter().fold(0u64, |acc, g| {
                    let copies = g.paths.len().saturating_sub(1) as u64;
                    acc.saturating_add(g.bytes.saturating_mul(copies))
                });
            }
            for p in &removed {
                s.duplicates_selected.remove(p);
            }
            Notice {
                ok: true,
                text: format!("Moved {count} duplicate file(s) to the Trash."),
                refresh: None,
            }
        } else {
            Notice {
                ok: false,
                text: last_err.unwrap_or_else(|| "Failed to move duplicates to Trash.".into()),
                refresh: None,
            }
        };
        apply_notice(state, notice);
    });
}

pub fn trash_detections(mut state: Signal<AppState>, paths: Vec<PathBuf>) {
    if state.read().busy || paths.is_empty() {
        return;
    }
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let (removed, last_err) = tokio::task::spawn_blocking(move || {
            let mut removed = Vec::new();
            let mut last_err = None;
            for path in paths {
                match move_user_path_to_trash(&path) {
                    Ok(()) => removed.push(path),
                    Err(e) => last_err = Some(e),
                }
            }
            (removed, last_err)
        })
        .await
        .unwrap_or_else(|e| (Vec::new(), Some(format!("Task error: {e}"))));
        let count = removed.len();
        let notice = if count > 0 {
            let mut s = state.write();
            s.detections.retain(|d| !removed.contains(&d.path));
            s.detection_count = s.detections.len() as u64;
            for p in &removed {
                s.protection_selected.remove(p);
            }
            Notice {
                ok: true,
                text: format!("Moved {count} file(s) to the Trash."),
                refresh: None,
            }
        } else {
            Notice {
                ok: false,
                text: last_err.unwrap_or_else(|| "Failed to move files to Trash.".into()),
                refresh: None,
            }
        };
        apply_notice(state, notice);
    });
}

pub fn trash_threats(mut state: Signal<AppState>, paths: Vec<PathBuf>) {
    if state.read().busy || paths.is_empty() {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let (removed, last_err) = tokio::task::spawn_blocking(move || {
            let mut removed = Vec::new();
            let mut last_err = None;
            for path in paths {
                match engine_trash_threat(&home, &path) {
                    Ok(()) => removed.push(path),
                    Err(e) => last_err = Some(e),
                }
            }
            (removed, last_err)
        })
        .await
        .unwrap_or_else(|e| (Vec::new(), Some(format!("Task error: {e}"))));
        let count = removed.len();
        let notice = if count > 0 {
            let mut s = state.write();
            if let Some(ref mut report) = s.threat {
                report.hits.retain(|h| !removed.contains(&h.path));
            }
            for p in &removed {
                s.threat_selected.remove(p);
            }
            Notice {
                ok: true,
                text: format!("Moved {count} threat file(s) to the Trash."),
                refresh: None,
            }
        } else {
            Notice {
                ok: false,
                text: last_err.unwrap_or_else(|| "Failed to move threats to Trash.".into()),
                refresh: None,
            }
        };
        apply_notice(state, notice);
    });
}

pub fn start_cloud(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    let unlimited = state.read().unlimited_resources;
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let folders = tokio::task::spawn_blocking(move || {
            local_cloud_folders_with_options(&home, unlimited)
        })
        .await
        .unwrap_or_default();
        state.write().cloud = folders;
        finish_and_pump(state);
    });
}

pub fn sample_machine(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    {
        let mut w = state.write();
        if w.monitor_sampling {
            return;
        }
        w.monitor_sampling = true;
    }
    let log_enabled = state.read().monitor_log_enabled;
    let home = state.read().home.clone();
    spawn(async move {
        let sample = tokio::task::spawn_blocking(machine_sample)
            .await
            .unwrap_or_default();
        {
            let mut w = state.write();
            let mem_pct = if sample.total_memory > 0 {
                sample.used_memory as f32 / sample.total_memory as f32
            } else {
                0.0
            };
            let swap_pct = if sample.swap_total > 0 {
                sample.swap_used as f32 / sample.swap_total as f32
            } else {
                0.0
            };
            crate::util::push_monitor_spark(&mut w.monitor_spark_cpu, sample.cpu_percent / 100.0);
            crate::util::push_monitor_spark(&mut w.monitor_spark_mem, mem_pct);
            crate::util::push_monitor_spark(&mut w.monitor_spark_swap, swap_pct);
            crate::util::push_monitor_raw_spark(
                &mut w.monitor_spark_net_rx,
                sample.network.rx_bytes_per_sec as f32,
            );
            crate::util::push_monitor_raw_spark(
                &mut w.monitor_spark_net_tx,
                sample.network.tx_bytes_per_sec as f32,
            );
            crate::util::push_monitor_raw_spark(
                &mut w.monitor_spark_disk_r,
                sample.disk_read_bytes_per_sec as f32,
            );
            crate::util::push_monitor_raw_spark(
                &mut w.monitor_spark_disk_w,
                sample.disk_write_bytes_per_sec as f32,
            );
            w.sample = Some(sample.clone());
            w.monitor_sampling = false;
        }
        if log_enabled {
            let payload = sample;
            let _ = tokio::task::spawn_blocking(move || {
                TelemetryStore::open(&home).and_then(|store| {
                    store.record(&payload).map(|_| ())
                })
            })
            .await;
            refresh_monitor_meta(state);
        }
    });
}

pub fn refresh_monitor_meta(mut state: Signal<AppState>) {
    let home = state.read().home.clone();
    spawn(async move {
        let meta = tokio::task::spawn_blocking(move || {
            let store = TelemetryStore::open(&home).ok()?;
            Some((store.logging_enabled(), store.summary().ok()))
        })
        .await
        .ok()
        .flatten();
        if let Some((enabled, summary)) = meta {
            let mut w = state.write();
            w.monitor_log_enabled = enabled;
            if let Some(sum) = summary {
                w.monitor_summary = Some(sum);
            }
        }
    });
}

pub fn toggle_monitor_logging(mut state: Signal<AppState>) {
    let home = state.read().home.clone();
    let next = !state.read().monitor_log_enabled;
    state.write().monitor_log_enabled = next;
    spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            TelemetryStore::open(&home).and_then(|s| s.set_logging_enabled(next))
        })
        .await;
        refresh_monitor_meta(state);
        if next {
            state.write().notice = Some(Notice {
                ok: true,
                text: "History logging on — samples every 2s while Sable runs (SQLite in ~/Library/Application Support/Sable).".into(),
                refresh: None,
            });
        }
    });
}

pub fn load_monitor_analytics(mut state: Signal<AppState>) {
    if state.read().monitor_analytics_loading {
        return;
    }
    let home = state.read().home.clone();
    let hours = state.read().monitor_range_hours;
    let since = unix_now_secs() - (hours as i64) * 3600;
    state.write().monitor_analytics_loading = true;
    spawn(async move {
        let bundle = tokio::task::spawn_blocking(
            move || -> Result<(MonitorAnalytics, Vec<engine::HostPoint>), String> {
                let store = TelemetryStore::open(&home)?;
                let a = store.analytics(since)?;
                let hist = store.host_history(since, 4_000)?;
                Ok((a, hist))
            },
        )
        .await;
        let mut w = state.write();
        w.monitor_analytics_loading = false;
        match bundle {
            Ok(Ok((analytics, hist))) => {
                w.monitor_analytics = Some(analytics);
                w.monitor_history = hist;
            }
            _ => {
                w.monitor_analytics = Some(MonitorAnalytics::default());
                w.notice = Some(Notice {
                    ok: false,
                    text: "Could not load monitor analytics.".into(),
                    refresh: None,
                });
            }
        }
    });
}

pub fn export_monitor_csv(mut state: Signal<AppState>) {
    let home = state.read().home.clone();
    let hours = state.read().monitor_range_hours;
    let since = unix_now_secs() - (hours as i64) * 3600;
    spawn(async move {
        let home_db = home.clone();
        let csv = tokio::task::spawn_blocking(move || {
            TelemetryStore::open(&home_db).and_then(|s| s.export_host_csv(since))
        })
        .await
        .ok()
        .and_then(|r| r.ok());
        if let Some(text) = csv {
            let path = home.join("Desktop").join(format!(
                "sable-monitor-{}.csv",
                unix_now_secs()
            ));
            match std::fs::write(&path, text) {
                Ok(()) => {
                    state.write().notice = Some(Notice {
                        ok: true,
                        text: format!(
                            "Exported monitor CSV to {}",
                            path.display()
                        ),
                        refresh: None,
                    });
                }
                Err(err) => {
                    state.write().notice = Some(Notice {
                        ok: false,
                        text: err.to_string(),
                        refresh: None,
                    });
                }
            }
        }
    });
}

pub fn load_monitor_history(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    let hours = state.read().monitor_range_hours;
    let since = unix_now_secs() - (hours as i64) * 3600;
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let bundle = tokio::task::spawn_blocking(move || -> Result<(Vec<engine::HostPoint>, engine::TelemetrySummary), String> {
            let store = TelemetryStore::open(&home)?;
            let hist = store.host_history(since, 4_000)?;
            let summary = store.summary()?;
            Ok((hist, summary))
        })
        .await;
        if let Ok(Ok((hist, summary))) = bundle {
            let mut w = state.write();
            w.monitor_history = hist;
            w.monitor_summary = Some(summary);
            w.monitor_selected_host_id = None;
            w.monitor_selected_processes.clear();
        }
        finish_and_pump(state);
    });
}

pub fn select_monitor_snapshot(mut state: Signal<AppState>, host_id: i64) {
    let home = state.read().home.clone();
    state.write().monitor_selected_host_id = Some(host_id);
    spawn(async move {
        let procs = tokio::task::spawn_blocking(move || {
            TelemetryStore::open(&home).and_then(|s| s.processes_at(host_id))
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
        state.write().monitor_selected_processes = procs;
    });
}

pub fn focus_monitor_process(mut state: Signal<AppState>, name: String) {
    let home = state.read().home.clone();
    let hours = state.read().monitor_range_hours;
    let since = unix_now_secs() - (hours as i64) * 3600;
    state.write().monitor_process_focus = Some(name.clone());
    spawn(async move {
        let series = tokio::task::spawn_blocking(move || {
            TelemetryStore::open(&home).and_then(|s| s.process_series(&name, since, 800))
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
        state.write().monitor_process_series = series;
    });
}

pub fn clear_monitor_history(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let ok = tokio::task::spawn_blocking(move || {
            TelemetryStore::open(&home).and_then(|s| s.clear_history().map(|_| true))
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .is_some();
        state.write().monitor_history.clear();
        state.write().monitor_selected_host_id = None;
        state.write().monitor_selected_processes.clear();
        state.write().monitor_process_series.clear();
        state.write().monitor_process_focus = None;
        refresh_monitor_meta(state);
        state.write().notice = Some(Notice {
            ok,
            text: if ok {
                "Monitor history cleared.".into()
            } else {
                "Could not clear history.".into()
            },
            refresh: None,
        });
        finish_and_pump(state);
    });
}

pub fn inspect_process(mut state: Signal<AppState>, pid: u32) {
    {
        let mut w = state.write();
        w.monitor_selected_pid = Some(pid);
        w.monitor_detail_loading = true;
    }
    spawn(async move {
        let detail = tokio::task::spawn_blocking(move || inspect_process_details(pid))
            .await
            .ok()
            .flatten();
        let mut w = state.write();
        if w.monitor_selected_pid == Some(pid) {
            w.monitor_process_detail = detail;
            w.monitor_detail_loading = false;
        }
    });
}

pub fn request_signal_process(
    mut state: Signal<AppState>,
    pid: u32,
    name: String,
    signal: ProcessSignal,
) {
    match signal {
        ProcessSignal::Term | ProcessSignal::Kill => {
            let desc = if signal == ProcessSignal::Kill {
                format!(
                    "Force-kill \"{name}\" (PID {pid}) with SIGKILL?\nUnsaved work in this process will be lost immediately."
                )
            } else {
                format!("Send SIGTERM to cleanly stop \"{name}\" (PID {pid})?")
            };
            state.write().confirm = Some(crate::state::Confirm {
                heading: format!("{} · PID {pid}", signal.label()),
                body: desc,
                action: signal.label(),
                kind: ConfirmKind::SignalProcess { pid, name, signal },
            });
        }
        ProcessSignal::Stop | ProcessSignal::Cont | ProcessSignal::Hup => {
            execute_signal_process(state, pid, name, signal);
        }
    }
}

pub fn execute_signal_process(
    mut state: Signal<AppState>,
    pid: u32,
    name: String,
    signal: ProcessSignal,
) {
    spawn(async move {
        let res = tokio::task::spawn_blocking(move || signal_process(pid, signal))
            .await
            .unwrap_or_else(|e| Err(format!("Task error: {e}")));
        let ok = res.is_ok();
        let msg = match res {
            Ok(text) => format!("{name} ({pid}): {text}"),
            Err(err) => err,
        };
        {
            let mut w = state.write();
            w.notice = Some(Notice {
                ok,
                text: msg,
                refresh: None,
            });
            if ok && matches!(signal, ProcessSignal::Term | ProcessSignal::Kill) && w.monitor_selected_pid == Some(pid) {
                w.monitor_selected_pid = None;
                w.monitor_process_detail = None;
            }
        }
        if ok {
            if matches!(signal, ProcessSignal::Stop | ProcessSignal::Cont | ProcessSignal::Hup)
                && state.read().monitor_selected_pid == Some(pid)
            {
                inspect_process(state, pid);
            }
            sample_machine(state);
        }
    });
}

pub fn renice_monitor_process(mut state: Signal<AppState>, pid: u32, nice: i32) {
    spawn(async move {
        let res = tokio::task::spawn_blocking(move || renice_process(pid, nice))
            .await
            .unwrap_or_else(|e| Err(format!("Task error: {e}")));
        let ok = res.is_ok();
        let text = match res {
            Ok(t) | Err(t) => t,
        };
        state.write().notice = Some(Notice {
            ok,
            text,
            refresh: None,
        });
        if ok {
            if state.read().monitor_selected_pid == Some(pid) {
                inspect_process(state, pid);
            }
            sample_machine(state);
        }
    });
}

pub fn request_signal_group(
    mut state: Signal<AppState>,
    group_name: String,
    pids: Vec<u32>,
    signal: ProcessSignal,
) {
    let count = pids.len();
    let desc = format!(
        "Send {} to all {count} processes in \"{group_name}\"?",
        signal.label()
    );
    state.write().confirm = Some(crate::state::Confirm {
        heading: format!("{} · {group_name}", signal.label()),
        body: desc,
        action: signal.label(),
        kind: ConfirmKind::SignalProcessGroup {
            group_name,
            pids,
            signal,
        },
    });
}

pub fn execute_signal_group(
    mut state: Signal<AppState>,
    group_name: String,
    pids: Vec<u32>,
    signal: ProcessSignal,
) {
    spawn(async move {
        let pids_for_clear = pids.clone();
        let res = tokio::task::spawn_blocking(move || signal_process_group(&pids, signal))
            .await
            .unwrap_or_else(|e| Err(format!("Task error: {e}")));
        let ok = res.is_ok();
        let msg = match res {
            Ok(text) => format!("{group_name}: {text}"),
            Err(err) => err,
        };
        {
            let mut w = state.write();
            w.notice = Some(Notice {
                ok,
                text: msg,
                refresh: None,
            });
            if ok {
                if let Some(sel) = w.monitor_selected_pid {
                    if pids_for_clear.contains(&sel) {
                        w.monitor_selected_pid = None;
                        w.monitor_process_detail = None;
                    }
                }
            }
        }
        if ok {
            sample_machine(state);
        }
    });
}

fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn survey_selected(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let (home, bundle_id) = {
        let s = state.read();
        let Some(index) = s.selected_app else {
            return;
        };
        let Some(app) = s.apps.get(index) else {
            return;
        };
        (s.home.clone(), app.bundle_id.clone())
    };
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let hits = tokio::task::spawn_blocking(move || survey_leftovers(&home, &bundle_id))
            .await
            .unwrap_or_default();
        let mut s = state.write();
        s.leftovers = hits;
        s.leftovers_done = true;
        drop(s);
        finish_and_pump(state);
    });
}

pub fn load_apps(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let apps = tokio::task::spawn_blocking(move || engine::installed_apps(&home))
            .await
            .unwrap_or_default();
        {
            let mut s = state.write();
            s.apps = apps;
            s.selected_app = None;
            s.leftovers.clear();
            s.leftovers_done = false;
        }
        finish_and_pump(state);
    });
}

pub fn trash_space(mut state: Signal<AppState>, paths: Vec<PathBuf>) {
    if state.read().busy || paths.is_empty() {
        return;
    }
    let home = state.read().home.clone();
    let root = state
        .read()
        .space_volume
        .as_ref()
        .map(|v| v.scan_root.clone())
        .unwrap_or_else(|| PathBuf::from(state.read().space_root.trim()));
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let res = tokio::task::spawn_blocking(move || trash_selected(&root, &home, &paths))
            .await
            .unwrap_or_else(|e| Err(format!("Task error: {e}")));
        let notice = match res {
            Ok(count) => {
                state.write().space_selected.clear();
                state.write().space_selected_bytes.clear();
                Notice {
                    ok: true,
                    text: format!(
                        "Moved {count} item(s) to the Trash. Open the Trash to put them back."
                    ),
                    refresh: Some(Screen::Space),
                }
            }
            Err(err) => Notice {
                ok: false,
                text: err,
                refresh: None,
            },
        };
        apply_notice(state, notice);
    });
}

pub fn start_threat(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let root = PathBuf::from(state.read().threat_root.trim());
    if !root.is_dir() {
        state.write().notice = Some(Notice {
            ok: false,
            text: "Choose a folder to scan.".into(),
            refresh: None,
        });
        return;
    }
    let unlimited = state.read().unlimited_resources;
    state.write().threat = None;
    state.write().threat_selected.clear();
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "scanning";
    spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            prepare_and_scan_with_options(&home, &root, unlimited)
        })
        .await;
        match result {
            Ok(Ok(report)) => state.write().threat = Some(report),
            Ok(Err(text)) => {
                state.write().notice = Some(Notice {
                    ok: false,
                    text,
                    refresh: None,
                });
            }
            Err(_) => {
                state.write().notice = Some(Notice {
                    ok: false,
                    text: "the malware scan stopped before it finished".into(),
                    refresh: None,
                });
            }
        }
        finish_and_pump(state);
    });
}

pub fn trash_threat(mut state: Signal<AppState>, path: PathBuf) {
    if state.read().busy {
        return;
    }
    let home = state.read().home.clone();
    arm(&mut state.write());
    state.write().status = "cleaning";
    spawn(async move {
        let notice = match engine_trash_threat(&home, &path) {
            Ok(()) => Notice {
                ok: true,
                text: format!(
                    "Moved {} to the Trash. Open the Trash to put it back.",
                    path.display()
                ),
                refresh: Some(Screen::Malware),
            },
            Err(err) => Notice {
                ok: false,
                text: err,
                refresh: None,
            },
        };
        apply_notice(state, notice);
    });
}

pub fn ignore_threat(mut state: Signal<AppState>, path: PathBuf) {
    let home = state.read().home.clone();
    if let Err(err) = remember_ignore(&home, &path) {
        state.write().notice = Some(Notice {
            ok: false,
            text: err,
            refresh: None,
        });
        return;
    }
    if let Some(report) = state.write().threat.as_mut() {
        report.hits.retain(|hit| hit.path != path);
    }
    state.write().notice = Some(Notice {
        ok: true,
        text: "That file will be skipped on later scans.".into(),
        refresh: None,
    });
}

pub fn start_space(mut state: Signal<AppState>, force_rescan: bool) {
    let trimmed = state.read().space_root.trim().to_string();
    if trimmed.is_empty() {
        state.write().notice = Some(Notice {
            ok: false,
            text: "Choose a location first — try “This Mac” or Home.".into(),
            refresh: None,
        });
        return;
    }
    let folder = PathBuf::from(&trimmed);
    if !force_rescan {
        let (cached, collapsed) = {
            let s = state.read();
            let report = s
                .space_volume
                .as_ref()
                .and_then(|volume| space_report_at(volume, &folder));
            let collapsed = s.space_volume.as_ref().is_some_and(|volume| {
                !space_entry_size_only(volume, &folder)
                    && engine::space_folder(volume, &folder)
                        .is_some_and(|f| f.total > 0 && f.children.is_empty())
            });
            (report, collapsed)
        };
        if let Some(report) = cached {
            if !collapsed {
                let mut s = state.write();
                s.space_root = report.root.display().to_string();
                s.space = Some(report);
                s.space_selected.clear();
                s.space_selected_bytes.clear();
                return;
            }
        } else if state.read().space_volume.is_some() {
            state.write().notice = Some(Notice {
                ok: false,
                text: "That folder is not in the current map. Press Scan to rebuild from the selected root.".into(),
                refresh: None,
            });
            return;
        }
    }
    if !folder.exists() {
        state.write().notice = Some(Notice {
            ok: false,
            text: format!("That folder does not exist: {}", folder.display()),
            refresh: None,
        });
        return;
    }
    {
        let mut s = state.write();
        s.space_root = normalize_space_path(&trimmed);
        s.access = folder_access(Path::new("/Library/Application Support"));
    }
    let blocked = {
        let s = state.read();
        space_scan_blocked_message(&s)
    };
    if let Some(message) = blocked {
        state.write().notice = Some(Notice {
            ok: false,
            text: message,
            refresh: None,
        });
        return;
    }
    if state.read().busy && !force_rescan {
        return;
    }

    let view_folder = folder.clone();
    let home = state.read().home.clone();
    let volume_scan_root = state
        .read()
        .space_volume
        .as_ref()
        .and_then(|volume| {
            if view_folder.starts_with(&volume.scan_root)
                && view_folder != computer_root()
                && view_folder != Path::new("/")
                && view_folder != home
            {
                Some(volume.scan_root.clone())
            } else {
                None
            }
        })
        .unwrap_or_else(|| view_folder.clone());
    let control = Arc::new(ExecutionControl::new());
    let control_for_scan = Arc::clone(&control);
    let scan_id = {
        let mut s = state.write();
        if let Some(previous) = s.control.take() {
            previous.cancel();
        }
        if force_rescan {
            s.space_volume = None;
            s.space = None;
        }
        s.control = Some(control);
        s.space = None;
        s.space_selected.clear();
        s.space_selected_bytes.clear();
        s.space_progress_bytes = 0;
        s.space_progress_total_bytes = 0;
        s.space_progress_items = 0;
        s.space_progress_current = String::new();
        s.space_scan_id = s.space_scan_id.wrapping_add(1);
        s.busy = true;
        s.status = "scanning";
        s.space_scan_id
    };
    let scan_root = if force_rescan {
        volume_scan_root
    } else {
        view_folder.clone()
    };

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<SpaceProgress>();
    {
        let mut state_listener = state;
        spawn(async move {
            while let Some(prog) = rx.recv().await {
                let mut s = state_listener.write();
                if s.space_scan_id != scan_id {
                    break;
                }
                s.space_progress_bytes = prog.bytes_done;
                s.space_progress_total_bytes = prog.bytes_total;
                s.space_progress_items = prog.items_done;
                s.space_progress_current = prog.current_path;
            }
        });
    }

    let shallow_dirs = engine::parse_shallow_dir_names(&state.read().space_exclude_dirs);
    let unlimited_resources = state.read().unlimited_resources;
    let options = SpaceScanOptions {
        shallow_dirs,
        unlimited_resources,
        use_default_excludes_when_empty: false,
    };

    spawn(async move {
        let volume = scan_space_volume_with_config(
            scan_root,
            Some(control_for_scan),
            Some(tx),
            options,
        )
        .await;
        let report = space_report_at(&volume, &view_folder).unwrap_or(SpaceReport {
            root: view_folder.clone(),
            total: 0,
            children: Vec::new(),
        });
        {
            let mut s = state.write();
            if scan_id != s.space_scan_id {
                return;
            }
            s.space_volume = Some(volume);
            s.space_root = normalize_space_path(&report.root.display().to_string());
            s.space = Some(report);
            s.space_selected.clear();
            s.space_selected_bytes.clear();
        }
        finish_and_pump(state);
    });
}

pub fn stop_space(mut state: Signal<AppState>) {
    let mut s = state.write();
    s.cancel_work();
    s.notice = Some(Notice {
        ok: true,
        text: "Space scan stopped.".into(),
        refresh: None,
    });
}

fn space_scan_blocked_message(state: &AppState) -> Option<String> {
    let root = PathBuf::from(state.space_root.trim());
    let mac = computer_root();
    let needs_fda = root == mac || (root.starts_with(&mac) && !root.starts_with(&state.home));
    if needs_fda && state.access != AccessStatus::Granted {
        Some(
            "Full Disk Access is required to scan this drive. Open System Settings → Privacy & Security → Full Disk Access, enable Sable, then press Scan again.".into(),
        )
    } else {
        None
    }
}

pub fn space_open(mut state: Signal<AppState>, path: PathBuf) {
    let next = path.display().to_string();
    if next == state.read().space_root.trim() {
        return;
    }
    let (blocked_size_only, ok) = {
        let s = state.read();
        match s.space_volume.as_ref() {
            None => {
                drop(s);
                state.write().notice = Some(Notice {
                    ok: false,
                    text: "Press Scan once. Folders open from that map.".into(),
                    refresh: None,
                });
                return;
            }
            Some(volume) => {
                let size_only = space_entry_size_only(volume, &path);
                let contains = volume_contains(volume, &path);
                (size_only, contains)
            }
        }
    };
    if blocked_size_only {
        crate::util::reveal(&path);
        state.write().notice = Some(Notice {
            ok: true,
            text: format!("Opened in Finder: {}", path.display()),
            refresh: None,
        });
        return;
    }
    if !ok {
        state.write().notice = Some(Notice {
            ok: false,
            text: "That folder is not in the current map. Press Scan to rebuild.".into(),
            refresh: None,
        });
        return;
    }
    {
        let mut s = state.write();
        let current = s.space_root.trim().to_string();
        s.space_future.clear();
        s.space_history.push(current);
        s.space_root = next;
        s.space_selected.clear();
        s.space_selected_bytes.clear();
    }
    start_space(state, false);
}

pub fn space_back(mut state: Signal<AppState>) {
    let prev = state.write().space_history.pop();
    let Some(prev) = prev else {
        return;
    };
    {
        let mut s = state.write();
        let current = s.space_root.trim().to_string();
        s.space_future.push(current);
        s.space_root = prev;
        s.space_selected.clear();
        s.space_selected_bytes.clear();
    }
    start_space(state, false);
}

pub fn space_forward(mut state: Signal<AppState>) {
    let next = state.write().space_future.pop();
    let Some(next) = next else {
        return;
    };
    {
        let mut s = state.write();
        let current = s.space_root.trim().to_string();
        s.space_history.push(current);
        s.space_root = next;
        s.space_selected.clear();
        s.space_selected_bytes.clear();
    }
    start_space(state, false);
}

const MAX_DISPLAY_SCAN_ERRORS: usize = 200;
const SCAN_ERROR_FLUSH_BATCH: usize = 100;

pub fn start_scan(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    let root_raw = state.read().root.trim().to_string();
    let watch = state.read().watch.clone();
    let filename_query = state.read().filename_query.clone();
    let exclude_dirs = state.read().exclude_dirs.clone();
    let home = state.read().home.clone();
    let unlimited_resources = state.read().unlimited_resources;

    let names: Vec<String> = filename_query
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        state.write().notice = Some(Notice {
            ok: false,
            text: "Enter at least one targeted filename (comma-separated) before scanning.".into(),
            refresh: None,
        });
        return;
    }

    let root_path = PathBuf::from(&root_raw);
    if root_raw.is_empty() || !root_path.is_dir() {
        state.write().notice = Some(Notice {
            ok: false,
            text: format!(
                "Choose an existing folder to scan: {}",
                if root_raw.is_empty() {
                    "(empty)"
                } else {
                    &root_raw
                }
            ),
            refresh: None,
        });
        return;
    }

    {
        let mut s = state.write();
        s.notice = None;
        s.detections.clear();
        s.protection_selected.clear();
        s.scanned = 0;
        s.detection_count = 0;
        s.errors = 0;
        s.scan_errors.clear();
        s.scan_errors_show = false;
        s.scan_ran = true;
        s.last_path.clear();
    }
    let control = Arc::new(ExecutionControl::new());
    let detector = Arc::new(ExtensionWatchDetector::with_names(
        watch
            .split(',')
            .map(|s| s.trim().trim_start_matches('.'))
            .filter(|s| !s.is_empty()),
        names.iter().map(|s| s.as_str()),
    ));
    let config = ScanConfig {
        exclude_dirs: exclude_dirs
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        unlimited_resources,
        ..ScanConfig::new(&root_path)
    };
    {
        let mut s = state.write();
        s.control = Some(Arc::clone(&control));
        s.busy = true;
        s.status = "scanning";
    }
    let log_header = format!(
        "--- file-finder scan v{} root=\"{}\" names=\"{}\" ext=\"{}\" exclude=\"{}\" ---",
        env!("CARGO_PKG_VERSION"),
        root_raw,
        filename_query.trim(),
        watch.trim(),
        exclude_dirs.trim()
    );
    spawn(async move {
        let (inner_tx, mut inner_rx) = mpsc::channel(256);
        let control_task = Arc::clone(&control);
        let scan_task = tokio::spawn(async move {
            run_scan(config, detector, control_task, inner_tx).await;
        });

        let mut local_scanned = 0u64;
        let mut local_detections = 0u64;
        let mut local_errors = 0u64;
        let mut local_last_path = String::new();
        let mut last_ui_flush = std::time::Instant::now();
        let mut header_written = false;
        let mut pending_log_lines: Vec<String> = Vec::new();
        let mut finished = false;

        let flush_log = |home: &PathBuf, lines: &mut Vec<String>| {
            if lines.is_empty() {
                return;
            }
            let batch = std::mem::take(lines);
            let h = home.clone();
            tokio::task::spawn_blocking(move || {
                let _ = append_scan_error_log(&h, &batch);
            });
        };

        while let Some(event) = inner_rx.recv().await {
            match event {
                ScanEvent::Progress { path } => {
                    local_last_path = path.display().to_string();
                }
                ScanEvent::Checked { path, .. } => {
                    local_scanned += 1;
                    local_last_path = path.display().to_string();
                }
                ScanEvent::Detection(hit) => {
                    local_scanned += 1;
                    local_detections += 1;
                    local_last_path = hit.path.display().to_string();
                    let mut s = state.write();
                    s.scanned = local_scanned;
                    s.detection_count = local_detections;
                    s.errors = local_errors;
                    s.last_path = local_last_path.clone();
                    s.detections.push(hit);
                    last_ui_flush = std::time::Instant::now();
                    continue;
                }
                ScanEvent::Error { path, message } => {
                    if message == "scan canceled" {
                        continue;
                    }
                    local_errors += 1;
                    let line = format!("{} — {message}", path.display());
                    local_last_path = line.clone();
                    if !header_written {
                        pending_log_lines.push(log_header.clone());
                        header_written = true;
                    }
                    pending_log_lines.push(line.clone());
                    if pending_log_lines.len() >= SCAN_ERROR_FLUSH_BATCH {
                        flush_log(&home, &mut pending_log_lines);
                    }
                    let mut s = state.write();
                    s.errors = local_errors;
                    if s.scan_errors.len() >= MAX_DISPLAY_SCAN_ERRORS {
                        s.scan_errors.remove(0);
                    }
                    s.scan_errors.push(line);
                }
                ScanEvent::Finished {
                    scanned,
                    detections,
                    errors,
                } => {
                    finished = true;
                    let final_errors = errors.max(local_errors);
                    {
                        let mut s = state.write();
                        s.scanned = scanned;
                        s.detection_count = detections;
                        s.errors = final_errors;
                        s.last_path = local_last_path.clone();
                    }
                    flush_log(&home, &mut pending_log_lines);
                    finish_and_pump(state);
                    break;
                }
            }

            if last_ui_flush.elapsed() >= std::time::Duration::from_millis(60) {
                let mut s = state.write();
                s.scanned = local_scanned;
                s.detection_count = local_detections;
                s.errors = local_errors;
                s.last_path = local_last_path.clone();
                last_ui_flush = std::time::Instant::now();
            }
        }

        if !finished {
            let reason = match scan_task.await {
                Err(join_err) => format!("Scan task crashed: {join_err}"),
                Ok(()) => "Scan ended unexpectedly before finishing.".to_string(),
            };
            local_errors += 1;
            if !header_written {
                pending_log_lines.push(log_header.clone());
            }
            pending_log_lines.push(reason.clone());
            flush_log(&home, &mut pending_log_lines);
            {
                let mut s = state.write();
                s.scanned = local_scanned;
                s.detection_count = local_detections;
                s.errors = local_errors;
                if s.scan_errors.len() >= MAX_DISPLAY_SCAN_ERRORS {
                    s.scan_errors.remove(0);
                }
                s.scan_errors.push(reason.clone());
                s.notice = Some(Notice {
                    ok: false,
                    text: reason,
                    refresh: None,
                });
            }
            finish_and_pump(state);
        }
    });
}

pub fn stop_scan(mut state: Signal<AppState>) {
    let mut s = state.write();
    s.cancel_work();
    s.notice = Some(Notice {
        ok: true,
        text: "File search stopped.".into(),
        refresh: None,
    });
}

pub fn perform_confirm(state: Signal<AppState>, kind: ConfirmKind) {
    match kind {
        ConfirmKind::TrashRoot(path) => trash(state, path),
        ConfirmKind::TrashRoots(paths) => trash_roots(state, paths),
        ConfirmKind::TrashDownload(path) => trash_download(state, path),
        ConfirmKind::TrashDownloads(paths) => trash_downloads(state, paths),
        ConfirmKind::TrashSpace(paths) => trash_space(state, paths),
        ConfirmKind::TrashThreat(path) => trash_threat(state, path),
        ConfirmKind::TrashThreats(paths) => trash_threats(state, paths),
        ConfirmKind::TrashDuplicates(paths) => trash_duplicates(state, paths),
        ConfirmKind::TrashDetections(paths) => trash_detections(state, paths),
        ConfirmKind::Reindex => run_tool(state, Tool::Reindex),
        ConfirmKind::InstallUpdate {
            tag,
            download_url,
            fallback_url,
            is_dmg,
        } => {
            install_update(state, tag, download_url, fallback_url, is_dmg);
        }
        ConfirmKind::SignalProcess { pid, name, signal } => {
            execute_signal_process(state, pid, name, signal);
        }
        ConfirmKind::SignalProcessGroup {
            group_name,
            pids,
            signal,
        } => {
            execute_signal_group(state, group_name, pids, signal);
        }
    }
}

pub fn check_for_updates_on_startup(mut state: Signal<AppState>) {
    spawn(async move {
        let current_version = env!("CARGO_PKG_VERSION");
        let result = tokio::task::spawn_blocking(fetch_latest_release_info)
            .await
            .unwrap_or_else(|e| Err(format!("Task error: {e}")));

        if let Ok(info) = result {
            let latest_clean = info.tag.trim().trim_start_matches('v');
            if is_version_newer(latest_clean, current_version) {
                let mut s = state.write();
                s.available_update = Some(info.tag.clone());
                s.confirm = Some(crate::state::Confirm {
                    heading: format!("Update Available: {}", info.tag),
                    body: format!(
                        "A newer version of Sable ({}) is available!\nYou are running v{}.\n\nIt will be installed directly to /Applications and the app will restart automatically.",
                        info.tag, current_version
                    ),
                    action: "Update & Restart",
                    kind: ConfirmKind::InstallUpdate {
                        tag: info.tag,
                        download_url: info.download_url,
                        fallback_url: info.fallback_url,
                        is_dmg: info.is_dmg,
                    },
                });
            }
        }
    });
}

pub fn check_for_updates(mut state: Signal<AppState>) {
    if state.read().busy {
        return;
    }
    state.write().busy = true;
    state.write().status = "Checking for updates…";

    spawn(async move {
        let current_version = env!("CARGO_PKG_VERSION");
        let result = tokio::task::spawn_blocking(|| {
            fetch_latest_release_info()
        })
        .await
        .unwrap_or_else(|e| Err(format!("Task error: {e}")));

        let mut s = state.write();
        s.busy = false;
        s.status = "Idle";

        match result {
            Ok(info) => {
                let latest_clean = info.tag.trim().trim_start_matches('v');
                let is_newer = is_version_newer(latest_clean, current_version);
                if is_newer {
                    s.available_update = Some(info.tag.clone());
                    s.confirm = Some(crate::state::Confirm {
                        heading: format!("Update Available: {}", info.tag),
                        body: format!(
                            "A newer version of Sable ({}) is available!\nYou are running v{}.\n\nIt will be installed directly to /Applications and the app will restart automatically.",
                            info.tag, current_version
                        ),
                        action: "Update & Restart",
                        kind: ConfirmKind::InstallUpdate {
                            tag: info.tag,
                            download_url: info.download_url,
                            fallback_url: info.fallback_url,
                            is_dmg: info.is_dmg,
                        },
                    });
                } else {
                    s.available_update = None;
                    s.confirm = Some(crate::state::Confirm {
                        heading: "Sable is Up to Date".into(),
                        body: format!(
                            "You are currently running the latest version of Sable (v{}).\n\nWould you like to reinstall directly to /Applications and restart automatically?",
                            current_version
                        ),
                        action: "Reinstall & Restart",
                        kind: ConfirmKind::InstallUpdate {
                            tag: info.tag,
                            download_url: info.download_url,
                            fallback_url: info.fallback_url,
                            is_dmg: info.is_dmg,
                        },
                    });
                    s.notice = Some(Notice {
                        ok: true,
                        text: format!("Sable is up to date (v{}).", current_version),
                        refresh: None,
                    });
                }
            }
            Err(err) => {
                s.notice = Some(Notice {
                    ok: false,
                    text: format!("Update check failed: {err}"),
                    refresh: None,
                });
            }
        }
    });
}

pub fn install_update(
    mut state: Signal<AppState>,
    tag: String,
    download_url: String,
    fallback_url: Option<String>,
    is_dmg: bool,
) {
    if state.read().busy {
        return;
    }
    state.write().busy = true;
    state.write().status = "Downloading & installing update…";

    spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            perform_update_download_and_install(&tag, &download_url, fallback_url.as_deref(), is_dmg)
        })
        .await
        .unwrap_or_else(|e| Err(format!("Task error: {e}")));

        let mut s = state.write();
        s.busy = false;
        s.status = "Idle";

        match result {
            Ok(msg) => {
                s.notice = Some(Notice {
                    ok: true,
                    text: msg,
                    refresh: None,
                });
                let _ = Command::new("sh")
                    .args(["-c", "sleep 0.5 && open -n -a /Applications/Sable.app"])
                    .spawn();
                std::thread::sleep(std::time::Duration::from_millis(300));
                std::process::exit(0);
            }
            Err(err) => {
                s.notice = Some(Notice {
                    ok: false,
                    text: format!("Update failed: {err}"),
                    refresh: None,
                });
            }
        }
    });
}

struct ReleaseInfo {
    tag: String,
    download_url: String,
    fallback_url: Option<String>,
    is_dmg: bool,
}

fn fetch_latest_release_info() -> Result<ReleaseInfo, String> {
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--retry", "2",
            "-H", "User-Agent: Sable-App",
            "-H", "Accept: application/vnd.github.v3+json",
            "https://api.github.com/repos/h3ma209/Sable/releases/latest",
        ])
        .output()
        .map_err(|e| format!("Failed to reach update server: {e}"))?;

    if !output.status.success() {
        return Err("Could not reach update server".into());
    }

    let json = String::from_utf8(output.stdout)
        .map_err(|e| format!("Invalid server response: {e}"))?;

    let tag = extract_json_field(&json, "tag_name")
        .ok_or_else(|| "Could not parse release tag from server".to_string())?;

    let (download_url, fallback_url, is_dmg) = select_best_release_asset(&json, &tag);

    Ok(ReleaseInfo {
        tag,
        download_url,
        fallback_url,
        is_dmg,
    })
}

fn select_best_release_asset(json: &str, tag: &str) -> (String, Option<String>, bool) {
    let arch_keyword = if std::env::consts::ARCH == "x86_64" { "x64" } else { "arm64" };

    struct Candidate {
        api_url: String,
        browser_url: String,
        is_zip: bool,
        is_dmg: bool,
        is_arch: bool,
    }

    let mut candidates = Vec::new();

    let marker = "\"url\":";
    let mut slice = json;
    while let Some(idx) = slice.find(marker) {
        slice = &slice[idx + marker.len()..];
        let Some(qs) = slice.find('"') else { continue };
        let Some(qe) = slice[qs + 1..].find('"') else { continue };
        let url = slice[qs + 1..qs + 1 + qe].to_string();
        if !url.contains("/releases/assets/") {
            continue;
        }

        let block_end = slice.find('}').unwrap_or(slice.len());
        let block = &slice[..block_end];

        let browser_url = if let Some(b_idx) = block.find("\"browser_download_url\":") {
            let b_rest = &block[b_idx + 23..];
            if let Some(b_qs) = b_rest.find('"') {
                if let Some(b_qe) = b_rest[b_qs + 1..].find('"') {
                    b_rest[b_qs + 1..b_qs + 1 + b_qe].to_string()
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        let is_arch = block.contains(arch_keyword);
        let is_zip = block.contains(".zip");
        let is_dmg = block.contains(".dmg");

        candidates.push(Candidate {
            api_url: url,
            browser_url,
            is_zip,
            is_dmg,
            is_arch,
        });
    }

    if let Some(c) = candidates.iter().find(|c| c.is_arch && c.is_zip) {
        let fallback = if !c.browser_url.is_empty() { Some(c.browser_url.clone()) } else { None };
        return (c.api_url.clone(), fallback, false);
    }

    if let Some(c) = candidates.iter().find(|c| c.is_arch && c.is_dmg) {
        let fallback = if !c.browser_url.is_empty() { Some(c.browser_url.clone()) } else { None };
        return (c.api_url.clone(), fallback, true);
    }

    if let Some(c) = candidates.iter().find(|c| c.is_zip) {
        let fallback = if !c.browser_url.is_empty() { Some(c.browser_url.clone()) } else { None };
        return (c.api_url.clone(), fallback, false);
    }

    let clean = tag.trim_start_matches('v');
    let fallback = format!("https://github.com/h3ma209/Sable/releases/download/{tag}/Sable-{clean}-macos-{arch_keyword}.zip");
    (fallback, None, false)
}

fn extract_json_field(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\":");
    let idx = json.find(&pattern)?;
    let rest = &json[idx + pattern.len()..];
    let quote_start = rest.find('"')?;
    let quote_end = rest[quote_start + 1..].find('"')?;
    Some(rest[quote_start + 1..quote_start + 1 + quote_end].to_string())
}

fn perform_update_download_and_install(
    tag: &str,
    primary_url: &str,
    fallback_url: Option<&str>,
    is_dmg: bool,
) -> Result<String, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir = std::env::temp_dir().join(format!("sable_update_{}_{}", std::process::id(), now));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let archive_path = tmp_dir.join("update.pkg");
    let unpack_dir = tmp_dir.join("unpacked");
    let _ = std::fs::create_dir_all(&unpack_dir);

    let mut urls_to_try = vec![primary_url];
    if let Some(fb) = fallback_url {
        if fb != primary_url {
            urls_to_try.push(fb);
        }
    }

    let mut downloaded = false;
    let mut last_err = String::new();

    for url in urls_to_try {
        let _ = std::fs::remove_file(&archive_path);
        let status = Command::new("curl")
            .args([
                "-fsSL",
                "--retry", "3",
                "--retry-delay", "1",
                "-H", "Accept: application/octet-stream",
                "-H", "User-Agent: Sable-Updater",
                "-o",
            ])
            .arg(&archive_path)
            .arg(url)
            .status();

        match status {
            Ok(s) if s.success() => {
                if let Ok(meta) = std::fs::metadata(&archive_path) {
                    if meta.len() >= 100_000 {
                        downloaded = true;
                        break;
                    } else {
                        last_err = format!("Downloaded file too small ({} bytes)", meta.len());
                    }
                } else {
                    last_err = "Archive missing after download".into();
                }
            }
            Ok(s) => {
                last_err = format!("curl failed with exit status {s}");
            }
            Err(e) => {
                last_err = format!("curl execute error: {e}");
            }
        }
    }

    if !downloaded {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(format!("Download failed: {last_err}"));
    }

    // Inspect magic bytes for ZIP: starts with PK\x03\x04
    let is_zip = std::fs::File::open(&archive_path)
        .and_then(|mut f| {
            use std::io::Read;
            let mut magic = [0u8; 4];
            f.read_exact(&mut magic)?;
            Ok(&magic == b"PK\x03\x04")
        })
        .unwrap_or(!is_dmg);

    let app_source = if is_zip {
        let status = Command::new("ditto")
            .args(["-x", "-k"])
            .arg(&archive_path)
            .arg(&unpack_dir)
            .status()
            .map_err(|e| format!("ditto extraction failed: {e}"))?;

        if !status.success() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err("Failed to extract update package".into());
        }

        find_app_bundle(&unpack_dir).ok_or_else(|| {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            "Sable.app not found in update package".to_string()
        })?
    } else {
        let mount_point = tmp_dir.join("mount");
        let _ = std::fs::create_dir_all(&mount_point);
        let status = Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
            .arg(&mount_point)
            .arg(&archive_path)
            .status()
            .map_err(|e| format!("hdiutil attach failed: {e}"))?;

        if !status.success() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err("Failed to mount update DMG".into());
        }

        let app_in_dmg = find_app_bundle(&mount_point);
        let extracted_app = unpack_dir.join("Sable.app");

        if let Some(ref source) = app_in_dmg {
            let _ = Command::new("cp")
                .args(["-R"])
                .arg(source)
                .arg(&extracted_app)
                .status();
        }

        let _ = Command::new("hdiutil")
            .args(["detach", "-force"])
            .arg(&mount_point)
            .status();

        if !extracted_app.exists() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err("Sable.app not found inside DMG image".into());
        }
        extracted_app
    };

    let dest_dir = PathBuf::from("/Applications/Sable.app");
    if dest_dir.exists() {
        let _ = std::fs::remove_dir_all(&dest_dir);
    }

    let status = Command::new("cp")
        .args(["-R"])
        .arg(&app_source)
        .arg(&dest_dir)
        .status()
        .map_err(|e| format!("Failed to copy app to /Applications: {e}"))?;

    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err("Failed to install to /Applications (check permissions)".into());
    }

    let _ = Command::new("xattr")
        .args(["-cr"])
        .arg(&dest_dir)
        .status();

    let _ = std::fs::remove_dir_all(&tmp_dir);

    Ok(format!("Sable {tag} successfully installed to /Applications/Sable.app! Restarting…"))
}

fn find_app_bundle(dir: &Path) -> Option<PathBuf> {
    if dir.extension().and_then(|e| e.to_str()) == Some("app") {
        return Some(dir.to_path_buf());
    }
    let direct = dir.join("Sable.app");
    if direct.is_dir() {
        return Some(direct);
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("app") {
                return Some(path);
            }
            if path.is_dir() {
                let nested = path.join("Sable.app");
                if nested.is_dir() {
                    return Some(nested);
                }
            }
        }
    }
    None
}

pub fn parse_version(s: &str) -> (u32, u32, u32) {
    let clean = s.trim().trim_start_matches('v');
    let mut parts = clean.split('.');
    let major = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.split('-').next()).and_then(|p| p.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

pub fn is_version_newer(latest: &str, current: &str) -> bool {
    parse_version(latest) > parse_version(current)
}

fn apply_notice(mut state: Signal<AppState>, notice: Notice) {
    let rescan_space = notice.refresh == Some(Screen::Space);
    let on_space = state.read().screen == Screen::Space;
    {
        let mut s = state.write();
        if let Some(screen) = notice.refresh {
            s.loaded.remove(&screen);
            s.loaded.remove(&Screen::Care);
        }
        s.notice = Some(notice);
        s.finish();
    }
    pump_care_queue(state);
    if rescan_space && on_space {
        state.write().space_volume = None;
        start_space(state, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_comparison() {
        assert!(is_version_newer("0.3.7", "0.3.6"));
        assert!(is_version_newer("0.3.6", "0.3.5"));
        assert!(is_version_newer("0.3.5", "0.3.4"));
        assert!(is_version_newer("1.0.0", "0.3.1"));
        assert!(!is_version_newer("0.3.5", "0.3.5"));
        assert!(!is_version_newer("0.3.4", "0.3.5"));
    }

    #[test]
    fn test_select_best_release_asset() {
        let sample_json = r#"{
            "tag_name": "v0.3.0",
            "assets": [
                {
                    "url": "https://api.github.com/repos/h3ma209/Sable/releases/assets/723592428",
                    "name": "Sable-0.3.0-macos-arm64.dmg",
                    "browser_download_url": "https://github.com/h3ma209/Sable/releases/download/v0.3.0/Sable-0.3.0-macos-arm64.dmg"
                },
                {
                    "url": "https://api.github.com/repos/h3ma209/Sable/releases/assets/723592562",
                    "name": "Sable-0.3.0-macos-arm64.zip",
                    "browser_download_url": "https://github.com/h3ma209/Sable/releases/download/v0.3.0/Sable-0.3.0-macos-arm64.zip"
                }
            ]
        }"#;

        let (primary, fallback, is_dmg) = select_best_release_asset(sample_json, "v0.3.0");
        assert!(!is_dmg);
        #[cfg(target_arch = "aarch64")]
        {
            assert!(primary.contains("723592562"), "Primary URL should be direct API asset URL: {primary}");
            assert!(fallback.as_deref().unwrap_or("").contains("Sable-0.3.0-macos-arm64.zip"));
        }
    }
}

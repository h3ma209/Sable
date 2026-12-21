use std::path::PathBuf;

use dioxus::prelude::*;
use engine::{is_system_protected_path, scan_error_log_path};

use crate::actions::{start_scan, stop_scan};
use crate::components::{NoticeBanner, PageHeader, Safety, UnlimitedToggle};
use crate::state::{AppState, Confirm, ConfirmKind, Notice, Screen};
use crate::util::{
    copy_to_clipboard, file_name, format_bytes, format_count, pretty, reveal, space_category_style,
};

#[component]
pub fn ProtectionScreen(mut state: Signal<AppState>) -> Element {
    let busy = state.read().busy;
    let root = state.read().root.clone();
    let filename_query = state.read().filename_query.clone();
    let watch = state.read().watch.clone();
    let exclude_dirs = state.read().exclude_dirs.clone();
    let home = state.read().home.clone();
    let detections = state.read().detections.clone();
    let scanned = state.read().scanned;
    let detection_count = state.read().detection_count;
    let errors = state.read().errors;
    let scan_errors = state.read().scan_errors.clone();
    let scan_errors_show = state.read().scan_errors_show;
    let last_path = state.read().last_path.clone();
    let scan_ran = state.read().scan_ran;
    let selected = state.read().protection_selected.clone();
    let total_bytes = detections.iter().map(|d| d.size).sum::<u64>();
    let log_path = scan_error_log_path(&home);
    let log_path_for_reveal = log_path.clone();
    let log_path_for_copy = log_path.clone();
    let root_for_copy = root.clone();
    let query_for_copy = filename_query.clone();
    let watch_for_copy = watch.clone();
    let exclude_for_copy = exclude_dirs.clone();
    let errors_for_copy = scan_errors.clone();

    rsx! {
        PageHeader {
            screen: Screen::Protection,
            subtitle: "Find files by name and extension with directory exclusion. Select matches to move to Trash.",
            action_label: Some(if busy { "Stop".into() } else { "Scan".into() }),
            action_enabled: true,
            safety: Safety::Trash,
            on_action: Some(EventHandler::new(move |_| {
                if busy {
                    stop_scan(state);
                } else {
                    start_scan(state);
                }
            })),
        }
        NoticeBanner { state }

        div { class: "card", style: "margin-bottom: 14px; padding: 18px;",
            div { class: "grid grid-2", style: "margin-bottom: 14px;",
                div {
                    div { class: "task-title", style: "margin-bottom: 6px;", "Folder" }
                    input {
                        class: "field",
                        value: "{root}",
                        disabled: busy,
                        placeholder: "/path/to/search",
                        oninput: move |e| state.write().root = e.value(),
                    }
                }
                div {
                    div { class: "task-title", style: "margin-bottom: 6px;",
                        "Targeted filename(s) "
                        span { style: "color: #ef4444;", "*" }
                        span { style: "font-weight: 400; font-size: 11px; color: var(--ink-mute);", " (required, comma-separated)" }
                    }
                    input {
                        class: "field",
                        value: "{filename_query}",
                        disabled: busy,
                        required: true,
                        placeholder: "e.g. sable, setup, log (required)",
                        oninput: move |e| state.write().filename_query = e.value(),
                    }
                }
            }
            div { class: "grid grid-2",
                div {
                    div { class: "task-title", style: "margin-bottom: 6px;", "Extensions" }
                    input {
                        class: "field",
                        value: "{watch}",
                        disabled: busy,
                        placeholder: "dmg, pkg, zip (leave blank for any)",
                        oninput: move |e| state.write().watch = e.value(),
                    }
                }
                div {
                    div { class: "task-title", style: "margin-bottom: 6px;", "Exclude Folders" }
                    input {
                        class: "field",
                        value: "{exclude_dirs}",
                        disabled: busy,
                        placeholder: "e.g. node_modules, .gradle, npm, target",
                        oninput: move |e| state.write().exclude_dirs = e.value(),
                    }
                }
            }
            div { style: "display: flex; justify-content: flex-end; margin-top: 12px;",
                UnlimitedToggle { state }
            }
            if busy || scan_ran {
                div { class: "summary-bar", style: "margin: 14px 0 0; box-shadow: none; display: flex; flex-wrap: wrap; gap: 10px; justify-content: space-between; align-items: center;",
                    div { style: "display: flex; flex-wrap: wrap; gap: 16px; align-items: center;",
                        if busy {
                            div { class: "spinner", style: "width: 14px; height: 14px; border-width: 2px;" }
                        }
                        span { strong { "{format_count(scanned)}" } " checked" }
                        span { strong { "{format_count(detection_count)}" } " matches" }
                        if errors > 0 {
                            span {
                                style: "color: #ef4444; cursor: pointer; text-decoration: underline;",
                                onclick: move |_| {
                                    let next = !state.read().scan_errors_show;
                                    state.write().scan_errors_show = next;
                                },
                                strong { "{format_count(errors)}" }
                                " errors"
                            }
                        }
                    }
                    if busy {
                        button {
                            class: "btn btn-secondary",
                            style: "min-height: 32px; padding: 0 14px; font-size: var(--text-xs);",
                            onclick: move |_| stop_scan(state),
                            "Stop Scan"
                        }
                    }
                }
                if busy && !last_path.is_empty() {
                    p { class: "row-sub", style: "margin-top: 8px; font-family: monospace;",
                        "Scanning: {last_path}"
                    }
                }
                if errors > 0 || !scan_errors.is_empty() {
                    div {
                        style: "margin-top: 12px; padding: 10px 12px; border-radius: 8px; border: 1px solid rgba(239, 68, 68, 0.35); background: rgba(239, 68, 68, 0.06);",
                        div {
                            style: "display: flex; flex-wrap: wrap; gap: 8px; justify-content: space-between; align-items: center;",
                            span { style: "font-size: 12px; color: #ef4444;",
                                strong { "{format_count(errors)} error(s)" }
                                " logged (scan continued past unreadable paths)"
                            }
                            div { style: "display: flex; gap: 6px; align-items: center;",
                                button {
                                    class: "btn btn-ghost",
                                    style: "min-height: 26px; padding: 0 8px; font-size: 11px;",
                                    onclick: move |_| {
                                        let next = !state.read().scan_errors_show;
                                        state.write().scan_errors_show = next;
                                    },
                                    if scan_errors_show { "Hide" } else { "Details" }
                                }
                                button {
                                    class: "btn btn-ghost",
                                    style: "min-height: 26px; padding: 0 8px; font-size: 11px;",
                                    onclick: move |_| {
                                        let mut report = format!(
                                            "Sable v{} — File Finder Error Report\nFolder: {root_for_copy}\nFilenames: {query_for_copy}\nExtensions: {watch_for_copy}\nExcluded: {exclude_for_copy}\nChecked: {scanned}\nMatches: {detection_count}\nErrors: {errors}\nLog file: {}\n\nRecent errors:\n",
                                            env!("CARGO_PKG_VERSION"),
                                            log_path_for_copy.display()
                                        );
                                        for line in &errors_for_copy {
                                            report.push_str(line);
                                            report.push('\n');
                                        }
                                        copy_to_clipboard(&report);
                                        state.write().notice = Some(Notice {
                                            ok: true,
                                            text: "Copied File Finder error report to clipboard.".into(),
                                            refresh: None,
                                        });
                                    },
                                    "Copy Report"
                                }
                                button {
                                    class: "btn btn-ghost",
                                    style: "min-height: 26px; padding: 0 8px; font-size: 11px;",
                                    onclick: move |_| reveal(&log_path_for_reveal),
                                    "Reveal Log"
                                }
                            }
                        }
                        if scan_errors_show && !scan_errors.is_empty() {
                            div {
                                style: "margin-top: 8px; max-height: 180px; overflow-y: auto; font-family: monospace; font-size: 11px; line-height: 1.5; color: var(--ink-mute); white-space: pre-wrap; word-break: break-all;",
                                for err_line in scan_errors.iter().rev() {
                                    div { "{err_line}" }
                                }
                            }
                            if errors as usize > scan_errors.len() {
                                p { class: "row-sub", style: "margin-top: 6px; font-size: 11px;",
                                    "Showing latest {scan_errors.len()} of {format_count(errors)} errors. Full log saved at {pretty(&home, &log_path)}."
                                }
                            }
                        }
                    }
                }
            }
        }

        if detections.is_empty() {
            div { class: "card",
                if busy {
                    div { class: "loading",
                        div { class: "spinner" }
                        div { style: "margin-top: 8px;", "Scanning files..." }
                        button {
                            class: "btn btn-secondary",
                            style: "margin-top: 12px; padding: 4px 14px; font-size: 12px;",
                            onclick: move |_| stop_scan(state),
                            "Stop"
                        }
                    }
                } else if scan_ran {
                    div { class: "empty",
                        h3 { "No matches" }
                        p { "Nothing matching those names or extensions showed up in this folder." }
                    }
                } else {
                    div { class: "empty",
                        h3 { "Ready to scan" }
                        p { "Choose a folder and enter one or more targeted filenames, then press Scan." }
                    }
                }
            }
        } else {
            {
                let deletable_paths: Vec<PathBuf> = detections
                    .iter()
                    .filter(|d| !is_system_protected_path(&d.path))
                    .map(|d| d.path.clone())
                    .collect();
                let selected_visible: Vec<PathBuf> = deletable_paths
                    .iter()
                    .filter(|p| selected.contains(*p))
                    .cloned()
                    .collect();
                let sel_count = selected_visible.len();
                let all_selected = !deletable_paths.is_empty() && sel_count == deletable_paths.len();
                let deletable_for_all = deletable_paths.clone();
                let sel_for_delete = selected_visible.clone();

                rsx! {
                    div { class: "summary-bar", style: "margin-bottom: 8px; display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap;",
                        div { style: "display: flex; gap: 14px; align-items: center; flex-wrap: wrap;",
                            span { strong { "{detections.len()}" } " matches found" }
                            span { "Total size: " strong { "{format_bytes(total_bytes)}" } }
                            if sel_count > 0 {
                                span { strong { "{sel_count}" } " selected" }
                            }
                        }
                        div { style: "display: flex; gap: 8px; align-items: center;",
                            button {
                                class: "btn btn-ghost",
                                style: "font-size: 11px; padding: 4px 10px;",
                                disabled: busy || deletable_paths.is_empty(),
                                onclick: move |_| {
                                    let mut s = state.write();
                                    if all_selected {
                                        for p in &deletable_for_all {
                                            s.protection_selected.remove(p);
                                        }
                                    } else {
                                        for p in &deletable_for_all {
                                            s.protection_selected.insert(p.clone());
                                        }
                                    }
                                },
                                if all_selected { "Clear selection" } else { "Select all" }
                            }
                            if sel_count > 0 {
                                button {
                                    class: "btn btn-danger",
                                    style: "font-size: 11px; padding: 4px 10px;",
                                    disabled: busy,
                                    onclick: move |_| {
                                        let count = sel_for_delete.len();
                                        state.write().confirm = Some(Confirm {
                                            heading: format!("Move {count} file(s) to Trash?"),
                                            body: "Selected files will be moved to the Trash so you can restore them.".into(),
                                            action: "Move to Trash",
                                            kind: ConfirmKind::TrashDetections(sel_for_delete.clone()),
                                        });
                                    },
                                    "Delete Selected ({sel_count})"
                                }
                            }
                        }
                    }
                    div { class: "card",
                        for hit in detections {
                            {
                                let path_reveal = hit.path.clone();
                                let path_check = hit.path.clone();
                                let path_trash = hit.path.clone();
                                let name = file_name(&hit.path);
                                let name_confirm = name.clone();
                                let (cat_color, cat_label) = space_category_style(false, &name);
                                let parent_dir = hit.path.parent().map(|p| pretty(&home, p)).unwrap_or_default();
                                let can_delete = !is_system_protected_path(&hit.path);
                                let checked = selected.contains(&hit.path);

                                rsx! {
                                    div {
                                        class: "row",
                                        style: "align-items: center; padding: 10px 12px; cursor: pointer;",
                                        onclick: move |_| reveal(&path_reveal),
                                        input {
                                            r#type: "checkbox",
                                            checked: checked,
                                            disabled: busy || !can_delete,
                                            style: "margin-right: 4px; cursor: pointer;",
                                            onclick: move |e| e.stop_propagation(),
                                            onchange: move |e| {
                                                let mut s = state.write();
                                                if e.checked() {
                                                    s.protection_selected.insert(path_check.clone());
                                                } else {
                                                    s.protection_selected.remove(&path_check);
                                                }
                                            },
                                        }
                                        div {
                                            style: "width: 32px; height: 32px; border-radius: 6px; background: {cat_color}18; display: flex; align-items: center; justify-content: center; flex-shrink: 0; border: 1px solid {cat_color}33;",
                                            svg {
                                                width: "16",
                                                height: "16",
                                                view_box: "0 0 24 24",
                                                fill: "none",
                                                stroke: "{cat_color}",
                                                stroke_width: "2",
                                                stroke_linecap: "round",
                                                stroke_linejoin: "round",
                                                path { d: "M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" }
                                                polyline { points: "14 2 14 8 20 8" }
                                            }
                                        }
                                        div { class: "row-body", style: "min-width: 0;",
                                            div { style: "display: flex; align-items: center; gap: 8px; flex-wrap: wrap;",
                                                span { class: "row-title", style: "font-weight: 600; font-size: 13px;", "{name}" }
                                                if !hit.extension.is_empty() {
                                                    span {
                                                        style: "font-size: 10px; font-weight: 700; padding: 1px 6px; border-radius: 4px; background: {cat_color}22; color: {cat_color}; border: 1px solid {cat_color}55; text-transform: uppercase;",
                                                        ".{hit.extension}"
                                                    }
                                                }
                                                span {
                                                    style: "font-size: 10px; font-weight: 500; padding: 1px 6px; border-radius: 4px; background: rgba(255, 255, 255, 0.06); color: var(--ink-mute);",
                                                    "{cat_label}"
                                                }
                                            }
                                            div { class: "row-sub", style: "display: flex; align-items: center; gap: 6px; margin-top: 3px;",
                                                span { style: "opacity: 0.6; font-size: 11px;", "{parent_dir}" }
                                                span { style: "opacity: 0.3;", "·" }
                                                span { style: "color: var(--ink-mute); font-size: 11px;", "{hit.note}" }
                                            }
                                        }
                                        div { class: "row-meta", style: "display: flex; align-items: center; gap: 8px;",
                                            span { style: "font-weight: 600; font-size: 13px;", "{format_bytes(hit.size)}" }
                                            button {
                                                class: "btn btn-ghost",
                                                style: "padding: 4px 8px; font-size: 11px; display: flex; align-items: center; gap: 5px;",
                                                onclick: move |e| {
                                                    e.stop_propagation();
                                                    reveal(&hit.path);
                                                },
                                                svg {
                                                    width: "13",
                                                    height: "13",
                                                    view_box: "0 0 24 24",
                                                    fill: "none",
                                                    stroke: "currentColor",
                                                    stroke_width: "2",
                                                    stroke_linecap: "round",
                                                    stroke_linejoin: "round",
                                                    path { d: "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z" }
                                                }
                                                span { "Finder" }
                                            }
                                            if can_delete {
                                                button {
                                                    class: "btn btn-danger",
                                                    style: "padding: 4px 8px; font-size: 11px;",
                                                    disabled: busy,
                                                    onclick: move |e| {
                                                        e.stop_propagation();
                                                        state.write().confirm = Some(Confirm {
                                                            heading: format!("Move \"{name_confirm}\" to Trash?"),
                                                            body: format!("{} will be moved to the Trash.", path_trash.display()),
                                                            action: "Move to Trash",
                                                            kind: ConfirmKind::TrashDetections(vec![path_trash.clone()]),
                                                        });
                                                    },
                                                    "Delete"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

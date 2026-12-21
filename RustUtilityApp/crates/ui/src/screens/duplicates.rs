use std::path::PathBuf;

use dioxus::prelude::*;

use crate::actions::{load, start_duplicates};
use crate::components::{NoticeBanner, PageHeader, Safety, UnlimitedToggle};
use crate::state::{AppState, Confirm, ConfirmKind, Screen};
use crate::util::{file_name, format_bytes, pretty, reveal};

#[component]
pub fn DuplicatesScreen(mut state: Signal<AppState>) -> Element {
    let busy = state.read().busy;
    let home = state.read().home.clone();
    let root = state.read().duplicates_root.clone();
    let report = state.read().duplicates.clone();
    let selected = state.read().duplicates_selected.clone();

    rsx! {
        PageHeader {
            screen: Screen::Duplicates,
            subtitle: "Walks the full tree under your folder (build/, Documents/, Library/, …). Skips only node_modules, .git, target, Gradle/npm caches. 64KB+ files.",
            safety: Safety::Trash,
            action_label: Some(if busy { "Scanning…".into() } else { "Scan".into() }),
            action_enabled: !busy,
            on_action: Some(EventHandler::new(move |_| start_duplicates(state))),
        }
        NoticeBanner { state }

        div { class: "card", style: "margin-bottom: 14px;",
            div { style: "display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap; margin-bottom: 6px;",
                div { class: "task-title", style: "margin: 0;", "Folder to scan" }
                UnlimitedToggle { state }
            }
            input {
                class: "field",
                value: "{root}",
                disabled: busy,
                oninput: move |e| state.write().duplicates_root = e.value(),
            }
        }

        if let Some(report) = report {
            {
                let extra_copies: Vec<PathBuf> = report
                    .groups
                    .iter()
                    .flat_map(|g| g.paths.iter().skip(1).cloned())
                    .collect();
                let all_paths: Vec<PathBuf> = report
                    .groups
                    .iter()
                    .flat_map(|g| g.paths.iter().cloned())
                    .collect();
                let selected_vec: Vec<PathBuf> = all_paths
                    .iter()
                    .filter(|p| selected.contains(*p))
                    .cloned()
                    .collect();
                let sel_count = selected_vec.len();
                let sel_for_delete = selected_vec.clone();
                let has_extras = !extra_copies.is_empty();
                rsx! {
                    div { class: "summary-bar", style: "display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap;",
                        div { style: "display: flex; gap: 12px; align-items: center; flex-wrap: wrap;",
                            span { strong { "{report.groups.len()}" } " duplicate groups" }
                            span { strong { "{format_bytes(report.wasted_bytes)}" } " reclaimable (keep 1 copy each)" }
                            span { "{report.scanned} files scanned" }
                            if sel_count > 0 {
                                span { strong { "{sel_count}" } " selected" }
                            }
                            if report.cap_hit {
                                span { style: "color: var(--warn);", "Capped at 120k files — enable Unlimited Resources or narrow folder" }
                            }
                        }
                        if has_extras {
                            div { style: "display: flex; gap: 8px; align-items: center; flex-wrap: wrap;",
                                button {
                                    class: "btn btn-ghost",
                                    style: "font-size: 11px; padding: 4px 10px;",
                                    disabled: busy,
                                    onclick: move |_| {
                                        let mut s = state.write();
                                        s.duplicates_selected.clear();
                                        for p in &extra_copies {
                                            s.duplicates_selected.insert(p.clone());
                                        }
                                    },
                                    "Select extras (keep 1)"
                                }
                                if sel_count > 0 {
                                    button {
                                        class: "btn btn-ghost",
                                        style: "font-size: 11px; padding: 4px 10px;",
                                        disabled: busy,
                                        onclick: move |_| state.write().duplicates_selected.clear(),
                                        "Clear"
                                    }
                                    button {
                                        class: "btn btn-danger",
                                        style: "font-size: 11px; padding: 4px 10px;",
                                        disabled: busy,
                                        onclick: move |_| {
                                            let count = sel_for_delete.len();
                                            state.write().confirm = Some(Confirm {
                                                heading: format!("Move {count} duplicate(s) to Trash?"),
                                                body: "Selected duplicate files will go to the Trash so you can restore them if needed.".into(),
                                                action: "Move to Trash",
                                                kind: ConfirmKind::TrashDuplicates(sel_for_delete.clone()),
                                            });
                                        },
                                        "Delete Selected ({sel_count})"
                                    }
                                }
                            }
                        }
                    }
                    if report.groups.is_empty() {
                        div { class: "card empty",
                            h3 { "No duplicates found" }
                            p { "Nothing identical over 64KB under this folder." }
                        }
                    } else {
                        for group in report.groups {
                            {
                                let paths = group.paths.clone();
                                let bytes = group.bytes;
                                let count = paths.len();
                                rsx! {
                                    div { class: "card", style: "margin-bottom: 12px;",
                                        div { class: "task-title", "{count} copies · {format_bytes(bytes)} each" }
                                        for path in paths {
                                            {
                                                let path_show = path.clone();
                                                let path_check = path.clone();
                                                let path_trash = path.clone();
                                                let name = file_name(&path);
                                                let name_confirm = name.clone();
                                                let checked = selected.contains(&path);
                                                rsx! {
                                                    div { class: "row",
                                                        input {
                                                            r#type: "checkbox",
                                                            checked: checked,
                                                            disabled: busy,
                                                            style: "margin-right: 8px; cursor: pointer;",
                                                            onchange: move |e| {
                                                                let mut s = state.write();
                                                                if e.checked() {
                                                                    s.duplicates_selected.insert(path_check.clone());
                                                                } else {
                                                                    s.duplicates_selected.remove(&path_check);
                                                                }
                                                            },
                                                        }
                                                        div { class: "row-body",
                                                            div { class: "row-title", "{name}" }
                                                            div { class: "row-sub", "{pretty(&home, &path)}" }
                                                        }
                                                        div { class: "row-actions", style: "display: flex; gap: 6px;",
                                                            button {
                                                                class: "btn btn-ghost",
                                                                onclick: move |_| reveal(&path_show),
                                                                "Reveal"
                                                            }
                                                            button {
                                                                class: "btn btn-danger",
                                                                style: "font-size: 11px; padding: 4px 10px;",
                                                                disabled: busy,
                                                                onclick: move |_| {
                                                                    state.write().confirm = Some(Confirm {
                                                                        heading: format!("Move \"{name_confirm}\" to Trash?"),
                                                                        body: format!("{} will be moved to the Trash.", path_trash.display()),
                                                                        action: "Move to Trash",
                                                                        kind: ConfirmKind::TrashDuplicates(vec![path_trash.clone()]),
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
        } else if busy {
            div { class: "card loading", div { class: "spinner" } "Hashing and comparing…" }
        } else {
            div { class: "card empty",
                h3 { "No scan yet" }
                p { "Set a parent path like /Users/you or ~ — scan walks the whole tree under it." }
                button {
                    class: "btn btn-primary",
                    style: "margin-top: 12px;",
                    onclick: move |_| load(state, Screen::Duplicates),
                    "Load"
                }
            }
        }
    }
}

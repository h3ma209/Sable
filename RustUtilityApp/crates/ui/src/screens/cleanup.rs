use std::path::PathBuf;

use dioxus::prelude::*;

use crate::actions::load;
use crate::components::{NoticeBanner, PageHeader, Safety, UnlimitedToggle};
use crate::state::{AppState, Confirm, ConfirmKind, Screen};
use crate::util::{describe_junk, format_bytes, pretty, reveal};

#[component]
fn JunkList(
    mut state: Signal<AppState>,
    home: PathBuf,
    items: Vec<engine::JunkRoot>,
    busy: bool,
) -> Element {
    if items.is_empty() {
        return rsx! {
            div { class: "card",
                if busy {
                    div { class: "loading", div { class: "spinner" } "Measuring folders..." }
                } else {
                    div { class: "empty",
                        h3 { "Nothing listed yet" }
                        p { "Press Refresh to measure known folders." }
                    }
                }
            }
        };
    }
    let total: u64 = items.iter().map(|j| j.bytes).sum();
    let existing_paths: Vec<PathBuf> = items
        .iter()
        .filter(|j| j.exists)
        .map(|j| j.path.clone())
        .collect();
    let selected = state.read().cleanup_selected.clone();
    let selected_in_tab: Vec<PathBuf> = existing_paths
        .iter()
        .filter(|p| selected.contains(*p))
        .cloned()
        .collect();
    let sel_count = selected_in_tab.len();
    let all_selected = !existing_paths.is_empty() && sel_count == existing_paths.len();
    let existing_for_all = existing_paths.clone();
    let sel_for_delete = selected_in_tab.clone();

    rsx! {
        div { class: "summary-bar", style: "display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap;",
            div { style: "display: flex; align-items: center; gap: 12px; flex-wrap: wrap;",
                span { strong { "{format_bytes(total)}" } " across {items.len()} folders" }
                if sel_count > 0 {
                    span { strong { "{sel_count}" } " selected" }
                }
            }
            div { style: "display: flex; align-items: center; gap: 8px; flex-wrap: wrap;",
                button {
                    class: "btn btn-ghost",
                    style: "font-size: 11px; padding: 4px 10px;",
                    disabled: busy || existing_paths.is_empty(),
                    onclick: move |_| {
                        let mut s = state.write();
                        if all_selected {
                            for p in &existing_for_all {
                                s.cleanup_selected.remove(p);
                            }
                        } else {
                            for p in &existing_for_all {
                                s.cleanup_selected.insert(p.clone());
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
                                heading: format!("Move {count} folder(s) to Trash?"),
                                body: "Selected cache and log folders will be moved to the Trash so you can restore them if needed.".into(),
                                action: "Move to Trash",
                                kind: ConfirmKind::TrashRoots(sel_for_delete.clone()),
                            });
                        },
                        "Delete Selected ({sel_count})"
                    }
                }
            }
        }
        div { class: "card",
            for item in items {
                {
                    let path = item.path.clone();
                    let path_show = path.clone();
                    let path_check = path.clone();
                    let path_trash = path.clone();
                    let label = item.label.clone();
                    let label_confirm = label.clone();
                    let bytes = item.bytes;
                    let exists = item.exists;
                    let pretty_path = pretty(&home, &path);
                    let checked = selected.contains(&path);
                    rsx! {
                        div { class: "row",
                            input {
                                r#type: "checkbox",
                                checked: checked,
                                disabled: busy || !exists,
                                style: "margin-right: 8px; cursor: pointer;",
                                onchange: move |e| {
                                    let mut s = state.write();
                                    if e.checked() {
                                        s.cleanup_selected.insert(path_check.clone());
                                    } else {
                                        s.cleanup_selected.remove(&path_check);
                                    }
                                },
                            }
                            div { class: "row-body",
                                div { class: "row-title", "{label}" }
                                div { class: "row-sub",
                                    if exists { "{pretty_path}" } else { "Missing" }
                                    " · {describe_junk(&label)}"
                                }
                            }
                            div { class: "row-meta", "{format_bytes(bytes)}" }
                            div { class: "row-actions", style: "display: flex; gap: 6px;",
                                button {
                                    class: "btn btn-ghost",
                                    onclick: move |_| reveal(&path_show),
                                    "Reveal"
                                }
                                if exists {
                                    button {
                                        class: "btn btn-danger",
                                        style: "font-size: 11px; padding: 4px 10px;",
                                        disabled: busy,
                                        onclick: move |_| {
                                            state.write().confirm = Some(Confirm {
                                                heading: format!("Move \"{label_confirm}\" to Trash?"),
                                                body: format!("{} will be moved to the Trash.", path_trash.display()),
                                                action: "Move to Trash",
                                                kind: ConfirmKind::TrashRoot(path_trash.clone()),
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

#[component]
pub fn CleanupScreen(mut state: Signal<AppState>) -> Element {
    let busy = state.read().busy;
    let home = state.read().home.clone();
    let tab = state.read().cleanup_tab;
    let junk = state.read().junk.clone();
    let dev_junk = state.read().dev_junk.clone();

    rsx! {
        PageHeader {
            screen: Screen::Cleanup,
            subtitle: "Caches, logs, and dev tool leftovers. Select items to move to Trash or reveal in Finder.",
            safety: Safety::Trash,
            action_label: Some("Refresh".into()),
            action_enabled: !busy,
            on_action: Some(EventHandler::new(move |_| {
                state.write().loaded.remove(&Screen::Cleanup);
                state.write().junk.clear();
                state.write().dev_junk.clear();
                load(state, Screen::Cleanup);
            })),
        }
        NoticeBanner { state }

        div { style: "display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap; margin-bottom: 8px;",
            div { class: "tabs", style: "margin: 0;",
                button {
                    class: if tab == 0 { "tab active" } else { "tab" },
                    onclick: move |_| state.write().cleanup_tab = 0,
                    "Caches & logs"
                }
                button {
                    class: if tab == 1 { "tab active" } else { "tab" },
                    onclick: move |_| state.write().cleanup_tab = 1,
                    "Dev junk"
                }
            }
            UnlimitedToggle { state }
        }

        if tab == 0 {
            JunkList { state, home: home.clone(), items: junk, busy }
        } else {
            JunkList { state, home, items: dev_junk, busy }
        }
    }
}

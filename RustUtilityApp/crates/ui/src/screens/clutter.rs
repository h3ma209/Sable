use std::path::PathBuf;

use dioxus::prelude::*;

use crate::actions::start_clutter;
use crate::components::{NoticeBanner, PageHeader, Safety, UnlimitedToggle};
use crate::state::{AppState, Confirm, ConfirmKind, Screen};
use crate::util::{file_name, format_bytes, pretty, reveal};

#[component]
pub fn ClutterScreen(mut state: Signal<AppState>) -> Element {
    let busy = state.read().busy;
    let home = state.read().home.clone();
    let clutter = state.read().clutter.clone();
    let loaded = state.read().loaded.contains(&Screen::Clutter);
    let tab = state.read().clutter_tab;
    let selected = state.read().clutter_selected.clone();

    let filter = state.read().clutter_filter.clone();

    let mut files: Vec<_> = clutter
        .into_iter()
        .filter(|f| {
            filter.is_empty()
                || file_name(&f.path).to_lowercase().contains(&filter.to_lowercase())
                || f.path.display().to_string().to_lowercase().contains(&filter.to_lowercase())
        })
        .collect();
    if tab == 1 {
        files.sort_by(|a, b| {
            file_name(&a.path)
                .to_lowercase()
                .cmp(&file_name(&b.path).to_lowercase())
        });
    } else {
        files.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    }
    let visible_paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
    let selected_visible: Vec<PathBuf> = visible_paths
        .iter()
        .filter(|p| selected.contains(*p))
        .cloned()
        .collect();
    let sel_count = selected_visible.len();
    let all_selected = !visible_paths.is_empty() && sel_count == visible_paths.len();
    let visible_for_all = visible_paths.clone();
    let sel_for_delete = selected_visible.clone();

    rsx! {
        PageHeader {
            screen: Screen::Clutter,
            subtitle: "Large files in Downloads (50 MB+). Select files to move to Trash or reveal in Finder.",
            safety: Safety::Trash,
            action_label: Some(if busy { "Scanning…".into() } else { "Scan".into() }),
            action_enabled: !busy,
            on_action: Some(EventHandler::new(move |_| {
                state.write().loaded.insert(Screen::Clutter);
                state.write().clutter.clear();
                start_clutter(state);
            })),
        }
        NoticeBanner { state }

        div { style: "display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap; margin-bottom: 8px;",
            div { class: "tabs", style: "margin: 0;",
                button {
                    class: if tab == 0 { "tab active" } else { "tab" },
                    onclick: move |_| state.write().clutter_tab = 0,
                    "Largest"
                }
                button {
                    class: if tab == 1 { "tab active" } else { "tab" },
                    onclick: move |_| state.write().clutter_tab = 1,
                    "Name"
                }
            }
            UnlimitedToggle { state }
        }

        div { class: "toolbar",
            input {
                class: "field",
                style: "flex: 1 1 240px; max-width: 460px; min-width: 180px;",
                placeholder: "Filter downloads by name…",
                value: "{filter}",
                oninput: move |e| state.write().clutter_filter = e.value(),
            }
            if !files.is_empty() {
                button {
                    class: "btn btn-ghost",
                    style: "font-size: 11px; padding: 4px 10px;",
                    disabled: busy,
                    onclick: move |_| {
                        let mut s = state.write();
                        if all_selected {
                            for p in &visible_for_all {
                                s.clutter_selected.remove(p);
                            }
                        } else {
                            for p in &visible_for_all {
                                s.clutter_selected.insert(p.clone());
                            }
                        }
                    },
                    if all_selected { "Clear selection" } else { "Select all" }
                }
            }
            if sel_count > 0 {
                button {
                    class: "btn btn-danger",
                    style: "font-size: 11px; padding: 4px 10px;",
                    disabled: busy,
                    onclick: move |_| {
                        let count = sel_for_delete.len();
                        state.write().confirm = Some(Confirm {
                            heading: format!("Move {count} download(s) to Trash?"),
                            body: "Selected files will go to the Trash so you can restore them.".into(),
                            action: "Move to Trash",
                            kind: ConfirmKind::TrashDownloads(sel_for_delete.clone()),
                        });
                    },
                    "Delete Selected ({sel_count})"
                }
            }
        }

        if files.is_empty() {
            div { class: "card",
                if busy {
                    div { class: "loading", div { class: "spinner" } "Looking through Downloads..." }
                } else if loaded {
                    div { class: "empty",
                        h3 { "No large downloads" }
                        p { "Nothing over 50 MB showed up in Downloads." }
                    }
                } else {
                    div { class: "empty",
                        h3 { "Ready to scan" }
                        p { "Press Scan to find large files in Downloads." }
                    }
                }
            }
        } else {
            div { class: "card",
                for file in files {
                    {
                        let path = file.path.clone();
                        let path_check = file.path.clone();
                        let path_trash = file.path.clone();
                        let name = file_name(&file.path);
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
                                            s.clutter_selected.insert(path_check.clone());
                                        } else {
                                            s.clutter_selected.remove(&path_check);
                                        }
                                    },
                                }
                                div { class: "row-body",
                                    div { class: "row-title", "{name}" }
                                    div { class: "row-sub", "{pretty(&home, &file.path)}" }
                                }
                                div { class: "row-meta", "{format_bytes(file.bytes)}" }
                                div { class: "row-actions", style: "display: flex; gap: 6px;",
                                    button {
                                        class: "btn btn-ghost",
                                        onclick: move |_| reveal(&path),
                                        "Reveal"
                                    }
                                    button {
                                        class: "btn btn-danger",
                                        style: "font-size: 11px; padding: 4px 10px;",
                                        disabled: busy,
                                        onclick: move |_| {
                                            state.write().confirm = Some(Confirm {
                                                heading: format!("Move {name_confirm} to Trash?"),
                                                body: "It will go to the Trash so you can restore it.".to_string(),
                                                action: "Move to Trash",
                                                kind: ConfirmKind::TrashDownload(path_trash.clone()),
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

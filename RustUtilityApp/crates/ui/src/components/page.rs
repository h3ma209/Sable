use dioxus::prelude::*;

use crate::state::Screen;
use crate::util::screen_kicker;

#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)]
pub enum Safety {
    ReadOnly,
    Trash,
    Admin,
}

#[component]
pub fn PageHeader(
    screen: Screen,
    subtitle: &'static str,
    safety: Safety,
    action_label: Option<&'static str>,
    action_enabled: bool,
    on_action: Option<EventHandler<()>>,
) -> Element {
    let (badge_class, badge_text) = match safety {
        Safety::ReadOnly => ("safe", "Listen only — disk stays untouched"),
        Safety::Trash => ("trash", "Goes to Trash — easy undo"),
        Safety::Admin => ("admin", "May ask for your Mac password"),
    };

    rsx! {
        header { class: "page-head",
            div { class: "page-titles",
                div { class: "page-kicker", "{screen_kicker(screen)}" }
                h1 { class: "page-title", "{screen.label()}" }
                p { class: "page-sub", "{subtitle}" }
                div { class: "badge-row",
                    span { class: "badge {badge_class}", "{badge_text}" }
                }
            }
            if let Some(label) = action_label {
                button {
                    class: "btn btn-primary",
                    disabled: !action_enabled,
                    onclick: move |_| {
                        if let Some(handler) = on_action {
                            handler.call(());
                        }
                    },
                    "{label}"
                }
            }
        }
    }
}

/// Toggle button for unlimited multi-core / worker-thread resource usage during scans.
#[component]
pub fn UnlimitedToggle(mut state: Signal<crate::state::AppState>) -> Element {
    let enabled = state.read().unlimited_resources;
    let busy = state.read().busy;
    let border = if enabled { "rgba(245, 158, 11, 0.6)" } else { "rgba(255, 255, 255, 0.14)" };
    let bg = if enabled { "rgba(245, 158, 11, 0.14)" } else { "rgba(255, 255, 255, 0.04)" };
    let color = if enabled { "#f59e0b" } else { "var(--ink-mute)" };
    rsx! {
        label {
            style: "display: inline-flex; align-items: center; gap: 6px; font-size: 12px; cursor: pointer; user-select: none; padding: 4px 10px; border-radius: 999px; border: 1px solid {border}; background: {bg}; color: {color};",
            title: "Use all CPU cores & worker threads without artificial scan caps for faster finishing (thread-safe).",
            input {
                r#type: "checkbox",
                checked: enabled,
                disabled: busy,
                style: "accent-color: #f59e0b; cursor: pointer;",
                onchange: move |e| {
                    state.write().unlimited_resources = e.checked();
                },
            }
            span { style: "font-weight: 600;", "Unlimited Resources" }
        }
    }
}

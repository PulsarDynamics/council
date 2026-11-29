//! Top-level shell layout, navigation chrome, and shared formatting/layout helpers.

pub mod company;
pub mod console;
pub mod history;
pub mod knowledge;
pub mod settings;

use chrono::{DateTime, Utc};
use council_core::{EventEnvelope, EventKind, FileChangeKind, InterruptKind};
use rune::{Color, Cx, El, ScrollSpec, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Divider, Kit, ScrollBar, WindowTitlebar};
use serde_json::Value;
use uuid::Uuid;

use crate::state::{BackendCommand, CouncilApp, NavTab, StreamSource};
use crate::theme;

/// Root view entry point registered with `rune::AppSpec`.
pub fn view(s: &CouncilApp, cx: &mut Cx<CouncilApp>) -> El {
    let dark = s.is_dark(cx.system_dark());
    let k = theme::council_kit(dark);
    let mut layer: Vec<El> = Vec::new();

    let titlebar = render_titlebar(s, cx, k, dark);
    let page = match s.active_tab {
        NavTab::Console => console::view(s, k),
        NavTab::Company => company::view(s, k, &mut layer),
        NavTab::Knowledge => knowledge::view(s, k, &mut layer),
        NavTab::History => history::view(s, k),
        NavTab::Settings => settings::view(s, k, &mut layer),
    };

    let body = col()
        .key("council-app")
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(titlebar)
        .child(Divider::horizontal().build(k))
        .child(
            col()
                .key("council-page")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(page),
        );

    rune_kit::root(body, layer)
}

fn render_titlebar(s: &CouncilApp, cx: &Cx<CouncilApp>, k: &Kit, dark: bool) -> El {
    let brand_mark = row()
        .key("brand")
        .gap(8.0)
        .center_y()
        .child(
            el().key("brand-glyph")
                .size(20.0, 20.0)
                .radius(5.0)
                .fill(theme::colors().amber_bg)
                .border(1.0, theme::colors().amber_border)
                .center()
                .child(
                    el().size(7.0, 7.0)
                        .radius(4.0)
                        .fill(theme::colors().primary),
                ),
        )
        .child(
            text("COUNCIL")
                .font(TextStyle {
                    size: 13.0,
                    weight: 700.0,
                    tracking: 1.4,
                    ..k.ty.mono
                })
                .color(k.c.text_base),
        )
        .child(
            text("desktop")
                .font(mono_style(k, 10.5))
                .color(k.c.text_faint),
        );

    let has_interrupt = s.pending_wire_interrupt().is_some() || s.pending_interrupt().is_some();

    let nav_tabs = row()
        .key("top-nav")
        .gap(4.0)
        .center_y()
        .children(NavTab::ALL.iter().map(|&tab| {
            let active = s.active_tab == tab;
            let show_dot = tab == NavTab::Company && has_interrupt;
            let fill = if active {
                k.c.layer_02
            } else {
                Color::TRANSPARENT
            };
            let border_col = if active {
                theme::colors().amber_border
            } else {
                Color::TRANSPARENT
            };
            let fg = if active {
                theme::colors().primary
            } else {
                k.c.text_muted
            };

            let mut item = row()
                .key(format!("nav-{}", tab.label()))
                .role("tab")
                .focusable(true)
                .h(26.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(5.0)
                .fill(fill)
                .border(1.0, border_col)
                .hover(k.c.layer_01)
                .child(
                    text(tab.label())
                        .font(TextStyle {
                            size: 12.0,
                            weight: if active { 600.0 } else { 500.0 },
                            ..k.ty.mono
                        })
                        .color(fg),
                )
                .on_press(move |st: &mut CouncilApp| {
                    st.navigate(tab);
                });

            if show_dot {
                item = item.child(el().size(6.0, 6.0).radius(3.0).fill(theme::colors().amber));
            }
            item
        }));

    let (src_label, src_color, src_bg, src_border) = match s.stream_source {
        StreamSource::Orchestrator => (
            "live :8080",
            theme::colors().emerald,
            theme::colors().emerald_bg,
            theme::colors().emerald_border,
        ),
        StreamSource::Mock => (
            "offline demo",
            theme::colors().amber,
            theme::colors().amber_bg,
            theme::colors().amber_border,
        ),
        StreamSource::Connecting => ("connecting", k.c.text_muted, k.c.layer_02, k.c.border_base),
    };

    let source_pill = row()
        .key("stream-source-pill")
        .h(22.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(11.0)
        .fill(src_bg)
        .border(1.0, src_border)
        .help(if s.stream_source == StreamSource::Mock {
            "Offline demo mode. Click to probe http://127.0.0.1:8080 & Redis."
        } else {
            "Live connection to Council orchestrator & Redis event bus."
        })
        .child(el().size(6.0, 6.0).radius(3.0).fill(src_color))
        .child(text(src_label).font(mono_style(k, 10.5)).color(src_color))
        .on_press(|st: &mut CouncilApp| {
            st.send_cmd(BackendCommand::Reconnect);
        });

    let theme_btn = Button::new(if dark { "dark" } else { "light" })
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Mini)
        .help("Toggle dark / light appearance")
        .on_press(move |st: &mut CouncilApp| {
            st.dark_mode_override = Some(!dark);
        })
        .build(k);

    WindowTitlebar::from_insets(cx.chrome_insets())
        .height(44.0)
        .top_padding(2.0)
        .fill(k.c.bg_deep)
        .leading(brand_mark)
        .tabs(nav_tabs)
        .trailing(source_pill)
        .trailing(theme_btn)
        .build(k)
}

/// Flex-safe scrollable vertical pane with explicit `min_h(0.0)` and `grow(1.0)` on both viewport and bar.
pub fn scrollable_pane(k: &Kit, key: &str, stick_bottom: bool, content: El) -> El {
    let vp = content
        .key(key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom });
    vp.scroll_bar(k).w_full().grow(1.0).min_h(0.0)
}

/// Monospace `TextStyle` tuned for Council's terminal-inspired HUD typography.
pub fn mono_style(k: &Kit, size: f32) -> TextStyle {
    TextStyle {
        size,
        line_height: (size * 1.45).round(),
        ..k.ty.mono
    }
}

/// Uppercase section header bar with an optional trailing widget.
pub fn section_header(k: &Kit, title: &str, right: Option<El>) -> El {
    let mut r = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .center_y()
        .justify_between()
        .gap(8.0)
        .child(
            text(title.to_ascii_uppercase())
                .font(TextStyle {
                    size: 10.5,
                    weight: 600.0,
                    tracking: 0.9,
                    ..k.ty.mono
                })
                .color(k.c.text_muted),
        );
    if let Some(widget) = right {
        r = r.child(widget);
    }
    col()
        .w_full()
        .child(r)
        .child(Divider::horizontal().build(k))
}

/// Rounded status / metadata pill with hairline border.
pub fn pill(k: &Kit, label: &str, fg: Color, bg: Color, border_col: Color) -> El {
    row()
        .px(7.0)
        .py(2.0)
        .radius(4.0)
        .center_y()
        .fill(bg)
        .border(1.0, border_col)
        .child(
            text(label)
                .font(TextStyle {
                    size: 10.5,
                    weight: 500.0,
                    ..k.ty.mono
                })
                .color(fg),
        )
}

/// Interactive pill toggle used for filters, tabs, and source types.
pub fn chip_button(
    k: &Kit,
    key: &str,
    label: &str,
    active: bool,
    accent: Option<Color>,
    on_press: impl Fn(&mut CouncilApp) + 'static,
) -> El {
    let fg = if active {
        accent.unwrap_or(theme::colors().primary)
    } else {
        k.c.text_muted
    };
    let bg = if active {
        accent
            .map(|c| c.alpha(0.16))
            .unwrap_or(theme::colors().amber_bg)
    } else {
        k.c.layer_01
    };
    let border_col = if active {
        accent
            .map(|c| c.alpha(0.45))
            .unwrap_or(theme::colors().amber_border)
    } else {
        k.c.border_base
    };

    row()
        .key(key)
        .role("button")
        .focusable(true)
        .px(8.0)
        .py(4.0)
        .radius(4.0)
        .center_y()
        .fill(bg)
        .border(1.0, border_col)
        .hover(k.c.layer_03)
        .child(
            text(label)
                .font(TextStyle {
                    size: 11.0,
                    weight: if active { 600.0 } else { 400.0 },
                    ..k.ty.mono
                })
                .color(fg),
        )
        .on_press(on_press)
}

/// Status badge colored by common Council workflow/session/task status strings.
pub fn status_badge(k: &Kit, status: &str) -> El {
    let lower = status.trim().to_ascii_lowercase();
    let (fg, bg, border_col) = match lower.as_str() {
        "completed" | "passed" | "approved" | "done" => (
            theme::colors().emerald,
            theme::colors().emerald_bg,
            theme::colors().emerald_border,
        ),
        "running" | "working" | "in_progress" | "active" => (
            theme::colors().sky,
            theme::colors().sky_bg,
            theme::colors().sky_border,
        ),
        "awaiting_human" | "human_approval" | "human_escalation" | "pending" | "waiting" => (
            theme::colors().amber,
            theme::colors().amber_bg,
            theme::colors().amber_border,
        ),
        "failed" | "aborted" | "error" | "rejected" => (
            theme::colors().rose,
            theme::colors().rose_bg,
            theme::colors().rose_border,
        ),
        "cancelled" | "idle" => (k.c.text_muted, k.c.layer_02, k.c.border_base),
        _ => (
            theme::colors().violet,
            theme::colors().violet_bg,
            theme::colors().violet_border,
        ),
    };
    pill(k, status, fg, bg, border_col)
}

/// Copy button that briefly flips to `"Copied"` when `copied_until` is ahead of `clock_secs`.
pub fn copy_button(
    k: &Kit,
    key: &str,
    label: &str,
    copied: bool,
    on_press: impl Fn(&mut CouncilApp, &mut Tx) + 'static,
) -> El {
    Button::new(if copied { "Copied" } else { label })
        .variant(if copied {
            ButtonVariant::Outline
        } else {
            ButtonVariant::GhostMuted
        })
        .control_size(ControlSize::Mini)
        .on_press_tx(on_press)
        .build(k)
        .key(key)
}

/// Compact 8-char UUID prefix matching SvelteKit displays.
pub fn short_id(id: Uuid) -> String {
    let s = id.to_string();
    s.chars().take(8).collect()
}

/// Format timestamp as deterministic `HH:MM:SS` UTC.
pub fn format_hms(dt: DateTime<Utc>) -> String {
    dt.format("%H:%M:%S").to_string()
}

/// Render JSON nicely for Inspector / Checkpoints / Task outputs.
pub fn format_json_pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

/// Key/value metadata row for sidebars and detail footers.
pub fn kv_row(k: &Kit, label: &str, val: &str, val_color: Option<Color>) -> El {
    row()
        .w_full()
        .gap(8.0)
        .items_start()
        .child(
            el().w(78.0)
                .child(text(label).font(mono_style(k, 11.0)).color(k.c.text_faint)),
        )
        .child(
            el().grow(1.0).min_w(0.0).child(
                text(val)
                    .font(mono_style(k, 11.0))
                    .color(val_color.unwrap_or(k.c.text_base))
                    .wrap(),
            ),
        )
}

/// Small alert banner for errors or confirmation notices.
pub fn banner(k: &Kit, msg: &str, is_error: bool) -> El {
    let (fg, bg, border_col) = if is_error {
        (
            theme::colors().rose,
            theme::colors().rose_bg,
            theme::colors().rose_border,
        )
    } else {
        (
            theme::colors().emerald,
            theme::colors().emerald_bg,
            theme::colors().emerald_border,
        )
    };
    row()
        .w_full()
        .px(10.0)
        .py(7.0)
        .radius(4.0)
        .fill(bg)
        .border(1.0, border_col)
        .child(text(msg).font(mono_style(k, 11.5)).color(fg).wrap())
}

/// Short wire event discriminator tag.
pub fn event_kind_tag(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::UserMessage { .. } => "user_message",
        EventKind::AgentMessage { .. } => "agent_message",
        EventKind::AgentMessageDelta { .. } => "agent_message_delta",
        EventKind::AgentThinking { .. } => "agent_thinking",
        EventKind::ToolCall { .. } => "tool_call",
        EventKind::ToolResult { .. } => "tool_result",
        EventKind::FileChange { .. } => "file_change",
        EventKind::AgentStatus { .. } => "agent_status",
        EventKind::LlmCall { .. } => "llm_call",
        EventKind::System { .. } => "system",
        EventKind::SessionCreated { .. } => "session_created",
        EventKind::SessionCompleted { .. } => "session_completed",
        EventKind::SessionCancelled { .. } => "session_cancelled",
        EventKind::Error { .. } => "error",
        EventKind::TaskCreated { .. } => "task_created",
        EventKind::TaskClaimed { .. } => "task_claimed",
        EventKind::TaskUpdated { .. } => "task_updated",
        EventKind::TaskCompleted { .. } => "task_completed",
        EventKind::TaskFailed { .. } => "task_failed",
        EventKind::TaskCancelled { .. } => "task_cancelled",
        EventKind::WorkflowStarted { .. } => "workflow_started",
        EventKind::WorkflowStageAssigned { .. } => "workflow_stage_assigned",
        EventKind::WorkflowStageChanged { .. } => "workflow_stage_changed",
        EventKind::WorkflowCompleted { .. } => "workflow_completed",
        EventKind::WorkflowFailed { .. } => "workflow_failed",
        EventKind::InterruptRequested { .. } => "interrupt_requested",
        EventKind::InterruptResolved { .. } => "interrupt_resolved",
        EventKind::ArtifactCreated { .. } => "artifact_created",
        EventKind::KnowledgeIndexed { .. } => "knowledge_indexed",
    }
}

/// Compact ASCII/Unicode glyph for timeline rows.
pub fn event_glyph(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::UserMessage { .. } => ">",
        EventKind::AgentMessage { .. } | EventKind::AgentMessageDelta { .. } => "*",
        EventKind::AgentThinking { .. } => "~",
        EventKind::ToolCall { .. } => "$",
        EventKind::ToolResult { error: Some(_), .. } => "!",
        EventKind::ToolResult { .. } => "+",
        EventKind::FileChange { .. } => "#",
        EventKind::AgentStatus { .. } => "o",
        EventKind::LlmCall { .. } => "%",
        EventKind::System { .. } | EventKind::SessionCreated { .. } => "-",
        EventKind::SessionCompleted { .. } | EventKind::WorkflowCompleted { .. } => "=",
        EventKind::SessionCancelled { .. }
        | EventKind::TaskFailed { .. }
        | EventKind::TaskCancelled { .. }
        | EventKind::WorkflowFailed { .. }
        | EventKind::Error { .. } => "x",
        EventKind::TaskCreated { .. }
        | EventKind::TaskClaimed { .. }
        | EventKind::TaskUpdated { .. }
        | EventKind::TaskCompleted { .. } => "t",
        EventKind::WorkflowStarted { .. }
        | EventKind::WorkflowStageAssigned { .. }
        | EventKind::WorkflowStageChanged { .. } => "@",
        EventKind::InterruptRequested { .. } | EventKind::InterruptResolved { .. } => "?",
        EventKind::ArtifactCreated { .. } => "a",
        EventKind::KnowledgeIndexed { .. } => "k",
    }
}

/// Primary actor associated with a wire event, if any.
pub fn event_actor(kind: &EventKind) -> Option<&str> {
    match kind {
        EventKind::UserMessage { .. } => Some("operator"),
        EventKind::AgentMessage { agent, .. }
        | EventKind::AgentMessageDelta { agent, .. }
        | EventKind::AgentThinking { agent, .. }
        | EventKind::ToolCall { agent, .. }
        | EventKind::ToolResult { agent, .. }
        | EventKind::AgentStatus { agent, .. }
        | EventKind::LlmCall { agent, .. } => Some(agent.as_str()),
        EventKind::TaskCreated { task }
        | EventKind::TaskUpdated { task, .. }
        | EventKind::TaskCancelled { task } => Some(task.created_by.as_str()),
        EventKind::TaskClaimed { task }
        | EventKind::TaskCompleted { task }
        | EventKind::TaskFailed { task } => {
            task.owner.as_deref().or(Some(task.created_by.as_str()))
        }
        _ => None,
    }
}

/// Palette tuple `(fg, bg, border)` for a wire event row.
pub fn event_palette(env: &EventEnvelope, k: &Kit) -> (Color, Color, Color) {
    if let Some(actor) = event_actor(&env.event.kind) {
        if actor != "operator" {
            let fg = theme::accent_of(Some(actor));
            return (fg, fg.alpha(0.08), fg.alpha(0.28));
        }
    }
    match &env.event.kind {
        EventKind::UserMessage { .. } | EventKind::SessionCreated { .. } => (
            theme::colors().primary,
            theme::colors().amber_bg,
            theme::colors().amber_border,
        ),
        EventKind::FileChange { .. } => (
            theme::colors().sky,
            theme::colors().sky_bg,
            theme::colors().sky_border,
        ),
        EventKind::InterruptRequested { .. } => (
            theme::colors().amber,
            theme::colors().amber_bg,
            theme::colors().amber_border,
        ),
        EventKind::Error { .. }
        | EventKind::WorkflowFailed { .. }
        | EventKind::TaskFailed { .. }
        | EventKind::SessionCancelled { .. } => (
            theme::colors().rose,
            theme::colors().rose_bg,
            theme::colors().rose_border,
        ),
        EventKind::SessionCompleted { .. }
        | EventKind::WorkflowCompleted { .. }
        | EventKind::TaskCompleted { .. } => (
            theme::colors().emerald,
            theme::colors().emerald_bg,
            theme::colors().emerald_border,
        ),
        EventKind::KnowledgeIndexed { .. } | EventKind::ArtifactCreated { .. } => (
            theme::colors().violet,
            theme::colors().violet_bg,
            theme::colors().violet_border,
        ),
        _ => (k.c.text_muted, k.c.layer_01, k.c.border_base),
    }
}

/// Concise text shown in the Console timeline row.
pub fn event_summary(kind: &EventKind) -> String {
    match kind {
        EventKind::UserMessage { content } => content.clone(),
        EventKind::AgentMessage { content, .. } => content.clone(),
        EventKind::AgentMessageDelta { delta, .. } => delta.clone(),
        EventKind::AgentThinking { content, .. } => content.clone(),
        EventKind::ToolCall { tool, args, .. } => {
            format!("{tool}({})", summarize_args(args))
        }
        EventKind::ToolResult {
            tool,
            result,
            error,
            ..
        } => {
            if let Some(err) = error {
                format!("{tool} error: {err}")
            } else {
                format!("{tool} -> {}", summarize_value(result))
            }
        }
        EventKind::FileChange { path, kind, .. } => {
            let k_str = match kind {
                FileChangeKind::Created => "created",
                FileChangeKind::Modified => "modified",
                FileChangeKind::Deleted => "deleted",
            };
            format!("{k_str} {path}")
        }
        EventKind::AgentStatus { agent, status } => {
            format!("{agent} -> {status:?}").to_ascii_lowercase()
        }
        EventKind::LlmCall {
            model,
            prompt_tokens,
            completion_tokens,
            duration_ms,
            ..
        } => format!("{model} ({prompt_tokens}+{completion_tokens} tok, {duration_ms}ms)"),
        EventKind::System { message } => message.clone(),
        EventKind::SessionCreated { goal } => format!("Session started: {goal}"),
        EventKind::SessionCompleted { summary } => format!("Completed: {summary}"),
        EventKind::SessionCancelled { reason } => format!("Cancelled: {reason}"),
        EventKind::Error { source, message } => format!("Error ({source}): {message}"),
        EventKind::TaskCreated { task } => format!("+ task: {}", task.title),
        EventKind::TaskClaimed { task } => format!(
            "claimed: {} ({})",
            task.title,
            task.owner.as_deref().unwrap_or("?")
        ),
        EventKind::TaskUpdated { task, changes } => {
            if changes.is_empty() {
                format!("updated {}", task.title)
            } else {
                format!("updated {} ({})", task.title, changes.join(", "))
            }
        }
        EventKind::TaskCompleted { task } => format!("done: {}", task.title),
        EventKind::TaskFailed { task } => format!("failed: {}", task.title),
        EventKind::TaskCancelled { task } => format!("cancelled: {}", task.title),
        EventKind::WorkflowStarted { template, idea, .. } => {
            format!("Workflow ({template}) started: {idea}")
        }
        EventKind::WorkflowStageAssigned { stage, .. } => {
            format!("Stage assigned: {}", stage.as_str())
        }
        EventKind::WorkflowStageChanged {
            from_stage,
            to_stage,
            retry_count,
            ..
        } => {
            format!(
                "Stage {} -> {} (retry {retry_count})",
                from_stage.as_str(),
                to_stage.as_str()
            )
        }
        EventKind::WorkflowCompleted { summary, .. } => format!("Workflow completed: {summary}"),
        EventKind::WorkflowFailed { stage, error, .. } => {
            format!("Workflow failed at {}: {error}", stage.as_str())
        }
        EventKind::InterruptRequested { kind, .. } => {
            format!("HITL decision required ({})", interrupt_kind_str(*kind))
        }
        EventKind::InterruptResolved { kind, .. } => {
            format!("Interrupt resolved ({})", interrupt_kind_str(*kind))
        }
        EventKind::ArtifactCreated { kind, title, .. } => {
            format!("Artifact created ({}): {title}", kind.as_str())
        }
        EventKind::KnowledgeIndexed {
            collection,
            chunk_count,
            ..
        } => format!("Indexed {chunk_count} chunks in {collection}"),
    }
}

fn interrupt_kind_str(kind: InterruptKind) -> &'static str {
    match kind {
        InterruptKind::PrdReview => "prd_review",
        InterruptKind::QaEscalation => "qa_escalation",
        InterruptKind::AskUser => "ask_user",
    }
}

/// Rich Markdown or formatted text for History event cards.
pub fn event_body_markdown(kind: &EventKind) -> String {
    match kind {
        EventKind::AgentMessage { content, .. }
        | EventKind::UserMessage { content }
        | EventKind::AgentThinking { content, .. } => content.clone(),
        EventKind::FileChange { path, diff, .. } => {
            if let Some(d) = diff {
                format!("**{path}**\n```diff\n{d}\n```")
            } else {
                format!("`{path}`")
            }
        }
        _ => event_summary(kind),
    }
}

/// Structured key-value metadata shown in the Console Inspector.
pub fn event_metadata_rows(env: &EventEnvelope) -> Vec<(&'static str, String)> {
    let mut out = vec![
        ("kind", event_kind_tag(&env.event.kind).into()),
        ("at", format_hms(env.event.timestamp)),
    ];
    if !env.channel.is_empty() {
        out.push(("channel", env.channel.clone()));
    }
    if let Some(actor) = event_actor(&env.event.kind) {
        out.push(("agent", actor.to_string()));
    }
    match &env.event.kind {
        EventKind::ToolCall { tool, .. } | EventKind::ToolResult { tool, .. } => {
            out.push(("tool", tool.clone()));
        }
        EventKind::FileChange { path, kind, .. } => {
            out.push(("path", path.clone()));
            out.push(("change", format!("{kind:?}").to_ascii_lowercase()));
        }
        EventKind::LlmCall {
            model,
            prompt_tokens,
            completion_tokens,
            duration_ms,
            ..
        } => {
            out.push(("model", model.clone()));
            out.push((
                "tokens",
                format!("{prompt_tokens} in / {completion_tokens} out"),
            ));
            out.push(("duration", format!("{duration_ms}ms")));
        }
        EventKind::SessionCreated { goal } => {
            out.push(("goal", goal.clone()));
        }
        EventKind::WorkflowStarted { template, .. } => {
            out.push(("template", template.clone()));
        }
        EventKind::WorkflowStageAssigned { stage, .. } => {
            out.push(("stage", stage.as_str().into()));
        }
        EventKind::WorkflowStageChanged {
            from_stage,
            to_stage,
            ..
        } => {
            out.push(("from", from_stage.as_str().into()));
            out.push(("to", to_stage.as_str().into()));
        }
        EventKind::ArtifactCreated { kind, title, .. } => {
            out.push(("artifact", kind.as_str().into()));
            out.push(("title", title.clone()));
        }
        _ => {}
    }
    out
}

/// Full raw payload / diff / JSON arguments displayed in Inspector and expandable History details.
pub fn event_payload_text(env: &EventEnvelope) -> String {
    match &env.event.kind {
        EventKind::ToolCall { args, .. } => format_json_pretty(args),
        EventKind::ToolResult { result, error, .. } => {
            if let Some(err) = error {
                format!("error: {err}")
            } else {
                format_json_pretty(result)
            }
        }
        EventKind::FileChange { diff: Some(d), .. } => d.clone(),
        EventKind::AgentMessage { content, .. }
        | EventKind::AgentThinking { content, .. }
        | EventKind::UserMessage { content } => content.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| event_summary(other)),
    }
}

fn summarize_args(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .take(3)
                .map(|(k, val)| format!("{k}={}", summarize_value(val)))
                .collect();
            parts.join(", ")
        }
        _ => summarize_value(v),
    }
}

fn summarize_value(v: &Value) -> String {
    match v {
        Value::String(s) => {
            let trimmed: String = s.chars().take(48).collect();
            if s.chars().count() > 48 {
                format!("{trimmed}...")
            } else {
                trimmed
            }
        }
        Value::Object(map) => {
            let keys: Vec<&str> = map.keys().take(4).map(String::as_str).collect();
            format!("{{{}}}", keys.join(", "))
        }
        Value::Array(arr) => format!("[{} items]", arr.len()),
        other => other.to_string(),
    }
}

/// Spacer helper re-export for tidy layout alignment.
pub fn h_spacer() -> El {
    spacer()
}

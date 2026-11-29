//! Console screen: live 4-pane orchestration workbench (`AgentRail`, `FlowGraph` + `EventStream`,
//! `Inspector`, `TaskBoard`, and bottom goal `Composer`).

use std::collections::HashSet;

use council_core::{AgentLifecycle, EventEnvelope, EventKind, Task, TaskStatus};
use rune::{Color, El, Key, KeyEvent, TextStyle, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Divider, Kit, TextArea};
use uuid::Uuid;

use crate::state::{BackendCommand, CouncilApp, NavTab, StreamSource, TaskViewMode, short_age};
use crate::theme;
use crate::views::{
    banner, chip_button, copy_button, event_actor, event_glyph, event_kind_tag,
    event_metadata_rows, event_palette, event_payload_text, event_summary, format_hms,
    format_json_pretty, kv_row, mono_style, pill, scrollable_pane, section_header, short_id,
    status_badge,
};

const BUS_CHANNELS: [&str; 6] = ["goal", "plan", "spec", "result", "broadcast", "tasks"];

const SUGGESTIONS: [&str; 3] = [
    "Build a habit tracker with streaks",
    "Add an audit log to the admin panel",
    "Design an onboarding flow for teams",
];

/// Render the Console screen.
pub fn view(s: &CouncilApp, k: &Kit) -> El {
    let mut root = col()
        .key("console-screen")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(render_status_bar(s, k))
        .child(Divider::horizontal().build(k));

    if let Some((_iid, run_id, kind)) = s.pending_wire_interrupt() {
        root = root.child(
            row()
                .key("wire-interrupt-banner")
                .w_full()
                .px(12.0)
                .py(7.0)
                .gap(10.0)
                .center_y()
                .justify_between()
                .fill(theme::colors().amber_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], theme::colors().amber_border)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(el().size(7.0, 7.0).radius(4.0).fill(theme::colors().amber))
                        .child(
                            text(format!(
                                "Human decision required ({kind:?}) on workflow {}",
                                short_id(run_id)
                            ))
                            .font(mono_style(k, 12.0))
                            .color(theme::colors().amber),
                        ),
                )
                .child(
                    Button::new("Review in Company ->")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Mini)
                        .on_press(move |st: &mut CouncilApp| {
                            st.navigate(NavTab::Company);
                            st.pick_run(run_id);
                        })
                        .build(k),
                ),
        );
    }

    if let Some(err) = &s.console_error {
        root = root.child(el().px(12.0).pt(8.0).w_full().child(banner(k, err, true)));
    }

    let workspace = row()
        .key("console-columns")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(render_agent_rail(s, k))
        .child(Divider::vertical().build(k))
        .child(render_center_stream(s, k))
        .child(Divider::vertical().build(k))
        .child(render_inspector(s, k))
        .child(Divider::vertical().build(k))
        .child(render_task_board(s, k));

    root.child(workspace)
        .child(Divider::horizontal().build(k))
        .child(render_composer(s, k))
}

fn render_status_bar(s: &CouncilApp, k: &Kit) -> El {
    let phase = if s.is_session_busy() {
        "deliberating"
    } else if s.is_active_session_terminated() {
        "adjourned"
    } else {
        "standby"
    };

    let (src_text, dot_col) = match s.stream_source {
        StreamSource::Orchestrator => ("live", theme::colors().emerald),
        StreamSource::Mock => ("mock stream", theme::colors().amber),
        StreamSource::Connecting => ("connecting...", k.c.text_muted),
    };

    let visible_count = filtered_events(s).len();
    let sess_label = s
        .active_session_id
        .map(|id| format!("session {}", short_id(id)))
        .unwrap_or_else(|| "no session".into());

    let mut left = row()
        .gap(10.0)
        .center_y()
        .child(
            row()
                .gap(5.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_col))
                .child(text(src_text).font(mono_style(k, 11.5)).color(dot_col)),
        )
        .child(status_badge(k, phase))
        .child(
            text(format!("{visible_count} events"))
                .font(mono_style(k, 11.5))
                .color(k.c.text_muted),
        )
        .child(
            text(sess_label)
                .font(mono_style(k, 11.5))
                .color(k.c.text_faint),
        );

    if !s.agent_filter.is_empty() || !s.channel_filter.is_empty() {
        left = left.child(
            Button::new("Clear filters")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Mini)
                .on_press(|st: &mut CouncilApp| {
                    st.agent_filter.clear();
                    st.channel_filter.clear();
                })
                .build(k),
        );
    }

    row()
        .key("console-status-bar")
        .w_full()
        .px(12.0)
        .py(6.0)
        .center_y()
        .justify_between()
        .fill(k.c.bg_deep)
        .child(left)
        .child(
            text(if s.active_goal.is_empty() {
                "Ready for a goal".into()
            } else {
                truncate_chars(&s.active_goal, 64)
            })
            .font(mono_style(k, 11.5))
            .color(k.c.text_muted),
        )
}

fn render_agent_rail(s: &CouncilApp, k: &Kit) -> El {
    let working = s
        .loaded_agents
        .iter()
        .filter(|a| matches!(s.agent_status.get(&a.id), Some(AgentLifecycle::Working)))
        .count();
    let count_badge = if working > 0 {
        format!("{working}/{} busy", s.loaded_agents.len())
    } else {
        format!("{} agents", s.loaded_agents.len())
    };

    let list = col()
        .key("agent-rail-list")
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .children(s.loaded_agents.iter().map(|agent| {
            let status = s
                .agent_status
                .get(&agent.id)
                .copied()
                .unwrap_or(AgentLifecycle::Idle);
            let accent = theme::accent_of(Some(&agent.id));
            let active = s.agent_filter.contains(&agent.id);
            let (status_label, dot_col) = match status {
                AgentLifecycle::Working => ("working", accent),
                AgentLifecycle::Idle => ("idle", k.c.text_faint),
                AgentLifecycle::Error => ("error", theme::colors().rose),
                AgentLifecycle::Stopped => ("stopped", k.c.text_faint),
                AgentLifecycle::Started => ("started", theme::colors().emerald),
            };
            let bg = if active {
                accent.alpha(0.14)
            } else {
                k.c.layer_01
            };
            let border_col = if active {
                accent.alpha(0.65)
            } else {
                k.c.border_base
            };

            let mut head = row()
                .w_full()
                .center_y()
                .justify_between()
                .gap(6.0)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .min_w(0.0)
                        .grow(1.0)
                        .child(el().size(7.0, 7.0).radius(4.0).fill(dot_col))
                        .child(
                            text(agent.name.clone())
                                .font(TextStyle {
                                    size: 12.5,
                                    weight: 600.0,
                                    ..k.ty.mono
                                })
                                .color(accent)
                                .truncate(),
                        ),
                )
                .child(text(status_label).font(mono_style(k, 10.5)).color(
                    if matches!(status, AgentLifecycle::Working) {
                        accent
                    } else {
                        k.c.text_faint
                    },
                ));

            if agent.sandbox_enabled {
                head = head.child(pill(
                    k,
                    "sbx",
                    theme::colors().emerald,
                    theme::colors().emerald_bg,
                    theme::colors().emerald_border,
                ));
            }

            let io_line = format!(
                "sub:[{}] pub:[{}]",
                agent.subscribes.join(","),
                agent.publishes.join(",")
            );
            let model_line = format!("{} · {}", agent.provider, agent.model);
            let aid = agent.id.clone();

            col()
                .key(format!("agent-card-{}", agent.id))
                .role("button")
                .focusable(true)
                .w_full()
                .px(9.0)
                .py(7.0)
                .gap(4.0)
                .radius(5.0)
                .fill(bg)
                .border(1.0, border_col)
                .hover(k.c.layer_02)
                .child(head)
                .child(
                    text(agent.role.clone())
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted)
                        .wrap(),
                )
                .child(
                    text(io_line)
                        .font(mono_style(k, 10.0))
                        .color(k.c.text_faint)
                        .wrap(),
                )
                .child(
                    text(model_line)
                        .font(mono_style(k, 10.0))
                        .color(k.c.text_muted)
                        .truncate(),
                )
                .on_press(move |st: &mut CouncilApp| {
                    if !st.agent_filter.remove(&aid) {
                        st.agent_filter.insert(aid.clone());
                    }
                })
        }));

    col()
        .key("agent-rail")
        .w(218.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(section_header(
            k,
            "Agents",
            Some(
                text(count_badge)
                    .font(mono_style(k, 10.5))
                    .color(k.c.text_faint),
            ),
        ))
        .child(scrollable_pane(k, "agent-rail-scroll", false, list))
        .child(Divider::horizontal().build(k))
        .child(
            row().px(10.0).py(6.0).child(
                text(if s.agent_filter.is_empty() {
                    "Click agent to filter stream"
                } else {
                    "Filtered by selected agent"
                })
                .font(mono_style(k, 10.0))
                .color(k.c.text_faint),
            ),
        )
}

fn render_center_stream(s: &CouncilApp, k: &Kit) -> El {
    let flow = render_flow_graph(s, k);
    let visible = filtered_events(s);

    let mut rows = col()
        .key("event-stream-rows")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(4.0);

    if visible.is_empty() && active_streaming_entries(s).is_empty() {
        let empty_msg = if s.agent_filter.is_empty() && s.channel_filter.is_empty() {
            "No events yet — convene the council below."
        } else {
            "No events match the active filters."
        };
        rows = rows.child(
            col().w_full().py(36.0).center().gap(8.0).child(
                text(empty_msg)
                    .font(mono_style(k, 12.0))
                    .color(k.c.text_muted),
            ),
        );
    } else {
        for env in visible {
            let selected = s.selected_event_id == Some(env.event.id);
            let (fg, _soft_bg, border_col) = event_palette(env, k);
            let actor = event_actor(&env.event.kind).unwrap_or("system").to_string();
            let summary = truncate_chars(&event_summary(&env.event.kind).replace('\n', "  "), 220);
            let eid = env.event.id;

            let row_bg = if selected { k.c.layer_02 } else { k.c.bg_base };
            let row_border = if selected {
                border_col
            } else {
                k.c.border_base.alpha(0.55)
            };

            let item = row()
                .key(format!("evt-{eid}"))
                .role("button")
                .focusable(true)
                .w_full()
                .px(9.0)
                .py(6.0)
                .gap(8.0)
                .items_start()
                .radius(4.0)
                .fill(row_bg)
                .border(1.0, row_border)
                .hover(k.c.layer_01)
                .child(
                    text(format_hms(env.event.timestamp))
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_faint),
                )
                .child(
                    el().w(14.0).center().child(
                        text(event_glyph(&env.event.kind))
                            .font(mono_style(k, 12.0))
                            .color(fg),
                    ),
                )
                .child(
                    col().w(90.0).shrink().child(
                        text(actor)
                            .w_full()
                            .font(TextStyle {
                                size: 11.5,
                                weight: 600.0,
                                ..k.ty.mono
                            })
                            .color(fg)
                            .truncate(),
                    ),
                )
                .child(
                    col().grow(1.0).shrink().min_w(0.0).child(
                        text(summary)
                            .w_full()
                            .font(mono_style(k, 11.5))
                            .color(k.c.text_base)
                            .wrap(),
                    ),
                )
                .child(pill(
                    k,
                    if env.channel.is_empty() {
                        event_kind_tag(&env.event.kind)
                    } else {
                        env.channel.as_str()
                    },
                    k.c.text_faint,
                    k.c.layer_01,
                    k.c.border_base,
                ))
                .on_press(move |st: &mut CouncilApp| {
                    st.selected_event_id = Some(eid);
                });
            rows = rows.child(item);
        }

        for (agent, buf) in active_streaming_entries(s) {
            let fg = theme::accent_of(Some(&agent));
            rows = rows.child(
                row()
                    .key(format!("stream-{agent}"))
                    .w_full()
                    .px(9.0)
                    .py(7.0)
                    .gap(8.0)
                    .items_start()
                    .radius(4.0)
                    .fill(fg.alpha(0.08))
                    .border(1.0, fg.alpha(0.45))
                    .child(pill(k, "streaming", fg, fg.alpha(0.14), fg.alpha(0.45)))
                    .child(
                        text(agent)
                            .font(TextStyle {
                                size: 11.5,
                                weight: 600.0,
                                ..k.ty.mono
                            })
                            .color(fg),
                    )
                    .child(
                        el().grow(1.0).min_w(0.0).child(
                            text(buf)
                                .font(mono_style(k, 11.5))
                                .color(k.c.text_base)
                                .wrap(),
                        ),
                    ),
            );
        }
    }

    col()
        .key("console-center")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(flow)
        .child(Divider::horizontal().build(k))
        .child(scrollable_pane(k, "console-stream", true, rows))
}

fn render_flow_graph(s: &CouncilApp, k: &Kit) -> El {
    let mut bar = row()
        .key("flow-graph")
        .w_full()
        .px(12.0)
        .py(7.0)
        .gap(4.0)
        .center_y()
        .flex_wrap()
        .fill(k.c.bg_deep)
        .child(
            text("bus")
                .font(TextStyle {
                    size: 10.5,
                    weight: 600.0,
                    tracking: 0.9,
                    ..k.ty.mono
                })
                .color(k.c.text_faint),
        );

    for (idx, ch) in BUS_CHANNELS.iter().enumerate() {
        let hot = s
            .channel_traffic
            .get(*ch)
            .is_some_and(|t| (s.clock_secs - *t).abs() < 1.4);
        let selected = s.channel_filter.contains(*ch);
        let accent = Some(match *ch {
            "goal" | "plan" => theme::colors().primary,
            "spec" => theme::colors().teal,
            "result" => theme::colors().emerald,
            "tasks" => theme::colors().sky,
            _ => theme::colors().violet,
        });
        let label = (*ch).to_string();
        let key_s = format!("chan-{ch}");
        let ch_owned = (*ch).to_string();
        let chip = chip_button(
            k,
            &key_s,
            &label,
            selected || hot,
            accent,
            move |st: &mut CouncilApp| {
                if !st.channel_filter.remove(&ch_owned) {
                    st.channel_filter.insert(ch_owned.clone());
                }
            },
        );
        if idx > 0 {
            bar = bar.child(
                row()
                    .gap(4.0)
                    .center_y()
                    .child(text("->").font(mono_style(k, 10.0)).color(k.c.text_faint))
                    .child(chip),
            );
        } else {
            bar = bar.child(chip);
        }
    }

    bar
}

fn render_inspector(s: &CouncilApp, k: &Kit) -> El {
    let selected = selected_console_event(s);
    let copied = s
        .copied_toast_until
        .is_some_and(|until| s.clock_secs < until);

    let header_badge = selected.map(|env| {
        pill(
            k,
            event_kind_tag(&env.event.kind),
            theme::colors().primary,
            theme::colors().amber_bg,
            theme::colors().amber_border,
        )
    });

    let body = if let Some(env) = selected {
        let rows = event_metadata_rows(env);
        let payload = event_payload_text(env);
        let payload_copy = payload.clone();
        let copy_btn = copy_button(k, "inspector-copy", "Copy", copied, move |st, tx| {
            tx.copy(payload_copy.clone());
            st.copied_toast_until = Some(st.clock_secs + 1.5);
        });

        let mut kv_col = col().w_full().gap(4.0);
        for (label, val) in rows {
            kv_col = kv_col.child(kv_row(k, label, &val, None));
        }

        col()
            .key("inspector-body")
            .w_full()
            .padding(10.0)
            .gap(10.0)
            .child(kv_col)
            .child(Divider::horizontal().build(k))
            .child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .child(
                        text("PAYLOAD")
                            .font(mono_style(k, 10.5))
                            .color(k.c.text_faint),
                    )
                    .child(copy_btn),
            )
            .child(
                col()
                    .w_full()
                    .padding(8.0)
                    .radius(4.0)
                    .fill(k.c.bg_deep)
                    .border(1.0, k.c.border_base)
                    .child(
                        text(payload)
                            .font(mono_style(k, 11.0))
                            .color(k.c.text_base)
                            .selectable(true)
                            .wrap(),
                    ),
            )
    } else {
        col().w_full().padding(12.0).child(
            text("Click any event row to inspect metadata & raw payload.")
                .font(mono_style(k, 11.5))
                .color(k.c.text_muted)
                .wrap(),
        )
    };

    col()
        .key("console-inspector")
        .w(260.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(section_header(k, "Inspector", header_badge))
        .child(scrollable_pane(k, "inspector-scroll", false, body))
        .child(Divider::horizontal().build(k))
        .child(
            col()
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(2.0)
                .child(
                    text("ACTIVE GOAL")
                        .font(mono_style(k, 10.0))
                        .color(k.c.text_faint),
                )
                .child(
                    text(if s.active_goal.is_empty() {
                        "—"
                    } else {
                        s.active_goal.as_str()
                    })
                    .font(mono_style(k, 11.0))
                    .color(k.c.text_muted)
                    .wrap(),
                ),
        )
}

fn render_task_board(s: &CouncilApp, k: &Kit) -> El {
    let mut tasks: Vec<&Task> = s
        .tasks_by_id
        .values()
        .filter(|t| s.active_session_id.is_none_or(|sid| t.session_id == sid))
        .collect();
    tasks.sort_by_key(|t| t.created_at);

    let mode_toggle = row()
        .gap(4.0)
        .center_y()
        .child(
            text(format!("{}", tasks.len()))
                .font(mono_style(k, 11.0))
                .color(k.c.text_faint),
        )
        .child(chip_button(
            k,
            "tasks-kanban-btn",
            "kanban",
            s.task_view_mode == TaskViewMode::Kanban,
            None,
            |st| st.task_view_mode = TaskViewMode::Kanban,
        ))
        .child(chip_button(
            k,
            "tasks-list-btn",
            "list",
            s.task_view_mode == TaskViewMode::List,
            None,
            |st| st.task_view_mode = TaskViewMode::List,
        ));

    let board_body = if tasks.is_empty() {
        col().w_full().padding(14.0).child(
            text(if s.tasks_hydrating {
                "Loading tasks..."
            } else {
                "No tasks in this session yet."
            })
            .font(mono_style(k, 11.5))
            .color(k.c.text_muted)
            .wrap(),
        )
    } else if s.task_view_mode == TaskViewMode::Kanban {
        let pending: Vec<&Task> = tasks
            .iter()
            .copied()
            .filter(|t| t.status == TaskStatus::Pending)
            .collect();
        let active: Vec<&Task> = tasks
            .iter()
            .copied()
            .filter(|t| matches!(t.status, TaskStatus::InProgress | TaskStatus::Claimed))
            .collect();
        let done: Vec<&Task> = tasks
            .iter()
            .copied()
            .filter(|t| {
                matches!(
                    t.status,
                    TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
                )
            })
            .collect();

        row()
            .w_full()
            .padding(8.0)
            .gap(6.0)
            .items_start()
            .child(render_kanban_col(s, k, "Pending", k.c.text_muted, &pending))
            .child(render_kanban_col(
                s,
                k,
                "Active",
                theme::colors().sky,
                &active,
            ))
            .child(render_kanban_col(
                s,
                k,
                "Done",
                theme::colors().emerald,
                &done,
            ))
    } else {
        col()
            .w_full()
            .padding(8.0)
            .gap(5.0)
            .children(tasks.iter().map(|t| render_task_card(s, k, t)))
    };

    let selected_task = s
        .selected_task_id
        .and_then(|id| s.tasks_by_id.get(&id))
        .or_else(|| tasks.first().copied());

    let mut root = col()
        .key("task-board")
        .w(340.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(section_header(k, "Task Board", Some(mode_toggle)))
        .child(scrollable_pane(k, "task-board-scroll", false, board_body));

    if let Some(t) = selected_task {
        let mut detail = col()
            .key("task-detail-footer")
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(4.0)
            .fill(k.c.bg_deep)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .gap(6.0)
                    .child(
                        text(t.title.clone())
                            .font(TextStyle {
                                size: 11.5,
                                weight: 600.0,
                                ..k.ty.mono
                            })
                            .color(k.c.text_base)
                            .truncate(),
                    )
                    .child(status_badge(k, task_status_str(t.status))),
            )
            .child(kv_row(
                k,
                "owner",
                t.owner.as_deref().unwrap_or("unclaimed"),
                Some(theme::accent_of(t.owner.as_deref())),
            ))
            .child(kv_row(k, "created", &t.created_by, None));

        if !t.depends_on.is_empty() {
            let deps: Vec<String> = t.depends_on.iter().copied().map(short_id).collect();
            detail = detail.child(kv_row(k, "deps", &deps.join(", "), None));
        }
        if let Some(err) = &t.error {
            detail = detail.child(kv_row(k, "error", err, Some(theme::colors().rose)));
        }
        if let Some(out) = &t.output {
            detail = detail.child(
                col()
                    .w_full()
                    .max_h(88.0)
                    .padding(6.0)
                    .radius(4.0)
                    .fill(k.c.bg_base)
                    .border(1.0, k.c.border_base)
                    .child(
                        text(truncate_chars(&format_json_pretty(out), 240))
                            .font(mono_style(k, 10.0))
                            .color(k.c.text_muted)
                            .wrap(),
                    ),
            );
        }

        root = root.child(Divider::horizontal().build(k)).child(detail);
    }

    root
}

fn render_kanban_col(s: &CouncilApp, k: &Kit, heading: &str, accent: Color, tasks: &[&Task]) -> El {
    col()
        .key(format!("kanban-col-{heading}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(5.0)
        .child(
            row()
                .w_full()
                .px(4.0)
                .justify_between()
                .center_y()
                .child(
                    text(heading)
                        .font(mono_style(k, 10.5))
                        .color(accent)
                        .truncate(),
                )
                .child(
                    text(format!("{}", tasks.len()))
                        .font(mono_style(k, 10.0))
                        .color(k.c.text_faint),
                ),
        )
        .children(tasks.iter().map(|t| render_task_card(s, k, t)))
}

fn render_task_card(s: &CouncilApp, k: &Kit, t: &Task) -> El {
    let selected = s.selected_task_id == Some(t.id);
    let accent = theme::accent_of(t.owner.as_deref());
    let tid = t.id;

    let mut meta = row().w_full().justify_between().center_y().gap(4.0);
    meta = meta.child(
        text(t.owner.as_deref().unwrap_or("unclaimed"))
            .font(mono_style(k, 10.0))
            .color(accent)
            .truncate(),
    );
    meta = meta.child(
        text(short_age(t.updated_at))
            .font(mono_style(k, 10.0))
            .color(k.c.text_faint),
    );

    col()
        .key(format!("task-card-{}", t.id))
        .role("button")
        .focusable(true)
        .w_full()
        .px(7.0)
        .py(6.0)
        .gap(4.0)
        .radius(4.0)
        .fill(if selected { k.c.layer_02 } else { k.c.layer_01 })
        .border(
            1.0,
            if selected {
                theme::colors().amber_border
            } else {
                k.c.border_base
            },
        )
        .hover(k.c.layer_02)
        .child(
            text(t.title.clone())
                .font(TextStyle {
                    size: 11.0,
                    weight: 500.0,
                    line_height: 15.0,
                    ..k.ty.ui
                })
                .color(k.c.text_base)
                .wrap(),
        )
        .child(meta)
        .on_press(move |st: &mut CouncilApp| {
            st.selected_task_id = Some(tid);
        })
}

fn render_composer(s: &CouncilApp, k: &Kit) -> El {
    let busy = s.is_session_busy();
    let goal_empty = s.composer_goal.text.trim().is_empty();

    let textarea = TextArea::new(&s.composer_goal)
        .placeholder(if busy {
            "Session is active — press Cancel or start a New Session..."
        } else {
            "Give the council a goal to deliberate... (Enter submits, Shift+Enter newline)"
        })
        .width(None)
        .auto_grow(2, 4)
        .on_edit(|st: &mut CouncilApp| &mut st.composer_goal)
        .on_key(|st: &mut CouncilApp, ev: &KeyEvent, _tx: &mut Tx| {
            if matches!(ev.key, Key::Enter)
                && !ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.cmd
                && !ev.mods.alt
            {
                submit_composer_goal(st);
                return true;
            }
            false
        })
        .build(k);

    let mut action_bar = row().w_full().gap(8.0).center_y().justify_between();

    let mut left_chips = row().gap(6.0).center_y().flex_wrap().grow(1.0).min_w(0.0);
    if goal_empty && !busy {
        for (i, sug) in SUGGESTIONS.iter().enumerate() {
            let txt = (*sug).to_string();
            left_chips = left_chips.child(chip_button(
                k,
                &format!("sug-{i}"),
                sug,
                false,
                None,
                move |st: &mut CouncilApp| {
                    st.composer_goal.replace_text(&txt);
                },
            ));
        }
    } else {
        left_chips = left_chips.child(
            text("Enter to submit · Shift+Enter for newline")
                .font(mono_style(k, 10.5))
                .color(k.c.text_faint),
        );
    }

    let mut right_btns = row().gap(6.0).center_y();
    if busy {
        right_btns = right_btns.child(
            Button::new(if s.cancelling {
                "cancelling..."
            } else {
                "cancel"
            })
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Regular)
            .disabled(s.cancelling)
            .on_press(|st: &mut CouncilApp| {
                if let Some(sid) = st.active_session_id {
                    st.cancelling = true;
                    st.send_cmd(BackendCommand::CancelSession {
                        session_id: sid,
                        reason: "cancelled by operator".into(),
                    });
                }
            })
            .build(k),
        );
    }

    right_btns = right_btns
        .child(
            Button::new("new session")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .on_press(|st: &mut CouncilApp| {
                    st.active_session_id = None;
                    st.active_goal.clear();
                    st.selected_event_id = None;
                    st.tasks_by_id.clear();
                    st.selected_task_id = None;
                    st.console_error = None;
                })
                .build(k),
        )
        .child(
            Button::new("convene ->")
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Regular)
                .disabled(goal_empty || busy)
                .on_press(|st: &mut CouncilApp| {
                    submit_composer_goal(st);
                })
                .build(k),
        );

    action_bar = action_bar.child(left_chips).child(right_btns);

    col()
        .key("console-composer")
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(8.0)
        .fill(k.c.bg_deep)
        .child(textarea)
        .child(action_bar)
}

fn submit_composer_goal(st: &mut CouncilApp) {
    let goal = st.composer_goal.text.trim().to_string();
    if goal.is_empty() || st.is_session_busy() {
        return;
    }
    if st.stream_source == StreamSource::Orchestrator {
        st.send_cmd(BackendCommand::SubmitGoal { goal });
    } else {
        // Offline demo echo so typing a goal interactively updates the stream.
        let sid = Uuid::new_v4();
        let created = council_core::EventEnvelope {
            channel: "broadcast".into(),
            event: council_core::Event {
                id: Uuid::new_v4(),
                session_id: sid,
                kind: EventKind::SessionCreated { goal: goal.clone() },
                timestamp: chrono::Utc::now(),
            },
        };
        let user_msg = council_core::EventEnvelope {
            channel: "goal".into(),
            event: council_core::Event {
                id: Uuid::new_v4(),
                session_id: sid,
                kind: EventKind::UserMessage {
                    content: goal.clone(),
                },
                timestamp: chrono::Utc::now(),
            },
        };
        st.tasks_by_id.clear();
        st.selected_task_id = None;
        st.active_session_id = Some(sid);
        st.active_goal = goal;
        st.composer_goal.clear();
        st.track_event(created);
        st.selected_event_id = Some(user_msg.event.id);
        st.track_event(user_msg);
        st.console_error = Some(
            "Offline demo mode: orchestrator at :8080 is offline; click 'offline demo' pill to reconnect."
                .into(),
        );
    }
}

fn filtered_events(s: &CouncilApp) -> Vec<&EventEnvelope> {
    let agent_filter: &HashSet<String> = &s.agent_filter;
    let chan_filter: &HashSet<String> = &s.channel_filter;

    s.events
        .iter()
        .filter(|env| {
            if matches!(env.event.kind, EventKind::AgentMessageDelta { .. }) {
                return false;
            }
            if let Some(sid) = s.active_session_id {
                if env.event.session_id != sid {
                    return false;
                }
            }
            if !chan_filter.is_empty() && !chan_filter.contains(&env.channel.to_ascii_lowercase()) {
                return false;
            }
            if !agent_filter.is_empty() {
                let matches_actor = event_actor(&env.event.kind)
                    .is_some_and(|a| agent_filter.contains(&a.to_ascii_lowercase()));
                if !matches_actor {
                    return false;
                }
            }
            true
        })
        .collect()
}

fn active_streaming_entries(s: &CouncilApp) -> Vec<(String, String)> {
    let Some(sid) = s.active_session_id else {
        return Vec::new();
    };
    let Some(map) = s.streaming_bufs.get(&sid) else {
        return Vec::new();
    };
    map.iter().map(|(a, b)| (a.clone(), b.clone())).collect()
}

fn selected_console_event(s: &CouncilApp) -> Option<&EventEnvelope> {
    if let Some(id) = s.selected_event_id {
        if let Some(found) = s.events.iter().find(|e| e.event.id == id) {
            return Some(found);
        }
    }
    filtered_events(s).into_iter().last()
}

fn task_status_str(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "pending",
        TaskStatus::Claimed => "claimed",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

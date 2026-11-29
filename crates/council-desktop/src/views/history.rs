//! History screen (`NavTab::History`): persisted sessions list, fork controls, and rich
//! Markdown event log inspector.

use chrono::{DateTime, Utc};
use council_core::EventKind;
use council_orchestrator::api::SessionMeta;
use rune::{El, TextStyle, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Divider, Kit, Markdown};

use crate::state::{BackendCommand, CouncilApp, StreamSource, relative_time};
use crate::theme;
use crate::views::{
    banner, event_actor, event_body_markdown, event_kind_tag, event_palette, event_payload_text,
    format_hms, mono_style, pill, scrollable_pane, section_header, short_id, status_badge,
};

/// Render the History screen.
pub fn view(s: &CouncilApp, k: &Kit) -> El {
    row()
        .key("history-screen")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(render_sessions_sidebar(s, k))
        .child(Divider::vertical().build(k))
        .child(render_session_events_pane(s, k))
}

fn render_sessions_sidebar(s: &CouncilApp, k: &Kit) -> El {
    let refresh_btn = Button::new("refresh")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Mini)
        .on_press(|st: &mut CouncilApp| {
            if st.stream_source == StreamSource::Orchestrator {
                st.send_cmd(BackendCommand::LoadSessions);
            }
        })
        .build(k);

    let mut list_body = col()
        .key("history-session-list")
        .w_full()
        .padding(10.0)
        .gap(8.0);

    if !s.history_load_error.is_empty() {
        list_body = list_body.child(banner(k, &s.history_load_error, true));
    }
    if let Some((ok, msg)) = &s.history_toast {
        list_body = list_body.child(banner(k, msg, !*ok));
    }

    if s.history_sessions.is_empty() {
        list_body = list_body.child(
            text("No recorded sessions yet. Submit a goal in Console to create one.")
                .font(mono_style(k, 12.0))
                .color(k.c.text_muted)
                .wrap(),
        );
    } else {
        for sess in &s.history_sessions {
            list_body = list_body.child(render_session_card(s, k, sess));
        }
    }

    col()
        .key("history-sidebar")
        .w(360.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(section_header(k, "History", Some(refresh_btn)))
        .child(scrollable_pane(
            k,
            "history-sessions-scroll",
            false,
            list_body,
        ))
}

fn render_session_card(s: &CouncilApp, k: &Kit, sess: &SessionMeta) -> El {
    let active = s.history_active_session_id == Some(sess.id);
    let forking = s.history_forking_ids.contains(&sess.id);
    let age = DateTime::parse_from_rfc3339(&sess.created_at)
        .map(|d| relative_time(d.with_timezone(&Utc)))
        .unwrap_or_else(|_| sess.created_at.clone());
    let sid = sess.id;

    col()
        .key(format!("hist-sess-{}", sess.id))
        .role("button")
        .focusable(true)
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(5.0)
        .fill(if active { k.c.layer_02 } else { k.c.layer_01 })
        .border(
            1.0,
            if active {
                theme::colors().amber_border
            } else {
                k.c.border_base
            },
        )
        .hover(k.c.layer_02)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .gap(8.0)
                .child(status_badge(k, &sess.status))
                .child(text(age).font(mono_style(k, 10.5)).color(k.c.text_faint)),
        )
        .child(
            text(if sess.goal.trim().is_empty() {
                format!("Session {}", short_id(sess.id))
            } else {
                sess.goal.clone()
            })
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .wrap(),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .gap(6.0)
                .child(
                    text(format!(
                        "{} · {} events",
                        short_id(sess.id),
                        sess.event_count
                    ))
                    .font(mono_style(k, 10.5))
                    .color(k.c.text_muted),
                )
                .child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(
                            Button::new(if forking { "forking..." } else { "fork" })
                                .variant(ButtonVariant::GhostMuted)
                                .control_size(ControlSize::Mini)
                                .disabled(forking)
                                .on_press(move |st: &mut CouncilApp| {
                                    st.history_toast = None;
                                    if st.stream_source == StreamSource::Orchestrator {
                                        st.history_forking_ids.insert(sid);
                                        st.send_cmd(BackendCommand::ForkSession {
                                            source_session_id: sid,
                                            agent: "planner".into(),
                                        });
                                    } else {
                                        st.history_toast = Some((
                                            false,
                                            "Fork requires live orchestrator (:8080).".into(),
                                        ));
                                    }
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("open ->")
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Mini)
                                .on_press(move |st: &mut CouncilApp| {
                                    st.open_session_in_console(sid);
                                })
                                .build(k),
                        ),
                ),
        )
        .on_press(move |st: &mut CouncilApp| {
            st.history_active_session_id = Some(sid);
            st.history_expanded_events.clear();
            if st.stream_source == StreamSource::Orchestrator {
                st.history_loading_events = true;
                st.send_cmd(BackendCommand::LoadSessionEvents { session_id: sid });
            } else if st.active_session_id == Some(sid) {
                st.history_active_events = st.events.clone();
            } else {
                st.history_active_events = st
                    .events
                    .iter()
                    .filter(|e| e.event.session_id == sid)
                    .cloned()
                    .collect();
            }
        })
}

fn render_session_events_pane(s: &CouncilApp, k: &Kit) -> El {
    let active_meta = s
        .history_active_session_id
        .and_then(|id| s.history_sessions.iter().find(|x| x.id == id));

    let Some(sess) = active_meta else {
        return col()
            .key("history-empty-detail")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .center()
            .padding(24.0)
            .child(
                text("Select a session from the left column to read its persisted transcript.")
                    .font(mono_style(k, 12.5))
                    .color(k.c.text_muted),
            );
    };

    let sid = sess.id;
    let header = row()
        .key("history-detail-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .fill(k.c.bg_deep)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(status_badge(k, &sess.status))
                        .child(
                            text(format!("Session {}", short_id(sess.id)))
                                .font(mono_style(k, 11.5))
                                .color(k.c.text_muted),
                        )
                        .child(
                            text(format!("{} events", sess.event_count))
                                .font(mono_style(k, 11.5))
                                .color(k.c.text_faint),
                        ),
                )
                .child(
                    text(sess.goal.clone())
                        .font(TextStyle {
                            size: 14.5,
                            weight: 600.0,
                            ..k.ty.ui
                        })
                        .color(k.c.text_base)
                        .wrap(),
                ),
        )
        .child(
            Button::new("view in console ->")
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Regular)
                .on_press(move |st: &mut CouncilApp| {
                    st.open_session_in_console(sid);
                })
                .build(k),
        );

    let mut body = col()
        .key("history-events-list")
        .w_full()
        .padding(16.0)
        .gap(10.0);

    let visible_events: Vec<_> = s
        .history_active_events
        .iter()
        .filter(|e| !matches!(e.event.kind, EventKind::AgentMessageDelta { .. }))
        .collect();

    if s.history_loading_events {
        body = body.child(
            text("Loading session transcript...")
                .font(mono_style(k, 12.0))
                .color(k.c.text_muted),
        );
    } else if visible_events.is_empty() {
        body = body.child(
            text("No persisted wire events found for this session.")
                .font(mono_style(k, 12.0))
                .color(k.c.text_muted),
        );
    } else {
        for env in visible_events {
            let (fg, _soft, border_col) = event_palette(env, k);
            let actor = event_actor(&env.event.kind).unwrap_or("system");
            let expanded = s.history_expanded_events.contains(&env.event.id);
            let eid = env.event.id;
            let md = event_body_markdown(&env.event.kind);

            let mut card = col()
                .key(format!("hist-evt-{}", env.event.id))
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .radius(6.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_base)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .justify_between()
                        .gap(8.0)
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(pill(
                                    k,
                                    event_kind_tag(&env.event.kind),
                                    fg,
                                    fg.alpha(0.12),
                                    border_col,
                                ))
                                .child(pill(
                                    k,
                                    if env.channel.is_empty() {
                                        "bus"
                                    } else {
                                        env.channel.as_str()
                                    },
                                    k.c.text_muted,
                                    k.c.bg_deep,
                                    k.c.border_base,
                                ))
                                .child(
                                    text(actor)
                                        .font(TextStyle {
                                            size: 12.0,
                                            weight: 600.0,
                                            ..k.ty.mono
                                        })
                                        .color(fg),
                                ),
                        )
                        .child(
                            row()
                                .gap(8.0)
                                .center_y()
                                .child(
                                    text(format_hms(env.event.timestamp))
                                        .font(mono_style(k, 10.5))
                                        .color(k.c.text_faint),
                                )
                                .child(
                                    Button::new(if expanded {
                                        "hide details"
                                    } else {
                                        "show details"
                                    })
                                    .variant(ButtonVariant::GhostMuted)
                                    .control_size(ControlSize::Mini)
                                    .on_press(move |st: &mut CouncilApp| {
                                        if !st.history_expanded_events.remove(&eid) {
                                            st.history_expanded_events.insert(eid);
                                        }
                                    })
                                    .build(k),
                                ),
                        ),
                )
                .child(Markdown::new(&md).selectable(true).build(k));

            if expanded {
                card = card.child(
                    col()
                        .w_full()
                        .padding(10.0)
                        .radius(4.0)
                        .fill(k.c.bg_deep)
                        .border(1.0, k.c.border_base)
                        .child(
                            text(event_payload_text(env))
                                .font(mono_style(k, 11.0))
                                .color(k.c.text_muted)
                                .selectable(true)
                                .wrap(),
                        ),
                );
            }

            body = body.child(card);
        }
    }

    col()
        .key("history-detail-col")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(header)
        .child(Divider::horizontal().build(k))
        .child(scrollable_pane(k, "history-detail-scroll", false, body))
}

//! Council native desktop shell built on the Rune GPU UI framework.
//!
//! Renders all 5 Council operator screens (`Console`, `Company`, `Knowledge`, `History`, `Settings`),
//! connects to the orchestrator HTTP API and Redis event bus, optionally spawns an embedded
//! orchestrator in-process, and supports headless `--snap` / `--tree` scenes and demo mode.

#![forbid(unsafe_code)]

pub mod backend;
pub mod demo;
pub mod state;
pub mod theme;
pub mod views;

use std::sync::mpsc;
use std::time::Duration;

use rune::{App, AppSpec, Chrome, Key, KeyEvent, Tx, Waker};

use crate::state::{CouncilApp, DemoScenario, NavTab};

/// Function signature for initializing a named headless scene.
pub type SceneFn = fn(&mut CouncilApp);

/// Named headless scenes exposed via `--scene <name>` (`rune --snap / --tree`).
pub const SCENES: &[(&str, SceneFn)] = &[
    ("console", scene_console),
    ("company", scene_company),
    ("company-qa", scene_company_qa),
    ("knowledge", scene_knowledge),
    ("history", scene_history),
    ("settings", scene_settings),
];

fn scene_console(s: &mut CouncilApp) {
    demo::populate_console_demo(s);
    demo::populate_company_demo(s, DemoScenario::PrdReview);
    s.active_tab = NavTab::Console;
}

fn scene_company(s: &mut CouncilApp) {
    demo::populate_console_demo(s);
    demo::populate_company_demo(s, DemoScenario::PrdReview);
    s.active_tab = NavTab::Company;
}

fn scene_company_qa(s: &mut CouncilApp) {
    demo::populate_console_demo(s);
    demo::populate_company_demo(s, DemoScenario::QaEscalation);
    s.active_tab = NavTab::Company;
}

fn scene_knowledge(s: &mut CouncilApp) {
    demo::populate_console_demo(s);
    demo::populate_company_demo(s, DemoScenario::PrdReview);
    s.kb_sources = s.demo_sources.clone();
    s.kb_hits = s.demo_hits.clone();
    s.kb_has_searched = true;
    s.active_tab = NavTab::Knowledge;
}

fn scene_history(s: &mut CouncilApp) {
    demo::populate_console_demo(s);
    s.active_tab = NavTab::History;
}

fn scene_settings(s: &mut CouncilApp) {
    demo::populate_console_demo(s);
    s.active_tab = NavTab::Settings;
}

fn setup(app: &mut CouncilApp, waker: Waker) {
    if rune::is_headless() {
        if app.events.is_empty() {
            demo::populate_console_demo(app);
        }
        if app.runs.is_empty() {
            demo::populate_company_demo(app, DemoScenario::PrdReview);
        }
        return;
    }

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    app.cmd_tx = Some(cmd_tx);
    app.msg_rx = Some(msg_rx);
    backend::spawn_worker(cmd_rx, msg_tx, waker);
}

fn poll(app: &mut CouncilApp, t: f64, tx: &mut Tx) -> bool {
    let prev_clock = app.clock_secs;
    let had_pulse = app
        .channel_traffic
        .values()
        .any(|last| (prev_clock - *last).abs() < 1.4);
    let had_toast = app
        .copied_toast_until
        .is_some_and(|until| prev_clock < until);

    app.clock_secs = t;

    let mut changed = false;
    let mut buffered = Vec::new();
    if let Some(rx) = &app.msg_rx {
        while let Ok(msg) = rx.try_recv() {
            buffered.push(msg);
        }
    }
    for msg in buffered {
        if app.apply_backend_message(msg) {
            changed = true;
        }
    }

    let still_pulsing = app
        .channel_traffic
        .values()
        .any(|last| (app.clock_secs - *last).abs() < 1.4);
    let still_toasting = app
        .copied_toast_until
        .is_some_and(|until| app.clock_secs < until);

    if still_pulsing || still_toasting {
        tx.wake_after(Duration::from_millis(200));
    }

    changed || (had_pulse && !still_pulsing) || (had_toast && !still_toasting)
}

fn on_key(app: &mut CouncilApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.is_command('1') {
        app.navigate(NavTab::Console);
        return true;
    }
    if ev.is_command('2') {
        app.navigate(NavTab::Company);
        return true;
    }
    if ev.is_command('3') {
        app.navigate(NavTab::Knowledge);
        return true;
    }
    if ev.is_command('4') {
        app.navigate(NavTab::History);
        return true;
    }
    if ev.is_command('5') {
        app.navigate(NavTab::Settings);
        return true;
    }
    if matches!(ev.key, Key::Escape) && app.open_select.is_some() {
        app.open_select = None;
        return true;
    }
    false
}

/// Build the `AppSpec` for Council Desktop.
pub fn app_spec() -> AppSpec<CouncilApp> {
    AppSpec {
        min_size: Some((960.0, 620.0)),
        scenes: SCENES,
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Council", (1360.0, 860.0), CouncilApp::default, views::view)
    }
}

/// Launch the Council desktop window (or execute headless `--snap`/`--tree` CLI mode).
pub fn run_app() {
    App::new(app_spec())
        .chrome(Chrome {
            full_size_content: true,
            traffic_lights: Some((14.0, 14.0)),
            drag_regions: true,
        })
        .run();
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};

    use super::*;
    use crate::state::{CompanyTab, ModalId, SelectId};

    fn make_runtime() -> Runtime<CouncilApp> {
        let mut app = CouncilApp::default();
        demo::populate_console_demo(&mut app);
        demo::populate_company_demo(&mut app, DemoScenario::PrdReview);
        Runtime::new(app, views::view, (1360.0, 860.0), Env::new(true, 1.0))
    }

    fn has_key(rt: &Runtime<CouncilApp>, key: &str) -> bool {
        rt.elements()
            .into_iter()
            .any(|el| el.key.as_deref() == Some(key))
    }

    fn rect_of(rt: &Runtime<CouncilApp>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element with key {key}"))
            .rect
    }

    #[test]
    fn all_five_screens_mount_with_nonzero_layout_and_scroll_viewports() {
        let mut rt = make_runtime();
        rt.frame(0.0);
        assert!(has_key(&rt, "console-screen"));
        assert!(rect_of(&rt, "console-stream")[3] > 200.0);
        assert!(rect_of(&rt, "task-board-scroll")[3] > 100.0);

        rt.update(|s, _| s.navigate(NavTab::Company));
        rt.frame(0.1);
        assert!(has_key(&rt, "company-screen"));
        assert!(rect_of(&rt, "company-main-scroll")[3] > 200.0);

        rt.update(|s, _| s.navigate(NavTab::Knowledge));
        rt.frame(0.2);
        assert!(has_key(&rt, "knowledge-screen"));
        assert!(rect_of(&rt, "knowledge-page-scroll")[3] > 200.0);

        rt.update(|s, _| s.navigate(NavTab::History));
        rt.frame(0.3);
        assert!(has_key(&rt, "history-screen"));
        assert!(rect_of(&rt, "history-detail-scroll")[3] > 200.0);

        rt.update(|s, _| s.navigate(NavTab::Settings));
        rt.frame(0.4);
        assert!(has_key(&rt, "settings-screen"));
        assert!(rect_of(&rt, "settings-scroll")[3] > 200.0);
    }

    #[test]
    fn modals_and_selects_open_cleanly_on_overlay_layer() {
        let mut rt = make_runtime();

        // Company Artifacts expand dialog
        rt.update(|s, _| {
            s.navigate(NavTab::Company);
            s.company_tab = CompanyTab::Artifacts;
            s.open_modal = Some(ModalId::ArtifactExpand);
        });
        rt.frame(0.0);
        assert!(has_key(&rt, "artifact-expand-dialog-dialog"));

        // Knowledge citation dialog + collection select
        rt.update(|s, _| {
            s.open_modal = None;
            s.navigate(NavTab::Knowledge);
            s.kb_inspected_hit = s.kb_hits.first().cloned();
            s.open_modal = Some(ModalId::CitationDetail);
            s.open_select = Some(SelectId::KnowledgeCollection);
        });
        rt.frame(0.1);
        assert!(has_key(&rt, "kb-citation-dialog-dialog"));

        // Settings custom provider dialog/select
        rt.update(|s, _| {
            s.open_modal = None;
            s.open_select = Some(SelectId::FormKind);
            s.navigate(NavTab::Settings);
            s.open_select = Some(SelectId::BulkProvider);
        });
        rt.frame(0.2);
        assert!(has_key(&rt, "bulk-swap-card"));
    }

    #[test]
    fn poll_drains_backend_messages_and_schedules_decay_only_when_active() {
        let mut rt = make_runtime();
        let (msg_tx, msg_rx) = mpsc::channel();
        rt.update(|s, _| {
            s.msg_rx = Some(msg_rx);
            s.channel_traffic.insert("plan".into(), 1.0);
        });
        msg_tx
            .send(crate::state::BackendMessage::GoalSubmitted {
                session_id: uuid::Uuid::new_v4(),
                goal: "Ship desktop app".into(),
            })
            .unwrap();

        let changed = rt.update_if(|s, tx| poll(s, 1.5, tx));
        assert!(changed);
        assert_eq!(rt.state.active_goal, "Ship desktop app");
        rt.frame(1.5);
    }
}

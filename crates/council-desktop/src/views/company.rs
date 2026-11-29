//! AI Company workspace screen (`NavTab::Company`): run sidebar, live stage DAG, HITL
//! interrupt gates (`prd_review`, `qa_escalation`, `ask_user`), Artifacts reader, Project KB,
//! and Checkpoints / Git worktrees inspector.

use std::collections::BTreeSet;

use council_core::{QaEscalationAction, ResumeDecision, WorkflowStage};
use council_orchestrator::workflow::StartWorkflowRequest;
use council_store::{ArtifactRecord, HumanInterruptRecord, WorkflowRunRecord};
use rune::{El, FileDialogOptions, TextStyle, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, Divider, Kit, Markdown, Select, SelectAppearance,
    TextArea, TextInput,
};
use uuid::Uuid;

use crate::state::{
    BackendCommand, CompanyTab, CouncilApp, DemoScenario, ModalId, ProjectMode, SelectId,
    StreamSource, relative_time,
};
use crate::theme;
use crate::views::{
    banner, chip_button, copy_button, format_hms, format_json_pretty, knowledge, kv_row,
    mono_style, pill, scrollable_pane, section_header, short_id, status_badge,
};

const TOPOLOGY_ROW: [WorkflowStage; 9] = [
    WorkflowStage::MarketResearch,
    WorkflowStage::PrdPlanner,
    WorkflowStage::HumanApproval,
    WorkflowStage::Architect,
    WorkflowStage::BackendDev,
    WorkflowStage::FrontendDev,
    WorkflowStage::Integrator,
    WorkflowStage::QaRunner,
    WorkflowStage::Completed,
];

/// Render the AI Company workspace.
pub fn view(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut root = col().key("company-screen").w_full().grow(1.0).min_h(0.0);

    if s.company_demo_mode {
        root = root
            .child(render_demo_banner(s, k))
            .child(Divider::horizontal().build(k));
    }

    let body = row()
        .key("company-split")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(render_sidebar(s, k, layer))
        .child(Divider::vertical().build(k))
        .child(render_main_stage(s, k, layer));

    render_company_modals(s, k, layer);

    root.child(body)
}

fn render_demo_banner(s: &CouncilApp, k: &Kit) -> El {
    let active_stage = s
        .selected_run()
        .map(|r| r.current_stage.as_str())
        .unwrap_or("");

    let mut scenario_pills = row().gap(6.0).center_y().flex_wrap();
    for sc in DemoScenario::ALL {
        let label = match sc {
            DemoScenario::PrdReview => "PRD Review",
            DemoScenario::QaEscalation => "QA Escalation",
            DemoScenario::AskUser => "Ask User",
            DemoScenario::Completed => "Completed",
        };
        let active = active_stage == sc.stage_label();
        scenario_pills = scenario_pills.child(chip_button(
            k,
            &format!("demo-sc-{}", sc.stage_label()),
            label,
            active,
            Some(theme::colors().amber),
            move |st: &mut CouncilApp| {
                let target_stage = sc.stage_label();
                if let Some(id) = st
                    .runs
                    .iter()
                    .find(|r| r.current_stage == target_stage)
                    .map(|r| r.id)
                {
                    st.pick_run(id);
                } else {
                    crate::demo::populate_company_demo(st, sc);
                }
            },
        ));
    }

    row()
        .key("company-demo-banner")
        .w_full()
        .px(14.0)
        .py(7.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .fill(theme::colors().amber_bg)
        .child(
            row()
                .gap(10.0)
                .center_y()
                .flex_wrap()
                .child(
                    text("DEMO PREVIEW")
                        .font(TextStyle {
                            size: 10.5,
                            weight: 700.0,
                            tracking: 0.8,
                            ..k.ty.mono
                        })
                        .color(theme::colors().amber),
                )
                .child(scenario_pills),
        )
        .child(
            Button::new("Reconnect Live API")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Mini)
                .on_press(|st: &mut CouncilApp| {
                    st.company_demo_mode = false;
                    st.send_cmd(BackendCommand::Reconnect);
                    st.send_cmd(BackendCommand::LoadCompanyWorkspace);
                })
                .build(k),
        )
}

fn render_sidebar(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) -> El {
    let header_btn = Button::new(if s.show_new_run { "Close" } else { "+ New Run" })
        .variant(if s.show_new_run {
            ButtonVariant::GhostMuted
        } else {
            ButtonVariant::Submit
        })
        .control_size(ControlSize::Mini)
        .on_press(|st: &mut CouncilApp| {
            st.show_new_run = !st.show_new_run;
            st.start_run_error.clear();
        })
        .build(k);

    let mut content = col()
        .key("company-sidebar-content")
        .w_full()
        .padding(10.0)
        .gap(10.0);

    if !s.company_load_error.is_empty() && !s.company_demo_mode {
        content = content.child(banner(k, &s.company_load_error, true));
    }

    if s.show_new_run {
        content = content.child(render_new_run_form(s, k, layer));
    }

    if s.runs.is_empty() {
        content = content.child(
            text(if s.company_loading_list {
                "Loading workflow runs..."
            } else {
                "No workflow runs yet. Start one above."
            })
            .font(mono_style(k, 11.5))
            .color(k.c.text_muted),
        );
    } else {
        for run in &s.runs {
            let selected = s.selected_run_id == Some(run.id);
            let proj_name = s
                .projects
                .iter()
                .find(|p| p.id == run.project_id)
                .map(|p| p.name.as_str())
                .unwrap_or("Project");
            let idea =
                serde_json::from_value::<council_core::CompanyState>(run.company_state.clone())
                    .map(|cs| cs.idea)
                    .unwrap_or_default();
            let rid = run.id;

            content = content.child(
                col()
                    .key(format!("run-item-{}", run.id))
                    .role("button")
                    .focusable(true)
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .gap(5.0)
                    .radius(5.0)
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
                        row()
                            .w_full()
                            .center_y()
                            .justify_between()
                            .gap(6.0)
                            .child(
                                text(proj_name.to_string())
                                    .font(k.ty.ui_medium)
                                    .color(k.c.text_base)
                                    .truncate(),
                            )
                            .child(status_badge(k, &run.status)),
                    )
                    .child(
                        text(if idea.is_empty() {
                            format!("Run {}", short_id(run.id))
                        } else {
                            idea
                        })
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted)
                        .wrap(),
                    )
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .justify_between()
                            .child(
                                text(run.current_stage.clone())
                                    .font(mono_style(k, 10.5))
                                    .color(theme::accent_of(stage_agent_name(&run.current_stage)))
                                    .truncate(),
                            )
                            .child(
                                text(relative_time(run.updated_at))
                                    .font(mono_style(k, 10.0))
                                    .color(k.c.text_faint),
                            ),
                    )
                    .on_press(move |st: &mut CouncilApp| {
                        st.pick_run(rid);
                    }),
            );
        }
    }

    col()
        .key("company-sidebar")
        .w(310.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(section_header(k, "AI Company Runs", Some(header_btn)))
        .child(scrollable_pane(k, "company-runs-scroll", false, content))
}

fn render_new_run_form(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut form = col()
        .key("new-run-form")
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(6.0)
        .fill(k.c.bg_deep)
        .border(1.0, k.c.border_strong)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(chip_button(
                    k,
                    "mode-new-proj",
                    "New project",
                    s.project_mode == ProjectMode::New,
                    None,
                    |st| st.project_mode = ProjectMode::New,
                ))
                .child(chip_button(
                    k,
                    "mode-existing-proj",
                    "Existing project",
                    s.project_mode == ProjectMode::Existing,
                    None,
                    |st| st.project_mode = ProjectMode::Existing,
                )),
        );

    if s.project_mode == ProjectMode::Existing {
        let opts: Vec<String> = s
            .projects
            .iter()
            .map(|p| format!("{} ({})", p.name, short_id(p.id)))
            .collect();
        let current_label = s
            .existing_project_id
            .and_then(|id| s.projects.iter().find(|p| p.id == id))
            .map(|p| format!("{} ({})", p.name, short_id(p.id)));
        let projs_for_choose = s.projects.clone();

        form = form.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Project")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted),
                )
                .child(
                    Select::new("new-run-project-sel", &opts)
                        .label("Project")
                        .placeholder("Choose project")
                        .current(current_label.as_deref())
                        .width(268.0)
                        .appearance(SelectAppearance::Field)
                        .disabled(opts.is_empty())
                        .open(s.open_select == Some(SelectId::CompanyProject))
                        .on_toggle(|st: &mut CouncilApp| {
                            st.open_select = if st.open_select == Some(SelectId::CompanyProject) {
                                None
                            } else {
                                Some(SelectId::CompanyProject)
                            };
                        })
                        .on_close(|st: &mut CouncilApp| {
                            if st.open_select == Some(SelectId::CompanyProject) {
                                st.open_select = None;
                            }
                        })
                        .on_choose(move |st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
                            if let Some(p) = projs_for_choose
                                .iter()
                                .find(|p| format!("{} ({})", p.name, short_id(p.id)) == chosen)
                            {
                                st.existing_project_id = Some(p.id);
                            }
                            st.open_select = None;
                        })
                        .build(k, layer),
                ),
        );
    } else {
        form = form.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Project Name")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted),
                )
                .child(
                    TextInput::new(&s.new_project_name)
                        .placeholder("e.g. Acme Telemetry")
                        .width(None)
                        .on_edit(|st: &mut CouncilApp| &mut st.new_project_name)
                        .build(k),
                ),
        );
    }

    form = form
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Product Idea")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted),
                )
                .child(
                    TextArea::new(&s.new_idea)
                        .placeholder(
                            "Describe the feature or product to research, plan, build & test...",
                        )
                        .width(None)
                        .auto_grow(3, 5)
                        .on_edit(|st: &mut CouncilApp| &mut st.new_idea)
                        .build(k),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Git Repo Path")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted),
                )
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            el().grow(1.0).min_w(0.0).child(
                                TextInput::new(&s.new_repo_path)
                                    .placeholder("/path/to/repo")
                                    .width(None)
                                    .on_edit(|st: &mut CouncilApp| &mut st.new_repo_path)
                                    .build(k),
                            ),
                        )
                        .child(
                            Button::new("Browse...")
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Regular)
                                .on_press_tx(|_st: &mut CouncilApp, tx: &mut Tx| {
                                    tx.open_folder(
                                        FileDialogOptions {
                                            title: "Select target Git repository".into(),
                                            ..Default::default()
                                        },
                                        |st: &mut CouncilApp, res, _| {
                                            if let Ok(Some(path)) = res {
                                                st.new_repo_path
                                                    .replace_text(path.display().to_string());
                                            }
                                        },
                                    );
                                })
                                .build(k),
                        ),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text("Base Branch")
                                .font(mono_style(k, 10.5))
                                .color(k.c.text_muted),
                        )
                        .child(
                            TextInput::new(&s.new_base_branch)
                                .placeholder("main")
                                .width(None)
                                .on_edit(|st: &mut CouncilApp| &mut st.new_base_branch)
                                .build(k),
                        ),
                )
                .child(
                    col()
                        .w(110.0)
                        .gap(4.0)
                        .child(
                            text("Max QA Retries")
                                .font(mono_style(k, 10.5))
                                .color(k.c.text_muted),
                        )
                        .child(
                            TextInput::new(&s.new_max_retries)
                                .placeholder("3")
                                .width(None)
                                .on_edit(|st: &mut CouncilApp| &mut st.new_max_retries)
                                .build(k),
                        ),
                ),
        );

    if !s.start_run_error.is_empty() {
        form = form.child(banner(k, &s.start_run_error, true));
    }

    form.child(
        Button::new(if s.starting_run {
            "Launching..."
        } else {
            "Start AI Company Run ->"
        })
        .variant(ButtonVariant::Submit)
        .control_size(ControlSize::Regular)
        .disabled(s.starting_run)
        .on_press(|st: &mut CouncilApp| submit_start_run(st))
        .build(k),
    )
}

fn submit_start_run(st: &mut CouncilApp) {
    let idea = st.new_idea.text.trim().to_string();
    if idea.is_empty() {
        st.start_run_error = "Product idea is required.".into();
        return;
    }
    let (project_id, name) = match st.project_mode {
        ProjectMode::Existing => match st.existing_project_id {
            Some(id) => (Some(id), None),
            None => {
                st.start_run_error = "Select an existing project first.".into();
                return;
            }
        },
        ProjectMode::New => {
            let nm = st.new_project_name.text.trim().to_string();
            if nm.is_empty() {
                st.start_run_error = "Project name is required.".into();
                return;
            }
            (None, Some(nm))
        }
    };

    let repo_path = {
        let p = st.new_repo_path.text.trim().to_string();
        (!p.is_empty()).then_some(p)
    };
    let base_branch = {
        let b = st.new_base_branch.text.trim().to_string();
        (!b.is_empty()).then_some(b)
    };
    let max_retries = st.new_max_retries.text.trim().parse::<u32>().ok();

    st.start_run_error.clear();

    if st.stream_source == StreamSource::Orchestrator && !st.company_demo_mode {
        st.starting_run = true;
        st.send_cmd(BackendCommand::StartWorkflow(StartWorkflowRequest {
            project_id,
            name,
            idea: Some(idea),
            repo_path,
            base_branch,
            template: Some("ai_company".into()),
            max_retries,
        }));
    } else {
        st.start_run_error =
            "Offline demo mode: start the orchestrator at :8080 and click 'Reconnect Live API' to launch live runs."
                .into();
    }
}

fn render_main_stage(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) -> El {
    let Some(run) = s.selected_run() else {
        return col()
            .key("company-empty-main")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .center()
            .padding(24.0)
            .child(
                text("Select an AI Company run on the left or launch a new one.")
                    .font(mono_style(k, 13.0))
                    .color(k.c.text_muted),
            );
    };

    let mut content = col()
        .key("company-main-scroll-body")
        .w_full()
        .padding(16.0)
        .gap(14.0)
        .child(render_run_header(s, k, run))
        .child(render_workflow_graph(s, k, run));

    if !s.resume_error.is_empty() {
        content = content.child(banner(k, &s.resume_error, true));
    }

    if let Some(intr) = s.pending_interrupt() {
        content = content.child(render_interrupt_gate(s, k, run, intr));
    }

    content = content
        .child(render_detail_tabs(s, k, run))
        .child(match s.company_tab {
            CompanyTab::Artifacts => render_artifacts_panel(s, k),
            CompanyTab::Knowledge => {
                let col_name = s
                    .selected_company_state()
                    .map(|cs| cs.research_collection_id)
                    .or_else(|| s.selected_project().map(|p| p.qdrant_collection.clone()))
                    .unwrap_or_else(|| "company_kb".into());
                knowledge::knowledge_panel(s, k, layer, Some(&col_name), Some(run.project_id))
            }
            CompanyTab::Checkpoints => render_checkpoints_and_worktrees(s, k, run),
        });

    col()
        .key("company-main-pane")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(scrollable_pane(k, "company-main-scroll", false, content))
}

fn render_run_header(s: &CouncilApp, k: &Kit, run: &WorkflowRunRecord) -> El {
    let proj_name = s
        .selected_project()
        .map(|p| p.name.as_str())
        .unwrap_or("Project");
    let cs = s.selected_company_state();
    let idea = cs
        .as_ref()
        .map(|c| c.idea.as_str())
        .unwrap_or("AI Company Run");

    let run_id = run.id;
    let mut actions = row().gap(8.0).center_y();
    if run.status == "failed" {
        actions = actions.child(
            Button::new(if s.retrying {
                "Retrying..."
            } else {
                "Retry run"
            })
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Regular)
            .disabled(s.retrying)
            .on_press(move |st: &mut CouncilApp| {
                if !st.company_demo_mode && st.stream_source == StreamSource::Orchestrator {
                    st.retrying = true;
                    st.send_cmd(BackendCommand::RetryWorkflow { run_id });
                }
            })
            .build(k),
        );
    }
    actions = actions.child(
        Button::new(if s.company_loading_details {
            "Refreshing..."
        } else {
            "Refresh"
        })
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Regular)
        .on_press(move |st: &mut CouncilApp| {
            if !st.company_demo_mode && st.stream_source == StreamSource::Orchestrator {
                st.company_loading_details = true;
                st.send_cmd(BackendCommand::LoadWorkflowDetails { run_id });
            }
        })
        .build(k),
    );

    col()
        .key("company-run-header")
        .w_full()
        .padding(14.0)
        .gap(8.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .gap(12.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .flex_wrap()
                        .child(status_badge(k, &run.status))
                        .child(
                            text(proj_name.to_string())
                                .font(TextStyle {
                                    size: 16.0,
                                    weight: 600.0,
                                    ..k.ty.ui
                                })
                                .color(k.c.text_base),
                        )
                        .child(pill(
                            k,
                            &format!("run {}", short_id(run.id)),
                            k.c.text_muted,
                            k.c.bg_deep,
                            k.c.border_base,
                        ))
                        .child(pill(
                            k,
                            &format!("stage: {}", run.current_stage),
                            theme::colors().primary,
                            theme::colors().amber_bg,
                            theme::colors().amber_border,
                        ))
                        .child(pill(
                            k,
                            &format!("retries {}/{}", run.retry_count, run.max_retries),
                            k.c.text_muted,
                            k.c.bg_deep,
                            k.c.border_base,
                        )),
                )
                .child(actions),
        )
        .child(
            text(idea.to_string())
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap(),
        )
}

fn render_workflow_graph(s: &CouncilApp, k: &Kit, run: &WorkflowRunRecord) -> El {
    let completed_stages: BTreeSet<&str> =
        s.checkpoints.iter().map(|cp| cp.stage.as_str()).collect();

    let mut nodes_row = row().w_full().gap(6.0).center_y().flex_wrap();

    for (idx, stg) in TOPOLOGY_ROW.iter().enumerate() {
        if idx > 0 {
            nodes_row = nodes_row.child(text("->").font(mono_style(k, 10.5)).color(k.c.text_faint));
        }
        let st_str = stg.as_str();
        let is_current = run.current_stage == st_str;
        let is_done = completed_stages.contains(st_str) && !is_current;
        let is_selected = s.selected_stage == Some(*stg);

        let fg = if is_current {
            theme::colors().primary
        } else if is_done {
            theme::colors().emerald
        } else {
            k.c.text_muted
        };
        let bg = if is_current {
            theme::colors().amber_bg
        } else if is_done {
            theme::colors().emerald_bg
        } else {
            k.c.bg_deep
        };
        let border_col = if is_selected {
            theme::colors().sky_border
        } else if is_current {
            theme::colors().amber_border
        } else if is_done {
            theme::colors().emerald_border
        } else {
            k.c.border_base
        };

        let stage_copy = *stg;
        nodes_row = nodes_row.child(
            row()
                .key(format!("wf-node-{st_str}"))
                .role("button")
                .focusable(true)
                .px(8.0)
                .py(5.0)
                .gap(5.0)
                .center_y()
                .radius(5.0)
                .fill(bg)
                .border(if is_selected { 1.5 } else { 1.0 }, border_col)
                .hover(k.c.layer_02)
                .child(el().size(6.0, 6.0).radius(3.0).fill(fg))
                .child(text(st_str).font(mono_style(k, 11.0)).color(fg))
                .on_press(move |st: &mut CouncilApp| {
                    st.selected_stage = if st.selected_stage == Some(stage_copy) {
                        None
                    } else {
                        Some(stage_copy)
                    };
                }),
        );
    }

    let branch_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(
            text("branches & loops:")
                .font(mono_style(k, 10.5))
                .color(k.c.text_faint),
        )
        .child(pill(
            k,
            "parallel: backend_dev || frontend_dev",
            theme::colors().teal,
            theme::colors().teal_bg,
            theme::colors().teal.alpha(0.4),
        ))
        .child(pill(
            k,
            "qa -> architect -> bugfix loop",
            theme::colors().violet,
            theme::colors().violet_bg,
            theme::colors().violet_border,
        ))
        .child(chip_button(
            k,
            "wf-node-human_escalation",
            "human_escalation",
            s.selected_stage == Some(WorkflowStage::HumanEscalation)
                || run.current_stage == "human_escalation",
            Some(theme::colors().rose),
            |st| {
                st.selected_stage = if st.selected_stage == Some(WorkflowStage::HumanEscalation) {
                    None
                } else {
                    Some(WorkflowStage::HumanEscalation)
                };
            },
        ))
        .child(chip_button(
            k,
            "wf-node-aborted",
            "aborted",
            s.selected_stage == Some(WorkflowStage::Aborted) || run.current_stage == "aborted",
            Some(theme::colors().rose),
            |st| {
                st.selected_stage = if st.selected_stage == Some(WorkflowStage::Aborted) {
                    None
                } else {
                    Some(WorkflowStage::Aborted)
                };
            },
        ));

    col()
        .key("workflow-graph-card")
        .w_full()
        .padding(12.0)
        .gap(10.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    text("STAGE PIPELINE")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_faint),
                )
                .child(
                    text(if let Some(sel) = s.selected_stage {
                        format!("Filtering checkpoints: {}", sel.as_str())
                    } else {
                        "Click any stage node to inspect checkpoints".into()
                    })
                    .font(mono_style(k, 10.5))
                    .color(k.c.text_muted),
                ),
        )
        .child(nodes_row)
        .child(branch_row)
}

fn render_interrupt_gate(
    s: &CouncilApp,
    k: &Kit,
    run: &WorkflowRunRecord,
    intr: &HumanInterruptRecord,
) -> El {
    let mut gate = col()
        .key(format!("hitl-gate-{}", intr.id))
        .w_full()
        .padding(14.0)
        .gap(12.0)
        .radius(6.0)
        .fill(theme::colors().amber_bg)
        .border(1.0, theme::colors().amber_border);

    let run_id = run.id;
    let intr_id = intr.id;

    match intr.kind.as_str() {
        "prd_review" => {
            let market_summary = intr
                .payload
                .get("market_research_summary")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let prd_md = intr
                .payload
                .get("prd_markdown")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    s.artifacts
                        .iter()
                        .rfind(|a| a.kind == "prd")
                        .map(|a| a.content_md.as_str())
                })
                .unwrap_or("*(No PRD markdown payload)*");

            gate = gate.child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .child(
                        row()
                            .gap(8.0)
                            .center_y()
                            .child(status_badge(k, "prd_review"))
                            .child(
                                text("Human Gate: Approve PRD Before Engineering")
                                    .font(k.ty.ui_medium)
                                    .color(k.c.text_base),
                            ),
                    )
                    .child(
                        Button::new("Expand PRD")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Regular)
                            .on_press(|st: &mut CouncilApp| {
                                st.open_modal = Some(ModalId::PrdPreview);
                            })
                            .build(k),
                    ),
            );

            if !market_summary.is_empty() {
                gate = gate.child(
                    col()
                        .w_full()
                        .padding(10.0)
                        .gap(4.0)
                        .radius(4.0)
                        .fill(k.c.bg_deep)
                        .border(1.0, k.c.border_base)
                        .child(
                            text("MARKET RESEARCH SYNTHESIS")
                                .font(mono_style(k, 10.0))
                                .color(k.c.text_faint),
                        )
                        .child(
                            text(market_summary)
                                .font(k.ty.text_small)
                                .color(k.c.text_base)
                                .wrap(),
                        ),
                );
            }

            gate = gate
                .child(
                    col()
                        .w_full()
                        .h(220.0)
                        .padding(12.0)
                        .radius(4.0)
                        .fill(k.c.bg_base)
                        .border(1.0, k.c.border_base)
                        .child(scrollable_pane(
                            k,
                            "hitl-prd-preview-scroll",
                            false,
                            col()
                                .w_full()
                                .padding(4.0)
                                .child(Markdown::new(prd_md).selectable(true).build(k)),
                        )),
                )
                .child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            text("Revision Feedback (only used if requesting revision)")
                                .font(mono_style(k, 10.5))
                                .color(k.c.text_muted),
                        )
                        .child(
                            TextArea::new(&s.prd_revision_feedback)
                                .placeholder("e.g. Keep REST endpoints compatible with v2 and clarify rate limits...")
                                .width(None)
                                .auto_grow(2, 4)
                                .on_edit(|st: &mut CouncilApp| &mut st.prd_revision_feedback)
                                .build(k),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .child(
                            Button::new("Request Revision")
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Regular)
                                .disabled(s.resuming)
                                .on_press(move |st: &mut CouncilApp| {
                                    let fb = st.prd_revision_feedback.text.trim().to_string();
                                    resolve_interrupt(
                                        st,
                                        run_id,
                                        intr_id,
                                        ResumeDecision::PrdReview {
                                            approved: false,
                                            feedback: (!fb.is_empty()).then_some(fb),
                                        },
                                    );
                                })
                                .build(k),
                        )
                        .child(
                            Button::new(if s.resuming {
                                "Approving..."
                            } else {
                                "Approve & Launch Engineering ->"
                            })
                            .variant(ButtonVariant::Submit)
                            .control_size(ControlSize::Regular)
                            .disabled(s.resuming)
                            .on_press(move |st: &mut CouncilApp| {
                                let fb = st.prd_revision_feedback.text.trim().to_string();
                                resolve_interrupt(
                                    st,
                                    run_id,
                                    intr_id,
                                    ResumeDecision::PrdReview {
                                        approved: true,
                                        feedback: (!fb.is_empty()).then_some(fb),
                                    },
                                );
                            })
                            .build(k),
                        ),
                );
        }
        "qa_escalation" => {
            let retries = intr
                .payload
                .get("retry_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(run.retry_count as u64);
            let max_retries = intr
                .payload
                .get("max_retries")
                .and_then(|v| v.as_u64())
                .unwrap_or(run.max_retries as u64);
            let trace = intr
                .payload
                .get("qa_error_trace")
                .and_then(|v| v.as_str())
                .unwrap_or("No stack trace attached.");
            let files: Vec<String> = intr
                .payload
                .get("changed_files")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            let mut file_chips = row().gap(6.0).center_y().flex_wrap();
            for f in files {
                file_chips = file_chips.child(pill(
                    k,
                    &f,
                    theme::colors().sky,
                    theme::colors().sky_bg,
                    theme::colors().sky_border,
                ));
            }

            gate = gate
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .justify_between()
                        .child(
                            row()
                                .gap(8.0)
                                .center_y()
                                .child(status_badge(k, "qa_escalation"))
                                .child(
                                    text("QA Escalation: Engineering Retry Budget Exhausted")
                                        .font(k.ty.ui_medium)
                                        .color(k.c.text_base),
                                ),
                        )
                        .child(pill(
                            k,
                            &format!("retries {retries}/{max_retries}"),
                            theme::colors().rose,
                            theme::colors().rose_bg,
                            theme::colors().rose_border,
                        )),
                )
                .child(file_chips)
                .child(
                    col()
                        .w_full()
                        .padding(10.0)
                        .radius(4.0)
                        .fill(k.c.bg_deep)
                        .border(1.0, theme::colors().rose_border)
                        .child(
                            text(trace)
                                .font(mono_style(k, 11.5))
                                .color(theme::colors().rose)
                                .selectable(true)
                                .wrap(),
                        ),
                )
                .child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            text("Guidance for Architect / Engineering")
                                .font(mono_style(k, 10.5))
                                .color(k.c.text_muted),
                        )
                        .child(
                            TextArea::new(&s.qa_guidance)
                                .placeholder(
                                    "Hint at root cause, test command override, or fix scope...",
                                )
                                .width(None)
                                .auto_grow(2, 4)
                                .on_edit(|st: &mut CouncilApp| &mut st.qa_guidance)
                                .build(k),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .child(
                            Button::new("Abort Run...")
                                .variant(ButtonVariant::Danger)
                                .control_size(ControlSize::Regular)
                                .disabled(s.resuming)
                                .on_press(|st: &mut CouncilApp| {
                                    st.open_modal = Some(ModalId::QaAbortConfirm);
                                })
                                .build(k),
                        )
                        .child(
                            Button::new(if s.resuming {
                                "Resetting..."
                            } else {
                                "Reset Retries & Retry Engineering ->"
                            })
                            .variant(ButtonVariant::Submit)
                            .control_size(ControlSize::Regular)
                            .disabled(s.resuming)
                            .on_press(move |st: &mut CouncilApp| {
                                let g = st.qa_guidance.text.trim().to_string();
                                resolve_interrupt(
                                    st,
                                    run_id,
                                    intr_id,
                                    ResumeDecision::QaEscalation {
                                        action: QaEscalationAction::Retry,
                                        guidance: (!g.is_empty()).then_some(g),
                                    },
                                );
                            })
                            .build(k),
                        ),
                );
        }
        _ => {
            let agent = intr
                .payload
                .get("agent")
                .and_then(|v| v.as_str())
                .unwrap_or("agent");
            let stage = intr
                .payload
                .get("stage")
                .and_then(|v| v.as_str())
                .unwrap_or(run.current_stage.as_str());
            let question = intr
                .payload
                .get("question")
                .and_then(|v| v.as_str())
                .unwrap_or("The running agent requested clarification from the operator.");

            gate = gate
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(status_badge(k, "ask_user"))
                        .child(
                            text(format!("Question from {agent} ({stage})"))
                                .font(k.ty.ui_medium)
                                .color(k.c.text_base),
                        ),
                )
                .child(
                    col()
                        .w_full()
                        .padding(10.0)
                        .radius(4.0)
                        .fill(k.c.bg_base)
                        .border(1.0, k.c.border_base)
                        .child(text(question).font(k.ty.body).color(k.c.text_base).wrap()),
                )
                .child(
                    TextArea::new(&s.ask_answer)
                        .placeholder("Type your answer to resume execution...")
                        .width(None)
                        .auto_grow(2, 4)
                        .on_edit(|st: &mut CouncilApp| &mut st.ask_answer)
                        .build(k),
                )
                .child(
                    row().w_full().justify_end().child(
                        Button::new(if s.resuming {
                            "Sending..."
                        } else {
                            "Send Answer & Resume ->"
                        })
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Regular)
                        .disabled(s.resuming || s.ask_answer.text.trim().is_empty())
                        .on_press(move |st: &mut CouncilApp| {
                            let answer = st.ask_answer.text.trim().to_string();
                            if answer.is_empty() {
                                return;
                            }
                            resolve_interrupt(
                                st,
                                run_id,
                                intr_id,
                                ResumeDecision::AskUser { answer },
                            );
                        })
                        .build(k),
                    ),
                );
        }
    }

    gate
}

fn resolve_interrupt(st: &mut CouncilApp, run_id: Uuid, intr_id: Uuid, decision: ResumeDecision) {
    st.resume_error.clear();
    if st.stream_source == StreamSource::Orchestrator && !st.company_demo_mode {
        st.resuming = true;
        st.send_cmd(BackendCommand::ResumeWorkflow {
            run_id,
            interrupt_id: Some(intr_id),
            decision,
        });
    } else {
        // Offline demo interactive resolution so buttons visibly transition the demo run.
        if let Some(intr) = st.interrupts.iter_mut().find(|i| i.id == intr_id) {
            intr.status = "resolved".into();
            intr.resolved_at = Some(chrono::Utc::now());
        }
        if let Some(ints) = st.demo_interrupts_by_run.get_mut(&run_id) {
            if let Some(i) = ints.iter_mut().find(|i| i.id == intr_id) {
                i.status = "resolved".into();
            }
        }
        if let Some(run) = st.runs.iter_mut().find(|r| r.id == run_id) {
            match &decision {
                ResumeDecision::PrdReview { approved: true, .. } => {
                    run.current_stage = "architect".into();
                    run.status = "running".into();
                }
                ResumeDecision::PrdReview {
                    approved: false, ..
                } => {
                    run.current_stage = "prd_planner".into();
                    run.status = "running".into();
                }
                ResumeDecision::QaEscalation {
                    action: QaEscalationAction::Abort,
                    ..
                } => {
                    run.current_stage = "aborted".into();
                    run.status = "aborted".into();
                }
                ResumeDecision::QaEscalation {
                    action: QaEscalationAction::Retry,
                    ..
                } => {
                    run.current_stage = "architect".into();
                    run.status = "running".into();
                    run.retry_count = 0;
                }
                ResumeDecision::AskUser { .. } => {
                    run.status = "running".into();
                }
            }
        }
        st.prd_revision_feedback.clear();
        st.qa_guidance.clear();
        st.ask_answer.clear();
    }
}

fn render_detail_tabs(s: &CouncilApp, k: &Kit, run: &WorkflowRunRecord) -> El {
    let cs = s.selected_company_state();
    let changed_count = cs.as_ref().map(|c| c.changed_files.len()).unwrap_or(0);
    let _ = run;

    row()
        .key("company-detail-tabs")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(chip_button(
            k,
            "ctab-artifacts",
            &format!("Artifacts ({})", s.artifacts.len()),
            s.company_tab == CompanyTab::Artifacts,
            None,
            |st| st.company_tab = CompanyTab::Artifacts,
        ))
        .child(chip_button(
            k,
            "ctab-knowledge",
            "Project KB",
            s.company_tab == CompanyTab::Knowledge,
            None,
            |st| st.company_tab = CompanyTab::Knowledge,
        ))
        .child(chip_button(
            k,
            "ctab-checkpoints",
            &format!(
                "Checkpoints & Worktrees ({} cp · {} files)",
                s.checkpoints.len(),
                changed_count
            ),
            s.company_tab == CompanyTab::Checkpoints,
            None,
            |st| st.company_tab = CompanyTab::Checkpoints,
        ))
}

fn render_artifacts_panel(s: &CouncilApp, k: &Kit) -> El {
    let mut kinds = BTreeSet::new();
    for a in &s.artifacts {
        kinds.insert(a.kind.as_str());
    }

    let mut kind_bar = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(chip_button(
            k,
            "art-kind-all",
            &format!("All ({})", s.artifacts.len()),
            s.artifact_kind_filter.is_none(),
            None,
            |st| st.artifact_kind_filter = None,
        ));
    for kd in kinds {
        let count = s.artifacts.iter().filter(|a| a.kind == kd).count();
        let kd_owned = kd.to_string();
        let active = s.artifact_kind_filter.as_deref() == Some(kd);
        kind_bar = kind_bar.child(chip_button(
            k,
            &format!("art-kind-{kd}"),
            &format!("{kd} ({count})"),
            active,
            None,
            move |st| {
                st.artifact_kind_filter = if st.artifact_kind_filter.as_deref() == Some(&kd_owned) {
                    None
                } else {
                    Some(kd_owned.clone())
                };
            },
        ));
    }

    let filtered: Vec<&ArtifactRecord> = s
        .artifacts
        .iter()
        .filter(|a| {
            s.artifact_kind_filter
                .as_deref()
                .is_none_or(|f| a.kind == f)
        })
        .collect();

    let selected = s
        .selected_artifact_id
        .and_then(|id| s.artifacts.iter().find(|a| a.id == id))
        .or_else(|| filtered.last().copied());

    let list_col = col().w(280.0).gap(6.0).children(filtered.iter().map(|art| {
        let is_sel = selected.is_some_and(|sel| sel.id == art.id);
        let aid = art.id;
        col()
            .key(format!("art-row-{}", art.id))
            .role("button")
            .focusable(true)
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(4.0)
            .radius(5.0)
            .fill(if is_sel { k.c.layer_02 } else { k.c.layer_01 })
            .border(
                1.0,
                if is_sel {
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
                    .gap(6.0)
                    .child(pill(
                        k,
                        &art.kind,
                        theme::colors().primary,
                        theme::colors().amber_bg,
                        theme::colors().amber_border,
                    ))
                    .child(
                        text(format!("v{}", art.version))
                            .font(mono_style(k, 10.5))
                            .color(k.c.text_faint),
                    ),
            )
            .child(
                text(art.title.clone())
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base)
                    .wrap(),
            )
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .child(
                        text(art.created_by.clone())
                            .font(mono_style(k, 10.0))
                            .color(theme::accent_of(Some(&art.created_by))),
                    )
                    .child(
                        text(relative_time(art.created_at))
                            .font(mono_style(k, 10.0))
                            .color(k.c.text_faint),
                    ),
            )
            .on_press(move |st: &mut CouncilApp| {
                st.selected_artifact_id = Some(aid);
            })
    }));

    let reader_col = if let Some(art) = selected {
        let siblings: Vec<&ArtifactRecord> =
            s.artifacts.iter().filter(|a| a.kind == art.kind).collect();
        let copied = s
            .copied_toast_until
            .is_some_and(|until| s.clock_secs < until);
        let md_for_copy = art.content_md.clone();

        let mut header_right = row().gap(6.0).center_y();
        if siblings.len() > 1 {
            for sib in siblings {
                let sib_id = sib.id;
                header_right = header_right.child(chip_button(
                    k,
                    &format!("art-ver-{}", sib.id),
                    &format!("v{}", sib.version),
                    sib.id == art.id,
                    None,
                    move |st| st.selected_artifact_id = Some(sib_id),
                ));
            }
        }
        header_right = header_right
            .child(copy_button(
                k,
                "art-copy-md",
                "Copy MD",
                copied,
                move |st, tx| {
                    tx.copy(md_for_copy.clone());
                    st.copied_toast_until = Some(st.clock_secs + 1.5);
                },
            ))
            .child(
                Button::new("Expand")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Mini)
                    .on_press(|st: &mut CouncilApp| {
                        st.open_modal = Some(ModalId::ArtifactExpand);
                    })
                    .build(k),
            );

        col()
            .grow(1.0)
            .min_w(0.0)
            .padding(14.0)
            .gap(10.0)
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
                        col()
                            .gap(2.0)
                            .min_w(0.0)
                            .grow(1.0)
                            .child(
                                text(art.title.clone())
                                    .font(k.ty.ui_medium)
                                    .color(k.c.text_base)
                                    .truncate(),
                            )
                            .child(
                                text(format!(
                                    "{} · v{} · by {}",
                                    art.kind, art.version, art.created_by
                                ))
                                .font(mono_style(k, 10.5))
                                .color(k.c.text_muted),
                            ),
                    )
                    .child(header_right),
            )
            .child(Divider::horizontal().build(k))
            .child(Markdown::new(&art.content_md).selectable(true).build(k))
    } else {
        col()
            .grow(1.0)
            .min_w(0.0)
            .padding(24.0)
            .center()
            .radius(6.0)
            .fill(k.c.layer_01)
            .border(1.0, k.c.border_base)
            .child(
                text("No artifacts recorded for this workflow yet.")
                    .font(mono_style(k, 12.0))
                    .color(k.c.text_muted),
            )
    };

    col()
        .key("company-artifacts-tab")
        .w_full()
        .gap(10.0)
        .child(kind_bar)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_start()
                .child(list_col)
                .child(reader_col),
        )
}

fn render_checkpoints_and_worktrees(s: &CouncilApp, k: &Kit, _run: &WorkflowRunRecord) -> El {
    let cs = s.selected_company_state();
    let es = s.selected_engineering_state();

    let stage_filter = s.selected_stage.map(|st| st.as_str());
    let cps: Vec<_> = s
        .checkpoints
        .iter()
        .filter(|cp| stage_filter.is_none_or(|f| cp.stage == f))
        .collect();

    let mut timeline = col()
        .grow(1.2)
        .min_w(0.0)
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
                .child(
                    text("Checkpoint Timeline")
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text(stage_filter.unwrap_or("all stages"))
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_faint),
                ),
        );

    if cps.is_empty() {
        timeline = timeline.child(
            text("No checkpoints matching this stage filter.")
                .font(mono_style(k, 11.5))
                .color(k.c.text_muted),
        );
    } else {
        for cp in cps {
            timeline = timeline.child(
                col()
                    .key(format!("cp-{}", cp.seq))
                    .w_full()
                    .padding(9.0)
                    .gap(5.0)
                    .radius(4.0)
                    .fill(k.c.bg_deep)
                    .border(1.0, k.c.border_base)
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .justify_between()
                            .child(
                                row()
                                    .gap(8.0)
                                    .center_y()
                                    .child(pill(
                                        k,
                                        &format!("#{}", cp.seq),
                                        theme::colors().primary,
                                        theme::colors().amber_bg,
                                        theme::colors().amber_border,
                                    ))
                                    .child(
                                        text(cp.stage.clone())
                                            .font(mono_style(k, 11.5))
                                            .color(k.c.text_base),
                                    ),
                            )
                            .child(
                                text(format_hms(cp.created_at))
                                    .font(mono_style(k, 10.5))
                                    .color(k.c.text_faint),
                            ),
                    )
                    .child(
                        text(format_json_pretty(&cp.state_snapshot))
                            .font(mono_style(k, 10.5))
                            .color(k.c.text_muted)
                            .selectable(true)
                            .wrap(),
                    ),
            );
        }
    }

    let mut right_col = col().w(380.0).gap(12.0);
    if let Some(eng) = es {
        let mut eng_card = col()
            .w_full()
            .padding(12.0)
            .gap(6.0)
            .radius(6.0)
            .fill(k.c.layer_01)
            .border(1.0, k.c.border_base)
            .child(
                text("Engineering Worktrees & Branches")
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base),
            )
            .child(kv_row(k, "base", &eng.repo_branch, None))
            .child(kv_row(
                k,
                "be branch",
                eng.backend_branch.as_deref().unwrap_or("—"),
                Some(theme::colors().emerald),
            ))
            .child(kv_row(
                k,
                "be path",
                eng.backend_worktree.as_deref().unwrap_or("—"),
                None,
            ))
            .child(kv_row(
                k,
                "fe branch",
                eng.frontend_branch.as_deref().unwrap_or("—"),
                Some(theme::colors().violet),
            ))
            .child(kv_row(
                k,
                "fe path",
                eng.frontend_worktree.as_deref().unwrap_or("—"),
                None,
            ))
            .child(kv_row(
                k,
                "integ path",
                eng.integration_worktree.as_deref().unwrap_or("—"),
                Some(theme::colors().sky),
            ))
            .child(kv_row(
                k,
                "status",
                &format!(
                    "backend={} · frontend={}",
                    if eng.backend_done { "done" } else { "pending" },
                    if eng.frontend_done { "done" } else { "pending" }
                ),
                None,
            ));

        if let Some(sum) = &eng.backend_summary {
            eng_card = eng_card.child(kv_row(k, "be notes", sum, None));
        }
        if let Some(sum) = &eng.frontend_summary {
            eng_card = eng_card.child(kv_row(k, "fe notes", sum, None));
        }
        right_col = right_col.child(eng_card);
    }

    let changed_files = cs.map(|c| c.changed_files).unwrap_or_default();
    let mut files_card = col()
        .w_full()
        .padding(12.0)
        .gap(6.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            text(format!("Changed Files ({})", changed_files.len()))
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        );
    if changed_files.is_empty() {
        files_card = files_card.child(
            text("No changed files reported yet.")
                .font(mono_style(k, 11.5))
                .color(k.c.text_muted),
        );
    } else {
        for f in changed_files {
            files_card = files_card.child(
                text(f)
                    .font(mono_style(k, 11.0))
                    .color(theme::colors().sky)
                    .wrap(),
            );
        }
    }
    right_col = right_col.child(files_card);

    row()
        .key("company-checkpoints-tab")
        .w_full()
        .gap(12.0)
        .items_start()
        .child(timeline)
        .child(right_col)
}

fn render_company_modals(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) {
    match s.open_modal {
        Some(ModalId::PrdPreview) => {
            if let Some(intr) = s.pending_interrupt() {
                let prd_md = intr
                    .payload
                    .get("prd_markdown")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        s.artifacts
                            .iter()
                            .rfind(|a| a.kind == "prd")
                            .map(|a| a.content_md.as_str())
                    })
                    .unwrap_or("*(No PRD markdown payload)*");

                Dialog::new("prd-expand-dialog", "Product Requirements Document (PRD)")
                    .description("Full Markdown specification pending operator approval")
                    .width(720.0)
                    .open(true)
                    .on_close(|st: &mut CouncilApp| st.open_modal = None)
                    .child(scrollable_pane(
                        k,
                        "prd-modal-scroll",
                        false,
                        col()
                            .w_full()
                            .padding(14.0)
                            .child(Markdown::new(prd_md).selectable(true).build(k)),
                    ))
                    .build(k, layer);
            }
        }
        Some(ModalId::ArtifactExpand) => {
            let selected = s
                .selected_artifact_id
                .and_then(|id| s.artifacts.iter().find(|a| a.id == id))
                .or_else(|| s.artifacts.last());
            if let Some(art) = selected {
                Dialog::new("artifact-expand-dialog", &art.title)
                    .description(format!(
                        "{} · v{} · created by {}",
                        art.kind, art.version, art.created_by
                    ))
                    .width(740.0)
                    .open(true)
                    .on_close(|st: &mut CouncilApp| st.open_modal = None)
                    .child(scrollable_pane(
                        k,
                        "artifact-modal-scroll",
                        false,
                        col()
                            .w_full()
                            .padding(14.0)
                            .child(Markdown::new(&art.content_md).selectable(true).build(k)),
                    ))
                    .build(k, layer);
            }
        }
        Some(ModalId::QaAbortConfirm) => {
            if let (Some(run), Some(intr)) = (s.selected_run(), s.pending_interrupt()) {
                let run_id = run.id;
                let intr_id = intr.id;
                Dialog::new("qa-abort-dialog", "Abort AI Company Run?")
                    .description("Aborted runs stop permanently at stage 'aborted' and leave current worktrees intact.")
                    .width(460.0)
                    .fit()
                    .open(true)
                    .on_close(|st: &mut CouncilApp| st.open_modal = None)
                    .child(
                        col()
                            .w_full()
                            .px(16.0)
                            .pb(16.0)
                            .gap(12.0)
                            .child(
                                text("Are you sure you want to abort instead of resetting QA retries with guidance?")
                                    .font(k.ty.ui)
                                    .color(k.c.text_muted)
                                    .wrap(),
                            )
                            .child(
                                row()
                                    .w_full()
                                    .justify_end()
                                    .gap(8.0)
                                    .child(
                                        Button::new("Keep Run")
                                            .variant(ButtonVariant::GhostMuted)
                                            .control_size(ControlSize::Regular)
                                            .on_press(|st: &mut CouncilApp| st.open_modal = None)
                                            .build(k),
                                    )
                                    .child(
                                        Button::new("Confirm Abort")
                                            .variant(ButtonVariant::Danger)
                                            .control_size(ControlSize::Regular)
                                            .on_press(move |st: &mut CouncilApp| {
                                                st.open_modal = None;
                                                let g = st.qa_guidance.text.trim().to_string();
                                                resolve_interrupt(
                                                    st,
                                                    run_id,
                                                    intr_id,
                                                    ResumeDecision::QaEscalation {
                                                        action: QaEscalationAction::Abort,
                                                        guidance: (!g.is_empty()).then_some(g),
                                                    },
                                                );
                                            })
                                            .build(k),
                                    ),
                            ),
                    )
                    .build(k, layer);
            }
        }
        _ => {}
    }
}

fn stage_agent_name(stage: &str) -> Option<&'static str> {
    match stage {
        "market_research" => Some("market_researcher"),
        "prd_planner" => Some("prd_planner"),
        "architect" => Some("architect"),
        "backend_dev" => Some("backend_dev"),
        "frontend_dev" => Some("frontend_dev"),
        "integrator" => Some("integrator"),
        "qa_runner" => Some("qa_runner"),
        _ => None,
    }
}

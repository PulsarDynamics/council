//! Knowledge Base screen (`NavTab::Knowledge`) and reusable `knowledge_panel` embedded in
//! AI Company's Project KB tab.

use std::collections::BTreeSet;

use council_knowledge::{IngestResult, SearchHit, SourceSummary, SourceType};
use council_orchestrator::api::{CreateProjectRequest, SearchKnowledgeRequest};
use council_store::Project;
use rune::{El, FileDialogOptions, TextStyle, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, Divider, Kit, Select, SelectAppearance, TextInput,
};
use uuid::Uuid;

use crate::state::{BackendCommand, CouncilApp, ModalId, SelectId, StreamSource, relative_time};
use crate::theme;
use crate::views::{banner, chip_button, kv_row, mono_style, pill, scrollable_pane, short_id};

const SOURCE_TYPES: [(SourceType, &str); 5] = [
    (SourceType::Web, "Web"),
    (SourceType::Pdf, "PDF"),
    (SourceType::Markdown, "Markdown"),
    (SourceType::Code, "Code"),
    (SourceType::Artifact, "Artifact"),
];

/// Full Knowledge Base screen.
pub fn view(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut header_actions = row().gap(8.0).center_y();
    if s.stream_source == StreamSource::Mock || s.company_demo_mode {
        header_actions = header_actions.child(
            Button::new("Reconnect Live API")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press(|st: &mut CouncilApp| {
                    st.company_demo_mode = false;
                    st.send_cmd(BackendCommand::Reconnect);
                    st.send_cmd(BackendCommand::LoadCompanyWorkspace);
                    let col = st.kb_selected_collection.clone();
                    let st_filter = st.kb_source_type_filter.map(|t| t.as_str().to_string());
                    st.send_cmd(BackendCommand::LoadKnowledgeSources {
                        collection: col,
                        source_type: st_filter,
                    });
                })
                .build(k),
        );
    }

    header_actions = header_actions.child(
        Button::new(if s.kb_show_new_project {
            "Close Form"
        } else {
            "+ New Project Collection"
        })
        .variant(ButtonVariant::Neutral)
        .control_size(ControlSize::Regular)
        .on_press(|st: &mut CouncilApp| {
            st.kb_show_new_project = !st.kb_show_new_project;
            st.kb_create_error.clear();
        })
        .build(k),
    );

    let header = row()
        .key("kb-page-header")
        .w_full()
        .px(20.0)
        .py(14.0)
        .center_y()
        .justify_between()
        .fill(k.c.bg_deep)
        .child(
            col()
                .gap(2.0)
                .child(
                    text("Knowledge Base")
                        .font(TextStyle {
                            size: 18.0,
                            weight: 600.0,
                            line_height: 24.0,
                            ..k.ty.ui
                        })
                        .color(k.c.text_base),
                )
                .child(
                    text("Hybrid Dense + Sparse RRF · Qdrant Citations & Document Ingestion")
                        .font(mono_style(k, 11.5))
                        .color(k.c.text_muted),
                ),
        )
        .child(header_actions);

    let mut page_body = col()
        .key("kb-page-scroll-body")
        .w_full()
        .padding(20.0)
        .gap(16.0);

    if s.kb_show_new_project {
        page_body = page_body.child(render_new_project_form(s, k));
    }

    page_body = page_body.child(knowledge_panel(s, k, layer, None, None));

    col()
        .key("knowledge-screen")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(Divider::horizontal().build(k))
        .child(scrollable_pane(
            k,
            "knowledge-page-scroll",
            false,
            page_body,
        ))
}

fn render_new_project_form(s: &CouncilApp, k: &Kit) -> El {
    let mut card = col()
        .key("kb-new-project-card")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            text("Create Project Qdrant Collection")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_start()
                .child(
                    col()
                        .w(240.0)
                        .gap(4.0)
                        .child(
                            text("Project Name")
                                .font(mono_style(k, 11.0))
                                .color(k.c.text_muted),
                        )
                        .child(
                            TextInput::new(&s.kb_new_project_name)
                                .placeholder("e.g. edge-telemetry")
                                .width(None)
                                .on_edit(|st: &mut CouncilApp| &mut st.kb_new_project_name)
                                .build(k),
                        ),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text("Description / Product Idea (optional)")
                                .font(mono_style(k, 11.0))
                                .color(k.c.text_muted),
                        )
                        .child(
                            TextInput::new(&s.kb_new_project_idea)
                                .placeholder("Docs & research scope for this project...")
                                .width(None)
                                .on_edit(|st: &mut CouncilApp| &mut st.kb_new_project_idea)
                                .on_submit(|st: &mut CouncilApp, _| submit_create_project(st))
                                .build(k),
                        ),
                ),
        );

    if !s.kb_create_error.is_empty() {
        card = card.child(banner(k, &s.kb_create_error, true));
    }

    card.child(
        row()
            .w_full()
            .justify_end()
            .gap(8.0)
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Regular)
                    .on_press(|st: &mut CouncilApp| {
                        st.kb_show_new_project = false;
                        st.kb_create_error.clear();
                    })
                    .build(k),
            )
            .child(
                Button::new(if s.kb_creating_project {
                    "Creating..."
                } else {
                    "Create Collection ->"
                })
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Regular)
                .disabled(s.kb_creating_project)
                .on_press(|st: &mut CouncilApp| submit_create_project(st))
                .build(k),
            ),
    )
}

fn submit_create_project(st: &mut CouncilApp) {
    let name = st.kb_new_project_name.text.trim().to_string();
    if name.is_empty() {
        st.kb_create_error = "Project name is required.".into();
        return;
    }
    let idea = st.kb_new_project_idea.text.trim().to_string();
    st.kb_create_error.clear();

    if st.stream_source == StreamSource::Orchestrator && !st.company_demo_mode {
        st.kb_creating_project = true;
        st.send_cmd(BackendCommand::CreateProject(CreateProjectRequest {
            name,
            idea,
            repo_path: None,
            base_branch: None,
            qdrant_collection: None,
        }));
    } else {
        let slug: String = name
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let collection = format!("project_{}", slug.trim_matches('_'));
        let id = Uuid::new_v4();
        let now = chrono::Utc::now();
        let proj = Project {
            id,
            name,
            idea,
            repo_path: Some("/tmp/demo-project".into()),
            base_branch: "main".into(),
            qdrant_collection: collection.clone(),
            created_at: now,
            updated_at: now,
        };
        st.projects.insert(0, proj);
        st.kb_selected_collection = collection;
        st.kb_new_project_name.clear();
        st.kb_new_project_idea.clear();
        st.kb_show_new_project = false;
    }
}

/// Reusable Hybrid RAG Knowledge Panel (`Knowledge` page and `AI Company -> Project KB`).
pub fn knowledge_panel(
    s: &CouncilApp,
    k: &Kit,
    layer: &mut Vec<El>,
    fixed_collection: Option<&str>,
    fixed_project_id: Option<Uuid>,
) -> El {
    let active_collection = fixed_collection
        .map(str::to_string)
        .unwrap_or_else(|| s.kb_selected_collection.clone());

    let mut panel = col().key("knowledge-panel").w_full().gap(14.0);

    if fixed_collection.is_none() {
        let mut collections = BTreeSet::new();
        collections.insert("company_kb".to_string());
        for p in &s.projects {
            if !p.qdrant_collection.is_empty() {
                collections.insert(p.qdrant_collection.clone());
            }
        }
        collections.insert(active_collection.clone());
        let opts: Vec<String> = collections.into_iter().collect();

        let sel = Select::new("kb-collection-select", &opts)
            .label("Collection")
            .placeholder("Select Qdrant collection")
            .current(Some(&active_collection))
            .width(280.0)
            .appearance(SelectAppearance::Field)
            .open(s.open_select == Some(SelectId::KnowledgeCollection))
            .on_toggle(|st: &mut CouncilApp| {
                st.open_select = if st.open_select == Some(SelectId::KnowledgeCollection) {
                    None
                } else {
                    Some(SelectId::KnowledgeCollection)
                };
            })
            .on_close(|st: &mut CouncilApp| {
                if st.open_select == Some(SelectId::KnowledgeCollection) {
                    st.open_select = None;
                }
            })
            .on_choose(|st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
                st.kb_selected_collection = chosen.to_string();
                st.kb_active_doc_filter = None;
                st.open_select = None;
                if st.stream_source == StreamSource::Orchestrator && !st.company_demo_mode {
                    let st_filter = st.kb_source_type_filter.map(|t| t.as_str().to_string());
                    st.send_cmd(BackendCommand::LoadKnowledgeSources {
                        collection: st.kb_selected_collection.clone(),
                        source_type: st_filter,
                    });
                }
            })
            .build(k, layer);

        let col_refresh = active_collection.clone();
        panel = panel.child(
            row()
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(12.0)
                .center_y()
                .justify_between()
                .radius(6.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_base)
                .child(
                    row()
                        .gap(10.0)
                        .center_y()
                        .child(
                            text("COLLECTION")
                                .font(mono_style(k, 10.5))
                                .color(k.c.text_faint),
                        )
                        .child(sel),
                )
                .child(
                    Button::new(format!("Refresh ({} sources)", s.kb_sources.len()))
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .disabled(s.kb_loading_sources)
                        .on_press(move |st: &mut CouncilApp| {
                            if st.stream_source == StreamSource::Orchestrator
                                && !st.company_demo_mode
                            {
                                st.kb_loading_sources = true;
                                let st_filter =
                                    st.kb_source_type_filter.map(|t| t.as_str().to_string());
                                st.send_cmd(BackendCommand::LoadKnowledgeSources {
                                    collection: col_refresh.clone(),
                                    source_type: st_filter,
                                });
                            }
                        })
                        .build(k),
                ),
        );
    }

    let columns = row()
        .w_full()
        .gap(16.0)
        .items_start()
        .child(render_search_column(
            s,
            k,
            &active_collection,
            fixed_project_id,
        ))
        .child(render_upload_and_sources_column(
            s,
            k,
            &active_collection,
            fixed_project_id,
        ));

    render_citation_modal(s, k, layer);

    panel.child(columns)
}

fn render_search_column(s: &CouncilApp, k: &Kit, collection: &str, project_id: Option<Uuid>) -> El {
    let col_submit = collection.to_string();
    let col_btn = collection.to_string();
    let search_bar = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            el().grow(1.0).min_w(0.0).child(
                TextInput::new(&s.kb_query)
                    .placeholder("Search hybrid dense + sparse RRF vectors...")
                    .width(None)
                    .on_edit(|st: &mut CouncilApp| &mut st.kb_query)
                    .on_submit(move |st: &mut CouncilApp, _| {
                        trigger_search(st, &col_submit, project_id);
                    })
                    .build(k),
            ),
        )
        .child(
            Button::new(if s.kb_searching {
                "Searching..."
            } else {
                "Search RRF"
            })
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Regular)
            .disabled(s.kb_searching)
            .on_press(move |st: &mut CouncilApp| {
                trigger_search(st, &col_btn, project_id);
            })
            .build(k),
        );

    let mut type_pills = row().w_full().gap(6.0).center_y().flex_wrap();
    let col_all = collection.to_string();
    type_pills = type_pills.child(chip_button(
        k,
        "kb-type-all",
        "All types",
        s.kb_source_type_filter.is_none(),
        None,
        move |st: &mut CouncilApp| {
            st.kb_source_type_filter = None;
            refresh_filtered_sources_and_hits(st, &col_all, project_id);
        },
    ));
    for (stype, label) in SOURCE_TYPES {
        let col_t = collection.to_string();
        let active = s.kb_source_type_filter == Some(stype);
        type_pills = type_pills.child(chip_button(
            k,
            &format!("kb-type-{label}"),
            label,
            active,
            Some(source_type_color(stype)),
            move |st: &mut CouncilApp| {
                st.kb_source_type_filter = if st.kb_source_type_filter == Some(stype) {
                    None
                } else {
                    Some(stype)
                };
                refresh_filtered_sources_and_hits(st, &col_t, project_id);
            },
        ));
    }

    let mut col_box = col()
        .key("kb-search-col")
        .grow(1.0)
        .min_w(0.0)
        .gap(10.0)
        .child(
            col()
                .w_full()
                .padding(12.0)
                .gap(10.0)
                .radius(6.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_base)
                .child(search_bar)
                .child(type_pills),
        );

    if let Some((_doc_id, title)) = &s.kb_active_doc_filter {
        let col_clear = collection.to_string();
        col_box = col_box.child(
            row()
                .w_full()
                .px(10.0)
                .py(7.0)
                .radius(4.0)
                .center_y()
                .justify_between()
                .fill(theme::colors().sky_bg)
                .border(1.0, theme::colors().sky_border)
                .child(
                    text(format!("Filtered to source: {title}"))
                        .font(mono_style(k, 11.5))
                        .color(theme::colors().sky),
                )
                .child(
                    Button::new("Clear doc filter")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Mini)
                        .on_press(move |st: &mut CouncilApp| {
                            st.kb_active_doc_filter = None;
                            trigger_search(st, &col_clear, project_id);
                        })
                        .build(k),
                ),
        );
    }

    if !s.kb_search_error.is_empty() {
        col_box = col_box.child(banner(k, &s.kb_search_error, true));
    }

    if s.kb_hits.is_empty() {
        col_box = col_box.child(
            col()
                .w_full()
                .padding(24.0)
                .center()
                .radius(6.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_base)
                .child(
                    text(if s.kb_has_searched {
                        "No matching chunks found for this query or filter."
                    } else {
                        "Enter a query above to search hybrid Qdrant chunks."
                    })
                    .font(mono_style(k, 12.0))
                    .color(k.c.text_muted),
                ),
        );
    } else {
        for (idx, hit) in s.kb_hits.iter().enumerate() {
            col_box = col_box.child(render_hit_card(k, idx, hit));
        }
    }

    col_box
}

fn render_hit_card(k: &Kit, idx: usize, hit: &SearchHit) -> El {
    let st_color = source_type_color(hit.citation.source_type);
    let mut loc_pills = row().gap(6.0).center_y().flex_wrap();
    if let Some(page) = hit.citation.page {
        loc_pills = loc_pills.child(pill(
            k,
            &format!("p.{page}"),
            k.c.text_muted,
            k.c.layer_02,
            k.c.border_base,
        ));
    }
    if let (Some(ls), Some(le)) = (hit.citation.line_start, hit.citation.line_end) {
        loc_pills = loc_pills.child(pill(
            k,
            &format!("L{ls}-{le}"),
            k.c.text_muted,
            k.c.layer_02,
            k.c.border_base,
        ));
    }
    if let Some(sec) = &hit.citation.section {
        loc_pills = loc_pills.child(pill(
            k,
            sec,
            theme::colors().teal,
            theme::colors().teal_bg,
            theme::colors().teal.alpha(0.35),
        ));
    }

    let hit_for_modal = hit.clone();

    col()
        .key(format!("kb-hit-{idx}"))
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
                        .gap(8.0)
                        .center_y()
                        .min_w(0.0)
                        .grow(1.0)
                        .child(pill(
                            k,
                            &format!("{:.3}", hit.score),
                            theme::colors().primary,
                            theme::colors().amber_bg,
                            theme::colors().amber_border,
                        ))
                        .child(pill(
                            k,
                            hit.citation.source_type.as_str(),
                            st_color,
                            st_color.alpha(0.14),
                            st_color.alpha(0.42),
                        ))
                        .child(
                            text(hit.citation.title.clone())
                                .font(k.ty.ui_medium)
                                .color(k.c.text_base)
                                .truncate(),
                        ),
                )
                .child(
                    Button::new("Inspect Citation")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Mini)
                        .on_press(move |st: &mut CouncilApp| {
                            st.kb_inspected_hit = Some(hit_for_modal.clone());
                            st.open_modal = Some(ModalId::CitationDetail);
                        })
                        .build(k),
                ),
        )
        .child(
            text(hit.text.clone())
                .font(TextStyle {
                    size: 13.0,
                    line_height: 19.0,
                    ..k.ty.ui
                })
                .color(k.c.text_base)
                .selectable(true)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .gap(8.0)
                .child(loc_pills)
                .child(
                    text(hit.citation.source_uri.clone())
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_faint)
                        .truncate(),
                ),
        )
}

fn render_upload_and_sources_column(
    s: &CouncilApp,
    k: &Kit,
    collection: &str,
    project_id: Option<Uuid>,
) -> El {
    let drop_border = if s.kb_drop_hover {
        theme::colors().primary
    } else if s.kb_pending_file.is_some() {
        theme::colors().emerald_border
    } else {
        k.c.border_strong
    };

    let drop_label = match &s.kb_pending_file {
        Some(path) => format!(
            "Selected: {}",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
        ),
        None => "Drop PDF, Markdown, or Code here".into(),
    };

    let mut drop_zone = col()
        .key("kb-dropzone")
        .w_full()
        .px(12.0)
        .py(14.0)
        .gap(8.0)
        .center()
        .radius(6.0)
        .fill(if s.kb_drop_hover {
            theme::colors().amber_bg
        } else {
            k.c.bg_deep
        })
        .border(1.0, drop_border)
        .on_drop_hover(|st: &mut CouncilApp, over: bool, _tx: &mut Tx| {
            st.kb_drop_hover = over;
        })
        .on_drop_files(
            |st: &mut CouncilApp, files: &[std::path::PathBuf], _tx: &mut Tx| {
                st.kb_drop_hover = false;
                if let Some(first) = files.first() {
                    st.kb_pending_file = Some(first.clone());
                    st.kb_upload_error.clear();
                    st.kb_upload_success = None;
                }
            },
        )
        .child(
            text(drop_label)
                .font(mono_style(k, 11.5))
                .color(if s.kb_pending_file.is_some() {
                    theme::colors().emerald
                } else {
                    k.c.text_muted
                })
                .wrap(),
        );

    let mut file_btns = row().gap(8.0).center_y().child(
        Button::new("Choose File...")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Regular)
            .on_press_tx(|_st: &mut CouncilApp, tx: &mut Tx| {
                tx.open_file(
                    FileDialogOptions {
                        title: "Select document to ingest into Qdrant".into(),
                        ..Default::default()
                    },
                    |st: &mut CouncilApp, res, _| {
                        if let Ok(Some(path)) = res {
                            st.kb_pending_file = Some(path);
                            st.kb_upload_error.clear();
                            st.kb_upload_success = None;
                        }
                    },
                );
            })
            .build(k),
    );
    if s.kb_pending_file.is_some() {
        file_btns = file_btns.child(
            Button::new("Clear")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .on_press(|st: &mut CouncilApp| {
                    st.kb_pending_file = None;
                })
                .build(k),
        );
    }
    drop_zone = drop_zone.child(file_btns);

    let col_upload = collection.to_string();
    let mut upload_card = col()
        .key("kb-upload-card")
        .w_full()
        .padding(12.0)
        .gap(10.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            text("Ingest Document")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(drop_zone)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Title (optional)")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted),
                )
                .child(
                    TextInput::new(&s.kb_upload_title)
                        .placeholder("Defaults to filename")
                        .width(None)
                        .on_edit(|st: &mut CouncilApp| &mut st.kb_upload_title)
                        .build(k),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Source URI (optional)")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted),
                )
                .child(
                    TextInput::new(&s.kb_upload_source_uri)
                        .placeholder("https://... or repo path")
                        .width(None)
                        .on_edit(|st: &mut CouncilApp| &mut st.kb_upload_source_uri)
                        .build(k),
                ),
        );

    if !s.kb_upload_error.is_empty() {
        upload_card = upload_card.child(banner(k, &s.kb_upload_error, true));
    }
    if let Some(ok) = &s.kb_upload_success {
        upload_card = upload_card.child(banner(
            k,
            &format!(
                "Indexed '{}' ({} chunks into {})",
                ok.source_uri, ok.chunk_count, ok.collection
            ),
            false,
        ));
    }

    upload_card = upload_card.child(
        Button::new(if s.kb_uploading {
            "Indexing..."
        } else {
            "Index into Qdrant ->"
        })
        .variant(ButtonVariant::Submit)
        .control_size(ControlSize::Regular)
        .disabled(s.kb_uploading || s.kb_pending_file.is_none())
        .on_press(move |st: &mut CouncilApp| submit_upload(st, &col_upload, project_id))
        .build(k),
    );

    let mut sources_card = col()
        .key("kb-sources-card")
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
                .child(
                    text(format!("Indexed Sources ({})", s.kb_sources.len()))
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text(collection)
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_faint)
                        .truncate(),
                ),
        );

    if !s.kb_sources_error.is_empty() {
        sources_card = sources_card.child(banner(k, &s.kb_sources_error, true));
    }

    if s.kb_sources.is_empty() {
        sources_card = sources_card.child(
            text("No sources indexed in this collection yet.")
                .font(mono_style(k, 11.5))
                .color(k.c.text_muted),
        );
    } else {
        for src in &s.kb_sources {
            let active = s
                .kb_active_doc_filter
                .as_ref()
                .is_some_and(|(id, _)| *id == src.doc_id);
            let doc_id = src.doc_id;
            let title = src.title.clone();
            let col_src = collection.to_string();
            let st_col = source_type_color(src.source_type);

            sources_card = sources_card.child(
                col()
                    .key(format!("kb-src-{}", src.doc_id))
                    .role("button")
                    .focusable(true)
                    .w_full()
                    .px(9.0)
                    .py(7.0)
                    .gap(4.0)
                    .radius(4.0)
                    .fill(if active {
                        theme::colors().sky_bg
                    } else {
                        k.c.bg_deep
                    })
                    .border(
                        1.0,
                        if active {
                            theme::colors().sky_border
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
                                text(src.title.clone())
                                    .font(TextStyle {
                                        size: 12.0,
                                        weight: 500.0,
                                        ..k.ty.ui
                                    })
                                    .color(k.c.text_base)
                                    .truncate(),
                            )
                            .child(pill(
                                k,
                                &format!("{} chunks", src.chunk_count),
                                k.c.text_muted,
                                k.c.layer_01,
                                k.c.border_base,
                            )),
                    )
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .justify_between()
                            .gap(6.0)
                            .child(pill(
                                k,
                                src.source_type.as_str(),
                                st_col,
                                st_col.alpha(0.14),
                                st_col.alpha(0.40),
                            ))
                            .child(
                                text(relative_time(src.ingested_at))
                                    .font(mono_style(k, 10.0))
                                    .color(k.c.text_faint),
                            ),
                    )
                    .on_press(move |st: &mut CouncilApp| {
                        let already = st
                            .kb_active_doc_filter
                            .as_ref()
                            .is_some_and(|(id, _)| *id == doc_id);
                        st.kb_active_doc_filter = if already {
                            None
                        } else {
                            Some((doc_id, title.clone()))
                        };
                        trigger_search(st, &col_src, project_id);
                    }),
            );
        }
    }

    col()
        .key("kb-upload-col")
        .w(360.0)
        .gap(12.0)
        .child(upload_card)
        .child(sources_card)
}

/// Render the `CitationDetail` modal when open.
pub fn render_citation_modal(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) {
    let open = s.open_modal == Some(ModalId::CitationDetail) && s.kb_inspected_hit.is_some();
    if !open {
        return;
    }
    let Some(hit) = s.kb_inspected_hit.as_ref() else {
        return;
    };

    let mut meta = col()
        .w_full()
        .gap(5.0)
        .child(kv_row(k, "doc_id", &hit.citation.doc_id.to_string(), None))
        .child(kv_row(
            k,
            "chunk_idx",
            &hit.citation.chunk_index.to_string(),
            None,
        ))
        .child(kv_row(
            k,
            "score",
            &format!("{:.4}", hit.score),
            Some(theme::colors().primary),
        ))
        .child(kv_row(k, "type", hit.citation.source_type.as_str(), None))
        .child(kv_row(k, "source", &hit.citation.source_uri, None));

    if let Some(p) = hit.citation.page {
        meta = meta.child(kv_row(k, "page", &p.to_string(), None));
    }
    if let (Some(ls), Some(le)) = (hit.citation.line_start, hit.citation.line_end) {
        meta = meta.child(kv_row(k, "lines", &format!("{ls}..{le}"), None));
    }
    if let Some(sec) = &hit.citation.section {
        meta = meta.child(kv_row(k, "section", sec, None));
    }
    if let Some([x0, y0, x1, y1]) = hit.citation.bbox {
        meta = meta.child(kv_row(
            k,
            "bbox",
            &format!("[{x0:.2}, {y0:.2}, {x1:.2}, {y1:.2}]"),
            None,
        ));
    }

    let modal_content = col()
        .w_full()
        .padding(14.0)
        .gap(12.0)
        .child(meta)
        .child(Divider::horizontal().build(k))
        .child(
            col()
                .w_full()
                .padding(10.0)
                .radius(4.0)
                .fill(k.c.bg_deep)
                .border(1.0, k.c.border_base)
                .child(
                    text(hit.text.clone())
                        .font(mono_style(k, 12.0))
                        .color(k.c.text_base)
                        .selectable(true)
                        .wrap(),
                ),
        );

    Dialog::new(
        "kb-citation-dialog",
        format!("Citation · {}", hit.citation.title),
    )
    .description(format!(
        "Ingested by {} · chunk #{}",
        hit.ingested_by, hit.citation.chunk_index
    ))
    .width(600.0)
    .open(true)
    .on_close(|st: &mut CouncilApp| {
        if st.open_modal == Some(ModalId::CitationDetail) {
            st.open_modal = None;
        }
    })
    .child(scrollable_pane(
        k,
        "citation-modal-scroll",
        false,
        modal_content,
    ))
    .build(k, layer);
}

fn trigger_search(st: &mut CouncilApp, collection: &str, _project_id: Option<Uuid>) {
    let q = st.kb_query.text.trim().to_string();
    st.kb_has_searched = true;

    if st.stream_source == StreamSource::Orchestrator && !st.company_demo_mode {
        st.kb_searching = true;
        st.kb_search_error.clear();
        st.send_cmd(BackendCommand::SearchKnowledge(SearchKnowledgeRequest {
            collection: collection.to_string(),
            query: if q.is_empty() { "*".into() } else { q },
            limit: Some(12),
            source_type: st.kb_source_type_filter.map(|t| t.as_str().to_string()),
            doc_id: st.kb_active_doc_filter.as_ref().map(|(id, _)| *id),
            ingested_by: None,
        }));
    } else {
        let q_low = q.to_ascii_lowercase();
        let st_filter = st.kb_source_type_filter;
        let doc_filter = st.kb_active_doc_filter.as_ref().map(|(id, _)| *id);
        st.kb_hits = st
            .demo_hits
            .iter()
            .filter(|h| {
                if let Some(t) = st_filter {
                    if h.citation.source_type != t {
                        return false;
                    }
                }
                if let Some(did) = doc_filter {
                    if h.citation.doc_id != did {
                        return false;
                    }
                }
                if !q_low.is_empty() {
                    let in_text = h.text.to_ascii_lowercase().contains(&q_low);
                    let in_title = h.citation.title.to_ascii_lowercase().contains(&q_low);
                    return in_text || in_title;
                }
                true
            })
            .cloned()
            .collect();
    }
}

fn refresh_filtered_sources_and_hits(
    st: &mut CouncilApp,
    collection: &str,
    project_id: Option<Uuid>,
) {
    if st.stream_source == StreamSource::Orchestrator && !st.company_demo_mode {
        st.kb_loading_sources = true;
        st.send_cmd(BackendCommand::LoadKnowledgeSources {
            collection: collection.to_string(),
            source_type: st.kb_source_type_filter.map(|t| t.as_str().to_string()),
        });
    } else {
        st.kb_sources = st
            .demo_sources
            .iter()
            .filter(|src| {
                st.kb_source_type_filter
                    .is_none_or(|t| src.source_type == t)
            })
            .cloned()
            .collect();
    }
    trigger_search(st, collection, project_id);
}

fn submit_upload(st: &mut CouncilApp, collection: &str, project_id: Option<Uuid>) {
    let Some(path) = st.kb_pending_file.clone() else {
        st.kb_upload_error = "Choose or drop a file first.".into();
        return;
    };
    let title = {
        let trimmed = st.kb_upload_title.text.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let source_uri = {
        let trimmed = st.kb_upload_source_uri.text.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    st.kb_upload_error.clear();
    st.kb_upload_success = None;

    if st.stream_source == StreamSource::Orchestrator && !st.company_demo_mode {
        st.kb_uploading = true;
        st.send_cmd(BackendCommand::UploadDocument {
            project_id,
            collection: collection.to_string(),
            path,
            title,
            source_uri,
        });
    } else {
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("uploaded-doc")
            .to_string();
        let doc_title = title.unwrap_or_else(|| fname.clone());
        let doc_id = Uuid::new_v4();
        let source_type = match path.extension().and_then(|e| e.to_str()) {
            Some("pdf") => SourceType::Pdf,
            Some("md") | Some("markdown") => SourceType::Markdown,
            _ => SourceType::Code,
        };
        let uri = source_uri.unwrap_or_else(|| format!("upload://{fname}"));
        let summary = SourceSummary {
            doc_id,
            title: doc_title.clone(),
            source_uri: uri.clone(),
            source_type,
            chunk_count: 5,
            ingested_by: "user".into(),
            ingested_at: chrono::Utc::now(),
        };
        st.demo_sources.insert(0, summary.clone());
        st.kb_sources.insert(0, summary);
        st.kb_upload_success = Some(IngestResult {
            doc_id,
            collection: collection.to_string(),
            source_uri: uri,
            chunk_count: 5,
            skipped_unchanged: false,
        });
        st.kb_pending_file = None;
        st.kb_upload_title.clear();
        st.kb_upload_source_uri.clear();
    }
}

fn source_type_color(st: SourceType) -> rune::Color {
    match st {
        SourceType::Web => theme::colors().sky,
        SourceType::Pdf => theme::colors().rose,
        SourceType::Markdown => theme::colors().teal,
        SourceType::Code => theme::colors().violet,
        SourceType::Artifact => theme::colors().primary,
    }
}

#[allow(dead_code)]
fn _keep_uuid_short(_id: Uuid) -> String {
    short_id(_id)
}

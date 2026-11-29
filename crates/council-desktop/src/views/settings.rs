//! Settings screen (`NavTab::Settings`): live hot-swap of agent providers/models,
//! built-in subscription & API providers, custom profiles (`providers.toml`), and form editor.

use std::collections::BTreeMap;

use council_core::{ProviderEntry, ProviderKind};
use council_orchestrator::api::{SwapProviderRequest, UpsertProviderRequest};
use rune::{El, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Divider, Kit, Select, SelectAppearance, TextInput,
};

use crate::state::{
    AgentRowInfo, BUILT_IN_PROVIDERS, BackendCommand, CouncilApp, SelectId, StreamSource,
    default_model_for_provider, is_cli_kind, models_for_kind, models_for_provider,
    provider_kind_options,
};
use crate::theme;
use crate::views::{banner, mono_style, pill, scrollable_pane};

/// Render the Settings & Provider Hot-Swap screen.
pub fn view(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) -> El {
    let custom_providers = s
        .providers_view
        .as_ref()
        .map(|pv| &pv.providers)
        .cloned()
        .unwrap_or_default();

    let mut all_provider_names: Vec<String> = BUILT_IN_PROVIDERS
        .iter()
        .map(|b| b.name.to_string())
        .collect();
    for name in custom_providers.keys() {
        if !all_provider_names.contains(name) {
            all_provider_names.push(name.clone());
        }
    }

    let path_str = s
        .providers_view
        .as_ref()
        .map(|pv| pv.path.as_str())
        .unwrap_or("~/.config/council/providers.toml");

    let header = row()
        .key("settings-header")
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
                    text("Providers & Agent Models")
                        .font(TextStyle {
                            size: 18.0,
                            weight: 600.0,
                            line_height: 24.0,
                            ..k.ty.ui
                        })
                        .color(k.c.text_base),
                )
                .child(
                    text(
                        "Hot-swap active LLM backends and manage custom OpenAI-compatible profiles",
                    )
                    .font(mono_style(k, 11.5))
                    .color(k.c.text_muted),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(pill(
                    k,
                    path_str,
                    k.c.text_muted,
                    k.c.layer_01,
                    k.c.border_base,
                ))
                .child(
                    Button::new("Refresh")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .on_press(|st: &mut CouncilApp| {
                            if st.stream_source == StreamSource::Orchestrator {
                                st.send_cmd(BackendCommand::LoadProviders);
                            }
                        })
                        .build(k),
                ),
        );

    let mut inner = col()
        .key("settings-centered-col")
        .w_full()
        .max_w(920.0)
        .gap(16.0);

    if !s.settings_load_error.is_empty() {
        inner = inner.child(banner(k, &s.settings_load_error, true));
    }
    if !s.swap_error.is_empty() {
        inner = inner.child(banner(k, &s.swap_error, true));
    }
    if !s.swap_notice.is_empty() {
        inner = inner.child(banner(k, &s.swap_notice, false));
    }

    inner = inner
        .child(render_bulk_swap_card(
            s,
            k,
            layer,
            &all_provider_names,
            &custom_providers,
        ))
        .child(render_agent_rows_card(
            s,
            k,
            layer,
            &all_provider_names,
            &custom_providers,
        ))
        .child(render_builtin_providers_card(k))
        .child(render_custom_providers_card(s, k, &custom_providers))
        .child(render_add_provider_form(s, k, layer));

    let body = col()
        .key("settings-scroll-body")
        .w_full()
        .padding(20.0)
        .items_center()
        .child(inner);

    col()
        .key("settings-screen")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(Divider::horizontal().build(k))
        .child(scrollable_pane(k, "settings-scroll", false, body))
}

fn render_bulk_swap_card(
    s: &CouncilApp,
    k: &Kit,
    layer: &mut Vec<El>,
    all_providers: &[String],
    customs: &BTreeMap<String, ProviderEntry>,
) -> El {
    let presets = models_for_provider(&s.bulk_provider, customs);
    let customs_for_prov = customs.clone();
    let prov_sel = Select::new("bulk-provider-sel", all_providers)
        .label("Bulk Provider")
        .current(Some(&s.bulk_provider))
        .width(200.0)
        .appearance(SelectAppearance::Field)
        .open(s.open_select == Some(SelectId::BulkProvider))
        .on_toggle(|st: &mut CouncilApp| {
            st.open_select = if st.open_select == Some(SelectId::BulkProvider) {
                None
            } else {
                Some(SelectId::BulkProvider)
            };
        })
        .on_close(|st: &mut CouncilApp| {
            if st.open_select == Some(SelectId::BulkProvider) {
                st.open_select = None;
            }
        })
        .on_choose(move |st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
            st.bulk_provider = chosen.to_string();
            let def = default_model_for_provider(chosen, &customs_for_prov);
            st.bulk_model.replace_text(&def);
            st.open_select = None;
        })
        .build(k, layer);

    let current_preset = presets
        .iter()
        .find(|m| m.as_str() == s.bulk_model.text.trim())
        .map(String::as_str);
    let model_sel = Select::new("bulk-model-sel", &presets)
        .label("Bulk Model")
        .placeholder("Preset...")
        .current(current_preset)
        .width(190.0)
        .appearance(SelectAppearance::Field)
        .open(s.open_select == Some(SelectId::BulkModel))
        .on_toggle(|st: &mut CouncilApp| {
            st.open_select = if st.open_select == Some(SelectId::BulkModel) {
                None
            } else {
                Some(SelectId::BulkModel)
            };
        })
        .on_close(|st: &mut CouncilApp| {
            if st.open_select == Some(SelectId::BulkModel) {
                st.open_select = None;
            }
        })
        .on_choose(|st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
            st.bulk_model.replace_text(chosen);
            st.open_select = None;
        })
        .build(k, layer);

    col()
        .key("bulk-swap-card")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            text("Swap All Agents at Once")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .flex_wrap()
                .child(prov_sel)
                .child(model_sel)
                .child(
                    el().grow(1.0).min_w(160.0).child(
                        TextInput::new(&s.bulk_model)
                            .placeholder("Custom model name...")
                            .width(None)
                            .on_edit(|st: &mut CouncilApp| &mut st.bulk_model)
                            .build(k),
                    ),
                )
                .child(
                    Button::new(if s.swapping_all {
                        "Applying..."
                    } else {
                        "Apply to All Agents"
                    })
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Regular)
                    .disabled(s.swapping_all)
                    .on_press(|st: &mut CouncilApp| apply_bulk_swap(st))
                    .build(k),
                ),
        )
}

fn render_agent_rows_card(
    s: &CouncilApp,
    k: &Kit,
    layer: &mut Vec<El>,
    all_providers: &[String],
    customs: &BTreeMap<String, ProviderEntry>,
) -> El {
    let mut card = col()
        .key("agent-assignments-card")
        .w_full()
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
                .child(
                    text(format!("Agent Roster ({})", s.settings_agents.len()))
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text("Changes take effect on the next LLM turn")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_faint),
                ),
        );

    if s.settings_agents.is_empty() {
        card = card.child(
            text("No agent DTOs loaded yet.")
                .font(mono_style(k, 12.0))
                .color(k.c.text_muted),
        );
        return card;
    }

    for agent in &s.settings_agents {
        let name = agent.name.clone();
        let draft_prov = s
            .agent_draft_providers
            .get(&name)
            .cloned()
            .unwrap_or_else(|| agent.provider.clone());
        let presets = models_for_provider(&draft_prov, customs);

        let prov_open_id = SelectId::AgentProvider(name.clone());
        let prov_close_id = SelectId::AgentProvider(name.clone());
        let name_for_prov = name.clone();
        let customs_for_prov = customs.clone();
        let prov_sel = Select::new(format!("agent-prov-{name}"), all_providers)
            .label(format!("{name} Provider"))
            .current(Some(&draft_prov))
            .width(155.0)
            .appearance(SelectAppearance::Field)
            .open(s.open_select.as_ref() == Some(&prov_open_id))
            .on_toggle(move |st: &mut CouncilApp| {
                st.open_select = if st.open_select.as_ref() == Some(&prov_open_id) {
                    None
                } else {
                    Some(prov_open_id.clone())
                };
            })
            .on_close(move |st: &mut CouncilApp| {
                if st.open_select.as_ref() == Some(&prov_close_id) {
                    st.open_select = None;
                }
            })
            .on_choose(move |st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
                st.agent_draft_providers
                    .insert(name_for_prov.clone(), chosen.to_string());
                let def = default_model_for_provider(chosen, &customs_for_prov);
                st.agent_draft_models
                    .entry(name_for_prov.clone())
                    .or_insert_with(|| TextEdit::new(&def))
                    .replace_text(&def);
                st.open_select = None;
            })
            .build(k, layer);

        let fallback_edit = TextEdit::new(&agent.model);
        let model_edit = s.agent_draft_models.get(&name).unwrap_or(&fallback_edit);
        let current_preset = presets
            .iter()
            .find(|m| m.as_str() == model_edit.text.trim())
            .map(String::as_str);

        let mod_open_id = SelectId::AgentModel(name.clone());
        let mod_close_id = SelectId::AgentModel(name.clone());
        let name_for_mod_choose = name.clone();
        let model_sel = Select::new(format!("agent-mod-{name}"), &presets)
            .label(format!("{name} Model"))
            .placeholder("Preset...")
            .current(current_preset)
            .width(165.0)
            .appearance(SelectAppearance::Field)
            .open(s.open_select.as_ref() == Some(&mod_open_id))
            .on_toggle(move |st: &mut CouncilApp| {
                st.open_select = if st.open_select.as_ref() == Some(&mod_open_id) {
                    None
                } else {
                    Some(mod_open_id.clone())
                };
            })
            .on_close(move |st: &mut CouncilApp| {
                if st.open_select.as_ref() == Some(&mod_close_id) {
                    st.open_select = None;
                }
            })
            .on_choose(move |st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
                st.agent_draft_models
                    .entry(name_for_mod_choose.clone())
                    .or_insert_with(|| TextEdit::new(chosen))
                    .replace_text(chosen);
                st.open_select = None;
            })
            .build(k, layer);

        let name_for_edit = name.clone();
        let initial_model_for_entry = agent.model.clone();
        let model_input = TextInput::new(model_edit)
            .placeholder("model id...")
            .width(None)
            .on_edit(move |st: &mut CouncilApp| {
                let fallback = initial_model_for_entry.clone();
                st.agent_draft_models
                    .entry(name_for_edit.clone())
                    .or_insert_with(|| TextEdit::new(&fallback))
            })
            .build(k);

        let swapping = s.swapping_agents.contains(&name);
        let name_for_swap = name.clone();
        let mut left_info = row().w(210.0).gap(8.0).center_y().child(
            col()
                .min_w(0.0)
                .grow(1.0)
                .gap(2.0)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(agent.name.clone())
                                .font(TextStyle {
                                    size: 12.5,
                                    weight: 600.0,
                                    ..k.ty.mono
                                })
                                .color(theme::accent_of(Some(&agent.name))),
                        )
                        .children(agent.sandbox_enabled.then(|| {
                            pill(
                                k,
                                "sbx",
                                theme::colors().emerald,
                                theme::colors().emerald_bg,
                                theme::colors().emerald_border,
                            )
                        })),
                )
                .child(
                    text(format!("{} · {}", agent.provider, agent.model))
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted)
                        .truncate(),
                ),
        );
        let _ = &mut left_info;

        card = card.child(
            row()
                .key(format!("agent-row-{}", agent.name))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(5.0)
                .fill(k.c.bg_deep)
                .border(1.0, k.c.border_base)
                .child(left_info)
                .child(prov_sel)
                .child(model_sel)
                .child(el().grow(1.0).min_w(110.0).child(model_input))
                .child(
                    Button::new(if swapping { "..." } else { "Swap" })
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .disabled(swapping)
                        .on_press(move |st: &mut CouncilApp| apply_agent_swap(st, &name_for_swap))
                        .build(k),
                ),
        );
    }

    card
}

fn render_builtin_providers_card(k: &Kit) -> El {
    let mut card = col()
        .key("builtin-providers-card")
        .w_full()
        .padding(14.0)
        .gap(8.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            text("Built-in Providers")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        );

    for b in BUILT_IN_PROVIDERS {
        card = card.child(
            row()
                .key(format!("builtin-{}", b.name))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(10.0)
                .center_y()
                .justify_between()
                .radius(4.0)
                .fill(k.c.bg_deep)
                .border(1.0, k.c.border_base)
                .child(
                    col()
                        .gap(2.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            row()
                                .gap(8.0)
                                .center_y()
                                .child(
                                    text(b.name)
                                        .font(mono_style(k, 12.0))
                                        .color(theme::colors().primary),
                                )
                                .child(pill(
                                    k,
                                    if b.subscription {
                                        "subscription CLI"
                                    } else {
                                        "API key"
                                    },
                                    if b.subscription {
                                        theme::colors().emerald
                                    } else {
                                        theme::colors().sky
                                    },
                                    if b.subscription {
                                        theme::colors().emerald_bg
                                    } else {
                                        theme::colors().sky_bg
                                    },
                                    if b.subscription {
                                        theme::colors().emerald_border
                                    } else {
                                        theme::colors().sky_border
                                    },
                                )),
                        )
                        .child(
                            text(b.label)
                                .font(k.ty.text_xsmall)
                                .color(k.c.text_muted)
                                .wrap(),
                        ),
                )
                .child(
                    text(format!(
                        "{} · default: {}",
                        b.default_base_url, b.default_model
                    ))
                    .font(mono_style(k, 10.5))
                    .color(k.c.text_faint),
                ),
        );
    }

    card
}

fn render_custom_providers_card(
    s: &CouncilApp,
    k: &Kit,
    customs: &BTreeMap<String, ProviderEntry>,
) -> El {
    let mut card = col()
        .key("custom-providers-card")
        .w_full()
        .padding(14.0)
        .gap(8.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            text(format!("Custom Provider Profiles ({})", customs.len()))
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        );

    if customs.is_empty() {
        card = card.child(
            text("No custom profiles in providers.toml yet. Add OpenRouter, Ollama, vLLM, or Azure endpoints below.")
                .font(mono_style(k, 11.5))
                .color(k.c.text_muted)
                .wrap(),
        );
        return card;
    }

    for (name, entry) in customs {
        let expanded = s.expanded_env_providers.contains(name);
        let name_env = name.clone();
        let name_del = name.clone();
        let upper = name.to_ascii_uppercase().replace('-', "_");
        let env_snippet = format!(
            "COUNCIL_PROVIDER_{upper}_KIND={:?}\nCOUNCIL_PROVIDER_{upper}_BASE_URL={}\nCOUNCIL_PROVIDER_{upper}_MODEL={}",
            entry.kind, entry.base_url, entry.default_model
        );

        let mut item = col()
            .key(format!("custom-prov-{name}"))
            .w_full()
            .padding(10.0)
            .gap(6.0)
            .radius(5.0)
            .fill(k.c.bg_deep)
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
                            .child(
                                text(name.clone())
                                    .font(mono_style(k, 12.5))
                                    .color(theme::colors().primary),
                            )
                            .child(pill(
                                k,
                                &format!("{:?}", entry.kind),
                                theme::colors().violet,
                                theme::colors().violet_bg,
                                theme::colors().violet_border,
                            ))
                            .child(
                                text(format!("{} · {}", entry.base_url, entry.default_model))
                                    .font(mono_style(k, 11.0))
                                    .color(k.c.text_muted)
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(
                                Button::new(if expanded {
                                    "hide env"
                                } else {
                                    "env-var equivalent"
                                })
                                .variant(ButtonVariant::GhostMuted)
                                .control_size(ControlSize::Mini)
                                .on_press(move |st: &mut CouncilApp| {
                                    if !st.expanded_env_providers.remove(&name_env) {
                                        st.expanded_env_providers.insert(name_env.clone());
                                    }
                                })
                                .build(k),
                            )
                            .child(
                                Button::new("remove")
                                    .variant(ButtonVariant::Danger)
                                    .control_size(ControlSize::Mini)
                                    .disabled(s.settings_saving)
                                    .on_press(move |st: &mut CouncilApp| {
                                        if st.stream_source == StreamSource::Orchestrator {
                                            st.settings_saving = true;
                                            st.send_cmd(BackendCommand::DeleteProvider {
                                                name: name_del.clone(),
                                            });
                                        } else if let Some(pv) = st.providers_view.as_mut() {
                                            pv.providers.remove(&name_del);
                                        }
                                    })
                                    .build(k),
                            ),
                    ),
            );

        if expanded {
            item = item.child(
                col()
                    .w_full()
                    .padding(8.0)
                    .radius(4.0)
                    .fill(k.c.bg_base)
                    .border(1.0, k.c.border_base)
                    .child(
                        text(env_snippet)
                            .font(mono_style(k, 10.5))
                            .color(k.c.text_muted)
                            .selectable(true)
                            .wrap(),
                    ),
            );
        }

        card = card.child(item);
    }

    card
}

fn render_add_provider_form(s: &CouncilApp, k: &Kit, layer: &mut Vec<El>) -> El {
    let kind_opts_pairs = provider_kind_options();
    let kind_labels: Vec<String> = kind_opts_pairs
        .iter()
        .map(|(l, _)| (*l).to_string())
        .collect();
    let current_kind_label = kind_opts_pairs
        .iter()
        .find(|(_, kind)| *kind == s.form_kind)
        .map(|(l, _)| (*l).to_string());

    let kind_sel = Select::new("add-prov-kind-sel", &kind_labels)
        .label("Provider Kind")
        .current(current_kind_label.as_deref())
        .width(290.0)
        .appearance(SelectAppearance::Field)
        .open(s.open_select == Some(SelectId::FormKind))
        .on_toggle(|st: &mut CouncilApp| {
            st.open_select = if st.open_select == Some(SelectId::FormKind) {
                None
            } else {
                Some(SelectId::FormKind)
            };
        })
        .on_close(|st: &mut CouncilApp| {
            if st.open_select == Some(SelectId::FormKind) {
                st.open_select = None;
            }
        })
        .on_choose(|st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
            if let Some((_, kind)) = provider_kind_options()
                .into_iter()
                .find(|(lbl, _)| *lbl == chosen)
            {
                st.form_kind = kind;
                let (url, model) = defaults_for_kind(kind);
                st.form_base_url.replace_text(url);
                st.form_model.replace_text(model);
            }
            st.open_select = None;
        })
        .build(k, layer);

    let model_presets = models_for_kind(s.form_kind);
    let current_preset = model_presets
        .iter()
        .find(|m| m.as_str() == s.form_model.text.trim())
        .map(String::as_str);

    let form_model_sel = Select::new("add-prov-model-sel", &model_presets)
        .label("Default Model Preset")
        .placeholder("Preset...")
        .current(current_preset)
        .width(200.0)
        .appearance(SelectAppearance::Field)
        .open(s.open_select == Some(SelectId::FormModel))
        .on_toggle(|st: &mut CouncilApp| {
            st.open_select = if st.open_select == Some(SelectId::FormModel) {
                None
            } else {
                Some(SelectId::FormModel)
            };
        })
        .on_close(|st: &mut CouncilApp| {
            if st.open_select == Some(SelectId::FormModel) {
                st.open_select = None;
            }
        })
        .on_choose(|st: &mut CouncilApp, chosen: &str, _tx: &mut Tx| {
            st.form_model.replace_text(chosen);
            st.open_select = None;
        })
        .build(k, layer);

    let mut form = col()
        .key("add-provider-card")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_base)
        .child(
            text("Add Custom Provider Profile")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_start()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text("Profile Name")
                                .font(mono_style(k, 10.5))
                                .color(k.c.text_muted),
                        )
                        .child(
                            TextInput::new(&s.form_name)
                                .placeholder("e.g. openrouter, local-llama")
                                .width(None)
                                .on_edit(|st: &mut CouncilApp| &mut st.form_name)
                                .build(k),
                        ),
                )
                .child(
                    col()
                        .gap(4.0)
                        .child(text("Kind").font(mono_style(k, 10.5)).color(k.c.text_muted))
                        .child(kind_sel),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text(if is_cli_kind(s.form_kind) {
                        "CLI Binary"
                    } else {
                        "Base URL"
                    })
                    .font(mono_style(k, 10.5))
                    .color(k.c.text_muted),
                )
                .child(
                    TextInput::new(&s.form_base_url)
                        .placeholder(if is_cli_kind(s.form_kind) {
                            "claude or codex"
                        } else {
                            "https://openrouter.ai/api/v1"
                        })
                        .width(None)
                        .on_edit(|st: &mut CouncilApp| &mut st.form_base_url)
                        .build(k),
                ),
        );

    if !is_cli_kind(s.form_kind) {
        form = form.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("API Key (stored locally in providers.toml)")
                        .font(mono_style(k, 10.5))
                        .color(k.c.text_muted),
                )
                .child(
                    TextInput::new(&s.form_api_key)
                        .placeholder("sk-...")
                        .secure()
                        .width(None)
                        .on_edit(|st: &mut CouncilApp| &mut st.form_api_key)
                        .build(k),
                ),
        );
    }

    form = form.child(
        col()
            .w_full()
            .gap(4.0)
            .child(
                text("Default Model")
                    .font(mono_style(k, 10.5))
                    .color(k.c.text_muted),
            )
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(form_model_sel)
                    .child(
                        el().grow(1.0).min_w(0.0).child(
                            TextInput::new(&s.form_model)
                                .placeholder("model id")
                                .width(None)
                                .on_edit(|st: &mut CouncilApp| &mut st.form_model)
                                .build(k),
                        ),
                    ),
            ),
    );

    if !s.form_error.is_empty() {
        form = form.child(banner(k, &s.form_error, true));
    }

    form.child(
        row().w_full().justify_end().child(
            Button::new(if s.settings_saving {
                "Saving..."
            } else {
                "Add provider"
            })
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Regular)
            .disabled(s.settings_saving)
            .on_press(|st: &mut CouncilApp| submit_upsert_provider(st))
            .build(k),
        ),
    )
}

fn defaults_for_kind(kind: ProviderKind) -> (&'static str, &'static str) {
    match kind {
        ProviderKind::ClaudeCli => ("claude", "claude-sonnet-5-5"),
        ProviderKind::CodexCli => ("codex", "gpt-5.5"),
        ProviderKind::OpenAiChat | ProviderKind::OpenAiResponses => {
            ("https://api.openai.com/v1", "gpt-5.5")
        }
        ProviderKind::AnthropicMessages => ("https://api.anthropic.com/v1", "claude-sonnet-5-5"),
        ProviderKind::Custom => ("http://localhost:11434/v1", "llama3.2"),
    }
}

fn apply_bulk_swap(st: &mut CouncilApp) {
    let provider = st.bulk_provider.trim().to_string();
    let model = st.bulk_model.text.trim().to_string();
    st.swap_error.clear();
    st.swap_notice.clear();
    if provider.is_empty() || model.is_empty() {
        st.swap_error = "Select both a provider and a model for bulk swap.".into();
        return;
    }

    if st.stream_source == StreamSource::Orchestrator {
        st.swapping_all = true;
        st.send_cmd(BackendCommand::SwapProvider(SwapProviderRequest {
            agent: "*".into(),
            provider,
            model: Some(model),
            reason: Some("desktop bulk swap".into()),
        }));
    } else {
        for a in &mut st.settings_agents {
            a.provider = provider.clone();
            a.model = model.clone();
            st.agent_draft_providers
                .insert(a.name.clone(), provider.clone());
            st.agent_draft_models
                .entry(a.name.clone())
                .or_insert_with(|| TextEdit::new(&model))
                .replace_text(&model);
        }
        st.loaded_agents = st
            .settings_agents
            .iter()
            .map(AgentRowInfo::from_dto)
            .collect();
        st.swap_notice = format!("Demo swap applied {provider}/{model} to all agents.");
    }
}

fn apply_agent_swap(st: &mut CouncilApp, agent_name: &str) {
    let provider = st
        .agent_draft_providers
        .get(agent_name)
        .cloned()
        .unwrap_or_else(|| "openai".into());
    let model = st
        .agent_draft_models
        .get(agent_name)
        .map(|ed| ed.text.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "gpt-5.5".into());

    st.swap_error.clear();
    st.swap_notice.clear();

    if st.stream_source == StreamSource::Orchestrator {
        st.swapping_agents.insert(agent_name.to_string());
        st.send_cmd(BackendCommand::SwapProvider(SwapProviderRequest {
            agent: agent_name.to_string(),
            provider,
            model: Some(model),
            reason: Some("desktop agent swap".into()),
        }));
    } else {
        if let Some(a) = st.settings_agents.iter_mut().find(|a| a.name == agent_name) {
            a.provider = provider.clone();
            a.model = model.clone();
        }
        st.loaded_agents = st
            .settings_agents
            .iter()
            .map(AgentRowInfo::from_dto)
            .collect();
        st.swap_notice = format!("Demo swap updated {agent_name} to {provider}/{model}.");
    }
}

fn submit_upsert_provider(st: &mut CouncilApp) {
    let name = st.form_name.text.trim().to_string();
    let base_url = st.form_base_url.text.trim().to_string();
    let model = st.form_model.text.trim().to_string();
    let api_key = if is_cli_kind(st.form_kind) {
        String::new()
    } else {
        st.form_api_key.text.trim().to_string()
    };

    if name.is_empty() {
        st.form_error = "Profile name is required.".into();
        return;
    }
    if base_url.is_empty() {
        st.form_error = "Base URL or CLI binary is required.".into();
        return;
    }
    if model.is_empty() {
        st.form_error = "Default model is required.".into();
        return;
    }
    st.form_error.clear();

    if st.stream_source == StreamSource::Orchestrator {
        st.settings_saving = true;
        st.send_cmd(BackendCommand::UpsertProvider(UpsertProviderRequest {
            name,
            kind: st.form_kind,
            base_url,
            api_key,
            default_model: model,
        }));
    } else {
        let entry = ProviderEntry {
            kind: st.form_kind,
            base_url,
            api_key,
            default_model: model,
        };
        if let Some(pv) = st.providers_view.as_mut() {
            pv.providers.insert(name, entry);
        }
        st.form_name.clear();
        st.form_api_key.clear();
    }
}

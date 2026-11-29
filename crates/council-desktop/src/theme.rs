//! Council visual design tokens, per-agent OKLCH accents, and RuneKit theme builder.

use std::sync::OnceLock;

use rune::{Color, oklch, oklcha};
use rune_kit::Kit;

/// Cached OKLCH semantic palette for Council's dark slate + warm amber visual identity.
#[derive(Clone, Copy, Debug)]
pub struct CouncilColors {
    pub primary: Color,
    pub primary_fg: Color,
    pub bg_deep: Color,
    pub bg_base: Color,
    pub card_bg: Color,
    pub muted_bg: Color,
    pub fg_base: Color,
    pub fg_muted: Color,
    pub fg_faint: Color,
    pub border: Color,
    pub emerald: Color,
    pub emerald_bg: Color,
    pub emerald_border: Color,
    pub rose: Color,
    pub rose_bg: Color,
    pub rose_border: Color,
    pub sky: Color,
    pub sky_bg: Color,
    pub sky_border: Color,
    pub amber: Color,
    pub amber_bg: Color,
    pub amber_border: Color,
    pub violet: Color,
    pub violet_bg: Color,
    pub violet_border: Color,
    pub teal: Color,
    pub teal_bg: Color,
    pub fuchsia: Color,
    pub fuchsia_bg: Color,
    pub indigo: Color,
    pub indigo_bg: Color,
    pub fallback: Color,
}

/// Cached Council semantic palette.
pub fn colors() -> &'static CouncilColors {
    static COLORS: OnceLock<CouncilColors> = OnceLock::new();
    COLORS.get_or_init(|| CouncilColors {
        primary: oklch(0.82, 0.16, 88.0),
        primary_fg: oklch(0.18, 0.02, 80.0),
        bg_deep: oklch(0.13, 0.008, 260.0),
        bg_base: oklch(0.16, 0.008, 260.0),
        card_bg: oklch(0.21, 0.01, 260.0),
        muted_bg: oklch(0.26, 0.012, 260.0),
        fg_base: oklch(0.93, 0.008, 255.0),
        fg_muted: oklch(0.66, 0.015, 258.0),
        fg_faint: oklch(0.50, 0.012, 258.0),
        border: oklch(0.29, 0.012, 260.0),
        emerald: oklch(0.76, 0.15, 150.0),
        emerald_bg: oklcha(0.32, 0.08, 155.0, 0.35),
        emerald_border: oklcha(0.68, 0.15, 150.0, 0.45),
        rose: oklch(0.74, 0.17, 15.0),
        rose_bg: oklcha(0.32, 0.10, 20.0, 0.35),
        rose_border: oklcha(0.66, 0.17, 20.0, 0.50),
        sky: oklch(0.78, 0.14, 225.0),
        sky_bg: oklcha(0.32, 0.08, 225.0, 0.35),
        sky_border: oklcha(0.70, 0.14, 225.0, 0.45),
        amber: oklch(0.82, 0.16, 88.0),
        amber_bg: oklcha(0.34, 0.08, 88.0, 0.30),
        amber_border: oklcha(0.78, 0.16, 88.0, 0.50),
        violet: oklch(0.78, 0.15, 295.0),
        violet_bg: oklcha(0.32, 0.08, 295.0, 0.30),
        violet_border: oklcha(0.70, 0.15, 295.0, 0.45),
        teal: oklch(0.77, 0.14, 175.0),
        teal_bg: oklcha(0.32, 0.08, 175.0, 0.30),
        fuchsia: oklch(0.76, 0.17, 325.0),
        fuchsia_bg: oklcha(0.32, 0.08, 325.0, 0.30),
        indigo: oklch(0.74, 0.15, 265.0),
        indigo_bg: oklcha(0.32, 0.08, 265.0, 0.30),
        fallback: oklch(0.66, 0.015, 258.0),
    })
}

/// Per-agent OKLCH accent matching Council's agent role tokens.
pub fn accent_of(agent: Option<&str>) -> Color {
    let Some(name) = agent else {
        return colors().fallback;
    };
    match name.trim().to_ascii_lowercase().as_str() {
        "planner" => oklch(0.84, 0.15, 88.0),
        "designer" => oklch(0.78, 0.14, 195.0),
        "implementer" => oklch(0.78, 0.16, 145.0),
        "market_researcher" => oklch(0.77, 0.14, 175.0),
        "prd_planner" => oklch(0.82, 0.15, 72.0),
        "architect" => oklch(0.78, 0.15, 225.0),
        "backend_dev" => oklch(0.76, 0.15, 150.0),
        "frontend_dev" => oklch(0.78, 0.15, 295.0),
        "integrator" => oklch(0.80, 0.15, 48.0),
        "qa_runner" => oklch(0.74, 0.17, 15.0),
        _ => colors().fallback,
    }
}

/// Friendly one-line role summary for an agent.
pub fn role_for_agent(name: &str, provider: &str, model: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "planner" => "Goal -> structured plan".into(),
        "designer" => "Plan -> detailed spec (data models, API, UI/UX)".into(),
        "implementer" => "Spec -> working code".into(),
        "market_researcher" => "Web search + Qdrant RAG synthesis".into(),
        "prd_planner" => "Product requirements & stories".into(),
        "architect" => "Repo layout + API contract".into(),
        "backend_dev" => "Backend services (-be worktree)".into(),
        "frontend_dev" => "Frontend UI (-fe worktree)".into(),
        "integrator" => "Merge worktrees + smoke build".into(),
        "qa_runner" => "Build, lint & test verification".into(),
        _ => format!("{provider}/{model}"),
    }
}

/// Title-case helper for agent rail headers.
pub fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// Cached `rune_kit::Kit` tuned to Council's slate + warm amber design tokens.
pub fn council_kit(dark: bool) -> &'static Kit {
    static KITS: [[OnceLock<Kit>; 2]; 2] = [const { [const { OnceLock::new() }; 2] }; 2];
    let srgb = rune::theme::blends_srgb();
    KITS[dark as usize][srgb as usize].get_or_init(|| {
        let mut kit = rune_theme_opencode::kit(dark).clone();
        let pal = colors();
        if dark {
            kit.c.page = pal.bg_base;
            kit.c.bg_base = pal.bg_base;
            kit.c.bg_deep = pal.bg_deep;
            kit.c.layer_01 = pal.card_bg;
            kit.c.layer_02 = oklch(0.24, 0.011, 260.0);
            kit.c.layer_03 = pal.muted_bg;
            kit.c.layer_04 = oklch(0.31, 0.013, 260.0);
            kit.c.bg_accent = pal.primary;
            kit.c.bg_contrast = pal.primary;
            kit.c.bg_icon_button_contrast = pal.primary;
            kit.c.submit_fg = pal.primary_fg;
            kit.c.submit_icon = pal.primary_fg;
            kit.c.text_base = pal.fg_base;
            kit.c.text_muted = pal.fg_muted;
            kit.c.text_faint = pal.fg_faint;
            kit.c.text_contrast = pal.primary_fg;
            kit.c.text_accent = pal.primary;
            kit.c.icon_accent = pal.primary;
            kit.c.border_base = pal.border;
            kit.c.border_muted = oklcha(0.32, 0.012, 260.0, 0.75);
            kit.c.border_strong = oklch(0.38, 0.014, 260.0);
            kit.c.border_focus = pal.primary;
            kit.c.surface_base = pal.bg_base;
            kit.c.surface_raised = pal.card_bg;
            kit.c.surface_raised_base = pal.card_bg;
            kit.c.surface_float = pal.card_bg;
            kit.c.text_strong = pal.fg_base;
            kit.c.text_weak = pal.fg_muted;
            kit.blend_over = Some(pal.bg_base);
        } else {
            let light_amber = oklch(0.64, 0.16, 76.0);
            kit.c.bg_accent = light_amber;
            kit.c.text_accent = light_amber;
            kit.c.icon_accent = light_amber;
            kit.c.border_focus = light_amber;
        }
        kit.radius = rune_kit::Radius {
            xs: 2.0,
            sm: 4.0,
            md: 4.0,
            lg: 6.0,
            xl: 8.0,
        };
        kit
    })
}

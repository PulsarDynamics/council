//! Application state, navigation routes, provider presets, and UI/backend message channels.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

use chrono::{DateTime, Utc};
use council_core::{
    AgentLifecycle, CompanyState, EngineeringState, EventEnvelope, EventKind, ProviderEntry,
    ProviderKind, ResumeDecision, Task, WorkflowStage,
};
use council_knowledge::{IngestResult, SearchHit, SourceSummary, SourceType};
use council_orchestrator::api::{
    AgentDto, CreateProjectRequest, ProvidersView, SearchKnowledgeRequest, SessionMeta,
    SwapProviderRequest, UpsertProviderRequest,
};
use council_orchestrator::workflow::StartWorkflowRequest;
use council_store::{
    ArtifactRecord, HumanInterruptRecord, Project, WorkflowCheckpointRecord, WorkflowRunRecord,
};
use rune::TextEdit;
use uuid::Uuid;

use crate::demo;
use crate::theme;

/// Top-level application routes matching the 5 Council screens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavTab {
    #[default]
    Console,
    Company,
    Knowledge,
    History,
    Settings,
}

impl NavTab {
    pub const ALL: [Self; 5] = [
        Self::Console,
        Self::Company,
        Self::Knowledge,
        Self::History,
        Self::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Company => "company",
            Self::Knowledge => "knowledge",
            Self::History => "history",
            Self::Settings => "settings",
        }
    }
}

/// Live event stream source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamSource {
    #[default]
    Connecting,
    Orchestrator,
    Mock,
}

/// Task board view mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskViewMode {
    #[default]
    Kanban,
    List,
}

/// Detail tabs inside the AI Company workspace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompanyTab {
    #[default]
    Artifacts,
    Knowledge,
    Checkpoints,
}

/// Whether the New Run launcher creates a new project or targets an existing one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectMode {
    #[default]
    New,
    Existing,
}

/// Offline demo scenario selector for the AI Company preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoScenario {
    PrdReview,
    QaEscalation,
    AskUser,
    Completed,
}

impl DemoScenario {
    pub const ALL: [Self; 4] = [
        Self::PrdReview,
        Self::QaEscalation,
        Self::AskUser,
        Self::Completed,
    ];

    pub fn stage_label(self) -> &'static str {
        match self {
            Self::PrdReview => "human_approval",
            Self::QaEscalation => "human_escalation",
            Self::AskUser => "frontend_dev",
            Self::Completed => "completed",
        }
    }
}

/// Which `rune_kit::Select` dropdown is currently open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectId {
    CompanyProject,
    KnowledgeCollection,
    BulkProvider,
    BulkModel,
    FormKind,
    FormModel,
    AgentProvider(String),
    AgentModel(String),
}

/// Which modal `rune_kit::Dialog` is currently open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalId {
    PrdPreview,
    QaAbortConfirm,
    ArtifactExpand,
    CitationDetail,
}

/// Agent metadata rendered in the Console's left `AgentRail`.
#[derive(Clone, Debug)]
pub struct AgentRowInfo {
    pub id: String,
    pub name: String,
    pub role: String,
    pub subscribes: Vec<String>,
    pub publishes: Vec<String>,
    pub provider: String,
    pub model: String,
    pub sandbox_enabled: bool,
    pub sandbox_image: Option<String>,
}

impl AgentRowInfo {
    pub fn from_dto(dto: &AgentDto) -> Self {
        let id = dto.name.to_ascii_lowercase();
        Self {
            role: theme::role_for_agent(&id, &dto.provider, &dto.model),
            name: theme::title_case(&dto.name),
            id,
            subscribes: dto.subscribes.clone(),
            publishes: dto.publishes.clone(),
            provider: dto.provider.clone(),
            model: dto.model.clone(),
            sandbox_enabled: dto.sandbox_enabled,
            sandbox_image: dto.sandbox_image.clone(),
        }
    }

    pub fn starter_roster() -> Vec<Self> {
        vec![
            Self {
                id: "planner".into(),
                name: "Planner".into(),
                role: "Goal -> structured plan".into(),
                subscribes: vec!["goal".into()],
                publishes: vec!["plan".into(), "broadcast".into()],
                provider: "openai".into(),
                model: "gpt-5.5".into(),
                sandbox_enabled: false,
                sandbox_image: None,
            },
            Self {
                id: "designer".into(),
                name: "Designer".into(),
                role: "Plan -> detailed spec (data models, API, UI/UX)".into(),
                subscribes: vec!["plan".into()],
                publishes: vec!["spec".into(), "broadcast".into()],
                provider: "openai".into(),
                model: "gpt-5.5".into(),
                sandbox_enabled: false,
                sandbox_image: None,
            },
            Self {
                id: "implementer".into(),
                name: "Implementer".into(),
                role: "Spec -> working code".into(),
                subscribes: vec!["spec".into()],
                publishes: vec!["result".into(), "broadcast".into()],
                provider: "openai".into(),
                model: "gpt-5.5".into(),
                sandbox_enabled: false,
                sandbox_image: None,
            },
        ]
    }
}

/// Built-in provider metadata mirroring `ui/src/lib/providers.ts`.
#[derive(Clone, Copy, Debug)]
pub struct BuiltInProvider {
    pub name: &'static str,
    pub kind: ProviderKind,
    pub default_base_url: &'static str,
    pub default_model: &'static str,
    pub label: &'static str,
    pub subscription: bool,
}

pub const BUILT_IN_PROVIDERS: [BuiltInProvider; 5] = [
    BuiltInProvider {
        name: "claude-cli",
        kind: ProviderKind::ClaudeCli,
        default_base_url: "claude",
        default_model: "claude-sonnet-5-5",
        label: "Claude Code CLI (Claude Pro/Max/Team subscription - no API key)",
        subscription: true,
    },
    BuiltInProvider {
        name: "codex-cli",
        kind: ProviderKind::CodexCli,
        default_base_url: "codex",
        default_model: "gpt-5.5",
        label: "Codex CLI (ChatGPT Plus/Pro/Team subscription - no API key)",
        subscription: true,
    },
    BuiltInProvider {
        name: "openai",
        kind: ProviderKind::OpenAiChat,
        default_base_url: "https://api.openai.com/v1",
        default_model: "gpt-5.5",
        label: "OpenAI (Chat Completions API)",
        subscription: false,
    },
    BuiltInProvider {
        name: "openai-responses",
        kind: ProviderKind::OpenAiResponses,
        default_base_url: "https://api.openai.com/v1",
        default_model: "gpt-5.5",
        label: "OpenAI (Responses API)",
        subscription: false,
    },
    BuiltInProvider {
        name: "anthropic",
        kind: ProviderKind::AnthropicMessages,
        default_base_url: "https://api.anthropic.com/v1",
        default_model: "claude-sonnet-5-5",
        label: "Anthropic (Messages API)",
        subscription: false,
    },
];

pub const OPENAI_MODELS: &[&str] = &[
    "gpt-5.5",
    "gpt-5.5-pro",
    "gpt-5.4",
    "gpt-5.4-mini",
    "gpt-5.4-nano",
    "gpt-5.3-codex",
    "gpt-5.2-codex",
    "o3",
    "o4-mini",
    "gpt-4.1",
    "gpt-4.1-mini",
];

pub const ANTHROPIC_MODELS: &[&str] = &[
    "claude-sonnet-5-5",
    "claude-opus-5-5",
    "claude-haiku-5-5",
    "sonnet",
    "opus",
    "haiku",
    "fable",
    "claude-opus-4-8",
    "claude-sonnet-4-6",
    "claude-haiku-4-5",
];

pub fn models_for_kind(kind: ProviderKind) -> Vec<String> {
    match kind {
        ProviderKind::ClaudeCli | ProviderKind::AnthropicMessages => {
            ANTHROPIC_MODELS.iter().map(|s| (*s).to_string()).collect()
        }
        ProviderKind::CodexCli | ProviderKind::OpenAiChat | ProviderKind::OpenAiResponses => {
            OPENAI_MODELS.iter().map(|s| (*s).to_string()).collect()
        }
        ProviderKind::Custom => OPENAI_MODELS
            .iter()
            .chain(ANTHROPIC_MODELS.iter())
            .map(|s| (*s).to_string())
            .collect(),
    }
}

pub fn models_for_provider(
    provider_name: &str,
    customs: &BTreeMap<String, ProviderEntry>,
) -> Vec<String> {
    if let Some(custom) = customs.get(provider_name) {
        let mut base = models_for_kind(custom.kind);
        if !custom.default_model.trim().is_empty()
            && !base.iter().any(|m| m == &custom.default_model)
        {
            base.insert(0, custom.default_model.clone());
        }
        return base;
    }
    if let Some(builtin) = BUILT_IN_PROVIDERS.iter().find(|b| b.name == provider_name) {
        return models_for_kind(builtin.kind);
    }
    models_for_kind(ProviderKind::Custom)
}

pub fn default_model_for_provider(
    provider_name: &str,
    customs: &BTreeMap<String, ProviderEntry>,
) -> String {
    if let Some(custom) = customs.get(provider_name) {
        if !custom.default_model.trim().is_empty() {
            return custom.default_model.clone();
        }
    }
    if let Some(builtin) = BUILT_IN_PROVIDERS.iter().find(|b| b.name == provider_name) {
        return builtin.default_model.to_string();
    }
    "gpt-5.5".to_string()
}

pub fn provider_kind_options() -> Vec<(&'static str, ProviderKind)> {
    vec![
        (
            "Claude Code CLI (Subscription - no API key)",
            ProviderKind::ClaudeCli,
        ),
        (
            "Codex CLI (Subscription - no API key)",
            ProviderKind::CodexCli,
        ),
        ("OpenAI Chat Completions", ProviderKind::OpenAiChat),
        ("OpenAI Responses", ProviderKind::OpenAiResponses),
        ("Anthropic Messages", ProviderKind::AnthropicMessages),
        ("Custom (OpenAI-compatible)", ProviderKind::Custom),
    ]
}

pub fn is_cli_kind(kind: ProviderKind) -> bool {
    matches!(kind, ProviderKind::ClaudeCli | ProviderKind::CodexCli)
}

/// Commands dispatched from the Rune UI thread to the background Tokio worker.
#[derive(Clone, Debug)]
pub enum BackendCommand {
    Reconnect,
    SubmitGoal {
        goal: String,
    },
    CancelSession {
        session_id: Uuid,
        reason: String,
    },
    LoadSessionTasks {
        session_id: Uuid,
    },
    LoadSessions,
    LoadSessionEvents {
        session_id: Uuid,
    },
    ForkSession {
        source_session_id: Uuid,
        agent: String,
    },
    LoadCompanyWorkspace,
    LoadWorkflowDetails {
        run_id: Uuid,
    },
    StartWorkflow(StartWorkflowRequest),
    ResumeWorkflow {
        run_id: Uuid,
        interrupt_id: Option<Uuid>,
        decision: ResumeDecision,
    },
    RetryWorkflow {
        run_id: Uuid,
    },
    CreateProject(CreateProjectRequest),
    LoadKnowledgeSources {
        collection: String,
        source_type: Option<String>,
    },
    SearchKnowledge(SearchKnowledgeRequest),
    UploadDocument {
        project_id: Option<Uuid>,
        collection: String,
        path: PathBuf,
        title: Option<String>,
        source_uri: Option<String>,
    },
    LoadProviders,
    SwapProvider(SwapProviderRequest),
    UpsertProvider(UpsertProviderRequest),
    DeleteProvider {
        name: String,
    },
}

/// Bundled workflow detail records fetched from `/api/workflows/:id/...`.
pub type WorkflowDetailsBundle = (
    WorkflowRunRecord,
    Vec<WorkflowCheckpointRecord>,
    Vec<ArtifactRecord>,
    Vec<HumanInterruptRecord>,
);

/// Messages sent from the background Tokio worker back to the Rune UI thread.
#[derive(Clone, Debug)]
pub enum BackendMessage {
    StreamSourceChanged(StreamSource),
    AgentsLoaded(Vec<AgentDto>),
    WireEvent(EventEnvelope),
    GoalSubmitted {
        session_id: Uuid,
        goal: String,
    },
    GoalSubmitFailed(String),
    SessionCancelled,
    SessionTasksLoaded {
        session_id: Uuid,
        tasks: Vec<Task>,
    },
    SessionsLoaded(Result<Vec<SessionMeta>, String>),
    SessionEventsLoaded {
        session_id: Uuid,
        events: Result<Vec<EventEnvelope>, String>,
    },
    ForkResult(Result<String, String>),
    CompanyWorkspaceLoaded(Result<(Vec<Project>, Vec<WorkflowRunRecord>), String>),
    WorkflowDetailsLoaded {
        run_id: Uuid,
        result: Result<WorkflowDetailsBundle, String>,
    },
    WorkflowStarted(Result<WorkflowRunRecord, String>),
    WorkflowResumed(Result<WorkflowRunRecord, String>),
    WorkflowRetried(Result<WorkflowRunRecord, String>),
    ProjectCreated(Result<Project, String>),
    KnowledgeSourcesLoaded(Result<Vec<SourceSummary>, String>),
    KnowledgeSearchHits(Result<Vec<SearchHit>, String>),
    DocumentUploaded(Result<IngestResult, String>),
    ProvidersLoaded(Result<(ProvidersView, Vec<AgentDto>), String>),
    ProviderSwapped(Result<(String, Vec<AgentDto>), String>),
    ProviderMutated(Result<(), String>),
}

/// Complete application state owned by the Rune `Runtime`.
pub struct CouncilApp {
    // Channels & logical clock
    pub cmd_tx: Option<Sender<BackendCommand>>,
    pub msg_rx: Option<Receiver<BackendMessage>>,
    pub clock_secs: f64,
    pub dark_mode_override: Option<bool>,

    // Navigation & overlays
    pub active_tab: NavTab,
    pub open_select: Option<SelectId>,
    pub open_modal: Option<ModalId>,

    // -------- Console --------
    pub events: Vec<EventEnvelope>,
    pub active_session_id: Option<Uuid>,
    pub active_goal: String,
    pub stream_source: StreamSource,
    pub loaded_agents: Vec<AgentRowInfo>,
    pub agent_status: HashMap<String, AgentLifecycle>,
    pub selected_event_id: Option<Uuid>,
    pub agent_filter: HashSet<String>,
    pub channel_filter: HashSet<String>,
    /// Last activity clock (in app seconds) per bus channel for hot-pulse decay.
    pub channel_traffic: HashMap<String, f64>,
    pub composer_goal: TextEdit,
    pub cancelling: bool,
    pub console_error: Option<String>,
    /// In-flight streaming deltas: session_id -> agent -> text.
    pub streaming_bufs: HashMap<Uuid, BTreeMap<String, String>>,

    // -------- TaskBoard --------
    pub task_view_mode: TaskViewMode,
    pub tasks_by_id: HashMap<Uuid, Task>,
    pub tasks_hydrating: bool,
    pub selected_task_id: Option<Uuid>,

    // -------- AI Company --------
    pub projects: Vec<Project>,
    pub runs: Vec<WorkflowRunRecord>,
    pub selected_run_id: Option<Uuid>,
    pub checkpoints: Vec<WorkflowCheckpointRecord>,
    pub artifacts: Vec<ArtifactRecord>,
    pub interrupts: Vec<HumanInterruptRecord>,
    pub company_loading_list: bool,
    pub company_loading_details: bool,
    pub company_load_error: String,
    pub company_demo_mode: bool,
    pub demo_checkpoints_by_run: HashMap<Uuid, Vec<WorkflowCheckpointRecord>>,
    pub demo_artifacts_by_run: HashMap<Uuid, Vec<ArtifactRecord>>,
    pub demo_interrupts_by_run: HashMap<Uuid, Vec<HumanInterruptRecord>>,
    pub demo_sources: Vec<SourceSummary>,
    pub demo_hits: Vec<SearchHit>,

    // Company New Run form
    pub show_new_run: bool,
    pub project_mode: ProjectMode,
    pub existing_project_id: Option<Uuid>,
    pub new_project_name: TextEdit,
    pub new_idea: TextEdit,
    pub new_repo_path: TextEdit,
    pub new_base_branch: TextEdit,
    pub new_max_retries: TextEdit,
    pub starting_run: bool,
    pub start_run_error: String,

    // Company HITL + Artifact/Checkpoint views
    pub prd_revision_feedback: TextEdit,
    pub qa_guidance: TextEdit,
    pub ask_answer: TextEdit,
    pub resuming: bool,
    pub resume_error: String,
    pub retrying: bool,
    pub selected_stage: Option<WorkflowStage>,
    pub company_tab: CompanyTab,
    pub artifact_kind_filter: Option<String>,
    pub selected_artifact_id: Option<Uuid>,
    pub copied_toast_until: Option<f64>,

    // -------- Knowledge Base --------
    pub kb_show_new_project: bool,
    pub kb_new_project_name: TextEdit,
    pub kb_new_project_idea: TextEdit,
    pub kb_creating_project: bool,
    pub kb_create_error: String,
    pub kb_selected_collection: String,
    pub kb_sources: Vec<SourceSummary>,
    pub kb_loading_sources: bool,
    pub kb_sources_error: String,
    pub kb_query: TextEdit,
    pub kb_source_type_filter: Option<SourceType>,
    pub kb_active_doc_filter: Option<(Uuid, String)>,
    pub kb_hits: Vec<SearchHit>,
    pub kb_searching: bool,
    pub kb_search_error: String,
    pub kb_has_searched: bool,
    pub kb_pending_file: Option<PathBuf>,
    pub kb_upload_title: TextEdit,
    pub kb_upload_source_uri: TextEdit,
    pub kb_uploading: bool,
    pub kb_upload_error: String,
    pub kb_upload_success: Option<IngestResult>,
    pub kb_drop_hover: bool,
    pub kb_inspected_hit: Option<SearchHit>,

    // -------- History --------
    pub history_sessions: Vec<SessionMeta>,
    pub history_load_error: String,
    pub history_active_session_id: Option<Uuid>,
    pub history_active_events: Vec<EventEnvelope>,
    pub history_loading_events: bool,
    pub history_expanded_events: HashSet<Uuid>,
    pub history_forking_ids: HashSet<Uuid>,
    pub history_toast: Option<(bool, String)>,

    // -------- Settings --------
    pub providers_view: Option<ProvidersView>,
    pub settings_agents: Vec<AgentDto>,
    pub settings_load_error: String,
    pub settings_saving: bool,
    pub swap_notice: String,
    pub swap_error: String,
    pub bulk_provider: String,
    pub bulk_model: TextEdit,
    pub swapping_all: bool,
    pub agent_draft_providers: HashMap<String, String>,
    pub agent_draft_models: HashMap<String, TextEdit>,
    pub swapping_agents: HashSet<String>,
    pub form_name: TextEdit,
    pub form_kind: ProviderKind,
    pub form_base_url: TextEdit,
    pub form_api_key: TextEdit,
    pub form_model: TextEdit,
    pub form_error: String,
    pub expanded_env_providers: HashSet<String>,
}

impl Default for CouncilApp {
    fn default() -> Self {
        let starter = AgentRowInfo::starter_roster();
        let mut agent_status = HashMap::new();
        for a in &starter {
            agent_status.insert(a.id.clone(), AgentLifecycle::Idle);
        }

        Self {
            cmd_tx: None,
            msg_rx: None,
            clock_secs: 0.0,
            dark_mode_override: Some(true),
            active_tab: NavTab::Console,
            open_select: None,
            open_modal: None,

            events: Vec::new(),
            active_session_id: None,
            active_goal: String::new(),
            stream_source: StreamSource::Connecting,
            loaded_agents: starter,
            agent_status,
            selected_event_id: None,
            agent_filter: HashSet::new(),
            channel_filter: HashSet::new(),
            channel_traffic: HashMap::new(),
            composer_goal: TextEdit::new(""),
            cancelling: false,
            console_error: None,
            streaming_bufs: HashMap::new(),

            task_view_mode: TaskViewMode::Kanban,
            tasks_by_id: HashMap::new(),
            tasks_hydrating: false,
            selected_task_id: None,

            projects: Vec::new(),
            runs: Vec::new(),
            selected_run_id: None,
            checkpoints: Vec::new(),
            artifacts: Vec::new(),
            interrupts: Vec::new(),
            company_loading_list: false,
            company_loading_details: false,
            company_load_error: String::new(),
            company_demo_mode: false,
            demo_checkpoints_by_run: HashMap::new(),
            demo_artifacts_by_run: HashMap::new(),
            demo_interrupts_by_run: HashMap::new(),
            demo_sources: Vec::new(),
            demo_hits: Vec::new(),

            show_new_run: false,
            project_mode: ProjectMode::New,
            existing_project_id: None,
            new_project_name: TextEdit::new(""),
            new_idea: TextEdit::new(""),
            new_repo_path: TextEdit::new(""),
            new_base_branch: TextEdit::new("main"),
            new_max_retries: TextEdit::new("3"),
            starting_run: false,
            start_run_error: String::new(),

            prd_revision_feedback: TextEdit::new(""),
            qa_guidance: TextEdit::new(""),
            ask_answer: TextEdit::new(""),
            resuming: false,
            resume_error: String::new(),
            retrying: false,
            selected_stage: None,
            company_tab: CompanyTab::Artifacts,
            artifact_kind_filter: None,
            selected_artifact_id: None,
            copied_toast_until: None,

            kb_show_new_project: false,
            kb_new_project_name: TextEdit::new(""),
            kb_new_project_idea: TextEdit::new(""),
            kb_creating_project: false,
            kb_create_error: String::new(),
            kb_selected_collection: "company_kb".into(),
            kb_sources: Vec::new(),
            kb_loading_sources: false,
            kb_sources_error: String::new(),
            kb_query: TextEdit::new(""),
            kb_source_type_filter: None,
            kb_active_doc_filter: None,
            kb_hits: Vec::new(),
            kb_searching: false,
            kb_search_error: String::new(),
            kb_has_searched: false,
            kb_pending_file: None,
            kb_upload_title: TextEdit::new(""),
            kb_upload_source_uri: TextEdit::new(""),
            kb_uploading: false,
            kb_upload_error: String::new(),
            kb_upload_success: None,
            kb_drop_hover: false,
            kb_inspected_hit: None,

            history_sessions: Vec::new(),
            history_load_error: String::new(),
            history_active_session_id: None,
            history_active_events: Vec::new(),
            history_loading_events: false,
            history_expanded_events: HashSet::new(),
            history_forking_ids: HashSet::new(),
            history_toast: None,

            providers_view: None,
            settings_agents: Vec::new(),
            settings_load_error: String::new(),
            settings_saving: false,
            swap_notice: String::new(),
            swap_error: String::new(),
            bulk_provider: "claude-cli".into(),
            bulk_model: TextEdit::new("claude-sonnet-5-5"),
            swapping_all: false,
            agent_draft_providers: HashMap::new(),
            agent_draft_models: HashMap::new(),
            swapping_agents: HashSet::new(),
            form_name: TextEdit::new(""),
            form_kind: ProviderKind::ClaudeCli,
            form_base_url: TextEdit::new("claude"),
            form_api_key: TextEdit::new("").secure(),
            form_model: TextEdit::new("claude-sonnet-5-5"),
            form_error: String::new(),
            expanded_env_providers: HashSet::new(),
        }
    }
}

impl CouncilApp {
    /// Send an async command to the background Tokio worker when connected.
    pub fn send_cmd(&self, cmd: BackendCommand) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    /// True when dark mode should be active (defaults to dark, matching `layout.css`).
    pub fn is_dark(&self, system_dark: bool) -> bool {
        self.dark_mode_override.unwrap_or(system_dark)
    }

    /// Navigate to a top-level tab and trigger lazy refreshes when live.
    pub fn navigate(&mut self, tab: NavTab) {
        self.active_tab = tab;
        self.open_select = None;
        self.open_modal = None;
        if self.stream_source == StreamSource::Orchestrator {
            match tab {
                NavTab::Console => {}
                NavTab::Company => self.send_cmd(BackendCommand::LoadCompanyWorkspace),
                NavTab::Knowledge => {
                    self.send_cmd(BackendCommand::LoadCompanyWorkspace);
                    let st = self.kb_source_type_filter.map(|s| s.as_str().to_string());
                    self.send_cmd(BackendCommand::LoadKnowledgeSources {
                        collection: self.kb_selected_collection.clone(),
                        source_type: st,
                    });
                }
                NavTab::History => self.send_cmd(BackendCommand::LoadSessions),
                NavTab::Settings => self.send_cmd(BackendCommand::LoadProviders),
            }
        } else if tab == NavTab::Company && self.runs.is_empty() {
            demo::populate_company_demo(self, DemoScenario::PrdReview);
        } else if tab == NavTab::Knowledge && self.kb_sources.is_empty() && !self.company_demo_mode
        {
            demo::populate_company_demo(self, DemoScenario::PrdReview);
            self.kb_sources = self.demo_sources.clone();
            self.kb_hits = self.demo_hits.clone();
            self.kb_has_searched = true;
        }
    }

    /// Ingest a single wire event envelope into console, streaming buffers, and task board.
    pub fn track_event(&mut self, env: EventEnvelope) {
        let sid = env.event.session_id;
        if !env.channel.is_empty() {
            self.channel_traffic
                .insert(env.channel.to_ascii_lowercase(), self.clock_secs);
        }

        match &env.event.kind {
            EventKind::AgentStatus { agent, status } => {
                self.agent_status
                    .insert(agent.to_ascii_lowercase(), *status);
            }
            EventKind::LlmCall { .. } => {
                self.channel_traffic
                    .insert("broadcast".to_string(), self.clock_secs);
            }
            EventKind::AgentMessageDelta { agent, delta } => {
                self.channel_traffic
                    .insert("broadcast".to_string(), self.clock_secs);
                let agent_map = self.streaming_bufs.entry(sid).or_default();
                agent_map.entry(agent.clone()).or_default().push_str(delta);
            }
            EventKind::SessionCreated { goal }
                if self.active_session_id.is_none() || self.active_session_id == Some(sid) =>
            {
                self.active_session_id = Some(sid);
                self.active_goal = goal.clone();
            }
            EventKind::TaskCreated { task }
            | EventKind::TaskClaimed { task }
            | EventKind::TaskUpdated { task, .. }
            | EventKind::TaskCompleted { task }
            | EventKind::TaskFailed { task }
            | EventKind::TaskCancelled { task }
                if self.active_session_id == Some(sid) || self.active_session_id.is_none() =>
            {
                self.tasks_by_id.insert(task.id, task.clone());
            }
            EventKind::WorkflowStarted { .. }
                if self.active_tab == NavTab::Company
                    && self.stream_source == StreamSource::Orchestrator =>
            {
                self.send_cmd(BackendCommand::LoadCompanyWorkspace);
            }
            EventKind::WorkflowStageAssigned { run_id, .. }
            | EventKind::WorkflowStageChanged { run_id, .. }
            | EventKind::WorkflowCompleted { run_id, .. }
            | EventKind::WorkflowFailed { run_id, .. }
            | EventKind::InterruptRequested { run_id, .. }
            | EventKind::InterruptResolved { run_id, .. }
            | EventKind::ArtifactCreated { run_id, .. }
                if self.selected_run_id == Some(*run_id)
                    && self.stream_source == StreamSource::Orchestrator
                    && !self.company_demo_mode =>
            {
                self.send_cmd(BackendCommand::LoadWorkflowDetails { run_id: *run_id });
            }
            _ => {}
        }

        if !matches!(env.event.kind, EventKind::AgentMessageDelta { .. }) {
            if let Some(bufs) = self.streaming_bufs.get_mut(&sid) {
                bufs.clear();
            }
        }

        if self.active_session_id.is_none() {
            self.active_session_id = Some(sid);
        }

        self.events.push(env);
    }

    /// True if the currently active session has seen `SessionCompleted` or `SessionCancelled`.
    pub fn is_active_session_terminated(&self) -> bool {
        let Some(sid) = self.active_session_id else {
            return false;
        };
        self.events.iter().any(|env| {
            env.event.session_id == sid
                && matches!(
                    env.event.kind,
                    EventKind::SessionCompleted { .. } | EventKind::SessionCancelled { .. }
                )
        })
    }

    /// True while the active session is running.
    pub fn is_session_busy(&self) -> bool {
        self.active_session_id.is_some() && !self.is_active_session_terminated()
    }

    /// Most recent unresolved `InterruptRequested` on the live event wire.
    pub fn pending_wire_interrupt(&self) -> Option<(Uuid, Uuid, council_core::InterruptKind)> {
        let mut resolved = HashSet::new();
        let mut latest = None;
        for env in &self.events {
            match &env.event.kind {
                EventKind::InterruptResolved { interrupt_id, .. } => {
                    resolved.insert(*interrupt_id);
                }
                EventKind::InterruptRequested {
                    interrupt_id,
                    run_id,
                    kind,
                    ..
                } => {
                    latest = Some((*interrupt_id, *run_id, *kind));
                }
                _ => {}
            }
        }
        latest.filter(|(iid, _, _)| !resolved.contains(iid))
    }

    /// Selected workflow run record in the Company workspace.
    pub fn selected_run(&self) -> Option<&WorkflowRunRecord> {
        let id = self.selected_run_id?;
        self.runs.iter().find(|r| r.id == id)
    }

    /// Project belonging to the selected workflow run.
    pub fn selected_project(&self) -> Option<&Project> {
        let run = self.selected_run()?;
        self.projects.iter().find(|p| p.id == run.project_id)
    }

    /// First pending HITL interrupt for the selected workflow run.
    pub fn pending_interrupt(&self) -> Option<&HumanInterruptRecord> {
        self.interrupts.iter().find(|i| i.status == "pending")
    }

    /// Parse `CompanyState` from the selected run's JSON blob.
    pub fn selected_company_state(&self) -> Option<CompanyState> {
        let run = self.selected_run()?;
        serde_json::from_value::<CompanyState>(run.company_state.clone()).ok()
    }

    /// Parse `EngineeringState` from the selected run's JSON blob.
    pub fn selected_engineering_state(&self) -> Option<EngineeringState> {
        let run = self.selected_run()?;
        let val = run.engineering_state.as_ref()?;
        serde_json::from_value::<EngineeringState>(val.clone()).ok()
    }

    /// Select a workflow run (loading from backend or switching demo buffers).
    pub fn pick_run(&mut self, run_id: Uuid) {
        self.selected_run_id = Some(run_id);
        self.selected_stage = None;
        self.resume_error.clear();
        self.selected_artifact_id = None;
        if self.company_demo_mode {
            self.checkpoints = self
                .demo_checkpoints_by_run
                .get(&run_id)
                .cloned()
                .unwrap_or_default();
            self.artifacts = self
                .demo_artifacts_by_run
                .get(&run_id)
                .cloned()
                .unwrap_or_default();
            self.interrupts = self
                .demo_interrupts_by_run
                .get(&run_id)
                .cloned()
                .unwrap_or_default();
            self.prd_revision_feedback.clear();
            self.qa_guidance.clear();
            self.ask_answer.clear();
            self.kb_sources = self.demo_sources.clone();
            self.kb_hits = self.demo_hits.clone();
            self.kb_has_searched = true;
        } else {
            self.company_loading_details = true;
            self.send_cmd(BackendCommand::LoadWorkflowDetails { run_id });
            if let Some(cs) = self.selected_company_state() {
                let st = self.kb_source_type_filter.map(|s| s.as_str().to_string());
                self.send_cmd(BackendCommand::LoadKnowledgeSources {
                    collection: cs.research_collection_id,
                    source_type: st,
                });
            }
        }
    }

    /// Switch to an explicit session in the Console (either from History or new).
    pub fn open_session_in_console(&mut self, session_id: Uuid) {
        self.active_session_id = Some(session_id);
        self.selected_event_id = None;
        self.tasks_by_id.clear();
        self.selected_task_id = None;
        self.active_tab = NavTab::Console;
        if self.stream_source == StreamSource::Orchestrator {
            self.tasks_hydrating = true;
            self.send_cmd(BackendCommand::LoadSessionEvents { session_id });
            self.send_cmd(BackendCommand::LoadSessionTasks { session_id });
        }
    }

    /// Keep per-agent draft settings maps in sync with `settings_agents`.
    pub fn sync_agent_drafts(&mut self) {
        for a in &self.settings_agents {
            self.agent_draft_providers
                .entry(a.name.clone())
                .or_insert_with(|| a.provider.clone());
            self.agent_draft_models
                .entry(a.name.clone())
                .or_insert_with(|| TextEdit::new(&a.model));
        }
    }

    /// Apply a message received from the background worker. Returns `true` if UI should re-render.
    pub fn apply_backend_message(&mut self, msg: BackendMessage) -> bool {
        match msg {
            BackendMessage::StreamSourceChanged(source) => {
                self.stream_source = source;
                if source == StreamSource::Mock && self.events.is_empty() {
                    demo::populate_console_demo(self);
                }
                true
            }
            BackendMessage::AgentsLoaded(dtos) => {
                if !dtos.is_empty() {
                    self.loaded_agents = dtos.iter().map(AgentRowInfo::from_dto).collect();
                    for a in &self.loaded_agents {
                        self.agent_status
                            .entry(a.id.clone())
                            .or_insert(AgentLifecycle::Idle);
                    }
                    self.settings_agents = dtos;
                    self.sync_agent_drafts();
                }
                true
            }
            BackendMessage::WireEvent(env) => {
                self.track_event(env);
                true
            }
            BackendMessage::GoalSubmitted { session_id, goal } => {
                self.active_session_id = Some(session_id);
                self.active_goal = goal;
                self.composer_goal.clear();
                self.console_error = None;
                self.tasks_by_id.clear();
                true
            }
            BackendMessage::GoalSubmitFailed(err) => {
                self.console_error = Some(err);
                true
            }
            BackendMessage::SessionCancelled => {
                self.cancelling = false;
                true
            }
            BackendMessage::SessionTasksLoaded { session_id, tasks } => {
                self.tasks_hydrating = false;
                if self.active_session_id == Some(session_id) {
                    self.tasks_by_id.clear();
                    for t in tasks {
                        self.tasks_by_id.insert(t.id, t);
                    }
                }
                true
            }
            BackendMessage::SessionsLoaded(res) => {
                match res {
                    Ok(list) => {
                        self.history_load_error.clear();
                        self.history_sessions = list;
                    }
                    Err(e) => {
                        self.history_load_error = e;
                    }
                }
                true
            }
            BackendMessage::SessionEventsLoaded { session_id, events } => {
                self.history_loading_events = false;
                match events {
                    Ok(evts) => {
                        if self.history_active_session_id == Some(session_id) {
                            self.history_active_events = evts.clone();
                        }
                        if self.active_session_id == Some(session_id) {
                            // Merge missing historical events into console stream.
                            let existing: HashSet<Uuid> =
                                self.events.iter().map(|e| e.event.id).collect();
                            for ev in evts {
                                if !existing.contains(&ev.event.id) {
                                    self.track_event(ev);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        self.history_load_error = e;
                    }
                }
                true
            }
            BackendMessage::ForkResult(res) => {
                if let Some(id) = self.history_active_session_id {
                    self.history_forking_ids.remove(&id);
                }
                self.history_forking_ids.clear();
                self.history_toast = Some(match res {
                    Ok(msg) => (true, msg),
                    Err(err) => (false, err),
                });
                true
            }
            BackendMessage::CompanyWorkspaceLoaded(res) => {
                self.company_loading_list = false;
                match res {
                    Ok((projs, run_list)) => {
                        self.company_demo_mode = false;
                        self.company_load_error.clear();
                        self.projects = projs;
                        self.runs = run_list;
                        if self.existing_project_id.is_none() {
                            self.existing_project_id = self.projects.first().map(|p| p.id);
                        }
                        let target = self
                            .selected_run_id
                            .filter(|id| self.runs.iter().any(|r| r.id == *id))
                            .or_else(|| self.runs.first().map(|r| r.id));
                        if let Some(id) = target {
                            self.pick_run(id);
                        } else {
                            self.selected_run_id = None;
                            self.checkpoints.clear();
                            self.artifacts.clear();
                            self.interrupts.clear();
                            self.show_new_run = true;
                        }
                    }
                    Err(err) => {
                        self.company_load_error = err;
                        if self.runs.is_empty() {
                            demo::populate_company_demo(self, DemoScenario::PrdReview);
                        }
                    }
                }
                true
            }
            BackendMessage::WorkflowDetailsLoaded { run_id, result } => {
                self.company_loading_details = false;
                if self.selected_run_id == Some(run_id) {
                    match result {
                        Ok((run, cps, arts, ints)) => {
                            if let Some(slot) = self.runs.iter_mut().find(|r| r.id == run_id) {
                                *slot = run;
                            } else {
                                self.runs.insert(0, run);
                            }
                            self.checkpoints = cps;
                            self.artifacts = arts;
                            self.interrupts = ints;
                        }
                        Err(e) => {
                            self.company_load_error = e;
                        }
                    }
                }
                true
            }
            BackendMessage::WorkflowStarted(res) => {
                self.starting_run = false;
                match res {
                    Ok(run) => {
                        self.start_run_error.clear();
                        self.show_new_run = false;
                        self.new_project_name.clear();
                        self.new_idea.clear();
                        let rid = run.id;
                        self.runs.retain(|r| r.id != rid);
                        self.runs.insert(0, run);
                        self.send_cmd(BackendCommand::LoadCompanyWorkspace);
                        self.pick_run(rid);
                    }
                    Err(e) => {
                        self.start_run_error = e;
                    }
                }
                true
            }
            BackendMessage::WorkflowResumed(res) => {
                self.resuming = false;
                match res {
                    Ok(run) => {
                        self.resume_error.clear();
                        let rid = run.id;
                        if let Some(slot) = self.runs.iter_mut().find(|r| r.id == rid) {
                            *slot = run;
                        }
                        self.prd_revision_feedback.clear();
                        self.qa_guidance.clear();
                        self.ask_answer.clear();
                        self.send_cmd(BackendCommand::LoadWorkflowDetails { run_id: rid });
                    }
                    Err(e) => {
                        self.resume_error = e;
                    }
                }
                true
            }
            BackendMessage::WorkflowRetried(res) => {
                self.retrying = false;
                match res {
                    Ok(run) => {
                        self.resume_error.clear();
                        let rid = run.id;
                        if let Some(slot) = self.runs.iter_mut().find(|r| r.id == rid) {
                            *slot = run;
                        }
                        self.send_cmd(BackendCommand::LoadWorkflowDetails { run_id: rid });
                    }
                    Err(e) => {
                        self.resume_error = e;
                    }
                }
                true
            }
            BackendMessage::ProjectCreated(res) => {
                self.kb_creating_project = false;
                match res {
                    Ok(proj) => {
                        self.kb_create_error.clear();
                        self.kb_selected_collection = proj.qdrant_collection.clone();
                        self.projects.insert(0, proj);
                        self.kb_new_project_name.clear();
                        self.kb_new_project_idea.clear();
                        self.kb_show_new_project = false;
                        let st = self.kb_source_type_filter.map(|s| s.as_str().to_string());
                        self.send_cmd(BackendCommand::LoadKnowledgeSources {
                            collection: self.kb_selected_collection.clone(),
                            source_type: st,
                        });
                    }
                    Err(e) => {
                        self.kb_create_error = e;
                    }
                }
                true
            }
            BackendMessage::KnowledgeSourcesLoaded(res) => {
                self.kb_loading_sources = false;
                match res {
                    Ok(list) => {
                        self.kb_sources_error.clear();
                        self.kb_sources = list;
                    }
                    Err(e) => {
                        self.kb_sources_error = e;
                        self.kb_sources.clear();
                    }
                }
                true
            }
            BackendMessage::KnowledgeSearchHits(res) => {
                self.kb_searching = false;
                self.kb_has_searched = true;
                match res {
                    Ok(hits) => {
                        self.kb_search_error.clear();
                        self.kb_hits = hits;
                    }
                    Err(e) => {
                        self.kb_search_error = e;
                        self.kb_hits.clear();
                    }
                }
                true
            }
            BackendMessage::DocumentUploaded(res) => {
                self.kb_uploading = false;
                match res {
                    Ok(ing) => {
                        self.kb_upload_error.clear();
                        self.kb_upload_success = Some(ing);
                        self.kb_pending_file = None;
                        self.kb_upload_title.clear();
                        self.kb_upload_source_uri.clear();
                        let col = if self.active_tab == NavTab::Company {
                            self.selected_company_state()
                                .map(|cs| cs.research_collection_id)
                                .unwrap_or_else(|| self.kb_selected_collection.clone())
                        } else {
                            self.kb_selected_collection.clone()
                        };
                        let st = self.kb_source_type_filter.map(|s| s.as_str().to_string());
                        self.send_cmd(BackendCommand::LoadKnowledgeSources {
                            collection: col,
                            source_type: st,
                        });
                    }
                    Err(e) => {
                        self.kb_upload_error = e;
                    }
                }
                true
            }
            BackendMessage::ProvidersLoaded(res) => {
                match res {
                    Ok((view, agents)) => {
                        self.settings_load_error.clear();
                        self.providers_view = Some(view);
                        if !agents.is_empty() {
                            self.settings_agents = agents.clone();
                            self.loaded_agents =
                                agents.iter().map(AgentRowInfo::from_dto).collect();
                            self.sync_agent_drafts();
                        }
                    }
                    Err(e) => {
                        self.settings_load_error = e;
                    }
                }
                true
            }
            BackendMessage::ProviderSwapped(res) => {
                self.swapping_all = false;
                self.swapping_agents.clear();
                match res {
                    Ok((msg, agents)) => {
                        self.swap_error.clear();
                        self.swap_notice = msg;
                        if !agents.is_empty() {
                            self.settings_agents = agents.clone();
                            self.loaded_agents =
                                agents.iter().map(AgentRowInfo::from_dto).collect();
                            for a in &self.settings_agents {
                                self.agent_draft_providers
                                    .insert(a.name.clone(), a.provider.clone());
                                self.agent_draft_models
                                    .entry(a.name.clone())
                                    .or_insert_with(|| TextEdit::new(&a.model))
                                    .replace_text(&a.model);
                            }
                        }
                    }
                    Err(e) => {
                        self.swap_error = e;
                    }
                }
                true
            }
            BackendMessage::ProviderMutated(res) => {
                self.settings_saving = false;
                match res {
                    Ok(()) => {
                        self.form_error.clear();
                        self.form_name.clear();
                        self.form_api_key.clear();
                        self.send_cmd(BackendCommand::LoadProviders);
                    }
                    Err(e) => {
                        self.form_error = e;
                    }
                }
                true
            }
        }
    }
}

/// Format an RFC-3339 timestamp relative to now (`12s ago`, `4m ago`, etc.).
pub fn relative_time(dt: DateTime<Utc>) -> String {
    let secs = (Utc::now() - dt).num_seconds().max(0);
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

/// Format a compact relative age (`12s`, `4m`, `2h`, `1d`) for task board rows.
pub fn short_age(dt: DateTime<Utc>) -> String {
    let secs = (Utc::now() - dt).num_seconds().max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

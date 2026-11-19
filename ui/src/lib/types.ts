// Wire-contract types. Mirror of crates/council-core/src/event.rs and
// crates/council-core/src/task.rs.
// Keep this file in sync with the Rust enums — they MUST agree on
// discriminator strings (snake_case) and required fields. See AGENTS.md §6
// and docs/TASK_BOARD.md.

export type EventId = string; // UUID v4
export type SessionId = string; // UUID v4

export type FileChangeKind = 'created' | 'modified' | 'deleted';
export type AgentLifecycle = 'started' | 'idle' | 'working' | 'stopped' | 'error';
export type SessionStatus = 'pending' | 'running' | 'completed' | 'failed';

export type TaskStatus =
	| 'pending'
	| 'claimed'
	| 'in_progress'
	| 'completed'
	| 'failed'
	| 'cancelled';

export type WorkflowStage =
	| 'market_research'
	| 'prd_planner'
	| 'human_approval'
	| 'architect_and_code'
	| 'architect'
	| 'backend_dev'
	| 'frontend_dev'
	| 'integrator'
	| 'qa_runner'
	| 'human_escalation'
	| 'completed'
	| 'aborted';

export type WorkflowStatus = 'running' | 'waiting_human' | 'completed' | 'failed' | 'aborted';

export type InterruptKind = 'prd_review' | 'qa_escalation' | 'ask_user';

export type ArtifactKind =
	| 'market_research'
	| 'prd'
	| 'architecture_spec'
	| 'api_contract'
	| 'qa_report';

export type EventKind =
	| { type: 'user_message'; content: string }
	| { type: 'agent_message'; agent: string; content: string }
	| { type: 'agent_message_delta'; agent: string; delta: string }
	| { type: 'agent_thinking'; agent: string; content: string }
	| { type: 'tool_call'; agent: string; tool: string; args: unknown }
	| {
			type: 'tool_result';
			agent: string;
			tool: string;
			result: unknown;
			error?: string;
	  }
	| { type: 'file_change'; path: string; kind: FileChangeKind; diff?: string }
	| { type: 'agent_status'; agent: string; status: AgentLifecycle }
	| {
			type: 'llm_call';
			agent: string;
			model: string;
			prompt_tokens: number;
			completion_tokens: number;
			duration_ms: number;
	  }
	| { type: 'system'; message: string }
	| { type: 'session_created'; goal: string }
	| { type: 'session_completed'; summary: string }
	| { type: 'session_cancelled'; reason: string }
	| { type: 'error'; source: string; message: string }
	// ----- task board (wire contract v2) -----
	| { type: 'task_created'; task: Task }
	| { type: 'task_claimed'; task: Task }
	| { type: 'task_updated'; task: Task; changes: string[] }
	| { type: 'task_completed'; task: Task }
	| { type: 'task_failed'; task: Task }
	| { type: 'task_cancelled'; task: Task }
	// ----- workflow, HITL, artifacts, knowledge (wire contract v3) -----
	| {
			type: 'workflow_started';
			run_id: string;
			project_id: string;
			template: string;
			idea: string;
	  }
	| {
			type: 'workflow_stage_assigned';
			run_id: string;
			project_id: string;
			stage: WorkflowStage;
			input: unknown;
	  }
	| {
			type: 'workflow_stage_changed';
			run_id: string;
			from_stage: WorkflowStage;
			to_stage: WorkflowStage;
			retry_count: number;
	  }
	| { type: 'workflow_completed'; run_id: string; summary: string }
	| { type: 'workflow_failed'; run_id: string; stage: WorkflowStage; error: string }
	| {
			type: 'interrupt_requested';
			interrupt_id: string;
			run_id: string;
			kind: InterruptKind;
			payload: unknown;
	  }
	| {
			type: 'interrupt_resolved';
			interrupt_id: string;
			run_id: string;
			kind: InterruptKind;
			decision: unknown;
	  }
	| {
			type: 'artifact_created';
			artifact_id: string;
			run_id: string;
			kind: ArtifactKind;
			version: number;
			title: string;
			created_by: string;
	  }
	| {
			type: 'knowledge_indexed';
			doc_id: string;
			collection: string;
			source_uri: string;
			chunk_count: number;
	  };

export interface Task {
	id: SessionId; // UUID v4
	session_id: SessionId;
	title: string;
	description: string;
	status: TaskStatus;
	created_by: string;
	owner: string | null;
	depends_on: string[]; // task ids
	metadata: unknown;
	output: unknown | null;
	error: string | null;
	created_at: string; // ISO 8601
	updated_at: string; // ISO 8601
	claimed_at: string | null;
	completed_at: string | null;
}

export interface Event {
	id: EventId;
	session_id: SessionId;
	kind: EventKind;
	timestamp: string; // ISO 8601
}

/// What goes on the wire: the event plus a routing channel.
/// Mirror of council_core::EventEnvelope.
export interface EventEnvelope {
	channel: string;
	event: Event;
}

export interface Session {
	id: SessionId;
	goal: string;
	status: SessionStatus;
	created_at: string;
	completed_at?: string;
}

/**
 * API request body for POST /api/control/fork. The orchestrator
 * publishes a `fork_session` control event; the named agent reads
 * the source session's events from Redis, mints a new session id,
 * and seeds its pending chat history.
 */
export interface ForkSessionRequest {
	source_session_id: SessionId;
	agent: string;
}

export type BugfixTarget = 'both' | 'backend_only' | 'frontend_only';
export type PrdStatus = 'pending' | 'approved' | 'rejected';
export type QaEscalationAction = 'retry' | 'abort';
export type SourceType = 'web' | 'pdf' | 'markdown' | 'code' | 'artifact';

export interface Project {
	id: string;
	name: string;
	idea: string;
	repo_path: string | null;
	base_branch: string;
	qdrant_collection: string;
	created_at: string;
	updated_at: string;
}

export interface CreateProjectRequest {
	name: string;
	idea: string;
	repo_path?: string;
	base_branch?: string;
	qdrant_collection?: string;
}

export interface CompanyState {
	project_id: string;
	idea: string;
	market_research_summary: string;
	research_collection_id: string;
	prd_artifact_id: string | null;
	prd_markdown: string;
	prd_status: PrdStatus;
	human_feedback: string | null;
	repo_path: string | null;
	repo_branch: string;
	architecture_spec: string;
	api_contract: string;
	changed_files: string[];
	qa_passed: boolean;
	qa_error_trace: string | null;
	retry_count: number;
	max_retries: number;
}

export interface EngineeringState {
	prd_markdown: string;
	repo_branch: string;
	architecture_spec: string;
	api_contract: string;
	qa_error_trace: string | null;
	changed_files: string[];
	bugfix_target: BugfixTarget;
	integration_worktree: string | null;
	backend_branch: string | null;
	frontend_branch: string | null;
	backend_worktree: string | null;
	frontend_worktree: string | null;
	backend_summary: string | null;
	frontend_summary: string | null;
	backend_done: boolean;
	frontend_done: boolean;
}

export interface WorkflowRunRecord {
	id: string;
	project_id: string;
	session_id: string;
	template: string;
	current_stage: WorkflowStage;
	status: WorkflowStatus;
	company_state: CompanyState;
	engineering_state: EngineeringState | null;
	retry_count: number;
	max_retries: number;
	created_at: string;
	updated_at: string;
}

export interface WorkflowCheckpointRecord {
	id: string;
	run_id: string;
	seq: number;
	stage: WorkflowStage;
	state_snapshot: unknown;
	created_at: string;
}

export interface HumanInterruptRecord {
	id: string;
	run_id: string;
	session_id: string;
	kind: InterruptKind;
	payload: unknown;
	status: string;
	decision: unknown | null;
	created_at: string;
	resolved_at: string | null;
}

export interface ArtifactRecord {
	id: string;
	run_id: string;
	kind: ArtifactKind;
	version: number;
	title: string;
	content_md: string;
	created_by: string;
	created_at: string;
}

export interface StartWorkflowRequest {
	project_id?: string;
	name?: string;
	idea?: string;
	repo_path?: string;
	base_branch?: string;
	template?: string;
	max_retries?: number;
}

export type ResumeWorkflowRequest =
	| {
			interrupt_id?: string;
			kind: 'prd_review';
			approved: boolean;
			feedback?: string;
	  }
	| {
			interrupt_id?: string;
			kind: 'qa_escalation';
			action: QaEscalationAction;
			guidance?: string;
	  }
	| {
			interrupt_id?: string;
			kind: 'ask_user';
			answer: string;
	  };

export interface Citation {
	doc_id: string;
	source_type: SourceType;
	source_uri: string;
	title: string;
	chunk_index: number;
	page?: number;
	line_start?: number;
	line_end?: number;
	section?: string;
	bbox?: [number, number, number, number];
}

export interface SearchHit {
	score: number;
	text: string;
	citation: Citation;
	ingested_by: string;
	ingested_at: string;
}

export interface SourceSummary {
	doc_id: string;
	title: string;
	source_uri: string;
	source_type: SourceType;
	chunk_count: number;
	ingested_by: string;
	ingested_at: string;
}

export interface IngestResult {
	doc_id: string;
	collection: string;
	source_uri: string;
	chunk_count: number;
	skipped_unchanged: boolean;
}

export interface SearchKnowledgeRequest {
	collection: string;
	query: string;
	limit?: number;
	source_type?: SourceType;
	doc_id?: string;
	ingested_by?: string;
}

/// True if `env` carries a workflow, interrupt, or artifact wire event.
export function isWorkflowEvent(env: EventEnvelope): boolean {
	const t = env.event.kind.type;
	return (
		t === 'workflow_started' ||
		t === 'workflow_stage_assigned' ||
		t === 'workflow_stage_changed' ||
		t === 'workflow_completed' ||
		t === 'workflow_failed' ||
		t === 'interrupt_requested' ||
		t === 'interrupt_resolved' ||
		t === 'artifact_created'
	);
}

/// True if `env` carries a task event (any of the six task_* kinds).
export function isTaskEvent(env: EventEnvelope): boolean {
	const t = env.event.kind.type;
	return (
		t === 'task_created' ||
		t === 'task_claimed' ||
		t === 'task_updated' ||
		t === 'task_completed' ||
		t === 'task_failed' ||
		t === 'task_cancelled'
	);
}

/// Pull the task snapshot out of any task_* event. Returns null otherwise.
export function taskOf(env: EventEnvelope): Task | null {
	const k = env.event.kind;
	switch (k.type) {
		case 'task_created':
		case 'task_claimed':
		case 'task_updated':
		case 'task_completed':
		case 'task_failed':
		case 'task_cancelled':
			return k.task;
		default:
			return null;
	}
}
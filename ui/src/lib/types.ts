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
	| { type: 'task_cancelled'; task: Task };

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
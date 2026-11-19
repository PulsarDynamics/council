// Deterministic mock event generator. Used when the WebSocket can't reach
// the orchestrator. Produces a realistic-looking session so the UI is
// previewable offline. Timing is jittered so it doesn't feel mechanical.

import type { Event, EventEnvelope, TaskStatus } from './types';

const AGENTS = ['planner', 'designer', 'implementer'] as const;

function uuid(): string {
	// crypto.randomUUID is available in all modern browsers + Node 19+.
	return globalThis.crypto.randomUUID();
}

function nowIso(): string {
	return new Date().toISOString();
}

function env(channel: string, kind: Event['kind']): EventEnvelope {
	return {
		channel,
		event: {
			id: uuid(),
			session_id: '', // set by caller
			kind,
			timestamp: nowIso()
		}
	};
}

function sleep(ms: number, isStopped: () => boolean): Promise<void> {
	return new Promise((res) => {
		const t = setTimeout(res, ms);
		// Best-effort cancellation: we just race against `isStopped` in the loop.
		if (isStopped()) {
			clearTimeout(t);
			res();
		}
	});
}

const SCRIPTED_PLANS = [
	[
		'Tighten the input validation on POST /api/sessions',
		'Move agent dispatch to a background task queue',
		'Add a /healthz endpoint that checks Redis ping'
	],
	['Sketch a CLI for replaying past sessions', 'Persist session state to Redis on every transition']
];

const SCRIPTED_SPECS = [
	[
		'Define the AgentSpec schema migration',
		'Add a `delegate_to` tool that calls the orchestrator with the target agent name',
		'Document the 12-event wire contract in docs/WIRE_CONTRACT.md'
	],
	[
		'Build a SvelteKit stream view that auto-scrolls and renders every event kind',
		'Add a status pill per agent with idle / working / error states'
	]
];

const SCRIPTED_RESULTS = [
	['Implemented `delegate_to` with cycle detection', 'Wired the status pill into the agent card'],
	['Built the SvelteKit stream view, including reconnection logic']
];

export function startMockStream(
	onEvent: (env: EventEnvelope) => void,
	isStopped: () => boolean
): () => void {
	let sessionId = '';
	let cancelled = false;
	const cancel = () => {
		cancelled = true;
	};

	async function run() {
		const jitter = (base: number) => base + Math.random() * 250;
		const send = (channel: string, kind: Event['kind']) => {
			if (cancelled) return;
			const e = env(channel, kind);
			e.event.session_id = sessionId;
			onEvent(e);
		};
		const wait = (ms: number) => sleep(jitter(ms), () => cancelled);

		// Task-board script. Models the same flow the docs describe:
		// planner creates tasks, designer/implementer claim and ship.
		const taskIds: { title: string; id: string }[] = [];
		const taskOf = (status: TaskStatus, owner: string | null) => ({
			id: taskIds.find((t) => t.title === plansRef.value[0])?.id ?? uuid(),
			session_id: '',
			status,
			description: '',
			created_by: 'planner',
			owner,
			depends_on: [],
			metadata: null,
			output: null,
			error: null,
			created_at: new Date().toISOString(),
			updated_at: new Date().toISOString(),
			claimed_at: null,
			completed_at: null
		});
		// Helper closure for the rest of the script — references the
		// plans/specs picked below. We resolve them here and read inline.
		const plansRef: { value: string[] } = { value: [] };

		// SessionCreated
		sessionId = uuid();
		const goal = 'Add a Stripe webhook handler that records failed payments';
		send('broadcast', { type: 'session_created', goal });

		await wait(400);
		send('goal', { type: 'user_message', content: goal });

		// Planner
		await wait(500);
		send('broadcast', { type: 'agent_status', agent: 'planner', status: 'working' });
		await wait(700);
		const plans = SCRIPTED_PLANS[Math.floor(Math.random() * SCRIPTED_PLANS.length)];
		plansRef.value = plans;
		send('plan', {
			type: 'agent_message',
			agent: 'planner',
			content: `Plan:\n${plans.map((p, i) => `  ${i + 1}. ${p}`).join('\n')}`
		});
		// Emit one task per plan item, with the next one depending on the
		// previous — exercises the dependency-blocking path on the board.
		for (let i = 0; i < plans.length; i++) {
			const tid = uuid();
			taskIds.push({ title: plans[i], id: tid });
			send('tasks', {
				type: 'task_created',
				task: {
					...taskOf('pending', null),
					id: tid,
					session_id: sessionId,
					title: plans[i],
					created_by: 'planner',
					created_at: new Date().toISOString(),
					updated_at: new Date().toISOString(),
					depends_on: i > 0 ? [taskIds[i - 1].id] : []
				}
			});
			await wait(150);
		}
		send('plan', {
			type: 'llm_call',
			agent: 'planner',
			model: 'gpt-5.5',
			prompt_tokens: 412,
			completion_tokens: 86,
			duration_ms: 1320
		});
		await wait(300);
		send('broadcast', { type: 'agent_status', agent: 'planner', status: 'idle' });

		// Designer
		await wait(500);
		send('broadcast', { type: 'agent_status', agent: 'designer', status: 'working' });
		await wait(900);
		const specs = SCRIPTED_SPECS[Math.floor(Math.random() * SCRIPTED_SPECS.length)];
		send('spec', {
			type: 'agent_message',
			agent: 'designer',
			content: `Spec:\n${specs.map((s, i) => `  - ${s}`).join('\n')}`
		});
		// Designer claims the first task.
		if (taskIds[0]) {
			send('tasks', {
				type: 'task_claimed',
				task: {
					...taskOf('pending', null),
					id: taskIds[0].id,
					session_id: sessionId,
					title: taskIds[0].title,
					status: 'claimed',
					owner: 'designer',
					claimed_at: new Date().toISOString(),
					updated_at: new Date().toISOString()
				}
			});
			await wait(250);
			send('tasks', {
				type: 'task_completed',
				task: {
					...taskOf('pending', null),
					id: taskIds[0].id,
					session_id: sessionId,
					title: taskIds[0].title,
					status: 'completed',
					owner: 'designer',
					claimed_at: new Date(Date.now() - 200).toISOString(),
					completed_at: new Date().toISOString(),
					updated_at: new Date().toISOString(),
					output: { files_changed: ['crates/council-core/src/event.rs'] }
				}
			});
		}
		send('spec', {
			type: 'tool_call',
			agent: 'designer',
			tool: 'read_file',
			args: { path: 'crates/council-core/src/event.rs' }
		});
		await wait(300);
		send('spec', {
			type: 'tool_result',
			agent: 'designer',
			tool: 'read_file',
			result: { lines: 142 }
		});
		await wait(200);
		send('broadcast', { type: 'agent_status', agent: 'designer', status: 'idle' });

		// Implementer
		await wait(500);
		send('broadcast', { type: 'agent_status', agent: 'implementer', status: 'working' });
		await wait(700);
		send('result', {
			type: 'file_change',
			path: 'crates/council-core/src/event.rs',
			kind: 'modified',
			diff: '@@ -42,6 +42,10 @@\n+    pub channel: String,\n'
		});
		// Implementer claims + completes the second task.
		if (taskIds[1]) {
			send('tasks', {
				type: 'task_claimed',
				task: {
					id: taskIds[1].id,
					session_id: sessionId,
					title: taskIds[1].title,
					description: '',
					status: 'claimed',
					created_by: 'planner',
					owner: 'implementer',
					depends_on: [],
					metadata: null,
					output: null,
					error: null,
					created_at: new Date().toISOString(),
					updated_at: new Date().toISOString(),
					claimed_at: new Date().toISOString(),
					completed_at: null
				}
			});
			await wait(150);
			send('tasks', {
				type: 'task_completed',
				task: {
					id: taskIds[1].id,
					session_id: sessionId,
					title: taskIds[1].title,
					description: '',
					status: 'completed',
					created_by: 'planner',
					owner: 'implementer',
					depends_on: [],
					metadata: null,
					output: { lines: 12 },
					error: null,
					created_at: new Date().toISOString(),
					updated_at: new Date().toISOString(),
					claimed_at: new Date(Date.now() - 100).toISOString(),
					completed_at: new Date().toISOString()
				}
			});
		}
		send('result', {
			type: 'agent_message',
			agent: 'implementer',
			content: 'Done — channel field added to EventEnvelope, tests still green.'
		});
		send('result', {
			type: 'llm_call',
			agent: 'implementer',
			model: 'gpt-5.5',
			prompt_tokens: 188,
			completion_tokens: 24,
			duration_ms: 640
		});
		await wait(300);
		send('broadcast', { type: 'agent_status', agent: 'implementer', status: 'idle' });

		await wait(400);
		send('broadcast', {
			type: 'session_completed',
			summary: 'Council delivered: 3 plans, 2 specs, 1 file change.'
		});
	}

	void run();

	return cancel;
}

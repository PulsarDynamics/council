// Per-agent accent resolver. Returns the CSS color (or `var(--agent-*)`
// token) for a given agent name, matching the `--color-agent-*` and
// `--agent-*` definitions in `routes/layout.css`.
//
// Adding a new agent?  Add the agent to `lib/agents.ts` with an `accent`
// field (e.g. `"var(--agent-researcher)"`) AND add the corresponding
// `--color-agent-researcher` token in layout.css.

import { agents, type AgentSummary } from './agents';
import type { AgentDto } from './api';

export interface AgentWithAccent extends AgentSummary {
	accent: string;
	id: string; // lowercased name; matches our `agent_status` event `agent` field
	provider?: string;
	model?: string;
	sandboxEnabled?: boolean;
	sandboxImage?: string;
}

const accentByName: Record<string, string> = {
	planner: 'var(--agent-planner)',
	designer: 'var(--agent-designer)',
	implementer: 'var(--agent-implementer)',
	market_researcher: 'var(--agent-market_researcher)',
	prd_planner: 'var(--agent-prd_planner)',
	architect: 'var(--agent-architect)',
	backend_dev: 'var(--agent-backend_dev)',
	frontend_dev: 'var(--agent-frontend_dev)',
	integrator: 'var(--agent-integrator)',
	qa_runner: 'var(--agent-qa_runner)'
};

export function accentOf(agent: string | null | undefined): string {
	if (!agent) return 'var(--agent-council)';
	const key = agent.toLowerCase();
	return accentByName[key] ?? 'var(--agent-council)';
}

/// The same agent list as `agents` but with `id` and `accent` fields
/// populated for the UI. Use this anywhere that needs both name +
/// color (AgentRail, FlowGraph per-agent pills, Inspector, etc.).
export const agentsWithAccent: AgentWithAccent[] = agents.map((a) => ({
	...a,
	id: a.name.toLowerCase(),
	accent: accentOf(a.name),
}));

const roleByName: Record<string, string> = {
	...Object.fromEntries(agents.map((a) => [a.name.toLowerCase(), a.role])),
	market_researcher: 'Web search + Qdrant RAG synthesis',
	prd_planner: 'Product requirements & stories',
	architect: 'Repo layout + API contract',
	backend_dev: 'Backend services (-be worktree)',
	frontend_dev: 'Frontend UI (-fe worktree)',
	integrator: 'Merge worktrees + smoke build',
	qa_runner: 'Build, lint & test verification'
};

function titleCase(s: string): string {
	return s ? s[0].toUpperCase() + s.slice(1) : s;
}

export function toAgentsWithAccent(dtos: AgentDto[]): AgentWithAccent[] {
	return dtos.map((d) => {
		const id = d.name.toLowerCase();
		const role = roleByName[id] ?? `${d.provider}/${d.model}`;
		return {
			id,
			name: titleCase(d.name),
			role,
			subscribes: d.subscribes,
			publishes: d.publishes,
			accent: accentOf(d.name),
			provider: d.provider,
			model: d.model,
			sandboxEnabled: d.sandbox_enabled,
			sandboxImage: d.sandbox_image
		};
	});
}

// Provider registry that mirrors the Rust ProviderRegistry. Built-ins
// (Claude Code CLI, Codex CLI, OpenAI Chat, OpenAI Responses, Anthropic)
// are always available; user-added customs are read from the orchestrator's
// providers.toml (via GET /api/providers) and upserted via POST /api/providers.

export type ProviderKind =
	| 'openai_chat'
	| 'openai_responses'
	| 'anthropic_messages'
	| 'claude_cli'
	| 'codex_cli'
	| 'custom';

export interface ProviderConfig {
	name: string;
	kind: ProviderKind;
	baseUrl: string;
	apiKey: string;
	defaultModel: string;
}

export interface BuiltIn {
	name: string;
	kind: ProviderKind;
	defaultBaseUrl: string;
	defaultModel: string;
	label: string;
	subscription?: boolean;
}

export interface ModelPreset {
	id: string;
	label: string;
}

export const OPENAI_MODELS: ModelPreset[] = [
	{ id: 'gpt-5.5', label: 'GPT-5.5 — Flagship agentic coding & reasoning' },
	{ id: 'gpt-5.5-pro', label: 'GPT-5.5 Pro — Extended compute' },
	{ id: 'gpt-5.4', label: 'GPT-5.4 — General purpose' },
	{ id: 'gpt-5.4-mini', label: 'GPT-5.4 Mini — Fast & cost-effective' },
	{ id: 'gpt-5.4-nano', label: 'GPT-5.4 Nano — Ultra-low latency' },
	{ id: 'gpt-5.3-codex', label: 'GPT-5.3 Codex — Agentic software engineering' },
	{ id: 'gpt-5.2-codex', label: 'GPT-5.2 Codex' },
	{ id: 'o3', label: 'o3 — Deep reasoning' },
	{ id: 'o4-mini', label: 'o4-mini — Fast reasoning' },
	{ id: 'gpt-4.1', label: 'GPT-4.1' },
	{ id: 'gpt-4.1-mini', label: 'GPT-4.1 Mini' }
];

export const ANTHROPIC_MODELS: ModelPreset[] = [
	{ id: 'claude-sonnet-5-5', label: 'Claude Sonnet 5.5 — Balanced flagship' },
	{ id: 'claude-opus-5-5', label: 'Claude Opus 5.5 — Frontier reasoning & coding' },
	{ id: 'claude-haiku-5-5', label: 'Claude Haiku 5.5 — Fast & light' },
	{ id: 'sonnet', label: 'sonnet — Latest Sonnet alias (CLI)' },
	{ id: 'opus', label: 'opus — Latest Opus alias (CLI)' },
	{ id: 'haiku', label: 'haiku — Latest Haiku alias (CLI)' },
	{ id: 'fable', label: 'fable — Claude Code flagship alias (CLI)' },
	{ id: 'claude-opus-4-8', label: 'Claude Opus 4.8' },
	{ id: 'claude-sonnet-4-6', label: 'Claude Sonnet 4.6' },
	{ id: 'claude-haiku-4-5', label: 'Claude Haiku 4.5' }
];

export const MODELS_BY_KIND: Record<ProviderKind, ModelPreset[]> = {
	claude_cli: ANTHROPIC_MODELS,
	anthropic_messages: ANTHROPIC_MODELS,
	codex_cli: OPENAI_MODELS,
	openai_chat: OPENAI_MODELS,
	openai_responses: OPENAI_MODELS,
	custom: [...OPENAI_MODELS, ...ANTHROPIC_MODELS]
};

export const BUILT_INS: BuiltIn[] = [
	{
		name: 'claude-cli',
		kind: 'claude_cli',
		defaultBaseUrl: 'claude',
		defaultModel: 'claude-sonnet-5-5',
		label: 'Claude Code CLI (Claude Pro/Max/Team subscription — no API key)',
		subscription: true
	},
	{
		name: 'codex-cli',
		kind: 'codex_cli',
		defaultBaseUrl: 'codex',
		defaultModel: 'gpt-5.5',
		label: 'Codex CLI (ChatGPT Plus/Pro/Team subscription — no API key)',
		subscription: true
	},
	{
		name: 'openai',
		kind: 'openai_chat',
		defaultBaseUrl: 'https://api.openai.com/v1',
		defaultModel: 'gpt-5.5',
		label: 'OpenAI (Chat Completions API)'
	},
	{
		name: 'openai-responses',
		kind: 'openai_responses',
		defaultBaseUrl: 'https://api.openai.com/v1',
		defaultModel: 'gpt-5.5',
		label: 'OpenAI (Responses API)'
	},
	{
		name: 'anthropic',
		kind: 'anthropic_messages',
		defaultBaseUrl: 'https://api.anthropic.com/v1',
		defaultModel: 'claude-sonnet-5-5',
		label: 'Anthropic (Messages API)'
	}
];

export function modelsForProvider(
	providerName: string,
	customs?: Record<string, ProviderConfig>
): ModelPreset[] {
	const custom = customs?.[providerName];
	if (custom) {
		const base = MODELS_BY_KIND[custom.kind] ?? OPENAI_MODELS;
		if (custom.defaultModel && !base.some((m) => m.id === custom.defaultModel)) {
			return [{ id: custom.defaultModel, label: `${custom.defaultModel} (custom default)` }, ...base];
		}
		return base;
	}
	const builtin = BUILT_INS.find((b) => b.name === providerName);
	if (builtin) {
		return MODELS_BY_KIND[builtin.kind];
	}
	return [...OPENAI_MODELS, ...ANTHROPIC_MODELS];
}

export function defaultModelForProvider(
	providerName: string,
	customs?: Record<string, ProviderConfig>
): string {
	const custom = customs?.[providerName];
	if (custom?.defaultModel) return custom.defaultModel;
	const builtin = BUILT_INS.find((b) => b.name === providerName);
	if (builtin) return builtin.defaultModel;
	return 'gpt-5.5';
}

const ORCHESTRATOR_BASE: string =
	(import.meta.env.VITE_COUNCIL_API as string | undefined) ?? '';

export interface ProvidersView {
	path: string;
	providers: Record<string, ProviderConfig>;
}

/** Fetch the providers file from the orchestrator. */
export async function fetchProviders(): Promise<ProvidersView> {
	const res = await fetch(`${ORCHESTRATOR_BASE}/api/providers`);
	if (!res.ok) {
		const text = await res.text();
		throw new Error(`fetch providers failed: ${res.status} ${text}`);
	}
	const raw = (await res.json()) as {
		path: string;
		providers: Record<
			string,
			{ kind: ProviderKind; base_url: string; api_key: string; default_model: string }
		>;
	};
	const out: Record<string, ProviderConfig> = {};
	for (const [name, e] of Object.entries(raw.providers ?? {})) {
		out[name] = {
			name,
			kind: e.kind,
			baseUrl: e.base_url,
			apiKey: e.api_key,
			defaultModel: e.default_model
		};
	}
	return { path: raw.path, providers: out };
}

/** Upsert a provider. Writes to providers.toml via the orchestrator. */
export async function upsertProvider(p: ProviderConfig): Promise<{ path: string }> {
	const res = await fetch(`${ORCHESTRATOR_BASE}/api/providers`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({
			name: p.name,
			kind: p.kind,
			base_url: p.baseUrl,
			api_key: p.apiKey,
			default_model: p.defaultModel
		})
	});
	if (!res.ok) {
		const text = await res.text();
		throw new Error(`upsert failed: ${res.status} ${text}`);
	}
	return res.json();
}

/** Remove a provider. */
export async function deleteProvider(name: string): Promise<void> {
	const res = await fetch(`${ORCHESTRATOR_BASE}/api/providers/${encodeURIComponent(name)}`, {
		method: 'DELETE'
	});
	if (!res.ok) {
		const text = await res.text();
		throw new Error(`delete failed: ${res.status} ${text}`);
	}
}

export function kindLabel(kind: ProviderKind): string {
	switch (kind) {
		case 'openai_chat':
			return 'OpenAI Chat Completions';
		case 'openai_responses':
			return 'OpenAI Responses';
		case 'anthropic_messages':
			return 'Anthropic Messages';
		case 'claude_cli':
			return 'Claude Code CLI (Subscription)';
		case 'codex_cli':
			return 'Codex CLI (Subscription)';
		case 'custom':
			return 'Custom (OpenAI-compatible)';
	}
}

export function isCliKind(kind: ProviderKind): boolean {
	return kind === 'claude_cli' || kind === 'codex_cli';
}

export function envVarsFor(p: ProviderConfig): string[] {
	const upper = p.name.toUpperCase();
	const lines = [
		`COUNCIL_PROVIDER_${upper}_KIND=${p.kind}`,
		`COUNCIL_PROVIDER_${upper}_BASE_URL=${p.baseUrl}`,
		`COUNCIL_PROVIDER_${upper}_MODEL=${p.defaultModel}`
	];
	if (!isCliKind(p.kind)) {
		lines.splice(2, 0, `COUNCIL_PROVIDER_${upper}_API_KEY=${p.apiKey || '<set your key>'}`);
	}
	return lines;
}

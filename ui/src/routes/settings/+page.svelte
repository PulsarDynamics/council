<script lang="ts">
	import { accentOf } from '$lib/agentColors';
	import { listAgents, swapProvider, type AgentDto } from '$lib/api';
	import {
		BUILT_INS,
		MODELS_BY_KIND,
		defaultModelForProvider,
		deleteProvider,
		envVarsFor,
		fetchProviders,
		isCliKind,
		kindLabel,
		modelsForProvider,
		upsertProvider,
		type ProviderConfig,
		type ProviderKind,
		type ProvidersView
	} from '$lib/providers';

	let view = $state<ProvidersView | null>(null);
	let agents: AgentDto[] = $state([]);
	let loadError = $state('');
	let saving = $state(false);
	let swapNotice = $state('');
	let swapError = $state('');

	// Bulk swap controls ("Swap All Agents")
	let bulkProvider = $state('claude-cli');
	let bulkModel = $state('claude-sonnet-5-5');
	let swappingAll = $state(false);

	// Per-agent draft selections
	let agentDraftProvider: Record<string, string> = $state({});
	let agentDraftModel: Record<string, string> = $state({});
	let swappingAgent: Record<string, boolean> = $state({});

	// New-provider form
	let formName = $state('');
	let formKind: ProviderKind = $state('claude_cli');
	let formBaseUrl = $state('claude');
	let formApiKey = $state('');
	let formModel = $state('claude-sonnet-5-5');
	let formError = $state('');

	const allProviderOptions = $derived.by(() => {
		const builtIns = BUILT_INS.map((b) => ({
			name: b.name,
			label: `${b.name} — ${b.label}`
		}));
		const customs = view
			? Object.values(view.providers)
					.sort((a, b) => a.name.localeCompare(b.name))
					.map((c) => ({
						name: c.name,
						label: `${c.name} — ${kindLabel(c.kind)} (${c.defaultModel})`
					}))
			: [];
		return [...builtIns, ...customs];
	});

	const bulkModelPresets = $derived.by(() =>
		modelsForProvider(bulkProvider, view ? view.providers : undefined)
	);

	const formModelPresets = $derived(MODELS_BY_KIND[formKind] ?? []);

	$effect(() => {
		void refresh();
	});

	async function refresh() {
		loadError = '';
		try {
			const [provView, agentList] = await Promise.all([
				fetchProviders(),
				listAgents().catch(() => [] as AgentDto[])
			]);
			view = provView;
			agents = agentList;
			for (const a of agentList) {
				if (!agentDraftProvider[a.name]) agentDraftProvider[a.name] = a.provider;
				if (!agentDraftModel[a.name]) agentDraftModel[a.name] = a.model;
			}
		} catch (e) {
			loadError = e instanceof Error ? e.message : String(e);
			view = null;
		}
	}

	function onBulkProviderChange(nextProvider: string) {
		bulkProvider = nextProvider;
		bulkModel = defaultModelForProvider(nextProvider, view?.providers);
	}

	function onAgentProviderChange(agentName: string, nextProvider: string) {
		agentDraftProvider[agentName] = nextProvider;
		agentDraftModel[agentName] = defaultModelForProvider(nextProvider, view?.providers);
	}

	function onFormKindChange(nextKind: ProviderKind) {
		formKind = nextKind;
		if (nextKind === 'claude_cli') {
			formBaseUrl = 'claude';
			formModel = 'claude-sonnet-5-5';
			formApiKey = '';
		} else if (nextKind === 'codex_cli') {
			formBaseUrl = 'codex';
			formModel = 'gpt-5.5';
			formApiKey = '';
		} else if (nextKind === 'anthropic_messages') {
			formBaseUrl = 'https://api.anthropic.com/v1';
			formModel = 'claude-sonnet-5-5';
		} else {
			formBaseUrl = 'https://api.openai.com/v1';
			formModel = 'gpt-5.5';
		}
	}

	async function handleBulkSwap() {
		if (swappingAll) return;
		swappingAll = true;
		swapError = '';
		swapNotice = '';
		try {
			const res = await swapProvider({
				agent: '*',
				provider: bulkProvider,
				model: bulkModel.trim() || undefined,
				reason: 'bulk swap from settings'
			});
			swapNotice = res.message;
			const updated = await listAgents();
			agents = updated;
			for (const a of updated) {
				agentDraftProvider[a.name] = a.provider;
				agentDraftModel[a.name] = a.model;
			}
		} catch (e) {
			swapError = e instanceof Error ? e.message : String(e);
		} finally {
			swappingAll = false;
		}
	}

	async function handleSingleSwap(agentName: string) {
		if (swappingAgent[agentName]) return;
		swappingAgent[agentName] = true;
		swapError = '';
		swapNotice = '';
		try {
			const provider = agentDraftProvider[agentName] || 'openai';
			const model = (agentDraftModel[agentName] || '').trim();
			const res = await swapProvider({
				agent: agentName,
				provider,
				model: model || undefined,
				reason: 'manual swap from settings'
			});
			swapNotice = res.message;
			const updated = await listAgents();
			agents = updated;
			for (const a of updated) {
				agentDraftProvider[a.name] = a.provider;
				agentDraftModel[a.name] = a.model;
			}
		} catch (e) {
			swapError = e instanceof Error ? e.message : String(e);
		} finally {
			swappingAgent[agentName] = false;
		}
	}

	function customsList(): ProviderConfig[] {
		if (!view) return [];
		return Object.values(view.providers).sort((a, b) => a.name.localeCompare(b.name));
	}

	async function addNew(event: Event) {
		event.preventDefault();
		formError = '';
		const name = formName.trim();
		if (!name) {
			formError = 'Name is required';
			return;
		}
		if (!/^[a-z0-9_-]+$/i.test(name)) {
			formError = 'Name must be letters, digits, _, or -';
			return;
		}
		const fallbackBase =
			formKind === 'claude_cli'
				? 'claude'
				: formKind === 'codex_cli'
					? 'codex'
					: formKind === 'anthropic_messages'
						? 'https://api.anthropic.com/v1'
						: 'https://api.openai.com/v1';
		const fallbackModel =
			formKind === 'claude_cli' || formKind === 'anthropic_messages'
				? 'claude-sonnet-5-5'
				: 'gpt-5.5';
		const p: ProviderConfig = {
			name,
			kind: formKind,
			baseUrl: formBaseUrl.trim() || fallbackBase,
			apiKey: isCliKind(formKind) ? '' : formApiKey.trim(),
			defaultModel: formModel.trim() || fallbackModel
		};
		saving = true;
		try {
			await upsertProvider(p);
			formName = '';
			formApiKey = '';
			await refresh();
		} catch (e) {
			formError = e instanceof Error ? e.message : String(e);
		} finally {
			saving = false;
		}
	}

	async function del(name: string) {
		saving = true;
		try {
			await deleteProvider(name);
			await refresh();
		} catch (e) {
			loadError = e instanceof Error ? e.message : String(e);
		} finally {
			saving = false;
		}
	}
</script>

<svelte:head>
	<title>Settings · Council</title>
</svelte:head>

<main class="mx-auto h-[calc(100vh-3.5rem)] max-w-4xl overflow-y-auto px-6 py-8">
	<header class="mb-6 flex items-start justify-between gap-4">
		<div>
			<h2 class="font-mono text-[12px] font-semibold tracking-[0.18em] uppercase">
				LLM Providers, Subscription CLIs & Models
			</h2>
			<p class="text-muted-foreground mt-1 font-mono text-[11px] leading-relaxed">
				Use <code class="bg-muted rounded px-1 text-[10px]">claude-cli</code> (Claude Code) or
				<code class="bg-muted rounded px-1 text-[10px]">codex-cli</code> (OpenAI Codex) to run agents
				directly on your Claude Pro/Max or ChatGPT Plus/Pro subscription without API keys, or connect
				OpenAI, Anthropic, and custom endpoints via
				<code class="bg-muted rounded px-1 text-[10px]">providers.toml</code>.
			</p>
		</div>
		{#if view}
			<code
				class="bg-muted text-muted-foreground shrink-0 rounded px-1.5 py-0.5 font-mono text-[10px]"
			>
				{view.path}
			</code>
		{/if}
	</header>

	{#if loadError}
		<p class="text-destructive mb-4 font-mono text-[11px]">{loadError}</p>
	{/if}

	<!-- Live Agent Provider & Model Switcher -->
	<section class="mb-8">
		<div class="mb-3 flex flex-wrap items-center justify-between gap-2">
			<h3
				class="text-muted-foreground font-mono text-[11px] font-semibold tracking-[0.18em] uppercase"
			>
				Agent Runtime Assignment ({agents.length} agents)
			</h3>
			{#if swapNotice}
				<span class="text-emerald-400 font-mono text-[11px]">{swapNotice}</span>
			{/if}
			{#if swapError}
				<span class="text-destructive font-mono text-[11px]">{swapError}</span>
			{/if}
		</div>

		<!-- Swap All Agents quick bar -->
		<div class="border-primary/40 bg-primary/8 mb-3 rounded-md border p-3.5">
			<div class="mb-2 flex items-center justify-between">
				<span class="text-primary font-mono text-[11px] font-semibold uppercase tracking-wider">
					Swap All Agents at Once
				</span>
				<span class="text-muted-foreground font-mono text-[10px]">
					Switches every running Council agent live via council:control
				</span>
			</div>
			<div class="grid gap-2 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto]">
				<select
					aria-label="Bulk provider"
					value={bulkProvider}
					onchange={(e) => onBulkProviderChange((e.currentTarget as HTMLSelectElement).value)}
					class="border-border bg-background rounded border px-2.5 py-1.5 font-mono text-xs"
				>
					{#each allProviderOptions as opt (opt.name)}
						<option value={opt.name}>{opt.label}</option>
					{/each}
				</select>

				<div class="flex gap-1.5">
					<select
						aria-label="Bulk model preset"
						value={bulkModel}
						onchange={(e) => (bulkModel = (e.currentTarget as HTMLSelectElement).value)}
						class="border-border bg-background min-w-0 flex-1 rounded border px-2.5 py-1.5 font-mono text-xs"
					>
						{#each bulkModelPresets as m (m.id)}
							<option value={m.id}>{m.label}</option>
						{/each}
					</select>
					<input
						type="text"
						aria-label="Custom bulk model ID"
						bind:value={bulkModel}
						placeholder="or type model ID…"
						class="border-border bg-background w-36 rounded border px-2 py-1.5 font-mono text-xs"
					/>
				</div>

				<button
					type="button"
					disabled={swappingAll || agents.length === 0}
					onclick={() => void handleBulkSwap()}
					class="bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 rounded px-3.5 py-1.5 font-mono text-xs font-semibold transition-opacity"
				>
					{swappingAll ? 'Swapping…' : 'Apply to All Agents'}
				</button>
			</div>
		</div>

		{#if agents.length > 0}
			<ul class="divide-border border-border bg-card/30 divide-y rounded-md border">
				{#each agents as agent (agent.name)}
					{@const draftProv = agentDraftProvider[agent.name] ?? agent.provider}
					{@const draftMod = agentDraftModel[agent.name] ?? agent.model}
					{@const presets = modelsForProvider(draftProv, view?.providers)}
					<li class="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2.5">
						<div class="min-w-[160px]">
							<div class="flex items-center gap-2 font-mono text-xs font-semibold">
								<span style="color: {accentOf(agent.name)}">{agent.name}</span>
								{#if agent.sandbox_enabled}
									<span class="border-border bg-muted text-muted-foreground rounded border px-1 py-px text-[9px] uppercase">
										sbx
									</span>
								{/if}
							</div>
							<div class="text-muted-foreground font-mono text-[10px]">
								active: <strong class="text-foreground">{agent.provider}</strong> · {agent.model}
							</div>
						</div>

						<div class="flex flex-wrap items-center gap-1.5">
							<select
								aria-label={`Provider for ${agent.name}`}
								value={draftProv}
								onchange={(e) =>
									onAgentProviderChange(agent.name, (e.currentTarget as HTMLSelectElement).value)}
								class="border-border bg-background rounded border px-2 py-1 font-mono text-[11px]"
							>
								{#each allProviderOptions as opt (opt.name)}
									<option value={opt.name}>{opt.name}</option>
								{/each}
							</select>

							<select
								aria-label={`Model preset for ${agent.name}`}
								value={draftMod}
								onchange={(e) =>
									(agentDraftModel[agent.name] = (e.currentTarget as HTMLSelectElement).value)}
								class="border-border bg-background max-w-[230px] rounded border px-2 py-1 font-mono text-[11px]"
							>
								{#each presets as m (m.id)}
									<option value={m.id}>{m.id}</option>
								{/each}
							</select>

							<input
								type="text"
								aria-label={`Custom model for ${agent.name}`}
								bind:value={agentDraftModel[agent.name]}
								class="border-border bg-background w-36 rounded border px-2 py-1 font-mono text-[11px]"
							/>

							<button
								type="button"
								disabled={swappingAgent[agent.name]}
								onclick={() => void handleSingleSwap(agent.name)}
								class="border-border bg-secondary text-secondary-foreground hover:bg-primary hover:text-primary-foreground rounded border px-2.5 py-1 font-mono text-[11px] font-semibold transition-colors"
							>
								{swappingAgent[agent.name] ? '…' : 'Swap'}
							</button>
						</div>
					</li>
				{/each}
			</ul>
		{/if}
	</section>

	<section class="mb-8">
		<h3
			class="text-muted-foreground mb-3 font-mono text-[11px] font-semibold tracking-[0.18em] uppercase"
		>
			Built-in Providers ({BUILT_INS.length})
		</h3>
		<ul class="space-y-2">
			{#each BUILT_INS as b (b.name)}
				<li
					class="border-border bg-card/40 flex items-start justify-between gap-3 rounded-md border p-3"
				>
					<div class="min-w-0 flex-1">
						<div class="flex items-center gap-2 font-mono text-[12px] font-medium">
							<span>{b.name}</span>
							{#if b.subscription}
								<span class="bg-primary/15 text-primary rounded px-1.5 py-0.5 text-[9px] font-semibold uppercase">
									subscription cli
								</span>
							{/if}
						</div>
						<div class="text-muted-foreground mt-0.5 font-mono text-[10px]">
							{b.label}
						</div>
						<div class="text-muted-foreground/70 mt-0.5 font-mono text-[10px]">
							{b.subscription ? `binary: ${b.defaultBaseUrl}` : b.defaultBaseUrl} · default model:
							<strong class="text-foreground">{b.defaultModel}</strong>
						</div>
					</div>
					<span
						class="bg-emerald-500/10 text-emerald-400 rounded px-2 py-0.5 font-mono text-[10px] font-semibold tracking-wide uppercase"
					>
						ready
					</span>
				</li>
			{/each}
		</ul>
	</section>

	<section class="mb-8">
		<h3
			class="text-muted-foreground mb-3 font-mono text-[11px] font-semibold tracking-[0.18em] uppercase"
		>
			Custom Providers ({customsList().length})
		</h3>
		{#if !view}
			<p class="text-muted-foreground font-mono text-[11px]">Loading…</p>
		{:else if customsList().length === 0}
			<p class="text-muted-foreground font-mono text-[11px]">None yet. Add one below.</p>
		{:else}
			<ul class="space-y-2">
				{#each customsList() as c (c.name)}
					<li class="border-border bg-card/40 space-y-2 rounded-md border p-3">
						<div class="flex items-start justify-between gap-2">
							<div class="min-w-0 flex-1">
								<div class="font-mono text-[12px] font-medium">{c.name}</div>
								<div class="text-muted-foreground mt-0.5 font-mono text-[10px]">
									{kindLabel(c.kind)}
								</div>
							</div>
							<button
								type="button"
								disabled={saving}
								class="text-destructive hover:text-destructive/80 font-mono text-[11px] underline disabled:opacity-50"
								onclick={() => del(c.name)}>remove</button
							>
						</div>
						<div class="text-muted-foreground/70 font-mono text-[10px]">
							{c.baseUrl} · {c.defaultModel}
						</div>
						<details class="text-muted-foreground font-mono text-[10px]">
							<summary class="cursor-pointer">env-var equivalent</summary>
							<pre
								class="bg-muted/60 mt-1 overflow-x-auto rounded p-2 font-mono text-[10px]">{envVarsFor(c).join('\n')}</pre>
						</details>
					</li>
				{/each}
			</ul>
		{/if}
	</section>

	<section class="mb-8">
		<h3
			class="text-muted-foreground mb-3 font-mono text-[11px] font-semibold tracking-[0.18em] uppercase"
		>
			Add Custom Provider Profile
		</h3>
		<form onsubmit={addNew} class="space-y-2">
			<input
				class="border-border bg-input/40 focus:border-primary/60 w-full rounded-md border px-2 py-1.5 font-mono text-[12px] focus:outline-none"
				placeholder="provider name (e.g. 'claude-opus', 'codex-pro', 'groq', 'ollama')"
				bind:value={formName}
			/>
			<select
				class="border-border bg-input/40 w-full rounded-md border px-2 py-1.5 text-[12px]"
				value={formKind}
				onchange={(e) => onFormKindChange((e.currentTarget as HTMLSelectElement).value as ProviderKind)}
			>
				<option value="claude_cli">Claude Code CLI (Subscription — no API key)</option>
				<option value="codex_cli">Codex CLI (Subscription — no API key)</option>
				<option value="openai_chat">OpenAI Chat Completions</option>
				<option value="openai_responses">OpenAI Responses</option>
				<option value="anthropic_messages">Anthropic Messages</option>
				<option value="custom">Custom (OpenAI-compatible)</option>
			</select>
			<input
				class="border-border bg-input/40 w-full rounded-md border px-2 py-1.5 font-mono text-[12px]"
				placeholder={isCliKind(formKind)
					? 'CLI binary name or path (default: claude or codex)'
					: 'base url (e.g. https://api.openai.com/v1)'}
				bind:value={formBaseUrl}
			/>
			{#if !isCliKind(formKind)}
				<input
					class="border-border bg-input/40 w-full rounded-md border px-2 py-1.5 font-mono text-[12px]"
					type="password"
					placeholder="api key (kept in providers.toml)"
					bind:value={formApiKey}
				/>
			{:else}
				<p class="text-muted-foreground font-mono text-[10px]">
					Authenticates via your local <code class="text-foreground">{formKind === 'claude_cli' ? 'claude auth' : 'codex login'}</code> subscription — no API key needed.
				</p>
			{/if}
			<div class="grid gap-2 sm:grid-cols-2">
				<select
					aria-label="Model preset"
					value={formModel}
					onchange={(e) => (formModel = (e.currentTarget as HTMLSelectElement).value)}
					class="border-border bg-input/40 rounded-md border px-2 py-1.5 font-mono text-[12px]"
				>
					{#each formModelPresets as m (m.id)}
						<option value={m.id}>{m.label}</option>
					{/each}
				</select>
				<input
					class="border-border bg-input/40 w-full rounded-md border px-2 py-1.5 font-mono text-[12px]"
					placeholder="default model ID"
					bind:value={formModel}
				/>
			</div>
			{#if formError}
				<p class="text-destructive font-mono text-[11px]">{formError}</p>
			{/if}
			<button
				type="submit"
				disabled={saving}
				class="bg-primary text-primary-foreground hover:bg-primary/90 w-full rounded-md px-3 py-1.5 font-mono text-[12px] font-semibold disabled:opacity-50"
			>
				Add provider
			</button>
		</form>
	</section>
</main>

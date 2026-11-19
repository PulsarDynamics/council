<script lang="ts">
	import { onMount } from 'svelte';
	import { createProject, listProjects } from '$lib/api';
	import { createCompanyDemoBundle } from '$lib/companyMock';
	import KnowledgePanel from '$lib/components/KnowledgePanel.svelte';
	import { afterInteractionValidation } from '$lib/formValidation';
	import type { Project, SearchHit, SourceSummary } from '$lib/types';

	let projects: Project[] = $state([]);
	let demoMode = $state(false);
	let loadError = $state('');
	let demoSources: SourceSummary[] = $state([]);
	let demoHits: SearchHit[] = $state([]);

	let showNewProject = $state(false);
	let projectName = $state('');
	let projectIdea = $state('');
	let creating = $state(false);
	let createError = $state('');

	async function loadLive() {
		loadError = '';
		try {
			projects = await listProjects();
			demoMode = false;
		} catch (e) {
			const bundle = createCompanyDemoBundle();
			demoMode = true;
			loadError = e instanceof Error ? e.message : String(e);
			projects = [bundle.project];
			demoSources = bundle.sources;
			demoHits = bundle.searchHits;
		}
	}

	onMount(() => {
		void loadLive();
	});

	async function handleCreateProject(e: SubmitEvent) {
		e.preventDefault();
		const form = e.currentTarget as HTMLFormElement;
		if (!form.reportValidity() || creating) return;
		createError = '';

		if (demoMode) {
			const id = crypto.randomUUID();
			projects = [
				{
					id,
					name: projectName.trim(),
					idea: projectIdea.trim(),
					repo_path: null,
					base_branch: 'main',
					qdrant_collection: `project_${id.slice(0, 8)}`,
					created_at: new Date().toISOString(),
					updated_at: new Date().toISOString()
				},
				...projects
			];
			projectName = '';
			projectIdea = '';
			showNewProject = false;
			return;
		}

		creating = true;
		try {
			const created = await createProject({
				name: projectName.trim(),
				idea: projectIdea.trim()
			});
			projects = [created, ...projects];
			projectName = '';
			projectIdea = '';
			showNewProject = false;
		} catch (e2) {
			createError = e2 instanceof Error ? e2.message : String(e2);
		} finally {
			creating = false;
		}
	}
</script>

<svelte:head>
	<title>Knowledge Base · Council</title>
</svelte:head>

<main class="mx-auto max-w-[1440px] space-y-4 px-4 py-5">
	<header class="border-border bg-card/40 flex flex-wrap items-center justify-between gap-3 rounded-lg border px-4 py-3">
		<div>
			<h2 class="font-mono text-sm font-semibold tracking-wide">
				Shared Vector Knowledge Base (Qdrant Hybrid RRF + MaxSim)
			</h2>
			<p class="text-muted-foreground mt-0.5 text-xs">
				Index docs per project collection or into <code class="font-mono">company_kb</code> and inspect page/line citations.
			</p>
		</div>

		<div class="flex items-center gap-2">
			{#if demoMode}
				<button
					type="button"
					onclick={() => void loadLive()}
					class="border-border text-muted-foreground hover:text-foreground rounded border px-2.5 py-1 font-mono text-[11px]"
				>
					Reconnect Live API
				</button>
			{/if}
			<button
				type="button"
				onclick={() => (showNewProject = !showNewProject)}
				class="bg-primary text-primary-foreground hover:opacity-90 rounded px-3 py-1.5 font-mono text-xs font-semibold transition-opacity"
			>
				{showNewProject ? 'Close' : '+ New Project Collection'}
			</button>
		</div>
	</header>

	{#if demoMode}
		<div class="border-border bg-card/50 text-muted-foreground rounded border px-3.5 py-2 font-mono text-xs">
			Offline demo preview ({loadError}). Start PostgreSQL + Qdrant + orchestrator to query live collections.
		</div>
	{/if}

	{#if showNewProject}
		<form
			novalidate
			use:afterInteractionValidation
			onsubmit={handleCreateProject}
			class="border-border bg-card/40 grid gap-3 rounded-lg border p-4 md:grid-cols-[240px_minmax(0,1fr)_auto]"
		>
			<div>
				<label for="kb-proj-name" class="text-muted-foreground block font-mono text-[10px]">
					Project Name
				</label>
				<input
					id="kb-proj-name"
					type="text"
					required
					minlength={2}
					data-error="kb-proj-name-err"
					bind:value={projectName}
					placeholder="Telemetry v2"
					class="border-input bg-background mt-1 w-full rounded border px-2.5 py-1.5 text-xs focus:outline-none"
				/>
				<p id="kb-proj-name-err" class="field-error">
					<span role="img" aria-label="Error">⚠</span> Enter at least 2 characters.
				</p>
			</div>

			<div>
				<label for="kb-proj-idea" class="text-muted-foreground block font-mono text-[10px]">
					Scope / Description
				</label>
				<input
					id="kb-proj-idea"
					type="text"
					required
					minlength={4}
					data-error="kb-proj-idea-err"
					bind:value={projectIdea}
					placeholder="Service specs, RFCs, and API references"
					class="border-input bg-background mt-1 w-full rounded border px-2.5 py-1.5 text-xs focus:outline-none"
				/>
				<p id="kb-proj-idea-err" class="field-error">
					<span role="img" aria-label="Error">⚠</span> Enter at least 4 characters.
				</p>
			</div>

			<div class="flex items-end">
				<button
					type="submit"
					disabled={creating}
					class="bg-secondary text-secondary-foreground hover:bg-primary hover:text-primary-foreground rounded px-3.5 py-1.5 font-mono text-xs font-semibold transition-colors"
				>
					{creating ? 'Creating…' : 'Create'}
				</button>
			</div>

			{#if createError}
				<p role="alert" class="text-rose-300 font-mono text-xs md:col-span-3">{createError}</p>
			{/if}
		</form>
	{/if}

	<KnowledgePanel {projects} {demoMode} {demoSources} {demoHits} />
</main>

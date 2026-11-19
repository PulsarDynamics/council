<script lang="ts">
	import { onDestroy, onMount, tick } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { accentOf } from '$lib/agentColors';
	import {
		getWorkflow,
		listProjects,
		listWorkflowArtifacts,
		listWorkflowCheckpoints,
		listWorkflowInterrupts,
		listWorkflows,
		resumeWorkflow,
		startWorkflow,
		subscribeToEvents,
		type StreamSource
	} from '$lib/api';
	import { cn } from '$lib/cn';
	import { createCompanyDemoBundle } from '$lib/companyMock';
	import ArtifactViewer from '$lib/components/ArtifactViewer.svelte';
	import InterruptGate from '$lib/components/InterruptGate.svelte';
	import KnowledgePanel from '$lib/components/KnowledgePanel.svelte';
	import WorkflowGraph from '$lib/components/WorkflowGraph.svelte';
	import { afterInteractionValidation } from '$lib/formValidation';
	import type {
		ArtifactRecord,
		HumanInterruptRecord,
		Project,
		ResumeWorkflowRequest,
		SearchHit,
		SourceSummary,
		WorkflowCheckpointRecord,
		WorkflowRunRecord,
		WorkflowStage
	} from '$lib/types';
	import { isWorkflowEvent } from '$lib/types';

	type DetailTab = 'artifacts' | 'knowledge' | 'checkpoints';

	const TABS: { id: DetailTab; label: string }[] = [
		{ id: 'artifacts', label: 'Artifacts' },
		{ id: 'knowledge', label: 'Project KB' },
		{ id: 'checkpoints', label: 'Checkpoints & Worktrees' }
	];

	let projects: Project[] = $state([]);
	let runs: WorkflowRunRecord[] = $state([]);
	let selectedRunId: string | null = $state(null);
	let checkpoints: WorkflowCheckpointRecord[] = $state([]);
	let artifacts: ArtifactRecord[] = $state([]);
	let interrupts: HumanInterruptRecord[] = $state([]);

	let loadingList = $state(true);
	let loadingDetails = $state(false);
	let loadError = $state('');
	let demoMode = $state(false);
	let streamSource: StreamSource | 'connecting' = $state('connecting');

	// Demo buffers (only populated in offline/demo mode)
	let demoCheckpointsByRun: Record<string, WorkflowCheckpointRecord[]> = $state({});
	let demoArtifactsByRun: Record<string, ArtifactRecord[]> = $state({});
	let demoInterruptsByRun: Record<string, HumanInterruptRecord[]> = $state({});
	let demoSources: SourceSummary[] = $state([]);
	let demoHits: SearchHit[] = $state([]);

	// New run launcher state
	let showNewRun = $state(false);
	let projectMode: 'new' | 'existing' = $state('new');
	let existingProjectId = $state('');
	let newProjectName = $state('');
	let newIdea = $state('');
	let newRepoPath = $state('');
	let newBaseBranch = $state('main');
	let newMaxRetries = $state(3);
	let startingRun = $state(false);
	let startRunError = $state('');

	// Interrupt submission
	let resuming = $state(false);
	let resumeError = $state('');

	// Graph stage selection + tabs
	let selectedStage: WorkflowStage | null = $state(null);
	let activeTab: DetailTab = $state('artifacts');
	let tabRefs: Partial<Record<DetailTab, HTMLButtonElement>> = {};

	let streamHandle: ReturnType<typeof subscribeToEvents> | null = null;
	let refreshTimer: ReturnType<typeof setTimeout> | null = null;

	const selectedRun = $derived(runs.find((r) => r.id === selectedRunId) ?? null);
	const selectedProject = $derived(
		selectedRun ? projects.find((p) => p.id === selectedRun.project_id) ?? null : null
	);
	const pendingInterrupt = $derived(
		interrupts.find((i) => i.status === 'pending') ?? null
	);

	const visibleCheckpoints = $derived.by(() => {
		const ordered = [...checkpoints].sort((a, b) => b.seq - a.seq);
		if (!selectedStage) return ordered;
		return ordered.filter((c) => c.stage === selectedStage);
	});

	function activateDemoMode(reason?: string) {
		const bundle = createCompanyDemoBundle();
		demoMode = true;
		loadError = reason ?? '';
		projects = [bundle.project];
		runs = bundle.runs;
		demoCheckpointsByRun = bundle.checkpointsByRun;
		demoArtifactsByRun = bundle.artifactsByRun;
		demoInterruptsByRun = bundle.interruptsByRun;
		demoSources = bundle.sources;
		demoHits = bundle.searchHits;

		const queryRun = page.url.searchParams.get('run');
		const pick =
			queryRun && bundle.runs.some((r) => r.id === queryRun) ? queryRun : bundle.runs[0]?.id ?? null;
		if (pick) selectDemoRun(pick);
	}

	function selectDemoRun(id: string) {
		selectedRunId = id;
		selectedStage = null;
		resumeError = '';
		checkpoints = demoCheckpointsByRun[id] ?? [];
		artifacts = demoArtifactsByRun[id] ?? [];
		interrupts = demoInterruptsByRun[id] ?? [];
	}

	async function loadLiveWorkspace() {
		loadingList = true;
		loadError = '';
		try {
			const [projList, runList] = await Promise.all([listProjects(), listWorkflows()]);
			demoMode = false;
			projects = projList;
			runs = runList;
			if (!existingProjectId && projList.length > 0) {
				existingProjectId = projList[0].id;
			}
			const queryRun = page.url.searchParams.get('run');
			const targetId =
				queryRun && runList.some((r) => r.id === queryRun)
					? queryRun
					: selectedRunId && runList.some((r) => r.id === selectedRunId)
						? selectedRunId
						: runList[0]?.id ?? null;
			if (targetId) {
				await pickRun(targetId, false);
			} else {
				selectedRunId = null;
				checkpoints = [];
				artifacts = [];
				interrupts = [];
				showNewRun = true;
			}
		} catch (e) {
			const msg = e instanceof Error ? e.message : String(e);
			activateDemoMode(msg);
		} finally {
			loadingList = false;
		}
	}

	async function pickRun(id: string, syncUrl = true) {
		selectedStage = null;
		resumeError = '';
		if (demoMode) {
			selectDemoRun(id);
			return;
		}
		selectedRunId = id;
		if (syncUrl) {
			const url = new URL(page.url);
			url.searchParams.set('run', id);
			goto(url.pathname + url.search, { replaceState: true, noScroll: true });
		}
		await refreshRunDetails(id);
	}

	async function refreshRunDetails(id: string) {
		loadingDetails = true;
		try {
			const [run, cps, arts, ints] = await Promise.all([
				getWorkflow(id),
				listWorkflowCheckpoints(id),
				listWorkflowArtifacts(id),
				listWorkflowInterrupts(id)
			]);
			if (selectedRunId !== id) return;
			runs = runs.map((r) => (r.id === id ? run : r));
			checkpoints = cps;
			artifacts = arts;
			interrupts = ints;
		} catch (e) {
			loadError = e instanceof Error ? e.message : String(e);
		} finally {
			loadingDetails = false;
		}
	}

	function scheduleLiveRefresh(runId: string) {
		if (refreshTimer) clearTimeout(refreshTimer);
		refreshTimer = setTimeout(() => {
			if (!demoMode && selectedRunId === runId) {
				void refreshRunDetails(runId);
			}
		}, 250);
	}

	onMount(() => {
		const forceDemo = page.url.searchParams.get('demo') === '1';
		if (forceDemo) {
			activateDemoMode('Demo scenario requested via ?demo=1.');
			loadingList = false;
		} else {
			void loadLiveWorkspace();
		}

		streamHandle = subscribeToEvents(
			(env) => {
				if (streamSource !== 'orchestrator' || demoMode) return;
				if (!isWorkflowEvent(env)) return;
				const k = env.event.kind;
				if (k.type === 'workflow_started') {
					void listWorkflows()
						.then((list) => {
							runs = list;
						})
						.catch(() => {});
					return;
				}
				if ('run_id' in k && k.run_id === selectedRunId) {
					scheduleLiveRefresh(k.run_id);
				}
			},
			(s) => {
				streamSource = s;
			}
		);
	});

	onDestroy(() => {
		streamHandle?.close();
		if (refreshTimer) clearTimeout(refreshTimer);
	});

	async function handleStartRun(e: SubmitEvent) {
		e.preventDefault();
		const form = e.currentTarget as HTMLFormElement;
		if (!form.reportValidity() || startingRun) return;
		startRunError = '';

		if (demoMode) {
			const bundle = createCompanyDemoBundle();
			const synthetic = {
				...bundle.runs[0],
				id: crypto.randomUUID(),
				company_state: {
					...bundle.runs[0].company_state,
					idea: newIdea.trim() || bundle.runs[0].company_state.idea
				},
				created_at: new Date().toISOString(),
				updated_at: new Date().toISOString()
			};
			runs = [synthetic, ...runs];
			demoCheckpointsByRun[synthetic.id] = bundle.checkpointsByRun[bundle.runs[0].id] ?? [];
			demoArtifactsByRun[synthetic.id] = bundle.artifactsByRun[bundle.runs[0].id] ?? [];
			demoInterruptsByRun[synthetic.id] = bundle.interruptsByRun[bundle.runs[0].id] ?? [];
			selectDemoRun(synthetic.id);
			showNewRun = false;
			newProjectName = '';
			newIdea = '';
			return;
		}

		startingRun = true;
		try {
			const payload =
				projectMode === 'existing'
					? {
							project_id: existingProjectId,
							idea: newIdea.trim() || undefined,
							repo_path: newRepoPath.trim() || undefined,
							base_branch: newBaseBranch.trim() || undefined,
							max_retries: Number(newMaxRetries)
						}
					: {
							name: newProjectName.trim(),
							idea: newIdea.trim(),
							repo_path: newRepoPath.trim() || undefined,
							base_branch: newBaseBranch.trim() || undefined,
							max_retries: Number(newMaxRetries)
						};
			const created = await startWorkflow(payload);
			const projList = await listProjects();
			projects = projList;
			runs = [created, ...runs.filter((r) => r.id !== created.id)];
			showNewRun = false;
			newProjectName = '';
			newIdea = '';
			await pickRun(created.id);
		} catch (e2) {
			startRunError = e2 instanceof Error ? e2.message : String(e2);
		} finally {
			startingRun = false;
		}
	}

	async function handleResumeInterrupt(req: ResumeWorkflowRequest) {
		if (!selectedRun || !pendingInterrupt || resuming) return;
		resumeError = '';

		if (demoMode) {
			const nextRun: WorkflowRunRecord = {
				...selectedRun,
				updated_at: new Date().toISOString(),
				company_state: { ...selectedRun.company_state }
			};
			if (req.kind === 'prd_review') {
				nextRun.current_stage = req.approved ? 'architect' : 'prd_planner';
				nextRun.status = 'running';
				nextRun.company_state.prd_status = req.approved ? 'approved' : 'rejected';
				nextRun.company_state.human_feedback = req.feedback ?? null;
			} else if (req.kind === 'qa_escalation') {
				if (req.action === 'abort') {
					nextRun.current_stage = 'aborted';
					nextRun.status = 'aborted';
				} else {
					nextRun.current_stage = 'architect';
					nextRun.status = 'running';
					nextRun.retry_count = 0;
					nextRun.company_state.retry_count = 0;
					nextRun.company_state.human_feedback = req.guidance ?? null;
				}
			} else {
				nextRun.status = 'running';
			}
			const resolvedInts = interrupts.map((i) =>
				i.id === pendingInterrupt.id
					? { ...i, status: 'resolved', decision: req, resolved_at: new Date().toISOString() }
					: i
			);
			const addedCp: WorkflowCheckpointRecord = {
				id: crypto.randomUUID(),
				run_id: selectedRun.id,
				seq: (checkpoints[checkpoints.length - 1]?.seq ?? 0) + 1,
				stage: nextRun.current_stage,
				state_snapshot: { human_decision: req },
				created_at: new Date().toISOString()
			};
			runs = runs.map((r) => (r.id === nextRun.id ? nextRun : r));
			interrupts = resolvedInts;
			demoInterruptsByRun[nextRun.id] = resolvedInts;
			checkpoints = [...checkpoints, addedCp];
			demoCheckpointsByRun[nextRun.id] = checkpoints;
			return;
		}

		resuming = true;
		try {
			const updated = await resumeWorkflow(selectedRun.id, req);
			runs = runs.map((r) => (r.id === updated.id ? updated : r));
			await refreshRunDetails(updated.id);
		} catch (e) {
			resumeError = e instanceof Error ? e.message : String(e);
		} finally {
			resuming = false;
		}
	}

	function handleStageSelect(stage: WorkflowStage) {
		selectedStage = selectedStage === stage ? null : stage;
		activeTab = 'checkpoints';
	}

	async function selectTab(id: DetailTab, focusBtn = false) {
		activeTab = id;
		if (focusBtn) {
			await tick();
			const btn = tabRefs[id];
			btn?.focus();
			btn?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
		}
	}

	function handleTabKeydown(e: KeyboardEvent, idx: number) {
		let nextIdx: number | null = null;
		if (e.key === 'ArrowRight') nextIdx = (idx + 1) % TABS.length;
		else if (e.key === 'ArrowLeft') nextIdx = (idx - 1 + TABS.length) % TABS.length;
		else if (e.key === 'Home') nextIdx = 0;
		else if (e.key === 'End') nextIdx = TABS.length - 1;
		if (nextIdx === null) return;
		e.preventDefault();
		void selectTab(TABS[nextIdx].id, true);
	}

	function statusBadgeClasses(status: string): string {
		if (status === 'waiting_human') return 'border-primary/60 bg-primary/15 text-primary';
		if (status === 'completed') return 'border-emerald-500/40 bg-emerald-950/30 text-emerald-300';
		if (status === 'failed' || status === 'aborted') {
			return 'border-rose-500/40 bg-rose-950/30 text-rose-200';
		}
		return 'border-sky-500/40 bg-sky-950/25 text-sky-200';
	}

	function relativeTime(iso: string): string {
		try {
			const sec = Math.max(0, Math.floor((Date.now() - new Date(iso).getTime()) / 1000));
			if (sec < 60) return `${sec}s ago`;
			if (sec < 3600) return `${Math.floor(sec / 60)}m ago`;
			if (sec < 86400) return `${Math.floor(sec / 3600)}h ago`;
			return new Date(iso).toLocaleDateString();
		} catch {
			return iso;
		}
	}
</script>

<svelte:head>
	<title>AI Company · Council</title>
</svelte:head>

<main class="mx-auto max-w-[1600px] px-4 py-5">
	{#if demoMode}
		<div class="border-border bg-card/60 mb-4 flex flex-wrap items-center justify-between gap-3 rounded-lg border px-4 py-2.5 font-mono text-xs">
			<div class="flex flex-wrap items-center gap-2">
				<span class="bg-primary/20 text-primary rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase">
					Demo Preview
				</span>
				<span class="text-muted-foreground">
					Interactive sample runs shown ({loadError || 'offline'}). Pick a scenario:
				</span>
				{#each runs as demoRun (demoRun.id)}
					<button
						type="button"
						onclick={() => pickRun(demoRun.id)}
						class={cn(
							'rounded border px-2 py-0.5 text-[11px] transition-colors',
							selectedRunId === demoRun.id
								? 'border-primary bg-primary/15 text-foreground'
								: 'border-border text-muted-foreground hover:text-foreground'
						)}
					>
						{demoRun.current_stage}
					</button>
				{/each}
			</div>
			<button
				type="button"
				onclick={() => void loadLiveWorkspace()}
				class="border-border text-muted-foreground hover:text-foreground rounded border px-2.5 py-1 text-[11px] transition-colors"
			>
				Reconnect Live API
			</button>
		</div>
	{/if}

	<div class="grid gap-5 lg:grid-cols-[310px_minmax(0,1fr)]">
		<!-- Left Sidebar: Launcher & Workflow Runs -->
		<aside class="space-y-4">
			<div class="border-border bg-card/40 rounded-lg border p-3.5">
				<div class="flex items-center justify-between gap-2">
					<h2 class="text-muted-foreground font-mono text-[10px] font-semibold uppercase tracking-[0.18em]">
						AI Company Runs
					</h2>
					<button
						type="button"
						onclick={() => (showNewRun = !showNewRun)}
						class="bg-primary text-primary-foreground hover:opacity-90 rounded px-2.5 py-1 font-mono text-[11px] font-semibold transition-opacity"
					>
						{showNewRun ? 'Hide Form' : '+ New Run'}
					</button>
				</div>

				{#if showNewRun}
					<form
						novalidate
						use:afterInteractionValidation
						onsubmit={handleStartRun}
						class="border-border mt-3 space-y-2.5 border-t pt-3"
					>
						{#if projects.length > 0 && !demoMode}
							<div class="flex gap-1 font-mono text-[10px]">
								<button
									type="button"
									onclick={() => (projectMode = 'new')}
									class={cn(
										'flex-1 rounded border py-1 transition-colors',
										projectMode === 'new'
											? 'border-primary bg-primary/15 text-foreground'
											: 'border-border text-muted-foreground'
									)}
								>
									New project
								</button>
								<button
									type="button"
									onclick={() => (projectMode = 'existing')}
									class={cn(
										'flex-1 rounded border py-1 transition-colors',
										projectMode === 'existing'
											? 'border-primary bg-primary/15 text-foreground'
											: 'border-border text-muted-foreground'
									)}
								>
									Existing project
								</button>
							</div>
						{/if}

						{#if projectMode === 'existing' && projects.length > 0 && !demoMode}
							<div>
								<label for="wf-project" class="text-muted-foreground block font-mono text-[10px]">
									Project
								</label>
								<select
									id="wf-project"
									bind:value={existingProjectId}
									class="border-input bg-background mt-1 w-full rounded border px-2 py-1 text-xs focus:outline-none"
								>
									{#each projects as proj (proj.id)}
										<option value={proj.id}>{proj.name}</option>
									{/each}
								</select>
							</div>
						{:else}
							<div>
								<label for="wf-name" class="text-muted-foreground block font-mono text-[10px]">
									Project Name
								</label>
								<input
									id="wf-name"
									type="text"
									required={!demoMode}
									minlength={2}
									data-error="wf-name-err"
									bind:value={newProjectName}
									placeholder="Acme Edge Telemetry"
									class="border-input bg-background mt-1 w-full rounded border px-2.5 py-1.5 text-xs focus:outline-none"
								/>
								<p id="wf-name-err" class="field-error">
									<span role="img" aria-label="Error">⚠</span> Enter at least 2 characters for the project name.
								</p>
							</div>
						{/if}

						<div>
							<label for="wf-idea" class="text-muted-foreground block font-mono text-[10px]">
								Product Idea / Objective
							</label>
							<textarea
								id="wf-idea"
								required={projectMode === 'new' && !demoMode}
								minlength={5}
								rows={3}
								data-error="wf-idea-err"
								bind:value={newIdea}
								placeholder="Describe the feature, architecture scope, or fix…"
								class="border-input bg-background mt-1 w-full rounded border px-2.5 py-1.5 text-xs focus:outline-none"
							></textarea>
							<p id="wf-idea-err" class="field-error">
								<span role="img" aria-label="Error">⚠</span> Describe the goal in at least 5 characters.
							</p>
						</div>

						<div class="grid grid-cols-2 gap-2">
							<div>
								<label for="wf-branch" class="text-muted-foreground block font-mono text-[10px]">
									Base Branch
								</label>
								<input
									id="wf-branch"
									type="text"
									bind:value={newBaseBranch}
									class="border-input bg-background mt-1 w-full rounded border px-2 py-1 font-mono text-xs focus:outline-none"
								/>
							</div>
							<div>
								<label for="wf-retries" class="text-muted-foreground block font-mono text-[10px]">
									Max QA Retries
								</label>
								<input
									id="wf-retries"
									type="number"
									min={0}
									max={20}
									bind:value={newMaxRetries}
									class="border-input bg-background mt-1 w-full rounded border px-2 py-1 font-mono text-xs focus:outline-none"
								/>
							</div>
						</div>

						<div>
							<label for="wf-repo" class="text-muted-foreground block font-mono text-[10px]">
								Git Repo Path (optional — enables worktree isolation)
							</label>
							<input
								id="wf-repo"
								type="text"
								bind:value={newRepoPath}
								placeholder="/abs/path/to/repo"
								class="border-input bg-background mt-1 w-full rounded border px-2.5 py-1 font-mono text-xs focus:outline-none"
							/>
						</div>

						{#if startRunError}
							<p role="alert" class="text-rose-300 font-mono text-[11px]">{startRunError}</p>
						{/if}

						<button
							type="submit"
							disabled={startingRun}
							class="bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 w-full rounded py-1.5 font-mono text-xs font-semibold transition-opacity"
						>
							{startingRun ? 'Starting…' : 'Start AI Company Run →'}
						</button>
					</form>
				{/if}
			</div>

			<div class="border-border bg-card/30 overflow-hidden rounded-lg border">
				{#if loadingList}
					<p class="text-muted-foreground p-4 font-mono text-xs">Loading workflow runs…</p>
				{:else if runs.length === 0}
					<p class="text-muted-foreground p-4 font-mono text-xs">
						No workflow runs yet. Launch one above.
					</p>
				{:else}
					<ul class="divide-border max-h-[600px] divide-y overflow-y-auto">
						{#each runs as run (run.id)}
							{@const active = run.id === selectedRunId}
							<li>
								<button
									type="button"
									onclick={() => pickRun(run.id)}
									class={cn(
										'w-full px-3.5 py-3 text-left transition-colors hover:bg-card/70',
										active && 'bg-card border-l-primary border-l-2'
									)}
								>
									<div class="flex items-center justify-between gap-2 font-mono text-[10px]">
										<span class={cn('rounded border px-1.5 py-px', statusBadgeClasses(run.status))}>
											{run.status}
										</span>
										<span class="text-muted-foreground">{relativeTime(run.updated_at)}</span>
									</div>
									<p class="mt-1.5 line-clamp-2 text-xs font-medium">
										{run.company_state.idea || 'Untitled workflow run'}
									</p>
									<div class="text-muted-foreground mt-1.5 flex items-center justify-between font-mono text-[10px]">
										<span>stage: {run.current_stage}</span>
										<span>{run.id.slice(0, 8)}</span>
									</div>
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			</div>
		</aside>

		<!-- Main Stage -->
		<section class="min-w-0 space-y-5">
			{#if !selectedRun}
				<div class="border-border bg-card/30 rounded-lg border border-dashed p-10 text-center font-mono text-xs text-muted-foreground">
					Select a workflow run or launch a new AI Company run from the left rail.
				</div>
			{:else}
				<header class="border-border bg-card/40 flex flex-wrap items-start justify-between gap-3 rounded-lg border p-4">
					<div class="min-w-0 space-y-1">
						<div class="flex flex-wrap items-center gap-2 font-mono text-[11px]">
							<span class={cn('rounded border px-2 py-0.5 font-semibold', statusBadgeClasses(selectedRun.status))}>
								{selectedRun.status}
							</span>
							{#if selectedProject}
								<span class="text-foreground font-semibold">{selectedProject.name}</span>
							{/if}
							<span class="text-muted-foreground">run {selectedRun.id.slice(0, 8)}</span>
							<span class="text-muted-foreground">· stage {selectedRun.current_stage}</span>
						</div>
						<p class="text-sm leading-relaxed">{selectedRun.company_state.idea}</p>
					</div>

					{#if !demoMode}
						<button
							type="button"
							onclick={() => void refreshRunDetails(selectedRun.id)}
							class="border-border text-muted-foreground hover:text-foreground rounded border px-3 py-1.5 font-mono text-[11px] transition-colors"
						>
							{loadingDetails ? 'Syncing…' : 'Refresh'}
						</button>
					{/if}
				</header>

				<WorkflowGraph
					run={selectedRun}
					{checkpoints}
					{selectedStage}
					onSelectStage={handleStageSelect}
				/>

				{#if pendingInterrupt}
					<InterruptGate
						interrupt={pendingInterrupt}
						run={selectedRun}
						submitting={resuming}
						error={resumeError}
						onSubmit={handleResumeInterrupt}
					/>
				{/if}

				<!-- Accessible Detail Tabs (selection follows focus + hidden="until-found") -->
				<div>
					<div
						role="tablist"
						aria-label="Workflow run details"
						class="border-border flex overflow-x-auto border-b font-mono text-xs"
					>
						{#each TABS as tab, idx (tab.id)}
							{@const count =
								tab.id === 'artifacts'
									? artifacts.length
									: tab.id === 'checkpoints'
										? visibleCheckpoints.length
										: null}
							<button
								bind:this={tabRefs[tab.id]}
								type="button"
								role="tab"
								id="company-tab-{tab.id}"
								aria-selected={activeTab === tab.id ? 'true' : 'false'}
								tabindex={activeTab === tab.id ? 0 : -1}
								onclick={() => void selectTab(tab.id)}
								onkeydown={(e) => handleTabKeydown(e, idx)}
								class="text-muted-foreground hover:text-foreground shrink-0 px-4 py-2.5 transition-colors focus-visible:outline-2 focus-visible:outline-primary"
							>
								{tab.label}
								{#if count !== null}
									<span class="text-muted-foreground/80 ml-1.5 text-[10px]">({count})</span>
								{/if}
							</button>
						{/each}
					</div>

					<div>
						<div
							role="tabpanel"
							aria-labelledby="company-tab-artifacts"
							hidden={activeTab !== 'artifacts' ? 'until-found' : undefined}
							tabindex={activeTab === 'artifacts' && artifacts.length === 0 ? 0 : undefined}
							onbeforematch={() => (activeTab = 'artifacts')}
						>
							<div class="pt-4">
								<ArtifactViewer {artifacts} loading={loadingDetails} />
							</div>
						</div>

						<div
							role="tabpanel"
							aria-labelledby="company-tab-knowledge"
							hidden={activeTab !== 'knowledge' ? 'until-found' : undefined}
							onbeforematch={() => (activeTab = 'knowledge')}
						>
							<div class="pt-4">
								<KnowledgePanel
									{projects}
									fixedCollection={selectedRun.company_state.research_collection_id}
									fixedProjectId={selectedRun.project_id}
									{demoMode}
									{demoSources}
									{demoHits}
								/>
							</div>
						</div>

						<div
							role="tabpanel"
							aria-labelledby="company-tab-checkpoints"
							hidden={activeTab !== 'checkpoints' ? 'until-found' : undefined}
							tabindex={activeTab === 'checkpoints' && visibleCheckpoints.length === 0 ? 0 : undefined}
							onbeforematch={() => (activeTab = 'checkpoints')}
						>
							<div class="grid gap-4 pt-4 xl:grid-cols-[minmax(0,1fr)_360px]">
								<div class="space-y-3">
									<div class="flex items-center justify-between font-mono text-[11px]">
										<span class="text-muted-foreground uppercase tracking-wider">
											PostgreSQL Checkpoint Timeline
										</span>
										{#if selectedStage}
											<button
												type="button"
												onclick={() => (selectedStage = null)}
												class="border-primary/40 bg-primary/10 text-primary rounded border px-2 py-0.5 text-[10px]"
											>
												stage: {selectedStage} ×
											</button>
										{/if}
									</div>

									{#if visibleCheckpoints.length === 0}
										<p class="border-border text-muted-foreground rounded border border-dashed p-5 font-mono text-xs">
											No checkpoints recorded for this selection yet.
										</p>
									{:else}
										<ol class="space-y-2">
											{#each visibleCheckpoints as cp (cp.id)}
												<li class="border-border bg-card/40 rounded border p-3 font-mono text-xs">
													<div class="flex items-center justify-between gap-2">
														<div class="flex items-center gap-2">
															<span class="bg-muted rounded px-1.5 py-0.5 text-[10px]">
																#{cp.seq}
															</span>
															<span style="color: {accentOf(cp.stage)}" class="font-semibold">
																{cp.stage}
															</span>
														</div>
														<span class="text-muted-foreground text-[10px]">
															{cp.created_at.slice(11, 19)}
														</span>
													</div>
													<pre class="text-muted-foreground bg-background/60 mt-2 overflow-x-auto rounded p-2 text-[11px]">{JSON.stringify(cp.state_snapshot, null, 2)}</pre>
												</li>
											{/each}
										</ol>
									{/if}
								</div>

								<div class="space-y-3">
									<div class="border-border bg-card/40 space-y-2 rounded border p-3.5 font-mono text-xs">
										<h3 class="text-muted-foreground text-[10px] font-semibold uppercase tracking-[0.18em]">
											Engineering & Worktree State
										</h3>
										{#if selectedRun.engineering_state}
											{@const eng = selectedRun.engineering_state}
											<dl class="space-y-1.5 text-[11px]">
												<div class="flex justify-between gap-2">
													<dt class="text-muted-foreground">bugfix_target</dt>
													<dd>{eng.bugfix_target}</dd>
												</div>
												<div class="flex justify-between gap-2">
													<dt class="text-muted-foreground">backend</dt>
													<dd>{eng.backend_branch ?? '—'} ({eng.backend_done ? 'done' : 'pending'})</dd>
												</div>
												<div class="flex justify-between gap-2">
													<dt class="text-muted-foreground">frontend</dt>
													<dd>{eng.frontend_branch ?? '—'} ({eng.frontend_done ? 'done' : 'pending'})</dd>
												</div>
												{#if eng.integration_worktree}
													<div>
														<dt class="text-muted-foreground">integration_worktree</dt>
														<dd class="truncate text-[10px]">{eng.integration_worktree}</dd>
													</div>
												{/if}
											</dl>
										{:else}
											<p class="text-muted-foreground text-[11px]">
												Engineering subgraph starts after PRD approval.
											</p>
										{/if}
									</div>

									<div class="border-border bg-card/40 space-y-2 rounded border p-3.5 font-mono text-xs">
										<h3 class="text-muted-foreground text-[10px] font-semibold uppercase tracking-[0.18em]">
											Changed Files ({selectedRun.company_state.changed_files.length})
										</h3>
										{#if selectedRun.company_state.changed_files.length === 0}
											<p class="text-muted-foreground text-[11px]">No file changes recorded yet.</p>
										{:else}
											<ul class="space-y-1 text-[11px]">
												{#each selectedRun.company_state.changed_files as file (file)}
													<li class="bg-background/60 truncate rounded px-2 py-1">{file}</li>
												{/each}
											</ul>
										{/if}
									</div>
								</div>
							</div>
						</div>
					</div>
				</div>
			{/if}
		</section>
	</div>
</main>

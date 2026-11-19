<script lang="ts">
	import { accentOf } from '$lib/agentColors';
	import { cn } from '$lib/cn';
	import type { WorkflowCheckpointRecord, WorkflowRunRecord, WorkflowStage } from '$lib/types';

	interface Props {
		run: WorkflowRunRecord;
		checkpoints?: WorkflowCheckpointRecord[];
		selectedStage?: WorkflowStage | null;
		onSelectStage?: (stage: WorkflowStage) => void;
	}

	let { run, checkpoints = [], selectedStage = null, onSelectStage }: Props = $props();

	type NodeState = 'active' | 'waiting_human' | 'done' | 'skipped' | 'failed' | 'pending';

	interface StageMeta {
		stage: WorkflowStage;
		label: string;
		subtitle: string;
		agent?: string;
		badge?: string;
	}

	const PRE_FORK_STAGES: StageMeta[] = [
		{
			stage: 'market_research',
			label: 'Market Research',
			subtitle: 'Web + Qdrant RAG',
			agent: 'market_researcher'
		},
		{
			stage: 'prd_planner',
			label: 'PRD Planner',
			subtitle: 'Spec & stories',
			agent: 'prd_planner'
		},
		{
			stage: 'human_approval',
			label: 'PRD Gate',
			subtitle: 'Operator sign-off',
			badge: 'HITL'
		},
		{
			stage: 'architect',
			label: 'Architect',
			subtitle: 'Contract + triage',
			agent: 'architect'
		}
	];

	const WORKER_STAGES: StageMeta[] = [
		{
			stage: 'backend_dev',
			label: 'Backend Dev',
			subtitle: 'Worktree -be',
			agent: 'backend_dev',
			badge: 'SBX'
		},
		{
			stage: 'frontend_dev',
			label: 'Frontend Dev',
			subtitle: 'Worktree -fe',
			agent: 'frontend_dev',
			badge: 'SBX'
		}
	];

	const POST_FORK_STAGES: StageMeta[] = [
		{
			stage: 'integrator',
			label: 'Integrator',
			subtitle: 'Merge + smoke',
			agent: 'integrator',
			badge: 'SBX'
		},
		{
			stage: 'qa_runner',
			label: 'QA Runner',
			subtitle: 'Build, lint, tests',
			agent: 'qa_runner',
			badge: 'SBX'
		},
		{
			stage: 'completed',
			label: 'Completed',
			subtitle: 'Shippable integration'
		}
	];

	const STAGE_ORDER: WorkflowStage[] = [
		'market_research',
		'prd_planner',
		'human_approval',
		'architect',
		'backend_dev',
		'frontend_dev',
		'integrator',
		'qa_runner',
		'completed'
	];

	const checkpointCounts = $derived.by(() => {
		const map: Partial<Record<WorkflowStage, number>> = {};
		for (const cp of checkpoints) {
			map[cp.stage] = (map[cp.stage] ?? 0) + 1;
		}
		return map;
	});

	const bugfixTarget = $derived(run.engineering_state?.bugfix_target ?? 'both');

	function stateFor(stage: WorkflowStage): NodeState {
		const eng = run.engineering_state;
		const visited = (checkpointCounts[stage] ?? 0) > 0;
		const inEngineeringFanout =
			run.current_stage === 'backend_dev' || run.current_stage === 'frontend_dev';

		if (stage === 'backend_dev' || stage === 'frontend_dev') {
			const isBackend = stage === 'backend_dev';
			const workerDone = isBackend ? (eng?.backend_done ?? false) : (eng?.frontend_done ?? false);
			const targeted =
				bugfixTarget === 'both' ||
				(isBackend && bugfixTarget === 'backend_only') ||
				(!isBackend && bugfixTarget === 'frontend_only');

			if (!targeted && inEngineeringFanout) return 'skipped';
			if (inEngineeringFanout && targeted) {
				if (run.status === 'failed') return 'failed';
				if (run.status === 'waiting_human' && run.current_stage === stage) return 'waiting_human';
				return workerDone ? 'done' : 'active';
			}
			if (!targeted && eng && (stage === 'backend_dev' || stage === 'frontend_dev')) {
				return workerDone ? 'done' : 'skipped';
			}
		}

		if (run.current_stage === stage) {
			if (run.status === 'failed') return 'failed';
			if (stage === 'aborted' || run.status === 'aborted') return 'failed';
			if (stage === 'completed' || run.status === 'completed') return 'done';
			if (run.status === 'waiting_human') return 'waiting_human';
			return 'active';
		}

		if (stage === 'human_escalation') {
			return visited ? 'done' : 'pending';
		}

		if (stage === 'aborted') {
			return run.status === 'aborted' ? 'failed' : 'pending';
		}

		if (run.status === 'completed' && STAGE_ORDER.includes(stage)) {
			return 'done';
		}

		const currentIdx = STAGE_ORDER.indexOf(run.current_stage);
		const stageIdx = STAGE_ORDER.indexOf(stage);
		if (visited || (currentIdx > stageIdx && stageIdx !== -1 && currentIdx !== -1)) {
			return 'done';
		}
		return 'pending';
	}

	function nodeClasses(state: NodeState, selected: boolean): string {
		const base =
			'group relative flex min-w-[138px] flex-col rounded-md border px-3 py-2 text-left transition-all focus-visible:outline-2 focus-visible:outline-primary';
		const stateCls =
			state === 'waiting_human'
				? 'border-primary bg-primary/15 shadow-[0_0_20px_-6px_var(--primary)]'
				: state === 'active'
					? 'border-primary/80 bg-card shadow-[0_0_16px_-6px_var(--primary)]'
					: state === 'done'
						? 'border-emerald-500/45 bg-emerald-950/20'
						: state === 'failed'
							? 'border-rose-500/60 bg-rose-950/25'
							: state === 'skipped'
								? 'border-dashed border-border/60 bg-background/40 opacity-55'
								: 'border-border bg-card/45 text-muted-foreground';
		return cn(base, stateCls, selected && 'ring-1 ring-primary/90');
	}

	function stateBadgeLabel(state: NodeState): string {
		switch (state) {
			case 'waiting_human':
				return 'awaiting human';
			case 'active':
				return 'running';
			case 'done':
				return 'done';
			case 'skipped':
				return 'skipped';
			case 'failed':
				return run.status === 'aborted' ? 'aborted' : 'failed';
			case 'pending':
				return 'queued';
		}
	}

	function connectorTone(fromStage: WorkflowStage): string {
		const st = stateFor(fromStage);
		if (st === 'done') return 'bg-emerald-500/60';
		if (st === 'active' || st === 'waiting_human') return 'bg-primary/70';
		return 'bg-border';
	}
</script>

<section
	aria-label="Workflow topology graph"
	class="border-border bg-card/30 rounded-lg border p-4"
>
	<header class="mb-3 flex flex-wrap items-center justify-between gap-2">
		<div class="flex items-center gap-2">
			<span class="text-muted-foreground font-mono text-[10px] tracking-[0.2em] uppercase">
				Workflow Topology
			</span>
			<span class="border-border bg-muted text-foreground rounded px-1.5 py-0.5 font-mono text-[10px]">
				{run.template}
			</span>
			{#if run.engineering_state}
				<span class="border-border bg-background text-muted-foreground rounded border px-1.5 py-0.5 font-mono text-[10px]">
					target: {bugfixTarget}
				</span>
			{/if}
		</div>

		<div class="flex items-center gap-3 font-mono text-[10px]">
			<span class="text-muted-foreground">
				retries:
				<strong class="text-foreground">{run.retry_count}/{run.max_retries}</strong>
			</span>
			{#if checkpoints.length > 0}
				<span class="text-muted-foreground">
					checkpoints: <strong class="text-foreground">{checkpoints.length}</strong>
				</span>
			{/if}
		</div>
	</header>

	<div class="overflow-x-auto pb-2">
		<div class="flex min-w-max items-center gap-2">
			{#each PRE_FORK_STAGES as node, idx (node.stage)}
				{@const st = stateFor(node.stage)}
				{@const accent = node.agent ? accentOf(node.agent) : 'var(--primary)'}
				{#if idx > 0}
					<div class="flex items-center">
						<span class={cn('h-px w-5 transition-colors', connectorTone(PRE_FORK_STAGES[idx - 1].stage))}></span>
						<span class="text-muted-foreground/60 -ml-1 font-mono text-[10px]">›</span>
					</div>
				{/if}

				<button
					type="button"
					aria-pressed={selectedStage === node.stage}
					onclick={() => onSelectStage?.(node.stage)}
					class={nodeClasses(st, selectedStage === node.stage)}
				>
					<div class="flex w-full items-center justify-between gap-2">
						<span class="flex items-center gap-1.5 font-mono text-[11px] font-semibold">
							<span
								class={cn(
									'size-1.5 rounded-full',
									(st === 'active' || st === 'waiting_human') && 'animate-pulse',
									st === 'pending' && 'bg-muted-foreground/40',
									st === 'done' && 'bg-emerald-400',
									st === 'failed' && 'bg-rose-400'
								)}
								style={st === 'active' || st === 'waiting_human'
									? `background-color: ${accent}`
									: ''}
							></span>
							<span class="text-foreground">{node.label}</span>
						</span>
						{#if node.badge}
							<span class="bg-primary/20 text-primary rounded px-1 py-px font-mono text-[9px] font-semibold">
								{node.badge}
							</span>
						{/if}
					</div>
					<span class="text-muted-foreground mt-0.5 text-[11px]">{node.subtitle}</span>
					<div class="mt-2 flex w-full items-center justify-between font-mono text-[9px]">
						<span
							class={cn(
								'uppercase tracking-wider',
								st === 'waiting_human' && 'text-primary font-semibold',
								st === 'active' && 'text-primary',
								st === 'done' && 'text-emerald-300',
								st === 'failed' && 'text-rose-300',
								(st === 'pending' || st === 'skipped') && 'text-muted-foreground'
							)}
						>
							{stateBadgeLabel(st)}
						</span>
						{#if (checkpointCounts[node.stage] ?? 0) > 0}
							<span class="text-muted-foreground/80">×{checkpointCounts[node.stage]}</span>
						{/if}
					</div>
				</button>
			{/each}

			<!-- Fork connector into parallel Backend / Frontend worktrees -->
			<div class="flex items-center">
				<span class={cn('h-px w-4', connectorTone('architect'))}></span>
				<span class="text-muted-foreground/70 font-mono text-[10px]">┤</span>
			</div>

			<div class="border-border/80 bg-background/40 flex flex-col gap-2 rounded-md border border-dashed p-2">
				<div class="text-muted-foreground flex items-center justify-between font-mono text-[9px] uppercase tracking-wider">
					<span>parallel worktrees</span>
					<span>{bugfixTarget}</span>
				</div>
				{#each WORKER_STAGES as worker (worker.stage)}
					{@const st = stateFor(worker.stage)}
					{@const accent = worker.agent ? accentOf(worker.agent) : 'var(--primary)'}
					<button
						type="button"
						aria-pressed={selectedStage === worker.stage}
						onclick={() => onSelectStage?.(worker.stage)}
						class={nodeClasses(st, selectedStage === worker.stage)}
					>
						<div class="flex w-full items-center justify-between gap-2">
							<span class="flex items-center gap-1.5 font-mono text-[11px] font-semibold">
								<span
									class={cn(
										'size-1.5 rounded-full',
										st === 'active' && 'animate-pulse',
										st === 'done' && 'bg-emerald-400',
										st === 'failed' && 'bg-rose-400',
										(st === 'pending' || st === 'skipped') && 'bg-muted-foreground/40'
									)}
									style={st === 'active' ? `background-color: ${accent}` : ''}
								></span>
								<span class="text-foreground">{worker.label}</span>
							</span>
							{#if worker.badge}
								<span class="border-border bg-muted text-muted-foreground rounded border px-1 py-px font-mono text-[9px]">
									{worker.badge}
								</span>
							{/if}
						</div>
						<span class="text-muted-foreground mt-0.5 text-[11px]">{worker.subtitle}</span>
						<div class="mt-1.5 flex w-full items-center justify-between font-mono text-[9px]">
							<span
								class={cn(
									'uppercase tracking-wider',
									st === 'active' && 'text-primary',
									st === 'done' && 'text-emerald-300',
									st === 'failed' && 'text-rose-300',
									(st === 'pending' || st === 'skipped') && 'text-muted-foreground'
								)}
							>
								{stateBadgeLabel(st)}
							</span>
							{#if (checkpointCounts[worker.stage] ?? 0) > 0}
								<span class="text-muted-foreground/80">×{checkpointCounts[worker.stage]}</span>
							{/if}
						</div>
					</button>
				{/each}
			</div>

			<!-- Fan-in connector to Integrator -->
			<div class="flex items-center">
				<span class="text-muted-foreground/70 font-mono text-[10px]">├</span>
				<span
					class={cn(
						'h-px w-4',
						stateFor('backend_dev') === 'done' || stateFor('frontend_dev') === 'done'
							? 'bg-emerald-500/60'
							: 'bg-border'
					)}
				></span>
				<span class="text-muted-foreground/60 -ml-1 font-mono text-[10px]">›</span>
			</div>

			{#each POST_FORK_STAGES as node, idx (node.stage)}
				{@const st = stateFor(node.stage)}
				{@const accent = node.agent ? accentOf(node.agent) : 'var(--primary)'}
				{#if idx > 0}
					<div class="flex items-center">
						<span class={cn('h-px w-5 transition-colors', connectorTone(POST_FORK_STAGES[idx - 1].stage))}></span>
						<span class="text-muted-foreground/60 -ml-1 font-mono text-[10px]">›</span>
					</div>
				{/if}

				<button
					type="button"
					aria-pressed={selectedStage === node.stage}
					onclick={() => onSelectStage?.(node.stage)}
					class={nodeClasses(st, selectedStage === node.stage)}
				>
					<div class="flex w-full items-center justify-between gap-2">
						<span class="flex items-center gap-1.5 font-mono text-[11px] font-semibold">
							<span
								class={cn(
									'size-1.5 rounded-full',
									st === 'active' && 'animate-pulse',
									st === 'done' && 'bg-emerald-400',
									st === 'failed' && 'bg-rose-400',
									st === 'pending' && 'bg-muted-foreground/40'
								)}
								style={st === 'active' ? `background-color: ${accent}` : ''}
							></span>
							<span class="text-foreground">{node.label}</span>
						</span>
						{#if node.badge}
							<span class="border-border bg-muted text-muted-foreground rounded border px-1 py-px font-mono text-[9px]">
								{node.badge}
							</span>
						{/if}
					</div>
					<span class="text-muted-foreground mt-0.5 text-[11px]">{node.subtitle}</span>
					<div class="mt-2 flex w-full items-center justify-between font-mono text-[9px]">
						<span
							class={cn(
								'uppercase tracking-wider',
								st === 'active' && 'text-primary',
								st === 'done' && 'text-emerald-300',
								st === 'failed' && 'text-rose-300',
								st === 'pending' && 'text-muted-foreground'
							)}
						>
							{stateBadgeLabel(st)}
						</span>
						{#if (checkpointCounts[node.stage] ?? 0) > 0}
							<span class="text-muted-foreground/80">×{checkpointCounts[node.stage]}</span>
						{/if}
					</div>
				</button>
			{/each}
		</div>
	</div>

	<!-- Loops and escalation branches -->
	<div class="border-border/60 mt-3 flex flex-wrap items-center gap-2 border-t pt-2.5 font-mono text-[10px]">
		<span class="border-border bg-background/60 text-muted-foreground rounded border px-2 py-1">
			↺ PRD Gate rejected → PRD Planner
		</span>
		<span
			class={cn(
				'rounded border px-2 py-1',
				run.retry_count > 0
					? 'border-amber-500/40 bg-amber-950/20 text-amber-200'
					: 'border-border bg-background/60 text-muted-foreground'
			)}
		>
			↺ QA failed ({run.retry_count}/{run.max_retries}) → Architect triage
		</span>

		{#each [
			{ stage: 'human_escalation' as WorkflowStage, label: 'Human Escalation' },
			{ stage: 'aborted' as WorkflowStage, label: 'Aborted' }
		] as branch (branch.stage)}
			{@const st = stateFor(branch.stage)}
			<button
				type="button"
				aria-pressed={selectedStage === branch.stage}
				onclick={() => onSelectStage?.(branch.stage)}
				class={cn(
					'rounded border px-2 py-1 transition-colors',
					st === 'waiting_human'
						? 'border-primary bg-primary/20 text-primary font-semibold'
						: st === 'failed'
							? 'border-rose-500/60 bg-rose-950/30 text-rose-200'
							: st === 'done'
								? 'border-emerald-500/40 bg-emerald-950/20 text-emerald-300'
								: 'border-border bg-background/60 text-muted-foreground hover:text-foreground',
					selectedStage === branch.stage && 'ring-1 ring-primary/90'
				)}
			>
				↳ {branch.label}: {stateBadgeLabel(st)}
			</button>
		{/each}
	</div>
</section>

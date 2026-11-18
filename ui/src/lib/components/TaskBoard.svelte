<script lang="ts">
	import { untrack } from 'svelte';
	import { accentOf } from '$lib/agentColors';
	import { cn } from '$lib/cn';
	import { getSessionTasks } from '$lib/api';
	import { isTaskEvent, taskOf, type EventEnvelope, type Task, type TaskStatus } from '$lib/types';

	interface Props {
		events: EventEnvelope[];
		activeSessionId: string | null;
		streamSource?: 'orchestrator' | 'mock' | 'connecting';
	}

	let { events, activeSessionId, streamSource = 'connecting' }: Props = $props();

	type View = 'kanban' | 'list';
	let view: View = $state('kanban');

	/// Tasks for the *active* session, keyed by task id. Cleared and
	/// re-hydrated whenever the active session changes.
	let tasksById: Record<string, Task> = $state({});

	/// True while we're fetching the initial set from
	/// `GET /api/sessions/{id}/tasks`. UI shows a small "syncing" badge.
	let hydrating = $state(false);

	/// Hydrate on session change. The mock mode doesn't hit the API (it
	/// populates tasks through the events stream instead), so the fetch
	/// is a no-op there.
	$effect(() => {
		const sid = activeSessionId;
		tasksById = {};
		if (!sid) return;
		if (streamSource === 'mock') return; // mock stream will populate via events
		hydrating = true;
		void getSessionTasks(sid)
			.then((list) => {
				if (activeSessionId !== sid) return; // session changed mid-fetch
				const next: Record<string, Task> = {};
				for (const t of list) next[t.id] = t;
				tasksById = next;
			})
			.catch((err) => {
				console.warn('task hydration failed', err);
			})
			.finally(() => {
				hydrating = false;
			});
	});

	/// Apply `task_*` events to the local map. `untrack` on the
	/// `tasksById` read is critical: without it the effect subscribes
	/// to its own writes and re-runs forever, freezing the page.
	$effect(() => {
		const sid = activeSessionId;
		if (!sid) return;
		const evts = events; // subscribe to events
		let changed = false;
		const next = untrack(() => ({ ...tasksById }));
		for (const env of evts) {
			if (env.event.session_id !== sid) continue;
			if (!isTaskEvent(env)) continue;
			const t = taskOf(env);
			if (!t) continue;
			next[t.id] = t;
			changed = true;
		}
		if (changed) tasksById = next;
	});

	/// Ordered view of all tasks for the active session. Most-recent
	/// first by `updated_at`, falling back to `created_at`.
	const ordered = $derived.by(() => {
		const list = Object.values(tasksById);
		list.sort((a, b) => {
			const ta = a.updated_at || a.created_at;
			const tb = b.updated_at || b.created_at;
			return tb.localeCompare(ta);
		});
		return list;
	});

	/// Bucket for the kanban view. Maps each task into one of three
	/// visible columns: pending | in_progress | done. Non-terminal
	/// states that aren't pending collapse into "in_progress".
	function bucketOf(s: TaskStatus): 'pending' | 'in_progress' | 'done' {
		if (s === 'pending') return 'pending';
		if (s === 'completed' || s === 'failed' || s === 'cancelled') return 'done';
		return 'in_progress'; // claimed, in_progress
	}

	const buckets = $derived.by(() => {
		const out: Record<'pending' | 'in_progress' | 'done', Task[]> = {
			pending: [],
			in_progress: [],
			done: []
		};
		for (const t of ordered) out[bucketOf(t.status)].push(t);
		return out;
	});

	const counts = $derived({
		pending: buckets.pending.length,
		in_progress: buckets.in_progress.length,
		done: buckets.done.length,
		total: ordered.length
	});

	/// Selected task id (for the detail card at the bottom of the panel).
	let selectedId: string | null = $state(null);
	const selectedTask = $derived(selectedId ? tasksById[selectedId] ?? null : null);

	function timeAgo(iso: string | null | undefined): string {
		if (!iso) return '';
		const t = Date.parse(iso);
		if (Number.isNaN(t)) return '';
		const sec = Math.max(0, Math.floor((Date.now() - t) / 1000));
		if (sec < 60) return `${sec}s`;
		if (sec < 3600) return `${Math.floor(sec / 60)}m`;
		if (sec < 86400) return `${Math.floor(sec / 3600)}h`;
		return `${Math.floor(sec / 86400)}d`;
	}

	function statusDotClass(s: TaskStatus): string {
		switch (s) {
			case 'pending':
				return 'bg-amber-400';
			case 'claimed':
				return 'bg-sky-400';
			case 'in_progress':
				return 'bg-sky-500';
			case 'completed':
				return 'bg-emerald-500';
			case 'failed':
				return 'bg-rose-500';
			case 'cancelled':
				return 'bg-zinc-500';
		}
	}

	function statusLabel(s: TaskStatus): string {
		return s.replace('_', ' ');
	}

	function ownerAccent(owner: string | null): string {
		return owner ? accentOf(owner) : 'var(--muted-foreground)';
	}
</script>

<div class="flex h-full flex-col">
	<header
		class="text-muted-foreground sticky top-0 z-10 flex items-center justify-between gap-2 border-b border-border bg-background/95 px-4 py-2 font-mono text-[11px] tracking-[0.18em] uppercase backdrop-blur"
	>
		<span class="flex items-center gap-2">
			Tasks
			{#if counts.total > 0}
				<span class="text-foreground/70 text-[11px]">· {counts.total}</span>
			{/if}
			{#if hydrating}
				<span class="text-muted-foreground/70 text-[10px] lowercase tracking-normal">syncing…</span>
			{/if}
		</span>
		<div class="text-foreground/80 flex items-center gap-1 font-mono text-[10px] tracking-normal normal-case">
			<button
				type="button"
				onclick={() => (view = 'kanban')}
				class={cn(
					'rounded-sm px-2 py-0.5 transition-colors',
					view === 'kanban'
						? 'bg-primary text-primary-foreground'
						: 'text-muted-foreground hover:bg-card'
				)}
			>
				kanban
			</button>
			<button
				type="button"
				onclick={() => (view = 'list')}
				class={cn(
					'rounded-sm px-2 py-0.5 transition-colors',
					view === 'list'
						? 'bg-primary text-primary-foreground'
						: 'text-muted-foreground hover:bg-card'
				)}
			>
				list
			</button>
		</div>
	</header>

	{#if !activeSessionId}
		<div class="text-muted-foreground flex flex-1 items-center justify-center px-6 text-center">
			<p class="font-mono text-[11px] leading-relaxed">
				No active session. Submit a goal to populate the board.
			</p>
		</div>
	{:else if ordered.length === 0}
		<div class="text-muted-foreground flex flex-1 items-center justify-center px-6 text-center">
			<p class="font-mono text-[11px] leading-relaxed">
				No tasks yet. Planner will publish them as part of the plan.
			</p>
		</div>
	{:else if view === 'kanban'}
		<div class="grid min-h-0 flex-1 grid-cols-3 gap-2 px-2 py-2 text-[11.5px]">
			{#each [{ k: 'pending', label: 'Pending' }, { k: 'in_progress', label: 'In progress' }, { k: 'done', label: 'Done' }] as col (col.k)}
				<section class="bg-card/40 flex min-h-0 flex-col rounded-sm border border-border/50">
					<div class="text-muted-foreground flex items-center justify-between border-b border-border/60 px-2 py-1.5 font-mono text-[10px] tracking-wider uppercase">
						<span>{col.label}</span>
						<span class="text-foreground/70">{buckets[col.k as keyof typeof buckets].length}</span>
					</div>
					<div class="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto px-1.5 py-1.5">
						{#each buckets[col.k as keyof typeof buckets] as t (t.id)}
							{@const accent = ownerAccent(t.owner)}
							<button
								type="button"
								onclick={() => (selectedId = t.id)}
								class={cn(
									'border-border bg-background/80 hover:bg-background flex flex-col gap-1 rounded-sm border px-2 py-1.5 text-left transition-colors',
									selectedId === t.id && 'ring-1 ring-primary'
								)}
							>
								<div class="flex items-start gap-1.5">
									<span class={cn('mt-1 size-1.5 shrink-0 rounded-full', statusDotClass(t.status))}></span>
									<span class="text-foreground min-w-0 flex-1 text-[12px] leading-snug break-words">
										{t.title}
									</span>
								</div>
								<div class="text-muted-foreground flex items-center justify-between font-mono text-[10px]">
									<span style="color: {accent}">{t.owner ?? '—'}</span>
									<span class="flex items-center gap-2">
										{#if t.depends_on.length > 0}
											<span class="text-amber-400/80">⤓ {t.depends_on.length}</span>
										{/if}
										<span>{timeAgo(t.updated_at)}</span>
									</span>
								</div>
							</button>
						{:else}
							<p class="text-muted-foreground/60 px-1 py-2 text-center font-mono text-[10px] tracking-wider uppercase">
								empty
							</p>
						{/each}
					</div>
				</section>
			{/each}
		</div>
	{:else}
		<div class="min-h-0 flex-1 overflow-y-auto px-2 py-2 text-[11.5px]">
			<table class="w-full font-mono">
				<thead class="text-muted-foreground sticky top-0 bg-background/95 backdrop-blur">
					<tr class="text-left text-[10px] tracking-wider uppercase">
						<th class="px-2 py-1.5 font-normal">status</th>
						<th class="px-2 py-1.5 font-normal">title</th>
						<th class="px-2 py-1.5 font-normal">owner</th>
						<th class="px-2 py-1.5 font-normal">deps</th>
						<th class="px-2 py-1.5 font-normal">updated</th>
					</tr>
				</thead>
				<tbody>
					{#each ordered as t (t.id)}
						{@const accent = ownerAccent(t.owner)}
						<tr
							class={cn(
								'hover:bg-card/60 cursor-pointer border-t border-border/40 transition-colors',
								selectedId === t.id && 'bg-card ring-1 ring-primary'
							)}
							onclick={() => (selectedId = t.id)}
						>
							<td class="px-2 py-1.5">
								<span class="flex items-center gap-1.5">
									<span class={cn('size-1.5 rounded-full', statusDotClass(t.status))}></span>
									<span class="text-foreground/80">{statusLabel(t.status)}</span>
								</span>
							</td>
							<td class="text-foreground px-2 py-1.5 break-words">{t.title}</td>
							<td class="px-2 py-1.5" style="color: {accent}">{t.owner ?? '—'}</td>
							<td class="text-muted-foreground px-2 py-1.5 text-center">
								{t.depends_on.length > 0 ? t.depends_on.length : '—'}
							</td>
							<td class="text-muted-foreground px-2 py-1.5">{timeAgo(t.updated_at)}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}

	{#if selectedTask}
		<footer
			class="border-border bg-card/30 border-t px-4 py-2.5 text-[11.5px]"
			style="--accent: {ownerAccent(selectedTask.owner)}"
		>
			<div class="mb-1.5 flex items-center justify-between gap-2">
				<div class="flex min-w-0 items-center gap-2">
					<span class={cn('size-1.5 shrink-0 rounded-full', statusDotClass(selectedTask.status))}></span>
					<span class="text-foreground truncate text-[12px] leading-snug">
						{selectedTask.title}
					</span>
				</div>
				<button
					type="button"
					onclick={() => (selectedId = null)}
					class="text-muted-foreground hover:text-foreground font-mono text-[10px] tracking-wider uppercase"
				>
					close
				</button>
			</div>
			{#if selectedTask.description}
				<p class="text-muted-foreground mb-1.5 text-[11px] leading-snug">
					{selectedTask.description}
				</p>
			{/if}
			<div class="text-muted-foreground grid grid-cols-2 gap-x-3 gap-y-0.5 font-mono text-[10px]">
				<span>status <span class="text-foreground/80">{statusLabel(selectedTask.status)}</span></span>
				<span>owner <span style="color: var(--accent)">{selectedTask.owner ?? '—'}</span></span>
				<span>created by <span class="text-foreground/80">{selectedTask.created_by}</span></span>
				<span>deps <span class="text-foreground/80">{selectedTask.depends_on.length}</span></span>
				{#if selectedTask.claimed_at}
					<span class="col-span-2">claimed <span class="text-foreground/80">{timeAgo(selectedTask.claimed_at)} ago</span></span>
				{/if}
				{#if selectedTask.completed_at}
					<span class="col-span-2">completed <span class="text-foreground/80">{timeAgo(selectedTask.completed_at)} ago</span></span>
				{/if}
				{#if selectedTask.error}
					<span class="col-span-2 text-rose-400">err <span class="text-foreground/80">{selectedTask.error}</span></span>
				{/if}
			</div>
			{#if selectedTask.output !== null && selectedTask.output !== undefined}
				<details class="mt-1.5">
					<summary
						class="text-muted-foreground cursor-pointer font-mono text-[10px] tracking-wider uppercase"
					>
						output
					</summary>
					<pre
						class="border-border bg-background mt-1 max-h-32 overflow-auto rounded-sm border p-2 font-mono text-[10.5px] leading-relaxed whitespace-pre-wrap">{JSON.stringify(
							selectedTask.output,
							null,
							2
						)}</pre>
				</details>
			{/if}
		</footer>
	{/if}
</div>
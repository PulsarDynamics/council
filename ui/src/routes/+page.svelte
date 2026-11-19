<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import AgentRail from '$lib/components/AgentRail.svelte';
	import Composer from '$lib/components/Composer.svelte';
	import EventStream from '$lib/components/EventStream.svelte';
	import FlowGraph from '$lib/components/FlowGraph.svelte';
	import Inspector from '$lib/components/Inspector.svelte';
	import TaskBoard from '$lib/components/TaskBoard.svelte';
	import { agentsWithAccent, toAgentsWithAccent, type AgentWithAccent } from '$lib/agentColors';
	import {
		cancelSession,
		listAgents,
		submitGoal,
		subscribeToEvents,
		type StreamSource
	} from '$lib/api';
	import type { AgentLifecycle, EventEnvelope } from '$lib/types';

	/*
	 * Council console — 3-column layout, ported from the Council
	 * Chamber-1 visual rework.
	 *
	 *   ┌────────────────────────────────────────────────────────────────┐
	 *   │  Agents    │  bus  ●── goal ─ plan ─ spec ─ …  │   Inspector   │
	 *   │   ● plan   ├───────────────────────────────────┤               │
	 *   │   ● desi   │                                   │               │
	 *   │   ● impl   │       [event stream]              │               │
	 *   │            │                                   │               │
	 *   ├────────────┴───────────────────────────────────┴───────────────┤
	 *   │   [textarea: state a goal…]  [suggestions…]  [×] [↺] [convene →] │
	 *   └────────────────────────────────────────────────────────────────┘
	 *
	 * Wires up to the real orchestrator over WebSocket. The shared
	 * header (wordmark + nav) lives in +layout.svelte; this page owns
	 * its own thin status sub-header (live indicator, source, status,
	 * event count) and the 3-column body.
	 *
	 * History / settings used to be modals opened from the top nav;
	 * they are now real SvelteKit routes (see /history and /settings).
	 */

	let events: EventEnvelope[] = $state([]);
	let activeSessionId: string | null = $state(null);
	let activeGoal: string = $state('');
	let streamSource: StreamSource | 'connecting' = $state('connecting');
	let loadedAgents: AgentWithAccent[] = $state(agentsWithAccent);

	// Per-agent lifecycle + accumulated token counts. Token totals are
	// derived from `llm_call` events; the rail shows the latest status
	// (which the agent publishes via `agent_status`).
	const agentStatus: Record<string, AgentLifecycle> = $state(
		Object.fromEntries(agentsWithAccent.map((a) => [a.id, 'idle' as AgentLifecycle]))
	);

	// Selection state (drives the Inspector).
	let selectedEventId: string | null = $state(null);
	const selectedEvent = $derived(
		selectedEventId
			? events.find((e) => e.event.id === selectedEventId) ?? null
			: null
	);

	// Filters.
	let agentFilter: string[] = $state([]);
	let channelFilter: string[] = $state([]);

	// Per-channel traffic timestamps (ms) for the FlowGraph's hot-pulse.
	let channelTraffic: Record<string, number> = $state({});

	// A session is "busy" from SessionCreated until SessionCompleted /
	// SessionCancelled. The Composer disables goal input while busy.
	const sessionTerminated = $derived.by(() => {
		const set = new Set<string>();
		for (const env of events) {
			const k = env.event.kind;
			if (
				env.event.session_id === activeSessionId &&
				(k.type === 'session_completed' || k.type === 'session_cancelled')
			) {
				set.add(env.event.session_id);
			}
		}
		return set;
	});

	let composerGoal: string = $state('');
	let cancelling = $state(false);

	let streamHandle: ReturnType<typeof subscribeToEvents> | null = null;

	function trackEvent(env: EventEnvelope) {
		events = [...events, env];
		const k = env.event.kind;

		if (k.type === 'agent_status') {
			agentStatus[k.agent.toLowerCase()] = k.status;
		} else if (k.type === 'llm_call') {
			// We don't currently have per-tool channel routing on the wire
			// (everything goes via "broadcast"). Tick the broadcast pill
			// on the FlowGraph so it lights up whenever the LLM runs.
			channelTraffic = { ...channelTraffic, broadcast: Date.now() };
		} else if (k.type === 'session_created') {
			if (!activeSessionId || env.event.session_id === activeSessionId) {
				activeSessionId = env.event.session_id;
				activeGoal = k.goal;
			}
		} else if (k.type === 'session_completed' || k.type === 'session_cancelled') {
			// keep activeSessionId so the stream stays visible; the
			// Composer uses sessionTerminated to hide the cancel button.
		} else if (k.type === 'agent_message_delta') {
			channelTraffic = { ...channelTraffic, broadcast: Date.now() };
		}

		if (!activeSessionId && env.event.session_id) {
			activeSessionId = env.event.session_id;
		}
	}

	async function loadAgentsFromApi() {
		try {
			const dtos = await listAgents();
			if (dtos.length > 0) {
				const mapped = toAgentsWithAccent(dtos);
				loadedAgents = mapped;
				for (const a of mapped) {
					if (!(a.id in agentStatus)) {
						agentStatus[a.id] = 'idle';
					}
				}
			}
		} catch (err) {
			console.warn('listAgents failed', err);
		}
	}

	onMount(() => {
		streamHandle = subscribeToEvents(
			(env) => trackEvent(env),
			(s) => {
				streamSource = s;
				if (s === 'orchestrator') void loadAgentsFromApi();
			}
		);
	});

	onDestroy(() => {
		streamHandle?.close();
	});

	async function handleSubmit() {
		const goal = composerGoal.trim();
		if (!goal) return;
		if (streamSource === 'mock') {
			activeSessionId = null;
			events = [];
			composerGoal = '';
			return;
		}
		try {
			const res = await submitGoal(goal);
			activeSessionId = res.session_id;
			activeGoal = goal;
			composerGoal = '';
		} catch (err) {
			console.error('submit failed', err);
			alert(`Submit failed: ${err instanceof Error ? err.message : String(err)}`);
		}
	}

	async function handleCancel() {
		if (!activeSessionId || cancelling) return;
		if (streamSource === 'mock') {
			activeSessionId = null;
			events = [];
			return;
		}
		cancelling = true;
		try {
			await cancelSession({ session_id: activeSessionId, reason: 'user cancelled' });
		} catch (err) {
			console.error('cancel failed', err);
			alert(`Cancel failed: ${err instanceof Error ? err.message : String(err)}`);
		} finally {
			cancelling = false;
		}
	}

	function handleNewSession() {
		activeSessionId = null;
		events = [];
		activeGoal = '';
		selectedEventId = null;
		composerGoal = '';
	}

	function toggleAgent(id: string) {
		agentFilter = agentFilter.includes(id)
			? agentFilter.filter((x) => x !== id)
			: [...agentFilter, id];
	}

	function toggleChannel(c: string) {
		channelFilter = channelFilter.includes(c)
			? channelFilter.filter((x) => x !== c)
			: [...channelFilter, c];
	}

	// Status word at the top of the header.
	const statusLabel = $derived.by(() => {
		if (!activeSessionId) return 'standby';
		if (sessionTerminated.has(activeSessionId)) return 'adjourned';
		return 'deliberating';
	});

	const isLive = $derived(
		!!activeSessionId && !sessionTerminated.has(activeSessionId)
	);

	// Track any active HITL interrupt emitted on the live wire whose interrupt_id
	// has not yet seen a corresponding `interrupt_resolved` event.
	const pendingWireInterrupt = $derived.by(() => {
		const resolved = new Set<string>();
		let latest: { interrupt_id: string; run_id: string; kind: string } | null = null;
		for (const env of events) {
			const k = env.event.kind;
			if (k.type === 'interrupt_resolved') {
				resolved.add(k.interrupt_id);
			} else if (k.type === 'interrupt_requested') {
				latest = {
					interrupt_id: k.interrupt_id,
					run_id: k.run_id,
					kind: k.kind
				};
			}
		}
		if (!latest || resolved.has(latest.interrupt_id)) return null;
		return latest;
	});

	const sourceLabel = $derived.by(() => {
		if (streamSource === 'orchestrator') return 'live';
		if (streamSource === 'mock') return 'mock stream';
		return 'connecting…';
	});
</script>

<svelte:head>
	<title>Console · Council</title>
</svelte:head>

<main class="flex h-[calc(100vh-3.5rem)] flex-col">
	<!-- Thin status sub-header. Lives inside the page (not the
	     shared layout) so the chrome can show page-specific state —
	     live indicator, source, session status, event count. -->
	<div
		class="border-border bg-background/60 text-muted-foreground flex items-center gap-3 border-b px-4 py-1.5 font-mono text-[11px]"
	>
		<span
			class="size-1.5 rounded-full {isLive
				? 'bg-primary animate-pulse'
				: 'bg-muted-foreground/50'}"
		></span>
		<span>{sourceLabel}</span>
		<span class="text-muted-foreground/50">·</span>
		<span>{statusLabel}</span>
		<span class="text-muted-foreground/50">·</span>
		<span>{events.length} events</span>
		{#if activeSessionId}
			<span class="text-muted-foreground/50">·</span>
			<span class="text-muted-foreground/70">{activeSessionId.slice(0, 8)}</span>
		{/if}
	</div>

	{#if pendingWireInterrupt}
		<div
			role="status"
			class="border-primary/50 bg-primary/12 flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2 font-mono text-xs"
		>
			<div class="flex items-center gap-2">
				<span class="bg-primary size-2 animate-pulse rounded-full"></span>
				<span class="text-primary font-semibold">
					Human decision required ({pendingWireInterrupt.kind})
				</span>
				<span class="text-muted-foreground">
					run {pendingWireInterrupt.run_id.slice(0, 8)}
				</span>
			</div>
			<a
				href={`/company?run=${encodeURIComponent(pendingWireInterrupt.run_id)}`}
				class="bg-primary text-primary-foreground hover:opacity-90 rounded px-2.5 py-1 text-[11px] font-semibold transition-opacity"
			>
				Review in Company →
			</a>
		</div>
	{/if}

	<div class="grid min-h-0 flex-1 grid-cols-1 lg:grid-cols-[220px_minmax(0,1fr)_260px_320px]">
		<aside class="border-border hidden min-h-0 border-r lg:block">
			<AgentRail
				agents={loadedAgents}
				status={agentStatus}
				filter={agentFilter}
				onToggle={toggleAgent}
			/>
		</aside>

		<section class="flex min-h-0 flex-col">
			<FlowGraph
				traffic={channelTraffic}
				active={channelFilter}
				onToggle={toggleChannel}
			/>
			<EventStream
				{events}
				{activeSessionId}
				{selectedEventId}
				{agentFilter}
				{channelFilter}
				onSelect={(id) => (selectedEventId = id)}
			/>
		</section>

		<aside class="border-border hidden min-h-0 border-l lg:block">
			<Inspector event={selectedEvent} goal={activeGoal} />
		</aside>

		<aside class="border-border hidden min-h-0 border-l lg:block">
			<TaskBoard {events} {activeSessionId} {streamSource} />
		</aside>
	</div>

	<Composer
		busy={!!activeSessionId && !sessionTerminated.has(activeSessionId)}
		active={!!activeSessionId}
		{cancelling}
		goal={composerGoal}
		onGoalChange={(g) => (composerGoal = g)}
		onSubmit={handleSubmit}
		onCancel={handleCancel}
		onNewSession={handleNewSession}
	/>
</main>

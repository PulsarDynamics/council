<script lang="ts">
	import { accentOf } from '$lib/agentColors';
	import { cn } from '$lib/cn';
	import { lightDismissDialog } from '$lib/formValidation';
	import { renderMarkdownRaw, safeHtml } from '$lib/markdown';
	import type { ArtifactKind, ArtifactRecord } from '$lib/types';

	interface Props {
		artifacts: ArtifactRecord[];
		loading?: boolean;
	}

	let { artifacts, loading = false }: Props = $props();

	const KIND_FILTERS: { id: 'all' | ArtifactKind; label: string }[] = [
		{ id: 'all', label: 'All' },
		{ id: 'market_research', label: 'Market Research' },
		{ id: 'prd', label: 'PRD' },
		{ id: 'architecture_spec', label: 'Architecture' },
		{ id: 'api_contract', label: 'API Contract' },
		{ id: 'qa_report', label: 'QA Report' }
	];

	let activeKind: 'all' | ArtifactKind = $state('all');
	let selectedId: string | null = $state(null);
	let copied = $state(false);
	let fullDialogEl: HTMLDialogElement | undefined = $state();

	const countsByKind = $derived.by(() => {
		const counts: Record<string, number> = { all: artifacts.length };
		for (const a of artifacts) {
			counts[a.kind] = (counts[a.kind] ?? 0) + 1;
		}
		return counts;
	});

	const filtered = $derived.by(() => {
		const list =
			activeKind === 'all' ? artifacts : artifacts.filter((a) => a.kind === activeKind);
		return [...list].sort((a, b) => {
			if (b.created_at !== a.created_at) return b.created_at.localeCompare(a.created_at);
			return b.version - a.version;
		});
	});

	$effect(() => {
		if (filtered.length === 0) {
			selectedId = null;
			return;
		}
		if (!selectedId || !filtered.some((a) => a.id === selectedId)) {
			selectedId = filtered[0].id;
		}
	});

	const selected = $derived(filtered.find((a) => a.id === selectedId) ?? filtered[0] ?? null);

	const siblingVersions = $derived.by(() => {
		if (!selected) return [];
		return artifacts
			.filter((a) => a.kind === selected.kind)
			.sort((a, b) => a.version - b.version);
	});

	const renderedHtml = $derived(selected ? renderMarkdownRaw(selected.content_md) : '');

	async function copyMarkdown() {
		if (!selected || typeof navigator === 'undefined' || !navigator.clipboard) return;
		try {
			await navigator.clipboard.writeText(selected.content_md);
			copied = true;
			setTimeout(() => {
				copied = false;
			}, 1800);
		} catch {
			// Ignore clipboard permission errors cleanly
		}
	}

	function formatTime(iso: string): string {
		try {
			return new Date(iso).toLocaleString();
		} catch {
			return iso;
		}
	}
</script>

<div class="space-y-3">
	<!-- Kind filter strip -->
	<div class="flex flex-wrap items-center gap-1.5">
		{#each KIND_FILTERS as f (f.id)}
			{@const count = countsByKind[f.id] ?? 0}
			<button
				type="button"
				onclick={() => (activeKind = f.id)}
				class={cn(
					'rounded border px-2.5 py-1 font-mono text-[11px] transition-colors',
					activeKind === f.id
						? 'border-primary bg-primary/15 text-foreground'
						: 'border-border text-muted-foreground hover:text-foreground'
				)}
			>
				{f.label}
				<span class="text-muted-foreground ml-1 text-[10px]">{count}</span>
			</button>
		{/each}
	</div>

	{#if loading}
		<div class="border-border text-muted-foreground rounded border p-6 text-center font-mono text-xs">
			Loading versioned artifacts…
		</div>
	{:else if filtered.length === 0}
		<div class="border-border bg-card/30 text-muted-foreground rounded border border-dashed p-6 text-center font-mono text-xs">
			No artifacts stored yet for this filter. Agents persist artifacts via <code class="text-foreground">artifact_write</code>.
		</div>
	{:else}
		<div class="grid gap-4 lg:grid-cols-[270px_minmax(0,1fr)]">
			<!-- Left list -->
			<ul class="border-border divide-border max-h-[520px] divide-y overflow-y-auto rounded border">
				{#each filtered as art (art.id)}
					{@const isSel = selected?.id === art.id}
					<li>
						<button
							type="button"
							onclick={() => (selectedId = art.id)}
							class={cn(
								'w-full px-3 py-2.5 text-left transition-colors hover:bg-card/80',
								isSel && 'bg-card border-l-primary border-l-2'
							)}
						>
							<div class="flex items-center justify-between gap-2 font-mono text-[10px]">
								<span class="bg-muted text-foreground rounded px-1.5 py-px">{art.kind}</span>
								<span class="text-primary font-semibold">v{art.version}</span>
							</div>
							<p class="mt-1 line-clamp-2 text-xs font-medium">{art.title}</p>
							<div class="text-muted-foreground mt-1.5 flex items-center justify-between font-mono text-[10px]">
								<span style="color: {accentOf(art.created_by)}">{art.created_by}</span>
								<span>{art.created_at.slice(11, 19)}</span>
							</div>
						</button>
					</li>
				{/each}
			</ul>

			<!-- Right Markdown reader -->
			{#if selected}
				<div class="border-border bg-card/40 flex min-w-0 flex-col rounded border">
					<header class="border-border flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2.5">
						<div class="min-w-0">
							<div class="flex flex-wrap items-center gap-2 font-mono text-[11px]">
								<span class="bg-muted rounded px-1.5 py-0.5">{selected.kind}</span>
								<span class="text-primary font-semibold">v{selected.version}</span>
								<span style="color: {accentOf(selected.created_by)}">
									by {selected.created_by}
								</span>
								<span class="text-muted-foreground text-[10px]">
									{formatTime(selected.created_at)}
								</span>
							</div>
							<h3 class="mt-1 truncate text-sm font-semibold">{selected.title}</h3>
						</div>

						<div class="flex items-center gap-1.5">
							{#if siblingVersions.length > 1}
								<div class="border-border flex items-center rounded border p-0.5 font-mono text-[10px]">
									{#each siblingVersions as ver (ver.id)}
										<button
											type="button"
											onclick={() => (selectedId = ver.id)}
											class={cn(
												'rounded px-1.5 py-0.5 transition-colors',
												ver.id === selected.id
													? 'bg-primary text-primary-foreground font-semibold'
													: 'text-muted-foreground hover:text-foreground'
											)}
										>
											v{ver.version}
										</button>
									{/each}
								</div>
							{/if}

							<button
								type="button"
								onclick={copyMarkdown}
								class="border-border text-muted-foreground hover:text-foreground rounded border px-2 py-1 font-mono text-[11px] transition-colors"
							>
								{copied ? 'Copied ✓' : 'Copy MD'}
							</button>
							<button
								type="button"
								onclick={() => fullDialogEl?.showModal()}
								class="border-border text-muted-foreground hover:text-foreground rounded border px-2 py-1 font-mono text-[11px] transition-colors"
							>
								Expand
							</button>
						</div>
					</header>

					<div
						use:safeHtml={renderedHtml}
						class="text-foreground/90 max-h-[460px] overflow-y-auto px-5 py-4 text-sm leading-relaxed [&_a]:text-sky-300 [&_a]:underline [&_blockquote]:border-border [&_blockquote]:text-muted-foreground [&_blockquote]:my-2 [&_blockquote]:border-l-2 [&_blockquote]:pl-3 [&_blockquote]:italic [&_code:not(pre_code)]:bg-muted [&_code:not(pre_code)]:rounded [&_code:not(pre_code)]:px-1 [&_code:not(pre_code)]:py-0.5 [&_code:not(pre_code)]:font-mono [&_code:not(pre_code)]:text-[0.88em] [&_h1]:mb-2 [&_h1]:text-base [&_h1]:font-semibold [&_h2]:mt-4 [&_h2]:mb-1.5 [&_h2]:text-sm [&_h2]:font-semibold [&_h3]:mt-3 [&_h3]:mb-1 [&_h3]:text-sm [&_h3]:font-medium [&_li]:my-0.5 [&_ol]:my-1.5 [&_ol]:list-decimal [&_ol]:pl-5 [&_p]:my-2 [&_pre]:bg-muted/70 [&_pre]:my-2 [&_pre]:overflow-x-auto [&_pre]:rounded [&_pre]:p-3 [&_pre]:font-mono [&_pre]:text-xs [&_table]:my-2 [&_table]:w-full [&_table]:border-collapse [&_td]:border-border [&_td]:border [&_td]:px-2 [&_td]:py-1 [&_th]:border-border [&_th]:bg-muted/50 [&_th]:border [&_th]:px-2 [&_th]:py-1 [&_th]:text-left [&_ul]:my-1.5 [&_ul]:list-disc [&_ul]:pl-5"
					></div>
				</div>

				<dialog
					bind:this={fullDialogEl}
					closedby="any"
					use:lightDismissDialog
					aria-labelledby="artifact-dialog-title-{selected.id}"
					class="border-border bg-card text-foreground m-auto max-h-[88vh] w-[min(92vw,60rem)] rounded-lg border p-0 shadow-2xl"
				>
					<div class="flex max-h-[88vh] flex-col">
						<header class="border-border flex items-center justify-between border-b px-5 py-3">
							<div>
								<span class="text-muted-foreground font-mono text-[10px] uppercase">
									{selected.kind} · v{selected.version}
								</span>
								<h2 id="artifact-dialog-title-{selected.id}" class="font-mono text-sm font-semibold">
									{selected.title}
								</h2>
							</div>
							<button
								type="button"
								onclick={() => fullDialogEl?.close()}
								class="border-border text-muted-foreground hover:text-foreground rounded border px-2.5 py-1 font-mono text-xs"
							>
								Close
							</button>
						</header>
						<div
							use:safeHtml={renderedHtml}
							class="flex-1 overflow-y-auto px-6 py-4 text-sm leading-relaxed [&_a]:text-sky-300 [&_a]:underline [&_code:not(pre_code)]:bg-muted [&_code:not(pre_code)]:rounded [&_code:not(pre_code)]:px-1 [&_code:not(pre_code)]:font-mono [&_h1]:mb-2 [&_h1]:text-lg [&_h1]:font-semibold [&_h2]:mt-4 [&_h2]:mb-1.5 [&_h2]:text-base [&_h2]:font-semibold [&_li]:my-0.5 [&_ol]:list-decimal [&_ol]:pl-5 [&_p]:my-2 [&_pre]:bg-muted/70 [&_pre]:overflow-x-auto [&_pre]:rounded [&_pre]:p-3 [&_pre]:font-mono [&_pre]:text-xs [&_ul]:list-disc [&_ul]:pl-5"
						></div>
					</div>
				</dialog>
			{/if}
		</div>
	{/if}
</div>

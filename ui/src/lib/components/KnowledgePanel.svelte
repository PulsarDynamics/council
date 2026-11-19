<script lang="ts">
	import { untrack } from 'svelte';
	import {
		listKnowledgeSources,
		searchKnowledge,
		uploadKnowledgeDocument,
		uploadProjectDocument
	} from '$lib/api';
	import { cn } from '$lib/cn';
	import { lightDismissDialog } from '$lib/formValidation';
	import type {
		IngestResult,
		Project,
		SearchHit,
		SourceSummary,
		SourceType
	} from '$lib/types';

	interface Props {
		projects?: Project[];
		fixedCollection?: string | null;
		fixedProjectId?: string | null;
		demoMode?: boolean;
		demoSources?: SourceSummary[];
		demoHits?: SearchHit[];
		onIndexed?: (res: IngestResult) => void;
	}

	let {
		projects = [],
		fixedCollection = null,
		fixedProjectId = null,
		demoMode = false,
		demoSources = [],
		demoHits = [],
		onIndexed
	}: Props = $props();

	const SOURCE_TYPES: { id: 'all' | SourceType; label: string }[] = [
		{ id: 'all', label: 'All types' },
		{ id: 'web', label: 'Web' },
		{ id: 'pdf', label: 'PDF' },
		{ id: 'markdown', label: 'Markdown' },
		{ id: 'code', label: 'Code' },
		{ id: 'artifact', label: 'Artifact' }
	];

	let selectedCollection = $state('company_kb');
	const activeCollection = $derived(fixedCollection || selectedCollection);

	const activeProject = $derived.by(() => {
		if (fixedProjectId) {
			return projects.find((p) => p.id === fixedProjectId) ?? null;
		}
		return projects.find((p) => p.qdrant_collection === activeCollection) ?? null;
	});

	let sources: SourceSummary[] = $state([]);
	let loadingSources = $state(false);
	let sourcesError = $state('');

	let query = $state('');
	let sourceTypeFilter: 'all' | SourceType = $state('all');
	let activeDocFilter: { docId: string; title: string } | null = $state(null);
	let hits: SearchHit[] = $state([]);
	let searching = $state(false);
	let searchError = $state('');
	let hasSearched = $state(false);

	// Upload state
	let pendingFile: File | null = $state(null);
	let uploadTitle = $state('');
	let uploadSourceUri = $state('');
	let uploading = $state(false);
	let uploadError = $state('');
	let uploadSuccess: IngestResult | null = $state(null);
	let isDragging = $state(false);
	let fileInputEl: HTMLInputElement | undefined = $state();

	// Citation drawer/modal state
	let inspectedHit: SearchHit | null = $state(null);
	let citationDialogEl: HTMLDialogElement | undefined = $state();

	$effect(() => {
		const col = activeCollection;
		const filterType = sourceTypeFilter === 'all' ? undefined : sourceTypeFilter;
		const isDemo = demoMode;
		const dSources = demoSources;
		const dHits = demoHits;

		untrack(() => {
			activeDocFilter = null;
			sourcesError = '';
		});

		if (isDemo) {
			sources = filterType
				? dSources.filter((s) => s.source_type === filterType)
				: dSources;
			hits = filterType ? dHits.filter((h) => h.citation.source_type === filterType) : dHits;
			hasSearched = true;
			return;
		}

		void fetchSources(col, filterType);
	});

	async function fetchSources(collection: string, source_type?: SourceType) {
		loadingSources = true;
		sourcesError = '';
		try {
			sources = await listKnowledgeSources({ collection, source_type, limit: 100 });
		} catch (e) {
			sourcesError = e instanceof Error ? e.message : String(e);
			sources = [];
		} finally {
			loadingSources = false;
		}
	}

	async function runSearch(e?: SubmitEvent) {
		e?.preventDefault();
		const q = query.trim();
		const filterType = sourceTypeFilter === 'all' ? undefined : sourceTypeFilter;
		searchError = '';
		hasSearched = true;

		if (demoMode) {
			const needle = q.toLowerCase();
			hits = demoHits.filter((h) => {
				if (filterType && h.citation.source_type !== filterType) return false;
				if (activeDocFilter && h.citation.doc_id !== activeDocFilter.docId) return false;
				if (!needle) return true;
				return (
					h.text.toLowerCase().includes(needle) ||
					h.citation.title.toLowerCase().includes(needle) ||
					(h.citation.section ?? '').toLowerCase().includes(needle)
				);
			});
			return;
		}

		if (!q && !activeDocFilter) {
			searchError = 'Enter a search query or click a document in the sources list.';
			hits = [];
			return;
		}

		searching = true;
		try {
			hits = await searchKnowledge({
				collection: activeCollection,
				query: q || activeDocFilter?.title || 'summary',
				source_type: filterType,
				doc_id: activeDocFilter?.docId,
				limit: 12
			});
		} catch (e2) {
			searchError = e2 instanceof Error ? e2.message : String(e2);
			hits = [];
		} finally {
			searching = false;
		}
	}

	function pickDocFilter(src: SourceSummary) {
		activeDocFilter = { docId: src.doc_id, title: src.title };
		if (!query.trim()) query = src.title;
		void runSearch();
	}

	function handleFilePick(files: FileList | null) {
		const f = files?.[0] ?? null;
		pendingFile = f;
		uploadError = '';
		uploadSuccess = null;
	}

	function onDropFile(e: DragEvent) {
		e.preventDefault();
		isDragging = false;
		handleFilePick(e.dataTransfer?.files ?? null);
	}

	async function handleUpload(e: SubmitEvent) {
		e.preventDefault();
		if (!pendingFile || uploading) return;
		uploadError = '';
		uploadSuccess = null;

		if (demoMode) {
			const simulated: IngestResult = {
				doc_id: crypto.randomUUID(),
				collection: activeCollection,
				source_uri: uploadSourceUri.trim() || `upload://${pendingFile.name}`,
				chunk_count: 4,
				skipped_unchanged: false
			};
			uploadSuccess = simulated;
			sources = [
				{
					doc_id: simulated.doc_id,
					title: uploadTitle.trim() || pendingFile.name,
					source_uri: simulated.source_uri,
					source_type: pendingFile.name.toLowerCase().endsWith('.pdf') ? 'pdf' : 'markdown',
					chunk_count: simulated.chunk_count,
					ingested_by: 'user',
					ingested_at: new Date().toISOString()
				},
				...sources
			];
			pendingFile = null;
			uploadTitle = '';
			uploadSourceUri = '';
			if (fileInputEl) fileInputEl.value = '';
			onIndexed?.(simulated);
			return;
		}

		uploading = true;
		try {
			const opts = {
				title: uploadTitle.trim() || undefined,
				source_uri: uploadSourceUri.trim() || undefined,
				ingested_by: 'user'
			};
			const targetProjId = fixedProjectId ?? activeProject?.id ?? null;
			const res = targetProjId
				? await uploadProjectDocument(targetProjId, pendingFile, opts)
				: await uploadKnowledgeDocument(pendingFile, {
						collection: activeCollection,
						...opts
					});

			uploadSuccess = res;
			pendingFile = null;
			uploadTitle = '';
			uploadSourceUri = '';
			if (fileInputEl) fileInputEl.value = '';
			await fetchSources(
				activeCollection,
				sourceTypeFilter === 'all' ? undefined : sourceTypeFilter
			);
			onIndexed?.(res);
		} catch (e2) {
			uploadError = e2 instanceof Error ? e2.message : String(e2);
		} finally {
			uploading = false;
		}
	}

	function openCitation(hit: SearchHit) {
		inspectedHit = hit;
		citationDialogEl?.showModal();
	}

	function safeHttpUrl(uri: string): string | null {
		if (uri.startsWith('https://') || uri.startsWith('http://')) return uri;
		return null;
	}
</script>

<div class="space-y-4">
	<!-- Collection switcher + stats bar -->
	<div class="border-border bg-card/40 flex flex-wrap items-center justify-between gap-3 rounded border px-3.5 py-2.5">
		<div class="flex flex-wrap items-center gap-2 font-mono text-xs">
			<span class="text-muted-foreground text-[10px] uppercase tracking-wider">Collection</span>
			{#if fixedCollection}
				<span class="border-primary/40 bg-primary/10 text-foreground rounded border px-2 py-0.5">
					{fixedCollection}
				</span>
			{:else}
				<select
					aria-label="Knowledge collection"
					bind:value={selectedCollection}
					class="border-input bg-background rounded border px-2 py-1 text-xs focus:outline-none"
				>
					<option value="company_kb">company_kb (shared default)</option>
					{#each projects as proj (proj.id)}
						<option value={proj.qdrant_collection}>
							{proj.name} ({proj.qdrant_collection})
						</option>
					{/each}
				</select>
			{/if}
		</div>

		<button
			type="button"
			onclick={() =>
				!demoMode &&
				fetchSources(activeCollection, sourceTypeFilter === 'all' ? undefined : sourceTypeFilter)}
			class="border-border text-muted-foreground hover:text-foreground rounded border px-2.5 py-1 font-mono text-[11px] transition-colors"
		>
			{loadingSources ? 'Syncing…' : `Refresh (${sources.length} sources)`}
		</button>
	</div>

	<div class="grid gap-4 xl:grid-cols-[minmax(0,1fr)_320px]">
		<!-- Left: Hybrid Search + Hits -->
		<div class="space-y-4">
			<form onsubmit={runSearch} class="border-border bg-card/30 space-y-3 rounded border p-3.5">
				<div class="flex flex-wrap gap-2">
					<input
						type="search"
						aria-label="Hybrid search query"
						bind:value={query}
						placeholder="Search architecture specs, API docs, error traces (dense + BM25 RRF)…"
						class="border-input bg-background min-w-0 flex-1 rounded border px-3 py-1.5 text-sm focus:outline-none"
					/>
					<button
						type="submit"
						disabled={searching}
						class="bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 rounded px-3.5 py-1.5 font-mono text-xs font-semibold transition-opacity"
					>
						{searching ? 'Searching…' : 'Search RRF'}
					</button>
				</div>

				<div class="flex flex-wrap items-center gap-1.5">
					{#each SOURCE_TYPES as st (st.id)}
						<button
							type="button"
							onclick={() => (sourceTypeFilter = st.id)}
							class={cn(
								'rounded border px-2 py-0.5 font-mono text-[10px] transition-colors',
								sourceTypeFilter === st.id
									? 'border-primary bg-primary/15 text-foreground'
									: 'border-border text-muted-foreground hover:text-foreground'
							)}
						>
							{st.label}
						</button>
					{/each}

					{#if activeDocFilter}
						<span class="border-primary/40 bg-primary/10 text-primary ml-auto flex items-center gap-1.5 rounded border px-2 py-0.5 font-mono text-[10px]">
							doc: {activeDocFilter.title}
							<button
								type="button"
								aria-label="Clear document filter"
								onclick={() => (activeDocFilter = null)}
								class="hover:text-foreground font-bold"
							>
								×
							</button>
						</span>
					{/if}
				</div>
			</form>

			{#if searchError}
				<div
					role="alert"
					class="border-destructive/50 bg-destructive/15 text-rose-200 rounded border px-3 py-2 font-mono text-xs"
				>
					{searchError}
				</div>
			{/if}

			{#if hasSearched && hits.length === 0 && !searching && !searchError}
				<div class="border-border text-muted-foreground rounded border border-dashed p-5 text-center font-mono text-xs">
					No matching chunks found in <code class="text-foreground">{activeCollection}</code>.
				</div>
			{:else if hits.length > 0}
				<ul class="space-y-2.5">
					{#each hits as hit (hit.citation.doc_id + ':' + hit.citation.chunk_index)}
						{@const externalUrl = safeHttpUrl(hit.citation.source_uri)}
						<li class="border-border bg-card/50 rounded border p-3.5">
							<div class="flex flex-wrap items-center justify-between gap-2 font-mono text-[10px]">
								<div class="flex flex-wrap items-center gap-1.5">
									<span class="bg-primary/15 text-primary rounded px-1.5 py-0.5 font-semibold">
										score {hit.score.toFixed(3)}
									</span>
									<span class="bg-muted rounded px-1.5 py-0.5 uppercase">
										{hit.citation.source_type}
									</span>
									<span class="text-foreground font-semibold">{hit.citation.title}</span>
								</div>
								<span class="text-muted-foreground">
									by {hit.ingested_by} · chunk #{hit.citation.chunk_index}
								</span>
							</div>

							<p class="text-foreground/90 mt-2 text-sm leading-relaxed">{hit.text}</p>

							<div class="border-border/70 mt-2.5 flex flex-wrap items-center gap-2 border-t pt-2 font-mono text-[10px]">
								<button
									type="button"
									onclick={() => openCitation(hit)}
									class="border-primary/40 bg-primary/10 text-primary hover:bg-primary/20 rounded border px-2 py-0.5 transition-colors"
								>
									Inspect Citation ↗
								</button>

								{#if hit.citation.page !== undefined}
									<span class="bg-muted text-muted-foreground rounded px-1.5 py-0.5">
										p. {hit.citation.page}
									</span>
								{/if}
								{#if hit.citation.line_start !== undefined}
									<span class="bg-muted text-muted-foreground rounded px-1.5 py-0.5">
										L{hit.citation.line_start}–L{hit.citation.line_end ?? hit.citation.line_start}
									</span>
								{/if}
								{#if hit.citation.section}
									<span class="text-muted-foreground truncate max-w-xs">
										§ {hit.citation.section}
									</span>
								{/if}

								{#if externalUrl}
									<a
										href={externalUrl}
										target="_blank"
										rel="noopener noreferrer"
										class="ml-auto text-sky-300 underline hover:text-sky-200"
									>
										source link ↗
									</a>
								{:else}
									<span class="text-muted-foreground ml-auto truncate max-w-[220px]">
										{hit.citation.source_uri}
									</span>
								{/if}
							</div>
						</li>
					{/each}
				</ul>
			{/if}
		</div>

		<!-- Right: Upload Dropzone + Indexed Sources Catalog -->
		<div class="space-y-4">
			<form
				onsubmit={handleUpload}
				class="border-border bg-card/30 space-y-2.5 rounded border p-3.5"
			>
				<h3 class="text-muted-foreground font-mono text-[10px] font-semibold uppercase tracking-[0.18em]">
					Ingest Document (25 MiB max)
				</h3>

				<div
					role="region"
					aria-label="Document upload dropzone"
					ondragover={(e) => {
						e.preventDefault();
						isDragging = true;
					}}
					ondragleave={() => (isDragging = false)}
					ondrop={onDropFile}
					class={cn(
						'rounded border border-dashed p-3 text-center transition-colors',
						isDragging ? 'border-primary bg-primary/10' : 'border-border bg-background/50'
					)}
				>
					<input
						bind:this={fileInputEl}
						id="kb-file-input"
						type="file"
						accept=".md,.txt,.html,.htm,.rs,.ts,.tsx,.js,.py,.json,.toml,.yaml,.yml,.pdf,.docx,.pptx,.png,.jpg,.jpeg"
						onchange={(e) => handleFilePick((e.currentTarget as HTMLInputElement).files)}
						class="sr-only"
					/>
					<label
						for="kb-file-input"
						class="cursor-pointer font-mono text-xs text-foreground underline hover:text-primary"
					>
						{pendingFile ? pendingFile.name : 'Choose a file or drop it here'}
					</label>
					<p class="text-muted-foreground mt-1 font-mono text-[10px]">
						MD, Code, HTML (native Rust) · PDF, DOCX, Images (Docling sidecar)
					</p>
				</div>

				<input
					type="text"
					aria-label="Document title override"
					bind:value={uploadTitle}
					placeholder={pendingFile ? pendingFile.name : 'Optional title override…'}
					class="border-input bg-background w-full rounded border px-2.5 py-1 text-xs focus:outline-none"
				/>
				<input
					type="text"
					aria-label="Source URI override"
					bind:value={uploadSourceUri}
					placeholder="Optional canonical source_uri…"
					class="border-input bg-background w-full rounded border px-2.5 py-1 text-xs focus:outline-none"
				/>

				{#if uploadError}
					<div
						role="alert"
						class="border-destructive/50 bg-destructive/15 text-rose-200 rounded border px-2.5 py-1.5 font-mono text-[11px]"
					>
						{uploadError}
						{#if uploadError.includes('COUNCIL_INGEST_URL')}
							<p class="text-muted-foreground mt-1">
								Start the multimodal sidecar via <code class="text-foreground">docker compose --profile multimodal up -d ingest</code>.
							</p>
						{/if}
					</div>
				{/if}

				{#if uploadSuccess}
					<div class="border-emerald-500/40 bg-emerald-950/25 text-emerald-200 rounded border px-2.5 py-1.5 font-mono text-[11px]">
						{uploadSuccess.skipped_unchanged
							? `Unchanged — matched existing doc ${uploadSuccess.doc_id.slice(0, 8)}`
							: `Indexed ${uploadSuccess.chunk_count} chunks → ${uploadSuccess.collection}`}
					</div>
				{/if}

				<button
					type="submit"
					disabled={!pendingFile || uploading}
					class="bg-secondary text-secondary-foreground hover:bg-primary hover:text-primary-foreground disabled:opacity-40 w-full rounded py-1.5 font-mono text-xs font-semibold transition-colors"
				>
					{uploading ? 'Indexing…' : 'Index into Qdrant →'}
				</button>
			</form>

			<div class="border-border bg-card/30 rounded border p-3.5">
				<div class="mb-2 flex items-center justify-between font-mono text-[10px]">
					<span class="text-muted-foreground font-semibold uppercase tracking-[0.18em]">
						Indexed Sources
					</span>
					<span class="text-muted-foreground">{sources.length}</span>
				</div>

				{#if sourcesError}
					<p class="text-rose-300 font-mono text-[11px]">{sourcesError}</p>
				{:else if sources.length === 0}
					<p class="text-muted-foreground font-mono text-[11px]">
						No documents indexed in this collection yet.
					</p>
				{:else}
					<ul class="divide-border max-h-72 divide-y overflow-y-auto">
						{#each sources as src (src.doc_id)}
							<li class="py-2 first:pt-0 last:pb-0">
								<button
									type="button"
									onclick={() => pickDocFilter(src)}
									class="group w-full text-left"
								>
									<div class="flex items-center justify-between gap-2 font-mono text-[10px]">
										<span class="bg-muted rounded px-1 py-px uppercase">
											{src.source_type}
										</span>
										<span class="text-muted-foreground">{src.chunk_count} chunks</span>
									</div>
									<p class="group-hover:text-primary mt-1 truncate text-xs font-medium transition-colors">
										{src.title}
									</p>
									<p class="text-muted-foreground truncate font-mono text-[10px]">
										{src.source_uri}
									</p>
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			</div>
		</div>
	</div>
</div>

<!-- Native Citation Inspector Modal -->
<dialog
	bind:this={citationDialogEl}
	closedby="any"
	use:lightDismissDialog
	aria-labelledby="citation-dialog-title"
	class="border-border bg-card text-foreground m-auto max-h-[85vh] w-[min(90vw,44rem)] rounded-lg border p-0 shadow-2xl"
>
	{#if inspectedHit}
		{@const c = inspectedHit.citation}
		{@const extUrl = safeHttpUrl(c.source_uri)}
		<div class="flex max-h-[85vh] flex-col">
			<header class="border-border flex items-center justify-between border-b px-5 py-3">
				<div class="min-w-0">
					<span class="text-muted-foreground font-mono text-[10px] uppercase">
						Auditable Qdrant Citation · {c.source_type} · score {inspectedHit.score.toFixed(3)}
					</span>
					<h2 id="citation-dialog-title" class="truncate font-mono text-sm font-semibold">
						{c.title}
					</h2>
				</div>
				<button
					type="button"
					onclick={() => citationDialogEl?.close()}
					class="border-border text-muted-foreground hover:text-foreground rounded border px-2.5 py-1 font-mono text-xs"
				>
					Close
				</button>
			</header>

			<div class="space-y-4 overflow-y-auto p-5">
				<dl class="border-border bg-background/60 grid grid-cols-2 gap-x-4 gap-y-2 rounded border p-3 font-mono text-[11px]">
					<div>
						<dt class="text-muted-foreground text-[10px]">Document UUID</dt>
						<dd class="truncate">{c.doc_id}</dd>
					</div>
					<div>
						<dt class="text-muted-foreground text-[10px]">Chunk Index</dt>
						<dd>#{c.chunk_index}</dd>
					</div>
					{#if c.page !== undefined}
						<div>
							<dt class="text-muted-foreground text-[10px]">Page</dt>
							<dd>{c.page}</dd>
						</div>
					{/if}
					{#if c.line_start !== undefined}
						<div>
							<dt class="text-muted-foreground text-[10px]">Lines</dt>
							<dd>{c.line_start}–{c.line_end ?? c.line_start}</dd>
						</div>
					{/if}
					{#if c.section}
						<div class="col-span-2">
							<dt class="text-muted-foreground text-[10px]">Section</dt>
							<dd>{c.section}</dd>
						</div>
					{/if}
					{#if c.bbox}
						<div class="col-span-2">
							<dt class="text-muted-foreground text-[10px]">Normalized BBox</dt>
							<dd>[{c.bbox.map((v) => v.toFixed(3)).join(', ')}]</dd>
						</div>
					{/if}
					<div class="col-span-2">
						<dt class="text-muted-foreground text-[10px]">Source URI</dt>
						<dd class="truncate">
							{#if extUrl}
								<a
									href={extUrl}
									target="_blank"
									rel="noopener noreferrer"
									class="text-sky-300 underline hover:text-sky-200"
								>
									{extUrl} ↗
								</a>
							{:else}
								{c.source_uri}
							{/if}
						</dd>
					</div>
				</dl>

				<div class="border-border bg-background rounded border p-3.5">
					<p class="text-muted-foreground mb-1.5 font-mono text-[10px] uppercase tracking-wider">
						Indexed Chunk Text
					</p>
					<p class="whitespace-pre-wrap text-sm leading-relaxed">{inspectedHit.text}</p>
				</div>
			</div>
		</div>
	{/if}
</dialog>

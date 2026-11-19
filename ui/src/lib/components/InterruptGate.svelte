<script lang="ts">
	import { accentOf } from '$lib/agentColors';
	import { cn } from '$lib/cn';
	import { afterInteractionValidation, lightDismissDialog } from '$lib/formValidation';
	import { renderMarkdownRaw, safeHtml } from '$lib/markdown';
	import type {
		HumanInterruptRecord,
		ResumeWorkflowRequest,
		WorkflowRunRecord
	} from '$lib/types';

	interface Props {
		interrupt: HumanInterruptRecord;
		run: WorkflowRunRecord;
		submitting?: boolean;
		error?: string;
		onSubmit: (req: ResumeWorkflowRequest) => Promise<void> | void;
	}

	let { interrupt, run, submitting = false, error = '', onSubmit }: Props = $props();

	let revisionFeedback = $state('');
	let qaGuidance = $state('');
	let askAnswer = $state('');

	let prdDialogEl: HTMLDialogElement | undefined = $state();
	let abortDialogEl: HTMLDialogElement | undefined = $state();

	// Reset local form buffers when switching to a different interrupt record.
	$effect(() => {
		void interrupt.id;
		revisionFeedback = '';
		qaGuidance = '';
		askAnswer = '';
	});

	function payloadObject(): Record<string, unknown> {
		if (interrupt.payload && typeof interrupt.payload === 'object' && !Array.isArray(interrupt.payload)) {
			return interrupt.payload as Record<string, unknown>;
		}
		return {};
	}

	function strField(obj: Record<string, unknown>, key: string): string {
		const v = obj[key];
		return typeof v === 'string' ? v : '';
	}

	function numField(obj: Record<string, unknown>, key: string, fallback: number): number {
		const v = obj[key];
		return typeof v === 'number' ? v : fallback;
	}

	function strArrayField(obj: Record<string, unknown>, key: string): string[] {
		const v = obj[key];
		return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
	}

	const payload = $derived(payloadObject());
	const prdMarkdown = $derived(
		strField(payload, 'prd_markdown') || run.company_state.prd_markdown || ''
	);
	const marketSummary = $derived(
		strField(payload, 'market_research_summary') || run.company_state.market_research_summary || ''
	);
	const qaTrace = $derived(
		strField(payload, 'qa_error_trace') || run.company_state.qa_error_trace || 'No trace recorded.'
	);
	const changedFiles = $derived.by(() => {
		const fromPayload = strArrayField(payload, 'changed_files');
		return fromPayload.length > 0 ? fromPayload : run.company_state.changed_files;
	});
	const retryCount = $derived(numField(payload, 'retry_count', run.retry_count));
	const maxRetries = $derived(numField(payload, 'max_retries', run.max_retries));
	const askingAgent = $derived(strField(payload, 'agent') || 'agent');
	const askingStage = $derived(strField(payload, 'stage') || run.current_stage);
	const questionText = $derived(strField(payload, 'question') || 'Clarification requested.');

	const prdHtml = $derived(renderMarkdownRaw(prdMarkdown));

	function handleApprovePrd() {
		if (submitting) return;
		void onSubmit({
			interrupt_id: interrupt.id,
			kind: 'prd_review',
			approved: true
		});
	}

	function handleRejectPrd(e: SubmitEvent) {
		e.preventDefault();
		const form = e.currentTarget as HTMLFormElement;
		if (!form.reportValidity() || submitting) return;
		const trimmed = revisionFeedback.trim();
		if (!trimmed) return;
		void onSubmit({
			interrupt_id: interrupt.id,
			kind: 'prd_review',
			approved: false,
			feedback: trimmed
		});
	}

	function handleRetryQa(e: SubmitEvent) {
		e.preventDefault();
		if (submitting) return;
		const trimmed = qaGuidance.trim();
		void onSubmit({
			interrupt_id: interrupt.id,
			kind: 'qa_escalation',
			action: 'retry',
			guidance: trimmed || undefined
		});
	}

	function handleAbortClose() {
		if (!abortDialogEl) return;
		const decision = abortDialogEl.returnValue;
		abortDialogEl.returnValue = '';
		if (decision === 'abort' && !submitting) {
			const trimmed = qaGuidance.trim();
			void onSubmit({
				interrupt_id: interrupt.id,
				kind: 'qa_escalation',
				action: 'abort',
				guidance: trimmed || undefined
			});
		}
	}

	function handleAskSubmit(e: SubmitEvent) {
		e.preventDefault();
		const form = e.currentTarget as HTMLFormElement;
		if (!form.reportValidity() || submitting) return;
		const trimmed = askAnswer.trim();
		if (!trimmed) return;
		void onSubmit({
			interrupt_id: interrupt.id,
			kind: 'ask_user',
			answer: trimmed
		});
	}

	function kindLabel(): string {
		if (interrupt.kind === 'prd_review') return 'PRD Review Approval';
		if (interrupt.kind === 'qa_escalation') return 'QA Retry Escalation';
		return 'Agent Clarification Needed';
	}
</script>

<section
	aria-label="Human-in-the-loop interrupt gate"
	class="border-primary/60 bg-primary/8 rounded-lg border p-4 shadow-[0_0_28px_-12px_var(--primary)]"
>
	<header class="mb-3 flex flex-wrap items-center justify-between gap-2">
		<div class="flex items-center gap-2">
			<span class="bg-primary size-2 animate-pulse rounded-full"></span>
			<span class="text-primary font-mono text-[11px] font-semibold tracking-[0.16em] uppercase">
				Human Interrupt Gate
			</span>
			<span class="bg-card border-border rounded border px-2 py-0.5 font-mono text-[11px]">
				{kindLabel()}
			</span>
		</div>
		<span class="text-muted-foreground font-mono text-[10px]">
			interrupt {interrupt.id.slice(0, 8)} · stage {run.current_stage}
		</span>
	</header>

	{#if error}
		<div
			role="alert"
			class="border-destructive/50 bg-destructive/15 text-rose-200 mb-3 rounded border px-3 py-2 font-mono text-xs"
		>
			{error}
		</div>
	{/if}

	{#if interrupt.kind === 'prd_review'}
		<div class="space-y-4">
			{#if marketSummary}
				<div class="border-border bg-background/60 rounded border p-3">
					<p class="text-muted-foreground mb-1 font-mono text-[10px] uppercase tracking-wider">
						Market Research Summary
					</p>
					<p class="text-sm leading-relaxed">{marketSummary}</p>
				</div>
			{/if}

			<div class="border-border bg-background/80 rounded border">
				<div class="border-border flex items-center justify-between border-b px-3 py-2">
					<span class="text-muted-foreground font-mono text-[10px] uppercase tracking-wider">
						PRD Preview
					</span>
					<button
						type="button"
						onclick={() => prdDialogEl?.showModal()}
						class="border-border text-muted-foreground hover:text-foreground rounded border px-2 py-0.5 font-mono text-[11px] transition-colors"
					>
						Expand PRD
					</button>
				</div>
				<div
					use:safeHtml={prdHtml}
					class="prose-sm text-foreground/90 max-h-64 overflow-y-auto px-4 py-3 text-sm leading-relaxed [&_h1]:mb-2 [&_h1]:text-base [&_h1]:font-semibold [&_h2]:mt-3 [&_h2]:mb-1 [&_h2]:text-sm [&_h2]:font-semibold [&_li]:my-0.5 [&_ol]:list-decimal [&_ol]:pl-5 [&_p]:my-1.5 [&_ul]:list-disc [&_ul]:pl-5 [&_code:not(pre_code)]:bg-muted [&_code:not(pre_code)]:rounded [&_code:not(pre_code)]:px-1 [&_code:not(pre_code)]:font-mono [&_code:not(pre_code)]:text-[0.88em] [&_pre]:bg-muted/70 [&_pre]:overflow-x-auto [&_pre]:rounded [&_pre]:p-2.5 [&_pre]:font-mono [&_pre]:text-xs"
				></div>
			</div>

			<div class="grid gap-4 lg:grid-cols-[auto_minmax(0,1fr)] lg:items-start">
				<button
					type="button"
					disabled={submitting}
					onclick={handleApprovePrd}
					class="bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 rounded px-4 py-2 font-mono text-xs font-semibold transition-opacity"
				>
					{submitting ? 'Submitting…' : 'Approve & Launch Engineering →'}
				</button>

				<form
					novalidate
					use:afterInteractionValidation
					onsubmit={handleRejectPrd}
					class="border-border bg-card/70 rounded border p-3"
				>
					<label
						for="prd-feedback-{interrupt.id}"
						class="text-muted-foreground block font-mono text-[11px]"
					>
						Request PRD revision (requires feedback)
					</label>
					<textarea
						id="prd-feedback-{interrupt.id}"
						bind:value={revisionFeedback}
						required
						minlength={3}
						rows={2}
						data-error="prd-feedback-err-{interrupt.id}"
						placeholder="Specify missing acceptance criteria, constraints, or scope cuts…"
						class="border-input bg-background mt-1.5 w-full rounded border px-2.5 py-1.5 text-sm focus:outline-none"
					></textarea>
					<p id="prd-feedback-err-{interrupt.id}" class="field-error">
						<span role="img" aria-label="Error">⚠</span> Enter revision feedback before requesting changes.
					</p>
					<div class="mt-2 flex justify-end">
						<button
							type="submit"
							disabled={submitting}
							class="border-border hover:bg-muted disabled:opacity-50 rounded border px-3 py-1.5 font-mono text-xs transition-colors"
						>
							Request Revision ↺
						</button>
					</div>
				</form>
			</div>
		</div>

		<dialog
			bind:this={prdDialogEl}
			closedby="any"
			use:lightDismissDialog
			aria-labelledby="prd-dialog-title-{interrupt.id}"
			class="border-border bg-card text-foreground m-auto max-h-[85vh] w-[min(90vw,56rem)] rounded-lg border p-0 shadow-2xl"
		>
			<div class="flex max-h-[85vh] flex-col">
				<header class="border-border flex items-center justify-between border-b px-5 py-3">
					<h2 id="prd-dialog-title-{interrupt.id}" class="font-mono text-sm font-semibold">
						Full PRD · Run {run.id.slice(0, 8)}
					</h2>
					<button
						type="button"
						onclick={() => prdDialogEl?.close()}
						class="border-border text-muted-foreground hover:text-foreground rounded border px-2.5 py-1 font-mono text-xs"
					>
						Close
					</button>
				</header>
				<div
					use:safeHtml={prdHtml}
					class="flex-1 overflow-y-auto px-6 py-4 text-sm leading-relaxed [&_h1]:mb-2 [&_h1]:text-lg [&_h1]:font-semibold [&_h2]:mt-4 [&_h2]:mb-1.5 [&_h2]:text-base [&_h2]:font-semibold [&_li]:my-0.5 [&_ol]:list-decimal [&_ol]:pl-5 [&_p]:my-2 [&_ul]:list-disc [&_ul]:pl-5 [&_code:not(pre_code)]:bg-muted [&_code:not(pre_code)]:rounded [&_code:not(pre_code)]:px-1 [&_code:not(pre_code)]:font-mono [&_pre]:bg-muted/70 [&_pre]:overflow-x-auto [&_pre]:rounded [&_pre]:p-3 [&_pre]:font-mono [&_pre]:text-xs"
				></div>
			</div>
		</dialog>
	{:else if interrupt.kind === 'qa_escalation'}
		<div class="space-y-4">
			<div class="flex flex-wrap items-center gap-2 font-mono text-xs">
				<span class="border-rose-500/40 bg-rose-950/40 text-rose-200 rounded border px-2 py-0.5">
					QA failed {retryCount}/{maxRetries} retries
				</span>
				{#each changedFiles as file (file)}
					<span class="border-border bg-background text-muted-foreground rounded border px-2 py-0.5 text-[11px]">
						{file}
					</span>
				{/each}
			</div>

			<div class="border-border bg-background rounded border p-3">
				<p class="text-muted-foreground mb-1 font-mono text-[10px] uppercase tracking-wider">
					Latest QA Error Trace
				</p>
				<pre class="text-rose-200/90 max-h-48 overflow-auto font-mono text-xs leading-relaxed">{qaTrace}</pre>
			</div>

			<form onsubmit={handleRetryQa} class="space-y-3">
				<div>
					<label
						for="qa-guidance-{interrupt.id}"
						class="text-muted-foreground block font-mono text-[11px]"
					>
						Operator guidance for Architect retry (optional)
					</label>
					<textarea
						id="qa-guidance-{interrupt.id}"
						bind:value={qaGuidance}
						rows={2}
						placeholder="Hint which invariant, dependency, or edge case to fix…"
						class="border-input bg-background mt-1.5 w-full rounded border px-2.5 py-1.5 text-sm focus:outline-none"
					></textarea>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-2">
					<button
						type="submit"
						disabled={submitting}
						class="bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 rounded px-4 py-2 font-mono text-xs font-semibold transition-opacity"
					>
						{submitting ? 'Submitting…' : 'Reset Retries & Retry Engineering ↺'}
					</button>

					<button
						type="button"
						disabled={submitting}
						onclick={() => abortDialogEl?.showModal()}
						class="border-destructive/60 text-rose-200 hover:bg-destructive/20 disabled:opacity-50 rounded border px-3 py-2 font-mono text-xs transition-colors"
					>
						Abort Run…
					</button>
				</div>
			</form>
		</div>

		<dialog
			bind:this={abortDialogEl}
			onclose={handleAbortClose}
			aria-labelledby="abort-dialog-title-{interrupt.id}"
			class="border-border bg-card text-foreground m-auto max-w-md rounded-lg border p-5 shadow-2xl"
		>
			<h2 id="abort-dialog-title-{interrupt.id}" class="font-mono text-sm font-semibold">
				Abort workflow run?
			</h2>
			<p class="text-muted-foreground mt-2 text-sm leading-relaxed">
				Aborted runs transition to <code class="font-mono text-xs">aborted</code> and stop automated retries. Checkpoints and artifacts remain preserved in PostgreSQL.
			</p>
			<form method="dialog" class="mt-4 flex justify-end gap-2">
				<button
					type="submit"
					value="abort"
					class="border-destructive/60 bg-destructive/20 text-rose-100 hover:bg-destructive/30 rounded border px-3 py-1.5 font-mono text-xs"
				>
					Abort Run
				</button>
				<!-- svelte-ignore a11y_autofocus -->
				<button
					type="submit"
					value="cancel"
					autofocus
					class="bg-secondary text-secondary-foreground hover:opacity-90 rounded px-3 py-1.5 font-mono text-xs font-semibold"
				>
					Keep Running
				</button>
			</form>
		</dialog>
	{:else}
		<div class="space-y-3">
			<div class="border-border bg-background/80 rounded border p-3">
				<div class="mb-1.5 flex items-center gap-2 font-mono text-[11px]">
					<span
						class="font-semibold"
						style="color: {accentOf(askingAgent)}"
					>
						{askingAgent}
					</span>
					<span class="text-muted-foreground">in stage</span>
					<span class="bg-muted rounded px-1.5 py-0.5 text-[10px]">{askingStage}</span>
				</div>
				<p class="text-foreground text-sm leading-relaxed">{questionText}</p>
			</div>

			<form
				novalidate
				use:afterInteractionValidation
				onsubmit={handleAskSubmit}
				class="space-y-2"
			>
				<label
					for="ask-answer-{interrupt.id}"
					class="text-muted-foreground block font-mono text-[11px]"
				>
					Answer for {askingAgent}
				</label>
				<textarea
					id="ask-answer-{interrupt.id}"
					bind:value={askAnswer}
					required
					minlength={1}
					rows={2}
					data-error="ask-err-{interrupt.id}"
					placeholder="Provide your decision so the workflow resumes…"
					class="border-input bg-background w-full rounded border px-2.5 py-1.5 text-sm focus:outline-none"
				></textarea>
				<p id="ask-err-{interrupt.id}" class="field-error">
					<span role="img" aria-label="Error">⚠</span> Enter an answer before resuming the workflow.
				</p>
				<div class="flex justify-end">
					<button
						type="submit"
						disabled={submitting}
						class="bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 rounded px-4 py-2 font-mono text-xs font-semibold transition-opacity"
					>
						{submitting ? 'Sending…' : 'Send Answer & Resume →'}
					</button>
				</div>
			</form>
		</div>
	{/if}
</section>

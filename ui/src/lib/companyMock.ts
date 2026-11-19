// Realistic offline/demo fixtures for the AI Company workflow console
// (/company) and Qdrant Knowledge Base workbench (/knowledge) when PostgreSQL,
// Qdrant, or the orchestrator backend is not running.

import type {
	ArtifactRecord,
	HumanInterruptRecord,
	Project,
	SearchHit,
	SourceSummary,
	WorkflowCheckpointRecord,
	WorkflowRunRecord
} from './types';

export type DemoScenario = 'prd_review' | 'qa_escalation' | 'ask_user' | 'completed';

export interface CompanyDemoBundle {
	project: Project;
	runs: WorkflowRunRecord[];
	checkpointsByRun: Record<string, WorkflowCheckpointRecord[]>;
	artifactsByRun: Record<string, ArtifactRecord[]>;
	interruptsByRun: Record<string, HumanInterruptRecord[]>;
	sources: SourceSummary[];
	searchHits: SearchHit[];
}

const NOW = new Date();
const isoAgo = (minutes: number) => new Date(NOW.getTime() - minutes * 60_000).toISOString();

const DEMO_PROJECT_ID = '11111111-1111-4111-8111-111111111111';
const DEMO_PRD_ARTIFACT_ID = 'aaaa1111-2222-4333-8444-555555555551';

const DEMO_PRD_MD = `# Product Requirements Document — Acme Edge Telemetry

## 1. Problem & Goal
Engineers running multi-agent sandboxes lack deterministic build-time metrics and auditable artifact history across retries.

## 2. Functional Requirements
- **FR-1**: Stream structured JSON telemetry from each worker worktree into PostgreSQL \`workflow_checkpoints\`.
- **FR-2**: Enforce container resource caps (\`--cap-drop=ALL\`, \`--network=none\`, memory/PID limits) on untrusted test suites.
- **FR-3**: Surface clickable Qdrant citations (\`doc_id\`, page, line range, section) beside every research synthesis.

## 3. Non-Goals
- Multi-tenant billing or external SaaS user accounts.

## 4. Acceptance Criteria
1. Backend API exposes \`GET /api/metrics/summary\` returning p95 latency and retry counts.
2. Frontend dashboard filters events by agent role and displays citation drawers.`;

const DEMO_MARKET_MD = `# Market Research — Developer Agent Observability

- **Hybrid Retrieval**: Dense + sparse BM25 Reciprocal Rank Fusion outperforms single-vector cosine search on technical API queries and error traces.
- **Worktree Isolation**: Parallel coding agents require separate filesystem roots (\`-be\` and \`-fe\`) before deterministic branch integration.
- **Operator Trust**: Human-in-the-loop gates before architecture commit cut wasted token spend during ambiguous product asks.`;

const DEMO_ARCH_MD = `# System Architecture & Worktree Layout

## Backend (\`backend_dev\` in \`-be\`)
- Add \`TelemetrySummaryHandler\` in \`src/telemetry.rs\` backed by SQLx runtime queries.
- Emit structured \`artifact_created\` and \`workflow_stage_changed\` events onto Redis.

## Frontend (\`frontend_dev\` in \`-fe\`)
- Add telemetry summary panel consuming \`GET /api/metrics/summary\`.
- Render strict TypeScript state with Svelte 5 \`$derived\` runes.`;

const DEMO_API_CONTRACT_MD = `# API Contract v1

\`\`\`http
GET /api/metrics/summary?run_id=<uuid>
200 OK
{
  "run_id": "...",
  "retry_count": 0,
  "p95_stage_ms": 1420,
  "sandboxed_commands": 6
}
\`\`\``;

const DEMO_QA_REPORT_MD = `# QA Verification Report

- \`cargo test --workspace\`: **FAILED** on \`telemetry::tests::summary_p95_rounding\`
- \`cd ui && pnpm check\`: **PASSED** (0 errors, 0 warnings)

\`\`\`
thread 'telemetry::tests::summary_p95_rounding' panicked at src/telemetry.rs:88:9:
assertion failed: left == 1420 (got 1419)
\`\`\``;

function makeRun(
	id: string,
	scenario: DemoScenario,
	minutesAgo: number
): {
	run: WorkflowRunRecord;
	checkpoints: WorkflowCheckpointRecord[];
	artifacts: ArtifactRecord[];
	interrupts: HumanInterruptRecord[];
} {
	const baseCompany = {
		project_id: DEMO_PROJECT_ID,
		idea: 'Build an isolated edge telemetry service with hybrid Qdrant docs & SvelteKit dashboard',
		market_research_summary:
			'Hybrid dense+sparse retrieval + isolated Git worktrees + HITL PRD gates drive 3x higher first-pass QA accuracy.',
		research_collection_id: 'project_demo_01',
		prd_artifact_id: DEMO_PRD_ARTIFACT_ID,
		prd_markdown: DEMO_PRD_MD,
		prd_status: scenario === 'prd_review' ? ('pending' as const) : ('approved' as const),
		human_feedback:
			scenario === 'completed' ? 'Keep API contract backward compatible with v2.' : null,
		repo_path: '/workspace/acme-telemetry',
		repo_branch: 'main',
		architecture_spec: scenario === 'prd_review' ? '' : DEMO_ARCH_MD,
		api_contract: scenario === 'prd_review' ? '' : DEMO_API_CONTRACT_MD,
		changed_files:
			scenario === 'prd_review'
				? []
				: ['src/telemetry.rs', 'src/api/metrics.rs', 'ui/src/routes/metrics/+page.svelte'],
		qa_passed: scenario === 'completed',
		qa_error_trace:
			scenario === 'qa_escalation'
				? "telemetry::tests::summary_p95_rounding panicked at src/telemetry.rs:88: left == 1420 (got 1419)"
				: null,
		retry_count: scenario === 'qa_escalation' ? 3 : scenario === 'completed' ? 1 : 0,
		max_retries: 3
	};

	const artifacts: ArtifactRecord[] = [
		{
			id: 'aaaa1111-2222-4333-8444-555555555550',
			run_id: id,
			kind: 'market_research',
			version: 1,
			title: 'Market Research — Developer Agent Observability',
			content_md: DEMO_MARKET_MD,
			created_by: 'market_researcher',
			created_at: isoAgo(minutesAgo + 12)
		},
		{
			id: DEMO_PRD_ARTIFACT_ID,
			run_id: id,
			kind: 'prd',
			version: 1,
			title: 'PRD v1 — Edge Telemetry',
			content_md: DEMO_PRD_MD,
			created_by: 'prd_planner',
			created_at: isoAgo(minutesAgo + 9)
		}
	];

	if (scenario !== 'prd_review') {
		artifacts.push(
			{
				id: 'aaaa1111-2222-4333-8444-555555555552',
				run_id: id,
				kind: 'prd',
				version: 2,
				title: 'PRD v2 — Edge Telemetry (Revised Scope)',
				content_md: `${DEMO_PRD_MD}\n\n_Approved for parallel engineering subgraph._`,
				created_by: 'prd_planner',
				created_at: isoAgo(minutesAgo + 7)
			},
			{
				id: 'aaaa1111-2222-4333-8444-555555555553',
				run_id: id,
				kind: 'architecture_spec',
				version: 1,
				title: 'Architecture Spec — Worktree Split',
				content_md: DEMO_ARCH_MD,
				created_by: 'architect',
				created_at: isoAgo(minutesAgo + 5)
			},
			{
				id: 'aaaa1111-2222-4333-8444-555555555554',
				run_id: id,
				kind: 'api_contract',
				version: 1,
				title: 'HTTP Metrics Contract',
				content_md: DEMO_API_CONTRACT_MD,
				created_by: 'architect',
				created_at: isoAgo(minutesAgo + 5)
			}
		);
	}

	if (scenario === 'qa_escalation' || scenario === 'completed') {
		artifacts.push({
			id: 'aaaa1111-2222-4333-8444-555555555555',
			run_id: id,
			kind: 'qa_report',
			version: 1,
			title: scenario === 'completed' ? 'QA Verification — All Suites Green' : 'QA Report — Retry 3 Failure',
			content_md:
				scenario === 'completed'
					? '# QA Report\n\n- `cargo test --workspace`: **PASSED**\n- `pnpm check && pnpm build`: **PASSED**\n'
					: DEMO_QA_REPORT_MD,
			created_by: 'qa_runner',
			created_at: isoAgo(minutesAgo + 1)
		});
	}

	const sessionId = `22222222-2222-4222-8222-22222222222${scenario === 'prd_review' ? '1' : scenario === 'qa_escalation' ? '2' : scenario === 'ask_user' ? '3' : '4'}`;

	const engineering_state =
		scenario === 'prd_review'
			? null
			: {
					prd_markdown: DEMO_PRD_MD,
					repo_branch: 'main',
					architecture_spec: DEMO_ARCH_MD,
					api_contract: DEMO_API_CONTRACT_MD,
					qa_error_trace: baseCompany.qa_error_trace,
					changed_files: baseCompany.changed_files,
					bugfix_target:
						scenario === 'qa_escalation' ? ('backend_only' as const) : ('both' as const),
					integration_worktree: `/tmp/council-worktrees/${id.slice(0, 8)}/integration`,
					backend_branch: `council/${id.slice(0, 8)}/be`,
					frontend_branch: `council/${id.slice(0, 8)}/fe`,
					backend_worktree: `/tmp/council-worktrees/${id.slice(0, 8)}/be`,
					frontend_worktree: `/tmp/council-worktrees/${id.slice(0, 8)}/fe`,
					backend_summary: 'Implemented GET /api/metrics/summary handler & SQLx query',
					frontend_summary:
						scenario === 'ask_user'
							? null
							: 'Added Svelte 5 metrics summary view matching contract v1',
					backend_done: true,
					frontend_done: scenario !== 'ask_user'
				};

	const checkpoints: WorkflowCheckpointRecord[] = [
		{
			id: `${id.slice(0, 24)}000000000001`,
			run_id: id,
			seq: 1,
			stage: 'market_research',
			state_snapshot: { note: 'Indexed 3 sources into project_demo_01' },
			created_at: isoAgo(minutesAgo + 12)
		},
		{
			id: `${id.slice(0, 24)}000000000002`,
			run_id: id,
			seq: 2,
			stage: 'prd_planner',
			state_snapshot: { prd_artifact_id: DEMO_PRD_ARTIFACT_ID },
			created_at: isoAgo(minutesAgo + 9)
		},
		{
			id: `${id.slice(0, 24)}000000000003`,
			run_id: id,
			seq: 3,
			stage: 'human_approval',
			state_snapshot: { prd_status: baseCompany.prd_status },
			created_at: isoAgo(minutesAgo + 8)
		}
	];

	if (scenario !== 'prd_review') {
		checkpoints.push(
			{
				id: `${id.slice(0, 24)}000000000004`,
				run_id: id,
				seq: 4,
				stage: 'architect',
				state_snapshot: { bugfix_target: engineering_state?.bugfix_target ?? 'both' },
				created_at: isoAgo(minutesAgo + 6)
			},
			{
				id: `${id.slice(0, 24)}000000000005`,
				run_id: id,
				seq: 5,
				stage: 'backend_dev',
				state_snapshot: { branch: engineering_state?.backend_branch },
				created_at: isoAgo(minutesAgo + 4)
			}
		);
	}
	if (scenario === 'qa_escalation' || scenario === 'completed') {
		checkpoints.push(
			{
				id: `${id.slice(0, 24)}000000000006`,
				run_id: id,
				seq: 6,
				stage: 'frontend_dev',
				state_snapshot: { branch: engineering_state?.frontend_branch },
				created_at: isoAgo(minutesAgo + 4)
			},
			{
				id: `${id.slice(0, 24)}000000000007`,
				run_id: id,
				seq: 7,
				stage: 'integrator',
				state_snapshot: { merged: ['backend_dev', 'frontend_dev'] },
				created_at: isoAgo(minutesAgo + 2)
			},
			{
				id: `${id.slice(0, 24)}000000000008`,
				run_id: id,
				seq: 8,
				stage: 'qa_runner',
				state_snapshot: { qa_passed: baseCompany.qa_passed },
				created_at: isoAgo(minutesAgo + 1)
			}
		);
	}
	if (scenario === 'qa_escalation') {
		checkpoints.push({
			id: `${id.slice(0, 24)}000000000009`,
			run_id: id,
			seq: 9,
			stage: 'human_escalation',
			state_snapshot: { retry_count: 3, max_retries: 3 },
			created_at: isoAgo(minutesAgo)
		});
	} else if (scenario === 'completed') {
		checkpoints.push({
			id: `${id.slice(0, 24)}000000000009`,
			run_id: id,
			seq: 9,
			stage: 'completed',
			state_snapshot: { summary: 'All tests green in Docker sandbox.' },
			created_at: isoAgo(minutesAgo)
		});
	}

	const interrupts: HumanInterruptRecord[] = [];
	if (scenario === 'prd_review') {
		interrupts.push({
			id: 'bbbb1111-2222-4333-8444-555555555501',
			run_id: id,
			session_id: sessionId,
			kind: 'prd_review',
			payload: {
				run_id: id,
				prd_artifact_id: DEMO_PRD_ARTIFACT_ID,
				prd_markdown: DEMO_PRD_MD,
				market_research_summary: baseCompany.market_research_summary
			},
			status: 'pending',
			decision: null,
			created_at: isoAgo(minutesAgo),
			resolved_at: null
		});
	} else if (scenario === 'qa_escalation') {
		interrupts.push({
			id: 'bbbb1111-2222-4333-8444-555555555502',
			run_id: id,
			session_id: sessionId,
			kind: 'qa_escalation',
			payload: {
				run_id: id,
				retry_count: 3,
				max_retries: 3,
				qa_error_trace: baseCompany.qa_error_trace,
				changed_files: baseCompany.changed_files
			},
			status: 'pending',
			decision: null,
			created_at: isoAgo(minutesAgo),
			resolved_at: null
		});
	} else if (scenario === 'ask_user') {
		interrupts.push({
			id: 'bbbb1111-2222-4333-8444-555555555503',
			run_id: id,
			session_id: sessionId,
			kind: 'ask_user',
			payload: {
				run_id: id,
				agent: 'frontend_dev',
				stage: 'frontend_dev',
				question:
					'Should /api/metrics/summary render latency in milliseconds (ms) or seconds (s) in the console table?'
			},
			status: 'pending',
			decision: null,
			created_at: isoAgo(minutesAgo),
			resolved_at: null
		});
	}

	const current_stage =
		scenario === 'prd_review'
			? ('human_approval' as const)
			: scenario === 'qa_escalation'
				? ('human_escalation' as const)
				: scenario === 'ask_user'
					? ('frontend_dev' as const)
					: ('completed' as const);

	const status =
		scenario === 'completed' ? ('completed' as const) : ('waiting_human' as const);

	return {
		run: {
			id,
			project_id: DEMO_PROJECT_ID,
			session_id: sessionId,
			template: 'ai_company',
			current_stage,
			status,
			company_state: baseCompany,
			engineering_state,
			retry_count: baseCompany.retry_count,
			max_retries: 3,
			created_at: isoAgo(minutesAgo + 15),
			updated_at: isoAgo(minutesAgo)
		},
		checkpoints,
		artifacts,
		interrupts
	};
}

export function createCompanyDemoBundle(): CompanyDemoBundle {
	const project: Project = {
		id: DEMO_PROJECT_ID,
		name: 'Acme Edge Telemetry',
		idea: 'Build an isolated edge telemetry service with hybrid Qdrant docs & SvelteKit dashboard',
		repo_path: '/workspace/acme-telemetry',
		base_branch: 'main',
		qdrant_collection: 'project_demo_01',
		created_at: isoAgo(120),
		updated_at: isoAgo(2)
	};

	const scenarios: { id: string; kind: DemoScenario; ago: number }[] = [
		{ id: '99999999-1111-4111-8111-111111111101', kind: 'prd_review', ago: 2 },
		{ id: '99999999-1111-4111-8111-111111111102', kind: 'qa_escalation', ago: 18 },
		{ id: '99999999-1111-4111-8111-111111111103', kind: 'ask_user', ago: 35 },
		{ id: '99999999-1111-4111-8111-111111111104', kind: 'completed', ago: 90 }
	];

	const runs: WorkflowRunRecord[] = [];
	const checkpointsByRun: Record<string, WorkflowCheckpointRecord[]> = {};
	const artifactsByRun: Record<string, ArtifactRecord[]> = {};
	const interruptsByRun: Record<string, HumanInterruptRecord[]> = {};

	for (const s of scenarios) {
		const built = makeRun(s.id, s.kind, s.ago);
		runs.push(built.run);
		checkpointsByRun[s.id] = built.checkpoints;
		artifactsByRun[s.id] = built.artifacts;
		interruptsByRun[s.id] = built.interrupts;
	}

	const sources: SourceSummary[] = [
		{
			doc_id: 'cccc1111-1111-4111-8111-111111111101',
			title: 'Mixedbread Platform Architecture Overview',
			source_uri: 'upload://Overview_of_Mixedbread_AI_Platform.pdf',
			source_type: 'pdf',
			chunk_count: 14,
			ingested_by: 'user',
			ingested_at: isoAgo(65)
		},
		{
			doc_id: 'cccc1111-1111-4111-8111-111111111102',
			title: 'Qdrant Hybrid Search & RRF Fusion Notes',
			source_uri: 'https://qdrant.tech/documentation/concepts/hybrid-queries/',
			source_type: 'web',
			chunk_count: 8,
			ingested_by: 'market_researcher',
			ingested_at: isoAgo(42)
		},
		{
			doc_id: 'cccc1111-1111-4111-8111-111111111103',
			title: 'src/telemetry.rs',
			source_uri: 'workspace://src/telemetry.rs',
			source_type: 'code',
			chunk_count: 6,
			ingested_by: 'architect',
			ingested_at: isoAgo(15)
		}
	];

	const searchHits: SearchHit[] = [
		{
			score: 0.94,
			text: 'Combine dense semantic vectors with sparse BM25 lexical signals via Reciprocal Rank Fusion (RRF), then optionally apply late-interaction ColBERT MaxSim reranking for auditable page-level citations.',
			citation: {
				doc_id: 'cccc1111-1111-4111-8111-111111111101',
				source_type: 'pdf',
				source_uri: 'upload://Overview_of_Mixedbread_AI_Platform.pdf',
				title: 'Mixedbread Platform Architecture Overview',
				chunk_index: 3,
				page: 4,
				section: '3.2 Hybrid Retrieval & Late Interaction',
				bbox: [0.12, 0.24, 0.88, 0.41]
			},
			ingested_by: 'user',
			ingested_at: isoAgo(65)
		},
		{
			score: 0.86,
			text: 'Prefetch both dense and sparse candidates per shard and fuse rankings deterministically using RRF without calibrating incompatible similarity scales.',
			citation: {
				doc_id: 'cccc1111-1111-4111-8111-111111111102',
				source_type: 'web',
				source_uri: 'https://qdrant.tech/documentation/concepts/hybrid-queries/',
				title: 'Qdrant Hybrid Search & RRF Fusion Notes',
				chunk_index: 1,
				section: 'Reciprocal Rank Fusion (RRF)'
			},
			ingested_by: 'market_researcher',
			ingested_at: isoAgo(42)
		},
		{
			score: 0.78,
			text: 'pub async fn summarize_run(pg: &PgStore, run_id: Uuid) -> Result<TelemetrySummary> { ... }',
			citation: {
				doc_id: 'cccc1111-1111-4111-8111-111111111103',
				source_type: 'code',
				source_uri: 'workspace://src/telemetry.rs',
				title: 'src/telemetry.rs',
				chunk_index: 2,
				line_start: 42,
				line_end: 89,
				section: 'summarize_run'
			},
			ingested_by: 'architect',
			ingested_at: isoAgo(15)
		}
	];

	return {
		project,
		runs,
		checkpointsByRun,
		artifactsByRun,
		interruptsByRun,
		sources,
		searchHits
	};
}

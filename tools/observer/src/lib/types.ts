import type { PROJECT_DOCUMENT_STATUSES } from '../core/observation/types';
import type { OverviewInput, OverviewPart, ReadCoverageReason } from '../core/overview/types';
import type { PlaneState } from './contract';

/** One freshness plane as the bridge reports it (see observation-contract). */
export interface PlaneFreshness {
  status: PlaneState;
  at_unix_ms?: number;
  error_code?: string;
  stale_after_ms?: number;
  age_ms?: number;
  [key: string]: unknown;
}

export interface TeamFreshness {
  report_received: PlaneFreshness;
  authoritative: PlaneFreshness;
  page_read: PlaneFreshness;
}

export interface TeamProject {
  key: string;
  title?: string | null;
  role?: string | null;
  can_manage_project?: boolean;
  leadPersonId?: string | null;
  groupName?: string | null;
  takeover?: {
    resultId: string;
    recordedAtUnixMs?: number | null;
    verifiedTasks?: number | null;
    workstreams?: number | null;
    questions?: number | null;
  } | null;
}

export interface TeamAuthProvider {
  id: string;
  kind: 'oidc' | 'github';
  display_name: string;
  start_path: string;
}

export interface TeamAuthProvidersResponse {
  ok: boolean;
  providers: TeamAuthProvider[];
}

export interface TeamAuthSessionResponse {
  ok: boolean;
  mode: 'live' | 'demo';
  authenticated: boolean;
}

export interface TeamProjectsResponse {
  ok: boolean;
  projects: TeamProject[];
  browser_access?: boolean;
  session?: { session_id: string; expires_at_ms: number; created_at_ms?: number; last_seen_ms?: number };
  view?: string;
  can_create_project?: boolean;
}

/** The shell's own read: which records this deployment's pages read, the organization's
 * display name (null when this deployment does not establish it), plus the perspective
 * facts its directory establishes (null when this deployment does not establish them). */
export interface TeamShellResponse {
  ok: boolean;
  source: 'demo' | 'live';
  organizationName?: string | null;
  perspective: import('../lib/perspective/types').PerspectiveFacts | null;
  /** A display time zone this deployment's pages must format in (canonical demo: UTC).
   * Null means the viewer's own zone; an unreadable value reads the same as null. */
  displayTimeZone?: string | null;
}

export interface CoveragePart {
  workstream_id?: string;
  status: 'succeeded' | 'failed';
  error_code?: string;
  enumerated?: number;
  works_enumerated?: number;
  works_total?: number | null;
  truncated?: boolean;
  next_cursor?: unknown;
  read_at_unix_ms?: number;
}

export interface TeamWork {
  key: string;
  title: string;
  status: string | null;
  owner_person: unknown;
  agent: unknown;
  next_step: string | null;
  detail_loaded: boolean;
  workstream_id: string;
  contract_hash: string;
}

export interface TeamOverviewResponse {
  ok: boolean;
  project: string;
  works: TeamWork[];
  workstreams: Array<{ id: string; external_key?: string; title?: string }>;
  members?: Array<Record<string, unknown>>;
  coverage: {
    scope: CoveragePart;
    streams: CoveragePart[];
    works_enumerated: number;
    works_total: number | null;
    succeeded: number;
    failed: number;
    truncated: boolean;
  };
  freshness: TeamFreshness;
  schema?: string;
  error?: { code: string; message: string };
  identity?: {
    actor_id: string;
    client_id?: string;
    role: string;
    business_roles?: string[];
    can_manage_members?: boolean;
    can_read_project_audit?: boolean;
    person_id?: string | null;
    person_display_name?: string | null;
    project_actions?: string[];
    membership_action_ceiling?: string[];
  };
  mcp_url?: string;
  interaction_mode?: string;
}

export interface OverviewModelCoverageGap {
  op: string;
  reason: ReadCoverageReason;
  work_id?: string;
  workstream_id?: string;
  error_code?: string;
  next_cursor?: string | null;
}

export interface OverviewModelCoveragePart {
  status: 'complete' | 'partial' | 'unread';
  reason?: ReadCoverageReason;
  missing: OverviewModelCoverageGap[];
  /** No-runtime works have a known empty review history without an upstream read. */
  known_empty?: Array<{
    op: string;
    work_id: string;
    workstream_id: string;
    reason: 'no_runtime';
  }>;
  note?: string;
}

/** One session-scoped composition, directly consumable by deriveOverview. */
export interface TeamOverviewModelResponse {
  ok: true;
  project: string;
  read_at_unix_ms: number;
  input: OverviewInput;
  coverage: Record<OverviewPart, OverviewModelCoveragePart>;
  freshness: TeamFreshness;
  ordering?: 'incomparable';
}

export interface PortfolioDirectoryUnit {
  id: string;
  name: string;
}

export interface PortfolioProjectDirectory {
  registered: boolean;
  group: PortfolioDirectoryUnit | null;
  departments: PortfolioDirectoryUnit[] | null;
}

export interface PortfolioProjectWorks {
  total: number;
  not_started: number;
  in_progress: number;
  delivered_unverified: number;
  verified: number;
  completed_without_independent_review: number;
  retired: number;
  hidden_work_count: number;
}

export interface PortfolioProjectWaits {
  decision: number;
  review: number;
  dependency: number;
  oldest_open_unix_ms: number | null;
  external?: number;
}

export interface PortfolioLatestUpdate {
  update_id: string;
  period_kind: string;
  period_key: string;
  starts_on: string;
  ends_on: string;
  status: string;
  summary: string | null;
  author: {
    person_id: string;
    display_name: string | null;
  } | null;
  recorded_at_unix_ms: number;
}

export interface UsageGroupRef {
  id: string;
  name: string;
}

export interface PortfolioProjectUsageSummary {
  status: 'complete' | 'partial' | 'not_collected';
  cost_status: 'collected' | 'not_collected';
  usage_status: 'complete' | 'partial' | 'not_collected';
  duration_status: 'complete' | 'partial' | 'not_collected';
  groups: {
    registered: boolean;
    collected: UsageGroupRef[];
    missing: UsageGroupRef[];
  };
}

export interface UsageDurationRollup {
  status: 'collected' | 'partial' | 'not_collected';
  summed_ms: number | null;
  wall_clock_ms: number | null;
  sessions_with_duration: number;
  sessions_without_duration: number;
}

export interface UsageTokensRollup {
  status: 'collected' | 'partial' | 'not_collected';
  input_tokens: number | null;
  output_tokens: number | null;
  cached_input_tokens: number | null;
  sessions_with_usage: number;
  sessions_without_usage: number;
}

export interface UsageCostRollup {
  status: 'collected' | 'not_collected';
  amount_micros: number | null;
  currency: string | null;
}

export interface UsageRollupSummary {
  session_count: number;
  active_session_count: number;
  duration: UsageDurationRollup;
  tokens: UsageTokensRollup;
  cost: UsageCostRollup;
}

export interface UsageSummaryData {
  project_id: string;
  scope: 'project' | 'workstream' | 'work';
  work_id: string | null;
  workstream_id: string | null;
  collection: {
    personal_ledger_collected: false;
    billing_collected: false;
    cost_status: 'not_collected';
    usage_scope: string;
    usage_provenance: string;
    duration_basis: string;
    is_historical_observation: true;
    is_not_estimated_remaining_time: true;
  };
  project: UsageRollupSummary;
  by_task: Array<UsageRollupSummary & { work_id: string; workstream_id: string }>;
  by_member: Array<UsageRollupSummary & {
    member_id: string;
    member_kind: 'person' | 'actor';
    person_id: string | null;
    actor_ids: string[];
    display_name: string | null;
    group_ids: string[];
  }>;
  member_scope: 'self' | 'project';
  member_ordering: 'identifier_asc';
  personal_comparison_ranking: false;
  coverage: {
    status: 'complete' | 'partial' | 'not_collected';
    cost_status: 'collected' | 'not_collected';
    usage_status: 'complete' | 'partial' | 'not_collected';
    duration_status: 'complete' | 'partial' | 'not_collected';
    hidden_work_count: number;
    groups: {
      registered: boolean;
      collected: UsageGroupRef[];
      missing: UsageGroupRef[];
    };
    members: {
      scope: 'self' | 'project';
      collected: Array<{ member_id: string; member_kind: 'person' | 'actor'; person_id: string | null; display_name: string | null; group_ids: string[] }>;
      missing: Array<{ member_id: string; member_kind: 'person' | 'actor'; person_id: string | null; display_name: string | null; group_ids: string[] }>;
      hidden_member_count: number;
    };
  };
  as_of: { at_unix_ms: number; source_snapshot_id: string; project_revision: string };
  execution_authorized: false;
}

export interface PortfolioProjectComplete {
  project_id: string;
  project_key: string;
  project_status: string;
  coordinator_epoch: string;
  project_revision: string;
  responsible_person: {
    person_id: string;
    display_name: string | null;
  } | null;
  directory: PortfolioProjectDirectory;
  works: PortfolioProjectWorks;
  waits: PortfolioProjectWaits;
  latest_update: PortfolioLatestUpdate | null;
  usage?: PortfolioProjectUsageSummary | null;
  read: { status: 'complete' };
}

export interface PortfolioProjectNotRead {
  project_id: string;
  project_key: string;
  read: { status: 'not_read'; reason: string };
}

export type PortfolioProjectItem = PortfolioProjectComplete | PortfolioProjectNotRead;

export interface PortfolioDepartmentUpdate {
  id: string | null;
  health: 'ok' | 'risk' | 'off' | 'none';
  sentence: string;
  author_person_id: string | null;
  author_name: string | null;
  written_at_unix_ms: number;
}

export interface PortfolioMonthlyVerifiedItem {
  id: string;
  title: string;
  project_key: string;
  project_title: string | null;
  owner_name: string | null;
  verified_at_unix_ms: number | null;
}

export interface PortfolioCrossGroupWait {
  id: string;
  who: string;
  on: string;
  what: string;
  kind: 'review' | 'dependency' | 'decision' | 'external';
  days: number | null;
  started_at_unix_ms: number | null;
  behind: number | null;
  task_id: string | null;
  task_title: string | null;
  project_key: string;
}

export interface PortfolioPendingItem {
  id: string;
  kind: 'decision' | 'answer' | 'assignment' | 'plan-approval' | 'lesson';
  title: string;
  description: string | null;
  from: string | null;
  since_unix_ms: number | null;
  days: number | null;
  project_key: string;
  project_title: string | null;
  task_id: string | null;
  person_id: string | null;
  copy_text: string | null;
  agent_guidance: string | null;
}

export interface PortfolioChainNodeFact {
  id: string;
  kind: 'root' | 'task' | 'project' | 'goal';
  root?: boolean;
  kicker: string;
  title: string;
  meta?: string | null;
  status?: 'waiting' | 'stalled' | 'running' | 'review' | 'returned' | null;
  health?: 'ok' | 'risk' | 'off' | 'none' | null;
  owner_name?: string | null;
  owner_external?: boolean;
  queue?: Array<{ title: string; days: number | null }>;
  foot_note?: string | null;
  to?: string | null;
}

export interface PortfolioChainFact {
  id: string;
  tab: string;
  footer: string;
  cta?: { label: string; to: string } | null;
  nodes: PortfolioChainNodeFact[];
}

export interface PortfolioLessonFact {
  id: string;
  title: string;
  stage: 'candidate' | 'project' | 'group';
  author_name: string | null;
  why: string;
  used: number;
  passed: number;
  not_applicable: number;
}

export interface PortfolioUsageFacts {
  collected_groups: string[];
  missing_groups: string[];
  by_project?: Record<string, { display_text: string | null } | null>;
}

/** Optional recorded department facts carried beside the portfolio read (canonical demo / future reads). */
export interface PortfolioDepartmentFacts {
  department_name?: string | null;
  viewer_person_id?: string | null;
  department_update?: PortfolioDepartmentUpdate | null;
  project_titles?: Record<string, string>;
  project_leads?: Record<string, string>;
  monthly_verified?: {
    current: { count: number; items: PortfolioMonthlyVerifiedItem[] };
    previous: { count: number };
  } | null;
  cross_group_waits?: PortfolioCrossGroupWait[] | null;
  pending?: PortfolioPendingItem[] | null;
  chains?: PortfolioChainFact[] | null;
  lessons?: PortfolioLessonFact[] | null;
  usage?: PortfolioUsageFacts | null;
}

export interface TeamPortfolioResponse {
  ok: true;
  result: {
    protocol_version: 1;
    op: 'portfolio.overview';
    selection_basis: 'member';
    data: {
      as_of: { at_unix_ms: number };
      execution_authorized: false;
      projects: PortfolioProjectItem[];
      total_projects: number;
      truncated: boolean;
      next_cursor: string | null;
    };
  };
  read_at_unix_ms: number;
  coverage: {
    status: 'complete' | 'partial';
    returned_projects: number;
    total_projects: number;
    not_read_projects: number;
    truncated: boolean;
    next_cursor: string | null;
  };
  freshness: TeamFreshness;
  ordering?: 'incomparable';
  department_facts?: PortfolioDepartmentFacts | null;
}

export type TeamIdentity = NonNullable<TeamOverviewResponse['identity']>;

/** The recorded kind of the actor behind an audit row. */
export type TeamActivityActorKind = 'agent' | 'human' | 'system';

/** AWR-PPD-055: the audit's own identity disclosure. Absent or null fields mean the
 *  directory-read gate did not disclose them; older replies carry no object at all.
 *  AWR-PPD-062: `kind` is the actor's recorded kind and follows the same gate. */
export interface TeamActivityIdentity {
  person_id?: string | null;
  display_name?: string | null;
  kind?: TeamActivityActorKind | null;
}

/** AWR-PPD-062: `display_name` is the name the client registered for itself when the
 *  member approved a connection with the credential behind the row. Self-reported text
 *  for display only; null when nothing was recorded or the gate withheld it. */
export interface TeamActivityClient {
  display_name?: string | null;
}

export interface TeamActivityItem {
  action: string;
  actor_id: string;
  client_id: string | null;
  created_at_unix_ms: number;
  credential_id: string | null;
  id: string;
  result: unknown;
  work_id: string | null;
  actor?: TeamActivityIdentity | null;
  client?: TeamActivityClient | null;
}

export interface TeamActivityResponse {
  ok: true;
  data: {
    items: TeamActivityItem[];
    next_cursor: unknown;
    development_source: unknown;
    chat_text_collected: false;
    tool_io_collected: false;
    request_retention: unknown;
    request_retention_capacity?: number;
    scope: unknown;
    unknown_means: unknown;
  };
}

export interface TeamReadResponse<T> {
  ok: true;
  result: {
    data: T;
    authority_version?: string;
    selection_basis?: string;
    project_revision?: string;
    protocol_version?: number;
    scope_id?: string;
    source_snapshot_id?: string;
    coordinator_epoch?: string;
  };
  query?: Record<string, unknown>;
  freshness: TeamFreshness;
}

export interface PlanningCandidatesData {
  items: Array<{
    candidate_id: string;
    state: string;
    draft_revision: number;
    author: { display_name: string | null };
    updated_at_unix_ms: number;
    baseline: { matches_current: boolean };
    current_diff: {
      counts: Record<'added' | 'removed' | 'changed' | 'unchanged', number>;
      items: Array<{ work_id: string; title: string; kind: string; fields?: Array<{
        field: string; before: { value: unknown; reason?: string | null }; after: { value: unknown; reason?: string | null };
      }> }>;
    };
    approval: { value: { actor_id: string; display_name: string | null; at_unix_ms: number; self_approved: boolean } | null; reason: string | null };
    publication: { value: { actor_id: string; at_unix_ms: number; source_writeback_pending: boolean } | null; reason: string | null };
    activation: { value: { actor_id: string; at_unix_ms: number; activated_snapshot_id: string; matches_current_snapshot: boolean } | null; reason: string | null };
    rejection?: { value: { actor_id: string; display_name: string | null; at_unix_ms: number; reason: string } | null; reason: string | null };
  }>;
  total: number;
  next_cursor: string | null;
  as_of: { at_unix_ms: number };
}

export interface RequiredSourcesData {
  items: Array<{
    source_position: number;
    path: string | null;
    status: string;
    reason: string | null;
  }>;
  total: number;
  next_cursor: string | null;
  collection: {
    complete: boolean;
    required_total: number;
    checked_at_unix_ms: number;
  };
  as_of: { at_unix_ms: number };
}

export interface WorkQuery {
  op: string;
  protocol_version: 1;
  work_id: string;
  workstream_id: string;
}

export type WorkNavigation =
  | 'resume'
  | 'recovery_required'
  | 'handoff_required'
  | 'held'
  | 'waiting_external'
  | 'waiting_dependency'
  | 'observe'
  | 'prepare';

export interface WorkNextItem {
  /** Advisory only. A historical prepare response does not establish availability. */
  suggested_action?: 'resume' | 'accept_assignment' | 'try_claim' | 'observe' | 'handoff_required'
    | 'waiting_dependency' | 'waiting_external' | 'recovery_required' | 'waiting_admission' | 'waiting_context';
  dependency_blocked?: boolean;
  definition_state?: string;
  navigation: WorkNavigation;
  work_id: string;
  workstream_id: string;
  state: 'claimed' | null;
  title: string;
  responsibility: {
    relation: 'owned_by_me' | 'pool' | 'assigned_to_me' | 'owned_by_other' | 'assigned_to_other'
      | 'executing_for_other' | 'executed_by_other'
      | 'responsibility_pending' | 'handoff_required';
    member_person_id?: string | null;
    pending?: unknown;
    current_executor?: { person_id?: string | null } | null;
    current_executor_matches_client?: boolean;
    coordination_allowed_advisory?: boolean;
    owner: string | null;
    version: string;
  };
  next_query: WorkQuery;
}

export interface WorkResumeItem {
  work_id: string;
  title?: string;
  session_id: string;
  session_version: string;
  next_query: WorkQuery;
}

export interface WorkNextData {
  identity: { actor_id: string; client_id?: string; role: string; business_roles: string[]; person_id?: string | null };
  coverage?: { items_complete: boolean; resume_complete: boolean };
  items: WorkNextItem[];
  resume: WorkResumeItem[];
  next_cursor: unknown;
  next_action?: unknown;
  recheck_on?: unknown[];
  execution_authorized: false;
}

export interface WorkInboxItem {
  event_kind?: string;
  item_key: string;
  title: string;
  title_truncated: boolean;
  work_id: string;
  workstream_id: string;
  contract_hash: string;
  guidance?: {
    code: string;
    action?: { op: string; note?: string; query?: Record<string, unknown> };
    because?: unknown[];
  };
  next_query: WorkQuery;
}

export interface WorkInboxData {
  items: WorkInboxItem[];
  next_cursor: unknown;
  execution_authorized: false;
}

export type WorkContractValue = string | number | boolean | Record<string, unknown> | null;

export interface OrdinaryDecisionPerson {
  person_id: string;
  display_name: string | null;
}

export interface OrdinaryDecision {
  decision_id: string;
  work_id: string;
  workstream_id: string;
  work_title: string;
  question: string;
  impact: string;
  reply: string | null;
  state: 'open' | 'replied' | 'cancelled';
  baseline_matches_current: boolean;
  requester: OrdinaryDecisionPerson;
  allowed_responders: OrdinaryDecisionPerson[];
  resolution: (OrdinaryDecisionPerson & { at_unix_ms: number }) | null;
  created_at_unix_ms: number;
}

export interface OrdinaryDecisionsData {
  items: OrdinaryDecision[];
  next_cursor: string | null;
  truncated: boolean;
  execution_authorized: false;
  as_of: { at_unix_ms: number };
}

export interface WorkContract {
  goals?: WorkContractValue[];
  acceptance?: WorkContractValue[];
  required_dependencies?: WorkContractValue[];
  [key: string]: unknown;
}

export interface WorkCollaboration {
  delivery_required?: boolean;
  candidate?: {
    current?: boolean;
    digest?: string;
    selection_version?: string;
    required_checks?: string[];
  } | null;
  review?: {
    id?: string;
    state?: string;
    current_candidate?: boolean;
    candidate_digest?: string | null;
    bundle_hash?: string;
    author_actor_id?: string;
  } | null;
  integration?: {
    id?: string;
    state?: string;
    current_binding?: boolean;
    target_changed?: boolean;
    reviewed_execution_id?: string;
  } | null;
  publication?: {
    id?: string;
    phase?: string;
    metadata_revision?: string;
    basis?: string;
  } | null;
  source_state?: {
    observation?: string;
    source_synchronized?: boolean;
    query_started_at_unix_ms?: number;
    [key: string]: unknown;
  } | null;
  verification?: Array<{ check?: string; run_id?: string; outcome?: string }>;
  facts_truncated?: boolean;
}

export interface ReviewRoundsData {
  work_id: string;
  items: Array<{
    round_id: string;
    round_index: number;
    round_position: number;
    readable: boolean;
    state: 'open' | 'approved' | 'rejected' | 'invalidated' | null;
    contract_matches_current: boolean | null;
    current_candidate?: boolean | null;
    reviewer_role: 'independent_reviewer' | 'author_reviewer' | 'agent_reviewer' | 'simulated_member_reviewer' | null;
    reviewer_actor_id: string | null;
    reviewer_person_id: string | null;
    decided_at_unix_ms: number | null;
    reason_first_line: string | null;
  }>;
  total: number;
  next_cursor: string | null;
  as_of: { at_unix_ms: number };
}

/** The data of a source.content reply; text arrives as the service decoded it. */
export interface SourceContentData {
  path?: string;
  sha256?: string;
  byte_length?: number;
  text?: string | null;
  kind?: string;
  snapshot?: string;
  [key: string]: unknown;
}

export interface ProjectDocument {
  content_work_id?: string;
  document_position: number;
  path: string | null;
  name: string | null;
  summary: string | null;
  summary_kind: 'source_excerpt';
  sha256: string | null;
  byte_length: number | null;
  source_kind: 'registered_source';
  readable: boolean;
  status: (typeof PROJECT_DOCUMENT_STATUSES)[number];
  reason: string | null;
}

export interface ProjectDocumentsData {
  work_id: string | null;
  items: ProjectDocument[];
  total: number;
  next_cursor: string | null;
  truncated: boolean;
  read_only: true;
  execution_authorized: false;
  scope: 'work' | 'authorized_workstreams' | 'authorized_works';
  content_read_limit_bytes: number;
  as_of: { at_unix_ms: number; source_snapshot_id: string; project_revision: string };
}

export interface StructuredWaitItem {
  waiting_on: {
    kind: 'person' | 'group' | 'external_party';
    name: string;
  };
  what: string;
  since_unix_ms: number;
  release_condition: string;
}

export interface StructuredWaits {
  status: 'provided' | 'not_provided' | 'unknown';
  items: StructuredWaitItem[] | null;
  provenance?: 'caller_declared';
  grants_authority?: false;
  checkpoint_id?: string | null;
  reported_at_unix_ms?: number | null;
  contract_matches_current?: boolean | null;
}

export interface AcceptanceEvidenceCheck {
  check: string;
  outcome: 'passed' | 'failed' | 'running' | 'unknown' | 'not_recorded' | string;
  run_id: string | null;
}

export interface AcceptanceEvidenceItem {
  criterion: string;
  status: 'supported' | 'failed' | 'waiting' | 'no_bound_check' | 'not_started' | string;
  reason: string;
  bound_checks: string[];
  checks: AcceptanceEvidenceCheck[];
  examples_count: number;
  positive_examples: number;
  negative_examples: number;
}

export interface AcceptanceEvidence {
  status: 'provided' | 'not_provided';
  basis: string;
  candidate_digest: string | null;
  candidate_current: boolean;
  review_state: string | null;
  review_current_candidate: boolean;
  facts_truncated?: boolean;
  items: AcceptanceEvidenceItem[] | null;
}

export interface LessonContent {
  title: string;
  original_words: string;
  when_to_use: string;
  not_applicable: string;
  observed_result: string;
}

export interface LessonItem {
  lesson_id: string;
  work_id?: string | null;
  project_id?: string | null;
  stage: 'candidate' | 'project' | 'team_rule' | 'group' | string;
  status?: 'active' | 'revoked' | string;
  state?: 'active' | 'revoked' | string;
  lesson_version?: string;
  content?: LessonContent | null;
  title?: string;
  quote?: string;
  applicable_when?: string;
  not_applicable_when?: string;
  result?: string;
  source_title?: string | null;
  source_task_id?: string | null;
  author?: { person_id?: string; display_name?: string | null } | null;
  author_person_id?: string;
  disposition?: string | null;
  recheck_required?: boolean;
  recheck_reason?: string | null;
  not_applicable_count?: number;
  usage_count?: number;
  passed_count?: number;
  created_at_unix_ms?: number;
  updated_at_unix_ms?: number;
  use_for_personnel_evaluation?: false;
}

export interface LessonsListData {
  work_id?: string | null;
  items: LessonItem[];
  total?: number;
  next_cursor: string | null;
  truncated: boolean;
  use_for_personnel_evaluation?: false;
  execution_authorized?: false;
}

export interface FiveFactsReleaseHistoryEntry {
  release_id: string;
  tenant_id?: string;
  project_id?: string;
  work_id?: string;
  completion_receipt_id?: string | null;
  target_environment: string;
  recipient?: string | null;
  release_version: string;
  artifact_digest?: string;
  delivery_receipt_ref?: string;
  post_release_check_status?: 'passed' | 'failed' | 'pending' | 'not_required' | 'unknown' | string;
  trust_level?: 'adapter_observation' | 'operator_recorded' | string;
  automatically_verified: boolean;
  rollback_of_release_id?: string | null;
  is_current_effective?: boolean;
  recorded_by_actor_id?: string;
  reason?: string | null;
  created_at_unix_ms?: number;
}

export interface FiveFactsProjection {
  work_id?: string;
  contract_hash?: string;
  required_completion_stages?: string[];
  implemented?: {
    status: 'satisfied' | 'reported_only' | 'missing' | string;
    artifact_digest?: string | null;
    execution_id?: string | null;
    implementer_actor_id?: string | null;
  };
  verified?: {
    status: 'satisfied' | 'failed' | 'revoked' | 'stale' | 'not_executed' | 'missing' | string;
    required_checks?: string[];
    runs?: Array<{
      check: string;
      run_id: string;
      outcome: string;
      summary_only?: boolean;
      input_digest?: string | null;
      source?: string;
    }>;
    missing_required_checks?: string[];
    failed_checks?: string[];
    revoked_evidence_ids?: string[];
  };
  approved?: {
    status: 'satisfied' | 'invalidated' | 'simulated_only' | 'missing' | string;
    reviewer_actor_id?: string | null;
    independence_kind?: string | null;
    approval_basis?: string | null;
    round_id?: string | null;
    round_index?: number | null;
  };
  merged?: {
    status: 'satisfied' | 'not_applicable' | 'pending' | 'missing' | string;
    target_commit?: string | null;
    content_proof_kind?: string | null;
    target_checks_verified?: boolean | null;
    trust_level?: 'adapter_observation' | 'operator_recorded' | string | null;
    automatically_verified?: boolean;
  };
  released_or_delivered?: {
    status: 'satisfied' | 'not_applicable' | 'pending' | 'rolled_back' | 'missing' | string;
    current_effective_release_id?: string | null;
    current_effective_version?: string | null;
    target_environment?: string | null;
    trust_level?: 'adapter_observation' | 'operator_recorded' | string | null;
    automatically_verified?: boolean;
    history?: FiveFactsReleaseHistoryEntry[];
  };
  goal_closable?: boolean;
  simulated_review_completion?: boolean;
  missing_required_stages?: string[];
  post_delivery_risk?: {
    has_risk: boolean;
    revoked_export_ids?: string[];
    invalidated_review_round_ids?: string[];
    reasons?: string[];
  };
}

export interface WorkSnapshotData {
  context_complete?: boolean;
  work_id?: string;
  contract_hash?: string;
  definition_state?: string;
  runtime?: { state?: string; work_version?: string };
  observation?: {
    work_id?: string;
    workstream_id?: string;
    contract_hash?: string;
    execution_health?: import('../core/overview/execution').ExecutionHealth & {
      lease_live?: boolean;
      report_stale?: boolean;
    };
    last_activity_at_unix_ms?: number | null;
    observed_at_unix_ms?: number | null;
    progress?: Record<string, unknown> | null;
    structured_waits?: StructuredWaits | null;
    reporting?: { client_reported_at_unix_ms?: number | null } & Record<string, unknown>;
    client?: { actor_id?: string; actor_name?: string; client_id?: string; capabilities?: Record<string, unknown> };
    runtime?: { state?: string; work_version?: string; selected_completion_id?: string | null };
    responsibility?: Record<string, unknown>;
    session?: Record<string, unknown> | null;
    claim?: Record<string, unknown> | null;
    execution?: { claim_id?: string; execution_id?: string };
    collaboration?: WorkCollaboration | null;
    five_facts?: FiveFactsProjection | null;
  };
  five_facts?: FiveFactsProjection | null;
  acceptance_evidence?: AcceptanceEvidence | null;
  visible_contract?: WorkContract | null;
  published_contract?: WorkContract | null;
  required_specs?: Array<{
    path: string;
    sha256: string;
    byte_length?: number;
    content_included?: boolean;
    text?: string;
    next_step?: unknown;
  }>;
  authorized_readable_refs?: Array<{
    kind: string;
    path: string;
    sha256: string;
    byte_length?: number;
  }>;
  snapshot?: Record<string, unknown>;
  guidance?: {
    code?: string;
    action?: { op?: string; note?: string };
  } | null;
  next_step?: string | null;
}

export interface ReviewDecision {
  decision: string;
  reviewer_display_name?: string | null;
  decision_id: string;
  approval_basis: string;
  human_approval: boolean;
  independence_kind: string;
}

export interface ReviewData {
  review: {
    state?: string | null;
    decisions: ReviewDecision[];
    author_actor_id: string;
    author_person_id: string;
    artifact_digest: string;
    contract_hash: string;
    bundle_hash: string;
  } | null;
}

export interface DependencyVersion {
  receipt_id: string | null;
  contract_hash: string;
  source_snapshot_id: string | null;
}

export interface DependencyObservation {
  work_id: string;
  work_title: string;
  provider_work_id: string;
  provider_title: string | null;
  dependency_position: number;
  version_policy: 'current_contract' | 'fixed_delivery';
  review_assurance: string | { cross_workstream: { review_assurance: string; version_policy: string } } | null;
  required_version: DependencyVersion | null;
  available_version: DependencyVersion | null;
  adopted_version: DependencyVersion | null;
  consumed_version: DependencyVersion | null;
  adoption_valid: boolean | null;
  validity: 'valid' | 'upstream_changed' | 'unavailable';
  reason: string | null;
  missing: Record<string, string | null>;
}

export interface DependencyListData {
  work_id: string | null;
  items: DependencyObservation[];
  total: number;
  next_cursor: string | null;
  as_of: { at_unix_ms: number };
}

export interface HandoffListData {
  items: Array<{
    handoff_id: string;
    kind: 'execution' | 'responsibility';
    effective_status: string;
    pending: boolean;
    expired: boolean;
    from_display_name: string | null;
    to_display_name: string | null;
    updated_at_unix_ms: number;
    expires_at_unix_ms: number | null;
  }>;
  total: number;
  next_cursor: string | null;
  as_of: { at_unix_ms: number };
}

export type PeriodUpdateKind = 'week' | 'month';
export type PeriodUpdateStatus = 'ok' | 'risk' | 'off';
export type PeriodUpdateWaitKind = 'decision' | 'dependency' | 'review' | 'external' | 'unknown';

export interface PeriodUpdateAuthor {
  person_id: string;
  display_name: string;
}

export interface PeriodUpdateRecord {
  update_id: string;
  period_kind: PeriodUpdateKind;
  period_key: string;
  starts_on: string;
  ends_on: string;
  status: PeriodUpdateStatus;
  summary: string;
  author: PeriodUpdateAuthor;
  recorded_at_unix_ms: number;
  version: string;
  supersedes_update_id: string | null;
  fact_snapshot_ref: string | null;
  current: boolean;
}

export interface PeriodUpdateCountedWorkIds {
  count: number;
  work_ids: string[];
}

export interface PeriodUpdateWaitKindCount {
  kind: PeriodUpdateWaitKind;
  count: number;
  work_ids: string[];
}

export interface PeriodUpdateWaitMetric {
  count: number;
  kinds: PeriodUpdateWaitKindCount[];
}

export interface PeriodUpdateFactSnapshot {
  verified: PeriodUpdateCountedWorkIds;
  completed_without_independent_review: PeriodUpdateCountedWorkIds;
  waits_opened: PeriodUpdateWaitMetric;
  waits_cleared: PeriodUpdateWaitMetric;
  review_returned: PeriodUpdateCountedWorkIds;
  delivered_unverified: PeriodUpdateCountedWorkIds;
  decisions_made: PeriodUpdateCountedWorkIds;
}

export interface PeriodUpdateFactSnapshotCoverage {
  complete: boolean;
  hidden_work_count: number;
}

export interface PeriodUpdateAsOf {
  at_unix_ms: number;
  source_snapshot_id: string;
  project_revision: string;
}

export interface PeriodUpdatesListData {
  project_id: string;
  items: PeriodUpdateRecord[];
  next_cursor: string | null;
  truncated: boolean;
  as_of: PeriodUpdateAsOf;
  execution_authorized: false;
}

export interface PeriodUpdateInspectData {
  project_id: string;
  update: PeriodUpdateRecord;
  fact_snapshot: PeriodUpdateFactSnapshot | null;
  fact_snapshot_coverage: PeriodUpdateFactSnapshotCoverage | null;
  as_of: PeriodUpdateAsOf;
  execution_authorized: false;
}

export interface TeamPeriodUpdatesResponse extends TeamReadResponse<PeriodUpdatesListData> {
  ordering?: 'incomparable';
}

export interface TeamPeriodUpdateResponse extends TeamReadResponse<PeriodUpdateInspectData> {
  ordering?: 'incomparable';
}

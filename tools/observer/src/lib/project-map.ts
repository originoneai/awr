import { historicalState } from '../core/overview/execution';
import snapshot from 'awr-progress-map/project-map/snapshot.js';
import { readsAsName, workLabel } from '../core/observation';

export interface GraphWork {
  work_id: string;
  external_key: string;
  workstream_id: string;
  title: string;
  state: string;
  definition_state?: string;
  owner: string | null;
  goals?: string[];
  goal_titles?: Array<{ id: string; title: string }>;
  historical_responsibility?: { name: string; provenance: 'historical' } | null;
  historical_dependencies?: string[];
  historical_origin?: string | null;
  last_event_at: number | null;
  dependencies_complete: boolean;
  required_dependencies: string[];
  claims: Array<{
    id: string; actor_id: string; actor_name: string | null; session_id: string;
    acquired_at_unix_ms: number; expires_at_unix_ms: number;
  }>;
}

export interface TeamGraphResponse {
  ok: true;
  project: string;
  demo?: boolean;
  items: GraphWork[];
  workstreams: Array<{ id: string; title: string }>;
  as_of: { project_revision: string; source_snapshot_id: string; coordinator_epoch: string } | null;
  read_at_unix_ms: number;
}

export interface TeamProjectSnapshotOptions {
  /** Include Strategy A archived/cancelled historical baseline items and historical DAG links. Defaults to true. */
  includeHistorical?: boolean;
}

export function isHistoricalWork(item: GraphWork): boolean {
  return Boolean(historicalState(item.definition_state) || historicalState(item.state));
}

function cleanGoalDisplayTitle(raw: string, language: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return workLabel(trimmed, { language, recordedTitle: true }).text;
  const hashIndex = trimmed.indexOf('#');
  const looksLikeDocRef = /^(?:file:\/\/|[a-zA-Z0-9_.-]+\/[a-zA-Z0-9_./-]*\.(?:md|markdown|yaml|yml|txt))/i.test(trimmed);
  if (looksLikeDocRef && hashIndex >= 0 && hashIndex < trimmed.length - 1) {
    let frag = trimmed.slice(hashIndex + 1).trim();
    try {
      frag = decodeURIComponent(frag);
    } catch {
      // Keep original fragment when not percent-encoded.
    }
    const humanized = frag
      .replace(/[-_]+/g, ' ')
      .replace(/\b(awr|v\d+|mcp|cli|ui|api|pg|ci)\b/gi, (token) => token.toUpperCase())
      .replace(/\s+/g, ' ')
      .trim();
    if (humanized) return workLabel(humanized, { language, recordedTitle: true }).text;
  }
  return workLabel(trimmed, { language, recordedTitle: true }).text;
}

/** Adapt current Team facts to the same snapshot consumed by the personal views. */
export function teamProjectSnapshot(
  graph: TeamGraphResponse,
  language = 'en-US',
  projectName = graph.project,
  options: TeamProjectSnapshotOptions = {},
) {
  const allKeys = new Map(graph.items.map((item) => [item.work_id, item.external_key]));
  if (allKeys.size !== graph.items.length || new Set(allKeys.values()).size !== allKeys.size) {
    throw new Error('Duplicate graph work identity');
  }
  const includeHistorical = options.includeHistorical ?? true;
  const activeOnly = !includeHistorical ? graph.items.filter((item) => !isHistoricalWork(item)) : graph.items;
  const visibleItems = activeOnly.length > 0 ? activeOnly : graph.items;
  const keys = new Map(visibleItems.map((item) => [item.work_id, item.external_key]));
  const compare = (a: string, b: string) => a < b ? -1 : a > b ? 1 : 0;
  const actors = new Map([...new Set(visibleItems.flatMap(item => item.claims.map(claim => claim.actor_id)))].sort(compare).map((id, index) => [id, `Agent ${index + 1}`]));
  const members = new Map([...new Set(visibleItems.flatMap(item => item.owner ? [item.owner] : []))].sort(compare).map((id, index) => [id, `Member ${index + 1}`]));
  const actorName = (claim: GraphWork['claims'][number]) => claim.actor_name && readsAsName(claim.actor_name) ? claim.actor_name : actors.get(claim.actor_id);
  const groupFor = (item: GraphWork) => {
    const goal = (item.goals ?? []).map(id => item.goal_titles?.find(goal => goal.id === id)).find(Boolean);
    const stream = graph.workstreams.find(stream => stream.id === item.workstream_id);
    const group = goal ? { id: `goal:${goal.id}`, name: cleanGoalDisplayTitle(goal.title, language) }
      : stream ? { id: `stream:${stream.id}`, name: stream.title } : null;
    const name = workLabel(group?.name, { language, recordedTitle: true });
    return name.kind === 'named' ? { ...group!, name: name.text }
      : { id: 'project', name: workLabel(projectName, { language, recordedTitle: true }).text };
  };
  const nodes = visibleItems.map((item) => {
    // Strategy A imports completed personal history as `definition_state: "archived"`
    // without forging Team completion receipts; work.graph previously mapped null
    // runtime archived rows to `"cancelled"`. Render completed historical baselines
    // as archived-done rather than falsely marking them cancelled.
    const isArchivedDoneBaseline = item.definition_state === 'archived'
      && (item.historical_origin === 'personal_done_baseline'
        || (item.historical_origin !== 'personal_cancelled_baseline' && item.state === 'cancelled'));
    const status = isArchivedDoneBaseline
      ? 'completed'
      : item.state === 'unclaimed'
        ? 'planned'
        : snapshot.STATUSES.includes(item.state)
          ? item.state
          : 'unknown';
    return {
      id: item.work_id, key: item.external_key, title: workLabel(item.title, { language, recordedTitle: true }).text,
      display_key: '',
      status,
      source_status: item.state,
      owner: item.owner && readsAsName(item.owner) ? item.owner : item.owner ? members.get(item.owner)
        : item.historical_responsibility?.provenance === 'historical' && readsAsName(item.historical_responsibility.name)
          ? `${item.historical_responsibility.name} ${language.startsWith('zh') ? '（历史记录）' : '(historical record)'}` : null,
      goals: item.goals ?? [],
      group: groupFor(item),
      last_event_at: item.last_event_at, blocker: null, milestone: null,
      ready: null, archived: (historicalState(item.definition_state) ?? historicalState(item.state)) === 'archived', next_action: null, waits: [], diagnostics: [],
      claims: item.claims.map((claim) => ({
        id: claim.id, agent_id: actorName(claim), session_id: claim.session_id,
        acquired_at: claim.acquired_at_unix_ms, expires_at: claim.expires_at_unix_ms,
      })),
    };
  }).sort((a, b) => compare(a.key, b.key));
  const edgeMap = new Map<string, { dependent: string; prerequisite: string; required: boolean }>();
  for (const item of visibleItems) {
    for (const dependency of item.required_dependencies) {
      if (!allKeys.has(dependency)) throw new Error('Graph dependency enumeration is incomplete');
      const prerequisite = keys.get(dependency);
      if (!prerequisite || prerequisite === item.external_key) continue;
      edgeMap.set(`${item.external_key}\u0000${prerequisite}`, {
        dependent: item.external_key, prerequisite, required: true,
      });
    }
    if (includeHistorical && Array.isArray(item.historical_dependencies)) {
      for (const dependency of item.historical_dependencies) {
        const prerequisite = keys.get(dependency);
        if (!prerequisite || prerequisite === item.external_key) continue;
        const pairKey = `${item.external_key}\u0000${prerequisite}`;
        if (!edgeMap.has(pairKey)) {
          edgeMap.set(pairKey, { dependent: item.external_key, prerequisite, required: false });
        }
      }
    }
  }
  const edges = [...edgeMap.values()].sort((a, b) => compare(a.dependent, b.dependent) || compare(a.prerequisite, b.prerequisite));
  const sessions = visibleItems.flatMap((item) => item.claims.map((claim) => ({
    id: claim.session_id, agent_id: actorName(claim),
    work_key: item.external_key, status: 'active', started_at: null,
    last_event_at: null, last_checkpoint_id: null,
  })));
  return snapshot.seal({
    schema: snapshot.SCHEMA, version: snapshot.VERSION,
    project: { key: graph.project, name: workLabel(projectName, { language, recordedTitle: true }).text, id: graph.project, revision: graph.as_of?.project_revision ?? 'demo' },
    basis: {
      work_graph: {
        graph_fingerprint: `sha256:${snapshot.sha256Hex(snapshot.canonical({ nodes, edges }))}`,
        node_count: nodes.length, edge_count: edges.length,
      },
      team: graph.as_of, sessions: { count: sessions.length, truncated: false },
    },
    nodes, edges, sessions, goals: [...new Map(visibleItems.flatMap(item => (item.goal_titles ?? []).map(goal =>
      [goal.id, { ...goal, title: cleanGoalDisplayTitle(goal.title, language) }] as const))).values()],
    doctor: { ok: null, findings: [] },
    unavailable: [
      { field: 'node.milestone', reason: 'Team graph has no milestone membership; swimlanes use the recorded work groups.' },
      { field: 'node.blocker', reason: 'Detailed reports are available through the authorized task read.' },
      { field: 'node.ready', reason: 'This graph does not evaluate permission to start execution.' },
      { field: 'project.doctor', reason: 'This view does not run local integrity diagnostics.' },
    ],
  }, new Date(graph.read_at_unix_ms).toISOString().replace(/\.\d{3}Z$/, 'Z'));
}

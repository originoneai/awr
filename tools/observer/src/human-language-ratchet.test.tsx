import { QueryClientProvider } from '@tanstack/react-query';
import { readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterAll, afterEach, describe, expect, it, vi } from 'vitest';
import { WorkDetailPanel } from './components/WorkDetailPanel';
import i18n from './i18n';
import { createAppQueryClient } from './lib/queries';
import { RevocationProvider } from './lib/revocation';
import BASELINE from './test-fixtures/human-language-baseline.json';
import { findHumanLanguageViolations, visibleTextParts, withinHumanLanguageBaseline } from './lib/human-language-guard';
import { REAL_API_WORK, realShapedActivity, realShapedOverview, realShapedSnapshot, realShapedWorkInbox, realShapedWorkNext, type RealMoment } from './test-fixtures/real-shaped';
import { demoOverviewModelResponse, emptyOverviewModelResponse } from './test-fixtures/overview-model';
import { myWorkInput } from './test-fixtures/workbench';
import {
  DEMO_OVERVIEW,
  DEMO_PROJECTS,
  DEMO_REVIEW,
  renderApp,
} from './test-utils';

// The pages read the demo data with a rehearsal run's real values laid over it (src/test-fixtures/real-shaped.ts): the works
// are named as the service names them and carry the checkpoints their reporters wrote. A second pair of pages reads the same
// work after its delivery, where the reporter's sentences carry receipt ids and commit hashes.
const PAGES = {
  account: '/account?scope=demo',
  projects: '/projects',
  workbench: `/workbench?scope=demo&work=${REAL_API_WORK}`,
  workbenchDelivered: `/workbench?scope=demo&work=${REAL_API_WORK}`,
  overview: '/projects/demo?tab=overview',
  plan: `/projects/demo?tab=plan&work=${REAL_API_WORK}`,
  planDelivered: `/projects/demo?tab=plan&work=${REAL_API_WORK}`,
  acceptance: `/projects/demo?tab=acceptance&work=${REAL_API_WORK}`,
  knowledge: '/projects/demo?tab=knowledge',
  activity: '/activity?project=demo',
  agentConnect: '/agent-connect?scope=demo',
  inbox: '/inbox?scope=demo',
  dependencies: '/projects/demo?tab=deps',
  members: '/members?scope=demo',
} as const;
const MOMENTS: Partial<Record<keyof typeof PAGES, RealMoment>> = { workbenchDelivered: 'delivered', planDelivered: 'delivered' };
const STATES = ['data', 'empty', 'error', 'partial', 'revoked', 'unknown'] as const;
const LANGUAGES = ['zh-CN', 'en-US'] as const;
type State = (typeof STATES)[number];

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), { status: 200, headers: { 'content-type': 'application/json' } });
}

function realShapedOverviewModel(state: State) {
  const overview = realShapedOverview();
  const complete = (items: Array<Record<string, unknown>>) => ({ coverage: 'complete', items });
  const unread = { coverage: 'unread', items: [] };
  const part = (status: string) => ({ status, missing: [] });
  const tasks = state === 'empty' ? [] : overview.works.map((work) => ({ id: work.key, title: work.title }));
  const directory = (overview.members ?? []) as Array<Record<string, unknown>>;
  const members = state === 'empty' ? [] : directory.flatMap((member) => {
    const personId = member.person_id;
    return typeof personId === 'string' ? [{
      personId,
      displayName: member.display_name ?? member.name ?? null,
    }] : [];
  });
  return {
    ok: true,
    project: 'demo',
    read_at_unix_ms: 1790000000000,
    input: {
      tasks: complete(tasks), members: complete(members), dependencies: unread, decisions: unread,
      reviewRounds: unread, handoffs: unread, approvals: unread, activity: unread,
      options: {
        nowUnixMs: 1790000000000,
        stalledAfterDays: 7,
        views: { me: { personId: 'synthetic-ratchet-viewer-person', projectId: 'demo' } },
      },
    },
    coverage: {
      tasks: part('complete'), members: part('complete'), dependencies: part('unread'),
      decisions: part('unread'), reviewRounds: part('unread'), handoffs: part('unread'),
      approvals: part('unread'), activity: part('unread'),
    },
    freshness: overview.freshness,
  };
}

function installRealShapeMock(state: State, moment: RealMoment) {
  const failure = { ok: false, error: { code: 'ReadTimeout', message: 'synthetic read failure' } };
  const revoked = { ok: false, error: { code: 'Unauthenticated', message: 'revoked' } };
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (state === 'revoked') return json(revoked);
    if (state === 'error') return json(failure);
    if (url.includes('/api/team/projects')) {
      return json(state === 'empty' ? { ...DEMO_PROJECTS, projects: [] } : DEMO_PROJECTS);
    }
    if (url.includes('/api/team/graph')) {
      if (state === 'partial' || state === 'unknown') return json(failure);
      return json({
        ok: true, project: 'demo', read_at_unix_ms: 1790000000000,
        as_of: { project_revision: '12', source_snapshot_id: 'source-12', coordinator_epoch: 'current' },
        workstreams: [{ id: 'development', title: 'Development' }],
        items: state === 'empty' ? [] : [{
          work_id: 'synthetic-api', external_key: 'API-001', title: 'Application API',
          workstream_id: 'development', state: 'in_progress', owner: 'Developer',
          last_event_at: 1790000000000, claims: [], dependencies_complete: true,
          required_dependencies: [],
        }],
      });
    }
    if (url.includes('/api/team/directory')) return json({ ok: true, data: {
      configured: true, organization: 'Example company',
      departments: [{ key: 'engineering', name: 'Engineering' }], updated_at_ms: 1790000000000,
      members: state === 'empty' ? [] : [{ name: 'Example member', available: true, departments: [{ key: 'engineering', name: 'Engineering' }] }],
    } });
    if (url.includes('/api/team/connections/list')) return json(state === 'partial' ? failure : { ok: true, data: { items: [], next_cursor: null } });
    if (url.includes('/api/team/overview-model')) {
      // The workbench states drive the response (empty input, partial dependencies, incomparable
      // ordering). The real-shaped works and member directory from the activity page (#703) are laid
      // over it so /activity keeps resolving real task titles and registered member names.
      const layRealDirectoryOver = (response: ReturnType<typeof demoOverviewModelResponse>) => {
        const real = realShapedOverviewModel(state);
        const concat = <T,>(base: readonly T[] | undefined, extra: readonly Record<string, unknown>[]) =>
          [...(base ?? []), ...(extra as unknown as readonly T[])];
        return {
          ...response,
          input: {
            ...response.input,
            tasks: { ...response.input.tasks, items: concat(response.input.tasks.items, real.input.tasks.items) },
            members: { ...response.input.members, items: concat(response.input.members.items, real.input.members.items) },
          },
        };
      };
      if (state === 'empty') return json(emptyOverviewModelResponse());
      if (state === 'partial') {
        return json(layRealDirectoryOver(demoOverviewModelResponse(myWorkInput({
          dependencies: { coverage: 'partial', reason: 'read-failed', items: [] },
        }))));
      }
      if (state === 'unknown') return json(layRealDirectoryOver(demoOverviewModelResponse(myWorkInput(), { ordering: 'incomparable' })));
      return json(layRealDirectoryOver(demoOverviewModelResponse()));
    }
    if (url.includes('/api/team/overview')) {
      if (state === 'empty') return json({ ...DEMO_OVERVIEW, works: [], workstreams: [] });
      return json({
        ...realShapedOverview(),
        identity: {
          actor_id: 'observer-x', client_id: 'observer-client-x', role: 'reader', business_roles: ['observer'],
          can_manage_members: false, can_read_project_audit: true, membership_action_ceiling: ['work.read'],
        },
        mcp_url: 'http://127.0.0.1:9000/v1/projects/demo/mcp',
      });
    }
    if (state === 'partial') return json(failure);
    if (url.includes('/api/team/activity')) {
      const activity = realShapedActivity();
      if (state === 'empty') return json({ ...activity, data: { ...activity.data, items: [] } });
      if (state === 'unknown') {
        return json({
          ...activity,
          data: {
            ...activity.data,
            items: activity.data.items.map((item) => ({ ...item, result: 'unknown' })),
          },
        });
      }
      return json(activity);
    }
    if (url.includes('/api/team/read')) {
      const query = JSON.parse(String(init?.body)).query;
      if (query.op === 'capabilities') {
        return json({
          ok: true,
          result: {
            protocol_version: 1,
            data: {
              identity: {
                actor_id: 'observer-x', client_id: 'observer-client-x', role: 'reader', business_roles: ['observer'],
                can_manage_members: false, can_read_project_audit: true, membership_action_ceiling: ['work.read'],
              },
            },
          },
        });
      }
      if (query.op === 'work.next') {
        const next = realShapedWorkNext();
        return json(state === 'empty'
          ? { ...next, result: { ...next.result, data: { ...next.result.data, items: [], resume: [] } } }
          : next);
      }
      if (query.op === 'work.inbox') {
        const inbox = realShapedWorkInbox();
        return json(state === 'empty'
          ? { ...inbox, result: { ...inbox.result, data: { ...inbox.result.data, items: [] } } }
          : inbox);
      }
      if (query.op === 'work.snapshot') {
        const snapshot = realShapedSnapshot(query.work_id ?? REAL_API_WORK, moment) as unknown as { result: { data: Record<string, unknown> } };
        if (state === 'empty') {
          snapshot.result.data = {
            ...snapshot.result.data,
            observation: undefined,
            guidance: undefined,
            required_specs: [],
            authorized_readable_refs: [],
          };
        }
        return json(snapshot);
      }
      if (query.op === 'review.inspect') {
        return json(state === 'empty'
          ? { ...DEMO_REVIEW, result: { ...DEMO_REVIEW.result, data: { review: null } } }
          : DEMO_REVIEW);
      }
      return json({ ok: false, error: { code: 'Unavailable', message: 'synthetic partial evidence' } });
    }
    return json({ ok: false, error: { code: 'NoRoute', message: url } });
  }));
}

const generatedBaseline: Record<string, number> = {};

afterAll(() => {
  if (process.env.UPDATE_HUMAN_BASELINE === '1') {
    writeFileSync('src/test-fixtures/human-language-baseline.json', `${JSON.stringify(generatedBaseline, null, 2)}\n`);
  }
});

afterEach(async () => {
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('human-language violation ratchet', () => {
  it('requires the exact recorded baseline in both directions', () => {
    expect(withinHumanLanguageBaseline(1, 0)).toBe(false);
    expect(withinHumanLanguageBaseline(0, 1)).toBe(false);
    expect(withinHumanLanguageBaseline(0, 0)).toBe(true);
  });

  it('records one entry for every page, state and language, and nothing else', () => {
    const expected = Object.keys(PAGES).flatMap((page) => LANGUAGES.flatMap((language) => STATES.map((state) => (language === 'zh-CN' ? `${page}/${state}` : `${page}/${state}@${language}`))));
    expect(Object.keys(BASELINE).sort()).toEqual(expected.sort());
  });

  it.each(Object.entries(PAGES).flatMap(([page, path]) => LANGUAGES.flatMap((language) => STATES.map((state) => [page, path, state, language] as const))))(
    '%s / %s / %s / %s matches its recorded debt exactly',
    async (page, path, state, language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      installRealShapeMock(state, MOMENTS[page as keyof typeof PAGES] ?? 'in-review');
      renderApp(path);
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 40)); });
      const violations = findHumanLanguageViolations(document.body);
      const count = violations.length;
      const key = language === 'zh-CN' ? `${page}/${state}` : `${page}/${state}@${language}`;
      generatedBaseline[key] = count;
      const baseline = BASELINE[key as keyof typeof BASELINE] ?? 0;
      expect(
        withinHumanLanguageBaseline(count, baseline),
        `${key}: actual violations (${count}) differ from baseline (${baseline}) [${violations.map((violation) => `${violation.id}: ${violation.match}`).join('; ')}]; regenerate the baseline after an intentional change`,
      ).toBe(true);
    },
  );
});

// What the reporters of the run wrote, as the pages show it in English: the sentences are the reporter's own, long identifiers are
// cut to a short start, and the machine names a vocabulary knows are in words. Nothing else on these pages is exempt from the guard.
const IN_REVIEW = {
  next: 'Wait for independent review of round the related record. Do not self-approve or merge to main.',
  report: [
    'Status and keyword filters are on the development branch at the related record. Automated tests passed 5 of 5. Local content and tests passed. Review is open.',
    'filterIssues combines status and keyword without writing issue records.',
    'Checks cover an empty list, no match, and combined filters.',
    'Published the development branch and submitted the report plus both manifest files.',
  ],
};
const DELIVERED = {
  next: 'Leave issue-filter-page available for self-claim. Eligible assignees are lin and mei. The page has no implementation, review, or delivery.',
  report: [
    'Fast-forwarded the main branch from the related record to the related record and finalized issue-filter-api. Completion receipt the related record. Source publication the related record is confirmed.',
    'Prepare mainline integration the related record confirmed applied',
    'Finalize delivery receipt the related record',
    'the main branch is the related record',
  ],
};
const REPORTER_SENTENCES = {
  plan: [IN_REVIEW.next, ...IN_REVIEW.report],
  planDelivered: [DELIVERED.next, ...DELIVERED.report],
} as const;

describe('the real-shaped pages show a reporter as written, with long identifiers cut and machine names in words', () => {
  it('has the mark only in the files that show a reporter\'s sentence, because a marked element is exempt from the word lists', () => {
    const marked = (readdirSync('src', { recursive: true }) as string[])
      .filter((file) => file.endsWith('.tsx') && !file.endsWith('.test.tsx'))
      .filter((file) => readFileSync(`src/${file}`, 'utf8').includes('data-reporter-text'));
    expect(marked.sort()).toEqual(['components/ProgressReport.tsx', 'components/WorkDetailPanel.tsx', 'pages/ProjectOverview.tsx', 'pages/ProjectsPage.tsx']);
  });

  it.each(Object.keys(REPORTER_SENTENCES) as Array<keyof typeof REPORTER_SENTENCES>)('%s exempts exactly the reporter\'s sentences', async (page) => {
    await act(async () => { await i18n.changeLanguage('en-US'); });
    installRealShapeMock('data', MOMENTS[page] ?? 'in-review');
    const overview = realShapedOverview();
    const work = overview.works.find((item) => item.key === REAL_API_WORK) ?? overview.works[0];
    const queryClient = createAppQueryClient({ retry: false });
    render(
      <QueryClientProvider client={queryClient}>
        <RevocationProvider>
          <MemoryRouter>
            <WorkDetailPanel project="demo" work={work} reviewRoundId={null} />
          </MemoryRouter>
        </RevocationProvider>
      </QueryClientProvider>,
    );
    const summary = REPORTER_SENTENCES[page][1];
    await waitFor(() => expect(visibleTextParts(document.body).reporter.split('\n')[0]).toBe(summary));
    expect(screen.queryByTestId('progress-report')).toBeNull();
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    await waitFor(() => expect(visibleTextParts(document.body).reporter.split('\n').sort()).toEqual([...REPORTER_SENTENCES[page]].sort()));
  });
});


describe('shared product labels across project pages', () => {
  it.each(['zh-CN', 'en-US'].flatMap((language) => ['overview', 'plan', 'knowledge'].map((tab) => ({ language, tab }))))(
    'withholds structured work and workstream titles in $tab for $language', async ({ language, tab }) => {
      await act(async () => { await i18n.changeLanguage(language); });
      installRealShapeMock('data', 'in-review');
      const original = globalThis.fetch;
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).includes('/api/team/read') && JSON.parse(String(init?.body)).query.op === 'documents.list') {
          return json({ ok: false, error: { code: 'Unsupported', message: 'Project document discovery is unavailable' } });
        }
        const response = await original(input, init);
        const data = await response.json();
        if (String(input).includes('/api/team/read') && JSON.parse(String(init?.body)).query.op === 'work.next') {
          data.result.data.items = data.result.data.items.map((work: Record<string, unknown>) => ({ ...work, title: 'client[secret]=synthetic-work-title' }));
        }
        if (String(input).includes('/api/team/overview')) {
          data.works = data.works.map((work: Record<string, unknown>) => ({ ...work, title: 'client[secret]=synthetic-work-title' }));
          data.workstreams = data.workstreams.map((workstream: Record<string, unknown>) => ({ ...workstream, title: 'payload={"token":"synthetic-workstream-title"}' }));
        }
        return json(data);
      }));
      renderApp(tab === 'workbench' ? `/workbench?scope=demo&work=${REAL_API_WORK}` : `/projects/demo?tab=${tab}&work=${REAL_API_WORK}`);
      await waitFor(() => expect(document.body.textContent).toContain(language === 'zh-CN' ? '某项工作' : 'A work item'));
      const visible = document.body.textContent + [...document.querySelectorAll('[title],[aria-label]')]
        .flatMap((node) => [node.getAttribute('title'), node.getAttribute('aria-label')]).join(' ');
      expect(visible).not.toMatch(/synthetic-work-title|synthetic-workstream-title|payload|secret/);
      if (tab === 'plan') expect(document.querySelector('[data-testid="page-task-detail"]')).not.toBeNull();
      if (tab === 'overview') expect(visible).toContain(language === 'zh-CN' ? '某条工作线' : 'A workstream');
    },
  );
});

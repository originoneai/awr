import fs from 'node:fs';
import path from 'node:path';
import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { createAppQueryClient } from '../lib/queries';
import { RevocationProvider } from '../lib/revocation';
import type { TeamWork } from '../lib/types';
import { WorkDetailPanel } from './WorkDetailPanel';

const WORK: TeamWork = {
  key: 'T-101',
  title: 'Order query cache',
  status: 'in_progress',
  owner_person: 'Lin',
  agent: 'Codex',
  next_step: null,
  detail_loaded: true,
  workstream_id: 'WS-1',
  contract_hash: 'c1',
};

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: 1793534400000 },
  page_read: { status: 'measured', at_unix_ms: 1793534400000 },
};

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('WorkDetailPanel structured waits, acceptance evidence, and lessons', () => {
  it('renders structured waits, acceptance evidence, and loads lessons on tab click in natural language', async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/activity')) {
        return json({ ok: true, data: { items: [], next_cursor: null }, freshness: FRESHNESS });
      }
      if (url.includes('/api/team/read')) {
        const body = JSON.parse(String(init?.body));
        calls.push(body.query.op);
        if (body.query.op === 'work.snapshot') {
          return json({
            ok: true,
            result: {
              protocol_version: 1,
              data: {
                work_id: 'T-101',
                context_complete: true,
                visible_contract: {
                  goals: ['Keep order search responsive'],
                  acceptance: ['Search stays under 200 ms'],
                },
                acceptance_evidence: {
                  status: 'provided',
                  basis: 'contract_examples_and_current_candidate',
                  candidate_digest: 'a'.repeat(64),
                  candidate_current: true,
                  review_state: 'approved',
                  review_current_candidate: true,
                  facts_truncated: false,
                  items: [
                    {
                      criterion: 'Search stays under 200 ms',
                      status: 'supported',
                      reason: 'bound_checks_passed_and_review_approved',
                      bound_checks: ['latency_bench'],
                      checks: [{ check: 'latency_bench', outcome: 'passed', run_id: 'run-1' }],
                      examples_count: 3,
                      positive_examples: 2,
                      negative_examples: 1,
                    },
                  ],
                },
                observation: {
                  runtime: { state: 'claimed' },
                  structured_waits: {
                    status: 'provided',
                    provenance: 'caller_declared',
                    grants_authority: false,
                    checkpoint_id: 'cp-1',
                    reported_at_unix_ms: 1793534400000,
                    contract_matches_current: true,
                    items: [
                      {
                        waiting_on: { kind: 'external_party', name: '支付通道合作方' },
                        what: '等待沙箱密钥签发',
                        since_unix_ms: 1793530000000,
                        release_condition: '拿到新密钥并完成联调',
                      },
                    ],
                  },
                },
                required_specs: [],
              },
            },
            freshness: FRESHNESS,
          });
        }
        if (body.query.op === 'lessons.list') {
          return json({
            ok: true,
            result: {
              protocol_version: 1,
              data: {
                work_id: 'T-101',
                items: [
                  {
                    lesson_id: 'L-1',
                    work_id: 'T-101',
                    stage: 'project',
                    status: 'active',
                    lesson_version: '2',
                    content: {
                      title: '高频查询先加缓存层',
                      original_words: '查询多写入少的接口先加缓存。',
                      when_to_use: '读多写少的列表查询',
                      not_applicable: '强一致交易写入',
                      observed_result: '响应时间降到 168 毫秒',
                    },
                    not_applicable_count: 0,
                    use_for_personnel_evaluation: false,
                  },
                  {
                    lesson_id: 'L-2',
                    work_id: 'T-101',
                    stage: 'candidate',
                    status: 'revoked',
                    lesson_version: '2',
                    content: null,
                    not_applicable_count: 0,
                    use_for_personnel_evaluation: false,
                  },
                ],
                next_cursor: null,
                truncated: false,
                use_for_personnel_evaluation: false,
                execution_authorized: false,
              },
            },
            freshness: FRESHNESS,
          });
        }
      }
      return json({ ok: false, error: { code: 'Unsupported', message: 'not mocked' } });
    }));

    const queryClient = createAppQueryClient({ retry: false });
    render(
      <QueryClientProvider client={queryClient}>
        <RevocationProvider>
          <MemoryRouter>
            <WorkDetailPanel project="P-001" work={WORK} reviewRoundId={null} />
          </MemoryRouter>
        </RevocationProvider>
      </QueryClientProvider>,
    );

    const waitsSection = await screen.findByTestId('work-structured-waits');
    expect(waitsSection.textContent).toContain('支付通道合作方');
    expect(waitsSection.textContent).toContain('等待沙箱密钥签发');
    expect(waitsSection.textContent).toContain('拿到新密钥并完成联调');

    const evidenceSection = screen.getByTestId('work-acceptance-evidence');
    expect(evidenceSection.textContent).toContain('已核验');
    expect(evidenceSection.textContent).toContain('绑定检查通过且复核已批准');
    expect(evidenceSection.textContent).not.toContain('latency_bench');
    expect(evidenceSection.textContent).not.toContain('bound_checks_passed_and_review_approved');
    // Merged criterion should appear once (not duplicated between contract list and evidence list).
    expect(evidenceSection.textContent?.match(/Search stays under 200 ms/g)?.length).toBe(1);
    // Consolidated 3 tabs and removed duplicate source-state card.
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent?.trim())).toEqual([
      '进展与验收',
      '协作与依赖',
      '评审与记录',
    ]);
    expect(screen.queryByTestId('source-state-card')).toBeNull();
    expect(calls).not.toContain('lessons.list');
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);

    await user.click(screen.getByRole('tab', { name: '评审与记录' }));
    const lessonsPanel = await screen.findByTestId('work-lessons');
    expect(lessonsPanel.textContent).toContain('高频查询先加缓存层');
    expect(lessonsPanel.textContent).toContain('响应时间降到 168 毫秒');
    expect(lessonsPanel.textContent).toContain('已撤回的经验记录');
    expect(document.body.textContent).not.toContain('交付详情尚未开放');
    expect(calls).toContain('lessons.list');
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);
  });

  it('defines safe inner padding on tabbed panel content for desktop and compact viewports', () => {
    const css = fs.readFileSync(path.resolve(__dirname, 'WorkDetailPanel.css'), 'utf8');
    expect(css).toMatch(/\.work-detail\s+\.obs-detail-tab-content\s*\{[^}]*padding:\s*var\(--ant-padding-md\)\s+var\(--ant-padding-md\)\s+var\(--ant-padding-lg\);/s);
    expect(css).toMatch(/\.work-detail\s+\.obs-detail-panel\[data-compact="true"\]\s+\.obs-detail-tab-content\s*\{[^}]*padding:\s*var\(--ant-padding-sm\)\s+var\(--ant-padding-sm\)\s+var\(--ant-padding-md\);/s);
  });
});

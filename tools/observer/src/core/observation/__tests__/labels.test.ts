import { describe, expect, it } from 'vitest';
import DERIVED_RUN09 from '../../../test-fixtures/activity/derived-audit-development-project-scope-all-run09.json';
import { findForbiddenVisibleText } from '../../../lib/human-language-guard';
import REPORTS from '../../../test-fixtures/work-state/progress-reports-run09.json';
import { ACTION_VOCABULARY, ARTIFACT_VOCABULARY } from '../../../i18n/human-language';
import { actionWords, actorAliases, artifactLabel, checkLabel, documentLabel, documentTitle, workLabel } from '../index';
import { PROJECT_DOCUMENT_STATUSES } from '../types';

const ITEMS = DERIVED_RUN09.data.items as Array<{ actor_id: string; work_id: string | null }>;
const ACTORS = ITEMS.map((item) => item.actor_id);

describe('documentTitle', () => {
  it.each(['zh-CN', 'en-US'])('rejects mixed identifiers before filename separators are normalized in %s', (language) => {
    const options = { language, position: 3 };
    const numbered = language === 'zh-CN' ? '文档 3' : 'Document 3';
    for (const separator of ['', '-', '_', '-_', '_-']) {
      const identifier = ['client', 'obs', '657'].join(separator);
      const fullWidth = identifier.replace(/[!-~]/g, (character) => String.fromCharCode(character.charCodeAt(0) + 0xFEE0));
      for (const title of [identifier, `${identifier}.`, `Guide (${identifier})`, fullWidth]) {
        expect(documentTitle(title, 'docs/guide.md', options).text, title).toBe('guide');
      }
      expect(documentTitle(null, `docs/${identifier}.md`, options).text, identifier).toBe(numbered);
    }
  });

  it.each(['zh-CN', 'en-US'])('uses readable source headings and replaces technical headings in %s', (language) => {
    const options = { language, position: 3 };
    expect(documentTitle('Delivery guide', 'docs/guide.md', options).text).toBe('Delivery guide');
    expect(documentTitle('Delivery guide v2', 'docs/guide.md', options).text).toBe('Delivery guide v2');
    for (const title of ['/var/lib/awr-beta/sources/private/customer-plan', 'C:\\private\\customer-plan',
      'status=claimed reason=Forbidden', 'Source /private/project', 'client_id=private-client',
      'CursorExpired', 'a'.repeat(64), 'AWR-OBS-657', 'client-obs-657', 'docs/guide.md', 'Review docs/private/guide']) {
      const label = documentTitle(title, 'docs/guide.md', options).text;
      expect(label).toBe('guide');
      expect(findForbiddenVisibleText(label)).toEqual([]);
    }
    for (const title of ['claimed', 'claimed.', 'clientobs657', 'status claimed actor clientobs657', 'status claimed actor member', 'restric\u200bted']) {
      expect(documentTitle(title, 'docs/clientobs657.md', options).text).toBe(language === 'zh-CN' ? '文档 3' : 'Document 3');
    }
    expect(documentTitle(null, 'docs/client-obs-657.md', options).text).toBe(language === 'zh-CN' ? '文档 3' : 'Document 3');
    for (const status of PROJECT_DOCUMENT_STATUSES) {
      const fullWidth = status.replace(/[!-~]/g, (character) => String.fromCharCode(character.charCodeAt(0) + 0xFEE0));
      for (const title of [status, `${status}.`, `status ${status}, actor member`, `status (${status}) actor member`, fullWidth]) {
        expect(documentTitle(title, 'docs/guide.md', options).text).toBe('guide');
      }
      for (const file of [`${status}.md`, `${status}-.md`, `${status}_.md`]) {
        expect(documentTitle(null, `docs/${file}`, options).text).toBe(language === 'zh-CN' ? '文档 3' : 'Document 3');
      }
    }
  });
});

describe('actorAliases', () => {
  it('numbers the real run-09 actors the same way whatever order the events arrive in', () => {
    const forward = actorAliases(ACTORS, { language: 'zh-CN' });
    const backward = actorAliases([...ACTORS].reverse(), { language: 'zh-CN' });
    expect(forward.entries.length).toBeGreaterThan(1);
    expect(forward.entries).toEqual(backward.entries);
    expect(forward.entries.map((entry) => entry.label)).toEqual(forward.entries.map((_, index) => `操作者 ${index + 1}`));
    for (const entry of forward.entries) expect(findForbiddenVisibleText(entry.label)).toEqual([]);
  });

  it('shows the viewer as "You" first and numbers the others from 1', () => {
    const self = ACTORS[0];
    const result = actorAliases(ACTORS, { language: 'zh-CN', selfActorId: self });
    expect(result.entries[0]).toEqual({ actorId: self, label: '你', isSelf: true });
    expect(result.entries[1].label).toBe('操作者 1');
    expect(result.labelOf(self)).toBe('你');
    expect(actorAliases(ACTORS, { language: 'en-US', selfActorId: self }).labelOf(self)).toBe('You');
  });

  it('does not invent a "You" entry for a viewer who has no event in the list', () => {
    const result = actorAliases(['b', 'a'], { language: 'en-US', selfActorId: 'nobody' });
    expect(result.entries.map((entry) => [entry.actorId, entry.label])).toEqual([['a', 'Operator 1'], ['b', 'Operator 2']]);
  });

  it('lists each operator once however often it appears', () => {
    const result = actorAliases(['a', 'a', 'b', 'a', 'b'], { language: 'zh-CN' });
    expect(result.entries.map((entry) => entry.actorId)).toEqual(['a', 'b']);
  });

  it('says plainly when an operator is missing or unknown instead of naming one', () => {
    const result = actorAliases(['a', '', null, undefined], { language: 'zh-CN' });
    expect(result.entries).toHaveLength(1);
    expect(result.labelOf(null)).toBe('未提供操作者');
    expect(result.labelOf('')).toBe('未提供操作者');
    expect(result.labelOf('never-listed')).toBe('未提供操作者');
  });
});

describe('workLabel', () => {
  it.each(['zh-CN', 'en-US'])('preserves the subject of a recorded software task in %s', (language) => {
    for (const title of ['Token Budget、稳定排序与 Context Hash', '实现认领、租约和检查点机制',
      'OAuth connection recovery', 'Freeze the execution contract', '快照读取与数据一致性']) {
      expect(workLabel(title, { language, recordedTitle: true })).toMatchObject({ kind: 'named', text: title });
    }
  });

  it('uses recorded titles as names even when the subject includes code or interface vocabulary', () => {
    for (const title of ['Add last_event_at to graph nodes', 'Fix awr-mcp tools/list discovery',
      'Return actionable guidance when candidate_id is missing', 'Fix claim.renew after lease expiry',
      'Use mode edit when resumed:true did not apply changes', 'Refine awr-mcp-bridge discovery',
      'L4-NATIVE-52: Wave 11 Rollback & Strict Single-Module Ablation Gate',
      'L4-M3-05a: [单页前端] Settings 双集群数据源与列级血缘向导',
      'L4-NATIVE-59: Track 2 — Hard-Guardrail Ontology v2 [SUPERSEDED BY L4-HARNESS-P4]',
      'Track 2A - ucbepic/DataAgentBench Full 54/54 (Hints=Yes, Batch Text Tool)',
      'Lumen 4.0 — Neuro-Symbolic Enterprise Semantic OS (v2.0 Opus-Audited: Algebraic Kernel)',
      'P0 ChatPage: Fast/Deep channel selector (OA_SAAS_MODE=0)',
      'L4-M3-04c: 外部知识库发布器（火山引擎 VikingKB：主体公开层投影）',
      'L4-NATIVE-22: Add IrPatchOp::SetWindowRank (swr) for Multi-Turn Extremum']) {
      expect(workLabel(title, { language: 'en-US', recordedTitle: true })).toMatchObject({ kind: 'named', text: title });
      expect(workLabel(title, { language: 'zh-CN', recordedTitle: true })).toMatchObject({ kind: 'named', text: title });
    }
    for (const title of ['payload={"token":"synthetic-value"}', '{"password":"synthetic-value"}',
      'Authorization: Bearer synthetic-value', 'status=claimed reason=Forbidden', 'client_obs_658',
      'Repair client_obs_658 display', 'Fix AWR-OBS-042 regression', 'Fix awr-obs-042 regression',
      'Investigate result={"ok":false}', 'Fix response [1,2]',
      'Investigate https://user:pass@example.com/path',
      'Investigate postgres://user:pass@example.com/db', 'Investigate ftp://user:pass@example.com/path',
      ...['cookie', 'credential', 'passphrase', 'private_key', 'signing_key'].map(key => `${key}=synthetic-value`)]) {
      expect(workLabel(title, { language: 'en-US', recordedTitle: true }).kind).toBe('unnamed');
    }
  });
  it('shows a readable work name as it is and keeps the raw value for technical details', () => {
    expect(workLabel('issue-filter-page', { language: 'zh-CN' })).toEqual({ kind: 'named', text: 'issue-filter-page', technical: { raw: 'issue-filter-page' } });
    const realNamed = ITEMS.filter((item) => item.work_id).map((item) => workLabel(item.work_id, { language: 'zh-CN' }));
    expect(realNamed.length).toBeGreaterThan(0);
    expect(realNamed.every((label) => label.kind === 'named')).toBe(true);
  });

  it('never shows an opaque identifier as a name', () => {
    for (const opaque of ['01M6A0PZ0CB6PZ6X8JQ4TSFQWN', 'issue_filter_page', 'work.item.one', 'a'.repeat(64), '8f04de65e537a0eeda7069f71e858b6fbedcb695b54c2846b1d7942e5953784f']) {
      const result = workLabel(opaque, { language: 'zh-CN' });
      expect(result, opaque).toEqual({ kind: 'unnamed', text: '某项工作', technical: { raw: opaque } });
    }
    expect(workLabel('01M6A0PZ0CB6PZ6X8JQ4TSFQWN', { language: 'en-US' }).text).toBe('A work item');
  });

  it('says there is no related work for a missing id, never the freshness word', () => {
    for (const missing of [null, undefined, '']) {
      const result = workLabel(missing, { language: 'zh-CN' });
      expect(result).toEqual({ kind: 'none', text: '无关联工作', technical: { raw: null } });
      expect(result.text).not.toBe('尚未读取');
    }
    expect(workLabel(null, { language: 'en-US' }).text).toBe('No related work');
  });
});

describe('checkLabel', () => {
  const zh = { language: 'zh-CN' } as const;
  const en = { language: 'en-US' } as const;

  it('words the machine name of the real local check in plain words, in both languages, and keeps the name', () => {
    expect(checkLabel('local_git.manifest', { ...zh, position: 2 })).toEqual({ kind: 'known', text: '本地内容与测试', technical: { raw: 'local_git.manifest' } });
    expect(checkLabel('local_git.manifest', { ...en, position: 2 }).text).toBe('Local content and tests');
  });

  it('shows a name that is plain words exactly as the reporter wrote it', () => {
    for (const name of ['Unit tests', '单元测试', 'build and lint']) {
      expect(checkLabel(name, { ...zh, position: 1 }), name).toEqual({ kind: 'named', text: name, technical: { raw: name } });
    }
    expect(checkLabel('  Unit tests  ', { ...zh, position: 1 }).text).toBe('Unit tests');
  });

  it('numbers every other name the human-language guard would flag by its place in the list and keeps the name for the technical details', () => {
    for (const name of ['unit_tests', 'ci.build.lint', 'api.contract_check', 'Snapshot test']) {
      const result = checkLabel(name, { ...zh, position: 3 });
      expect(result, name).toEqual({ kind: 'numbered', text: '检查 3', technical: { raw: name } });
      expect(findForbiddenVisibleText(result.text)).toEqual([]);
    }
    expect(checkLabel('unit_tests', { ...en, position: 3 }).text).toBe('Check 3');
  });

  it('keeps recognized checks meaningful and rejects unsafe command labels before conversion', () => {
    expect(checkLabel('npm test', { ...zh, position: 3 })).toEqual({ kind: 'known', text: '自动化测试', technical: { raw: 'npm test' } });
    expect(checkLabel('git ls-remote', { ...zh, position: 1 }).text).toBe('远端版本查询');
    expect(checkLabel('git diff --check 与远端 main 核对', { ...zh, position: 1 }).text).toBe('改动格式检查 与远端 主线 核对');
    expect(checkLabel('git diff --check', { ...en, position: 1 }).text).toBe('Change formatting check');
    for (const raw of ['npm test:token=synthetic-secret', 'git ls-remote token=synthetic-secret', 'SHA-256 {"token":"hidden"}']) {
      expect(checkLabel(raw, { ...zh, position: 2 }).text).toBe('检查 2');
      expect(artifactLabel(raw, { ...zh, position: 3 }).text).toBe('产出 3');
    }
  });

  it('numbers a check that has no usable name and has nothing to keep', () => {
    for (const missing of [undefined, null, '', '   ', 7, true, {}, ['x']]) {
      expect(checkLabel(missing, { ...zh, position: 4 }), JSON.stringify(missing)).toEqual({ kind: 'numbered', text: '检查 4', technical: { raw: null } });
    }
    expect(checkLabel(undefined, { ...en, position: 1 }).text).toBe('Check 1');
  });

  it('never gives the guard anything to flag across every check of the real checkpoints, in both languages', () => {
    const names = Object.values(REPORTS).flatMap((report) => ((report as { tests?: Array<{ name?: unknown }> }).tests ?? []).map((test) => test.name));
    expect(names).toContain('local_git.manifest');
    expect(names).toContain('npm test');
    names.forEach((name, index) => {
      for (const language of ['zh-CN', 'en-US']) {
        expect(findForbiddenVisibleText(checkLabel(name, { language, position: index + 1 }).text), `${String(name)} ${language}`).toEqual([]);
      }
    });
  });
});

describe('artifactLabel', () => {
  const zh = { language: 'zh-CN' } as const;
  const en = { language: 'en-US' } as const;

  it('words each label the vocabulary knows, in both languages, and keeps the label as written', () => {
    expect(artifactLabel('review round', { ...zh, position: 1 })).toEqual({ kind: 'known', text: '复核记录', technical: { raw: 'review round' } });
    expect(artifactLabel('development branch', { ...zh, position: 1 }).text).toBe('开发分支');
    expect(artifactLabel('branch', { ...zh, position: 1 }).text).toBe('开发分支');
    expect(artifactLabel('review round', { ...en, position: 1 }).text).toBe('review round');
    expect(artifactLabel('branch', { ...en, position: 1 }).text).toBe('branch');
  });

  it('knows a label whatever its capitals and spacing, and keeps it as the reporter wrote it', () => {
    for (const label of ['Review round', 'REVIEW ROUND', 'review   round', '  Review  round  ']) {
      expect(artifactLabel(label, { ...zh, position: 1 }), label).toEqual({ kind: 'known', text: '复核记录', technical: { raw: label.trim() } });
    }
    expect(artifactLabel('Development branch', { ...zh, position: 1 }).text).toBe('开发分支');
    expect(artifactLabel('Branch', { ...zh, position: 1 }).text).toBe('开发分支');
    expect(artifactLabel('Development Branch', { ...en, position: 1 }).text).toBe('development branch');
  });

  it('keeps every key of the vocabulary in the form the lookup matches', () => {
    for (const key of Object.keys(ARTIFACT_VOCABULARY)) expect(key).toBe(key.trim().replace(/\s+/g, ' ').toLowerCase());
  });

  it('numbers a label that reads as a machine name, a path, a branch, a URL or a hash, and keeps it for the technical details', () => {
    const labels = [
      'source_publication', 'src/filter.js', 'public/style.css', 'mei/issue-filter-page', 'origin/main', 'originoneai:main',
      'refs/heads/glm/obs-020', 'https://example.com/x', 'notes\\team', 'a1b2c3d4e5f6', '3f2b8c1e-9a4d-4c3e-8f1a-2b7d6e5c4a39',
    ];
    for (const label of labels) {
      const result = artifactLabel(label, { ...zh, position: 3 });
      expect(result, label).toEqual({ kind: 'numbered', text: '产出 3', technical: { raw: label } });
      expect(findForbiddenVisibleText(result.text)).toEqual([]);
    }
    expect(artifactLabel('origin/main', { ...en, position: 3 }).text).toBe('Output 3');
  });

  it('shows a label of plain words exactly as the reporter wrote it, a slash or a hyphen among spaced words included', () => {
    for (const label of ['filter evidence', 'Page files', 'UI tests', '前端页面', 'UI / UX design', 'front-end tests', '登录：成功']) {
      expect(artifactLabel(label, { ...zh, position: 1 }), label).toEqual({ kind: 'named', text: label, technical: { raw: label } });
    }
  });

  it('numbers an entry that has no usable label and has nothing to keep', () => {
    for (const missing of [undefined, null, '', '   ', 7, true, {}, ['x']]) {
      expect(artifactLabel(missing, { ...zh, position: 2 }), JSON.stringify(missing)).toEqual({ kind: 'numbered', text: '产出 2', technical: { raw: null } });
    }
    expect(artifactLabel(undefined, { ...en, position: 1 }).text).toBe('Output 1');
  });

  it('gives the guard nothing to flag across the labels real reports carry, in both languages, and shows no path or branch name', () => {
    // As counted in the progress reports of real team runs and live service reads: file names, the two
    // spellings of each vocabulary label, branch names and the free labels reporters wrote.
    const real = [
      'src/filter.js', 'test/filter.test.js', 'public/app.js', 'public/style.css', 'test/ui.test.js',
      'review round', 'Review round', 'Development branch', 'development branch', 'branch',
      'filter evidence', 'test evidence', 'evidence', 'Page files', 'Filter page', 'Filter styles', 'UI tests',
      'filter implementation', 'queue page', 'mei/issue-filter-page', 'origin/main', 'source_publication',
    ];
    real.forEach((label, index) => {
      for (const language of ['zh-CN', 'en-US']) {
        const text = artifactLabel(label, { language, position: index + 1 }).text;
        expect(findForbiddenVisibleText(text), `${label} ${language}`).toEqual([]);
        expect(text, `${label} ${language}`).not.toMatch(/[/:\\]/);
      }
    });
  });
});

describe('documentLabel', () => {
  const zh = { language: 'zh-CN' } as const;
  const en = { language: 'en-US' } as const;

  it('names a document by its file name without directories and extension, hyphens and underscores read as spaces', () => {
    expect(documentLabel('docs/specs/issue-filter-api.md', { ...zh, position: 1 })).toEqual({ kind: 'named', text: 'issue filter api', technical: { raw: 'docs/specs/issue-filter-api.md' } });
    expect(documentLabel('docs/support.md', { ...en, position: 2 }).text).toBe('support');
    expect(documentLabel('notes\\team_notes.txt', { ...en, position: 1 }).text).toBe('team notes');
    expect(documentLabel('说明/接口约定.md', { ...zh, position: 1 }).text).toBe('接口约定');
    expect(documentLabel('  docs/a  b--c__d.md  ', { ...en, position: 1 })).toMatchObject({ text: 'a b c d', technical: { raw: 'docs/a  b--c__d.md' } });
  });

  it('keeps a file name without an extension and a dotfile as they are', () => {
    expect(documentLabel('docs/README', { ...en, position: 1 }).text).toBe('Project guide');
    expect(documentLabel('.gitignore', { ...en, position: 1 }).text).toBe('.gitignore');
    expect(documentLabel('config/.env', { ...en, position: 1 }).text).toBe('.env');
    expect(documentLabel('docs/', { ...en, position: 1 })).toMatchObject({ kind: 'named', text: 'docs' });
  });

  it('numbers a path with no usable name, or one the human-language guard would flag, by its place in the list and keeps the path', () => {
    for (const path of ['docs/digest-spec.md', 'archive.tar.gz', 'a.b.c.md', 'checkpoint_notes.md']) {
      const result = documentLabel(path, { ...zh, position: 3 });
      expect(result, path).toEqual({ kind: 'numbered', text: '文档 3', technical: { raw: path } });
      expect(findForbiddenVisibleText(result.text)).toEqual([]);
    }
    expect(documentLabel('docs/digest-spec.md', { ...en, position: 3 }).text).toBe('Document 3');
  });

  it('numbers a missing, blank or non-string path and has nothing to keep', () => {
    for (const missing of [undefined, null, '', '   ', '/', 7, {}, ['docs/a.md']]) {
      expect(documentLabel(missing, { ...zh, position: 2 }), JSON.stringify(missing)).toEqual({ kind: 'numbered', text: '文档 2', technical: { raw: missing === '/' ? '/' : null } });
    }
    expect(documentLabel(undefined, { ...en, position: 1 }).text).toBe('Document 1');
  });
});

describe('actionWords', () => {
  const zh = { language: 'zh-CN' } as const;
  const en = { language: 'en-US' } as const;

  it('says the real ceiling of a reader in plain words and keeps the exact names', () => {
    expect(actionWords(['work.read'], zh)).toEqual({ shown: ['查看授权的任务'], other: 0, technical: { raw: ['work.read'] } });
    expect(actionWords(['work.read'], en).shown).toEqual(['View authorized work']);
  });

  it('says every action the Team service knows in words that the guard has nothing to flag in, in both languages', () => {
    const names = Object.keys(ACTION_VOCABULARY);
    expect(names).toHaveLength(14);
    for (const language of ['zh-CN', 'en-US']) {
      const result = actionWords(names, { language });
      expect(result.shown).toHaveLength(14);
      expect(result.other).toBe(0);
      expect(new Set(result.shown).size).toBe(14);
      expect(findForbiddenVisibleText(result.shown.join('\n')), language).toEqual([]);
    }
  });

  it('keeps the order of the service, lists each action once and counts a name nobody has words for without showing it', () => {
    const result = actionWords(['review.decide', 'work.read', 'review.decide', 'future.thing', 'other_one'], en);
    expect(result).toEqual({ shown: ['Decide reviews', 'View authorized work'], other: 2, technical: { raw: ['review.decide', 'work.read', 'future.thing', 'other_one'] } });
    expect(findForbiddenVisibleText(result.shown.join(' '))).toEqual([]);
  });

  it('reads anything that is not a list of names as none', () => {
    for (const value of [undefined, null, 'work.read', 7, {}, [], ['', '  ', 7, null]]) {
      expect(actionWords(value, zh), JSON.stringify(value)).toEqual({ shown: [], other: 0, technical: { raw: [] } });
    }
  });
});


describe('structured content cannot become a product label', () => {
  it.each(['zh-CN', 'en-US'])('guards work, check, output and document labels in %s', (language) => {
    const options = { language, position: 2 };
    for (const text of ['client[secret]=synthetic-label', '{"token":"synthetic-label"}', 'configurationValue=synthetic-label']) {
      expect(workLabel(text, options).kind).toBe('unnamed');
      expect(checkLabel(text, options).kind).toBe('numbered');
      expect(artifactLabel(text, options).kind).toBe('numbered');
      expect(documentTitle(text, 'guide.md', options).text).toBe('guide');
      expect(documentTitle(text, text + '.md', options).kind).toBe('numbered');
    }
  });
});

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import {
  allKnownRouteNames,
  assertRegisteredModulesMatchDirectory,
  buildPageRegistry,
  discoverPageModuleNames,
  isDirectEntrypoint,
  loadPageModules,
  registeredPageModules,
} from './demo-organization-check.mjs';
import activityModule, { checkActivityGeometry } from './geometry/activity.mjs';
import inboxModule, { checkInboxGeometry } from './geometry/inbox.mjs';
import membersModule, { checkMembersGeometry } from './geometry/members.mjs';
import projectsModule, { checkProjectsGeometry } from './geometry/projects.mjs';
import { checkWorkbenchGeometry } from './geometry/workbench.mjs';

function validActivityMetric(compact = false) {
  return {
    header: { paddingTop: compact ? '16px' : '24px', paddingBottom: compact ? '12px' : '16px' },
    phone: compact,
    searchHeights: compact ? [44, 44] : [36, 36],
    filters: { gap: '12px', marginBottom: '0px' },
    segments: [{ gap: '2px', paddingTop: '2px', borderRadius: '8px' }],
    options: Array.from({ length: 8 }, () => ({
      height: compact ? 44 : 28, fontSize: '13px', paddingLeft: compact ? '4px' : '10px', paddingRight: compact ? '4px' : '10px', borderRadius: '6px',
    })),
    section: { borderRadius: '16px' },
    sectionHead: { height: compact ? 211 : 69, paddingTop: '16px', paddingBottom: '16px', paddingLeft: compact ? '16px' : '20px' },
    sectionTitle: { fontSize: '14px', lineHeight: '20px' },
    tableHead: { height: compact ? 0 : 40, fontSize: '12px' },
    firstTableHead: { paddingLeft: compact ? '16px' : '20px' },
    taskLink: { color: 'rgb(17, 24, 39)', textDecorationLine: 'none' },
    note: { paddingTop: '12px', paddingLeft: '20px', fontSize: '12px', lineHeight: '16px' },
    count: '2',
    rows: 2,
    rowHeights: [44, 46],
    times: ['今天 09:30', '昨天 16:40'],
    headers: ['什么时候', '谁', '做了什么', '哪件任务'],
    cards: Array.from({ length: 2 }, () => ({
      columns: compact ? 2 : 1, fields: 4, paddingTop: '8px', paddingLeft: '16px', clipped: false, controls: [44, 44],
    })),
  };
}

function validInboxMetric(compact = false) {
  const inset = compact ? '16px' : '24px';
  return {
    page: { paddingTop: '16px', rowGap: '16px', fontSize: '14px', lineHeight: '20px' },
    focus: { columns: 1, paddingTop: inset, paddingLeft: inset, rowGap: inset, borderRadius: '16px' },
    meta: { columnGap: '8px', rowGap: '8px' },
    kind: '等你答复这个问题',
    tone: 'personal',
    title: { fontSize: compact ? '20px' : '24px', lineHeight: compact ? '28px' : '33.6px', fontWeight: '600' },
    groups: [
      { rowGap: '8px', columns: 1, paddingLeft: inset, paddingTop: compact ? '16px' : '20px' },
      { rowGap: '8px', columns: 1 },
    ],
    headings: [{ fontSize: '16px', lineHeight: '20px', fontWeight: '500' }],
    basis: { paddingLeft: '16px' },
    links: Array.from({ length: 3 }, () => ({ columnGap: '8px', height: compact ? 44 : 20 })),
    clipped: false,
    obsolete: 0,
    titleText: '空状态要不要显示引导文案',
    labels: ['相关依据'],
    impact: '影响 3 项工作，包括空状态检查、订单页面联调收尾和业务验收。',
    basisItems: ['空状态检查', '最近一次汇报 · 2 天前'],
  };
}

function validProjectsMetric(compact = false) {
  return {
    forbidden: false,
    header: { paddingTop: compact ? '16px' : '24px', paddingBottom: compact ? '12px' : '16px' },
    lead: { marginBottom: '20px', fontSize: '14px', lineHeight: '20px', fontWeight: '500' },
    section: { borderRadius: '16px' },
    sectionHead: { height: 48, paddingLeft: '20px' },
    sectionTitle: { fontSize: '14px', lineHeight: '20px' },
    tableHead: { height: 40, fontSize: '12px' },
    firstTableHead: { paddingLeft: compact ? '16px' : '20px' },
    variant: 'full',
    summaries: ['共 14 件任务', '共 8 件任务', '共 7 件任务'],
    search: true,
    count: '3',
    rows: 3,
    headers: compact ? ['项目'] : ['项目', '进展摘要', '任务进度', '上次报告'],
    freshness: true,
  };
}

function validMembersMetric(compact = false) {
  return {
    header: { paddingTop: compact ? '16px' : '24px', paddingBottom: compact ? '12px' : '16px' },
    lead: { paddingTop: '8px', paddingLeft: '20px', gap: '8px', fontSize: '14px' },
    accessRows: 4,
    controls: [44, 44],
    cards: Array.from({ length: 8 }, () => ({ columns: 1, padding: '20px', gap: '8px', clipped: false })),
    section: { borderRadius: '16px' },
    sectionHead: { height: compact ? 61 : 48, paddingLeft: '20px' },
    sectionTitle: { fontSize: '16px', lineHeight: '20px' },
    tableHead: { height: compact ? 44.5 : 40, fontSize: '12px' },
    firstTableHead: { paddingLeft: compact ? '16px' : '20px' },
    avatar: { width: 28, height: 28 },
    who: { gap: '10px' },
    chip: { height: 22, fontSize: '12px', paddingLeft: '8px', gap: '6px', borderRadius: '6px' },
    navigation: { width: compact ? 0 : 36 },
    note: { paddingTop: '12px', paddingLeft: '20px', fontSize: '14px', lineHeight: '20px' },
    borderCollapse: 'collapse',
    fixedArrows: 0,
    count: '4',
    rows: 4,
    headers: compact
      ? ['成员', '小组 · 职责', '现在在做', '等本人处理的']
      : ['成员', '小组 · 职责', '现在在做', '参与工作的助手', '等本人处理的'],
  };
}

test('registered page modules match e2e/geometry/*.mjs (excluding shared.mjs) and derive registry lists without hardcoding', async () => {
  assertRegisteredModulesMatchDirectory(registeredPageModules);
  const discovered = discoverPageModuleNames();
  assert.ok(discovered.length > 0, 'expected page modules under e2e/geometry/');
  assert.deepEqual([...registeredPageModules].sort(), discovered);

  const modules = await loadPageModules(registeredPageModules);
  assert.equal(modules.length, registeredPageModules.length);
  for (let i = 0; i < registeredPageModules.length; i += 1) {
    assert.equal(modules[i].name, registeredPageModules[i], `module ${registeredPageModules[i]} should declare matching name`);
  }

  const expectedGeometryKeys = modules.filter((mod) => mod.reportKey).map((mod) => mod.reportKey);
  const expectedCanonicalKeys = modules.filter((mod) => mod.canonical).map((mod) => mod.canonical.reportKey);
  const expectedRouteActionKeys = modules.flatMap((mod) => Object.keys(mod.routeActions ?? {}));

  const registry = buildPageRegistry(modules);

  assert.ok(expectedGeometryKeys.length > 0);
  assert.ok(expectedCanonicalKeys.length > 0);
  assert.ok(expectedRouteActionKeys.length > 0);
  assert.deepEqual(
    registry.geometryModules.map((mod) => mod.reportKey),
    expectedGeometryKeys,
  );
  assert.deepEqual(
    registry.canonicalModules.map((mod) => mod.canonical.reportKey),
    expectedCanonicalKeys,
  );
  assert.deepEqual(
    [...registry.routeActions.keys()],
    expectedRouteActionKeys,
  );
});

test('assertRegisteredModulesMatchDirectory rejects unregistered files, missing files and duplicates', () => {
  const withoutInbox = registeredPageModules.filter((name) => name !== 'inbox');
  assert.throws(
    () => assertRegisteredModulesMatchDirectory(withoutInbox),
    /unregistered geometry modules in e2e\/geometry\/: inbox/,
  );

  assert.throws(
    () => assertRegisteredModulesMatchDirectory([...registeredPageModules, 'missing-page']),
    /registeredPageModules entries missing from e2e\/geometry\/: missing-page/,
  );

  assert.throws(
    () => assertRegisteredModulesMatchDirectory([...registeredPageModules, 'inbox']),
    /duplicate registered page modules: inbox/,
  );

  const tmpDir = mkdtempSync(path.join(os.tmpdir(), 'observer-geometry-dir-'));
  try {
    writeFileSync(path.join(tmpDir, 'shared.mjs'), 'export {};\n');
    writeFileSync(path.join(tmpDir, 'README.md'), '# docs\n');
    writeFileSync(path.join(tmpDir, 'alpha.mjs'), 'export default { name: "alpha" };\n');
    assertRegisteredModulesMatchDirectory(['alpha'], tmpDir);

    writeFileSync(path.join(tmpDir, 'unregistered.mjs'), 'export default { name: "unregistered" };\n');
    assert.throws(
      () => assertRegisteredModulesMatchDirectory(['alpha'], tmpDir),
      /unregistered geometry modules in e2e\/geometry\/: unregistered/,
    );
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('a newly registered page module plugs into geometry, route actions and canonical without runner edits', async () => {
  const modules = await loadPageModules(registeredPageModules);
  const synthetic = {
    name: 'synthetic-page',
    reportKey: 'syntheticGeometry',
    matches: (route) => route.name === 'synthetic',
    measure: async () => ({ height: 48 }),
    check: (metric) => (metric.height === 48 ? [] : ['synthetic height drifted']),
    routeActions: { synthetic: async () => {} },
    canonical: {
      reportKey: 'canonicalSyntheticRecords',
      route: { name: 'synthetic-canonical', path: '/synthetic', run: async () => {} },
    },
  };
  const validRouteNames = new Set([...allKnownRouteNames(), 'synthetic']);
  const registry = buildPageRegistry([...modules, synthetic], { validRouteNames });

  assert.equal(registry.geometryModules.at(-1)?.reportKey, 'syntheticGeometry');
  assert.equal(registry.canonicalModules.at(-1)?.canonical.reportKey, 'canonicalSyntheticRecords');
  assert.equal(registry.routeActions.has('synthetic'), true);
});

test('buildPageRegistry rejects duplicate names, keys, route actions and unknown route action keys', () => {
  assert.throws(() => buildPageRegistry([activityModule, activityModule]), /duplicate page module name/);
  assert.throws(() => buildPageRegistry([
    activityModule,
    { ...activityModule, name: 'activity-dup' },
  ]), /duplicate geometry reportKey/);
  assert.throws(() => buildPageRegistry([
    { name: 'a', routeActions: { workbench: async () => {} } },
    { name: 'b', routeActions: { workbench: async () => {} } },
  ]), /duplicate route action/);
  assert.throws(() => buildPageRegistry([
    { name: 'typo', routeActions: { 'nonexistent-route': async () => {} } },
  ]), /does not match any route in fullRoutes or variantRoutes/);
  assert.throws(() => buildPageRegistry([
    { name: 'a', canonical: { reportKey: 'same', route: { name: 'r1', path: '/1', run: async () => {} } } },
    { name: 'b', canonical: { reportKey: 'same', route: { name: 'r2', path: '/2', run: async () => {} } } },
  ]), /duplicate canonical reportKey/);
});

test('demo-organization-check runs instead of silently exiting 0 when invoked through a symlinked directory', () => {
  const e2eDir = path.dirname(fileURLToPath(import.meta.url));
  const observerRoot = path.resolve(e2eDir, '..');
  const scriptPath = path.join(e2eDir, 'demo-organization-check.mjs');
  const tmpDir = mkdtempSync(path.join(os.tmpdir(), 'observer-e2e-symlink-'));
  try {
    const symlinkObserver = path.join(tmpDir, 'linked-observer');
    symlinkSync(observerRoot, symlinkObserver, 'dir');
    const symlinkScript = path.join(symlinkObserver, 'e2e', 'demo-organization-check.mjs');

    assert.equal(
      isDirectEntrypoint(symlinkScript, pathToFileURL(scriptPath).href),
      true,
      'realpath comparison should recognize symlinked invocation paths',
    );

    const blockingFile = path.join(tmpDir, 'not-a-dir');
    writeFileSync(blockingFile, 'block mkdir before launching browser');
    const result = spawnSync(process.execPath, [symlinkScript], {
      cwd: observerRoot,
      env: { ...process.env, OBSERVER_EVIDENCE_DIR: path.join(blockingFile, 'evidence') },
      encoding: 'utf8',
      timeout: 15_000,
    });

    assert.equal(result.error, undefined, `unexpected spawn error: ${result.error}`);
    assert.notEqual(
      result.status,
      0,
      'invoking demo-organization-check.mjs via a symlinked directory must not silently exit 0',
    );
    assert.match(
      result.stderr,
      /ENOTDIR|EEXIST/,
      `expected runner mkdir failure proving entrypoint executed; stderr was:\n${result.stderr}`,
    );
    assert.match(
      result.stderr,
      /runDemoOrganizationCheck/,
      `expected stack trace inside runDemoOrganizationCheck; stderr was:\n${result.stderr}`,
    );
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('route matchers target only the applicable pages and authorized variants', () => {
  assert.equal(activityModule.matches({ name: 'activity-development' }), true);
  assert.equal(activityModule.matches({ name: 'activity-requests' }), true);
  assert.equal(activityModule.matches({ name: 'activity-partial' }), true);
  assert.equal(activityModule.matches({ name: 'inbox' }), false);

  assert.equal(inboxModule.matches({ name: 'inbox' }), true);
  assert.equal(inboxModule.matches({ name: 'inbox-canonical' }), false);

  assert.equal(projectsModule.matches({ name: 'projects' }), true);
  assert.equal(projectsModule.matches({ name: 'projects-canonical' }), true);
  assert.equal(projectsModule.matches({ name: 'project-overview' }), false);

  assert.equal(membersModule.matches({ name: 'members' }), false);
  assert.equal(membersModule.matches({ name: 'members-chooser' }), false);
  assert.equal(membersModule.matches({ name: 'members-canonical' }), true);
});

test('workbench geometry check passes on valid metrics and fails on 1px or layout drift', () => {
  const row = { columns: 2, gap: '24px', padding: '20px 0px', nameSize: '22px', links: [20, 48], clipped: false };
  const desktop = { titleSize: '22px', titleLeading: '28px', panelRadius: '16px', rows: [row], overflow: false };
  const compact = { ...row, columns: 1, gap: '0px', padding: '8px 0px', links: [48, 48] };
  checkWorkbenchGeometry(desktop, 1440);
  checkWorkbenchGeometry({ ...desktop, rows: [compact] }, 390);
  assert.throws(() => checkWorkbenchGeometry({ ...desktop, titleSize: '23px' }, 1440));
  assert.throws(() => checkWorkbenchGeometry({ ...desktop, rows: [{ ...row, gap: '25px' }] }, 1440));
  assert.throws(() => checkWorkbenchGeometry({ ...desktop, rows: [compact] }, 1440));
  assert.throws(() => checkWorkbenchGeometry(desktop, 390));
  assert.throws(() => checkWorkbenchGeometry({ ...desktop, rows: [{ ...compact, links: [43, 48] }] }, 390));
  assert.throws(() => checkWorkbenchGeometry({ ...desktop, rows: [{ ...compact, clipped: true }] }, 390));
  assert.throws(() => checkWorkbenchGeometry({ ...desktop, overflow: true }, 1440));
});

test('activity geometry check passes on valid metrics and catches 1-unit mutations', () => {
  assert.deepEqual(checkActivityGeometry(validActivityMetric(false), false), []);
  assert.deepEqual(checkActivityGeometry(validActivityMetric(true), true), []);

  const badHead = validActivityMetric(false);
  badHead.sectionHead.paddingTop = '15px';
  assert.match(checkActivityGeometry(badHead, false)[0], /section heading top padding/);
  const clippedHead = validActivityMetric(true);
  clippedHead.sectionHead.clipped = true;
  assert.match(checkActivityGeometry(clippedHead, true)[0], /section heading is clipped/);

  const failedRead = {
    ...validActivityMetric(true), variant: 'partial', readFailed: true, retryHeight: 44, filters: null, searchHeights: [],
    segments: [], options: [], headers: [], count: null, rows: 0, cards: [], rowHeights: [], times: [], taskLink: null,
    tableHead: null, firstTableHead: null,
  };
  assert.deepEqual(checkActivityGeometry(failedRead, true), []);
  assert.match(checkActivityGeometry({ ...failedRead, retryHeight: 43 }, true)[0], /retry target below 44px/);
  assert.match(checkActivityGeometry({ ...failedRead, rows: 1 }, true)[0], /failed activity read/);

  const badTime = validActivityMetric(false);
  badTime.times = ['今天 09:30:12'];
  assert.match(checkActivityGeometry(badTime, false)[0], /seconds remain/);

  const badRow = validActivityMetric(false);
  badRow.rowHeights = [47];
  assert.match(checkActivityGeometry(badRow, false)[0], /activity rows exceed 46px/);

  const badCard = validActivityMetric(true);
  badCard.cards[1].controls[0] = 43;
  assert.match(checkActivityGeometry(badCard, true)[0], /target below 44px/);
  const hiddenField = validActivityMetric(true);
  hiddenField.cards[0].fields = 3;
  assert.match(checkActivityGeometry(hiddenField, true)[0], /visible fields/);

  const badLink = validActivityMetric(false);
  badLink.taskLink.color = 'rgb(0, 0, 0)';
  assert.match(checkActivityGeometry(badLink, false)[0], /task link colour/);
});

test('inbox geometry check passes on valid metrics and catches 1-unit mutations', () => {
  assert.deepEqual(checkInboxGeometry(validInboxMetric(false), false), []);
  assert.deepEqual(checkInboxGeometry(validInboxMetric(true), true), []);

  assert.match(checkInboxGeometry({ ...validInboxMetric(), tone: 'normal' }, false)[0], /ownership unclear/);
  const badGap = validInboxMetric(false);
  badGap.focus.rowGap = '25px';
  assert.match(checkInboxGeometry(badGap, false)[0], /decision gap: expected 24, got 25px/);
  const tooSmall = validInboxMetric(true);
  tooSmall.links[1].height = 43;
  assert.match(checkInboxGeometry(tooSmall, true)[0], /link height/);
  assert.match(checkInboxGeometry({ ...validInboxMetric(), obsolete: 1 }, false)[0], /duplicate queue/);
  assert.match(checkInboxGeometry({ ...validInboxMetric(), titleText: '其他决定' }, false)[0], /question was replaced/);
  assert.match(checkInboxGeometry({ ...validInboxMetric(), basisItems: [] }, false)[0], /decision basis/);
});

test('projects geometry check passes on valid metrics and catches 1-unit mutations', () => {
  assert.deepEqual(checkProjectsGeometry(validProjectsMetric(false), false), []);
  assert.deepEqual(checkProjectsGeometry(validProjectsMetric(true), true), []);
  assert.deepEqual(checkProjectsGeometry({ variant: 'restricted', forbidden: true, rows: 0 }, false), []);
  assert.match(checkProjectsGeometry({ variant: 'restricted', forbidden: true, rows: 1 }, false)[0], /restricted projects/);
  assert.match(checkProjectsGeometry({ ...validProjectsMetric(), lead: null }, false)[0], /got undefined/);

  const missingProgress = validProjectsMetric(false);
  missingProgress.headers = ['项目', '进展摘要', '上次报告'];
  assert.match(checkProjectsGeometry(missingProgress, false)[0], /project table headings differ/);

  const badTableHead = validProjectsMetric(false);
  badTableHead.tableHead.height = 41;
  assert.match(checkProjectsGeometry(badTableHead, false)[0], /project table heading height: expected 40, got 41/);

  const noFreshness = validProjectsMetric(false);
  noFreshness.freshness = false;
  assert.match(checkProjectsGeometry(noFreshness, false)[0], /freshness badge is missing/);
});

test('members geometry check passes on valid metrics and catches 1-unit mutations', () => {
  assert.deepEqual(checkMembersGeometry(validMembersMetric(false), false), []);
  assert.deepEqual(checkMembersGeometry(validMembersMetric(true), true), []);

  const poorTarget = validMembersMetric(true);
  poorTarget.controls[0] = 43;
  assert.match(checkMembersGeometry(poorTarget, true)[0], /control below 44px/);
  const clipped = validMembersMetric(true);
  clipped.cards[1].clipped = true;
  assert.match(checkMembersGeometry(clipped, true)[0], /card text is clipped/);

  const badArrow = validMembersMetric(false);
  badArrow.navigation.width = 37;
  assert.match(checkMembersGeometry(badArrow, false)[0], /members navigation column width: expected 36, got 37/);

  const badBorder = validMembersMetric(false);
  badBorder.borderCollapse = 'separate';
  assert.match(checkMembersGeometry(badBorder, false)[0], /members table border model: separate/);

  const badFixed = validMembersMetric(false);
  badFixed.fixedArrows = 1;
  assert.match(checkMembersGeometry(badFixed, false)[0], /fixed cells: 1/);
});

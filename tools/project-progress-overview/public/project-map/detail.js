/**
 * Work item details for the project map: the facts shown in the detail popup, and the dependency chain used to highlight a
 * card's upstream and downstream. Both are pure functions of the model (a snapshot plus the display configuration), so what a
 * popup says can be tested without a browser. Everything shown comes from the snapshot, which comes from the official awr
 * commands; fields they do not provide are listed as unavailable, never guessed.
 */
(function (root) {
  'use strict';

  const commonJS = typeof module !== 'undefined' && module.exports;
  const kitLib = commonJS ? require('./svgkit.js') : root.AWR_PROJECT_MAP.svgkit;
  const modelLib = commonJS ? require('./model.js') : root.AWR_PROJECT_MAP.model;
  const viewsLib = commonJS ? require('./views.js') : root.AWR_PROJECT_MAP.views;
  const { esc, compare } = kitLib;

  const DAY_MS = 86400000;

  /** Declared prerequisites and dependents of every item, from the snapshot's edges (not only the drawn ones). */
  function dependencyIndex(model) {
    const up = new Map();
    const down = new Map();
    for (const node of model.nodes.values()) {
      up.set(node.id, [...node.deps]);
      if (!down.has(node.id)) down.set(node.id, []);
    }
    for (const node of model.nodes.values()) for (const d of node.deps) if (down.has(d)) down.get(d).push(node.id);
    for (const list of down.values()) list.sort(compare);
    return { up, down };
  }

  function reach(start, graph) {
    const seen = new Set();
    const stack = [start];
    while (stack.length) {
      for (const next of graph.get(stack.pop()) || []) {
        if (!seen.has(next) && next !== start) { // an item is never its own upstream, even in a dependency cycle
          seen.add(next);
          stack.push(next);
        }
      }
    }
    return seen;
  }

  /** All upstream and downstream items of `key`, through every level. */
  function neighborhood(model, key, index = dependencyIndex(model)) {
    return { up: reach(key, index.up), down: reach(key, index.down) };
  }

  /** The facts of one item. `t` is only used for the lane name. */
  function detailData(model, key, t, index = dependencyIndex(model)) {
    const node = model.nodes.get(key);
    const raw = model.raw.get(key);
    if (!node || !raw) return null;
    const { meta, cfg } = model;
    const lane = cfg.overview.lanes.find((l) => l.id === node.lane);
    const brief = (k) => {
      const n = model.nodes.get(k);
      return { key: k, short: n.short, title: n.title, vis: n.vis, status: n.status, lifecycle: n.lifecycle };
    };
    const around = neighborhood(model, key, index);
    const cancelledAbove = [...around.up].filter((k) => model.nodes.get(k).vis === 'cancelled').sort(compare);
    const sessions = meta.sessions.filter((s) => s.work_key === key)
      .map((s) => ({ id: s.id, agent: s.agent_id, status: s.status, startedAt: s.started_at, lastEventAt: s.last_event_at }));
    const related = new Set([key, raw.id, ...raw.claims.map((c) => c.id), ...sessions.map((s) => s.id)]);
    const findings = model.snapshot.doctor.findings.filter((f) => related.has(f.object_id))
      .map((f) => ({ code: f.code, severity: f.severity, kind: f.object_kind, message: f.message }));
    return {
      key,
      short: node.short,
      title: node.title,
      status: node.status,
      ...(raw.source_status ? { sourceStatus: raw.source_status } : {}),
      vis: node.vis,
      lane: lane ? modelLib.laneName(lane, t) : node.lane,
      milestone: node.milestone,
      priority: node.priority,
      priorityKnown: !model.snapshot.unavailable.some((u) => u.field === 'node.priority'),
      goalTitles: (node.goals || []).map((id) => (meta.goals[id] && meta.goals[id].title) || id),
      goalKnown: !model.snapshot.unavailable.some((u) => u.field === 'node.goal'),
      owner: node.owner,
      ready: raw.ready,
      archived: raw.archived,
      lifecycle: node.lifecycle,
      followUp: node.followUp,
      blocker: raw.blocker,
      nextAction: raw.next_action,
      waits: raw.waits.map((w) => ({ kind: w.kind, summary: w.summary, release: w.release_condition })),
      diagnostics: raw.diagnostics.map((d) => ({ code: d.code, detail: d.detail, work: d.work_item_key })),
      claims: raw.claims.map((c) => ({ agent: c.agent_id, session: c.session_id, acquiredAt: c.acquired_at, expiresAt: c.expires_at })),
      lastEventAt: raw.last_event_at,
      idleDays: node.idle,
      generatedAt: meta.generated_at,
      prerequisites: (index.up.get(key) || []).map(brief),
      dependents: (index.down.get(key) || []).map(brief),
      upstream: around.up.size,
      downstream: around.down.size,
      stuck: meta.stuck.has(key),
      cancelledAbove,
      sessions,
      findings,
      gaps: model.snapshot.unavailable.filter((u) => u.field.startsWith('node.')),
    };
  }

  /** The popup body as HTML (all text escaped). `t` is the language function. */
  function renderDetail(d, t, gapReason, { productOnly = false, timeZone } = {}) {
    const stamp = (ms) => Number.isFinite(ms) ? viewsLib.formatTime(ms, { timeZone }) : '—';
    const badge = (vis, label) => `<span class="pm-badge" data-vis="${esc(vis)}">${esc(label)}</span>`;
    const jump = (n) => `<li><button type="button" class="pm-link" data-pm-jump="${esc(n.key)}">${productOnly ? '' : `<code>${esc(n.short)}</code> `}<span class="pm-link-title">${esc(n.title)}</span> ${badge(n.vis, modelLib.statusLabel(n, t))}</button></li>`;
    const section = (title, body) => `<section class="pm-d-sec"><h3>${esc(title)}</h3>${body}</section>`;
    const row = (label, value) => `<dt>${esc(label)}</dt><dd>${value}</dd>`;
    const list = (items) => `<ul class="pm-d-list">${items.join('')}</ul>`;
    const none = `<p class="pm-d-none">${esc(t('map.detail.none'))}</p>`;

    const parts = [];
    const flags = [badge(d.vis, productOnly ? t(`map.status.${d.vis}`) : modelLib.statusLabel(d, t))];
    if (d.stuck) flags.push(`<span class="pm-badge pm-warn">${esc(t('map.detail.stuck'))}</span>`);
    if (d.archived && (productOnly || !d.lifecycle)) flags.push(`<span class="pm-badge">${esc(t('map.detail.archived'))}</span>`);
    parts.push(`<header class="pm-d-head"><div class="pm-d-key">${productOnly ? '' : `<code>${esc(d.key)}</code> `}${flags.join(' ')}</div><h2 id="pm-drawer-title">${esc(d.title)}</h2></header>`);
    if (!productOnly && d.followUp) parts.push(`<p>${esc(t(`map.follow_up.${d.followUp}`))}</p>`);

    const last = Number.isFinite(d.lastEventAt)
      ? t('map.detail.last_value', { time: stamp(d.lastEventAt), days: Math.max(0, Math.round((d.generatedAt - d.lastEventAt) / DAY_MS)) })
      : t('map.detail.never');
    parts.push(section(t('map.detail.summary'), `<dl class="pm-d-grid">${[
      row(t('map.detail.status'), productOnly ? esc(t(`map.status.${d.vis}`)) : `<code>${esc(d.status)}</code>`),
      row(t('map.detail.ready'), esc(t(typeof d.ready === 'boolean' ? (d.ready ? 'map.detail.ready_yes' : 'map.detail.ready_no') : 'map.detail.unset'))),
      row(t('map.detail.lane'), esc(d.lane)),
      row(t('map.detail.milestone'), d.milestone ? esc(d.milestone) : `<span class="pm-d-none">${esc(t('map.detail.unset'))}</span>`),
      ...(d.goalKnown ? [row(t('map.detail.goal'), d.goalTitles.length ? esc(d.goalTitles.join(t('map.join.list'))) : `<span class="pm-d-none">${esc(t('map.detail.unset'))}</span>`)] : []),
      ...(d.priorityKnown ? [row(t('map.detail.priority'), d.priority ? esc(d.priority) : `<span class="pm-d-none">${esc(t('map.detail.unset'))}</span>`)] : []),
      row(t('map.detail.owner'), d.owner ? esc(d.owner) : `<span class="pm-d-none">${esc(t('map.detail.unset'))}</span>`),
      row(t('map.detail.last'), esc(last)),
      row(t('map.detail.chain'), esc(t('map.detail.chain_value', { up: d.upstream, down: d.downstream }))),
    ].join('')}</dl>`));

    if (d.stuck) {
      parts.push(section(t('map.detail.stuck'), `<p>${esc(t('map.detail.stuck_text'))}</p>`
        + (!productOnly && d.cancelledAbove.length ? `<p>${esc(t('map.detail.stuck_behind', { keys: d.cancelledAbove.join(t('map.join.list')) }))}</p>` : '')));
    }
    if (d.blocker) parts.push(section(t('map.detail.blocker'), `<p>${esc(d.blocker)}</p>`));
    if (d.nextAction) parts.push(section(t('map.detail.next_action'), `<p>${esc(d.nextAction)}</p>`));
    if (d.waits.length) {
      parts.push(section(t('map.detail.waits'), list(d.waits.map((w) => `<li><code>${esc(w.kind)}</code> ${esc(w.summary)}<br><small>${esc(w.release)}</small></li>`))));
    }
    if (!productOnly && d.diagnostics.length) {
      parts.push(section(t('map.detail.diagnostics'), list(d.diagnostics.map((x) => `<li><code>${esc(x.code)}</code> ${esc(x.detail)}${x.work && x.work !== d.key ? ` <small>${esc(t('map.detail.on', { key: x.work }))}</small>` : ''}</li>`))));
    }
    parts.push(section(t('map.detail.claims'), d.claims.length
      ? list(d.claims.map((c) => {
        if (productOnly) return `<li>${esc(c.agent)}</li>`;
        let expiry = t('map.detail.unset');
        if (c.expiresAt === null) expiry = t('map.detail.no_expiry');
        else if (Number.isFinite(c.expiresAt)) expiry = stamp(c.expiresAt);
        return `<li><code>${esc(c.agent)}</code> · <code>${esc(c.session)}</code><br><small>${esc(t('map.detail.acquired'))} ${esc(stamp(c.acquiredAt))} · ${esc(t('map.detail.expires'))} ${esc(expiry)}</small></li>`;
      }))
      : none));
    parts.push(section(t('map.detail.needs', { count: d.prerequisites.length }), d.prerequisites.length ? list(d.prerequisites.map(jump)) : none));
    parts.push(section(t('map.detail.unlocks', { count: d.dependents.length }), d.dependents.length ? list(d.dependents.map(jump)) : none));
    if (!productOnly && d.sessions.length) {
      parts.push(section(t('map.detail.sessions'), list(d.sessions.map((x) => `<li><code>${esc(x.agent)}</code> <code>${esc(x.id)}</code> <span class="pm-badge">${esc(x.status)}</span><br><small>${esc(t('map.detail.started'))} ${esc(stamp(x.startedAt))} · ${esc(t('map.detail.last_event'))} ${x.lastEventAt ? esc(stamp(x.lastEventAt)) : '—'}</small></li>`))));
    }
    if (!productOnly && d.findings.length) {
      parts.push(section(t('map.detail.findings'), list(d.findings.map((f) => `<li><code>${esc(f.code)}</code> <small>${esc(f.severity)}</small> ${esc(f.message)}</li>`))));
    }
    const copyKey = `<button type="button" data-pm-action="copy-key">${esc(t('map.detail.copy_key'))}</button>`;
    if (!productOnly) {
      parts.push(section(t('map.detail.gaps'), `<p class="pm-d-note">${esc(t('map.detail.gaps_text'))}</p>${list(d.gaps.map((g) => `<li><code>${esc(g.field)}</code>: ${esc(gapReason(g))}</li>`))}`));
    }
    const copyCommand = `<button type="button" data-pm-action="copy-command">${esc(t('map.detail.copy_command'))}</button>`;
    parts.push(`<footer class="pm-d-actions"><button type="button" class="pm-btn-solid" data-pm-action="reveal">${esc(t('map.detail.reveal'))}</button>${productOnly ? '' : copyKey + copyCommand}<span class="pm-d-status" data-pm-status-line role="status" aria-live="polite"></span></footer>`);
    return parts.join('');
  }

  /** The awr command that shows this item, for copying. */
  const commandFor = (key) => `awr work show ${/^[A-Za-z0-9_.:#/-]+$/.test(key) ? key : `'${key.replace(/'/g, "'\\''")}'`}`;

  function guidanceFrom(data) {
    const g = data && data.guidance;
    if (!g || typeof g !== 'object' || Array.isArray(g)) return null;
    return g;
  }

  function field(label, value, t) {
    const text = value == null || value === '' ? '' : String(value);
    return `<dt>${esc(label)}</dt><dd>${text ? esc(text) : `<span class="pm-d-none">${esc(t('map.detail.unset'))}</span>`}</dd>`;
  }

  function stringLines(value) {
    if (!Array.isArray(value)) return [];
    return value.map((item) => (typeof item === 'string' ? item : '')).filter(Boolean);
  }

  function reasonLines(value) {
    if (!Array.isArray(value)) return [];
    const lines = [];
    for (const item of value) {
      if (typeof item === 'string') {
        if (item) lines.push(item);
        continue;
      }
      if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
      const code = typeof item.code === 'string' ? item.code : '';
      const basis = typeof item.basis === 'string' ? item.basis : '';
      const text = [code, basis].filter(Boolean).join(' · ');
      if (text) lines.push(text);
    }
    return lines;
  }

  /**
   * Live `work prepare --response-view action` card. Snapshot facts stay in `renderDetail`;
   * empty prepare fields stay blank and are never filled from the snapshot. Guidance is
   * shown even when the CLI exits with ContextIncomplete. The error code is shown only
   * when there is no guidance payload.
   */
  function renderPrepare(envelope, t) {
    const data = envelope && envelope.data && typeof envelope.data === 'object' && !Array.isArray(envelope.data)
      ? envelope.data : null;
    const g = guidanceFrom(data);
    const parts = [
      `<h3>${esc(t('map.prepare.title'))}</h3>`,
      `<p class="pm-d-note">${esc(t('map.prepare.not_completion'))}</p>`,
    ];
    if (g) {
      parts.push(`<dl class="pm-d-grid">${[
        field(t('map.prepare.when'), g.when, t),
        field(t('map.prepare.basis'), g.basis, t),
        field(t('map.prepare.next'), g.next_action, t),
        field(t('map.prepare.recheck'), g.recheck, t),
      ].join('')}</dl>`);
    } else if (envelope && envelope.error && envelope.error.code) {
      parts.push(`<p class="pm-d-none">${esc(String(envelope.error.code))}</p>`);
    } else {
      parts.push(`<p class="pm-d-none">${esc(t('map.prepare.missing'))}</p>`);
    }
    return `<section class="pm-d-sec" data-pm-prepare-card>${parts.join('')}</section>`;
  }

  /**
   * Live `work assess` card. Snapshot facts stay in `renderDetail`. Intensity,
   * admission gaps and required actions are management obligations, not completion
   * or a grant to execute. Query parameters cannot add `--explain` or run work manage.
   */
  function renderAssess(envelope, t) {
    const data = envelope && envelope.data && typeof envelope.data === 'object' && !Array.isArray(envelope.data)
      ? envelope.data : null;
    const decision = data && data.decision && typeof data.decision === 'object' && !Array.isArray(data.decision)
      ? data.decision : null;
    const listed = (title, items) => `<h3>${esc(title)}</h3><ul class="pm-d-list">${items.map((item) => `<li><code>${esc(item)}</code></li>`).join('')}</ul>`;
    const parts = [
      `<h3>${esc(t('map.assess.title'))}</h3>`,
      `<p class="pm-d-note">${esc(t('map.assess.not_completion'))}</p>`,
    ];
    if (decision || (data && (data.next_action || data.observation_basis || (Array.isArray(data.admission_gaps) && data.admission_gaps.length)))) {
      parts.push(`<dl class="pm-d-grid">${[
        field(t('map.assess.mode'), decision && decision.mode, t),
        field(t('map.assess.admission'), decision && decision.execution_admission, t),
        field(t('map.assess.policy'), decision && decision.completion_policy, t),
        field(t('map.assess.next'), data && data.next_action, t),
        field(t('map.assess.basis'), data && data.observation_basis, t),
      ].join('')}</dl>`);
      const gaps = stringLines(data && data.admission_gaps);
      const reasons = reasonLines(decision && decision.reasons);
      const unknown = stringLines(decision && decision.unknown_observations);
      const required = stringLines(decision && decision.required_actions);
      if (gaps.length) parts.push(listed(t('map.assess.gaps'), gaps));
      if (reasons.length) parts.push(listed(t('map.assess.reasons'), reasons));
      if (unknown.length) parts.push(listed(t('map.assess.unknown'), unknown));
      if (required.length) parts.push(listed(t('map.assess.required'), required));
    } else if (envelope && envelope.error && envelope.error.code) {
      parts.push(`<p class="pm-d-none">${esc(String(envelope.error.code))}</p>`);
    } else {
      parts.push(`<p class="pm-d-none">${esc(t('map.assess.missing'))}</p>`);
    }
    return `<section class="pm-d-sec" data-pm-assess-card>${parts.join('')}</section>`;
  }

  /**
   * Live `work show` priority for older snapshots that still list `node.priority`
   * as unavailable. When every graph node reports priority, `renderDetail` shows
   * it from the snapshot and the interactive layer skips this overlay.
   * Query parameters cannot add `--cached`, `--source-sha` or `--branch`.
   */
  function renderPriority(envelope, t) {
    const data = envelope && envelope.data && typeof envelope.data === 'object' && !Array.isArray(envelope.data)
      ? envelope.data : null;
    const work = data && data.work && typeof data.work === 'object' && !Array.isArray(data.work)
      ? data.work : null;
    const parts = [
      `<h3>${esc(t('map.show.title'))}</h3>`,
      `<p class="pm-d-note">${esc(t('map.show.note'))}</p>`,
    ];
    if (work && Object.prototype.hasOwnProperty.call(work, 'priority')) {
      const text = work.priority == null || work.priority === '' ? '' : String(work.priority);
      parts.push(`<dl class="pm-d-grid"><dt>${esc(t('map.show.value'))}</dt><dd>${text ? esc(text) : `<span class="pm-d-none">${esc(t('map.detail.unset'))}</span>`}</dd></dl>`);
    } else if (envelope && envelope.error && envelope.error.code) {
      parts.push(`<p class="pm-d-none">${esc(String(envelope.error.code))}</p>`);
    } else {
      parts.push(`<p class="pm-d-none">${esc(t('map.show.missing'))}</p>`);
    }
    return `<section class="pm-d-sec" data-pm-priority-card>${parts.join('')}</section>`;
  }

  const ACTION_QUEUES = [
    ['current', 'map.action.queue_current', 'current_total'],
    ['ready', 'map.action.queue_ready', 'ready_count'],
    ['waiting', 'map.action.queue_waiting', 'waiting_count'],
    ['blocked', 'map.action.queue_blocked', 'blocked_count'],
  ];

  /** Check the full snapshot, including tasks beyond the five-item queue samples. */
  function followUps(model, data, t) {
    if (!model || !data) return '';
    if (data.project_id !== model.meta.project.id || data.project_revision !== model.meta.revision) {
      return `<p class="pm-d-note">${esc(t('map.follow_up.refresh'))}</p>`;
    }
    const delayed = data.interrupted_sessions?.resumable_later;
    const later = new Set(Array.isArray(delayed) ? delayed.map((s) => s?.work_key) : []);
    const tasks = [...model.nodes.values()].filter((n) => n.followUp && (n.live || !later.has(n.id)))
      .sort((a, b) => (b.idle ?? -1) - (a.idle ?? -1) || compare(a.id, b.id));
    if (!tasks.length) return '';
    const row = (n) => {
      const note = [t(`map.follow_up.${n.followUp}`)];
      if (n.idle !== null && n.idle >= model.cfg.stale_days) note.push(t('map.follow_up.idle', { days: Math.floor(n.idle) }));
      if (n.live) note.push(t('map.follow_up.claimant', { name: model.meta.claims[n.id] }));
      else if (n.owner) note.push(t('map.follow_up.owner', { name: n.owner }));
      return `<button type="button" class="pm-link" data-pm-queue-key="${esc(n.id)}"><strong>${esc(n.title)}</strong><span class="pm-action-next">${esc(note.join(' · '))}</span></button>`;
    };
    const more = tasks.length > 1 ? `<details><summary>${esc(t('map.follow_up.more', { count: tasks.length - 1 }))}</summary>${tasks.slice(1).map(row).join('')}</details>` : '';
    return `<section class="pm-action-queue" data-pm-follow-up><h3>${esc(t('map.follow_up.title', { count: tasks.length }))}</h3>${row(tasks[0])}${more}</section>`;
  }

  /**
   * Live `status --view action` board. Snapshot graphs stay in the other tabs.
   * Queue buckets are navigation, not authorization, completion or a live process probe.
   * Query parameters cannot add `--branch`, `--source-sha`, `--queue` or `--explain`, or run work manage.
   */
  function renderActionBoard(envelope, t, model) {
    const data = envelope && envelope.data && typeof envelope.data === 'object' && !Array.isArray(envelope.data)
      ? envelope.data : null;
    const parts = [
      `<header class="pm-action-head"><h2 class="pm-sr">${esc(t('map.action.title'))}</h2>`,
      followUps(model, data, t),
      `<p class="pm-d-note">${esc(t('map.action.not_authorization'))}</p>`,
    ];
    const g = guidanceFrom(data);
    if (g) {
      parts.push(`<details><summary>${esc(t('map.action.guidance'))}</summary><dl class="pm-d-grid">${[
        field(t('map.action.when'), g.when, t),
        field(t('map.action.basis'), g.basis, t),
        field(t('map.action.next'), g.next_action, t),
        field(t('map.action.recheck'), g.recheck, t),
      ].join('')}</dl></details>`);
    } else if (envelope && envelope.error && envelope.error.code) {
      parts.push(`<p class="pm-d-none">${esc(String(envelope.error.code))}</p>`);
    } else if (!data) {
      parts.push(`<p class="pm-d-none">${esc(t('map.action.missing'))}</p>`);
    }
    parts.push('</header>');
    if (data) {
      const omitted = data.omissions && typeof data.omissions === 'object' && !Array.isArray(data.omissions)
        ? data.omissions : {};
      parts.push('<div class="pm-action-cols">');
      for (const [queue, label, totalKey] of ACTION_QUEUES) {
        const items = Array.isArray(data[queue]) ? data[queue] : [];
        const total = Number(data[totalKey]);
        const shown = Number.isFinite(total) ? total : items.length;
        const extra = Number(omitted[queue]) || 0;
        const list = items.map((item) => {
          if (!item || typeof item !== 'object' || Array.isArray(item)) return '';
          const key = typeof item.key === 'string' ? item.key : '';
          if (!/^[A-Za-z0-9_.:#/-]{1,200}$/.test(key)) return '';
          const title = typeof item.title === 'string' ? item.title : '';
          const next = Array.isArray(item.codes) && item.codes.includes('workstream_paused') ? t('map.lifecycle.paused')
            : item.handoff_available === true ? t('map.follow_up.handoff')
            : typeof item.next_action === 'string' ? item.next_action : '';
          return `<li><button type="button" class="pm-action-item" data-pm-queue-key="${esc(key)}" tabindex="0"><span class="pm-action-key"><code>${esc(key)}</code></span><span class="pm-action-title">${esc(title)}</span><span class="pm-action-next">${esc(next)}</span></button></li>`;
        }).filter(Boolean).join('');
        parts.push(`<section class="pm-action-queue" data-queue="${queue}"><h3>${esc(t(label, { count: String(shown) }))}</h3>`
          + (list ? `<ul class="pm-action-list">${list}</ul>` : `<p class="pm-d-none">${esc(t('map.action.empty'))}</p>`)
          + (extra > 0 ? `<p class="pm-action-more">${esc(t('map.action.more', { count: String(extra) }))}</p>` : '')
          + '</section>');
      }
      parts.push('</div>');
    }
    return `<section class="pm-action-board" data-pm-action-board>${parts.join('')}</section>`;
  }

  const api = { dependencyIndex, neighborhood, detailData, renderDetail, renderPrepare, renderAssess, renderPriority, renderActionBoard, commandFor };
  if (commonJS) module.exports = api;
  else {
    root.AWR_PROJECT_MAP = root.AWR_PROJECT_MAP || {};
    root.AWR_PROJECT_MAP.detail = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);

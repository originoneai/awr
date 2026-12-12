/**
 * Project-map page assembly: the daily action board, the three SVG views, the data table and the notes, both as parts for the Project Progress Overview page and
 * as one self-contained HTML document for the static export.
 *
 * `renderProjectMap(snapshot, config, {t, lang, interactive, runtime})` is a pure function: the same arguments always give
 * the same bytes. Without `runtime` the document has inline SVG and inline CSS, no script, no external request and no font
 * download; the tabs are CSS-only radio buttons, so the file also works offline and in a mail attachment. With `runtime`
 * (the module sources and stylesheet of the interaction layer plus the messages) the same document also carries the
 * interactive layer inline: details panel, folding, highlighting, search and zoom. The static markup stays in the file, so
 * a viewer that does not run scripts still shows everything.
 */
(function (root) {
  'use strict';

  const commonJS = typeof module !== 'undefined' && module.exports;
  const kitLib = commonJS ? require('./svgkit.js') : root.AWR_PROJECT_MAP.svgkit;
  const modelLib = commonJS ? require('./model.js') : root.AWR_PROJECT_MAP.model;
  const viewsLib = commonJS ? require('./views.js') : root.AWR_PROJECT_MAP.views;
  const { esc, compare } = kitLib;

  const VIEW_IDS = ['overview', 'mainline', 'explore'];

  /** Standalone-document styles. The Project Progress Overview page uses its own stylesheet and only embeds the parts. */
  const CSS = `
:root{color-scheme:light dark;--bg:#f2f5fb;--ink:#1d1d1f;--muted:#6e6e73;--faint:#86868b;--line:rgba(0,0,0,.1);--panel:#fff;--chip:#fff;--accent:#0a5cff;--shadow:0 10px 30px rgba(13,48,120,.12);--scroll:#e9eff9}
@media (prefers-color-scheme:dark){:root{--bg:#10131a;--ink:#eceef2;--muted:#a3a8b3;--faint:#8b909c;--line:rgba(255,255,255,.14);--panel:#1b2030;--chip:#1b2030;--accent:#7fb0ff;--shadow:0 10px 30px rgba(0,0,0,.45);--scroll:#1b2030}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--ink);font:14px/1.55 -apple-system,BlinkMacSystemFont,"SF Pro Text","Segoe UI","PingFang SC","Microsoft YaHei",sans-serif}
.top{display:flex;flex-wrap:wrap;gap:16px 28px;align-items:center;justify-content:space-between;padding:22px max(16px,3vw) 8px}
.brand{display:flex;gap:14px;align-items:center;min-width:0}
.badge{flex:none;width:44px;height:44px;border-radius:13px;background:linear-gradient(135deg,#57b8ff,#0a5cff);color:#fff;font-weight:700;font-size:20px;display:grid;place-items:center}
h1{font-size:20px;line-height:1.25;margin:0}
.sub{margin:2px 0 0;color:var(--muted);font-size:12.5px;overflow-wrap:anywhere}
.stats{display:flex;gap:10px;list-style:none;padding:0;margin:0;flex-wrap:wrap}
.stats li{background:var(--chip);border:1px solid var(--line);border-radius:14px;padding:6px 14px;text-align:center;min-width:72px}
.stats b{display:block;font-size:18px}.stats span{color:var(--faint);font-size:11.5px}
.tabs{padding:6px max(16px,3vw) 0}
.tabs>input{position:absolute;opacity:0;pointer-events:none}
.tabs>label{display:inline-block;margin:0 8px 10px 0;padding:7px 16px;border-radius:999px;border:1px solid var(--line);background:var(--chip);color:var(--muted);cursor:pointer;font-weight:600;font-size:13px}
.tabs>input:checked+label{background:var(--accent);border-color:var(--accent);color:#fff}
.tabs>input:focus-visible+label{outline:2px solid var(--accent);outline-offset:2px}
.view{display:none}
#v-overview:checked~.views #s-overview,#v-mainline:checked~.views #s-mainline,#v-explore:checked~.views #s-explore,#v-action:checked~.views #s-action{display:block}
.scroll{overflow-x:auto;max-width:100%;border-radius:18px;background:var(--scroll);box-shadow:var(--shadow);border:1px solid var(--line)}
.pm-action-slot{padding:18px 0 8px;min-height:120px}
.pm-action-board{padding:4px 0 16px}
.pm-action-head h2{margin:0 0 8px;font-size:16px}
.pm-action-cols{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:12px;margin-top:14px}
.pm-action-queue{background:var(--panel);border:1px solid var(--line);border-radius:14px;padding:12px 14px;min-width:0}
.pm-action-queue h3{margin:0 0 8px;font-size:13px}
.pm-action-list{list-style:none;margin:0;padding:0;display:grid;gap:8px}
.pm-action-item{display:grid;gap:4px;width:100%;text-align:left;border:1px solid var(--line);border-radius:10px;background:var(--chip);padding:10px 12px;cursor:pointer;color:inherit;font:inherit}
.pm-action-item:hover,.pm-action-item:focus-visible{border-color:var(--accent);outline:2px solid var(--accent);outline-offset:2px}
.pm-action-key{font-size:11px;color:var(--muted)}
.pm-action-title{font-weight:600;overflow-wrap:anywhere}
.pm-action-next{font-size:12px;color:var(--muted);overflow-wrap:anywhere}
.pm-action-more{margin:8px 0 0;font-size:12px;color:var(--faint)}
@media (max-width:900px){.pm-action-cols{grid-template-columns:1fr 1fr}}
@media (max-width:640px){.pm-action-cols{grid-template-columns:1fr}}
.scroll svg{display:block;margin:0 auto}
.table,.notes{margin:18px max(16px,3vw)}
.table summary{cursor:pointer;font-weight:600;padding:8px 0}
table{border-collapse:collapse;width:100%;font-size:12.5px;min-width:760px}
th,td{padding:6px 10px;border-bottom:1px solid var(--line);text-align:left;vertical-align:top}
th{position:sticky;top:0;background:var(--panel);color:var(--muted);font-weight:600}
td.k{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;white-space:nowrap}
.notes{color:var(--muted);font-size:12.5px}.notes h2{font-size:13px;margin:12px 0 4px;color:var(--ink)}.notes ul{margin:4px 0;padding-left:20px}
@media (max-width:640px){h1{font-size:17px}.stats li{min-width:64px;padding:5px 10px}}
/* Supporting panels share the same surface, type scale and spacing as the maps. */
.table.pm-support-card, .notes .pm-note-card {
  min-width: 0;
  border: 1px solid var(--pm-line, var(--line));
  border-radius: 14px;
  background: var(--pm-surface, var(--panel));
  color: var(--pm-ink, var(--ink));
  box-shadow: 0 4px 16px rgb(27 63 118 / 4%);
}
.table.pm-support-card > summary, .pm-note-card > summary {
  display: flex; align-items: center; gap: 12px;
  padding: 18px 20px; cursor: pointer; list-style: none;
  color: var(--pm-ink, var(--ink)); font-size: 14px; font-weight: 600;
}
.pm-support-card > summary::-webkit-details-marker, .pm-note-card > summary::-webkit-details-marker { display: none; }
.pm-support-card > summary::before, .pm-note-card > summary::before {
  content: ''; width: 7px; height: 7px; flex: none;
  border-right: 1.5px solid currentColor; border-bottom: 1.5px solid currentColor;
  transform: rotate(-45deg); color: var(--pm-muted, var(--muted));
}
.pm-support-card[open] > summary::before, .pm-note-card[open] > summary::before { transform: rotate(45deg); }
.pm-summary-hint { margin-left: auto; color: var(--pm-faint, var(--faint)); font-size: 12px; font-weight: 400; }
.pm-summary-count { margin-left: auto; color: var(--pm-faint, var(--faint)); font: 12px ui-monospace, monospace; }
.table.pm-support-card > .scroll {
  max-height: 480px; border: 0; border-top: 1px solid var(--pm-line, var(--line));
  border-radius: 0 0 14px 14px; box-shadow: none; background: transparent; overflow: auto;
}
.pm-support-card table { width: 100%; min-width: 900px; border-collapse: collapse; font-size: 13px; }
.pm-support-card th, .pm-support-card td { padding: 12px 16px; line-height: 1.6; text-align: left; vertical-align: top; }
.pm-support-card th { position: sticky; top: 0; z-index: 1; background: var(--pm-surface-2, var(--bg)); color: var(--pm-muted, var(--muted)); font-size: 12px; font-weight: 500; white-space: nowrap; }
.pm-support-card td { border-top: 1px solid var(--pm-line, var(--line)); border-bottom: 0; overflow-wrap: anywhere; }
.pm-support-card td:nth-child(2) { min-width: 260px; max-width: 520px; }
.pm-support-card td:nth-child(6) { max-width: 220px; }
.pm-support-card tbody tr:nth-child(even) { background: var(--pm-surface-2, var(--bg)); }
.pm-support-card tbody tr:hover { background: color-mix(in srgb, var(--pm-accent, var(--accent)) 7%, var(--pm-surface, var(--panel))); }
.pm-support-card td.k { white-space: nowrap; font: 12px/1.6 ui-monospace, monospace; color: var(--pm-muted, var(--muted)); }
.pm-table-status { display: inline-flex; align-items: center; gap: 6px; white-space: nowrap; font-size: 12px; }
.pm-table-status::before { content: ''; width: 6px; height: 6px; border-radius: 50%; background: var(--pm-faint, var(--faint)); }
.pm-table-status[data-vis='done']::before { background: #12855c; }
.pm-table-status[data-vis='developing']::before { background: var(--pm-accent, var(--accent)); }
.pm-table-status[data-vis='blocked']::before { background: #c93b44; }
.pm-table-status[data-vis='stalled']::before { background: #b4740a; }
.notes { display: grid; grid-template-columns: minmax(0, 1.3fr) minmax(0, 1fr); gap: 16px; align-items: start; }
.notes article.pm-note-card { padding: 20px; }
.notes .pm-note-card h2 { margin: 0 0 8px; font-size: 14px; font-weight: 600; }
.pm-note-intro { margin: 0; font-size: 12px; line-height: 1.7; color: var(--pm-muted, var(--muted)); }
.pm-fingerprint { margin-top: 12px; color: var(--pm-muted, var(--muted)); font-size: 12px; }
.pm-fingerprint > summary { cursor: pointer; }
.pm-fingerprint p { margin: 8px 0 0; line-height: 1.7; }
.pm-fingerprint code { display: block; margin: 8px 0; padding: 10px 12px; border-radius: 8px; background: var(--pm-surface-2, var(--bg)); font-size: 11px; overflow-wrap: anywhere; }
.notes .pm-note-card > ul { margin: 0; padding: 0 20px 20px 36px; font-size: 12px; line-height: 1.8; color: var(--pm-muted, var(--muted)); }
.notes .pm-note-card li + li { margin-top: 8px; }
.notes .pm-field-gaps { grid-column: 1 / -1; }
.notes .pm-field-gaps > ul { list-style: none; padding-left: 20px; }
.notes .pm-field-gaps li { display: grid; grid-template-columns: 180px minmax(0, 1fr); gap: 16px; padding-top: 12px; border-top: 1px solid var(--pm-line, var(--line)); }
.pm-field-gaps code { overflow-wrap: anywhere; font-size: 11px; color: var(--pm-faint, var(--faint)); }
@media (max-width:640px) {
  .notes { grid-template-columns: minmax(0, 1fr); gap: 12px; }
  .pm-summary-hint { display: none; }
  .table.pm-support-card > summary, .pm-note-card > summary { padding: 16px; }
  .notes article.pm-note-card { padding: 16px; }
  .notes .pm-field-gaps li { grid-template-columns: minmax(0, 1fr); gap: 4px; }
}
@media (max-width: 768px) {
  .top { padding: 16px max(12px, env(safe-area-inset-right)) 8px max(12px, env(safe-area-inset-left)); gap: 12px; }
  .brand { width: 100%; align-items: flex-start; }
  .brand > div { min-width: 0; }
  .top h1 { font-size: 17px; overflow-wrap: anywhere; }
  .stats { display: grid; grid-template-columns: repeat(5, minmax(0, 1fr)); gap: 6px; width: 100%; }
  .stats li { min-width: 0; padding: 7px 3px; border-radius: 10px; }
  .stats b { font-size: 16px; }
  .stats span { font-size: 10.5px; }
  .tabs { padding: 6px max(12px, env(safe-area-inset-right)) 0 max(12px, env(safe-area-inset-left)); }
  .tabs > label { display: inline-flex; align-items: center; justify-content: center; vertical-align: top; width: calc((100% - 16px) / 2); min-height: 48px; margin: 0 8px 12px 0; padding: 8px 4px; border-radius: 12px; font-size: 12px; text-align: center; }
  .view > .scroll { max-height: 65svh; overflow: auto; overscroll-behavior: contain; touch-action: pan-x pan-y pinch-zoom; }
  .table, .notes { margin-left: max(12px, env(safe-area-inset-left)); margin-right: max(12px, env(safe-area-inset-right)); }
}
@media (pointer: coarse) {
  .tabs > label { min-height: 44px; }
  .view > .scroll { max-height: 65svh; overflow: auto; overscroll-behavior: contain; touch-action: pan-x pan-y pinch-zoom; }
}
@media print{.tabs>input,.tabs>label{display:none}.view{display:block!important;break-inside:avoid;margin-bottom:16px}.scroll{box-shadow:none;overflow:visible;max-height:none!important}}
`.trim();

  /** Language function over the catalogs: unknown keys fall back to English, then to the key itself. */
  function makeT(catalogs, lang) {
    const has = (catalog, name) => Object.prototype.hasOwnProperty.call(catalog || {}, name);
    return (key, params = {}) => {
      const pattern = has(catalogs[lang], key) ? catalogs[lang][key] : has(catalogs.en, key) ? catalogs.en[key] : key;
      return pattern.replace(/\{([A-Za-z0-9_]+)\}/g, (placeholder, name) => (Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : placeholder));
    };
  }

  /** Make element ids unique per view so the three SVGs can share one document. */
  function namespace(svg, prefix) {
    const ids = [...new Set([...svg.matchAll(/\bid="([^"]+)"/g)].map((m) => m[1]))].sort((a, b) => b.length - a.length || compare(a, b));
    let out = svg;
    for (const id of ids) out = out.split(`id="${id}"`).join(`id="${prefix}${id}"`).split(`url(#${id})`).join(`url(#${prefix}${id})`);
    return out;
  }

  /** A drawn view as the page shows it: element ids unique to the view and an accessible name on the drawing. */
  function finishView(id, svg, label) {
    return namespace(svg, `${id}-`).replace('role="img"', `role="img" aria-label="${esc(label)}"`);
  }

  /** Localized explanation of a missing field; falls back to the reason the snapshot carries. */
  function gapReason(t, entry) {
    const key = `map.gap.${entry.field.replace(/\./g, '_')}`;
    const text = t(key);
    return text === key ? entry.reason : text;
  }

  /** The modules the interaction layer needs in the browser, in load order, under public/project-map/. */
  const RUNTIME_FILES = ['snapshot.js', 'model.js', 'svgkit.js', 'layout.js', 'views.js', 'detail.js', 'page.js', 'interact.js'];

  /** The `map.*` messages an exported file needs: the chosen language, with English as the fallback. */
  function runtimeMessages(catalogs, lang) {
    const pick = (catalog) => Object.fromEntries(Object.entries(catalog || {}).filter(([key]) => key.startsWith('map.')));
    return lang === 'en' ? { en: pick(catalogs.en) } : { en: pick(catalogs.en), [lang]: pick(catalogs[lang]) };
  }

  /** Starts the interaction layer of an exported file from the data block next to it. */
  const BOOT = "(function(){var P=globalThis.AWR_PROJECT_MAP,d=JSON.parse(document.getElementById('pm-data').textContent);"
    + "P.interact.mount({container:document.getElementById('pm-root'),snapshot:d.snapshot,config:d.config||undefined,t:P.page.makeT(d.catalogs,d.lang)});})();";

  /**
   * The data and script of an interactive export: the snapshot and configuration as JSON (a `<` is escaped, so the data
   * cannot end its own element), then the module sources and the start-up call. A source that could not sit inside a script
   * element is refused instead of being rewritten.
   */
  function runtimeBlock({ snapshot, userConfig, lang, runtime }) {
    for (const source of runtime.sources) {
      if (/<\/script|<!\-\-/i.test(source)) throw new Error('a runtime source cannot be placed inside a script element');
    }
    const data = JSON.stringify({ lang, snapshot, config: userConfig === undefined ? null : userConfig, catalogs: runtime.catalogs }).replace(/</g, '\\u003c');
    // the closing tag is assembled here so that this very file (which is one of the inlined sources) never contains it
    const end = '<' + '/script>';
    return `<script type="application/json" id="pm-data">${data}${end}\n<script>\n${runtime.sources.join('\n')}\n${BOOT}\n${end}`;
  }

  function renderProjectMap(snapshot, userConfig, { t, lang = 'en', interactive = false, runtime = null, productOnly = false, defaultView = 'overview', timeZone } = {}) {
    const live = interactive || Boolean(runtime);
    const model = modelLib.loadModel(snapshot, userConfig);
    const { nodes, meta, cfg } = model;
    if (productOnly && !userConfig) {
      cfg.overview.lanes.forEach((lane) => { lane.tag = ''; });
      cfg.explore_lanes.forEach((lane) => { lane.tag = ''; });
    }
    const views = viewsLib.createViews(t, { productOnly, timeZone });
    const kit = kitLib.createKit(t);
    const graph = productOnly ? model : modelLib.currentGraph(model);
    const svgs = [views.renderOverview(graph), views.renderMainline(graph), views.renderExplore(graph)];
    const all = [...nodes.values()];
    const edges = all.reduce((s, n) => s + n.deps.length, 0);
    const tot = {};
    for (const n of graph.nodes.values()) tot[n.vis] = (tot[n.vis] || 0) + 1;
    const proj = meta.project;
    const names = { overview: t('map.view.overview'), mainline: t('map.view.mainline'), explore: t('map.view.explore') };
    const labels = {
      overview: t('map.view.overview_label', { nodes: graph.nodes.size, edges: [...graph.nodes.values()].reduce((s, n) => s + n.deps.length, 0) }),
      mainline: t('map.view.mainline_label'),
      explore: t('map.view.explore_label'),
    };
    const parts = VIEW_IDS.map((id, i) => ({
      id,
      name: names[id],
      label: labels[id],
      svg: finishView(id, svgs[i], labels[id]),
    }));

    const laneName = new Map(cfg.overview.lanes.map((l) => [l.id, modelLib.laneName(l, t)]));
    const laneIndex = new Map(cfg.overview.lanes.map((l, i) => [l.id, i]));
    const rows = [...all].sort((a, b) => (laneIndex.get(a.lane) ?? 99) - (laneIndex.get(b.lane) ?? 99) || compare(a.id, b.id)).map((n) => {
      const idle = n.idle === null ? '—' : kitLib.f0(n.idle);
      const status = productOnly ? kit.ST[n.vis].label : modelLib.statusLabel(n, t);
      return `<tr data-key="${esc(n.id)}" data-vis="${n.vis}">${productOnly ? '' : `<td class="k">${esc(n.id)}</td>`}<td>${esc(n.title)}</td><td${productOnly ? '' : ` title="${esc(n.status)}"`}><span class="pm-table-status" data-vis="${n.vis}">${esc(status)}</span></td>`
        + `<td>${esc(laneName.get(n.lane) || n.lane)}</td><td>${esc(n.milestone || '—')}</td><td>${esc(n.priority || '—')}</td><td>${esc(n.owner || '—')}</td><td>${idle}</td></tr>`;
    });
    const table = `<details class="table pm-support-card"><summary><span>${esc(t('map.table.summary', { count: nodes.size }))}</span><span class="pm-summary-hint">${esc(t('map.table.hint'))}</span></summary><div class="pm-table-tools" hidden></div><div class="scroll"><table><thead><tr>`
      + ['key', 'title', 'status', 'lane', 'milestone', 'priority', 'owner', 'idle'].filter((column) => !productOnly || column !== 'key').map((c) => `<th scope="col">${esc(t(`map.table.${c}`))}</th>`).join('')
      + `</tr></thead><tbody>${rows.join('')}</tbody></table></div></details>`;

    const time = viewsLib.formatTime(meta.generated_at, { timeZone });
    const gaps = meta.unavailable.map((u) => `<li><code>${esc(u.field)}</code><span>${esc(gapReason(t, u))}</span></li>`).join('');
    const observation = snapshot.basis.observation;
    const freshness = observation ? `<p class="pm-fingerprint">${esc(t(observation.source_currentness_verified ? 'map.status.synced' : 'map.status.recorded'))} ${esc(t('map.status.runtime_checks'))}</p>` : '';
    const notes = productOnly ? '' : `<section class="notes"><article class="pm-note-card"><h2>${esc(t('map.notes.basis'))}</h2><p class="pm-note-intro">${esc(t('map.notes.snapshot', { revision: String(proj.revision), time }))}</p>${freshness}<details class="pm-fingerprint"><summary>${esc(t('map.notes.fingerprint'))}</summary><p>${t('map.notes.basis_text', {
      revision: esc(String(proj.revision)), fingerprint: `<code>${esc(meta.fingerprint)}</code>`, time: esc(time),
    })}</p></details></article>`
      + `<details class="pm-note-card"><summary>${esc(t('map.notes.rules'))}</summary><ul><li>${esc(t('map.notes.rule_stalled', { days: cfg.stale_days }))}</li><li>${esc(t('map.notes.rule_lanes'))}</li><li>${esc(t('map.notes.rule_claims'))}</li></ul></details>`
      + `<details class="pm-note-card pm-field-gaps"><summary><span>${esc(t('map.notes.gaps'))}</span><span class="pm-summary-count">${meta.unavailable.length}</span></summary><ul>${gaps}</ul></details></section>`;

    const title = cfg.titles.page || t('map.page.title', { name: proj.name });
    const stats = [[nodes.size, t('map.stat.items')], [edges, t('map.stat.edges')], [tot.stalled || 0, t('map.status.stalled')],
      [tot.blocked || 0, t('map.status.blocked')], [meta.sessions_active, t('map.stat.sessions')]];
    const sub = t('map.page.sub', { revision: esc(String(proj.revision)), fingerprint: esc(meta.fingerprint.slice(7, 19)), time: esc(time) });
    const header = `<header class="top"><div class="brand"><span class="badge" aria-hidden="true">A</span><div><h1>${esc(title)}</h1><p class="sub">${sub}</p></div></div>`
      + `<ul class="stats">${stats.map(([n, label]) => `<li><b>${n}</b><span>${esc(label)}</span></li>`).join('')}</ul></header>`;

    const actionFirst = defaultView === 'action';
    const actionInput = `<input type="radio" name="view" id="v-action"${actionFirst ? ' checked' : ''}><label for="v-action">${esc(t('map.view.action'))}</label>`;
    const actionMain = `<section class="view" id="s-action" aria-label="${esc(t('map.view.action_label'))}"><div class="pm-action-slot" data-pm-action-slot><p class="pm-d-none">${esc(t(live ? 'map.action.loading' : 'map.action.export'))}</p></div></section>`;
    const inputs = `${actionInput}${parts.map((p, i) => `<input type="radio" name="view" id="v-${p.id}"${!actionFirst && i === 0 ? ' checked' : ''}><label for="v-${p.id}">${esc(p.name)}</label>`).join('')}`;
    const main = `${actionMain}${parts.map((p) => `<section class="view" id="s-${p.id}" aria-label="${esc(p.name)}"><div class="scroll">${p.svg}</div></section>`).join('')}`;
    // Places for the toolbar and the details panel. They are empty and hidden: the interaction layer fills them, so a viewer
    // without script sees the same page as before.
    const toolbar = live ? '<div class="pm-toolbar" hidden></div>' : '';
    const panel = live
      ? `\n<aside class="pm-drawer" hidden><div class="pm-drawer-panel" role="dialog" aria-modal="false" aria-label="${esc(t('map.detail.dialog'))}" tabindex="-1">`
        + `<button type="button" class="pm-drawer-close" data-pm-close aria-label="${esc(t('map.detail.close'))}">\u00d7</button><div class="pm-drawer-body"></div></div></aside>`
      : '';
    // The Project Progress Overview page and the export share this block, so the page and the saved file show the same thing.
    const body = `<div class="tabs">${inputs}${toolbar}<div class="views">${main}</div></div>\n${table}\n${notes}${panel}`;
    const css = runtime ? `${CSS}\n${runtime.css}` : CSS;
    const content = runtime ? `<main class="pm-root pm-scope" id="pm-root">${body}</main>\n${runtimeBlock({ snapshot, userConfig, lang, runtime })}` : `<main>${body}</main>`;
    const document = `<!doctype html>\n<html lang="${esc(lang)}">\n<head>\n<meta charset="utf-8">\n<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">\n<meta name="color-scheme" content="light dark">\n`
      + `<title>${esc(title)} · r${esc(String(proj.revision))}</title>\n<style>${css}</style>\n</head>\n<body>\n${header}\n${content}\n</body>\n</html>\n`;

    return { document, title, header, body, views: parts, table, notes, stats, model, fingerprint: snapshot.fingerprint, revision: proj.revision };
  }

  const api = { CSS, VIEW_IDS, RUNTIME_FILES, makeT, namespace, finishView, gapReason, runtimeMessages, renderProjectMap };
  if (commonJS) module.exports = api;
  else {
    root.AWR_PROJECT_MAP = root.AWR_PROJECT_MAP || {};
    root.AWR_PROJECT_MAP.page = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);

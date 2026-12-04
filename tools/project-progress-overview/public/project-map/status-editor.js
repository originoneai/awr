/** Human status changes in the bundled local Hub. */
(function (root) {
  'use strict';

  const commonJS = typeof module !== 'undefined' && module.exports;
  const { esc } = commonJS ? require('./svgkit.js') : root.AWR_PROJECT_MAP.svgkit;

  function mount(host, key, data, snapshotRevision, t, save) {
    const work = data?.work;
    if (!work || work.external_key !== key || work.archived || work.freshness !== 'fresh'
      || !['planned', 'ready', 'claimed', 'in_progress', 'blocked'].includes(work.status)
      || !Number.isSafeInteger(data.project_revision) || !work.source_ref?.source_fingerprint) return;

    const panel = host.ownerDocument.createElement('section');
    panel.className = 'pm-d-sec pm-status-editor';
    panel.setAttribute('id', 'pm-drawer-status-editor');
    panel.hidden = true;
    const trigger = host.ownerDocument.createElement('button');
    trigger.type = 'button';
    trigger.className = 'pm-status-trigger';
    trigger.textContent = t('progress.status.change');
    trigger.setAttribute('aria-controls', panel.id);
    trigger.setAttribute('aria-expanded', 'false');
    host.querySelector('.pm-d-key').appendChild(trigger);
    host.insertBefore(panel, host.querySelector('.pm-d-sec'));
    function setOpen(open) {
      panel.hidden = !open;
      trigger.setAttribute('aria-expanded', String(open));
    }
    trigger.addEventListener('click', () => setOpen(panel.hidden));
    function onEscape(event) {
      if (event.key !== 'Escape' || panel.hidden) return;
      event.stopPropagation();
      event.preventDefault();
      setOpen(false);
      trigger.focus();
    }
    trigger.addEventListener('keydown', onEscape);
    panel.addEventListener('keydown', onEscape);
    if (data.project_revision !== snapshotRevision || work.active_claims?.length) {
      const note = host.ownerDocument.createElement('p');
      note.textContent = t(data.project_revision !== snapshotRevision ? 'progress.status.stale' : 'progress.status.claimed');
      panel.appendChild(note);
      return;
    }

    const ordinary = work.ordinary_work_policy?.work_items?.includes(key);
    const canComplete = ordinary && ['planned', 'ready', 'in_progress'].includes(work.status);
    const actions = host.ownerDocument.createElement('div');
    const actionButton = (status, label) => `<button type="button" class="pm-status-choice" data-action="${status}">
      <span class="pm-status-icon" aria-hidden="true"></span>${esc(t(label))}</button>`;
    actions.innerHTML = `<div class="pm-status-choices">
      ${canComplete ? actionButton('completed', 'progress.status.complete') : ''}
      ${actionButton('cancelled', 'progress.status.cancel')}</div>
      ${ordinary ? '' : `<p class="pm-status-note">${esc(t('progress.status.evidence'))}</p>`}`;
    panel.appendChild(actions);

    const form = host.ownerDocument.createElement('form');
    form.hidden = true;
    form.innerHTML = `<div class="pm-status-heading">
        <h3 tabindex="-1"><span class="pm-status-icon" aria-hidden="true"></span><span data-title></span></h3>
        <button type="button" class="pm-status-back">${esc(t('progress.status.back'))}</button>
      </div>
      <div data-criteria hidden><b>${esc(t('progress.status.criteria'))}</b><ul>${(data.acceptance || []).map(c => `<li>${esc(c)}</li>`).join('')}</ul></div>
      <label><span data-label></span><textarea required maxlength="4096" rows="2"></textarea></label>
      <div class="pm-status-footer"><span>${esc(t('progress.status.destination'))}</span>
        <button type="submit" class="pm-status-confirm"></button></div>
      <span role="status"></span>`;
    panel.appendChild(form);

    const reason = form.querySelector('textarea');
    const submit = form.querySelector('[type="submit"]');
    const back = form.querySelector('.pm-status-back');
    const feedback = form.querySelector('[role="status"]');
    let selected;
    let request;
    for (const button of actions.querySelectorAll('[data-action]')) {
      button.addEventListener('click', () => {
        selected = button;
        const status = button.getAttribute('data-action');
        const complete = status === 'completed';
        form.setAttribute('data-action', status);
        form.querySelector('[data-title]').textContent = t(complete ? 'progress.status.complete' : 'progress.status.cancel');
        form.querySelector('[data-label]').textContent = t(complete ? 'progress.status.basis' : 'progress.status.reason');
        form.querySelector('[data-criteria]').hidden = !complete || !data.acceptance?.length;
        submit.textContent = t(complete ? 'progress.status.confirmComplete' : 'progress.status.confirmCancel');
        actions.hidden = true;
        form.hidden = false;
        form.querySelector('h3').focus();
      });
    }
    back.addEventListener('click', () => {
      form.hidden = true;
      actions.hidden = false;
      reason.value = '';
      feedback.textContent = '';
      request = undefined;
      selected.focus();
      selected = undefined;
    });
    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      if (submit.disabled || !selected) return;
      const status = selected.getAttribute('data-action');
      const basis = reason.value.trim();
      if (!basis) {
        feedback.textContent = form.querySelector('[data-label]').textContent;
        reason.focus();
        return;
      }
      if (!request || request.status !== status || request.reason !== basis) {
        request = { work: key, status, reason: basis, expected_revision: data.project_revision,
          source_fingerprint: work.source_ref.source_fingerprint, request_key: `hub-${root.crypto.randomUUID()}`, confirmed_at: Date.now() };
      }
      submit.disabled = back.disabled = reason.disabled = true;
      feedback.textContent = t('progress.status.saving');
      try {
        await save(request);
        feedback.textContent = t('progress.status.saved', { key });
      } catch (error) {
        feedback.textContent = t('progress.status.failed', { message: error.message });
        submit.disabled = back.disabled = reason.disabled = false;
      }
    });
  }

  if (commonJS) module.exports = { mount };
  else root.AWR_PROJECT_MAP.statusEditor = { mount };
})(typeof globalThis !== 'undefined' ? globalThis : this);

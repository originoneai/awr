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

    const panel = host.ownerDocument.createElement('details');
    panel.className = 'pm-d-sec pm-status-editor';
    panel.innerHTML = `<summary>${esc(t('progress.status.change'))}</summary>`;
    host.insertBefore(panel, host.querySelector('.pm-d-sec'));
    if (data.project_revision !== snapshotRevision || work.active_claims?.length) {
      const note = host.ownerDocument.createElement('p');
      note.textContent = t(data.project_revision !== snapshotRevision ? 'progress.status.stale' : 'progress.status.claimed');
      panel.appendChild(note);
      return;
    }

    const ordinary = work.ordinary_work_policy?.work_items?.includes(key);
    const canComplete = ordinary && ['planned', 'ready', 'in_progress'].includes(work.status);
    const form = host.ownerDocument.createElement('form');
    form.innerHTML = `<label>${esc(t('progress.status.target'))}<select required>
      <option value="">${esc(t('progress.status.choose'))}</option>
      <option value="cancelled">${esc(t('progress.status.cancel'))}</option>
      ${canComplete ? `<option value="completed">${esc(t('progress.status.complete'))}</option>` : ''}
      </select></label>
      ${ordinary ? '' : `<p class="pm-d-note">${esc(t('progress.status.evidence'))}</p>`}
      <div data-criteria hidden><b>${esc(t('progress.status.criteria'))}</b><ul>${(data.acceptance || []).map(c => `<li>${esc(c)}</li>`).join('')}</ul></div>
      <label>${esc(t('progress.status.reason'))}<textarea required maxlength="4096" rows="2"></textarea></label>
      <button type="submit" class="btn">${esc(t('progress.status.apply'))}</button>
      <span role="status"></span>`;
    panel.appendChild(form);
    const status = form.querySelector('select');
    const reason = form.querySelector('textarea');
    const submit = form.querySelector('button');
    const feedback = form.querySelector('[role="status"]');
    status.addEventListener('change', () => {
      form.querySelector('[data-criteria]').hidden = status.value !== 'completed';
    });
    let request;
    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      if (submit.disabled || !status.value) return;
      const basis = reason.value.trim();
      if (!basis) {
        feedback.textContent = t('progress.status.reason');
        reason.focus();
        return;
      }
      if (!request || request.status !== status.value || request.reason !== basis) {
        request = { work: key, status: status.value, reason: basis, expected_revision: data.project_revision,
          source_fingerprint: work.source_ref.source_fingerprint, request_key: `hub-${root.crypto.randomUUID()}`, confirmed_at: Date.now() };
      }
      submit.disabled = status.disabled = reason.disabled = true;
      feedback.textContent = t('progress.status.saving');
      try {
        await save(request);
        feedback.textContent = t('progress.status.saved', { key });
      } catch (error) {
        feedback.textContent = t('progress.status.failed', { message: error.message });
        submit.disabled = status.disabled = reason.disabled = false;
      }
    });
  }

  if (commonJS) module.exports = { mount };
  else root.AWR_PROJECT_MAP.statusEditor = { mount };
})(typeof globalThis !== 'undefined' ? globalThis : this);

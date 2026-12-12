import { createEqual } from './shared.mjs';

// The filters share the section heading. Its height changes with wrapping and read state.
export async function activityGeometry(page, variant) {
  await page.getByTestId('page-activity').waitFor();
  if (variant === 'partial') await page.getByTestId('activity-read-error').waitFor();
  return page.evaluate((variant) => {
    const clipped = (element) => element.scrollWidth > element.clientWidth
      || element.scrollHeight > element.clientHeight;
    const read = (selector) => {
      const element = document.querySelector(selector);
      if (!element) return null;
      const style = getComputedStyle(element);
      const rect = element.getBoundingClientRect();
      return {
        height: rect.height,
        clipped: clipped(element),
        paddingTop: style.paddingTop,
        paddingBottom: style.paddingBottom,
        paddingLeft: style.paddingLeft,
        paddingRight: style.paddingRight,
        marginBottom: style.marginBottom,
        gap: style.gap,
        borderRadius: style.borderRadius,
        fontSize: style.fontSize,
        lineHeight: style.lineHeight,
        color: style.color,
        textDecorationLine: style.textDecorationLine,
      };
    };
    const retry = document.querySelector('[data-testid="activity-read-error"] [data-testid="activity-retry"]');
    return {
      variant,
      phone: matchMedia('(max-width: 640px)').matches,
      readFailed: Boolean(retry?.checkVisibility() && !retry.disabled),
      retryHeight: retry?.getBoundingClientRect().height ?? null,
      header: read('.obs-page-header'),
      filters: read('.activity-section .ant-card-head .activity-filters'),
      searchHeights: [...document.querySelectorAll('.activity-search :is(.ant-input-affix-wrapper, input[type="date"])')]
        .map((control) => control.getBoundingClientRect().height),
      segments: [...document.querySelectorAll('.activity-segment')].map((element) => {
        const style = getComputedStyle(element);
        return { gap: style.gap, paddingTop: style.paddingTop, borderRadius: style.borderRadius };
      }),
      options: [...document.querySelectorAll('.activity-segment button')].map((element) => {
        const style = getComputedStyle(element);
        return {
          height: element.getBoundingClientRect().height,
          fontSize: style.fontSize,
          paddingLeft: style.paddingLeft,
          paddingRight: style.paddingRight,
          borderRadius: style.borderRadius,
        };
      }),
      section: read('.activity-section'),
      sectionHead: read('.activity-section .ant-card-head'),
      sectionTitle: read('.activity-section .obs-section-title'),
      tableHead: read('.activity-table thead th'),
      firstTableHead: read('.activity-table thead th:first-child'),
      taskLink: read('.activity-task-link'),
      note: read('.activity-pnote'),
      count: document.querySelector('.activity-section .obs-section-count')?.textContent ?? null,
      rows: document.querySelectorAll('.activity-table tbody tr.ant-table-row').length,
      rowHeights: [...document.querySelectorAll('.activity-table tbody tr.ant-table-row')]
        .map((row) => row.getBoundingClientRect().height),
      cards: [...document.querySelectorAll('.activity-table tbody tr.ant-table-row')].map((row) => {
        const style = getComputedStyle(row);
        // The sticky arrow has its own shadow and carries no audit text.
        const cells = [...row.cells].filter((cell) => cell.offsetHeight && !cell.classList.contains('obs-table-arrow-column'));
        return {
          columns: style.gridTemplateColumns.split(' ').length,
          paddingTop: style.paddingTop,
          paddingLeft: style.paddingLeft,
          fields: cells.filter((cell) => cell.innerText.trim()).length,
          clipped: cells.some(clipped),
          controls: [...row.querySelectorAll('a, button')].map((control) => control.getBoundingClientRect().height),
        };
      }),
      times: [...document.querySelectorAll('.activity-time')].map((cell) => cell.textContent),
      headers: [...document.querySelectorAll('.activity-table thead th')].map((element) => element.textContent).filter(Boolean),
    };
  }, variant);
}

export function checkActivityGeometry(metric, compact) {
  const failures = [];
  const equal = createEqual(failures);
  equal(metric.header?.paddingTop, compact ? 16 : 24, 'page header top padding');
  equal(metric.header?.paddingBottom, compact ? 12 : 16, 'page header bottom padding');
  const partial = metric.variant === 'partial';
  if (partial) {
    if (!metric.readFailed || metric.rows || metric.filters || metric.count != null || metric.searchHeights.length) {
      failures.push('failed activity read must show recovery without stale rows');
    }
    if (compact && !(metric.retryHeight >= 44)) failures.push('activity retry target below 44px');
  } else {
    equal(metric.filters?.gap, 12, 'filter gap');
    equal(metric.filters?.marginBottom, 0, 'filter bottom margin');
    equal(metric.searchHeights.length, 2, 'person and date filters');
    if (compact && metric.searchHeights.some((height) => height < 44)) failures.push('activity filter target below 44px');
    equal(metric.segments.length, 1, 'activity category control');
    equal(metric.options.length, 8, 'activity category options');
    if (!metric.rows || !metric.taskLink) failures.push('missing activity rows or task links');
  }
  for (const segment of metric.segments) {
    equal(segment.gap, 2, 'segment gap');
    equal(segment.paddingTop, 2, 'segment padding');
    equal(segment.borderRadius, 8, 'segment radius');
  }
  for (const option of metric.options) {
    if (!compact) equal(option.height, 28, 'segment option height');
    else if (!(option.height >= 44)) failures.push('activity category target below 44px');
    equal(option.fontSize, 13, 'segment option font size');
    equal(option.paddingLeft, metric.phone ? 4 : 10, 'segment option left padding');
    equal(option.paddingRight, metric.phone ? 4 : 10, 'segment option right padding');
    equal(option.borderRadius, 6, 'segment option radius');
  }
  equal(metric.section?.borderRadius, 16, 'section radius');
  equal(metric.sectionHead?.paddingTop, 16, 'section heading top padding');
  equal(metric.sectionHead?.paddingBottom, 16, 'section heading bottom padding');
  if (metric.sectionHead?.clipped || metric.filters?.clipped) failures.push('section heading is clipped');
  equal(metric.sectionHead?.paddingLeft, compact ? 16 : 20, 'section heading horizontal padding');
  equal(metric.sectionTitle?.fontSize, 14, 'section title font size');
  equal(metric.sectionTitle?.lineHeight, 20, 'section title line height');
  if (metric.taskLink) {
    if (metric.taskLink.color !== 'rgb(17, 24, 39)') failures.push(`task link colour: ${metric.taskLink.color}`);
    if (metric.taskLink.textDecorationLine !== 'none') failures.push(`task link default decoration: ${metric.taskLink.textDecorationLine}`);
  }
  equal(metric.cards.length, metric.rows, 'activity card count');
  for (const card of metric.cards) {
    equal(card.fields, 4, 'activity card visible fields');
    if (card.clipped) failures.push('activity card text is clipped');
    if (compact) {
      equal(card.columns, 2, 'activity card columns');
      equal(card.paddingTop, 8, 'activity card vertical padding');
      equal(card.paddingLeft, 16, 'activity card horizontal padding');
      if (!card.controls.length || card.controls.some((height) => height < 44)) failures.push('activity card target below 44px');
    }
  }
  if (!compact && metric.rowHeights.some((height) => height > 46.01)) {
    failures.push(`activity rows exceed 46px: ${metric.rowHeights.join(', ')}`);
  }
  if (metric.times.some((text) => /\d{2}:\d{2}:\d{2}/.test(text ?? ''))) {
    failures.push(`seconds remain in compact activity times: ${metric.times.join(', ')}`);
  }
  if (!partial) {
    if (compact) equal(metric.tableHead?.height, 0, 'hidden table heading height');
    else if (!metric.tableHead?.height || metric.tableHead.clipped) failures.push('table headings must be visible and readable');
    equal(metric.tableHead?.fontSize, 12, 'table heading font size');
  }
  if (!compact && metric.firstTableHead) equal(metric.firstTableHead.paddingLeft, 20, 'first table heading padding');
  if (metric.note || partial) {
    equal(metric.note?.paddingTop, 12, 'note vertical padding');
    equal(metric.note?.paddingLeft, 20, 'note horizontal padding');
    equal(metric.note?.fontSize, 12, 'note font size');
    equal(metric.note?.lineHeight, 16, 'note line height');
  }
  if (!partial) equal(metric.count, metric.rows, 'section count versus visible rows');
  const expectedHeaders = partial ? [] : ['什么时候', '谁', '做了什么', '哪件任务'];
  if (JSON.stringify(metric.headers) !== JSON.stringify(expectedHeaders)) {
    failures.push(`table headings differ: ${JSON.stringify(metric.headers)}`);
  }
  return failures;
}

export default {
  name: 'activity',
  reportKey: 'activityGeometry',
  matches: (route) => route.name.startsWith('activity-'),
  measure: activityGeometry,
  check: checkActivityGeometry,
};

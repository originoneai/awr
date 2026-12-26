import { expect, test } from '@playwright/test';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';

const evidence = path.resolve(process.env.OBSERVER_EVIDENCE_DIR ?? '../../.local/workbench/browser');

for (const language of ['zh-CN', 'en-US']) {
  test('My work stays legible across projects in ' + language, async ({ page }, testInfo) => {
    await mkdir(evidence, { recursive: true });
    const theme = testInfo.project.use.colorScheme ?? 'light';
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.addInitScript(({ theme, language }) => {
      window.localStorage.setItem('awr-observer-theme', theme);
      window.localStorage.setItem('i18nextLng', language);
    }, { theme, language });
    await page.goto('/workbench');
    const frame = page.getByTestId('workbench-frame');
    await expect(frame).toHaveAttribute('data-state', 'data');
    await expect(frame.locator('h1')).toHaveText(language === 'zh-CN' ? '我的工作' : 'My work');
    await expect(frame.locator('.obs-today-row').first()).toBeVisible();
    await page.evaluate(async () => { await document.fonts.ready; });
    const image = path.join(evidence, testInfo.project.name + '-' + language + '.png');
    await page.screenshot({ path: image, fullPage: true, animations: 'disabled' });
    const measurements = await frame.evaluate((root) => {
      const elements = Array.from(root.querySelectorAll<HTMLElement>('h1, h2, h3, a, button, .obs-today-action, .obs-today-gaps li'));
      return {
        viewport: [window.innerWidth, window.innerHeight],
        contentWidth: document.documentElement.scrollWidth,
        clipped: elements.filter((node) => {
          const box = node.getBoundingClientRect();
          const style = getComputedStyle(node);
          return node.scrollWidth > node.clientWidth + 1 || box.right > window.innerWidth + 1 || box.left < -1
            || style.textOverflow === 'ellipsis' || style.visibility !== 'visible';
        }).map((node) => node.innerText),
        text: root.innerText,
        targets: [...root.querySelectorAll('a, button')].map((node) => node.getBoundingClientRect().height),
        groups: [...root.querySelectorAll('h2')].map((node) => node.innerText),
      };
    });
    await writeFile(image.replace(/\.png$/, '.json'), JSON.stringify(measurements, null, 2) + '\n');
    expect(measurements.contentWidth).toBeLessThanOrEqual(measurements.viewport[0]);
    expect(measurements.clipped).toEqual([]);
    expect(measurements.groups).toEqual(language === 'zh-CN'
      ? ['最优先处理', '等我决定', '可以继续', '还在等待']
      : ['Top priority now', 'Needs my decision', 'Work I can continue', 'Still waiting']);
    expect(measurements.text).not.toMatch(/protocol_version|workstream_id|contract_hash|undefined|NaN|后面压着|我的 Agent|My Agents/);
    if (measurements.viewport[0] < 900) expect(Math.min(...measurements.targets)).toBeGreaterThanOrEqual(44);
  });
}

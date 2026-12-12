import { readFileSync } from 'node:fs';
import { render, within } from '@testing-library/react';
import { createElement } from 'react';
import { describe, expect, it } from 'vitest';
import { DeliverySteps } from './components/DeliverySteps';

describe('craft product visual signature', () => {
  it('pairs each delivery fact with its own visible result and status tone on both detail pages', () => {
    expect(readFileSync('src/pages/ProjectAcceptance.tsx', 'utf8')).toContain('<DeliverySteps');
    expect(readFileSync('src/components/TaskDeliverySummary.tsx', 'utf8')).toContain('<DeliverySteps');
    const view = render(createElement(DeliverySteps, {
      testId: 'facts',
      steps: [
        { key: 'review', title: 'Review', text: 'Passed', tone: 'positive' },
        { key: 'approval', title: 'Human approval', text: 'No record', tone: 'neutral' },
        { key: 'integration', title: 'Integration', text: 'Rejected', tone: 'negative' },
        { key: 'dispatch', title: 'Delivery', text: 'Awaiting confirmation', tone: 'warning' },
      ],
    }));
    const facts = view.getByTestId('facts');
    expect(facts.tagName).toBe('DL');
    expect(Array.from(facts.children, (row) => [
      within(row as HTMLElement).getByRole('term').textContent,
      within(row as HTMLElement).getByRole('definition').textContent,
      row.querySelector('.ant-badge-status-dot')?.className.match(/ant-badge-status-(success|default|error|warning)/)?.[1],
    ])).toEqual([
      ['Review', 'Passed', 'success'],
      ['Human approval', 'No record', 'default'],
      ['Integration', 'Rejected', 'error'],
      ['Delivery', 'Awaiting confirmation', 'warning'],
    ]);
  });

  it('wraps long delivery results and stacks facts on compact screens', () => {
    const css = readFileSync('src/components/DeliverySteps.css', 'utf8');
    expect(css).toMatch(/\.delivery-facts\s*\{[^}]*overflow-wrap:\s*anywhere/);
    expect(css).toMatch(/@media\s*\(width < 900px\)\s*\{\s*\.delivery-facts\s*\{[^}]*grid-template-columns:\s*minmax\(0, 1fr\)/);
  });

  it('removes the decorative stock 403 illustration without hiding the authorization state', () => {
    const states = readFileSync('src/components/states.tsx', 'utf8');
    expect(states).toContain('data-testid="state-forbidden"');
    expect(states).toContain('status="info"');
    expect(states).toContain('icon={null}');
  });

  it('marks only verified digests with the stamp signature from the icon registry', () => {
    const artifact = readFileSync('src/components/ArtifactReader.tsx', 'utf8');
    const knowledge = readFileSync('src/pages/ProjectKnowledge.tsx', 'utf8');
    expect(artifact).toContain("status === 'verified' ? <StampIcon size={16} strokeWidth={1.5}");
    expect(artifact).toContain("import { StampIcon } from './icons/prototype-icons'");
    expect(knowledge).toContain("digestCheck === 'verified' ? <StampIcon size={16} strokeWidth={1.5}");
    expect(knowledge).toContain("import { StampIcon } from '../components/icons/prototype-icons'");
  });
});

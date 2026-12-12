import type { SemanticTone } from '../core/observation';
import { ToneBadge } from './ToneBadge';
import './DeliverySteps.css';

export type DeliveryTone = SemanticTone;
export interface DeliveryStep {
  key: string;
  title: string;
  text: string;
  tone: DeliveryTone;
  testId?: string;
}

/** These are independent observations. A later result does not prove an earlier one. */
export function DeliverySteps({ steps, testId }: { steps: DeliveryStep[]; testId: string }) {
  return (
    <dl className="delivery-facts" data-testid={testId}>
      {steps.map((step) => (
        <div key={step.key}>
          <dt>{step.title}</dt>
          <dd data-testid={`delivery-step-${step.key}`}>
            <ToneBadge testId={step.testId} tone={step.tone} text={step.text} />
          </dd>
        </div>
      ))}
    </dl>
  );
}

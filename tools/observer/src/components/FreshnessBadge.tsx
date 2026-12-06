import { Space, Tag, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import { PLANE_STATES, type PlaneState } from '../lib/contract';
import { freshnessWord } from '../lib/freshness';
import { formatUnixMs } from '../lib/format';
import type { PlaneFreshness, TeamFreshness } from '../lib/types';

const PLANE_KEYS = ['report_received', 'authoritative', 'page_read'] as const;

const STATE_COLORS: Record<PlaneState, string> = {
  measured: 'success',
  stale: 'warning',
  failed: 'error',
  not_measured: 'default',
};

function planeStatus(plane: PlaneFreshness | undefined): PlaneState {
  const status = plane?.status;
  return (PLANE_STATES as readonly string[]).includes(status ?? '')
    ? (status as PlaneState)
    : 'not_measured';
}

function PlaneView({ planeKey, plane }: { planeKey: (typeof PLANE_KEYS)[number]; plane?: PlaneFreshness }) {
  const { t } = useTranslation();
  const status = planeStatus(plane);
  return (
    <span data-testid={`freshness-${planeKey}`}>
      <Tag color={STATE_COLORS[status]} style={{ marginInlineEnd: 4 }}>
        {t('freshness.statusLabel', {
          plane: t(`freshness.display.${planeKey}`),
          status: freshnessWord(t, status),
        })}
      </Tag>
    </span>
  );
}

export function freshnessIsHealthy(freshness?: TeamFreshness): boolean {
  const report = planeStatus(freshness?.report_received);
  const authoritative = planeStatus(freshness?.authoritative);
  const pageRead = planeStatus(freshness?.page_read);
  return authoritative === 'measured'
    && pageRead === 'measured'
    && (report === 'measured' || report === 'not_measured');
}

/**
 * The three freshness planes keep their contractual states. When every plane is
 * measured and healthy, the badge stays quiet (single muted timestamp without
 * noisy green tags); any stale, failed, or unmeasured plane surfaces explicitly.
 */
export function FreshnessBadge({ freshness }: { freshness?: TeamFreshness }) {
  const { t, i18n } = useTranslation();
  const latestAt = PLANE_KEYS.reduce<number | null>((latest, key) => {
    const plane = freshness?.[key];
    const status = planeStatus(plane);
    const at = plane?.at_unix_ms;
    if ((status === 'measured' || status === 'stale') && typeof at === 'number' && Number.isFinite(at)) {
      return latest == null ? at : Math.max(latest, at);
    }
    return latest;
  }, null);
  const time = latestAt == null ? freshnessWord(t, 'not_measured') : formatUnixMs(latestAt, i18n.language);
  if (freshnessIsHealthy(freshness)) {
    return (
      <span data-testid="freshness-badge" className="freshness-badge freshness-badge--quiet">
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {t('freshness.recentRead', { time })}
        </Typography.Text>
      </span>
    );
  }
  return (
    <Space size={[16, 4]} wrap data-testid="freshness-badge" className="freshness-badge freshness-badge--degraded">
      <Typography.Text type="secondary">{t('freshness.recentRead', { time })}</Typography.Text>
      {PLANE_KEYS.map((key) => (
        <PlaneView key={key} planeKey={key} plane={freshness?.[key]} />
      ))}
    </Space>
  );
}

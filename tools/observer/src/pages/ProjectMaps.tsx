import { useQuery } from '@tanstack/react-query';
import { Alert, Button, Flex, Segmented, Spin, Typography, theme } from 'antd';
import { useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { useTranslation } from 'react-i18next';
import page from 'awr-progress-map/project-map/page.js';
import interaction from 'awr-progress-map/project-map/interact.js';
import en from 'awr-progress-map/locales/en.js';
import zh from 'awr-progress-map/locales/zh-CN.js';
import 'awr-progress-map/project-map.css';
import 'awr-progress-map/project-map/interact.css';
import { ObservationEmpty, ObservationForbidden } from '../components/states';
import { RefreshCwIcon } from '../components/icons/prototype-icons';
import { apiGet, isAuthError } from '../lib/api';
import { useDisplayTimeZone } from '../lib/display-clock';
import { teamProjectSnapshot, type TeamGraphResponse } from '../lib/project-map';
import { useRevocation } from '../lib/revocation';
import { projectLabel } from '../lib/project-label';
import { projectsQueryOptions } from '../lib/queries';

function MapDrawing({ snapshot }: { snapshot: ReturnType<typeof teamProjectSnapshot> }) {
  const { t, i18n } = useTranslation();
  const { token } = theme.useToken();
  const displayTimeZone = useDisplayTimeZone();
  const host = useRef<HTMLDivElement>(null);
  const restored = useRef<unknown>(undefined);
  const language = i18n.language.startsWith('zh') ? 'zh-CN' : 'en';
  useEffect(() => {
    const container = host.current;
    if (!container) return;
    const messages = page.makeT({ en, 'zh-CN': zh }, language);
    const labels = {
      'map.ui.search_placeholder': 'projectMaps.search',
      'map.overview.note': 'projectMaps.readOnly',
      'map.project.source': 'projectMaps.source',
      'map.project.revision': 'projectMaps.currentRead',
      'map.overview.note_stalled': 'projectMaps.stalled',
      'map.overview.note_counts': 'projectMaps.dependencies',
      'map.overview.note_gaps': 'projectMaps.moreDetails',
      'map.table.owner': 'projectMaps.owner',
      'map.detail.owner': 'projectMaps.owner',
      'map.detail.claims': 'projectMaps.participating',
      'map.executors.note': 'projectMaps.executors',
      'map.doctor.active_sessions': 'projectMaps.activeAgents',
      'map.executors.title': 'projectMaps.participantsTitle',
      'map.doctor.title': 'projectMaps.activityTitle',
    } as const;
    const translate = (key: string, params?: Record<string, unknown>) => {
      const label = labels[key as keyof typeof labels];
      return label ? t(label, params) : messages(key, params);
    };
    const timeZone = displayTimeZone ?? undefined;
    const rendered = page.renderProjectMap(snapshot, undefined, { t: translate, lang: language, interactive: true, productOnly: true, timeZone });
    container.innerHTML = rendered.body;
    const mounted = interaction.mount({
      container, snapshot, model: rendered.model, t: translate, restore: restored.current,
      productOnly: true, timeZone,
    });
    return () => {
      restored.current = mounted.state;
      mounted.destroy();
      container.replaceChildren();
    };
  }, [snapshot, language, t, displayTimeZone]);
  const variables = {
    '--ink': token.colorText, '--ink-2': token.colorTextSecondary, '--ink-3': token.colorTextTertiary,
    '--surface': token.colorBgContainer, '--surface-2': token.colorFillQuaternary,
    '--line': token.colorBorderSecondary, '--line-soft': token.colorBorderSecondary,
    '--accent': token.colorPrimary, '--btn-ink': token.colorTextLightSolid,
    '--warn': token.colorWarning, '--crit': token.colorError, '--shadow-1': 'none', '--shadow-2': token.boxShadowSecondary,
  } as CSSProperties;
  return <div id="view-map" style={{ ...variables, position: 'relative', overflow: 'hidden', transform: 'translateZ(0)', minHeight: 560 }}><div ref={host} className="pm-scope" data-testid="project-map-drawing" /></div>;
}

/** The Team and personal surfaces share rendering, layout and interactions. */
export function ProjectMaps({ project }: { project: string }) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [showHistorical, setShowHistorical] = useState(false);
  const projects = useQuery(projectsQueryOptions(revoked));
  const selectedProject = projects.data?.projects.find(entry => entry.key === project);
  const name = selectedProject ? projectLabel(selectedProject) : t('projects.columns.project');
  const graph = useQuery({
    queryKey: ['team', 'graph', project],
    queryFn: () => apiGet<TeamGraphResponse>(`/api/team/graph?project=${encodeURIComponent(project)}`),
    enabled: Boolean(project) && !revoked,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    refetchInterval: false,
    staleTime: 0,
  });
  const items = graph.data?.items ?? [];
  const historicalCount = useMemo(
    () => items.filter((item) => item.definition_state === 'archived' || item.definition_state === 'cancelled').length,
    [items],
  );
  const activeCount = items.length - historicalCount;
  const includeHistorical = showHistorical || activeCount === 0;
  const snapshotData = useMemo(
    () => (graph.data ? teamProjectSnapshot(graph.data, i18n.language, name, { includeHistorical }) : null),
    [graph.data, i18n.language, name, includeHistorical],
  );
  if (revoked || isAuthError(graph.error) || isAuthError(projects.error)) return <ObservationForbidden />;
  if (graph.isPending) return <Spin aria-label={t('common.loading')} />;
  const hiddenDependencies = items.some((item) => !item.dependencies_complete);
  return (
    <Flex vertical gap={16} data-testid="project-maps">
      <Flex className="project-map-toolbar" wrap gap={12} align="center" justify="space-between">
        <Typography.Title level={2} style={{ margin: 0 }}>{t('projectMaps.title')}</Typography.Title>
        <Flex wrap gap={8} align="center">
          {historicalCount > 0 && activeCount > 0 ? (
            <Segmented
              data-testid="project-maps-scope-toggle"
              value={showHistorical ? 'all' : 'active'}
              onChange={(value) => setShowHistorical(value === 'all')}
              options={[
                { label: t('projectMaps.activeOnly', { count: activeCount }), value: 'active' },
                { label: t('projectMaps.withHistorical', { count: items.length }), value: 'all' },
              ]}
            />
          ) : null}
          <Button icon={<RefreshCwIcon size={16} strokeWidth={1.5} />} loading={graph.isFetching} onClick={() => void graph.refetch()}>
            {t('projectMaps.refresh')}
          </Button>
        </Flex>
      </Flex>
      {graph.error ? <Alert type="warning" showIcon title={t('projectMaps.readFailed')} /> : null}
      {hiddenDependencies ? <Alert type="info" showIcon title={t('projectMaps.restricted')} /> : null}
      {graph.data?.demo ? <Typography.Text type="secondary">{t('projectMaps.demo')}</Typography.Text> : null}
      {snapshotData && items.length > 0 ? (
        <MapDrawing key={`${project}:${includeHistorical ? 'all' : 'active'}`} snapshot={snapshotData} />
      ) : graph.data ? <ObservationEmpty /> : null}
    </Flex>
  );
}

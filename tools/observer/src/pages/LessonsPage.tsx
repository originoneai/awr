import { useQuery } from '@tanstack/react-query';
import { Spin } from 'antd';
import { useTranslation } from 'react-i18next';
import { EmptyState, PageHeader } from '../components/display';
import { ObservationForbidden } from '../components/states';
import { isAuthError } from '../lib/api';
import { projectsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import { ProjectKnowledge } from './ProjectKnowledge';

export function LessonsPage() {
  const { t, i18n } = useTranslation();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));

  if (revoked || isAuthError(projects.error)) {
    return <ObservationForbidden />;
  }

  const effectiveProject = projectKey || projects.data?.projects?.[0]?.key || null;
  const isZh = i18n.language.startsWith('zh');

  return (
    <div className="lessons-page" data-testid="page-lessons" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      <PageHeader
        title={t('nav.lessons')}
        subtitle={isZh ? '项目规范文档、已确认记录与沉淀知识' : 'Project specifications, confirmed records, and team knowledge'}
      />
      {projects.isPending ? (
        <div style={{ padding: 32, textAlign: 'center' }}><Spin /></div>
      ) : effectiveProject ? (
        <ProjectKnowledge project={effectiveProject} />
      ) : (
        <EmptyState />
      )}
    </div>
  );
}

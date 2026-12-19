import { useQuery } from '@tanstack/react-query';
import {
  Avatar,
  Breadcrumb,
  Button,
  Dropdown,
  Layout,
  Menu,
  theme,
  type MenuProps,
} from 'antd';
import {
  ChevronRightIcon,
  FolderIcon,
  SunIcon,
  type LucideIcon,
} from './icons/prototype-icons';
import { useCallback, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, matchPath, NavLink, useLocation, useNavigate } from 'react-router';
import { readsAsName } from '../core/observation/owner';
import { DisplayTimeZoneProvider, validDisplayTimeZone } from '../lib/display-clock';
import { PerspectiveProvider } from '../lib/perspective/PerspectiveProvider';
import { PerspectiveSwitcher } from '../lib/perspective/PerspectiveSwitcher';
import { PERSPECTIVE_IDS, unknownPerspectiveFacts, type PerspectiveFacts, type PerspectiveId } from '../lib/perspective/types';
import { projectLabel } from '../lib/project-label';
import { capabilitiesQueryOptions, overviewQueryOptions, projectsQueryOptions, shellQueryOptions } from '../lib/queries';
import { useProjectEvents } from '../lib/useProjectEvents';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { TeamOverviewResponse, TeamShellResponse } from '../lib/types';
import { craftTokens } from '../theme';
import { useCraftTheme } from './CraftThemeProvider';
import type { ShellSource } from './DataSourceToggle';
import { SearchPanel } from './SearchPanel';
import {
  ActivityIcon,
  BuildingIcon,
  HomeIcon,
  MoonIcon,
  SearchIcon,
  SlidersIcon,
  UsersIcon,
} from './icons/prototype-icons';
import { ThemeToggle } from './ThemeToggle';
import { useCompactViewport, useMediaQuery } from '../lib/viewport';

const { Header, Sider, Content } = Layout;
const COMPACT_SEARCH_QUERY = '(max-width: 1240px)';

// Show only destinations with a working dashboard, without changing the user's authorization facts.
const WORKBENCH_VIEWS = ['me', 'dept'] as const;
const PRIMARY_NAVIGATION = [
  { path: '/workbench', icon: HomeIcon, label: 'workbench' },
  { path: '/projects', icon: FolderIcon, label: 'projects' },
] as const;

const ADMIN_NAVIGATION = [
  { path: '/members', icon: UsersIcon, label: 'members' },
  { path: '/activity', icon: ActivityIcon, label: 'activity' },
  { path: '/settings', icon: SlidersIcon, label: 'settings' },
] as const;

const NAVIGATION = [...PRIMARY_NAVIGATION, ...ADMIN_NAVIGATION];
const PROJECT_DETAIL_PATHS = ['/tasks/*', '/goals/*', '/documents/*', '/updates/*', '/takeover/*'];

type NavigationPath = (typeof NAVIGATION)[number]['path'];

interface Crumb {
  label: string;
  to?: string;
}

function selectedNavigation(pathname: string): NavigationPath {
  if (matchPath('/lessons/*', pathname) || matchPath('/people/*', pathname)) return '/projects';
  if (PROJECT_DETAIL_PATHS.some((path) => matchPath({ path, end: true }, pathname))) return '/projects';
  return NAVIGATION.find(({ path }) => matchPath({ path: `${path}/*`, end: true }, pathname))?.path
    ?? '/workbench';
}

function NavigationIcon({ icon: Icon }: { icon: LucideIcon }) {
  return <Icon size={16} strokeWidth={1.5} aria-hidden />;
}

function currentMemberName(overview: TeamOverviewResponse | undefined): string | null {
  if (!overview) return null;
  const identity = overview.identity as unknown as Record<string, unknown> | undefined;
  const identityName = identity?.person_display_name ?? identity?.display_name;
  if (typeof identityName === 'string' && readsAsName(identityName)) return identityName.trim();
  const person = identity?.person_id;
  const actor = identity?.actor_id;
  const matches = (overview.members ?? []).filter((member) =>
    typeof person === 'string' && person ? member.person_id === person
      : typeof actor === 'string' && actor && member.actor_id === actor);
  if (matches.length === 1) {
    const name = matches[0].display_name ?? matches[0].name;
    if (typeof name === 'string' && readsAsName(name)) return name.trim();
  }
  return null;
}

function nameInitial(name: string) {
  return Array.from(name.trim())[0]?.toLocaleUpperCase() ?? '';
}

/** Fail closed on any incomplete shell reply: an unreadable fact stays unknown (null) and
 * never opens a perspective, and a missing source or organization name reads as unknown. */
function shellFactsFrom(reply: TeamShellResponse | undefined): {
  source: ShellSource;
  organizationName: string | null;
  perspective: PerspectiveFacts | null;
  displayTimeZone: string | null;
} {
  if (!reply || reply.ok !== true) {
    return { source: null, organizationName: null, perspective: null, displayTimeZone: null };
  }
  const source = reply.source === 'demo' || reply.source === 'live' ? reply.source : null;
  const organizationName = typeof reply.organizationName === 'string' && reply.organizationName.trim() !== ''
    ? reply.organizationName : null;
  // The pinned display zone is only honored when the runtime resolves it; anything else
  // reads as unpinned and pages keep the viewer's own zone.
  const displayTimeZone = validDisplayTimeZone(reply.displayTimeZone);
  const raw = reply.perspective;
  const count = (value: unknown): value is number | null => value === null
    || (typeof value === 'number' && Number.isSafeInteger(value) && value >= 0);
  const flag = (value: unknown): value is boolean | null => value === null || typeof value === 'boolean';
  const directory = raw?.directory;
  const pending = raw?.pending;
  const perspective = raw && typeof raw === 'object' && directory && typeof directory === 'object'
    && pending && typeof pending === 'object'
    && count(raw.supervisedGroupCount) && count(raw.memberGroupProjectCount)
    && count(raw.visibleProjectGroupCount) && count(raw.visibleProjectDepartmentCount)
    && flag(raw.canViewAllProjects)
    && flag(directory.groupsRegistered) && flag(directory.departmentsRegistered)
    && PERSPECTIVE_IDS.every((id) => count(pending[id]))
    ? raw
    : null;
  return { source, organizationName, perspective, displayTimeZone };
}

type AdminItem = (typeof ADMIN_NAVIGATION)[number];

function ShellNavigation({ selectedKey, management, scope }: {
  selectedKey: NavigationPath;
  management: AdminItem[];
  scope: string;
}) {
  const { t } = useTranslation();
  const items = (navigation: readonly (typeof NAVIGATION)[number][]): MenuProps['items'] => (
    navigation.map((item) => ({
      key: item.path,
      icon: <NavigationIcon icon={item.icon} />,
      style: { paddingInline: 12 },
      label: (
        <NavLink
          to={item.path === '/workbench' || item.path === '/projects' ? item.path : item.path + scope}
          style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}
        >
          <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis' }}>
            {t(`nav.${item.label}`)}
          </span>
        </NavLink>
      ),
    }))
  );
  const menuStyle = { display: 'grid', gap: 2, borderInlineEnd: 'none', padding: 0 } as const;

  return (
    <div style={{ flex: 1, minHeight: 0 }}>
      <nav aria-label={t('shell.mainNavigation')}>
        <Menu
          mode="inline"
          className="shell-nav"
          items={items(PRIMARY_NAVIGATION)}
          selectedKeys={[selectedKey]}
          style={menuStyle}
        />
      </nav>
      {management.length > 0 && <>
      <div
        className="shell-side-label"
        style={{ padding: '24px 12px 8px', color: 'var(--craft-color-muted)', fontSize: 12, lineHeight: '16px' }}
      >
        {t('nav.groupAdmin')}
      </div>
      <nav aria-label={t('nav.groupAdmin')}>
        <Menu
          mode="inline"
          className="shell-nav"
          items={items(management)}
          selectedKeys={[selectedKey]}
          style={menuStyle}
        />
      </nav>
      </>}
    </div>
  );
}

export function AppShell({ children, perspectiveFacts: suppliedPerspectiveFacts }: {
  children: ReactNode;
  /** Already-read facts supplied by the composition layer; this task adds no member-directory read. */
  perspectiveFacts?: PerspectiveFacts;
}) {
  const { t, i18n } = useTranslation();
  const location = useLocation();
  const navigate = useNavigate();
  const { token } = theme.useToken();
  const { mode, toggle } = useCraftTheme();
  const { projectKey, setProjectKey } = useScope();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  // The shell's own fact read: where this deployment's pages read from and which perspective
  // heights its directory establishes. It adds no page-level read; the shell cadence owns it,
  // and revocation silences it with every other restricted read.
  const shell = useQuery(shellQueryOptions(revoked));
  // The source is the bridge's own fact, never guessed from the deployment URL: a failed
  // or incomplete read leaves it unknown and the control says so instead of assuming.
  const { source: shellSource, organizationName, perspective: shellPerspective, displayTimeZone } = shellFactsFrom(shell.data);
  const projectItems = revoked || projects.isError ? [] : (projects.data?.projects ?? []);
  const selectedProject = projectItems.find((project) => project.key === projectKey);
  const activeProject = selectedProject?.key
    ?? (!projectKey && projectItems.length === 1 ? projectItems[0].key : null);
  const liveEventsHealth = useProjectEvents(
    activeProject,
    shellSource === 'live' && projects.data?.browser_access !== false && !revoked,
  );
  // A role name or an action ceiling cannot establish a project privilege.
  const permissions = useQuery({
    ...capabilitiesQueryOptions(activeProject ?? '', revoked),
    staleTime: 0,
    refetchOnWindowFocus: true,
    meta: { failureScope: 'object' },
  });
  const identity = activeProject && !permissions.isError && permissions.isFetchedAfterMount
    ? permissions.data?.result?.identity : undefined;
  const management = ADMIN_NAVIGATION.filter((item) => item.path === '/activity'
    ? identity?.can_read_project_audit === true : identity?.can_manage_members === true);
  const adminScope = activeProject ? '?scope=' + encodeURIComponent(activeProject) : '';
  const overview = useQuery({ ...overviewQueryOptions(activeProject, revoked), enabled: false });
  const compactNavigation = useCompactViewport();
  const compactSearch = useMediaQuery(COMPACT_SEARCH_QUERY);
  const selectedKey = selectedNavigation(location.pathname);

  const selectedProjectIndex = selectedProject ? projectItems.indexOf(selectedProject) + 1 : 1;
  const selectedProjectLabel = selectedProject
    ? projectLabel(selectedProject, selectedProjectIndex)
    : t('shell.currentProject');
  // The prototype's crumb root names the organization; at organization scope the button
  // reads the bridge's organization name and falls back to the authorization wording
  // when this deployment does not establish a name.
  const organizationLabel = organizationName ?? t('shell.scope');
  const scopeLabel = selectedProject || projectKey ? selectedProjectLabel : organizationLabel;
  const scopeSearch = projectKey ? `?scope=${encodeURIComponent(projectKey)}` : '';
  const scopeMenu: MenuProps = {
    className: 'shell-popup',
    items: [
      { key: '__org__', label: organizationLabel },
      ...projectItems.map((project, index) => ({ key: project.key, label: projectLabel(project, index + 1) })),
    ],
    selectedKeys: [projectKey ?? '__org__'],
    onClick: ({ key }) => {
      if (key === projectKey) return;
      if (location.pathname === '/projects' && key !== '__org__') navigate('/projects/' + encodeURIComponent(key));
      else setProjectKey(key === '__org__' ? null : key);
    },
  };
  const accountMenu: MenuProps = {
    className: 'shell-popup',
    'aria-label': t('shell.accountNavigation'),
    items: [
      { key: 'account', label: <Link to={`/account${scopeSearch}`}>{t('nav.account')}</Link> },
      { key: 'agent-connect', label: <Link to={`/agent-connect${scopeSearch}`}>{t('nav.agentConnect')}</Link> },
      { type: 'divider' },
      ...(compactNavigation ? management.map((item) => ({
        key: item.path, label: <Link to={item.path + adminScope}>{t(('nav.' + item.label) as 'nav.members' | 'nav.activity' | 'nav.settings')}</Link>,
      })) : []),
      { key: 'zh-CN', label: '中文' },
      { key: 'en-US', label: 'English' },
    ],
    selectedKeys: [i18n.language],
    onClick: ({ key, domEvent }) => {
      if (key === 'zh-CN' || key === 'en-US') {
        void i18n.changeLanguage(key);
        return;
      }
      // Ant's roving focus may land on the menu item instead of its link.
      if (domEvent.target instanceof Element && domEvent.target.closest('a')) return;
      if (key === 'account' || key === 'agent-connect') navigate('/' + key + scopeSearch);
      else if (management.some((entry) => entry.path === key)) navigate(key + adminScope);
    },
  };

  const personName = identity?.person_display_name;
  const memberName = typeof personName === 'string' && readsAsName(personName) ? personName
    : (!revoked && !overview.isError && overview.data?.project === activeProject
      ? currentMemberName(overview.data) : null) ?? t('shell.you');
  const MobileThemeIcon = mode === 'dark' ? SunIcon : MoonIcon;
  const mobileThemeLabel = t(mode === 'dark' ? 'shell.switchToLight' : 'shell.switchToDark');
  const authorizedFacts = revoked
    ? unknownPerspectiveFacts()
    : suppliedPerspectiveFacts ?? shellPerspective ?? unknownPerspectiveFacts();
  const requestedPerspective = new URLSearchParams(location.search).get('perspective');
  const changePerspective = useCallback((next: PerspectiveId) => {
    const params = new URLSearchParams(location.search);
    params.set('perspective', next);
    navigate({ pathname: location.pathname, search: params.toString() }, { replace: true });
  }, [location.pathname, location.search, navigate]);

  const brand = (mobile = false) => (
    <div
      className={mobile ? 'shell-brand shell-brand-mobile' : 'shell-brand'}
      data-testid="awr-brand"
    >
      <img
        className="shell-brand-mark shell-brand-mark-color"
        src="/awr-logo-color-72.png"
        srcSet="/awr-logo-color-72.png 1x, /awr-logo-color-144.png 2x, /awr-logo-color-288.png 4x"
        width={craftTokens.brand.markWidth}
        height={craftTokens.brand.markHeight}
        alt=""
        aria-hidden
        data-testid="brand-mark-color"
      />
      <img
        className="shell-brand-mark shell-brand-mark-white"
        src="/awr-logo-white-72.png"
        srcSet="/awr-logo-white-72.png 1x, /awr-logo-white-144.png 2x, /awr-logo-white-288.png 4x"
        width={craftTokens.brand.markWidth}
        height={craftTokens.brand.markHeight}
        alt=""
        aria-hidden
        data-testid="brand-mark-white"
      />
      <span className="shell-brand-wordmark" data-testid="brand-wordmark">
        AWR
      </span>
    </div>
  );

  const avatarMenu = (
    <Dropdown
      menu={accountMenu}
      getPopupContainer={(trigger) => trigger.closest<HTMLElement>('nav, header') ?? trigger.parentElement!}
      trigger={['click']}
      placement="bottomRight"
    >
      <Button
        type="text"
        className="shell-avatar-button"
        data-testid="avatar-menu-trigger"
        aria-label={t('shell.avatarMenu', { name: memberName })}
        style={{ width: compactNavigation ? 44 : 28, height: compactNavigation ? 44 : 28, padding: 0, borderRadius: '50%', flex: '0 0 auto' }}
      >
        <Avatar
          aria-hidden
          data-testid="current-member-avatar"
          className="shell-avatar"
          size={craftTokens.shell.avatar.size}
          // antd writes its own inline font size, so the initial's type stays inline too.
          style={{
            fontSize: craftTokens.shell.avatar.initialFontSize,
            fontWeight: craftTokens.shell.avatar.initialFontWeight,
          }}
        >
          {nameInitial(memberName)}
        </Avatar>
      </Button>
    </Dropdown>
  );

  const projectPath = selectedProject ? '/projects/' + encodeURIComponent(selectedProject.key) : '/projects';
  const projectCrumbs: Crumb[] = selectedProject
    ? [{ label: selectedProjectLabel, to: projectPath }]
    : [{ label: t('nav.projects'), to: '/projects' }];
  let crumbs: Crumb[];
  if (matchPath('/projects/*', location.pathname) || matchPath('/workbench', location.pathname)) {
    crumbs = [];
  } else if (matchPath('/lessons', location.pathname)) {
    crumbs = [{ label: t('nav.lessons') }];
  } else if (matchPath('/inbox', location.pathname)) {
    crumbs = [];
  } else if (matchPath({ path: '/tasks/:task', end: true }, location.pathname)) {
    crumbs = [...projectCrumbs, { label: t('nav.task') }];
  } else if (matchPath({ path: '/goals/:goal', end: true }, location.pathname)) {
    crumbs = [...projectCrumbs, { label: t('nav.goal') }];
  } else if (matchPath({ path: '/documents/:document', end: true }, location.pathname)) {
    crumbs = [...projectCrumbs, { label: t('nav.document') }];
  } else if (matchPath({ path: '/updates/:update', end: true }, location.pathname)) {
    crumbs = [...projectCrumbs, { label: t('nav.update') }];
  } else if (matchPath({ path: '/members/:member', end: true }, location.pathname)
    || matchPath({ path: '/people/:id', end: true }, location.pathname)) {
    crumbs = [{ label: t('nav.person') }];
  } else if (matchPath('/takeover/:result?', location.pathname)) {
    crumbs = [...projectCrumbs, { label: t('nav.takeover') }];
  } else if (matchPath('/account', location.pathname)) {
    crumbs = [];
  } else if (matchPath('/agent-connect', location.pathname)) {
    crumbs = [];
  } else {
    const current = NAVIGATION.find((item) => item.path === selectedKey) ?? PRIMARY_NAVIGATION[0];
    crumbs = [{ label: t(`nav.${current.label}`) }];
  }

  const perspectiveLoading = !revoked && suppliedPerspectiveFacts === undefined && shell.isPending;

  return (
    <PerspectiveProvider
      facts={authorizedFacts}
      supported={WORKBENCH_VIEWS}
      loading={perspectiveLoading}
      requestedPerspective={requestedPerspective}
      onChange={changePerspective}
    >
      <Layout
        hasSider={!compactNavigation}
        data-live-events={shellSource === 'live' && !revoked ? liveEventsHealth : 'inactive'}
        style={{ minHeight: '100vh', background: 'var(--craft-color-page)' }}
      >
      {!compactNavigation ? (
        <Sider
          width={craftTokens.siderWidth}
          className="shell-sider"
          style={{
            position: 'sticky',
            top: 0,
            height: '100vh',
            padding: '16px 12px',
            borderRight: `1px solid ${token.colorSplit}`,
          }}
        >
          <div className="shell-sider-inner">
            {brand()}
            <ShellNavigation selectedKey={selectedKey} management={management} scope={adminScope} />
            <ThemeToggle />
            {/* Prototype .side-foot .side-note; only the demo variants carry the notice. */}
            {shellSource === 'demo' ? (
              <p className="shell-demo-note" data-testid="shell-demo-note">{t('shell.demoNote')}</p>
            ) : null}
          </div>
        </Sider>
      ) : (
        <nav
          aria-label={t('shell.mobileNavigation')}
          data-testid="mobile-navigation"
          style={{
            background: 'var(--craft-color-side)',
            borderBottom: `1px solid ${token.colorSplit}`,
          }}
        >
          {brand(true)}
          <div className="shell-mobile-links">
            {PRIMARY_NAVIGATION.map((item) => (
              <Link key={item.path} to={item.path} aria-current={selectedKey === item.path ? 'page' : undefined}>
                {t(item.label === 'workbench' ? 'nav.workbench' : 'nav.projects')}
              </Link>
            ))}
          </div>
          {avatarMenu}
          <Button
            type="text"
            aria-label={mobileThemeLabel}
            data-testid="mobile-theme-toggle"
            onClick={toggle}
            icon={<MobileThemeIcon size={16} strokeWidth={1.5} aria-hidden />}
          />
        </nav>
      )}
      <Layout style={{ minWidth: 0, background: 'var(--craft-color-page)' }}>
        <Header
          className="shell-header"
          style={{
            position: compactNavigation ? 'static' : 'sticky',
            top: 0,
            zIndex: 20,
            borderBottom: `1px solid ${token.colorSplit}`,
          }}
        >
          <Breadcrumb
            aria-label={t('shell.breadcrumbs')}
            separator={<ChevronRightIcon size={14} strokeWidth={1.5} aria-hidden />}
            style={{
              flex: '0 1 auto',
              minWidth: 0,
              maxWidth: '100%',
              overflow: 'hidden',
              color: 'var(--craft-color-muted)',
              fontSize: 13,
              whiteSpace: 'nowrap',
            }}
            items={[
              ...(!PROJECT_DETAIL_PATHS.some((path) => matchPath(path, location.pathname)) && !(
                compactNavigation && (location.pathname === '/agent-connect' || location.pathname === '/account')
              ) ? [{
                title: (
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                    <BuildingIcon size={16} strokeWidth={1.5} aria-hidden />
                    {projectItems.length > 0 && !matchPath('/people/*', location.pathname)
                      && !matchPath('/members/:member', location.pathname) && location.pathname !== '/inbox' ? (
                    <Dropdown menu={scopeMenu} trigger={['click']}>
                      <Button
                        type="text"
                        data-testid="scope-switcher"
                        className="shell-scope"
                        style={{ maxWidth: compactNavigation ? 160 : 300, height: 32, paddingInline: 0 }}
                      >
                        <span className="shell-scope-label">{scopeLabel}</span>
                      </Button>
                    </Dropdown>
                    ) : <span data-testid="scope-label" className="shell-scope-label">{scopeLabel}</span>}
                  </span>
                ),
              }] : []),
              ...crumbs.map((crumb, index) => ({
                title: crumb.to ? (
                  <Link to={crumb.to} style={{ whiteSpace: 'nowrap' }}>{crumb.label}</Link>
                ) : (
                  <span
                    aria-current={index === crumbs.length - 1 ? 'page' : undefined}
                    title={crumb.label}
                    style={{
                      display: 'block',
                      flex: '0 1 auto',
                      minWidth: 0,
                      maxWidth: compactNavigation ? 160 : 320,
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                      color: 'var(--craft-color-ink)',
                      fontWeight: 500,
                    }}
                  >
                    {crumb.label}
                  </span>
                ),
              })),
            ]}
          />
          {compactNavigation && shellSource === 'demo' && <span className="shell-demo-note" data-testid="shell-demo-note">{t('shell.demoNote')}</span>}
          <SearchPanel
            projectKey={projectKey}
            renderTrigger={(openSearch) => !compactNavigation && !compactSearch ? (
              <Button
                disabled={revoked}
                className="shell-search"
                aria-label={t('shell.search')}
                aria-keyshortcuts="Meta+K Control+K"
                onClick={(event) => openSearch(event.currentTarget)}
                icon={<SearchIcon size={16} strokeWidth={1.5} aria-hidden />}
              >
                <span style={{ flex: 1 }}>{t('shell.search')}</span>
                <span
                  aria-hidden
                  style={{
                    height: 20,
                    padding: '0 6px',
                    border: `1px solid ${token.colorBorder}`,
                    borderRadius: 4,
                    color: 'var(--craft-color-muted)',
                    fontFamily: craftTokens.font.meta,
                    fontSize: 12,
                    lineHeight: '18px',
                  }}
                >
                  ⌘K
                </span>
              </Button>
            ) : null}
          />
          {compactSearch && !compactNavigation && <span className="shell-header-spacer" />}
          {location.pathname === '/workbench' && <PerspectiveSwitcher />}
          {!compactNavigation && avatarMenu}
        </Header>
        <Content className="shell-content">
          <DisplayTimeZoneProvider timeZone={displayTimeZone}>{children}</DisplayTimeZoneProvider>
        </Content>
      </Layout>
      </Layout>
    </PerspectiveProvider>
  );
}

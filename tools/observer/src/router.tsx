import { createBrowserRouter, Navigate, useLocation, type RouteObject } from 'react-router';
import { AccountPage } from './pages/AccountPage';
import { ActivityPage } from './pages/ActivityPage';
import { AgentConnectPage } from './pages/AgentConnectPage';
import { DocumentDetailPage } from './pages/DocumentDetailPage';
import { GoalDetailPage } from './pages/GoalDetailPage';
import { InboxPage } from './pages/InboxPage';
import { LessonsPage } from './pages/LessonsPage';
import { LoginPage } from './pages/LoginPage';
import { MembersPage, PERSON_ROUTE_BASE } from './pages/MembersPage';
import { PersonDetailPage } from './pages/PersonDetailPage';
import { ProjectsPage } from './pages/ProjectsPage';
import { ProjectShell } from './pages/ProjectShell';
import { SettingsPage } from './pages/SettingsPage';
import { TakeoverPage } from './pages/TakeoverPage';
import { TaskDetailPage } from './pages/TaskDetailPage';
import { UpdatePage } from './pages/UpdatePage';
import { WorkbenchPage } from './pages/WorkbenchPage';
import { RootLayout } from './RootLayout';

function LegacyRedirect({ to }: { to: string }) {
  const location = useLocation();
  return <Navigate to={{ pathname: to, search: location.search }} replace />;
}

export const routes: RouteObject[] = [
  {
    path: '/',
    element: <RootLayout />,
    children: [
      { index: true, element: <Navigate to="/workbench" replace /> },
      { path: 'workbench', element: <WorkbenchPage /> },
      { path: 'projects', element: <ProjectsPage /> },
      // ProjectShell routes all five project pages: overview, plan, dependencies, acceptance and knowledge.
      { path: 'projects/:project', element: <ProjectShell /> },
      { path: 'tasks/:task', element: <TaskDetailPage /> },
      { path: `${PERSON_ROUTE_BASE}/:id`, element: <PersonDetailPage /> },
      // Keep previously shared member links working while new rows use the designed person route.
      { path: 'members/:member', element: <PersonDetailPage /> },
      { path: 'goals/:goal', element: <GoalDetailPage /> },
      { path: 'documents/:document', element: <DocumentDetailPage /> },
      { path: 'updates', element: <UpdatePage /> },
      { path: 'updates/:update', element: <UpdatePage /> },
      { path: 'inbox', element: <InboxPage /> },
      { path: 'lessons', element: <LessonsPage /> },
      { path: 'members', element: <MembersPage /> },
      { path: 'activity', element: <ActivityPage /> },
      { path: 'settings', element: <SettingsPage /> },
      { path: 'takeover', element: <TakeoverPage /> },
      { path: 'takeover/:result', element: <TakeoverPage /> },
      { path: 'login', element: <LoginPage /> },
      // Account and Agent connection flows remain available outside the read-only business pages.
      { path: 'account', element: <AccountPage /> },
      { path: 'agent-connect', element: <AgentConnectPage /> },
      { path: 'home', element: <LegacyRedirect to="/workbench" /> },
      { path: 'knowledge', element: <LegacyRedirect to="/lessons" /> },
      { path: 'advanced', element: <LegacyRedirect to="/settings" /> },
      { path: '*', element: <Navigate to="/workbench" replace /> },
    ],
  },
];

/** Data router (createBrowserRouter) — ScrollRestoration lives in RootLayout. */
export const router = createBrowserRouter(routes);

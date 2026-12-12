import { useLocation, useNavigate } from 'react-router';

/** Only return through history when this app opened the detail for the same project.
 * The router restores the exact search, page and scroll position of that entry. */
export function useProjectNavigation(project: string | null) {
  const location = useLocation();
  const navigate = useNavigate();
  const fromProject = Boolean(project && location.state?.fromProject === project);
  const detailState = { fromProject: project };
  return {
    detailState,
    fromProject,
    open: (path: string) => navigate(path, { state: detailState }),
    back: (fallback: string) => fromProject ? navigate(-1) : navigate(fallback),
  };
}

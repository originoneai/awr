import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Alert, App, Button, Input, Modal, Spin } from 'antd';
import { CircleCheckIcon, FileTextIcon, FolderIcon } from '../icons/prototype-icons';
import { useId, useRef, useState, type DragEvent, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router';
import { ApiError, apiPost } from '../../lib/api';
import { collectLocalProjectFiles } from '../../lib/local-project-files';
import { projectPath } from '../../lib/project-path';
import type { DerivedTaskStatus } from '../../core/overview/types';
import { TaskStatusTag } from '../display/StatusTag';
import './CreateProjectModal.css';

interface CreateProjectResponse {
  ok: boolean;
  project?: {
    key: string;
    title?: string;
  };
}

export interface ImportStatusBreakdown {
  draft?: number;
  planned?: number;
  ready?: number;
  in_progress?: number;
  blocked?: number;
  archived?: number;
  cancelled?: number;
}

export interface ImportGoalSpec {
  key: string;
  title: string;
  status: string;
  success_criteria: string[];
}

export interface ImportWorkstreamSpec {
  key: string;
  title: string;
  goal_keys?: string[];
}

export interface ImportWorkSpec {
  key: string;
  title: string;
  personal_status: string;
  workstream_key?: string | null;
  acceptance: string[];
  dependencies: string[];
  goal_keys: string[];
  scope_paths?: string[];
  evidence_provenance_sha256s?: string[];
  checkpoint_provenance_sha256s?: string[];
}

export interface ImportPreviewData {
  suggested_key: string;
  suggested_title: string;
  source_project_key: string;
  matched_files: string[];
  request_id: string;
  provenance_sha256: string;
  strategy_a: {
    strategy: string;
    active_works_count: number;
    historical_baseline_count: number;
    cancelled_works_count: number;
    resolved_historical_dependencies: number;
    goals_count: number;
    status_breakdown?: ImportStatusBreakdown;
  };
  workstreams?: ImportWorkstreamSpec[];
  goals: ImportGoalSpec[];
  works: ImportWorkSpec[];
  warnings: string[];
}

export interface ImportPreviewResponse {
  ok: boolean;
  preview?: ImportPreviewData;
}

export function mapPersonalStatusToDerived(personalStatus: string): DerivedTaskStatus {
  switch (personalStatus.trim().toLowerCase()) {
    case 'claimed':
    case 'in_progress':
    case 'in-progress':
    case 'wip':
    case 'doing':
    case 'working':
      return 'running';
    case 'blocked':
    case 'waiting':
    case 'stuck':
      return 'waiting';
    case 'draft':
    case 'planned':
    case 'backlog':
    case 'todo':
      return 'planned';
    default:
      return 'ready';
  }
}

export function computeActiveStatusCounts(works: readonly ImportWorkSpec[], breakdown?: ImportStatusBreakdown) {
  if (breakdown) {
    return {
      running: breakdown.in_progress ?? 0,
      ready: breakdown.ready ?? 0,
      planned: (breakdown.planned ?? 0) + (breakdown.draft ?? 0),
      waiting: breakdown.blocked ?? 0,
    };
  }
  const counts = { running: 0, ready: 0, planned: 0, waiting: 0 };
  for (const work of works) {
    const raw = work.personal_status.trim().toLowerCase();
    if (HISTORICAL_STATUSES.has(raw)) continue;
    const mapped = mapPersonalStatusToDerived(raw);
    if (mapped === 'running') counts.running += 1;
    else if (mapped === 'waiting') counts.waiting += 1;
    else if (mapped === 'planned') counts.planned += 1;
    else counts.ready += 1;
  }
  return counts;
}

interface ImportApplyResponse {
  ok: boolean;
  project?: {
    key: string;
    title?: string;
  };
  bootstrap?: {
    active_works_count: number;
    historical_baseline_count: number;
    cancelled_works_count: number;
  };
}

type CreateMode = 'blank' | 'import';

const SLUG_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;
const HISTORICAL_STATUSES = new Set(['done', 'completed', 'archived', 'cancelled']);

function suggestSlug(title: string): string {
  return title
    .toLowerCase()
    .trim()
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);
}

/**
 * Restrained live-only project creation entry for tenant administrators (M2-2),
 * extended with zero-CLI local Personal project import (Strategy A atomic bootstrap).
 */
export function CreateProjectModal() {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const formId = useId();

  const folderInputRef = useRef<HTMLInputElement | null>(null);
  const filesInputRef = useRef<HTMLInputElement | null>(null);

  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<CreateMode>('blank');
  const [title, setTitle] = useState('');
  const [titleTouched, setTitleTouched] = useState(false);
  const [key, setKey] = useState('');
  const [keyTouched, setKeyTouched] = useState(false);
  const [workstreamTitle, setWorkstreamTitle] = useState('');
  const [importPreview, setImportPreview] = useState<ImportPreviewData | null>(null);
  const [isDragging, setIsDragging] = useState(false);
  const [errorText, setErrorText] = useState<string | null>(null);

  const resetForm = () => {
    setMode('blank');
    setTitle('');
    setTitleTouched(false);
    setKey('');
    setKeyTouched(false);
    setWorkstreamTitle('');
    setImportPreview(null);
    setIsDragging(false);
    setErrorText(null);
    if (folderInputRef.current) folderInputRef.current.value = '';
    if (filesInputRef.current) filesInputRef.current.value = '';
  };

  const previewMutation = useMutation({
    mutationFn: async (inputFiles: FileList | readonly File[]) => {
      const collected = await collectLocalProjectFiles(inputFiles);
      if (collected.files.length === 0) {
        if (collected.tooLarge) {
          throw new Error('TOO_LARGE');
        }
        throw new Error('NO_FILES');
      }
      return apiPost<ImportPreviewResponse>('/api/team/projects/import/preview', {
        files: collected.files,
        ...(collected.folderHint ? { folder_hint: collected.folderHint } : {}),
      });
    },
    onSuccess: (result) => {
      const preview = result.preview;
      if (!preview) {
        setImportPreview(null);
        setErrorText(t('projects.create.errorImportParse'));
        return;
      }
      setImportPreview(preview);
      setErrorText(null);
      if (!titleTouched && preview.suggested_title) {
        setTitle(preview.suggested_title);
      }
      if (!keyTouched && preview.suggested_key) {
        setKey(preview.suggested_key);
      }
    },
    onError: (err) => {
      setImportPreview(null);
      if (err instanceof Error && err.message === 'NO_FILES') {
        setErrorText(t('projects.create.errorNoFiles'));
        return;
      }
      if (err instanceof Error && err.message === 'TOO_LARGE') {
        setErrorText(t('projects.create.errorImportTooLarge'));
        return;
      }
      if (err instanceof ApiError) {
        if (err.code === 'BodyTooLarge') {
          setErrorText(t('projects.create.errorImportTooLarge'));
          return;
        }
        if (err.code === 'Forbidden' || err.code === 'Unauthenticated') {
          setErrorText(t('projects.create.errorForbidden'));
          return;
        }
        if (err.code === 'ImportParseFailed' || err.code === 'InvalidInput') {
          setErrorText(t('projects.create.errorImportParse'));
          return;
        }
      }
      setErrorText(t('projects.create.errorImportParse'));
    },
  });

  const createMutation = useMutation({
    mutationFn: () => {
      const trimmedTitle = title.trim();
      const trimmedKey = key.trim();
      const trimmedWs = workstreamTitle.trim();
      return apiPost<CreateProjectResponse>('/api/team/projects/create', {
        title: trimmedTitle,
        key: trimmedKey,
        ...(trimmedWs ? { workstream_title: trimmedWs } : {}),
      });
    },
    onSuccess: async (result) => {
      const createdKey = result.project?.key ?? key.trim();
      await queryClient.invalidateQueries({ queryKey: ['team', 'projects'] });
      message.success(t('projects.create.success'));
      setOpen(false);
      resetForm();
      if (createdKey) navigate(projectPath(createdKey));
    },
    onError: (err) => {
      if (err instanceof ApiError) {
        if (err.code === 'ProjectAlreadyExists') {
          setErrorText(t('projects.create.errorExists'));
          return;
        }
        if (err.code === 'Forbidden' || err.code === 'Unauthenticated') {
          setErrorText(t('projects.create.errorForbidden'));
          return;
        }
      }
      setErrorText(t('projects.create.errorGeneric'));
    },
  });

  const importApplyMutation = useMutation({
    mutationFn: () => {
      if (!importPreview) throw new Error('SELECT_FIRST');
      const trimmedTitle = title.trim();
      const trimmedKey = key.trim();
      const trimmedWs = workstreamTitle.trim();
      return apiPost<ImportApplyResponse>('/api/team/projects/import/apply', {
        title: trimmedTitle,
        key: trimmedKey,
        ...(trimmedWs ? { workstream_title: trimmedWs } : {}),
        request_id: importPreview.request_id,
        source_project_key: importPreview.source_project_key,
        provenance_sha256: importPreview.provenance_sha256,
        ...(importPreview.workstreams && importPreview.workstreams.length > 0
          ? { workstreams: importPreview.workstreams }
          : {}),
        goals: importPreview.goals,
        works: importPreview.works,
      });
    },
    onSuccess: async (result) => {
      const createdKey = result.project?.key ?? key.trim();
      const activeCount = result.bootstrap?.active_works_count ?? importPreview?.strategy_a.active_works_count ?? 0;
      const archivedCount =
        result.bootstrap?.historical_baseline_count ?? importPreview?.strategy_a.historical_baseline_count ?? 0;
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['team', 'projects'] }),
        queryClient.invalidateQueries({ queryKey: ['team', 'overview'] }),
      ]);
      message.success(
        t('projects.create.successImport', { active: activeCount, archived: archivedCount }),
      );
      setOpen(false);
      resetForm();
      if (createdKey) navigate(projectPath(createdKey));
    },
    onError: (err) => {
      if (err instanceof ApiError) {
        if (err.code === 'ProjectAlreadyExists') {
          setErrorText(t('projects.create.errorExists'));
          return;
        }
        if (err.code === 'Forbidden' || err.code === 'Unauthenticated') {
          setErrorText(t('projects.create.errorForbidden'));
          return;
        }
        if (err.code === 'BodyTooLarge') {
          setErrorText(t('projects.create.errorImportTooLarge'));
          return;
        }
      }
      setErrorText(t('projects.create.errorGeneric'));
    },
  });

  const isSubmitting = createMutation.isPending || importApplyMutation.isPending;

  const handleTitleChange = (nextTitle: string) => {
    setTitle(nextTitle);
    setTitleTouched(true);
    setErrorText(null);
    if (!keyTouched) {
      const autoSlug = suggestSlug(nextTitle);
      if (autoSlug) setKey(autoSlug);
    }
  };

  const handleFilesSelected = (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0) return;
    const files = Array.from(fileList);
    setErrorText(null);
    previewMutation.mutate(files);
  };

  const handleDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setIsDragging(false);
    if (event.dataTransfer?.files && event.dataTransfer.files.length > 0) {
      const files = Array.from(event.dataTransfer.files);
      setErrorText(null);
      previewMutation.mutate(files);
    }
  };

  const handleSubmit = (event?: FormEvent) => {
    if (event) event.preventDefault();
    if (isSubmitting || previewMutation.isPending) return;
    if (mode === 'import' && !importPreview) {
      setErrorText(t('projects.create.errorSelectFirst'));
      return;
    }
    const trimmedTitle = title.trim();
    const trimmedKey = key.trim();
    if (!trimmedTitle) {
      setErrorText(t('projects.create.errorTitleRequired'));
      return;
    }
    if (!SLUG_RE.test(trimmedKey)) {
      setErrorText(t('projects.create.errorKeyInvalid'));
      return;
    }
    setErrorText(null);
    if (mode === 'import') {
      importApplyMutation.mutate();
    } else {
      createMutation.mutate();
    }
  };

  const activePreviewTasks = importPreview
    ? importPreview.works.filter((w) => !HISTORICAL_STATUSES.has(w.personal_status.toLowerCase()))
    : [];
  const activeStatusCounts = importPreview
    ? computeActiveStatusCounts(importPreview.works, importPreview.strategy_a.status_breakdown)
    : null;

  return (
    <>
      <Button
        type="primary"
        data-testid="create-project-trigger"
        onClick={() => setOpen(true)}
      >
        {t('projects.create.button')}
      </Button>
      <Modal
        open={open}
        width={mode === 'import' ? 560 : 500}
        title={t('projects.create.modalTitle')}
        okText={mode === 'import' ? t('projects.create.submitImport') : t('projects.create.submit')}
        cancelText={t('projects.create.cancel')}
        confirmLoading={isSubmitting}
        okButtonProps={{
          htmlType: 'submit',
          form: formId,
        }}
        onCancel={() => {
          if (isSubmitting) return;
          setOpen(false);
          resetForm();
        }}
        destroyOnHidden
      >
        <form
          id={formId}
          className="create-project-form"
          data-testid="create-project-modal"
          onSubmit={handleSubmit}
          noValidate
        >
          <fieldset className="create-project-mode-fieldset">
            <legend className="create-project-label">{t('projects.create.modeLabel')}</legend>
            <div className="create-project-mode-grid">
              <label
                className={`create-project-mode-option${mode === 'blank' ? ' is-selected' : ''}`}
                data-testid="create-mode-blank"
              >
                <input
                  type="radio"
                  name="create-project-mode"
                  value="blank"
                  className="create-project-visually-hidden"
                  checked={mode === 'blank'}
                  onChange={() => {
                    setMode('blank');
                    setErrorText(null);
                  }}
                />
                <span>{t('projects.create.modeBlank')}</span>
              </label>
              <label
                className={`create-project-mode-option${mode === 'import' ? ' is-selected' : ''}`}
                data-testid="create-mode-import"
              >
                <input
                  type="radio"
                  name="create-project-mode"
                  value="import"
                  className="create-project-visually-hidden"
                  checked={mode === 'import'}
                  onChange={() => {
                    setMode('import');
                    setErrorText(null);
                  }}
                />
                <span>{t('projects.create.modeImport')}</span>
              </label>
            </div>
          </fieldset>

          {errorText ? (
            <div role="alert" aria-live="polite">
              <Alert type="error" showIcon title={errorText} />
            </div>
          ) : null}

          {mode === 'import' ? (
            <div className="create-project-field">
              <span className="create-project-label">{t('projects.create.importHeading')}</span>
              <input
                ref={folderInputRef}
                type="file"
                className="create-project-visually-hidden"
                data-testid="import-folder-input"
                aria-label={t('projects.create.pickFolder')}
                multiple
                {...({ webkitdirectory: '', directory: '' } as Record<string, string>)}
                onChange={(event) => {
                  handleFilesSelected(event.target.files);
                  event.target.value = '';
                }}
              />
              <input
                ref={filesInputRef}
                type="file"
                className="create-project-visually-hidden"
                data-testid="import-files-input"
                aria-label={t('projects.create.pickFiles')}
                accept=".md,.markdown,.yaml,.yml,.toml,.json"
                multiple
                onChange={(event) => {
                  handleFilesSelected(event.target.files);
                  event.target.value = '';
                }}
              />

              {previewMutation.isPending ? (
                <div className="create-project-parsing" role="status" aria-live="polite">
                  <Spin size="small" />
                  <span>{t('projects.create.parsing')}</span>
                </div>
              ) : importPreview ? (
                <div
                  className="create-project-preview"
                  data-testid="import-preview-card"
                  role="status"
                  aria-live="polite"
                >
                  <div className="create-project-preview-head">
                    <span className="create-project-preview-matched">
                      <CircleCheckIcon size={16} aria-hidden="true" />
                      {t('projects.create.previewMatched', {
                        count: importPreview.matched_files.length,
                      })}
                    </span>
                    <Button
                      type="link"
                      size="small"
                      htmlType="button"
                      onClick={() => {
                        setImportPreview(null);
                        setTitleTouched(false);
                        setKeyTouched(false);
                        setErrorText(null);
                      }}
                    >
                      {t('projects.create.reselectFolder')}
                    </Button>
                  </div>

                  <div className="create-project-preview-metrics">
                    <div className="create-project-metric">
                      <span className="create-project-metric-value" data-testid="preview-active-count">
                        {importPreview.strategy_a.active_works_count}
                      </span>
                      <span className="create-project-metric-label">
                        {t('projects.create.previewActive')}
                      </span>
                    </div>
                    <div className="create-project-metric">
                      <span className="create-project-metric-value" data-testid="preview-archived-count">
                        {importPreview.strategy_a.historical_baseline_count}
                      </span>
                      <span className="create-project-metric-label">
                        {t('projects.create.previewArchived')}
                      </span>
                    </div>
                    <div className="create-project-metric">
                      <span className="create-project-metric-value" data-testid="preview-goals-count">
                        {importPreview.strategy_a.goals_count}
                      </span>
                      <span className="create-project-metric-label">
                        {t('projects.create.previewGoals')}
                      </span>
                    </div>
                    {importPreview.workstreams && importPreview.workstreams.length > 0 ? (
                      <div className="create-project-metric">
                        <span className="create-project-metric-value" data-testid="preview-workstreams-count">
                          {importPreview.workstreams.length}
                        </span>
                        <span className="create-project-metric-label">
                          {t('projects.create.previewWorkstreams')}
                        </span>
                      </div>
                    ) : null}
                    {importPreview.strategy_a.cancelled_works_count > 0 ? (
                      <div className="create-project-metric">
                        <span className="create-project-metric-value">
                          {importPreview.strategy_a.cancelled_works_count}
                        </span>
                        <span className="create-project-metric-label">
                          {t('projects.create.previewCancelled')}
                        </span>
                      </div>
                    ) : null}
                  </div>

                  {activeStatusCounts && (activeStatusCounts.running + activeStatusCounts.ready + activeStatusCounts.planned + activeStatusCounts.waiting > 0) ? (
                    <div className="create-project-status-strip" data-testid="import-status-breakdown">
                      {activeStatusCounts.running > 0 ? (
                        <span className="create-project-status-pill">
                          {t('projects.create.previewStatusRunning', { count: activeStatusCounts.running })}
                        </span>
                      ) : null}
                      {activeStatusCounts.ready > 0 ? (
                        <span className="create-project-status-pill">
                          {t('projects.create.previewStatusReady', { count: activeStatusCounts.ready })}
                        </span>
                      ) : null}
                      {activeStatusCounts.planned > 0 ? (
                        <span className="create-project-status-pill">
                          {t('projects.create.previewStatusPlanned', { count: activeStatusCounts.planned })}
                        </span>
                      ) : null}
                      {activeStatusCounts.waiting > 0 ? (
                        <span className="create-project-status-pill">
                          {t('projects.create.previewStatusWaiting', { count: activeStatusCounts.waiting })}
                        </span>
                      ) : null}
                    </div>
                  ) : null}

                  <ul className="create-project-preview-notes">
                    {importPreview.strategy_a.resolved_historical_dependencies > 0 ? (
                      <li>
                        {t('projects.create.previewDepsResolved', {
                          count: importPreview.strategy_a.resolved_historical_dependencies,
                        })}
                      </li>
                    ) : null}
                    <li>{t('projects.create.previewOwnerNote')}</li>
                  </ul>

                  {activePreviewTasks.length > 0 ? (
                    <div className="create-project-preview-tasks">
                      <span className="create-project-preview-tasks-title">
                        {t('projects.create.previewTasksHeading')}
                      </span>
                      <ul className="create-project-preview-task-list">
                        {activePreviewTasks.slice(0, 4).map((task) => (
                          <li key={task.key} className="create-project-preview-task-row">
                            <span className="create-project-preview-task-title">{task.title}</span>
                            <TaskStatusTag status={mapPersonalStatusToDerived(task.personal_status)} />
                          </li>
                        ))}
                      </ul>
                      {activePreviewTasks.length > 4 ? (
                        <span className="create-project-preview-more">
                          {t('projects.create.previewMoreTasks', {
                            count: activePreviewTasks.length - 4,
                          })}
                        </span>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              ) : (
                <div
                  className={`create-project-dropzone${isDragging ? ' is-dragging' : ''}`}
                  data-testid="import-dropzone"
                  onDragOver={(event) => {
                    event.preventDefault();
                    setIsDragging(true);
                  }}
                  onDragLeave={() => setIsDragging(false)}
                  onDrop={handleDrop}
                >
                  <p className="create-project-dropzone-desc">{t('projects.create.importDesc')}</p>
                  <div className="create-project-dropzone-actions">
                    <Button
                      htmlType="button"
                      icon={<FolderIcon size={15} aria-hidden="true" />}
                      onClick={() => folderInputRef.current?.click()}
                    >
                      {t('projects.create.pickFolder')}
                    </Button>
                    <Button
                      htmlType="button"
                      icon={<FileTextIcon size={15} aria-hidden="true" />}
                      onClick={() => filesInputRef.current?.click()}
                    >
                      {t('projects.create.pickFiles')}
                    </Button>
                  </div>
                </div>
              )}
            </div>
          ) : null}

          <div className="create-project-field">
            <label htmlFor="create-project-name" className="create-project-label">
              {t('projects.create.nameLabel')}
            </label>
            <Input
              id="create-project-name"
              name="title"
              required
              value={title}
              maxLength={120}
              placeholder={t('projects.create.namePlaceholder')}
              onChange={(event) => handleTitleChange(event.target.value)}
            />
          </div>
          <div className="create-project-field">
            <label htmlFor="create-project-key" className="create-project-label">
              {t('projects.create.keyLabel')}
            </label>
            <Input
              id="create-project-key"
              name="key"
              required
              autoCorrect="off"
              autoCapitalize="none"
              spellCheck={false}
              aria-describedby="create-project-key-hint"
              value={key}
              maxLength={64}
              placeholder={t('projects.create.keyPlaceholder')}
              onChange={(event) => {
                setKeyTouched(true);
                setKey(event.target.value);
                setErrorText(null);
              }}
            />
            <span id="create-project-key-hint" className="create-project-hint">
              {t('projects.create.keyHint')}
            </span>
          </div>
          <div className="create-project-field">
            <label htmlFor="create-project-workstream" className="create-project-label">
              {t('projects.create.workstreamLabel')}
            </label>
            <Input
              id="create-project-workstream"
              name="workstream_title"
              value={workstreamTitle}
              maxLength={120}
              placeholder={t('projects.create.workstreamPlaceholder')}
              onChange={(event) => {
                setWorkstreamTitle(event.target.value);
                setErrorText(null);
              }}
            />
          </div>
        </form>
      </Modal>
    </>
  );
}

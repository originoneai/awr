import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Alert, App, Button, Modal, Spin } from 'antd';
import { useRef, useState, type DragEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { ApiError, apiPost } from '../../lib/api';
import { collectLocalProjectFiles } from '../../lib/local-project-files';
import { requestFreshProjectRead } from '../../lib/queries';
import { TaskStatusTag } from '../display/StatusTag';
import { CircleCheckIcon, FileTextIcon, FolderIcon } from '../icons/prototype-icons';
import {
  computeActiveStatusCounts,
  mapPersonalStatusToDerived,
  type ImportPreviewData,
  type ImportPreviewResponse,
} from './CreateProjectModal';
import './CreateProjectModal.css';

interface ImportSyncResponse {
  ok: boolean;
  sync?: {
    added_works_count?: number;
    updated_works_count?: number;
    status_updated_count?: number;
    preserved_team_works_count?: number;
    skipped_live_team_works?: string[];
  };
}

const HISTORICAL_STATUSES = new Set(['done', 'completed', 'complete', 'finished', 'closed', 'archived', 'cancelled', 'canceled']);

export function SyncPersonalModal({
  projectKey,
  projectTitle,
}: {
  projectKey: string;
  projectTitle: string;
}) {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const queryClient = useQueryClient();

  const folderInputRef = useRef<HTMLInputElement | null>(null);
  const filesInputRef = useRef<HTMLInputElement | null>(null);

  const [open, setOpen] = useState(false);
  const [preview, setPreview] = useState<ImportPreviewData | null>(null);
  const [isDragging, setIsDragging] = useState(false);
  const [errorText, setErrorText] = useState<string | null>(null);

  const reset = () => {
    setPreview(null);
    setIsDragging(false);
    setErrorText(null);
    if (folderInputRef.current) folderInputRef.current.value = '';
    if (filesInputRef.current) filesInputRef.current.value = '';
  };

  const previewMutation = useMutation({
    mutationFn: async (inputFiles: FileList | readonly File[]) => {
      const collected = await collectLocalProjectFiles(inputFiles);
      if (collected.files.length === 0) {
        if (collected.tooLarge) throw new Error('TOO_LARGE');
        throw new Error('NO_FILES');
      }
      return apiPost<ImportPreviewResponse>('/api/team/projects/import/preview', {
        files: collected.files,
        ...(collected.folderHint ? { folder_hint: collected.folderHint } : {}),
      });
    },
    onSuccess: (result) => {
      if (!result.preview) {
        setPreview(null);
        setErrorText(t('projects.create.errorImportParse'));
        return;
      }
      setPreview(result.preview);
      setErrorText(null);
    },
    onError: (err) => {
      setPreview(null);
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
          setErrorText(t('projects.sync.errorForbidden'));
          return;
        }
      }
      setErrorText(t('projects.create.errorImportParse'));
    },
  });

  const syncMutation = useMutation({
    mutationFn: () => {
      if (!preview) throw new Error('SELECT_FIRST');
      const syncRequestId = preview.request_id.startsWith('web-import-')
        ? `web-sync-${preview.request_id.slice('web-import-'.length)}`
        : `web-sync-${preview.request_id}`.slice(0, 128);
      return apiPost<ImportSyncResponse>('/api/team/projects/import/sync', {
        key: projectKey,
        request_id: syncRequestId,
        source_project_key: preview.source_project_key,
        provenance_sha256: preview.provenance_sha256,
        ...(preview.workstreams && preview.workstreams.length > 0
          ? { workstreams: preview.workstreams }
          : {}),
        goals: preview.goals,
        works: preview.works,
      });
    },
    onSuccess: async (result) => {
      const receipt = result.sync ?? {};
      const statusUpdated = receipt.status_updated_count ?? 0;
      const added = receipt.added_works_count ?? 0;
      const updated = receipt.updated_works_count ?? 0;
      const skipped = receipt.skipped_live_team_works?.length ?? 0;

      requestFreshProjectRead(projectKey);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['team', 'projects'] }),
        queryClient.invalidateQueries({ queryKey: ['team', 'overview', projectKey] }),
        queryClient.invalidateQueries({ queryKey: ['team', 'overview-model', projectKey] }),
        queryClient.invalidateQueries({ queryKey: ['team', 'read'] }),
      ]);

      message.success(
        skipped > 0
          ? t('projects.sync.successWithSkipped', { statusUpdated, added, skipped })
          : t('projects.sync.success', { statusUpdated, added, updated }),
      );
      setOpen(false);
      reset();
    },
    onError: (err) => {
      if (err instanceof ApiError) {
        if (err.code === 'Forbidden' || err.code === 'Unauthenticated') {
          setErrorText(t('projects.sync.errorForbidden'));
          return;
        }
        if (err.code === 'BodyTooLarge') {
          setErrorText(t('projects.create.errorImportTooLarge'));
          return;
        }
      }
      setErrorText(t('projects.sync.errorGeneric'));
    },
  });

  const handleFilesSelected = (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0) return;
    setErrorText(null);
    previewMutation.mutate(Array.from(fileList));
  };

  const handleDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setIsDragging(false);
    if (event.dataTransfer?.files && event.dataTransfer.files.length > 0) {
      setErrorText(null);
      previewMutation.mutate(Array.from(event.dataTransfer.files));
    }
  };

  const activePreviewTasks = preview
    ? preview.works.filter((w) => !HISTORICAL_STATUSES.has(w.personal_status.toLowerCase()))
    : [];
  const statusCounts = preview
    ? computeActiveStatusCounts(preview.works, preview.strategy_a.status_breakdown)
    : null;

  return (
    <>
      <Button
        size="small"
        data-testid="sync-personal-trigger"
        onClick={() => setOpen(true)}
      >
        {t('projects.sync.button')}
      </Button>
      <Modal
        open={open}
        width={560}
        title={t('projects.sync.modalTitle')}
        okText={t('projects.sync.submit')}
        cancelText={t('projects.create.cancel')}
        confirmLoading={syncMutation.isPending}
        okButtonProps={{
          disabled: !preview || previewMutation.isPending,
        }}
        onOk={() => {
          if (!preview) {
            setErrorText(t('projects.create.errorSelectFirst'));
            return;
          }
          setErrorText(null);
          syncMutation.mutate();
        }}
        onCancel={() => {
          if (syncMutation.isPending) return;
          setOpen(false);
          reset();
        }}
        destroyOnHidden
      >
        <div className="create-project-form" data-testid="sync-personal-modal">
          {errorText ? (
            <div role="alert" aria-live="polite">
              <Alert type="error" showIcon title={errorText} />
            </div>
          ) : null}

          <div className="create-project-field">
            <input
              ref={folderInputRef}
              type="file"
              className="create-project-visually-hidden"
              data-testid="sync-folder-input"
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
              data-testid="sync-files-input"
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
            ) : preview ? (
              <div
                className="create-project-preview"
                data-testid="sync-preview-card"
                role="status"
                aria-live="polite"
              >
                <div className="create-project-preview-head">
                  <span className="create-project-preview-matched">
                    <CircleCheckIcon size={16} aria-hidden="true" />
                    {t('projects.create.previewMatched', {
                      count: preview.matched_files.length,
                    })}
                  </span>
                  <Button
                    type="link"
                    size="small"
                    htmlType="button"
                    onClick={() => {
                      setPreview(null);
                      setErrorText(null);
                    }}
                  >
                    {t('projects.create.reselectFolder')}
                  </Button>
                </div>

                <div className="create-project-preview-metrics">
                  <div className="create-project-metric">
                    <span className="create-project-metric-value" data-testid="sync-preview-active-count">
                      {preview.strategy_a.active_works_count}
                    </span>
                    <span className="create-project-metric-label">
                      {t('projects.create.previewActive')}
                    </span>
                  </div>
                  <div className="create-project-metric">
                    <span className="create-project-metric-value" data-testid="sync-preview-archived-count">
                      {preview.strategy_a.historical_baseline_count}
                    </span>
                    <span className="create-project-metric-label">
                      {t('projects.create.previewArchived')}
                    </span>
                  </div>
                  <div className="create-project-metric">
                    <span className="create-project-metric-value" data-testid="sync-preview-goals-count">
                      {preview.strategy_a.goals_count}
                    </span>
                    <span className="create-project-metric-label">
                      {t('projects.create.previewGoals')}
                    </span>
                  </div>
                  {preview.workstreams && preview.workstreams.length > 0 ? (
                    <div className="create-project-metric">
                      <span className="create-project-metric-value" data-testid="sync-preview-workstreams-count">
                        {preview.workstreams.length}
                      </span>
                      <span className="create-project-metric-label">
                        {t('projects.create.previewWorkstreams')}
                      </span>
                    </div>
                  ) : null}
                  {preview.strategy_a.cancelled_works_count > 0 ? (
                    <div className="create-project-metric">
                      <span className="create-project-metric-value">
                        {preview.strategy_a.cancelled_works_count}
                      </span>
                      <span className="create-project-metric-label">
                        {t('projects.create.previewCancelled')}
                      </span>
                    </div>
                  ) : null}
                </div>

                {statusCounts && (statusCounts.running + statusCounts.ready + statusCounts.planned + statusCounts.waiting > 0) ? (
                  <div className="create-project-status-strip" data-testid="sync-status-breakdown">
                    {statusCounts.running > 0 ? (
                      <span className="create-project-status-pill">
                        {t('projects.create.previewStatusRunning', { count: statusCounts.running })}
                      </span>
                    ) : null}
                    {statusCounts.ready > 0 ? (
                      <span className="create-project-status-pill">
                        {t('projects.create.previewStatusReady', { count: statusCounts.ready })}
                      </span>
                    ) : null}
                    {statusCounts.planned > 0 ? (
                      <span className="create-project-status-pill">
                        {t('projects.create.previewStatusPlanned', { count: statusCounts.planned })}
                      </span>
                    ) : null}
                    {statusCounts.waiting > 0 ? (
                      <span className="create-project-status-pill">
                        {t('projects.create.previewStatusWaiting', { count: statusCounts.waiting })}
                      </span>
                    ) : null}
                  </div>
                ) : null}

                <ul className="create-project-preview-notes">
                  <li>{t('projects.sync.protectNote')}</li>
                  {preview.strategy_a.resolved_historical_dependencies > 0 ? (
                    <li>
                      {t('projects.create.previewDepsResolved', {
                        count: preview.strategy_a.resolved_historical_dependencies,
                      })}
                    </li>
                  ) : null}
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
                data-testid="sync-dropzone"
                onDragOver={(event) => {
                  event.preventDefault();
                  setIsDragging(true);
                }}
                onDragLeave={() => setIsDragging(false)}
                onDrop={handleDrop}
              >
                <p className="create-project-dropzone-desc">
                  {t('projects.sync.desc', { project: projectTitle })}
                </p>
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
        </div>
      </Modal>
    </>
  );
}

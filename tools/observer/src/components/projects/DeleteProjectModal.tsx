import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Alert, App, Button, Input, Modal } from 'antd';
import { useId, useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router';
import { ApiError, apiPost } from '../../lib/api';
import './CreateProjectModal.css';

interface DeleteProjectResponse {
  ok: boolean;
  deleted?: {
    deleted_key?: string;
    project_id?: string;
  };
}

/**
 * High-risk administrator project deletion trigger with red danger styling
 * and explicit typed double confirmation of the project short identifier.
 */
export function DeleteProjectModal({
  projectKey,
  projectTitle,
}: {
  projectKey: string;
  projectTitle: string;
}) {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const formId = useId();

  const [open, setOpen] = useState(false);
  const [confirmKey, setConfirmKey] = useState('');
  const [reason, setReason] = useState('');
  const [errorText, setErrorText] = useState<string | null>(null);

  const reset = () => {
    setConfirmKey('');
    setReason('');
    setErrorText(null);
  };

  const deleteMutation = useMutation({
    mutationFn: () => {
      const trimmedConfirm = confirmKey.trim();
      const trimmedReason = reason.trim();
      return apiPost<DeleteProjectResponse>('/api/team/projects/delete', {
        key: projectKey,
        confirm_key: trimmedConfirm,
        ...(trimmedReason ? { reason: trimmedReason } : {}),
      });
    },
    onSuccess: async () => {
      queryClient.removeQueries({ queryKey: ['team', 'overview', projectKey] });
      queryClient.removeQueries({ queryKey: ['team', 'overview-model', projectKey] });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['team', 'projects'] }),
        queryClient.invalidateQueries({ queryKey: ['team', 'portfolio'] }),
      ]);
      message.success(t('projects.delete.success', { project: projectTitle }));
      setOpen(false);
      reset();
      navigate('/projects', { replace: true });
    },
    onError: (err) => {
      if (err instanceof ApiError) {
        if (err.code === 'ConfirmKeyMismatch') {
          setErrorText(t('projects.delete.errorMismatch'));
          return;
        }
        if (err.code === 'WritebackRefused') {
          setErrorText(t('projects.delete.errorLastProject'));
          return;
        }
        if (err.code === 'Forbidden' || err.code === 'Unauthenticated') {
          setErrorText(t('projects.delete.errorForbidden'));
          return;
        }
      }
      setErrorText(t('projects.delete.errorGeneric'));
    },
  });

  const confirmed = confirmKey.trim() === projectKey;

  const handleSubmit = (event?: FormEvent) => {
    if (event) event.preventDefault();
    if (deleteMutation.isPending) return;
    if (!confirmed) {
      setErrorText(t('projects.delete.errorMismatch'));
      return;
    }
    setErrorText(null);
    deleteMutation.mutate();
  };

  return (
    <>
      <Button
        danger
        size="small"
        data-testid="delete-project-trigger"
        onClick={() => setOpen(true)}
      >
        {t('projects.delete.button')}
      </Button>
      <Modal
        open={open}
        width={500}
        title={t('projects.delete.modalTitle')}
        okText={t('projects.delete.submit')}
        cancelText={t('projects.delete.cancel')}
        confirmLoading={deleteMutation.isPending}
        okButtonProps={{
          danger: true,
          type: 'primary',
          htmlType: 'submit',
          form: formId,
          disabled: !confirmed || deleteMutation.isPending,
        }}
        onCancel={() => {
          if (deleteMutation.isPending) return;
          setOpen(false);
          reset();
        }}
        destroyOnHidden
      >
        <form
          id={formId}
          className="create-project-form"
          data-testid="delete-project-modal"
          onSubmit={handleSubmit}
          noValidate
        >
          <Alert
            type="error"
            showIcon
            title={t('projects.delete.warningTitle')}
            description={t('projects.delete.warningDesc', { project: projectTitle })}
          />

          {errorText ? (
            <div role="alert" aria-live="polite">
              <Alert type="error" showIcon title={errorText} />
            </div>
          ) : null}

          <div className="create-project-field">
            <div className="delete-project-confirm-head">
              <label htmlFor="delete-project-confirm-key" className="create-project-label">
                {t('projects.delete.confirmLabel')}
              </label>
              <code className="delete-project-key-pill" data-testid="delete-project-key-badge">
                {projectKey}
              </code>
            </div>
            <Input
              id="delete-project-confirm-key"
              name="confirm_key"
              data-testid="delete-project-confirm-input"
              autoComplete="off"
              autoCorrect="off"
              autoCapitalize="none"
              spellCheck={false}
              value={confirmKey}
              maxLength={64}
              placeholder={t('projects.delete.confirmPlaceholder', { key: projectKey })}
              onChange={(event) => {
                setConfirmKey(event.target.value);
                setErrorText(null);
              }}
            />
          </div>

          <div className="create-project-field">
            <label htmlFor="delete-project-reason" className="create-project-label">
              {t('projects.delete.reasonLabel')}
            </label>
            <Input
              id="delete-project-reason"
              name="reason"
              data-testid="delete-project-reason-input"
              value={reason}
              maxLength={240}
              placeholder={t('projects.delete.reasonPlaceholder')}
              onChange={(event) => {
                setReason(event.target.value);
                setErrorText(null);
              }}
            />
          </div>
        </form>
      </Modal>
    </>
  );
}

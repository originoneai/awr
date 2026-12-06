import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Alert, App, Button, Input, Modal } from 'antd';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router';
import { ApiError, apiPost } from '../../lib/api';
import { projectPath } from '../../lib/project-path';
import './CreateProjectModal.css';

interface CreateProjectResponse {
  ok: boolean;
  project?: {
    key: string;
    title?: string;
  };
}

const SLUG_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;

function suggestSlug(title: string): string {
  return title
    .toLowerCase()
    .trim()
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);
}

/**
 * Restrained live-only project creation entry for tenant administrators (M2-2).
 * Keeps zero protocol fields in the UI: only project name, short URL slug,
 * and an optional initial workstream name.
 */
export function CreateProjectModal() {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const queryClient = useQueryClient();

  const [open, setOpen] = useState(false);
  const [title, setTitle] = useState('');
  const [key, setKey] = useState('');
  const [keyTouched, setKeyTouched] = useState(false);
  const [workstreamTitle, setWorkstreamTitle] = useState('');
  const [errorText, setErrorText] = useState<string | null>(null);

  const resetForm = () => {
    setTitle('');
    setKey('');
    setKeyTouched(false);
    setWorkstreamTitle('');
    setErrorText(null);
  };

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

  const handleTitleChange = (nextTitle: string) => {
    setTitle(nextTitle);
    setErrorText(null);
    if (!keyTouched) {
      const autoSlug = suggestSlug(nextTitle);
      if (autoSlug) setKey(autoSlug);
    }
  };

  const handleSubmit = () => {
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
    createMutation.mutate();
  };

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
        title={t('projects.create.modalTitle')}
        okText={t('projects.create.submit')}
        cancelText={t('projects.create.cancel')}
        confirmLoading={createMutation.isPending}
        onOk={handleSubmit}
        onCancel={() => {
          if (createMutation.isPending) return;
          setOpen(false);
          resetForm();
        }}
        destroyOnHidden
      >
        <div className="create-project-form" data-testid="create-project-modal">
          {errorText ? <Alert type="error" showIcon title={errorText} /> : null}
          <div className="create-project-field">
            <label htmlFor="create-project-name" className="create-project-label">{t('projects.create.nameLabel')}</label>
            <Input
              id="create-project-name"
              value={title}
              maxLength={120}
              placeholder={t('projects.create.namePlaceholder')}
              onChange={(event) => handleTitleChange(event.target.value)}
            />
          </div>
          <div className="create-project-field">
            <label htmlFor="create-project-key" className="create-project-label">{t('projects.create.keyLabel')}</label>
            <Input
              id="create-project-key"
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
            <span id="create-project-key-hint" className="create-project-hint">{t('projects.create.keyHint')}</span>
          </div>
          <div className="create-project-field">
            <label htmlFor="create-project-workstream" className="create-project-label">{t('projects.create.workstreamLabel')}</label>
            <Input
              id="create-project-workstream"
              value={workstreamTitle}
              maxLength={120}
              placeholder={t('projects.create.workstreamPlaceholder')}
              onChange={(event) => {
                setWorkstreamTitle(event.target.value);
                setErrorText(null);
              }}
            />
          </div>
        </div>
      </Modal>
    </>
  );
}

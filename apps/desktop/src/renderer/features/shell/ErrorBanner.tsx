import type { ReactElement } from 'react';
import type { UiLocale } from '@lnwjud/ipc-contracts';
import { createTranslator } from '../../i18n/index.js';
import { ActionButton } from '../ui/UiPrimitives.js';
import { releasesFallbackVisible, type ErrorBannerState } from './error-banner.js';

export interface ErrorBannerProps {
  readonly locale: UiLocale;
  readonly error: ErrorBannerState | null;
  readonly onDismiss: () => void;
  readonly onOpenReleases: () => void;
}

export function ErrorBanner({ locale, error, onDismiss, onOpenReleases }: ErrorBannerProps): ReactElement | null {
  if (error === null) return null;
  const t = createTranslator(locale);
  return (
    <div className="error-banner" role="alert">
      <span>{error.message}</span>
      <div className="inline-actions">
        {releasesFallbackVisible(error) ? (
          <ActionButton type="button" onClick={onOpenReleases}>{t('shell.openReleasesFallback')}</ActionButton>
        ) : null}
        <ActionButton type="button" onClick={onDismiss}>{t('action.dismiss')}</ActionButton>
      </div>
    </div>
  );
}

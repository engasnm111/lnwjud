import type { ReactElement } from 'react';
import type { UiLocale } from '@lnwjud/ipc-contracts';
import { createTranslator } from '../../i18n/index.js';
import { nativeDesktopRequest, nativeWindow } from '../../native-desktop-api.js';
import { ActionButton } from '../ui/UiPrimitives.js';
import { NativeWindowControls } from './NativeWindowControls.js';

export interface BootScreenProps {
  readonly locale: UiLocale;
  readonly bootError: string | null;
  readonly nativeWindowsChrome?: boolean;
  readonly onRetry: () => void;
  readonly onOpenLogs: () => void;
}

export function formatBootFailureMessages(failures: readonly string[]): string | null {
  const unique = Array.from(new Set(failures.map((item) => item.trim()).filter((item) => item.length > 0)));
  return unique.length === 0 ? null : unique.join(' · ');
}

export function isNativeWindowsChrome(
  hasNativeWindow = nativeWindow() !== undefined,
  platformHint = typeof navigator === 'undefined' ? '' : `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`,
): boolean {
  return hasNativeWindow && /\b(Win32|Win64|Windows)\b/i.test(platformHint);
}

export function BootScreen({
  locale,
  bootError,
  nativeWindowsChrome = isNativeWindowsChrome(),
  onRetry,
  onOpenLogs,
}: BootScreenProps): ReactElement {
  const t = createTranslator(locale);
  return (
    <div className="window-container" data-host-platform={nativeWindowsChrome ? 'win32' : undefined}>
      {nativeWindowsChrome ? (
        <header className="custom-titlebar boot-titlebar" data-native-window-controls>
          <div
            className="titlebar-drag-region"
            onMouseDown={(event): void => {
              if (event.button === 0 && event.detail === 1 && event.target instanceof Element
                && event.target.closest('button, a') === null) {
                void nativeDesktopRequest('windowStartDrag').catch(console.error);
              }
            }}
            onDoubleClick={(event): void => {
              if (event.target instanceof Element && event.target.closest('button, a') === null) {
                void nativeDesktopRequest('windowToggleMaximize').catch(console.error);
              }
            }}>
            <div className="titlebar-brand">
              <img src="./favicon.ico" alt="lnwjud logo" className="titlebar-logo" />
              <span className="titlebar-title">{t('brand')}</span>
            </div>
          </div>
          <NativeWindowControls t={t} />
        </header>
      ) : null}
      <div className="boot-screen">
        {bootError === null ? t('app.loading') : (
          <div className="boot-recovery" role="alert">
            <strong>{t('app.bootFailed')}</strong>
            <p>{bootError}</p>
            <div className="inline-actions">
              <ActionButton type="button" onClick={onRetry}>{t('action.retry')}</ActionButton>
              <ActionButton type="button" onClick={onOpenLogs}>{t('app.openLogs')}</ActionButton>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

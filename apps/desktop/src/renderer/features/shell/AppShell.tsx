import { ActionButton } from '../ui/UiPrimitives.js';
import { useCallback, useEffect, useState, type ReactElement, type ReactNode } from 'react';
import type { DashboardSnapshot, UiLocale, UpdateStatus } from '@lnwjud/ipc-contracts';
import { createTranslator, type Translator } from '../../i18n/index.js';
import type { MessageKey } from '../../i18n/messages.js';
import { WhatsNewModal } from '../release-notes/WhatsNewModal.js';
import { nativeDesktopRequest, nativeWindow } from '../../native-desktop-api.js';
import { NativeWindowControls } from './NativeWindowControls.js';

export type Screen = 'home' | 'projects' | 'tools' | 'git' | 'worklog' | 'live' | 'settings' | 'doctor' | 'workflows';

/**
 * Windows and macOS both draw this header into the title-bar area, so both need
 * the explicit drag/double-click handlers: the macOS WKWebView ignores the CSS
 * `-webkit-app-region: drag` that the Electron window relied on, which left the
 * whole titlebar unable to move or zoom the window. Linux keeps its own window
 * decorations, so it stays out.
 */
export function titlebarDragEnabled(native: boolean, hostPlatform: DashboardSnapshot['hostPlatform']): boolean {
  return native && (hostPlatform === 'win32' || hostPlatform === 'darwin');
}

interface AppShellProps {
  readonly locale: UiLocale;
  readonly appVersion: string;
  readonly hostPlatform: DashboardSnapshot['hostPlatform'];
  readonly mcpRunning: boolean;
  readonly desktopFullBypassOn: boolean;
  readonly stdioFullBypassOn: boolean;
  readonly updateStatus: UpdateStatus | null;
  readonly screen: Screen;
  readonly onNavigate: (screen: Screen) => void;
  readonly onLocaleChange: (locale: UiLocale) => void;
  readonly onUpdateAction: () => void;
  /** Fired once the host confirms the profile is active, or after failing open. */
  readonly onRendererActivated?: () => void;
  readonly children: ReactNode;
}

const READY_RETRY_DELAY_MS = 400;

const localeItems: ReadonlyArray<{ readonly locale: UiLocale; readonly key: MessageKey }> = [
  { locale: 'th', key: 'language.th' },
  { locale: 'en', key: 'language.en' },
];

const navItems: ReadonlyArray<{ readonly screen: Screen; readonly key: MessageKey }> = [
  { screen: 'home', key: 'nav.home' },
  { screen: 'projects', key: 'nav.projects' },
  { screen: 'workflows', key: 'nav.workflows' },
  { screen: 'tools', key: 'nav.tools' },
  { screen: 'git', key: 'nav.git' },
  { screen: 'worklog', key: 'nav.workLog' },
  { screen: 'live', key: 'nav.live' },
  { screen: 'settings', key: 'nav.settings' },
  { screen: 'doctor', key: 'nav.doctor' },
];

export function AppShell(props: AppShellProps): ReactElement {
  const t = createTranslator(props.locale);
  const platformLabel = desktopPlatformLabel();
  const [whatsNewOpen, setWhatsNewOpen] = useState(false);
  const closeWhatsNew = useCallback(() => setWhatsNewOpen(false), []);
  const native = nativeWindow() !== undefined;
  // Windows draws custom caption buttons; macOS keeps its native traffic
  // lights. Both still get the drag handlers via `titlebarDragEnabled`.
  const nativeWindowsChrome = native && props.hostPlatform === 'win32';
  const nativeDraggableChrome = titlebarDragEnabled(native, props.hostPlatform);
  const onRendererActivated = props.onRendererActivated;
  useEffect(() => {
    if (!native) return;
    let disposed = false;
    // `rendererReady` is the host's activation barrier: the update candidate
    // renders before its staged profile is promoted, and the host answers this
    // request only afterwards. Startup work that depends on a live profile
    // waits for it. One rejected handshake is retried (the host refuses while
    // the first snapshot is still running), then the gate fails open so logs,
    // Doctor and update checks are never disabled for the whole session.
    const reportReady = (attempt: number): void => {
      void nativeDesktopRequest('rendererReady').then(() => {
        if (!disposed) onRendererActivated?.();
      }).catch((cause: unknown) => {
        if (disposed) return;
        if (attempt === 0) {
          window.setTimeout(() => reportReady(1), READY_RETRY_DELAY_MS);
          return;
        }
        console.error(cause);
        onRendererActivated?.();
      });
    };
    let firstFrame = 0;
    let secondFrame = 0;
    if (document.visibilityState === 'hidden') {
      // A hidden update candidate has mounted, but WebView may suspend its paints.
      reportReady(0);
    } else {
      firstFrame = requestAnimationFrame(() => {
        secondFrame = requestAnimationFrame(() => reportReady(0));
      });
    }
    return (): void => {
      disposed = true;
      cancelAnimationFrame(firstFrame);
      cancelAnimationFrame(secondFrame);
    };
  }, [native, onRendererActivated]);
  return (
    <div className="window-container" data-host-platform={props.hostPlatform}>
      {/* Modern Luxury Dark Gold Titlebar */}
      <header className="custom-titlebar" data-native-window-controls={nativeWindowsChrome || undefined}>
        <div className="titlebar-drag-region"
          onMouseDown={nativeDraggableChrome ? (event): void => {
            if (event.button === 0 && event.detail === 1 && event.target instanceof Element
              && event.target.closest('button, a') === null) {
              void nativeDesktopRequest('windowStartDrag').catch(console.error);
            }
          } : undefined}
          onDoubleClick={nativeDraggableChrome ? (event): void => {
            if (event.target instanceof Element && event.target.closest('button, a') === null) {
              void nativeDesktopRequest('windowToggleMaximize').catch(console.error);
            }
          } : undefined}>
          <div className="titlebar-brand">
            <img src="./favicon.ico" alt="lnwjud logo" className="titlebar-logo" />
            <span className="titlebar-title">{t('brand')}</span>
            <ActionButton
              type="button"
              className={`titlebar-version update-${props.updateStatus?.phase ?? 'idle'}`}
              onClick={props.onUpdateAction}
              title={props.updateStatus?.message ?? t('shell.checkUpdatesTitle')}
              aria-label={props.updateStatus?.canInstall === true
                ? t('shell.installUpdate', { version: props.updateStatus.availableVersion ?? '' })
                : props.updateStatus?.phase === 'available' && props.updateStatus.mode !== undefined
                  ? t('shell.downloadUpdate', { version: props.updateStatus.availableVersion ?? '' })
                  : t('shell.checkUpdates')}
              aria-busy={props.updateStatus?.phase === 'checking' || props.updateStatus?.phase === 'downloading'}
            >
              {versionBadgeText(props.appVersion, props.updateStatus, t)}
            </ActionButton>
            <ActionButton
              type="button"
              className="titlebar-whats-new"
              onClick={() => setWhatsNewOpen(true)}
              title={t('whatsNew.tooltip')}
              aria-label={t('whatsNew.tooltip')}
            >
              ?
            </ActionButton>
          </div>

          <div className="titlebar-center">
            <div className="titlebar-status-indicator">
              <span className={`titlebar-dot ${props.mcpRunning ? 'active' : ''}`}></span>
              <span>{props.mcpRunning ? t('shell.mcpActive') : t('shell.mcpReady')}</span>
              {props.desktopFullBypassOn ? <strong className="pill-badge danger" role="status">{t('userConfig.desktopBypassOn')}</strong> : null}
              {props.stdioFullBypassOn ? <strong className="pill-badge danger" role="status">{t('userConfig.stdioBypassOn')}</strong> : null}
            </div>
          </div>
        </div>

        <div className="titlebar-actions">
          <div className="locale-switch" role="group" aria-label={t('settings.locale')}>
            {localeItems.map((item) => (
              <ActionButton
                key={item.locale}
                type="button"
                className={props.locale === item.locale ? 'active' : undefined}
                onClick={() => props.onLocaleChange(item.locale)}
              >
                {t(item.key)}
              </ActionButton>
            ))}
          </div>
        </div>
        {nativeWindowsChrome ? <NativeWindowControls t={t} /> : null}
      </header>

      {/* Main App Body */}
      <div className="app-shell">
        <aside className="sidebar" aria-label={t('shell.navigation')}>
          <div className="sidebar-brand">
            <strong>{t('brand')}</strong>
            <span>v{props.appVersion}</span>
          </div>
          <nav className="sidebar-nav">
            {navItems.map((item) => (
              <ActionButton
                key={item.screen}
                type="button"
                className={props.screen === item.screen ? 'nav-item active' : 'nav-item'}
                aria-current={props.screen === item.screen ? 'page' : undefined}
                onClick={() => props.onNavigate(item.screen)}
              >
                {t(item.key)}
              </ActionButton>
            ))}
          </nav>
          <div className="sidebar-footer">
            <span>Desktop Agent · {platformLabel}</span>
            <strong className={props.mcpRunning ? 'status-online' : 'status-offline'}>
              {props.mcpRunning ? t('shell.mcpActive') : t('shell.mcpReady')}
            </strong>
          </div>
        </aside>

        <div className="main-pane">
          <main className="main-content">{props.children}</main>
        </div>
      </div>
      {whatsNewOpen ? <WhatsNewModal locale={props.locale} version={props.appVersion} onClose={closeWhatsNew} /> : null}
    </div>
  );
}
function desktopPlatformLabel(): string {
  if (typeof navigator === 'undefined') return 'Desktop';
  const platform = `${navigator.platform} ${navigator.userAgent}`.toLowerCase();
  if (platform.includes('win')) return 'Windows';
  if (platform.includes('mac')) return 'macOS';
  if (platform.includes('linux')) return 'Linux';
  return 'Desktop';
}

function versionBadgeText(appVersion: string, status: UpdateStatus | null, t: Translator): string {
  if (status === null) return `v${appVersion}`;
  const next = status.availableVersion;
  if (status.phase === 'ready' && next !== null) return t('shell.updateReady', { version: next });
  if (status.phase === 'installing' && next !== null) return t('shell.updateInstalling', { version: next });
  if (status.phase === 'downloading') {
    const percent = status.progressPercent === null ? '' : ` ${Math.round(status.progressPercent)}%`;
    return `v${appVersion} ↓${percent}`;
  }
  if (status.phase === 'available' && next !== null) return `v${appVersion} → v${next}`;
  if (status.phase === 'checking') return t('shell.updateChecking', { version: appVersion });
  if (status.phase === 'error') return `v${appVersion} • !`;
  return `v${appVersion}`;
}

import { useEffect, useState, type ReactElement } from 'react';
import type { Translator } from '../../i18n/index.js';
import { nativeDesktopRequest, nativeWindow } from '../../native-desktop-api.js';

export function NativeWindowControls({ t }: { readonly t: Translator }): ReactElement {
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    let disposed = false;
    let unsubscribe: (() => void) | undefined;
    void nativeDesktopRequest<boolean>('windowIsMaximized').then((value) => {
      if (!disposed) setMaximized(value);
    }).catch(console.error);
    void nativeWindow()?.event.listen<boolean>('desktop-window-maximized', ({ payload }) => {
      if (!disposed) setMaximized(payload);
    }).then((stop) => {
      if (disposed) stop();
      else unsubscribe = stop;
    }).catch(console.error);
    return (): void => {
      disposed = true;
      unsubscribe?.();
    };
  }, []);

  const maximizeLabel = t(maximized ? 'shell.restoreWindow' : 'shell.maximizeWindow');
  return (
    <div className="native-window-controls">
      <button type="button" aria-label={t('shell.minimizeWindow')} title={t('shell.minimizeWindow')}
        onClick={() => { void nativeDesktopRequest('windowMinimize').catch(console.error); }}>
        <span className="native-window-glyph minimize" aria-hidden="true" />
      </button>
      <button type="button" aria-label={maximizeLabel} title={maximizeLabel}
        onClick={() => { void nativeDesktopRequest<boolean>('windowToggleMaximize').then(setMaximized).catch(console.error); }}>
        <span className={`native-window-glyph ${maximized ? 'restore' : 'maximize'}`} aria-hidden="true" />
      </button>
      <button type="button" className="native-window-close" aria-label={t('shell.closeWindow')} title={t('shell.closeWindow')}
        onClick={() => { void nativeDesktopRequest('windowClose').catch(console.error); }}>
        <span className="native-window-glyph close" aria-hidden="true" />
      </button>
    </div>
  );
}

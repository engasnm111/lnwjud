import { useEffect, useRef, useState, type ReactElement } from 'react';
import type { PortableMigrationCandidate, UiLocale } from '@lnwjud/ipc-contracts';
import { createTranslator } from '../../i18n/index.js';
import { ActionButton, StatusMessage } from '../ui/UiPrimitives.js';

interface PortableProfileMigrationModalProps {
  readonly locale: UiLocale;
  readonly candidates: readonly PortableMigrationCandidate[];
  readonly busy: boolean;
  readonly error: string | null;
  readonly onImport: (sourcePath: string) => Promise<void>;
  readonly onKeepSeparate: () => Promise<void>;
}

export function PortableProfileMigrationModal(props: PortableProfileMigrationModalProps): ReactElement {
  const t = createTranslator(props.locale);
  const [selectedPath, setSelectedPath] = useState<string>(props.candidates[0]?.dataPath ?? '');
  const importButtonRef = useRef<HTMLButtonElement>(null);
  const keepSeparateRef = useRef(props.onKeepSeparate);
  const busyRef = useRef(props.busy);
  keepSeparateRef.current = props.onKeepSeparate;
  busyRef.current = props.busy;

  useEffect(() => {
    if (!props.candidates.some((candidate) => candidate.dataPath === selectedPath)) {
      setSelectedPath(props.candidates[0]?.dataPath ?? '');
    }
  }, [props.candidates, selectedPath]);

  useEffect(() => {
    const previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape' || busyRef.current) return;
      event.preventDefault();
      void keepSeparateRef.current();
    };
    window.addEventListener('keydown', onKeyDown);
    importButtonRef.current?.focus();
    return (): void => {
      window.removeEventListener('keydown', onKeyDown);
      previousFocus?.focus();
    };
  }, []);

  return (
    <div className="guided-tunnel-backdrop" role="presentation">
      <section
        className="guided-tunnel-tip"
        role="dialog"
        aria-modal="true"
        aria-labelledby="portable-migration-title"
      >
        <div className="guided-tunnel-tip-icon" aria-hidden="true">⇄</div>
        <div className="guided-tunnel-tip-copy">
          <span className="settings-eyebrow">{t('portableMigration.eyebrow')}</span>
          <h2 id="portable-migration-title">{t('portableMigration.title')}</h2>
          <p>{t('portableMigration.body')}</p>
          <fieldset className="setting-field" style={{ border: 0, margin: 0, padding: 0 }}>
            <legend className="field-label">{t('portableMigration.selectSource')}</legend>
            <div style={{ display: 'grid', gap: 8, marginTop: 6 }}>
              {props.candidates.map((candidate) => {
                const checked = selectedPath === candidate.dataPath;
                return (
                  <label
                    key={candidate.dataPath}
                    style={{
                      display: 'grid',
                      gap: 4,
                      padding: '10px 12px',
                      borderRadius: 10,
                      border: checked ? '1px solid var(--gold-primary, #facc15)' : '1px solid var(--border-subtle)',
                      background: checked ? 'rgba(250, 204, 21, 0.08)' : 'rgba(255, 255, 255, 0.02)',
                      cursor: props.busy ? 'wait' : 'pointer',
                    }}
                  >
                    <span style={{ display: 'flex', alignItems: 'center', gap: 8, justifyContent: 'space-between', flexWrap: 'wrap' }}>
                      <span style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <input
                          type="radio"
                          name="portable-migration-source"
                          value={candidate.dataPath}
                          checked={checked}
                          disabled={props.busy}
                          onChange={() => setSelectedPath(candidate.dataPath)}
                        />
                        <strong>
                          {t(candidate.flavor === 'native-setup' ? 'portableMigration.flavorNative' : 'portableMigration.flavorLegacy')}
                        </strong>
                      </span>
                      <span className="hint">
                        {t('portableMigration.stats', {
                          workspaces: candidate.workspaceCount,
                          settings: candidate.settingsCount,
                        })}
                      </span>
                    </span>
                    <code style={{ fontSize: 12, overflowWrap: 'anywhere' }}>{candidate.dataPath}</code>
                  </label>
                );
              })}
            </div>
          </fieldset>
          {props.error === null ? null : (
            <StatusMessage tone="warning" role="alert" prefix="⚠️ ">{props.error}</StatusMessage>
          )}
        </div>
        <div className="guided-tunnel-tip-actions">
          <ActionButton
            type="button"
            className="btn-save-gold"
            ref={importButtonRef}
            disabled={props.busy || selectedPath.length === 0}
            onClick={() => { void props.onImport(selectedPath); }}
          >
            {props.busy ? t('portableMigration.importing') : t('portableMigration.importButton')}
          </ActionButton>
          <ActionButton
            type="button"
            disabled={props.busy}
            onClick={() => { void props.onKeepSeparate(); }}
          >
            {t('portableMigration.keepSeparate')}
          </ActionButton>
        </div>
      </section>
    </div>
  );
}

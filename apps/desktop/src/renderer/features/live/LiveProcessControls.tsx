import { useEffect, useReducer, useState, type ReactElement } from 'react';
import { workspaceScopeMatches, type LnwjudApi, type ProcessSummary, type UiLocale, type WorkspaceSummary } from '@lnwjud/ipc-contracts';
import { createTranslator } from '../../i18n/index.js';
import { ActionButton } from '../ui/UiPrimitives.js';
import type { LogScopeSelection } from './LogStreamPanel.js';

type Inventory = { readonly status: 'loading' | 'unavailable' } | { readonly status: 'ready'; readonly rows: readonly ProcessSummary[] };
type StopResult = 'stopped' | 'stale' | 'unverified' | 'unavailable';
type StopAction = { readonly state: 'confirm' | 'stopping' | StopResult; readonly job: ProcessSummary };

function active(job: ProcessSummary): boolean {
  return job.id.trim() !== '' && (job.state === 'running' || job.state === 'starting' || job.state === 'termination_unverified');
}

function sameProcess(row: ProcessSummary, job: ProcessSummary): boolean {
  return row.id === job.id && row.workspaceId === job.workspaceId && row.sessionId === job.sessionId && row.executable === job.executable;
}

export function useProcessInventory(enabled: boolean): { inventory: Inventory; refresh: () => void } {
  const [inventory, setInventory] = useState<Inventory>({ status: 'loading' });
  const [revision, refresh] = useReducer((value: number) => value + 1, 0);
  useEffect(() => {
    if (!enabled) return;
    let disposed = false;
    let timer: number | undefined;
    async function poll(): Promise<void> {
      try {
        const rows = (await window.lnwjud.listProcesses()).filter(active);
        if (!disposed) setInventory({ status: 'ready', rows });
      } catch {
        if (!disposed) setInventory({ status: 'unavailable' });
      }
      if (!disposed) timer = window.setTimeout(() => { void poll(); }, document.hidden ? 5_000 : 1_500);
    }
    void poll();
    return (): void => {
      disposed = true;
      window.clearTimeout(timer);
    };
  }, [enabled, revision]);
  return { inventory, refresh };
}

export async function confirmProcessStop(api: Pick<LnwjudApi, 'listProcesses' | 'stopProcess'>, job: ProcessSummary): Promise<StopResult> {
  let rows: readonly ProcessSummary[];
  try {
    rows = await api.listProcesses();
  } catch {
    return 'unavailable';
  }
  if (!active(job) || !rows.some((row) => active(row) && sameProcess(row, job))) return 'stale';
  try {
    const { stopped } = await api.stopProcess({ processId: job.id });
    return stopped === true ? 'stopped' : 'stale';
  } catch {
    return 'unverified';
  }
}

interface LiveProcessControlsProps {
  readonly inventory: Inventory;
  readonly refresh: () => void;
  readonly scope: LogScopeSelection;
  readonly workspaces: readonly WorkspaceSummary[];
  readonly locale: UiLocale;
}

export function LiveProcessControls({ inventory, refresh, scope, workspaces, locale }: LiveProcessControlsProps): ReactElement {
  const t = createTranslator(locale);
  const [action, setAction] = useState<StopAction | null>(null);
  function inScope(job: ProcessSummary): boolean {
    return (scope.workspaceId === null || workspaceScopeMatches(workspaces, job.workspaceId, scope.workspaceId))
      && (scope.sessionId === null || job.sessionId === scope.sessionId);
  }
  const rows = inventory.status !== 'ready' ? [] : inventory.rows.filter((job) => active(job) && inScope(job));
  const confirming = action?.state === 'confirm';
  const available = action !== null && rows.some((row) => sameProcess(row, action.job));
  useEffect(() => {
    if (confirming && !available) setAction(null);
  }, [confirming, available]);

  async function stop(job: ProcessSummary): Promise<void> {
    if (!confirming || !sameProcess(action.job, job)) return;
    setAction({ state: 'stopping', job });
    const state = await confirmProcessStop(window.lnwjud, job);
    setAction({ state, job });
    refresh();
  }

  return (
    <div className="live-processes" aria-label={t('live.jobs.title')} role="region">
      {inventory.status === 'loading' ? <span className="hint">{t('live.jobs.loading')}</span>
        : inventory.status === 'unavailable' ? <span role="alert">{t('live.jobs.unavailable')}</span>
          : rows.length === 0 ? <span className="hint">{t('live.jobs.empty')}</span> : null}
      {action === null || action.state === 'confirm' || !inScope(action.job) ? null : (
        <span role="status" className={action.state === 'stopped' ? 'live-process-ok' : undefined}>
          {t(`live.jobs.${action.state}`)} · {action.job.executable} · {action.job.id}
        </span>
      )}
      {rows.map((job) => {
        const selected = confirming && sameProcess(job, action.job);
        const label = workspaces.find((item) => item.id === job.workspaceId)?.displayName ?? job.workspaceId;
        return (
          <div className="live-process-row" key={job.id}>
            <div className="live-process-info">
              <strong>{job.executable}</strong>
              <span className="live-process-state">
                {job.state === 'termination_unverified' ? t('live.jobs.unverified') : job.state === 'starting' ? t('live.jobs.starting') : t('status.running')}
              </span>
              <span className="live-process-scope">{label} · {job.id}{job.sessionId ? ` · ${t('scope.session')} ${job.sessionId}` : ''}</span>
              {selected ? <span role="alert">{t('live.jobs.question', { name: job.executable })}</span> : null}
            </div>
            <div className="live-process-actions">
              {selected ? <>
                <ActionButton onClick={() => setAction(null)}>{t('dialog.cancel')}</ActionButton>
                <ActionButton variant="danger" onClick={() => { void stop(job); }}>{t('live.jobs.confirm')}</ActionButton>
              </> : (
                <ActionButton variant="danger" disabled={action?.state === 'stopping' || confirming}
                  aria-label={`${t('live.jobs.stop')} ${job.executable} · ${job.id}`}
                  onClick={() => setAction({ state: 'confirm', job })}>{t('live.jobs.stop')}</ActionButton>
              )}
            </div>
          </div>
        );
      })}
    </div>
  );
}

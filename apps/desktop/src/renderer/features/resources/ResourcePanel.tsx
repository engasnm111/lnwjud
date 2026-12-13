import { ActionButton } from '../ui/UiPrimitives.js';
import { DiagnosticCopyButton } from '../ui/DiagnosticCopyButton.js';
import { SearchableSelect } from '../../components/ui/SearchableSelect.js';
import { useEffect, useRef, useState, type ReactElement } from 'react';
import { confirmAction } from '../../confirm-action.js';
import type { DoctorGoalOption, ResourceSnapshot, UiLocale } from '@lnwjud/ipc-contracts';
import { v580Strings } from '../../i18n/v580-copy.js';
import { formatDateTime } from '../../date-time.js';

type ResourceRow = ResourceSnapshot['resources'][number];

/** A Goal is selectable only when it has a real host measurement (zero is a valid measurement). */
export function measurableGoalIds(snapshot: ResourceSnapshot | null): ReadonlySet<string> {
  return new Set((snapshot?.resources ?? [])
    .filter((row) => row.goalId && (row.workingSetBytes !== undefined || row.cpuPercent !== undefined))
    .map((row) => row.goalId!));
}

export function trackedGoalIds(snapshot: ResourceSnapshot | null): ReadonlySet<string> {
  return new Set((snapshot?.resources ?? []).flatMap(row => row.goalId ? [row.goalId] : []));
}

export function ResourcePanel(props: { readonly locale: UiLocale; readonly workspaceId: string | null }): ReactElement {
  return <ProjectResources key={props.workspaceId ?? ''} {...props} />;
}

function ProjectResources(props: { readonly locale: UiLocale; readonly workspaceId: string | null }): ReactElement {
  const [goalId, setGoalId] = useState('');
  const [refresh, setRefresh] = useState(0);
  const [notice, setNotice] = useState<string | null>(null);
  const generation = useRef(0);
  const mounted = useRef(true);
  const [goals, setGoals] = useState<readonly DoctorGoalOption[]>([]);
  const [snapshot, setSnapshot] = useState<ResourceSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [cancelling, setCancelling] = useState<string | null>(null);
  const copy = v580Strings(props.locale).resources;

  useEffect(() => {
    const workspaceId = props.workspaceId;
    if (!workspaceId || cancelling) return;
    const request = ++generation.current;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function read(id: string): Promise<void> {
      try {
        const [items, next] = await Promise.all([
          window.lnwjud.getDoctorGoals({ workspaceId: id }),
          window.lnwjud.getResourceSnapshot({ workspaceId: id }),
        ]);
        if (request !== generation.current || next.workspaceId !== id) return;
        setGoals(items);
        setSnapshot(next);
        setError(null);
      } catch (cause) {
        if (request === generation.current) {
          setError(cause instanceof Error ? cause.message : String(cause));
          setSnapshot(current => current && { ...current, stale: true });
        }
      } finally {
        if (request === generation.current) {
          setLoading(false);
          timer = setTimeout(() => { void read(id); }, 15_000);
        }
      }
    }
    setLoading(true);
    void read(workspaceId);
    return (): void => { generation.current += 1; clearTimeout(timer); };
  }, [props.workspaceId, refresh, cancelling]);
  useEffect(() => { mounted.current = true; return (): void => { mounted.current = false; }; }, []);

  useEffect(() => {
    if (goalId && snapshot !== null && !trackedGoalIds(snapshot).has(goalId)) setGoalId('');
  }, [goalId, snapshot]);

  const eligibleIds = trackedGoalIds(snapshot);
  const eligibleGoals = goals.filter((goal) => eligibleIds.has(goal.goalId));
  const selectedGoal = eligibleGoals.find((goal) => goal.goalId === goalId);
  const visibleRows = (snapshot?.resources ?? []).filter((row) => !goalId || row.goalId === goalId);
  const measuredRows = visibleRows.filter((row) => row.workingSetBytes !== undefined || row.cpuPercent !== undefined);
  const memoryTotal = visibleRows.reduce((total, row) => total + (row.workingSetBytes ?? 0), 0);
  const contextMeasured = snapshot ? Object.values(snapshot.context).some((value) => value !== null) : false;

  const host = snapshot?.nativeRuntime ?? snapshot?.desktopMain;
  async function cancelOwned(row: ResourceRow): Promise<void> {
    const workspaceId = props.workspaceId;
    if (!workspaceId || !row.goalId || !row.taskId || cancelling || !row.canCancel
      || row.ownership !== 'owned' || snapshot?.stale || !snapshot?.resources.includes(row)) return;
    setCancelling(row.taskId); setError(null); setNotice(null);
    const confirm = confirmAction([copy.confirmCancel, workspaceId, row.goalId, row.provider, row.taskId].join('\n'), props.locale);
    // Selection can change while the native modal or a provider is responding.
    try {
      if (!await confirm || !mounted.current) return;
      const outcome = await window.lnwjud.cancelOwnedGoalTask({
        workspaceId, goalId: row.goalId, taskId: row.taskId,
        provider: row.provider as 'process' | 'codex' | 'shell', userConfirmed: true,
      });
      if (outcome.status === 'failed') throw new Error(outcome.error ?? copy.cancelUnavailable);
      setNotice(copy.outcome[outcome.status]);
    } catch (cause) {
      setNotice(cause instanceof Error ? cause.message : String(cause));
    } finally { setCancelling(null); }
  }

  function measured(value: number | undefined | null, unit: string): string {
    return value === undefined || value === null ? '—' : value.toLocaleString(copy.dateLocale) + ' ' + unit;
  }
  const memory = (value: number | undefined): string =>
    value === undefined ? '—' : (value / 1_048_576).toLocaleString(copy.dateLocale, { maximumFractionDigits: 1 }) + ' MiB';

  return <section className="diagnostics-resources">
    <p>{copy.intro}</p>
    <div className="diagnostics-resources-toolbar">
      {eligibleGoals.length > 0 ? <div className="diagnostics-resources-filter">
        <label>{copy.goal}</label>
        <SearchableSelect label={copy.goal} value={goalId}
          onChange={setGoalId} options={[{ value: '', label: copy.all },
            ...eligibleGoals.map((goal) => ({ value: goal.goalId,
              label: `${goal.goalKey} · ${goal.objective || goal.status} (${goal.goalId.slice(0, 8)})` }))]} />
      </div> : <p className="hint">{loading ? copy.loading : copy.noMeasuredGoals}</p>}
      <div className="diagnostics-inline-actions">
        <ActionButton type="button" disabled={!props.workspaceId || loading || !!cancelling} onClick={() => setRefresh(n => n + 1)}>
          {loading ? copy.loading : copy.refresh}
        </ActionButton>
        {snapshot ? <DiagnosticCopyButton key={snapshot.sampledAt + goalId}
          snapshot={snapshot} details={{...snapshot,resources:visibleRows,selectedGoalId:goalId || null}}
          label={copy.copyAll} copiedLabel={copy.copied} errorLabel={copy.copyError} /> : null}
      </div>
    </div>
    {!props.workspaceId ? <p role="status">{copy.noWorkspace}</p> : null}
    {error ? <p role="alert">{error}</p> : null}
    {notice && <p role="status">{notice}</p>}
    {snapshot?.truncated && <p role="status">{copy.limited}</p>}
    {selectedGoal ? <div className="diagnostics-selected-goal">
      <strong>{selectedGoal.goalKey}</strong><span>{selectedGoal.objective}</span>
      <small>{copy.goalStatus}: {selectedGoal.status}</small>
    </div> : null}
    {snapshot ? <div aria-live="polite" className="diagnostics-resources-output">
      <p>{copy.sampled} {formatDateTime(snapshot.sampledAt, '—', props.locale)} · {copy.coverage}: {snapshot.coverage} · {snapshot.stale ? copy.stale : copy.sample}</p>
      {host ? <div className="diagnostics-context-counters">
        <strong>{snapshot.nativeRuntime ? copy.nativeRuntime : copy.desktopMain}</strong>
        <dl className="diagnostics-resource-summary">
          <div><dt>{copy.memory}</dt><dd>{memory(host.rssBytes)}</dd></div>
          <div><dt>{copy.cpuAverage}</dt><dd>{measured(host.cpuAveragePercent, '%')}</dd></div>
        </dl>
        <p className="hint">{copy.desktopMainNote}</p>
      </div> : null}
      <dl className="diagnostics-resource-summary">
        <div><dt>{copy.measuredTasks}</dt><dd>{measuredRows.length.toLocaleString(copy.dateLocale)}</dd></div>
        <div><dt>{copy.trackedTasks}</dt><dd>{visibleRows.length.toLocaleString(copy.dateLocale)}</dd></div>
        <div><dt>{copy.memory}</dt><dd>{memory(visibleRows.some((row) => row.workingSetBytes !== undefined) ? memoryTotal : undefined)}</dd></div>
        <div><dt>{copy.ownedTasks}</dt><dd>{visibleRows.filter((row) => row.ownership === 'owned').length.toLocaleString(copy.dateLocale)}</dd></div>
      </dl>
      {contextMeasured ? <div className="diagnostics-context-counters">
        <p className="hint">{snapshot.contextScope === 'transport' ? copy.contextTransport : copy.contextWorkspace}</p>
        <dl className="diagnostics-resource-summary">
          <div><dt>{copy.contextSent}</dt><dd>{measured(snapshot.context.contextSentBytes, 'bytes')}</dd></div>
          <div><dt>{copy.contextAvoided}</dt><dd>{measured(snapshot.context.previouslySeenBytesAvoided, 'bytes')}</dd></div>
          <div><dt>{copy.ledger}</dt><dd>{measured(snapshot.context.ledgerHits, 'hits')}</dd></div>
        </dl>
      </div> : <p className="hint">{copy.noCounters}</p>}
      {visibleRows.length === 0 ? <p className="hint">{copy.noTrackedForGoal}</p> :
        <div className="diagnostics-history-scroll"><table className="diagnostics-data-table"><thead><tr>
          <th>{copy.task}</th><th>{copy.provider}</th><th>{copy.owner}</th>
          <th>{copy.memory}</th><th>{copy.cpuAverage}</th><th>{copy.action}</th><th>{copy.details}</th>
        </tr></thead><tbody>{visibleRows.map((row, i) => <tr key={`${row.goalId}-${row.provider}-${row.taskId ?? i}`}>
          <td className="diagnostics-identifier" title={row.taskId ?? ''}>{row.taskId ?? '—'}</td>
          <td>{row.provider}{row.state && <small> · {row.state}</small>}</td>
          <td><span className={`diagnostics-status diagnostics-status--${row.ownership === 'owned' ? 'success' : 'neutral'}`}>
            {row.ownership === 'owned' ? copy.ownerVerified : row.ownership === 'shared' ? copy.ownerShared : copy.ownerUnknown}
          </span></td>
          <td className="diagnostics-number">{memory(row.workingSetBytes)}</td>
          <td className="diagnostics-number">{measured(row.cpuPercent, '%')}</td>
          <td>{row.canCancel && !snapshot.stale && row.ownership === 'owned' && row.goalId && row.taskId && ['process','codex','shell'].includes(row.provider)
            ? <ActionButton type="button" disabled={cancelling !== null} onClick={() => { void cancelOwned(row); }}>
                {cancelling === row.taskId ? copy.cancelling : copy.cancel}
              </ActionButton>
            : <span className="diagnostics-muted" title={copy.cancelUnavailable}>{copy.cancelUnavailable}</span>}</td>
          <td><DiagnosticCopyButton snapshot={row} details={{...row, sampledAt:snapshot.sampledAt, workspaceId:snapshot.workspaceId}}
            label={copy.copyDetails} copiedLabel={copy.copied} errorLabel={copy.copyError} /></td>
        </tr>)}</tbody></table></div>}
      <p className="hint">{copy.cpuAverageNote}</p>
      <p className="hint">{copy.note}</p>
    </div> : null}
  </section>;
}

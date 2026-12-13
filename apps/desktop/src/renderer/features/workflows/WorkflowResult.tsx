import type { DesktopWorkflowRun, UiLocale } from '@lnwjud/ipc-contracts';
import type { ReactElement } from 'react';
import { createTranslator } from '../../i18n/index.js';
import { formatDateTime } from '../../date-time.js';

type Fields = Readonly<Record<string, unknown>>;
function record(value: unknown): Fields {
  return value && typeof value === 'object' && !Array.isArray(value) ? value as Fields : {};
}
function items(value: unknown): readonly unknown[] {
  return Array.isArray(value) ? value : [];
}
function label(value: unknown): string {
  return typeof value === 'string' || typeof value === 'number' ? String(value) : '—';
}

export function WorkflowResult({ run, locale }: { run: DesktopWorkflowRun; locale: UiLocale }): ReactElement | null {
  const result = run.result;
  if (!result) return null;
  const t = createTranslator(locale);
  const ai = record(result.aiReview);
  const aiStates: Readonly<Record<string, string>> = {
    awaiting_approval: t('workflowResult.aiWaiting'),
    running: t('workflowResult.aiRunning'),
    denied: t('workflowResult.aiDenied'),
    unavailable: t('workflowResult.aiUnavailable'),
    completed: t('workflowResult.aiCompleted'),
    cancelled: t('workflowResult.aiCancelled'),
    timed_out: t('workflowResult.aiTimedOut'),
  };
  const status: Readonly<Record<string, string>> = {
    unverified: t('workflowResult.unverified'),
    outdated: t('workflowResult.outdated'),
    failed: t('workflowResult.failed'),
    incomplete: t('workflowResult.incomplete'),
    observed_success: t('workflowResult.checksPassed'),
  };
  const findings = items(result.findings);
  const missing = items(result.unverified);
  const partial = [result.changesTruncated, result.checksTruncated, result.truncated, result.positionsTruncated].includes(true);
  return <div className="workflow-result" data-testid="workflow-result">
    {run.templateId === 'project-check' && <>
      <strong>{status[label(result.evidenceStatus)] ?? label(result.summary)}</strong>
      <p>{label(result.focus)} · {items(result.projectTypes).map(label).join(', ') || t('workflowResult.unknownProject')} · {t('workflowResult.matchingChecks')} {items(result.engineeringChecks).length}</p>
      <p>{t('workflowResult.readOnly')}</p>
    </>}
    {run.templateId === 'code-review' && <>
      <strong>{t('workflowResult.localFindings')} · {findings.length}</strong>
      <p>{t('workflowResult.comparedWith')} <code>{label(result.baseCommit)}</code> · {t('workflowResult.binaryFiles')} {items(result.binaryFiles).length}</p>
      <p>{t('workflowResult.reviewScope')}</p>
      {findings.length > 0 && <ul>{findings.slice(0, 10).map((value, i) => {
        const issue = record(value);
        return <li key={i}><code>{label(issue.path)} · {label(issue.line)}</code> {label(issue.reason)}</li>;
      })}</ul>}
      {findings.length > 10 && <p>{t('workflowResult.seeEvidence')}</p>}
      {result.aiReview ? <section className="workflow-ai-result" aria-live="polite">
        <strong>Codex CLI</strong>
        <p>{aiStates[label(ai.status)] ?? t('workflowResult.aiNoResult')}</p>
        {ai.status === 'completed' && typeof ai.output === 'string' && <pre>{ai.output}</pre>}
      </section> : <p>{t('workflowResult.aiNotRun')}</p>}
    </>}
    {run.templateId === 'release-readiness' && <>
      <strong>{t('workflowResult.releaseUnverified')}</strong>
      <ul>{missing.map((entry, i) => <li key={i}>{label(entry)}</li>)}</ul>
    </>}
    {run.templateId === 'connection-check' && <>
      <strong>{label(result.connection)} · {result.toolCall === 'verified'
        ? t('workflowResult.healthVerified')
        : t('workflowResult.toolUnverified')}</strong>
      <p>{label(result.summary)}</p>
      {result.scope != null && <p>{label(result.scope)}</p>}
    </>}
    {run.templateId === 'data-audit' && <>
      <strong>{label(result.sheet)} · {label(result.rows)} {t('workflowResult.rows')}</strong>
      <dl className="workflow-metrics">
        {[[t('workflowResult.duplicateGroups'), 'duplicateGroups'], [t('workflowResult.duplicateRows'), 'duplicateRows'],
          [t('workflowResult.blankKeys'), 'blankKeys'], [t('workflowResult.unknownKeys'), 'unknownKeys']].map(([title, field]) =>
          <div key={field}><dt>{title}</dt><dd>{label(result[field!])}</dd></div>)}
      </dl>
      <p>{t('workflowResult.duplicatePositions')} · {items(result.duplicatePositions).map(group => items(group).map(label).join(', ')).join(' / ') || '—'}</p>
    </>}
    {run.templateId === 'template-report' && <>
      <strong>{t('workflowResult.saved')} · {label(result.rows)} {t('workflowResult.rows')}</strong>
      <p>{label(result.sheet)} · {label(result.startCell)}</p>
      {items(result.artifacts).map((value, i) => <p key={i}><code>{label(record(value).path)}</code><br/>SHA-256 · <code>{label(record(value).sha256)}</code></p>)}
    </>}
    {partial && <p role="note">{t('workflowResult.partial')}</p>}
    {typeof result.commit === 'string' && <p>Git · <code>{result.commit}</code></p>}
    {typeof result.observedAt === 'string' && <small>{formatDateTime(result.observedAt, '—', locale)} · {label(result.elapsedMs)} ms</small>}
  </div>;
}

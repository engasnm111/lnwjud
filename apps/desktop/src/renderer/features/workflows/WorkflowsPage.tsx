import { ActionButton, Surface } from '../ui/UiPrimitives.js';
import { confirmAction } from '../../confirm-action.js';
import { copyTextToClipboard } from '../../clipboard.js';
import { useEffect, useRef, useState, type ReactElement } from 'react';
import type { DesktopWorkflowRun, UiLocale, WorkflowDraft, WorkflowTemplate, WorkflowTemplateId } from '@lnwjud/ipc-contracts';
import { WorkflowResult } from './WorkflowResult.js';
import { WorkflowInputForm } from './WorkflowInputForm.js';
import { workflowLaunchPrompt } from './workflow-launch-prompt.js';
import { v580Strings, workflowLocalized } from '../../i18n/v580-copy.js';

function WorkflowCardIcon(props: { readonly id: WorkflowTemplateId }): ReactElement {
  const shapes: Record<WorkflowTemplateId, ReactElement> = {
    'project-check': <><path d="M5 3h10l4 4v14H5z"/><path d="M15 3v5h4M8 12h8M8 16h5"/></>,
    'code-review': <><path d="M12 2 3 6v6c0 5.5 3.9 8.5 9 10 5.1-1.5 9-4.5 9-10V6z"/><path d="m8 12 3 3 5-6"/></>,
    'release-readiness': <><path d="m12 2 9 5v10l-9 5-9-5V7z"/><path d="m3 7 9 5 9-5M12 12v10"/></>,
    'connection-check': <><path d="M10 13a5 5 0 0 0 7 .2l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7-.2l-3 3a5 5 0 0 0 7 7l1.7-1.7"/></>,
    'data-audit': <><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 10h18M9 4v16M15 10v10"/></>,
    'template-report': <><path d="M6 3h9l4 4v14H6z"/><path d="M15 3v5h4M9 12h7M9 16h5"/></>,
  };
  return <span className="workflow-card-icon" aria-hidden="true">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.75"
      strokeLinecap="round" strokeLinejoin="round" focusable="false">{shapes[props.id]}</svg>
  </span>;
}

interface WorkflowProps {
  readonly workspaceId: string | null;
  readonly workspacePath: string | null;
  readonly locale: UiLocale;
  readonly codexEnabled?: boolean;
}

export function WorkflowsPage(props: WorkflowProps): ReactElement {
  return <ProjectWorkflows key={props.workspaceId ?? ''} {...props} />;
}

function ProjectWorkflows(props: WorkflowProps): ReactElement {
  const [review, setReview] = useState(false);
  const [templates, setTemplates] = useState<readonly WorkflowTemplate[]>([]);
  const [selected, setSelected] = useState<WorkflowTemplate | null>(null);
  const [inputs, setInputs] = useState<Record<string, string>>({});
  const [draft, setDraft] = useState<WorkflowDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [loadingTemplates, setLoadingTemplates] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [messageError, setMessageError] = useState(false);
  const [invalidFields, setInvalidFields] = useState<ReadonlySet<string>>(new Set());
  const copy = v580Strings(props.locale).workflows;
  const [run, setRun] = useState<DesktopWorkflowRun | null>(null);
  const [updating, setUpdating] = useState(false);
  const [runError, setRunError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  const version = useRef(0);
  const intent = useRef<string | null>(null);
  const executing = useRef(false);
  const pending = run !== null && run.finishedAt === null;
  const requestReview = props.codexEnabled === true && review && draft?.templateId === 'code-review';
  const available = typeof window !== 'undefined' && !!window.lnwjud?.startWorkflowRun;
  const prompt = draft && selected && draft.readiness === 'ready' ? workflowLaunchPrompt(draft, selected) : '';
  function invalidate(): void {
    version.current += 1;
    intent.current = null;
    setReview(false);
    setDraft(null); setBusy(false); setMessage(null); setMessageError(false);
  }
  useEffect(() => {
    const workspaceId = props.workspaceId;
    if (!workspaceId || !window.lnwjud.getWorkflowRun || updating) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function read(id?: string): Promise<void> {
      if (!workspaceId || !window.lnwjud.getWorkflowRun) return;
      try {
        const next = await window.lnwjud.getWorkflowRun({ workspaceId, ...(id ? { runId: id } : {}) });
        if (!live || (next && next.workspaceId !== workspaceId)) return;
        setRun(next); setRunError(null);
        if (next && !next.finishedAt) timer = setTimeout(() => { void read(next.runId); }, 750);
      } catch (error) {
        if (live) setRunError(error instanceof Error ? error.message : String(error));
      }
    }
    void read();
    return (): void => { live = false; clearTimeout(timer); };
  }, [props.workspaceId, updating, reload]);
  async function control(action: 'start' | 'cancel'): Promise<void> {
    const workspaceId = props.workspaceId;
    if (!workspaceId || executing.current) return;
    const current = version.current;
    executing.current = true;
    setUpdating(true);
    try {
      if (action === 'start' && draft && draft.local?.ready && !pending && window.lnwjud.startWorkflowRun) {
        const question = [copy.confirmRun, props.workspacePath, draft.templateId, requestReview ? copy.reviewNotice : copy.local,
          draft.local.writes ? copy.creates : copy.readOnly, JSON.stringify(draft.inputs, null, 2)].join('\n');
        if (!await confirmAction(question, props.locale) || current !== version.current) return;
        intent.current ??= crypto.randomUUID();
        const started = await window.lnwjud.startWorkflowRun({
          workspaceId, draft, idempotencyKey: intent.current, userConfirmed: true,
          ...(requestReview ? { reviewWithCodex: true } : {}),
        });
        if (started.workspaceId === workspaceId) setRun(started);
        intent.current = null;
      } else if (action === 'cancel' && run?.canCancel && window.lnwjud.cancelWorkflowRun) {
        if (!await confirmAction([copy.confirmStop, props.workspacePath, run.templateId, run.runId].join('\n'), props.locale)
          || current !== version.current) return;
        setRun(await window.lnwjud.cancelWorkflowRun({workspaceId, runId: run.runId, userConfirmed: true}));
      }
    } catch (error) {
      if (current === version.current) {
        setMessage(error instanceof Error ? error.message : String(error)); setMessageError(true);
      }
    } finally { executing.current = false; setUpdating(false); }
  }
  useEffect(() => {
    let live = true;
    setTemplates([]); setSelected(null); setDraft(null); setInputs({}); setMessage(null); setMessageError(false); setInvalidFields(new Set());
    setLoadingTemplates(props.workspaceId !== null);
    if (props.workspaceId !== null) {
      void window.lnwjud.listWorkflowTemplates({ workspaceId: props.workspaceId })
        .then((items) => { if (live) setTemplates(items); })
        .catch((error: unknown) => { if (live) { setMessage(error instanceof Error ? error.message : String(error)); setMessageError(true); } })
        .finally(() => { if (live) setLoadingTemplates(false); });
    }
    return (): void => { live = false; version.current += 1; };
  }, [props.workspaceId]);
  function choose(template: WorkflowTemplate): void {
    invalidate();
    setSelected(template);
    setInvalidFields(new Set());
    const initial: Record<string, string> = {};
    for (const field of template.inputFields) {
      if (field.type === 'enum' && field.options?.length) initial[field.key] = field.options[0]!;
      if (template.id === 'code-review' && field.key === 'baseRef') initial[field.key] = 'HEAD';
      if ((field.key === 'projectPath' || field.key === 'repoPath') && props.workspacePath) initial[field.key] = props.workspacePath;
    }
    setInputs(initial);
  }
  async function prepare(): Promise<void> {
    if (!props.workspaceId || !selected || busy) return;
    const missing = selected.inputFields.filter((field) => field.required && !(inputs[field.key] ?? '').trim());
    if (missing.length > 0) {
      setInvalidFields(new Set(missing.map((field) => field.key)));
      const first = `workflow-${missing[0]!.key}`;
      requestAnimationFrame(() => {
        const control = document.getElementById(first);
        control?.scrollIntoView({ behavior: 'smooth', block: 'center' });
        control?.focus();
      });
      return;
    }
    setInvalidFields(new Set());
    invalidate();
    const current = version.current;
    setBusy(true);
    try {
      const result = await window.lnwjud.prepareWorkflow({ workspaceId: props.workspaceId, templateId: selected.id, inputs });
      if (current === version.current && result.workspaceId === props.workspaceId && result.templateId === selected.id) setDraft(result);
    } catch (error: unknown) {
      if (current === version.current) {
        setMessage(error instanceof Error ? error.message : String(error)); setMessageError(true);
      }
    } finally { if (current === version.current) setBusy(false); }
  }
  async function copyPrompt(): Promise<void> {
    if (!prompt) return;
    const current = version.current;
    const copied = await copyTextToClipboard(prompt);
    if (current === version.current) { setMessage(copied ? copy.copied : copy.copyError); setMessageError(!copied); }
  }
  return (
    <div className="page-content workflows-page">
      <h1>{copy.title}</h1>
      <p>{copy.intro}</p>
      {!props.workspaceId ? <p role="status">{copy.noWorkspace}</p> : null}
      {loadingTemplates ? <p className="ui-loading-status" role="status" aria-live="polite">{copy.loadingTemplates}…</p> : null}
      {props.workspaceId && !loadingTemplates && templates.length === 0 && !message ? <p role="status">{copy.noTemplates}</p> : null}
      <div className="workflow-cards" aria-busy={loadingTemplates}>
        {templates.map((template) => (
          <ActionButton type="button" key={template.id} disabled={updating} className={selected?.id === template.id ? 'workflow-card selected' : 'workflow-card'} onClick={() => choose(template)}>
            <div className="workflow-card-heading">
              <WorkflowCardIcon id={template.id} />
              <strong>{workflowLocalized(props.locale,{th:template.titleTh,en:template.titleEn})}</strong>
            </div>
            <span>{workflowLocalized(props.locale,{th:template.descriptionTh,en:template.descriptionEn})}</span>
            <small>{template.readOnly ? (copy.readOnly) : (copy.output)}</small>
          </ActionButton>
        ))}
      </div>
      {selected ? (
        <Surface as="section" className="workflow-config" aria-label={copy.inputLabel}>
          <h2>{workflowLocalized(props.locale,{th:selected.titleTh,en:selected.titleEn})}</h2>
          <WorkflowInputForm key={selected.id} template={selected} workspaceId={props.workspaceId} locale={props.locale} values={inputs} disabled={busy || updating}
            invalidKeys={invalidFields}
            onChange={(values) => { invalidate(); setInputs(values);
              setInvalidFields((current) => new Set([...current].filter((key) => !(values[key] ?? '').trim())));
            }}/>
          <ActionButton type="button" className="workflow-primary-action" onClick={() => { void prepare(); }} disabled={busy || updating || !props.workspaceId}>
            {busy ? (copy.working) : (copy.prepare)}
          </ActionButton>
        </Surface>
      ) : null}
      {busy ? <p role="status" className="ui-loading-status" aria-live="polite">{copy.working}…</p> : null}
      {draft ? (
        <Surface as="section" className="workflow-preview" aria-live="polite">
          <h2>{copy.preview}</h2>
          <p>{draft.readiness === 'ready' ? (copy.ready)
            : (copy.notReady)}</p>
          {draft.blockers.length ? <ul>{draft.blockers.map((item) => <li key={item}>{item}</li>)}</ul> : null}
          <ol>{draft.steps.map((step) => <li key={step.id}>{step.title}</li>)}</ol>
          <p>{copy.acceptance}: {draft.acceptance.map((entry) => entry.title).join('; ')}</p>
          <p>{requestReview ? copy.reviewNotice : copy.local} {draft.local?.writes ? copy.creates : copy.readOnly}</p>
          {draft.templateId === 'code-review' && (props.codexEnabled ? (
            <label className="workflow-review-choice">
              <input type="checkbox" checked={requestReview} disabled={pending || updating} onChange={(event) => {
                intent.current = null;
                setReview(event.currentTarget.checked);
              }} /> {copy.review}
            </label>
          ) : <p className="hint">{copy.reviewSetup}</p>)}
          <p><strong>{props.workspacePath}</strong></p>
          {Object.entries(draft.inputs).map(([key, value]) => <p key={key}><strong>{key}</strong> · {value}</p>)}
          {draft.sources && <details><summary>{copy.details}</summary><pre>{JSON.stringify(draft.sources, null, 2)}</pre></details>}
          {prompt && <details><summary>{copy.prompt}</summary><pre>{prompt}</pre></details>}
          <div className="workflow-actions">
            <ActionButton type="button" className="workflow-primary-action" disabled={!available || !draft.local?.ready || pending || updating}
              onClick={() => { void control('start'); }}>{copy.run}</ActionButton>
            <ActionButton type="button" disabled={!prompt} onClick={() => { void copyPrompt(); }}>{copy.copy}</ActionButton>
          </div>
          {!available || !draft.local ? <p role="status">{copy.unavailable}</p> : draft.local.reason && <p role="status">{draft.local.reason}</p>}
        </Surface>
      ) : null}
      {runError && <p role="alert">{runError} <ActionButton type="button" onClick={() => setReload(n => n + 1)}>{copy.retry}</ActionButton></p>}
      {run && <Surface as="section" className="workflow-preview">
        <h2>{copy.result} · {run.templateId}</h2>
        <p role="status"><strong>{copy.states[run.state]}</strong> {run.result && run.state === 'completed' ? null : run.message}</p>
        {run.result && <WorkflowResult run={run} locale={props.locale} />}
        <p>Goal {run.goalId} · {run.goalRevision}</p>
        {run.canCancel && <ActionButton type="button" disabled={updating} onClick={() => { void control('cancel'); }}>{copy.stop}</ActionButton>}
        {run.result && <details><summary>{copy.details}</summary><pre>{JSON.stringify(run.result, null, 2)}</pre></details>}
      </Surface>}
      {message ? messageError ? <div role="alert" className="workflow-operation-error">
        <strong>{copy.operationFailed}</strong>
        <details><summary>{copy.technicalDetails}</summary><code>{message}</code></details>
      </div> : <p role="status">{message}</p> : null}
    </div>
  );
}

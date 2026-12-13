import { useState, type ReactElement } from 'react';
import { copyTextToClipboard } from '../../clipboard.js';
import { diagnosticCopyJson } from './diagnostic-copy-json.js';
import { ActionButton } from './UiPrimitives.js';

export function DiagnosticCopyButton(props: {
  readonly details: unknown;
  readonly label: string;
  readonly copiedLabel: string;
  readonly errorLabel: string;
  /** The source snapshot when details also include fields added during render. */
  readonly snapshot?: object;
}): ReactElement {
  const source = props.snapshot ?? props.details;
  const [feedback, setFeedback] = useState<{
    source: unknown;
    status: 'pending' | 'copied' | 'failed';
  } | null>(null);
  const status = feedback?.source === source ? feedback?.status : undefined;
  async function copy(): Promise<void> {
    const request = { source, status: 'pending' } as const;
    setFeedback(request);
    let copied = false;
    try {
      copied = await copyTextToClipboard(diagnosticCopyJson(props.details));
    } catch {
      // Use the localized message without exposing any diagnostic content.
    }
    setFeedback(current => current === request ? { source, status: copied ? 'copied' : 'failed' } : current);
  }
  return <>
    <ActionButton type="button" className="diagnostics-copy-action" disabled={status === 'pending'}
      onClick={() => { void copy(); }}>
      {status === 'copied' ? props.copiedLabel : props.label}
    </ActionButton>
    {status === 'failed' ? <span role="alert">{props.errorLabel}</span> : null}
  </>;
}

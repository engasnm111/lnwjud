import { createTranslator } from '../../i18n/index.js';
import type { GitDocumentPreview, UiLocale } from '@lnwjud/ipc-contracts';
import type { ReactElement } from 'react';

function columnName(index: number): string {
  const prefix = index >= 26 ? columnName(Math.floor(index / 26) - 1) : '';
  return prefix + String.fromCharCode(65 + index % 26);
}

export function DocumentPane({ preview, locale, label }: {
  readonly preview: GitDocumentPreview;
  readonly locale: UiLocale;
  readonly label: string;
}): ReactElement {
  const t = createTranslator(locale);
  const empty = t('document.empty');
  const partial = t('document.partial');
  const cached = t('document.cached');
  if ('error' in preview) {
    const message = preview.error === 'too_large'
      ? t('document.tooLarge')
      : t('document.unreadable');
    return <section className="git-document"><strong>{label}</strong><p>{message}</p></section>;
  }
  const title = { pdf: 'PDF', slides: 'PowerPoint', excel: 'Excel', word: 'Word' }[preview.kind];
  const unit = preview.kind === 'slides' ? t('document.slide') : t('document.page');
  return (
    <section className="git-document" aria-label={label}>
      <header><strong>{label}</strong><span>{title} · {t('document.contentPreview')}</span></header>
      {preview.truncated && <p className="hint">{partial}</p>}
      {preview.kind === 'excel' ? <>
        <p className="hint">{cached}</p>
        {preview.sections.map(({ name, rows }, index) => (
          <article key={index}>
            <h3>{name}</h3>
            {rows.length === 0 ? <p>{empty}</p> :
              <div className="git-sheet">
                <table aria-label={name}>
                  <thead><tr><th />{rows[0]?.map((_, col) => <th scope="col" key={col}>{columnName(col)}</th>)}</tr></thead>
                  <tbody>{rows.map((row, i) => <tr key={i}>
                    <th scope="row">{i + 1}</th>
                    {row.map((value, col) => <td key={col}>{value === null ? '' : String(value)}</td>)}
                  </tr>)}</tbody>
                </table>
              </div>}
          </article>
        ))}
      </> : preview.sections.map(({ text }, i) => (
        <article key={i}>
          {preview.kind !== 'word' && <h3>{unit} {i + 1}</h3>}
          <p dir="auto">{text.trim() ? text : empty}</p>
        </article>
      ))}
    </section>
  );
}

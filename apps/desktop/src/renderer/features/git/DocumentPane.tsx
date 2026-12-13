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
  const th = locale === 'th';
  const empty = th ? 'ไม่พบข้อความที่อ่านได้' : 'No readable text found';
  const partial = th ? 'แสดงเฉพาะส่วนแรกของไฟล์' : 'Showing only the first part of the file';
  const cached = th ? 'แสดงค่าที่บันทึกไว้ โดยไม่คำนวณสูตรใหม่' : 'Saved values only. Formulas are not recalculated.';
  if ('error' in preview) {
    const message = preview.error === 'too_large'
      ? (th ? 'ไฟล์เกินขนาดที่แสดงตัวอย่างได้' : 'This document exceeds the preview limit.')
      : (th ? 'อ่านตัวอย่างไม่ได้ โปรดตรวจสอบรูปแบบและการเข้ารหัสไฟล์' : 'Cannot read this document. Check the file format and encryption.');
    return <section className="git-document"><strong>{label}</strong><p>{message}</p></section>;
  }
  const title = { pdf: 'PDF', slides: 'PowerPoint', excel: 'Excel', word: 'Word' }[preview.kind];
  const unit = preview.kind === 'slides' ? (th ? 'สไลด์' : 'Slide') : (th ? 'หน้า' : 'Page');
  return (
    <section className="git-document" aria-label={label}>
      <header><strong>{label}</strong><span>{title} · {th ? 'ตัวอย่างเนื้อหา' : 'Content preview'}</span></header>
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

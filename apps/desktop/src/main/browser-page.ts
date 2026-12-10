import { randomBytes } from 'node:crypto';
import type { ServerResponse } from 'node:http';

// Self-contained local browser pages; no remote fonts, scripts, or assets.
const pageCss = `:root{color-scheme:dark;font-family:system-ui,-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;background:#090d15;color:#f2f5fa;line-height:1.55}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:grid;place-items:center;padding:clamp(16px,5vw,40px);background:radial-gradient(ellipse at top,#c48a2525,transparent 60%),#090d15}
main{width:min(100%,560px);background:#131b27;border:1px solid #344154;border-radius:24px;padding:clamp(20px,5vw,36px);box-shadow:0 24px 64px #0006}
.brand{display:flex;align-items:center;gap:12px;margin-bottom:26px}
.mark{display:grid;place-items:center;width:42px;height:42px;border-radius:12px;background:#2e2616;color:#f3c76a;border:1px solid #8b692c;font-weight:800;font-size:1.15rem}
.brand strong{display:block;letter-spacing:.06em;font-size:.95rem}
.eyebrow{display:block;color:#e5ba61;font-size:.72rem;text-transform:uppercase;letter-spacing:.09em;font-weight:700}
h1{font-size:clamp(1.55rem,5vw,2rem);letter-spacing:-.025em;line-height:1.2;margin:0 0 12px}
p{margin:0 0 16px;color:#b6c2d1}
.notice{background:#2a2418;border:1px solid #6d5429;color:#f1d397;border-radius:12px;padding:12px 14px;margin:20px 0;font-size:.9rem}
dl{margin:20px 0;border:1px solid #344154;border-radius:14px;overflow:hidden}
dt{font-size:.74rem;color:#aebed0;font-weight:700;padding:12px 14px 0}
dd{margin:0;padding:3px 14px 12px;overflow-wrap:anywhere;font-size:.9rem}
dd:not(:last-child){border-bottom:1px solid #344154}
code{font:inherit;font-family:ui-monospace,SFMono-Regular,Consolas,monospace;overflow-wrap:anywhere;word-break:break-word}
button{display:block;width:100%;min-height:48px;padding:12px 18px;border:1px solid #ffd489;border-radius:12px;background:#edb747;color:#16100a;font:inherit;font-weight:750;cursor:pointer}
button:hover{background:#ffd486}
button:focus-visible{outline:3px solid #fff;outline-offset:4px}
.foot{font-size:.82rem;color:#aebed0;margin:16px 0 0;text-align:center}
@media(prefers-color-scheme:light){:root{color-scheme:light;color:#162235;background:#eef1f5}body{background:radial-gradient(ellipse at top,#eebc5633,transparent 60%),#eef1f5}main{background:#fff;border-color:#d6dde6;box-shadow:0 16px 48px #14243712}.mark{background:#fff4d8;color:#694800;border-color:#ddb46a}.eyebrow{color:#855b06}p,.foot{color:#506174}.notice{background:#fffaed;border-color:#e6cc90;color:#624a17}dl,dd:not(:last-child){border-color:#d6dde6}dt{color:#53667c}button{border-color:#b27a1e;background:#edb747}button:focus-visible{outline-color:#425a80}}
`;

function escapeHtml(value: string): string {
  return value.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;').replaceAll("'", '&#39;');
}

/** body must be static trusted markup with any interpolated values HTML escaped. */
export function sendBrowserPage(response: ServerResponse, status: number, title: string, body: string, callback?: string): void {
  const nonce = randomBytes(24).toString('base64url');
  const formAction = callback === undefined ? "'none'" : `'self' ${new URL(callback).origin}`;
  const heading = escapeHtml(title);
  const markup = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>${heading} · lnwjud</title><style nonce="${nonce}">${pageCss}</style></head><body><main><div class="brand"><div class="mark" aria-hidden="true">L</div><div><strong>lnwjud</strong><span class="eyebrow">Secure connection</span></div></div><h1>${heading}</h1>${body}</main></body></html>`;
  response.writeHead(status, {
    'Content-Type': 'text/html; charset=utf-8',
    'Cache-Control': 'no-store',
    'Content-Security-Policy': `default-src 'none'; style-src 'nonce-${nonce}'; form-action ${formAction}; base-uri 'none'; frame-ancestors 'none'`,
    'Referrer-Policy': callback === undefined ? 'no-referrer' : 'same-origin',
    'X-Content-Type-Options': 'nosniff',
    'X-Frame-Options': 'DENY',
  });
  response.end(markup);
}

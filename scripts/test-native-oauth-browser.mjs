// Opt-in browser regression for the isolated Rust OAuth gateway fixture.
// No real ChatGPT account, OAuth token or public tunnel is contacted.
import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { createRequire } from 'node:module';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath, URL } from 'node:url';
import process from 'node:process';
import path from 'node:path';

const [approvalUrl, callbackUrl] = process.argv.slice(2);
const approval = new URL(approvalUrl);
const callback = new URL(callbackUrl);
assert.equal(approval.protocol, 'http:');
assert.equal(approval.hostname, '127.0.0.1');
assert.match(approval.pathname, /^\/approve\/[A-Za-z0-9_-]{43}$/);
assert.equal(callback.href, 'https://chatgpt.com/connector/oauth/fixture');
const require = createRequire(new URL('../apps/desktop/package.json', import.meta.url));
const { chromium } = require('@playwright/test');
let browser;
const errors = [];
for (const channel of [undefined, 'msedge', 'chrome']) {
  try {
    browser = await chromium.launch({ headless: true, args: ['--no-proxy-server', '--host-resolver-rules=MAP chatgpt.com ~NOTFOUND'], ...(channel ? { channel } : {}) });
    break;
  } catch (error) {
    errors.push(String(error));
  }
}
assert.ok(browser, errors.join('\n'));
try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, colorScheme: 'dark' });
  // Use CDP request-stage interception for every redirect hop. Playwright
  // route.continue() does not route subsequent redirect requests. The launch
  // resolver rule also prevents accidental real ChatGPT network access.
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  let interceptedCallback = null;
  const interceptionErrors = [];
  cdp.on('Fetch.requestPaused', async ({ requestId, request }) => {
    try {
      const url = new URL(request.url);
      if (url.origin === approval.origin) {
        await cdp.send('Fetch.continueRequest', { requestId });
      } else if (url.origin === callback.origin && url.pathname === callback.pathname) {
        assert.equal(request.method, 'GET');
        interceptedCallback = url.href;
        await cdp.send('Fetch.fulfillRequest', { requestId, responseCode: 200, responseHeaders: [{ name: 'Content-Type', value: 'text/plain; charset=utf-8' }], body: Buffer.from('Fixture callback received').toString('base64') });
      } else {
        await cdp.send('Fetch.failRequest', { requestId, errorReason: 'BlockedByClient' });
      }
    } catch (error) { interceptionErrors.push(String(error)); }
  });
  await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*', requestStage: 'Request' }] });
  const browserErrors = [];
  page.on('console', message => { if (message.type() === 'error') browserErrors.push(message.text()); });
  page.on('pageerror', error => browserErrors.push(String(error)));
  assert.equal((await page.goto(approval.href, { waitUntil: 'domcontentloaded', timeout: 15000 })).status(), 200);
  const button = page.getByRole('button', { name: 'Approve connection' });
  await button.waitFor({ state: 'visible' });
  const artifacts = fileURLToPath(new URL('../.local-artifacts/', import.meta.url));
  await mkdir(artifacts, { recursive: true });
  await page.screenshot({ path: path.join(artifacts, 'oauth-607-dark.png') });
  await page.emulateMedia({ colorScheme: 'light' });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.screenshot({ path: path.join(artifacts, 'oauth-607-mobile.png'), fullPage: true });
  const [callbackResponse] = await Promise.all([
    page.waitForResponse(response => { const url = new URL(response.url()); return url.origin === callback.origin && url.pathname === callback.pathname && response.request().method() === 'GET'; }, { timeout: 10000 }),
    page.waitForURL(url => url.origin === callback.origin && url.pathname === callback.pathname, { timeout: 10000 }),
    button.click(),
  ]).catch(error => { throw new Error(String(error) + '\n' + browserErrors.join('\n')); });
  assert.equal(callbackResponse.status(), 200);
  const destination = new URL(page.url());
  assert.ok(destination.searchParams.get('code'));
  assert.equal(callbackResponse.url(), destination.href);
  assert.equal(interceptedCallback, destination.href);
  assert.deepEqual(interceptionErrors, []);
  // The Rust test exchanges this isolated authorization code for the fixture
  // token and exercises MCP initialize/list/call/revocation.
  process.stdout.write(destination.href);
} finally {
  await browser.close();
}

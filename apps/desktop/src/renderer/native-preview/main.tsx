import { useEffect, useState, type JSX } from 'react';
import { createRoot } from 'react-dom/client';
import type { UiLocale } from '@lnwjud/ipc-contracts';
import { AppShell, type Screen } from '../features/shell/AppShell.js';
import fixture from '../../../../../native/desktop-preview/fixture.json' with { type: 'json' };
import '../styles.css';
import './preview.css';

const tauri = (window as Window & {
  __TAURI__?: { core: { invoke: (command: string) => Promise<unknown> } };
}).__TAURI__;
const host = navigator.userAgent.toLowerCase();
const platform = host.includes('windows') ? 'win32' : host.includes('mac') ? 'darwin' : 'linux';

function Preview(): JSX.Element {
  const [locale, setLocale] = useState<UiLocale>('th');
  const [screen, setScreen] = useState<Screen>('home');
  const copy = fixture.text[locale];

  useEffect(() => {
    requestAnimationFrame(() => requestAnimationFrame(() => {
      void tauri?.core.invoke('preview_ready').catch(console.error);
    }));
  }, []);

  useEffect(() => { document.documentElement.lang = locale; }, [locale]);
  return (
    <AppShell locale={locale} appVersion="5.9.7" hostPlatform={platform}
      mcpRunning={false} desktopFullBypassOn={false} stdioFullBypassOn={false}
      updateStatus={null} screen={screen} onNavigate={setScreen}
      onLocaleChange={setLocale} onUpdateAction={() => {}}>
      <div className="page-content">
        <div className="page-heading">
          <div><h1>{copy.title}</h1><p className="page-subtitle">{copy.subtitle}</p></div>
          <button type="button" onClick={() => setScreen('home')}>{copy.refresh}</button>
        </div>
        <div className="panel preview-agent"><span aria-hidden="true">◆</span><div>
          <strong>{copy.agent}</strong><p className="hint">{copy.agentDetail}</p>
        </div></div>
        <div className="preview-cards">
          <section className="panel"><h2>{copy.security}</h2><p className="hint">{copy.restricted}</p></section>
          <section className="panel"><h2>{copy.tunnel}</h2><p className="hint">{copy.tunnelDetail}</p></section>
        </div>
        <section className="panel">
          <h2>{copy.projects}</h2>
          <ul className="preview-projects">
            {fixture.projects.map((project) => <li key={project.path}>
              <strong>{project.name}</strong><span className="hint">{project.path}</span>
            </li>)}
          </ul>
        </section>
      </div>
    </AppShell>
  );
}

const root = document.getElementById('root');
if (!root) throw new Error('Missing dashboard preview root');
createRoot(root).render(<Preview />);

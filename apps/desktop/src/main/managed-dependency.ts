import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';
import path from 'node:path';
import { promisify } from 'node:util';

const runFile = promisify(execFile);
const REFRESH_INTERVAL = 6 * 60 * 60 * 1_000;
const RETRY_INTERVAL = 5 * 60 * 1_000;

interface StagedDependency {
  readonly version: string;
  readonly path: string;
  readonly releaseSha256: string;
}

export class ManagedDependency {
  private readonly abort = new AbortController();
  private selected: StagedDependency | null = null;
  private latest: StagedDependency | null = null;
  private timer: NodeJS.Timeout | null = null;
  private operation: Promise<void> | null = null;

  public constructor(private readonly options: {
    readonly runtime: string;
    readonly dataPath: string;
    readonly provider: 'tunnel-client' | 'cloudflared';
    readonly manualPath: () => string | null;
    readonly selection?: { readonly get: () => string | null; readonly set: (value: string) => void };
    readonly onActivity?: (running: boolean) => void;
    readonly onUpdate?: (version: string, select: () => void) => Promise<void>;
    readonly onError: (message: string) => void;
  }) {}

  public path(): string | null {
    return this.selected !== null && existsSync(this.selected.path) ? this.selected.path : null;
  }

  public selectedVersion(): string | null {
    return this.path() === null ? null : this.selected?.version ?? null;
  }

  public latestVersion(): string | null { return this.latest?.version ?? null; }

  public waitForUpdate(): Promise<void> { return this.operation ?? Promise.resolve(); }

  public checkForUpdates(): Promise<void> {
    if (!this.automatic()) return Promise.resolve();
    if (this.operation !== null) return this.operation;
    if (this.timer !== null) clearTimeout(this.timer);
    let delay = REFRESH_INTERVAL;
    this.options.onActivity?.(true);
    this.operation = this.stageLatest().catch((error: unknown) => {
      if (this.abort.signal.aborted) return;
      delay = RETRY_INTERVAL;
      this.reportError(error);
      if (this.path() === null) throw error;
    }).finally(() => {
      this.operation = null;
      this.options.onActivity?.(false);
      this.schedule(delay);
    });
    return this.operation;
  }

  public async ensure(): Promise<void> {
    if (!this.automatic()) return;
    const pending = this.operation ?? (this.path() === null ? this.checkForUpdates() : null);
    await pending;
  }

  public close(): void {
    this.abort.abort();
    if (this.timer !== null) clearTimeout(this.timer);
  }

  private automatic(): boolean {
    return !this.abort.signal.aborted && !this.options.manualPath()?.trim();
  }

  private async stageLatest(): Promise<void> {
    if (this.path() === null) {
      const selection = this.options.selection?.get() ?? null;
      const cached = await this.lookup('cached', selection).catch(() => null);
      if (cached !== null) this.select(cached);
    }
    if (!this.automatic()) return;
    const candidate = await this.lookup('provision');
    this.latest = candidate;
    if (!this.automatic() || this.path() === candidate.path) return;
    if (this.path() === null || this.options.onUpdate === undefined) {
      this.select(candidate);
      return;
    }
    // Confirming a restart can wait on Tunnel's lifecycle. Only the download
    // and verification are part of the readiness promise used by Start.
    void this.options.onUpdate(candidate.version, () => {
      if (this.latest === candidate) this.select(candidate);
    }).catch((error: unknown) => this.reportError(error));
  }

  private schedule(delay: number): void {
    if (this.timer !== null) clearTimeout(this.timer);
    if (this.abort.signal.aborted) return;
    this.timer = setTimeout(() => {
      this.timer = null;
      void this.checkForUpdates().catch(() => undefined);
    }, delay);
    this.timer.unref();
  }

  private reportError(error: unknown): void {
    if (!this.abort.signal.aborted) this.options.onError(error instanceof Error ? error.message : String(error));
  }

  private select(candidate: StagedDependency): void {
    if (!this.automatic()) return;
    this.options.selection?.set(`${candidate.version}-${candidate.releaseSha256}`);
    this.selected = candidate;
  }

  private async lookup(action: 'cached' | 'provision', release: string | null = null): Promise<StagedDependency> {
    const { provider, dataPath, runtime } = this.options;
    const arguments_ = [`--${action}-${provider}`, '--data-path', dataPath];
    if (release !== null) arguments_.push('--cached-release', release);
    const { stdout } = await runFile(runtime, arguments_, {
      signal: this.abort.signal,
      timeout: 180_000,
      maxBuffer: 64 * 1024,
      windowsHide: true,
    });
    const result = JSON.parse(stdout) as { readonly mode?: unknown; readonly staged?: Partial<StagedDependency> };
    const staged = result.staged;
    const cache = path.resolve(dataPath, 'runtime', provider);
    if (result.mode !== 'auto' || typeof staged?.path !== 'string' || typeof staged.version !== 'string'
      || typeof staged.releaseSha256 !== 'string' || !/^[0-9a-f]{64}$/.test(staged.releaseSha256)) {
      throw new Error(`Invalid managed ${provider} result`);
    }
    const relative = path.relative(cache, staged.path);
    if (relative === '' || relative.startsWith('..') || path.isAbsolute(relative) || !existsSync(staged.path)) {
      throw new Error(`Invalid managed ${provider} path`);
    }
    return { version: staged.version, path: staged.path, releaseSha256: staged.releaseSha256 };
  }
}

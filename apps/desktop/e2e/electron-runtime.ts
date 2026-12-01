import { execFile, type ChildProcess } from 'node:child_process';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);

export function electronExecutablePath(desktopRoot: string, platform: NodeJS.Platform = process.platform): string {
  const executable = platform === 'win32' ? ['electron.exe']
    : platform === 'darwin' ? ['Electron.app', 'Contents', 'MacOS', 'Electron']
      : ['electron'];
  return path.join(desktopRoot, 'node_modules', 'electron', 'dist', ...executable);
}

function hasExited(child: ChildProcess): boolean {
  return child.exitCode !== null || child.signalCode !== null;
}

async function waitForExit(child: ChildProcess, timeoutMs: number): Promise<boolean> {
  if (hasExited(child)) return true;
  return new Promise<boolean>((resolve) => {
    const settle = (exited: boolean): void => {
      clearTimeout(timer);
      child.removeListener('exit', onExit);
      resolve(exited);
    };
    const onExit = (): void => settle(true);
    const timer = setTimeout(() => settle(hasExited(child)), timeoutMs);
    child.once('exit', onExit);
    if (hasExited(child)) settle(true);
  });
}

// POSIX launchers use detached:true so cleanup owns this process group only.
export async function terminateProcessTree(child: ChildProcess): Promise<void> {
  const pid = child.pid;
  if (pid === undefined) return;
  if (process.platform === 'win32') {
    // taskkill can fail transiently while Electron is closing. Do not discard
    // its exit status or report cleanup success until the owned child exits.
    const failures: string[] = [];
    for (let attempt = 0; attempt < 3; attempt += 1) {
      if (hasExited(child)) return;
      try {
        await execFileAsync('taskkill.exe', ['/PID', String(pid), '/T', '/F'], {
          shell: false, windowsHide: true, timeout: 5_000, maxBuffer: 64 * 1024,
        });
      } catch (error: unknown) {
        failures.push(error instanceof Error ? error.message : String(error));
      }
      if (await waitForExit(child, 2_000)) return;
      if (attempt < 2) await delay(100);
    }
    throw new Error(`Could not terminate owned E2E Electron process ${pid}: ${failures.join('; ') || 'taskkill returned but root exit was not observed'}`);
  }
  try {
    process.kill(-pid, 'SIGKILL');
  } catch (error: unknown) {
    if (!(error instanceof Error && 'code' in error && error.code === 'ESRCH')) throw error;
  }
  if (!await waitForExit(child, 10_000)) {
    throw new Error(`Timed out terminating E2E Electron process group ${pid}`);
  }
}

import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { titlebarDragEnabled } from '../src/renderer/features/shell/AppShell.js';

const APPSHELL_SOURCE = path.resolve(
  import.meta.dirname, '..', 'src', 'renderer', 'features', 'shell', 'AppShell.tsx',
);

describe('native titlebar drag', () => {
  it('enables the header drag handlers on both custom-chrome platforms', () => {
    // macOS draws the header into the title-bar area too, and its WKWebView
    // ignores the CSS drag region the Electron window relied on.
    expect(titlebarDragEnabled(true, 'win32')).toBe(true);
    expect(titlebarDragEnabled(true, 'darwin')).toBe(true);
  });

  it('stays off without a native window and on platforms with their own decorations', () => {
    expect(titlebarDragEnabled(false, 'win32')).toBe(false);
    expect(titlebarDragEnabled(false, 'darwin')).toBe(false);
    expect(titlebarDragEnabled(true, 'linux')).toBe(false);
  });

  it('wires drag and double-click to the draggable flag and keeps caption buttons Windows-only', async () => {
    const source = await readFile(APPSHELL_SOURCE, 'utf8');
    expect(source).toContain('const nativeDraggableChrome = titlebarDragEnabled(native, props.hostPlatform);');
    expect(source.split('nativeDraggableChrome ? (event)').length - 1).toBe(2);
    // The old gate made both handlers Windows-only.
    expect(source).not.toContain('nativeWindowsChrome ? (event)');
    // macOS keeps its native traffic lights, so no custom caption buttons.
    expect(source).toContain('{nativeWindowsChrome ? <NativeWindowControls t={t} /> : null}');
  });
});

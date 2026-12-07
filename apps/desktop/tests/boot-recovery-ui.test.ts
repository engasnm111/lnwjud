import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  BootScreen,
  formatBootFailureMessages,
  isNativeWindowsChrome,
} from '../src/renderer/features/shell/BootScreen.js';

const noop = (): void => undefined;

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('boot recovery UI', () => {
  it('deduplicates identical boot failures and preserves distinct ordered messages', () => {
    expect(formatBootFailureMessages([])).toBeNull();
    expect(formatBootFailureMessages(['  ', ''])).toBeNull();
    expect(formatBootFailureMessages([
      'CONFLICT: Could not attach to the owner of this profile',
      'CONFLICT: Could not attach to the owner of this profile',
    ])).toBe('CONFLICT: Could not attach to the owner of this profile');
    expect(formatBootFailureMessages([
      'CONFLICT: first',
      'UNAVAILABLE: second',
      'CONFLICT: first',
    ])).toBe('CONFLICT: first · UNAVAILABLE: second');
  });

  it('detects Windows native chrome only for Windows native hosts', () => {
    expect(isNativeWindowsChrome(false, 'Win32')).toBe(false);
    expect(isNativeWindowsChrome(true, 'Win32')).toBe(true);
    expect(isNativeWindowsChrome(true, 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)')).toBe(true);
    expect(isNativeWindowsChrome(true, 'MacIntel')).toBe(false);
    expect(isNativeWindowsChrome(true, 'Darwin')).toBe(false);
    expect(isNativeWindowsChrome(true, 'Linux x86_64')).toBe(false);

    vi.stubGlobal('navigator', { platform: 'Win32', userAgent: 'Mozilla/5.0 (Windows NT 10.0)' });
    expect(isNativeWindowsChrome(true)).toBe(true);
  });

  it('renders native Windows chrome and recovery actions when boot fails', () => {
    const markup = renderToStaticMarkup(createElement(BootScreen, {
      locale: 'th',
      bootError: 'CONFLICT: Another lnwjud Desktop window already owns this profile',
      nativeWindowsChrome: true,
      onRetry: noop,
      onOpenLogs: noop,
    }));
    expect(markup).toContain('data-host-platform="win32"');
    expect(markup).toContain('custom-titlebar boot-titlebar');
    expect(markup).toContain('data-native-window-controls="true"');
    expect(markup).toContain('native-window-controls');
    expect(markup).toContain('native-window-close');
    expect(markup).toContain('role="alert"');
    expect(markup).toContain('เปิด lnwjud ไม่สำเร็จ');
    expect(markup).toContain('ลองใหม่');
    expect(markup).toContain('เปิดบันทึกการทำงาน');
  });

  it('renders loading state without Windows controls when nativeWindowsChrome is disabled', () => {
    const markup = renderToStaticMarkup(createElement(BootScreen, {
      locale: 'en',
      bootError: null,
      nativeWindowsChrome: false,
      onRetry: noop,
      onOpenLogs: noop,
    }));
    expect(markup).not.toContain('data-host-platform="win32"');
    expect(markup).not.toContain('native-window-controls');
    expect(markup).toContain('boot-screen');
  });
});

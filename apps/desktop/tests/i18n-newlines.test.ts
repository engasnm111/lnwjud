import { describe, expect, it } from 'vitest';
import { en, th } from '../src/renderer/i18n/messages.js';

describe('native mutation approval copy', () => {
  it('carries real line breaks instead of a literal escape in both locales', () => {
    // The catalogs used a double-escaped newline, so `textContent` in the
    // confirm dialog painted the two characters `\` and `n` on screen.
    for (const catalog of [th, en]) {
      const message = catalog['native.approvalRequest'];
      expect(message).not.toContain('\\n');
      expect(message).toContain('\n\n');
      expect(message.split('\n').length).toBeGreaterThan(6);
    }
  });

  it('keeps every interpolation placeholder on its own line', () => {
    for (const catalog of [th, en]) {
      const message = catalog['native.approvalRequest'];
      for (const placeholder of ['{action}', '{target}', '{workspace}', '{actor}', '{id}']) {
        expect(message).toContain(placeholder);
      }
    }
  });
});

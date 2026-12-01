import type { UiLocale } from '@lnwjud/ipc-contracts';
import { createTranslator } from './i18n/index.js';

// Use the browser's modal top layer for focus containment, with app styling.
// No authorization is granted until the user explicitly presses Confirm.
export function confirmAction(message: string, locale: UiLocale): Promise<boolean> {
  if (typeof document === 'undefined') return Promise.resolve(false);
  const t = createTranslator(locale);
  const dialog = document.createElement('dialog');
  if (typeof dialog.showModal !== 'function') return Promise.resolve(window.confirm(message));
  const previousFocus = document.activeElement;
  dialog.className = 'app-confirm-dialog';
  dialog.setAttribute('aria-label', t('dialog.confirmTitle'));
  const heading = document.createElement('h2');
  heading.textContent = t('dialog.confirmTitle');
  const description = document.createElement('p');
  description.textContent = message;
  const form = document.createElement('form');
  form.method = 'dialog';
  form.className = 'inline-actions app-confirm-actions';
  const cancel = document.createElement('button');
  cancel.type = 'submit';
  cancel.value = 'cancel';
  cancel.className = 'app-confirm-cancel';
  cancel.textContent = t('dialog.cancel');
  cancel.autofocus = true;
  const confirm = document.createElement('button');
  confirm.type = 'submit';
  confirm.value = 'confirm';
  confirm.className = 'btn-save-gold app-confirm-submit';
  confirm.textContent = t('dialog.confirm');
  form.append(cancel, confirm);
  dialog.append(heading, description, form);
  document.body.append(dialog);
  return new Promise((resolve) => {
    const cleanup = (accepted: boolean): void => {
      dialog.remove();
      if (previousFocus instanceof HTMLElement && previousFocus.isConnected) previousFocus.focus();
      resolve(accepted);
    };
    dialog.addEventListener('close', () => cleanup(dialog.returnValue === 'confirm'), { once: true });
    try {
      dialog.showModal();
      cancel.focus();
    } catch {
      cleanup(false);
    }
  });
}

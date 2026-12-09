import type { PermissionProfileName, UserSettings } from '@lnwjud/ipc-contracts';

/** The desktop and stdio permission profiles that gate Full Bypass. */
export interface PermissionProfiles {
  readonly desktop: PermissionProfileName;
  readonly stdio: PermissionProfileName;
}

/**
 * Drop a drafted Full Bypass flag whose profile is no longer `full`.
 *
 * `SettingsPage` saves a profile change immediately, and the host clears the
 * matching `desktop_full_bypass_all` / `stdio_full_bypass_all` row in the same
 * transaction. This panel keeps its whole draft while it holds unsaved edits,
 * so the stale `true` survives that save and is posted on the next "Save
 * changes". The host reads an enabled bypass flag combined with a non-`full`
 * profile as a request to rewrite that profile back to `full`, which silently
 * undoes the change the user just made.
 *
 * A draft can only come back with `true` for a profile that is `full` again
 * because the user toggled it there, so this never resurrects a disabled
 * bypass: the flag is only ever cleared, never set.
 */
export function clearStaleFullBypass(draft: UserSettings, profiles: PermissionProfiles): UserSettings {
  const desktop = profiles.desktop !== 'full' && draft.desktopFullBypassAll;
  const stdio = profiles.stdio !== 'full' && draft.stdioFullBypassAll;
  if (!desktop && !stdio) return draft;
  return {
    ...draft,
    ...(desktop ? { desktopFullBypassAll: false } : {}),
    ...(stdio ? { stdioFullBypassAll: false } : {}),
  };
}

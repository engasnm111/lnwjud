import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const main = readFileSync(new URL('../../../native/desktop/src/main.rs', import.meta.url), 'utf8');

/// Startup used to resolve and migrate the legacy profile before the instance
/// lock, so two launches could stage the same profile root at the same time.
/// The order lives in `run()`; there is no runtime seam that can be exercised
/// without launching the real desktop, so it is asserted on the source.
const indexOfOnce = (needle: string): number => {
  const first = main.indexOf(needle);
  expect(first, `${needle} is missing from native/desktop/src/main.rs`).toBeGreaterThanOrEqual(0);
  expect(main.indexOf(needle, first + 1), `${needle} appears more than once`).toBe(-1);
  return first;
};

describe('native desktop startup order', () => {
  it('takes the instance lock before resolving, prompting for, or creating a profile', () => {
    const lockDir = indexOfOnce('let lock_dir = args.profile.instance_lock_dir()?;');
    const lock = indexOfOnce('acquire_or_activate_desktop(&lock_dir)');
    const prompt = indexOfOnce('can_prompt_legacy_choice()');
    const resolve = indexOfOnce('resolve_or_list_legacy_profiles(&root, None, None)');
    const migrate = indexOfOnce('desktop_profile::initialize(&root, Some(&chosen), None)');
    const fresh = indexOfOnce('initialize_fresh(&root)');

    expect(lockDir).toBeLessThan(lock);
    expect(lock).toBeLessThan(prompt);
    expect(lock).toBeLessThan(resolve);
    expect(lock).toBeLessThan(migrate);
    expect(lock).toBeLessThan(fresh);
  });

  it('returns a secondary launch before the legacy prompt can touch the profile root', () => {
    const lock = indexOfOnce('acquire_or_activate_desktop(&lock_dir)');
    const secondary = indexOfOnce('report_occupied(args.ready_file.as_deref(), staged_launch)');
    const resolve = indexOfOnce('resolve_or_list_legacy_profiles(&root, None, None)');

    expect(lock).toBeLessThan(secondary);
    expect(secondary).toBeLessThan(resolve);
  });
});

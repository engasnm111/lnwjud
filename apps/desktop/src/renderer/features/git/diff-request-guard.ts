/**
 * Monotonic token guard for the asynchronously loaded file diff.
 *
 * Clicking a slow file and then a fast one, or switching workspace while a diff
 * request is still in flight, delivered the older response last and repainted
 * the panel with the wrong file's patch. Every request takes the next token and
 * may only publish while it is still the newest one; the workspace reset
 * invalidates whatever is in flight.
 */
export interface DiffRequestGuard {
  /** Claims the newest token for a request that is about to start. */
  begin(): number;
  /** True while `token` is still the newest token issued. */
  isCurrent(token: number): boolean;
  /** Discards the token of every in-flight request. */
  invalidate(): void;
}

export function createDiffRequestGuard(): DiffRequestGuard {
  let issued = 0;
  return {
    begin: (): number => {
      issued += 1;
      return issued;
    },
    isCurrent: (token: number): boolean => token === issued,
    invalidate: (): void => {
      issued += 1;
    },
  };
}

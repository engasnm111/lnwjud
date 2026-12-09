/**
 * Serialize dashboard reconciliation without dropping a request.
 *
 * Background reconciliation runs on a timer while user actions also refresh.
 * A plain busy flag rejected whichever call arrived second, so a mutation that
 * landed during a poll kept the pre-mutation screen until the next tick. This
 * queue remembers that request and runs exactly one trailing pass before the
 * owning pass resolves, so a mutation is always followed by a reconciliation
 * that started after it. Requests that arrive while the trailing pass is
 * already pending coalesce into it, because every one of them will observe the
 * same state.
 */
export class RefreshQueue {
  private running = false;
  private pending: (() => Promise<void>) | null = null;

  /** True while a pass is in flight, including its trailing pass. */
  public get busy(): boolean {
    return this.running;
  }

  public async run(reconcile: () => Promise<void>): Promise<void> {
    if (this.running) {
      this.pending = reconcile;
      return;
    }
    this.running = true;
    // A failed pass releases the queue and drops the coalesced request: the
    // failure is reported to its caller, and the next reconciliation tick
    // observes the same state again anyway.
    let current: (() => Promise<void>) | null = reconcile;
    try {
      while (current !== null) {
        await current();
        current = this.pending;
        this.pending = null;
      }
    } finally {
      this.running = false;
      this.pending = null;
    }
  }
}

/**
 * Monotonic revision for a value the operator can change while a request that
 * observed the previous value is still in flight.
 *
 * A locale change completes immediately on the host but a dashboard request
 * started before it returns the previous locale. Comparing the captured
 * revision keeps that stale response from reverting the operator's choice.
 */
export class MutationRevision {
  private revision = 0;

  public captureRevision(): number {
    return this.revision;
  }

  public isCurrent(revision: number): boolean {
    return revision === this.revision;
  }

  public recordMutation(): void {
    this.revision += 1;
  }
}

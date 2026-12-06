import { groupDismissByRevision } from "./organize";

export const DISMISS_UNDO_MS = 8000;
export const MAX_DISMISS_BATCH = 100;

export function dismissUndoCopy(count: number): string {
  return `${count} ${count === 1 ? "task" : "tasks"} dismissed. History stays in All tasks.`;
}

/** Pack whole retry chains into batches of at most 100 ids. Never splits a chain. */
export function batchDismissChains(chains: readonly (readonly string[])[]): string[][] {
  const batches: string[][] = [];
  let current: string[] = [];
  for (const chain of chains) {
    const ids = [...new Set(chain)];
    if (!ids.length) continue;
    if (ids.length > MAX_DISMISS_BATCH) {
      throw new Error(`A retry chain has ${ids.length} tasks; dismiss batches stay at ${MAX_DISMISS_BATCH}.`);
    }
    if (current.length && current.length + ids.length > MAX_DISMISS_BATCH) {
      batches.push(current);
      current = [];
    }
    current.push(...ids);
  }
  if (current.length) batches.push(current);
  return batches;
}

export interface PendingDismissState {
  /** Card heads that were dismissed (for undo copy). */
  cards: string[];
  /** Every task id in every retry chain, hidden from the list. */
  ids: string[];
  dueAt: number;
  /** Ids already sent successfully — remount must not send them again. */
  committed: string[];
}

export type DismissResolveResult = { eligible: string[]; restored: string[]; reason?: string };

export interface PendingDismissDeps {
  now: () => number;
  setTimeout: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimeout: (id: ReturnType<typeof setTimeout>) => void;
  dismiss: (ids: string[], expect_rev?: number) => Promise<void>;
  /** Re-check eligibility at commit time against the latest task records (may be async). */
  resolve: (ids: string[]) => DismissResolveResult | Promise<DismissResolveResult>;
  expectRev?: (ids: string[]) => number | undefined;
  /** Per-id revisions so equal-rev groups can pass expect_rev correctly. */
  revsFor?: (ids: string[]) => Record<string, number | undefined>;
}

type Listener = () => void;

export class PendingDismissController {
  private cards: string[] = [];
  private ids: string[] = [];
  private chains: string[][] = [];
  private committed = new Set<string>();
  private dueAt = 0;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private pendingError: Error | null = null;
  private committing = false;
  private deferred: string[][] = [];
  private listeners = new Set<Listener>();

  constructor(private readonly deps: PendingDismissDeps) {}

  subscribe(listener: Listener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private emit() {
    for (const listener of this.listeners) listener();
  }

  private arm(ms: number) {
    if (this.timer !== undefined) this.deps.clearTimeout(this.timer);
    this.timer = this.deps.setTimeout(() => { void this.commit(); }, ms);
  }

  exportState(): PendingDismissState | null {
    if (!this.ids.length && !this.committed.size) return null;
    return { cards: [...this.cards], ids: [...this.ids], dueAt: this.dueAt, committed: [...this.committed] };
  }

  hiddenIds(): string[] {
    return [...this.ids];
  }

  cardCount(): number {
    return this.committing ? 0 : this.cards.length;
  }

  canUndo(): boolean {
    return !this.committing && this.cards.length > 0;
  }

  error(): Error | null {
    return this.pendingError;
  }

  clearError() {
    this.pendingError = null;
    this.emit();
  }

  queue(chains: string[][]): { hiddenIds: string[]; cardCount: number } {
    // A new undo window with nothing in flight clears a prior dismiss error.
    if (!this.committing) this.pendingError = null;
    for (const chain of chains) {
      if (!chain.length) continue;
      const head = chain[0]!;
      if (!this.cards.includes(head)) this.cards.push(head);
      for (const id of chain) if (!this.ids.includes(id)) this.ids.push(id);
      this.chains.push([...chain]);
    }
    if (this.committing) {
      this.deferred.push(...chains.filter(chain => chain.length));
      this.emit();
      return { hiddenIds: this.hiddenIds(), cardCount: this.cards.length };
    }
    this.dueAt = this.deps.now() + DISMISS_UNDO_MS;
    this.arm(DISMISS_UNDO_MS);
    this.emit();
    return { hiddenIds: this.hiddenIds(), cardCount: this.cards.length };
  }

  undo() {
    // Once task.dismiss is in flight there is no inverse — keep the cards hidden.
    if (this.committing) return;
    if (this.timer !== undefined) this.deps.clearTimeout(this.timer);
    this.timer = undefined;
    this.cards = [];
    this.ids = [];
    this.chains = [];
    this.deferred = [];
    this.dueAt = 0;
    this.pendingError = null;
    this.emit();
  }

  async flush() {
    if (this.timer !== undefined) this.deps.clearTimeout(this.timer);
    this.timer = undefined;
    await this.commit();
  }

  private async commit() {
    if (this.committing) return;
    const pending = this.ids.filter(id => !this.committed.has(id));
    if (!pending.length) {
      this.cards = [];
      this.ids = [];
      this.chains = [];
      this.dueAt = 0;
      this.pendingError = null;
      this.emit();
      return;
    }
    this.committing = true;
    this.timer = undefined;
    this.emit();
    let resolved: DismissResolveResult;
    try {
      resolved = await this.deps.resolve(pending);
    } catch (error) {
      const failed = error instanceof Error ? error : new Error(String(error));
      this.pendingError = failed;
      // Resolve failed — restore the in-flight cards; keep any dismiss queued during resolve.
      this.cards = [];
      this.ids = [];
      this.chains = [];
      this.dueAt = 0;
      this.committed.clear();
      this.committing = false;
      this.emit();
      if (this.deferred.length) {
        const next = this.deferred;
        this.deferred = [];
        const kept = this.pendingError;
        this.queue(next);
        if (kept) this.pendingError = kept;
        this.emit();
      }
      return;
    }
    const eligibleSet = new Set(resolved.eligible);
    const restored = new Set(resolved.restored);
    const restoreError = restored.size
      ? new Error(resolved.reason ?? "Some tasks can no longer be dismissed.")
      : null;
    if (restored.size) {
      this.ids = this.ids.filter(id => !restored.has(id));
      this.cards = this.cards.filter(id => !restored.has(id));
      this.chains = this.chains
        .map(chain => chain.filter(id => !restored.has(id)))
        .filter(chain => chain.length > 0);
      this.pendingError = restoreError;
    }
    const toSend = pending.filter(id => eligibleSet.has(id) && !restored.has(id));
    if (!toSend.length) {
      this.cards = [];
      this.ids = [];
      this.chains = [];
      this.dueAt = 0;
      this.committed.clear();
      this.committing = false;
      this.emit();
      if (this.deferred.length) {
        const next = this.deferred;
        this.deferred = [];
        const kept = this.pendingError;
        this.queue(next);
        if (kept) this.pendingError = kept;
        this.emit();
      }
      return;
    }
    const pendingSet = new Set(toSend);
    const chains = this.chains
      .map(chain => chain.filter(id => pendingSet.has(id)))
      .filter(chain => chain.length > 0);
    // Keep any orphan pending ids that lost their chain grouping.
    const covered = new Set(chains.flat());
    for (const id of toSend) if (!covered.has(id)) chains.push([id]);
    try {
      for (const batch of batchDismissChains(chains)) {
        const revs = this.deps.revsFor?.(batch) ?? {};
        const groups = this.deps.revsFor
          ? groupDismissByRevision(batch, revs)
          : [{ ids: batch, expect_rev: this.deps.expectRev?.(batch) }];
        for (const group of groups) {
          await this.deps.dismiss(group.ids, group.expect_rev);
          for (const id of group.ids) this.committed.add(id);
        }
      }
      this.cards = [];
      this.ids = [];
      this.chains = [];
      this.dueAt = 0;
      this.committed.clear();
      // Keep the restore notice when some chains came back; clear only on a clean commit.
      this.pendingError = restoreError;
      this.emit();
    } catch (error) {
      const failed = error instanceof Error ? error : new Error(String(error));
      this.pendingError = failed;
      // Already-sent ids stay dismissed server-side; uncommitted cards come back so the person can retry.
      this.cards = [];
      this.ids = [];
      this.chains = [];
      this.dueAt = 0;
      this.committed.clear();
      this.emit();
    } finally {
      this.committing = false;
      if (this.deferred.length) {
        const next = this.deferred;
        this.deferred = [];
        // Preserve the commit error while queuing the next dismiss window.
        const kept = this.pendingError;
        this.queue(next);
        if (kept) this.pendingError = kept;
        this.emit();
      } else {
        this.emit();
      }
    }
  }
}

import { scheduleDeadline } from "../deadline";
import { CoreError } from "../core/errors";

/** Concurrent full-session viewer streams across all sessions; extra viewers are refused, never queued. */
export const SESSION_STREAM_SLOTS = 4;

interface Job { start: () => void; cancel: (reason: CoreError) => void; owner?: string }
/** Bound transient concurrency without renewing queued requests' original clocks. */
export class CallAdmission {
  private active = 0;
  get activeCount(): number { return this.active; }
  /**
   * `label` names the pool in the refusal; a zero queue refuses as soon as every slot is busy. `reserve` slots go only
   * to an owner that holds none, so owners whose calls hang cannot take the last slots from one that holds none.
   */
  constructor(private readonly limit = 8, private readonly queueLimit = 32, private readonly label = "plugin registry call", private readonly reserve = 0) {}
  private readonly queued: Job[] = [];
  private readonly held = new Map<string, number>();
  private mayStart(owner: string | undefined): boolean {
    if (this.active >= this.limit) return false;
    return owner === undefined || !this.held.get(owner) || this.active < this.limit - this.reserve;
  }
  /** The first waiting call that may start now; with a reserve this need not be the oldest. */
  private startNext(): void {
    const index = this.queued.findIndex(job => this.mayStart(job.owner));
    if (index >= 0) this.queued.splice(index, 1)[0]!.start();
  }
  /** `owner` names whose call this is; it matters only to a pool with a reserve. */
  run<T>(deadlineAt: number, task: (signal: AbortSignal) => Promise<T>, parent?: AbortSignal, owner?: string): Promise<T> {
    const parentFailure = () => parent?.reason instanceof CoreError && parent.reason.code === "plugin_timeout"
      ? parent.reason : new CoreError("plugin_unavailable", "owning plugin call ended");
    // A call that would wait (every slot busy, or only reserved ones free) counts against the queue limit.
    if (!this.mayStart(owner) && this.queued.length >= this.queueLimit) return Promise.reject(new CoreError("plugin_unavailable", `${this.label} capacity exhausted`));
    if (Date.now() >= deadlineAt) return Promise.reject(new CoreError("plugin_timeout", "plugin call expired before admission"));
    if (parent?.aborted) return Promise.reject(parentFailure());
    return new Promise<T>((resolve, reject) => {
      const controller = new AbortController();
      let started = false, over = false, reason: CoreError | undefined;
      const finish = () => { over = true; cancelDeadline(); parent?.removeEventListener("abort", abort); };
      const job: Job = {
        owner,
        cancel: failure => {
          if (over || reason) return;
          reason = failure; controller.abort();
          if (!started) {
            const index = this.queued.indexOf(job); if (index >= 0) this.queued.splice(index, 1);
            finish(); reject(failure);
          }
        },
        start: () => {
          if (over) return;
          if (Date.now() >= deadlineAt) { job.cancel(new CoreError("plugin_timeout", "plugin call expired before execution")); return; }
          started = true; this.active++;
          if (owner !== undefined) this.held.set(owner, (this.held.get(owner) ?? 0) + 1);
          void Promise.resolve().then(() => {
            if (controller.signal.aborted) throw reason;
            return task(controller.signal);
          }).then(
            value => {
              if (!reason && Date.now() >= deadlineAt) reason = new CoreError("plugin_timeout", "plugin call completed after its absolute deadline");
              finish(); if (reason) reject(reason); else resolve(value);
            },
            failure => {
              // The owner shares this deadline and may observe it first (late timers, an earlier poll),
              // ending the work as "owning plugin call ended"; that is still this call's timeout.
              if (!reason && Date.now() >= deadlineAt) reason = new CoreError("plugin_timeout", "plugin call passed its absolute deadline");
              finish(); reject(reason ?? failure);
            },
          ).finally(() => {
            this.active--;
            if (owner !== undefined) { const left = this.held.get(owner)! - 1; if (left) this.held.set(owner, left); else this.held.delete(owner); }
            this.startNext();
          });
        },
      };
      const abort = () => job.cancel(parentFailure());
      const cancelDeadline = scheduleDeadline(deadlineAt, () => job.cancel(new CoreError("plugin_timeout", "plugin call passed its absolute deadline")), true); parent?.addEventListener("abort", abort, { once: true });
      if (this.mayStart(owner)) job.start(); else this.queued.push(job);
    });
  }
}

/** A canceled waiter is removed immediately; only running work owns cleanup. */
export class SerialCalls {
  private active = false;
  private readonly queued: { start(): void; cancel(): void }[] = [];
  run<T>(signal: AbortSignal, action: () => Promise<T>): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      let started = false;
      const detach = () => signal.removeEventListener("abort", job.cancel);
      const job = {
        cancel: () => {
          if (started) return; // The running action owns its cancellation/cleanup.
          const index = this.queued.indexOf(job);
          if (index >= 0) this.queued.splice(index, 1);
          detach(); reject(new CoreError("plugin_unavailable", "owning plugin call ended before execution"));
        },
        start: () => {
          if (signal.aborted) { job.cancel(); this.next(); return; }
          started = true; detach(); this.active = true;
          void Promise.resolve().then(action).then(resolve, reject).finally(() => this.next());
        },
      };
      signal.addEventListener("abort", job.cancel, { once: true });
      if (signal.aborted) job.cancel();
      else if (this.active) this.queued.push(job);
      else job.start();
    });
  }
  private next(): void { this.active = false; this.queued.shift()?.start(); }
}

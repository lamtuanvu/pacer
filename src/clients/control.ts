import { randomBytes, randomUUID, timingSafeEqual } from 'node:crypto';
import { z } from 'zod';
import { CoreError } from '../core/errors';

export const clientAction = z.discriminatedUnion('type', [
  z.object({type: z.literal('theme.get')}),
  z.object({type: z.literal('theme.set'), value: z.enum(['system', 'light', 'dark'])}),
  z.object({type: z.literal('navigate'), route: z.string().min(1).max(2048).regex(/^\/(?!\/)[^\u0000-\u001f]*$/)}),
  z.object({type: z.literal('window'), action: z.enum(['show', 'minimize', 'toggle-maximize', 'close'])}),
  z.object({type: z.literal('tray'), action: z.enum(['show', 'hide'])}),
  z.object({type: z.literal('launch-at-login'), enabled: z.boolean()}),
  z.object({type: z.literal('quit')}),
]);
export type ClientAction = z.infer<typeof clientAction>;
/** Internal: only the service asks for a layout report (src/canvas/report.ts), so it is not in the public union above. */
export interface ReportAction { type: 'canvas.report'; project: string; view: string; board: string; hash: string; viewport: { w: number; h: number }; theme: 'light' | 'dark'; /** What is left of the caller's wait when a page claims it. */ timeout_ms: number }
/** A canvas screen enrolls a worker of its own with `canvas.report:<project id>` while it shows that project. Such a
 *  worker gets report requests for that project, and is no target for a page's own actions. */
const REPORT_FEATURE = /^canvas\.report:(cnv_[a-z2-7]{10})$/;
/** Longer than a page's: a hidden tab's timers may run once a minute. */
const REPORT_LEASE = 150000, REPORTS_MAX = 32;
/** Workers of canvas pages have a table of their own: a page that was left stays until its lease ends or a newer one takes its place. */
const REPORT_WORKERS_MAX = 32, WORKERS_MAX = 64;
interface Worker { client_id: string; kind: 'app' | 'desktop'; window: 'main' | 'tray'; token: string; expires: number; /** The canvas project it reports on. */ project: string | null }
/** A report request has no `client_id` until a page claims it. */
interface Request { request_id: string; client_id: string; action: ClientAction | ReportAction; status: 'pending' | 'claimed' | 'complete' | 'failed'; deadline: number; result?: unknown; error?: string }

/** Bounded transient requests; workers acknowledge after applying an allowlisted action. */
export class ClientControl {
  private workers = new Map<string, Worker>();
  private requests = new Map<string, Request>();
  private acknowledged = new Map<string, () => void>();
  constructor(private now = Date.now) {}
  private prune() {
    const now = this.now();
    for (const [id, worker] of this.workers) if (worker.expires < now) this.workers.delete(id);
    for (const [id, request] of this.requests) {
      if (request.deadline + 60000 < now) this.requests.delete(id);
      else if (request.deadline < now && ['pending', 'claimed'].includes(request.status)) { request.status = 'failed'; request.error = 'client_timeout'; }
    }
  }
  enroll(kind: Worker['kind'], window: Worker['window'], features: string[] = []) {
    this.prune();
    const client_id = randomUUID(), token = randomBytes(32).toString('hex');
    const project = window === 'main' ? features.map(f => REPORT_FEATURE.exec(f)?.[1]).find(Boolean) ?? null : null;
    const same = [...this.workers.values()].filter(w => !w.project === !project);
    if (project) { if (same.length >= REPORT_WORKERS_MAX) this.workers.delete(same.reduce((a, b) => b.expires < a.expires ? b : a).client_id); }
    else if (same.length >= WORKERS_MAX) throw new CoreError('conflict', 'Too many client control workers');
    this.workers.set(client_id, {client_id, kind, window, token, project, expires: this.now() + (project ? REPORT_LEASE : 60000)});
    return {client_id, worker_token: token};
  }
  private authorize(client_id: string, token: string) {
    this.prune();
    const worker = this.workers.get(client_id);
    if (!worker || token.length !== worker.token.length || !timingSafeEqual(Buffer.from(token), Buffer.from(worker.token))) throw new CoreError('not_allowed', 'Client control credential rejected');
    worker.expires = this.now() + (worker.project ? REPORT_LEASE : 60000);
    return worker;
  }
  targets() {
    this.prune();
    return [...this.workers.values()].filter(w => !w.project).map(({token: _, expires: __, project: ___, ...worker}) => worker);
  }
  private busy(client_id: string) { return [...this.requests.values()].some(r => r.client_id === client_id && ['pending', 'claimed'].includes(r.status)); }
  /** The pages that show a project's canvas, as far as is known: one that was closed stays until its lease ends. */
  reportPages(project: string): string[] {
    this.prune();
    return [...this.workers.values()].filter(w => w.project === project).map(w => w.client_id);
  }
  private reports(project: string, status: Request['status']) { return [...this.requests.values()].filter(r => r.status === status && r.action.type === 'canvas.report' && r.action.project === project); }
  /** Leaves a report request for the first page on that canvas to claim it, so a page that is gone holds nothing up. `done`
   *  is called when the page acknowledges; the caller keeps the deadline and calls `forget`. */
  requestReport(action: Omit<ReportAction, 'timeout_ms'>, timeoutMs: number, done: () => void): string {
    this.prune();
    if (this.reports(action.project, 'pending').length >= REPORTS_MAX) throw new CoreError('conflict', 'Too many reports are waiting', 'Try again when some have finished.');
    const request_id = randomUUID();
    this.requests.set(request_id, {request_id, client_id: '', action: {...action, timeout_ms: timeoutMs}, status: 'pending', deadline: this.now() + timeoutMs});
    this.acknowledged.set(request_id, done);
    return request_id;
  }
  /** No page has claimed this report request, and none is busy with another one of its project. */
  unclaimed(id: string): boolean {
    const request = this.requests.get(id);
    return request?.status === 'pending' && request.action.type === 'canvas.report' && !this.reports(request.action.project, 'claimed').length;
  }
  /** Drops a project's pages that were last heard from before `since`. One that is there after all enrolls again. */
  dropSilent(project: string, since: number) { for (const [id, w] of this.workers) if (w.project === project && w.expires - REPORT_LEASE <= since) this.workers.delete(id); }
  forget(id: string) { this.requests.delete(id); this.acknowledged.delete(id); }
  /** Refuses anyone but the page that claimed this report request. */
  authorizeReport(id: string, token: string) {
    const request = this.get(id); this.authorize(request.client_id, token);
    if (request.action.type !== 'canvas.report' || request.status !== 'claimed') throw new CoreError('conflict', 'Client request is not awaiting a report');
  }
  request(client_id: string, action: ClientAction) {
    this.prune();
    const worker = this.workers.get(client_id);
    if (!worker || worker.project) throw new CoreError('not_found', 'Client is unavailable', 'Use client.control.targets to choose a connected client.');
    if (worker.window === 'tray' && action.type === 'navigate') throw new CoreError('not_allowed', 'Navigation requires a main page target', 'Select a main target to preserve unsaved-form confirmation; use pacer open to launch a screen.');
    const parsed = clientAction.safeParse(action);
    if (!parsed.success) throw new CoreError('invalid_input', 'Unsupported client action');
    if (worker.kind !== 'desktop' && ['window', 'tray', 'quit', 'launch-at-login'].includes(action.type)) throw new CoreError('not_allowed', 'A native desktop client is required');
    if (this.requests.size >= 256 || this.busy(client_id)) throw new CoreError('conflict', 'Client has an outstanding action');
    const request: Request = {request_id: randomUUID(), client_id, action: parsed.data, status: 'pending', deadline: this.now() + 30000};
    this.requests.set(request.request_id, request); return {...request};
  }
  claim(client_id: string, token: string) {
    this.authorize(client_id, token);
    const request = this.nextPending(client_id);
    if (!request) return null;
    if (request.action.type === 'canvas.report') { request.client_id = client_id; request.action = {...request.action, timeout_ms: Math.max(1, request.deadline - this.now())}; }
    request.status = 'claimed'; return {...request};
  }
  complete(id: string, token: string, result?: unknown, error?: string) {
    const request = this.get(id); this.authorize(request.client_id, token);
    if (request.status !== 'claimed') throw new CoreError('conflict', 'Client request is not awaiting acknowledgment');
    request.status = error ? 'failed' : 'complete';
    if (error) request.error = error; else request.result = result;
    this.acknowledged.get(id)?.();
    return {...request};
  }
  private get(id: string) {
    this.prune(); const request = this.requests.get(id);
    if (!request) throw new CoreError('not_found', 'Client action expired or does not exist');
    return request;
  }
  result(id: string) { return {...this.get(id)}; }
  /** The request a claim would hand out, without claiming it. */
  nextPending(client_id: string) {
    this.prune();
    const project = this.workers.get(client_id)?.project;
    return [...this.requests.values()].find(r => r.status === 'pending' && (r.action.type === 'canvas.report' ? r.action.project === project : r.client_id === client_id));
  }
  /** The stored request, or undefined; unlike `result` a missing id is not an error. */
  stored(id: string) { this.prune(); return this.requests.get(id); }
}
const brokers = new Map<string, ClientControl>();
export function clientControl(home: string): ClientControl {
  let broker = brokers.get(home);
  if (!broker) { broker = new ClientControl(); brokers.set(home, broker); }
  return broker;
}

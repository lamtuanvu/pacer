/** Loopback HTTP client for live scripts (trimmed copy of the service's HttpClient: hello, snapshot, call, subscribe, close; no src/ import). */
import type { ApiErrorCode, ApiEvent } from "@pacer/view-model/wire/api";

export type { ApiEvent };

export class ApiError extends Error {
  constructor(public code: ApiErrorCode, message: string, public hint?: string) {
    super(message);
    this.name = "ApiError";
  }
}

/** Operations that wait for a board to render, or run plugins, take longer than the usual timeout. */
const RENDER_OPS = new Set(["canvas.board.report", "canvas.board.screenshot", "canvas.board.set"]), RENDER_TIMEOUT_MS = 30_000, CHECK_RUN_TIMEOUT_MS = 180_000;
const PLUGIN_RUN_OPS: readonly string[] = ["plugin.tool.call", "plugin.command.run"], PLUGIN_RUN_TIMEOUT_MS = 75_000;
const atLeastMs = (op: string) => op === "canvas.check.run" ? CHECK_RUN_TIMEOUT_MS : RENDER_OPS.has(op) ? RENDER_TIMEOUT_MS : PLUGIN_RUN_OPS.includes(op) ? PLUGIN_RUN_TIMEOUT_MS : 0;

type ApiErrorBody = { error: { code: ApiErrorCode; message: string; hint?: string } };

export class HttpClient {
  readonly kind = "http";
  private readonly controller = new AbortController();
  private readonly subscriptions = new Set<() => void>();

  constructor(
    private readonly base: string,
    private readonly token: string,
    private readonly o: { retryMs?: number; timeoutMs?: number; protocol?: 2 | 3 } = {},
  ) {
    const url = new URL(base);
    if (!/^http:\/\/127\.0\.0\.1:[0-9]+\/?$/.test(base) ||
        url.protocol !== "http:" || url.hostname !== "127.0.0.1" ||
        url.username || url.password || url.pathname !== "/" || url.search || url.hash) {
      throw new Error("pacer API base must be http://127.0.0.1:<port> without credentials");
    }
  }

  private async request<T>(path: string, params?: unknown, atLeast = 0): Promise<T> {
    const response = await fetch(`${this.base}${path}`, {
      signal: AbortSignal.any([this.controller.signal, AbortSignal.timeout(Math.max(this.o.timeoutMs ?? 15000, atLeast))]),
      method: params === undefined ? "GET" : "POST",
      headers: { authorization: `Bearer ${this.token}`, "content-type": "application/json" },
      ...(params === undefined ? {} : { body: JSON.stringify(params) }),
    });
    if (!response.ok) {
      // 401 and other pre-routing failures have plain-text bodies.
      const text = await response.text();
      let error: ApiErrorBody["error"] | undefined;
      try { error = (JSON.parse(text) as ApiErrorBody).error; } catch { /* not a v2 error body */ }
      if (error) throw new ApiError(error.code, error.message, error.hint);
      throw new ApiError(response.status === 401 || response.status === 403 ? "not_allowed" : "internal", `pacer serve: HTTP ${response.status} ${text.trim()}`.trim());
    }
    return await response.json() as T;
  }

  hello(): Promise<unknown> { return this.request(`/v${this.o.protocol ?? 2}/hello`); }
  snapshot(): Promise<{ protocol: string; seq: number; snapshot: unknown }> {
    return this.request(`/v${this.o.protocol ?? 2}/snapshot`);
  }
  async call<T = unknown>(op: string, params?: unknown): Promise<T> {
    const body = await this.request<{ result: T }>(`/v${this.o.protocol ?? 2}/ops/${encodeURIComponent(op)}`, params ?? {}, atLeastMs(op));
    return body.result;
  }

  subscribe(since: number, onEvent: (e: ApiEvent) => void): () => void {
    let last = since;
    let stopped = false;
    let controller: AbortController | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const stop = () => {
      stopped = true;
      controller?.abort();
      clearTimeout(timer);
      this.subscriptions.delete(stop);
    };
    this.subscriptions.add(stop);
    const connect = async () => {
      controller = new AbortController();
      let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
      try {
        const response = await fetch(`${this.base}/v${this.o.protocol ?? 2}/events?since=${last}`, {
          headers: { authorization: `Bearer ${this.token}`, "Last-Event-ID": String(last) },
          signal: controller.signal,
        });
        if (!response.ok || !response.body) throw new Error("event stream unavailable");
        reader = response.body.getReader();
        const decoder = new TextDecoder();
        let buffer = "";
        while (!stopped) {
          const { value, done } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          let boundary: RegExpExecArray | null;
          while (!stopped && (boundary = /\r?\n\r?\n/.exec(buffer))) {
            const frame = buffer.slice(0, boundary.index);
            buffer = buffer.slice(boundary.index + boundary[0].length);
            let id: string | undefined;
            let type: string | undefined;
            const data: string[] = [];
            for (const line of frame.split(/\r?\n/)) {
              if (line.startsWith(":")) continue;
              const colon = line.indexOf(":");
              const field = colon < 0 ? line : line.slice(0, colon);
              const value = colon < 0 ? "" : line.slice(colon + 1).replace(/^ /, "");
              if (field === "id") id = value;
              if (field === "event") type = value;
              if (field === "data") data.push(value);
            }
            const seq = Number(id);
            if (id === undefined || !Number.isSafeInteger(seq) || seq < 0 || !type || !data.length) continue;
            const parsed: unknown = JSON.parse(data.join("\n"));
            last = seq;
            onEvent({ seq, at: Date.now() / 1000, type: type as ApiEvent["type"], data: parsed });
          }
        }
      } catch { /* Reconnect from the last delivered event after transport errors. */ }
      finally {
        await reader?.cancel().catch(() => {});
        if (!stopped) timer = setTimeout(() => { void connect(); }, this.o.retryMs ?? 1000);
      }
    };
    void connect();
    return stop;
  }

  close(): void {
    this.controller.abort();
    for (const stop of this.subscriptions) stop();
  }
}

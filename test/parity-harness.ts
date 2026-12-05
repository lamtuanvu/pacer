import { childEnv, pinnedEnv } from "./child-env";
/** Migration preparation only: equal forwarded responses do not prove native parity. */
import { cpSync, lstatSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";

export interface Step { op: string; params?: unknown; expect?: "ok" | "error" }
export interface ParityOptions {
  fixture: string;
  reference: string[];
  candidate: string[];
  steps: Step[];
  native?: string[];
  candidateEnv?: Record<string, string>;
  referenceEnv?: Record<string, string>;
  timeoutMs?: number;
  /** Optional exact stderr readiness line before the unchanged request deadline. */
  startup?: { readyLine: string; timeoutMs: number };
}
// Deliberately retain IDs, timestamps, errors and paths. Future ports must supply
// explicit relational mappings if generated values differ; erasing fields hides bugs.
export function defaultNormalize(value: unknown): unknown { return value; }

type Reply = { jsonrpc: "2.0"; id: number; result?: unknown; error?: unknown };
class Session {
  private child;
  private reader: ReadableStreamDefaultReader<Uint8Array>;
  private buffer = "";
  private decoder = new TextDecoder();
  private nextId = 0;
  private stderr = "";
  private stderrDone: Promise<void>;
  private startupReady?: Promise<void>;
  constructor(command: string[], home: string, readyLine?: string, extraEnv: Record<string, string> = {}) {
    // Do not inherit provider tokens, host sockets, or the user's native homes.
    this.child = Bun.spawn(command, {
      env: pinnedEnv({ ...childEnv(home), PACER_HOME: home, PATH: process.env.PATH ?? "/usr/bin:/bin", TZ: "Asia/Ho_Chi_Minh", LANG: "C", PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", ...extraEnv }),
      stdin: "pipe", stdout: "pipe", stderr: "pipe",
    });
    this.reader = this.child.stdout.getReader();
    const child = this.child;
    let signalReady = () => {};
    if (readyLine !== undefined) this.startupReady = new Promise<void>(resolve => { signalReady = resolve; });
    this.stderrDone = (async () => {
      const decoder = new TextDecoder();
      let pending = "", overlong = false;
      for await (const chunk of child.stderr) {
        const text = decoder.decode(chunk, { stream: true });
        this.stderr = (this.stderr + text).slice(-8192);
        pending += text;
        let end: number;
        while ((end = pending.indexOf("\n")) !== -1) {
          const line = pending.slice(0, end);
          if (!overlong && line === readyLine) signalReady();
          pending = pending.slice(end + 1);
          overlong = false;
        }
        // A long diagnostic cannot grow memory or masquerade as a marker suffix.
        if (pending.length > 8192) { pending = ""; overlong = true; }
      }
    })();
  }
  nativeEvidenceIds(op: string): number[] {
    return this.stderr.split("\n").flatMap(line => {
      const marker = /^native (\S+) (\d+)$/.exec(line);
      return marker?.[1] === op ? [Number(marker[2])] : [];
    });
  }
  async ready(startup: NonNullable<ParityOptions["startup"]>) {
    await within(startup.timeoutMs, "stdio startup timed out", async () => {
      if (!this.startupReady) throw Error("missing stdio startup contract");
      await Promise.race([
        this.startupReady,
        this.stderrDone.then(() => { throw Error("stdio closed before startup readiness"); }),
      ]);
    }).catch(error => { throw Error(`${error.message}; stderr: ${this.stderr || "(empty)"}`); });
  }
  async request(step: Step, timeoutMs: number): Promise<Reply> {
    const id = ++this.nextId;
    return within(timeoutMs, `${step.op} timed out`, async () => {
      await this.child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method: step.op, params: step.params ?? {} }) + "\n");
      await this.child.stdin.flush();
      return this.reply(id);
    }).catch(error => { throw Error(`${error.message}; exit: ${this.child.exitCode}; stderr: ${this.stderr || "(empty)"}`); });
  }
  private async line(): Promise<string> {
    while (!this.buffer.includes("\n")) {
      const chunk = await this.reader.read();
      if (chunk.done) throw Error("stdio closed before response");
      this.buffer += this.decoder.decode(chunk.value, { stream: true });
      if (this.buffer.length > 1024 * 1024) throw Error("stdio response exceeds limit");
    }
    const end = this.buffer.indexOf("\n");
    const line = this.buffer.slice(0, end); this.buffer = this.buffer.slice(end + 1);
    return line;
  }
  private async reply(id: number): Promise<Reply> {
    const line = await this.line();
    let value: any;
    try { value = JSON.parse(line); } catch { throw Error("malformed JSON-RPC response"); }
    if (!value || value.jsonrpc !== "2.0" || value.id !== id ||
        Object.hasOwn(value, "result") === Object.hasOwn(value, "error")) throw Error("malformed JSON-RPC response or unexpected id");
    return value;
  }
  async finish(timeoutMs: number) {
    await within(timeoutMs, "stdio shutdown timed out", async () => {
      await this.child.stdin.end();
      const code = await this.child.exited;
      if (code !== 0) throw Error(`stdio exited with status ${code}`);
      while (true) {
        const chunk = await this.reader.read();
        if (chunk.done) break;
        this.buffer += this.decoder.decode(chunk.value, { stream: true });
        if (this.buffer.length > 1024 * 1024) throw Error("stdio response exceeds limit");
      }
      if (this.buffer.trim()) throw Error("unexpected trailing stdio output");
    });
  }
  async close() {
    if (this.child.exitCode === null) this.child.kill("SIGKILL");
    await within(1000, "stdio cleanup timed out", async () => {
      await this.reader.cancel();
      await this.child.exited;
      await this.stderrDone;
    });
  }
}

async function within<T>(timeoutMs: number, message: string, action: () => Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      Promise.resolve().then(action),
      new Promise<never>((_, reject) => { timer = setTimeout(() => reject(Error(message)), timeoutMs); }),
    ]);
  } finally { clearTimeout(timer); }
}

function validateFixture(path: string): void {
  const stat = lstatSync(path);
  if (stat.isSymbolicLink()) throw Error("fixture symlinks are not supported: copied homes must be independent");
  if (stat.isDirectory()) for (const name of readdirSync(path)) validateFixture(join(path, name));
  else if (!stat.isFile()) throw Error("unsupported fixture entry");
}

function tree(root: string, relative = ""): Record<string, unknown> {
  const entries: Record<string, unknown> = {};
  for (const name of readdirSync(join(root, relative)).sort()) {
    const path = join(relative, name), absolute = join(root, path), stat = lstatSync(absolute);
    // Bun writes process-local caches in different locations across platforms.
    // Neither cache is pacer state; keep comparing any siblings and other home files.
    if (path === "Library/Caches/bun" || path === ".bun/install/cache") continue;
    // Native plugin-host sockets and lease files under PACER_HOME/run are not migration state.
    if (path === "run" || path.startsWith("run/")) continue;
    if (stat.isSymbolicLink()) entries[path] = { link: readlinkSync(absolute) };
    else if (stat.isDirectory()) { const children = tree(root, path); if (Object.keys(children).length || !["Library", "Library/Caches", ".bun", ".bun/install"].includes(path)) { entries[path] = { directory: true, mode: stat.mode & 0o777 }; Object.assign(entries, children); } }
    else if (stat.isFile()) {
      const bytes = readFileSync(absolute);
      const content = name.endsWith(".json") ? JSON.parse(bytes.toString()) : name.endsWith(".jsonl") ? bytes.toString().split("\n").filter(Boolean).map(line => JSON.parse(line)) : bytes.toString("base64");
      entries[path] = { mode: stat.mode & 0o777, content };
    } else throw Error(`unsupported fixture entry ${path}`);
  }
  return entries;
}
function compare(kind: string, reference: unknown, candidate: unknown) {
  if (!isDeepStrictEqual(reference, candidate)) throw Error(`${kind} mismatch\n- reference ${JSON.stringify(reference)}\n+ candidate ${JSON.stringify(candidate)}`);
}
export async function parity(options: ParityOptions): Promise<void> {

  if (options.timeoutMs !== undefined && (!Number.isFinite(options.timeoutMs) || options.timeoutMs <= 0)) throw Error("timeoutMs must be positive and finite");
  if (options.startup && (!options.startup.readyLine || options.startup.readyLine.includes("\n") || options.startup.readyLine.length > 8192 || !Number.isFinite(options.startup.timeoutMs) || options.startup.timeoutMs <= 0)) throw Error("invalid startup readiness contract");
  const nativeCalls = new Map<string, number>();
  const nativeRequests: { op: string; id: number }[] = [];
  for (const op of options.native ?? []) {
    const count = options.steps.filter(step => step.op === op).length;
    if (!count) throw Error(`native requirement ${op} has no operation step`);
    nativeCalls.set(op, count);
  }
  validateFixture(options.fixture);
  const temporary = mkdtempSync(join(tmpdir(), "pacer-parity-"));
  const homes = [join(temporary, "ts"), join(temporary, "rs")];
  const sessions: Session[] = [];
  try {
    for (const home of homes) cpSync(options.fixture, home, { recursive: true, errorOnExist: true });
    sessions.push(new Session(options.reference, homes[0]!, options.startup?.readyLine, options.referenceEnv));
    sessions.push(new Session(options.candidate, homes[1]!, options.startup?.readyLine, options.candidateEnv));
    if (options.startup) await Promise.all(sessions.map(session => session.ready(options.startup!)));
    for (const step of [{ op: "hello", params: { protocol: 3 } }, ...options.steps]) {
      const replies = await Promise.all(sessions.map(session => session.request(step, options.timeoutMs ?? 5000)));
      for (const reply of replies) {
        if (step.op === "hello" && (Object.hasOwn(reply, "error") || !reply.result ||
            typeof reply.result !== "object" || (reply.result as { protocol?: unknown }).protocol !== "3.0.0")) {
          throw Error("hello: expected protocol 3.0.0 success");
        }
        if (step.expect === "ok" && Object.hasOwn(reply, "error")) throw Error(`${step.op}: expected success`);
        if (step.expect === "error" && !Object.hasOwn(reply, "error")) throw Error(`${step.op}: expected error`);
      }
      compare("response", replies[0], replies[1]);
      if (nativeCalls.has(step.op)) nativeRequests.push({ op: step.op, id: replies[1]!.id });
    }
    if (nativeCalls.size) {
      const evidence = await sessions[1]!.request({ op: "_debug.native" }, options.timeoutMs ?? 5000);
      if (!Array.isArray(evidence.result) || [...nativeCalls.keys()].some(op => !(evidence.result as unknown[]).includes(op)))
        throw Error(`native execution evidence unavailable for ${[...nativeCalls.keys()].join(", ")}; migration parity is UNVERIFIED`);
    }
    await Promise.all(sessions.map(session => session.finish(options.timeoutMs ?? 5000)));
    for (const op of nativeCalls.keys()) {
      const requiredIds = nativeRequests.filter(request => request.op === op).map(request => request.id);
      const evidenceIds = sessions[1]!.nativeEvidenceIds(op);
      const invalidId = evidenceIds.find(id => !requiredIds.includes(id)) ??
        requiredIds.find(id => evidenceIds.filter(markerId => markerId === id).length !== 1);
      if (invalidId !== undefined)
        throw Error(`native execution evidence unavailable for ${op} request ${invalidId}; migration parity is UNVERIFIED`);
    }
    compare("filesystem", tree(homes[0]!), tree(homes[1]!));
  } finally {
    try { await Promise.all(sessions.map(session => session.close())); }
    finally { rmSync(temporary, { recursive: true, force: true }); }
  }
}

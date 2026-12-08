import { createHmac } from "node:crypto";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { AccountCfg } from "../config/accounts";
import type { HostCfg } from "../config/hosts";
import { defaultAccountFolder, recordedDefaultFolder } from "../exec/account-folder";
import { orcaAccountHome } from "../orca/accounts";
import type { Ctx, UsageReading, UsageWindow } from "../types";
import { readLedger, type LedgerAgent, type LedgerOwner, type LedgerWindow } from "./ledger";

/**
 * An opaque file name for an owner. The inputs are identifiers (an account id, a folder path),
 * not secrets; the keyed digest only keeps them out of file names and listings.
 */
const ownerId = (parts: unknown[]): string => createHmac("sha256", "pacer-usage-ledger-owner").update(JSON.stringify(parts)).digest("hex").slice(0, 32);
const expand = (ctx: Pick<Ctx, "home">, path: string): string => resolve(path.replace(/^~(?=\/|$)/, ctx.home));

/**
 * The login signed in to a Claude Code config folder. Claude Code records who is signed in
 * in `.claude.json`: inside the folder when `CLAUDE_CONFIG_DIR` names it (`named`), beside
 * the home default folder when the variable is unset. Only the two id fields are read; no
 * token, email or name. The owner id is an opaque hash of them.
 */
export function claudeLoginOwner(ctx: Pick<Ctx, "home">, folder: string, named = false): LedgerOwner | null {
  const dir = expand(ctx, folder);
  const file = !named && dir === resolve(ctx.home, ".claude") ? join(ctx.home, ".claude.json") : join(dir, ".claude.json");
  let text: string;
  try { text = readFileSync(file, "utf8"); } catch { return null; }
  const ids = recordedLoginIds(text);
  return ids ? { kind: "login", id: ownerId(["claude", ...ids]) } : null;
}

/**
 * The account id and organisation id Claude Code recorded for the signed-in login. The file
 * can be hundreds of KB, is read on every status line, and holds things pacer has no business
 * loading, so it is not parsed: only the login object's two id strings are picked out of the text.
 */
function recordedLoginIds(text: string): [string, string] | null {
  // One pass over the text: find the top-level "oauthAccount" member (the last one, as a JSON
  // parser would keep) and where its object ends. Braces and keys inside strings or nested
  // objects are not the login.
  let depth = 0, open = -1, end = -1, pending = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"') {
      const start = i;
      for (i++; i < text.length && text[i] !== '"'; i++) if (text[i] === "\\") i++;
      pending = depth === 1 && i - start === 13 && text.startsWith("oauthAccount", start + 1) && /^\s*:/.test(text.slice(i + 1, i + 257));
      continue;
    }
    if (c === "{" || c === "[") {
      if (pending && depth === 1) { open = c === "{" ? i : -1; end = -1; }
      depth++; pending = false;
    } else if (c === "}" || c === "]") {
      depth--;
      if (c === "}" && depth === 1 && open >= 0 && end < 0) end = i;
    } else if (c !== ":" && c !== " " && c !== "\n" && c !== "\r" && c !== "\t") {
      // A later top-level login that is not an object (null after a sign-out) replaces an earlier one.
      if (pending) { open = -1; end = -1; }
      pending = false;
    }
  }
  if (open < 0 || end < 0) return null;
  const body = text.slice(open, end + 1);
  const pick = (name: string) => new RegExp(`"${name}"\\s*:\\s*"([^"\\\\]{1,200})"`).exec(body)?.[1];
  const account = pick("accountUuid"), organization = pick("organizationUuid");
  return account && organization ? [account, organization] : null;
}

/**
 * Who owns a reading produced in a Claude Code config folder: the signed-in login, or the
 * folder itself when Claude Code recorded no login there (a token-only setup). A folder
 * owner is never shared, so a reading still cannot reach an account in another folder.
 */
export function claudeOwner(ctx: Pick<Ctx, "home">, folder: string, named = false): LedgerOwner {
  return claudeLoginOwner(ctx, folder, named) ?? { kind: "folder", id: ownerId(["claude-folder", expand(ctx, folder)]) };
}

/** Environment variables that make Claude Code use a login other than the one its folder records. */
const TOKEN_OVERRIDES = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_AUTH_TOKEN"];

/**
 * The owner of the Claude Code session this process runs inside. A session started with a
 * token in its environment is signed in as whoever that token belongs to, which the folder
 * does not say, so it owns its reading alone and no account shares it.
 */
export function claudeSessionOwner(ctx: Pick<Ctx, "home" | "env">): LedgerOwner {
  const named = ctx.env.CLAUDE_CONFIG_DIR;
  const folder = named ? resolve(named) : resolve(ctx.home, ".claude");
  if (TOKEN_OVERRIDES.some(key => ctx.env[key])) return { kind: "folder", id: ownerId(["claude-token-session", folder]) };
  return claudeOwner(ctx, folder, !!named);
}

/** The folder a Claude or Codex account's own program uses on this machine. */
export function localAccountFolder(ctx: Ctx, account: AccountCfg): string | null {
  if (account.kind !== "claude" && account.kind !== "codex") return null;
  if (account.source === "default") return resolve(defaultAccountFolder(ctx, account.kind));
  // Config folders are resolved without inspecting any credentials.
  if (account.source === "orca") return orcaAccountHome(ctx, account.kind, account.orcaAccount ?? "");
  return account.home ? expand(ctx, account.home) : null;
}

/** The account's Codex folder on a host as configured there; Codex's own default when none is declared. */
export const remoteCodexFolder = (host: HostCfg, account: AccountCfg): string => host.accounts[account.name]?.home ?? "~/.codex";

/**
 * The owner of a Claude account's readings. pacer names the folder to Claude Code for every
 * account except the default one on its home default folder, and Claude Code then reads the
 * login recorded inside the folder; the account's owner is resolved the same way.
 */
export function claudeAccountOwner(ctx: Ctx, account: AccountCfg): LedgerOwner | null {
  const folder = localAccountFolder(ctx, account);
  if (!folder) return null;
  const named = account.source !== "default" || recordedDefaultFolder(ctx, "claude") !== null;
  return claudeOwner(ctx, folder, named);
}

export const codexFolderOwner = (host: string | null, folder: string): LedgerOwner =>
  ({ kind: "folder", id: ownerId(["codex", host ?? "local", folder]) });

const plain = ({ capturedAt: _own, ...window }: LedgerWindow): UsageWindow => window;

export interface AccountOwner { agent: LedgerAgent; owner: LedgerOwner; host: string | null }

/**
 * Every ledger file an account reads. A Claude account has the owner of its folder (none when
 * the folder cannot be found); a Codex account has its local folder and one per configured host;
 * a plan-command or metered endpoint has itself. Reactive and unmetered accounts have none.
 */
export function accountOwners(ctx: Ctx, account: AccountCfg, hosts: Record<string, HostCfg> = {}): AccountOwner[] {
  if (account.kind === "claude") {
    if (account.usage !== "quota") return [];
    const owner = claudeAccountOwner(ctx, account);
    return owner ? [{ agent: "claude", owner, host: null }] : [];
  }
  if (account.kind === "codex") {
    if (account.usage !== "quota") return [];
    const owners: AccountOwner[] = [];
    const folder = localAccountFolder(ctx, account);
    if (folder) owners.push({ agent: "codex", owner: codexFolderOwner(null, folder), host: null });
    for (const host of Object.values(hosts).sort((a, b) => a.alias.localeCompare(b.alias))) {
      owners.push({ agent: "codex", owner: codexFolderOwner(host.alias, remoteCodexFolder(host, account)), host: host.alias });
    }
    return owners;
  }
  // A metered figure is a share of the account's cap, so a reading belongs to the cap it was
  // measured against: changing the cap starts a new file instead of showing the old share.
  if (account.kind === "endpoint" && (account.usage === "metered" || account.usage === "quota"))
    return [{ agent: "endpoint", owner: { kind: "account", id: ownerId(["endpoint", account.name,
      ...(account.usage === "metered" ? [account.weeklyUsd, account.weeklyTokens] : [])]) }, host: null }];
  return [];
}

/**
 * The account's reading, straight from the ledger: the newest capture among its owner files.
 * Nothing is merged, aged or cached here; freshness is the caller's rule over `capturedAt`.
 */
export function readAccountLedger(ctx: Ctx, account: AccountCfg, hosts: Record<string, HostCfg> = {}): UsageReading {
  if (account.usage === "reactive" || account.usage === "unmetered") return { windows: [], capturedAt: null, stale: false, source: account.usage };
  const owners = accountOwners(ctx, account, hosts);
  let newest: (UsageReading & { capturedAt: number }) | null = null;
  for (const { agent, owner, host } of owners) {
    const reading = readLedger(ctx, agent, owner.id);
    if (!reading || reading.capturedAt > ctx.now || newest && reading.capturedAt <= newest.capturedAt) continue;
    // Windows the newest capture reported are the reading; ones carried from an earlier capture
    // follow as readings of their own, each with the time it was observed.
    const current = reading.windows.filter(w => w.capturedAt === undefined).map(plain);
    const earlier = new Map<number, UsageWindow[]>();
    for (const w of reading.windows) if (w.capturedAt !== undefined) earlier.set(w.capturedAt, [...(earlier.get(w.capturedAt) ?? []), plain(w)]);
    const alternatives = [...earlier].sort(([a], [b]) => b - a).map(([capturedAt, windows]): UsageReading =>
      ({ windows, capturedAt, stale: false, source: reading.source, ...(host ? { remoteHost: host } : {}) }));
    newest = { windows: current, capturedAt: reading.capturedAt, stale: false, source: reading.source,
      ...(alternatives.length ? { alternatives } : {}),
      ...(reading.spendUsd != null ? { spendUsd: reading.spendUsd } : {}), ...(host ? { remoteHost: host } : {}) };
  }
  return newest ?? { windows: [], capturedAt: null, stale: false };
}

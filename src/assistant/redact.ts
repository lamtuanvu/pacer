import { homedir } from "node:os";

/** pacer's own identifiers and commit SHAs survive redaction so the assistant can still quote them. */
const ALLOW = [/^t-\d{8}-\d{6}-[0-9a-f]{4}$/, /^[0-9a-f]{40}$/, /^[0-9a-f]{64}$/, /^(?:task|att|req|run|conv|turn|work)[-_][A-Za-z0-9_-]{4,}$/, /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/];
const allowed = (token: string): boolean => ALLOW.some(re => re.test(token));
const REDACTED = "[redacted]";

const KEY_PREFIX = /\b(?:sk-[A-Za-z0-9_-]{16,}|sk_(?:live|test)_[A-Za-z0-9]{16,}|pk_(?:live|test)_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|(?:AKIA|ASIA)[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|glpat-[A-Za-z0-9_-]{16,}|npm_[A-Za-z0-9]{30,})\b/g;
const BEARER = /\bBearer\s+[A-Za-z0-9._~+/=-]{8,}/gi;
const AUTH_HEADER = /\bauthorization\s*[:=]\s*[^\r\n]*/gi;
const JWT = /\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}\b/g;
const PEM = /-----BEGIN [A-Z0-9 ]*(?:PRIVATE KEY|CERTIFICATE|PUBLIC KEY)-----[\s\S]*?(?:-----END [A-Z0-9 ]*-----|$)/g;
const ASSIGNMENT = /((?:api[_-]?key|access[_-]?token|secret|password|passwd|token)["']?\s*[=:]\s*["']?)[^\s"',;]{4,}/gi;
const LONG_TOKEN = /[A-Za-z0-9_+/=-]{32,}/g;

/** Shannon entropy per character; filters long but ordinary words and paths. */
function entropy(text: string): number {
  const counts = new Map<string, number>();
  for (const ch of text) counts.set(ch, (counts.get(ch) ?? 0) + 1);
  let h = 0;
  for (const n of counts.values()) { const p = n / text.length; h -= p * Math.log2(p); }
  return h;
}

export interface Redactor {
  text(value: string): string; json<T>(value: T): T;
  /** The exact strings it replaces (configured secrets and the home path): a stream holds back any text that may begin one. */
  literals?: readonly string[];
}

/** Replaces exact secret values, key-shaped strings, PEM blocks and the home path. Idempotent. */
export function createRedactor(secrets: readonly string[] = [], home: string = homedir()): Redactor {
  const exact = [...new Set(secrets.filter(s => s.length >= 4))].sort((a, b) => b.length - a.length);
  const text = (input: string): string => {
    let out = input;
    for (const secret of exact) out = out.split(secret).join(REDACTED);
    out = out.replace(PEM, REDACTED).replace(AUTH_HEADER, `Authorization: ${REDACTED}`).replace(BEARER, `Bearer ${REDACTED}`)
      .replace(JWT, REDACTED).replace(KEY_PREFIX, REDACTED).replace(ASSIGNMENT, `$1${REDACTED}`);
    out = out.replace(LONG_TOKEN, token => allowed(token) || /^[A-Za-z]+$/.test(token) || token.includes("/") && !/[0-9]/.test(token) || entropy(token) < 3.6 ? token : REDACTED);
    if (home.length > 1) out = out.split(home).join("~");
    return out;
  };
  const json = <T>(value: T): T => {
    if (typeof value === "string") return text(value) as T;
    if (Array.isArray(value)) return value.map(item => json(item)) as T;
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, json(v)])) as T;
    return value;
  };
  return { text, json, literals: [...exact, ...(home.length > 1 ? [home] : [])] };
}

/** Redacts text that arrives in pieces, as an answer streams: what it returns, joined, is the redacted whole. */
export interface StreamRedactor {
  /** Add the next piece; returns what may be shown now (possibly ""). */
  push(text: string): string;
  /** The turn's text is complete: returns the rest. */
  flush(): string;
}

/**
 * A secret can be cut across two deltas, so a piece is never redacted alone. The text received so far is redacted up to
 * a safe cut and only what that adds to what was shown goes out. The cut is the last whitespace (a key, token or path is
 * one word), moved back to hold:
 * - any tail that may still become one of the redactor's exact strings (a configured secret or the home path, which can
 *   contain spaces), so no part of one is ever shown;
 * - an open PEM block, from its BEGIN line until its END line;
 * - an Authorization header from its name until the end of its value's line, and `Bearer` until its token arrives.
 * Should a redaction still disagree with what was shown, nothing more is shown until it agrees again or the text ends;
 * the turn's final answer, redacted whole, stands either way.
 */
export function createStreamRedactor(redactor: Redactor): StreamRedactor {
  let raw = "", shown = "";
  const literals = (redactor.literals ?? []).filter(l => l.length > 1);
  const show = (upto: number): string => {
    const clean = redactor.text(raw.slice(0, upto));
    if (clean.length <= shown.length || !clean.startsWith(shown)) return "";
    const next = clean.slice(shown.length);
    shown = clean;
    return next;
  };
  /** Where the text that may still be redacted, from an earlier word on, starts. */
  const open = (): number => {
    let at = raw.length;
    for (const literal of literals) {
      // The earliest tail of the text that the literal begins with.
      for (let i = Math.max(0, raw.length - literal.length + 1); i < at; i++) {
        if (literal.startsWith(raw.slice(i))) { at = i; break; }
      }
    }
    const pem = raw.lastIndexOf("-----BEGIN");
    if (pem >= 0 && !/-----END [A-Z0-9 ]*-----/.test(raw.slice(pem))) at = Math.min(at, pem);
    // A header name that has, or may still get, a value on its line; the word in a sentence is not held.
    for (const m of raw.matchAll(/\bauthorization/gi)) {
      if (/^authorization(?:\s*|\s*[:=]\s*[^\r\n]*)$/i.test(raw.slice(m.index))) { at = Math.min(at, m.index); break; }
    }
    const bearer = /\bBearer\s*\S*$/i.exec(raw);
    if (bearer) at = Math.min(at, bearer.index);
    return at;
  };
  return {
    push(text) {
      raw += text;
      let cut = Math.min(Math.max(raw.lastIndexOf(" "), raw.lastIndexOf("\n"), raw.lastIndexOf("\t")) + 1, open());
      // A cut inside a whole exact string (one with a space in it) moves to its start.
      for (let moved = true; moved && cut > 0;) {
        moved = false;
        for (const literal of literals) {
          for (let j = raw.indexOf(literal); j >= 0 && j < cut; j = raw.indexOf(literal, j + 1)) {
            if (j + literal.length > cut) { cut = j; moved = true; break; }
          }
        }
      }
      return cut > 0 ? show(cut) : "";
    },
    flush: () => show(raw.length),
  };
}

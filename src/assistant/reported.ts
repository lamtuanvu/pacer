/**
 * Facts an agent CLI reports about itself: its context-window figure and its model list. Values from
 * a CLI are untrusted: numbers must be finite and sane, ids and names are clipped to one short line.
 */
export interface AssistantModel { id: string; name: string }
/** The last context figure of a conversation. `estimated` marks a host estimate; a CLI's own figure is false. */
export interface ContextFigure { used: number; max: number; estimated: boolean }

const MAX_TOKENS = 100_000_000;
const MAX_MODELS = 50;
const ID = /^[A-Za-z0-9][A-Za-z0-9._:/\-[\]]{0,99}$/;

/** A reported `used` of `max` tokens, or null when either is not a finite, non-negative, sane number. */
export function contextFigure(used: unknown, max: unknown): { used: number; max: number } | null {
  if (typeof used !== "number" || typeof max !== "number" || !Number.isFinite(used) || !Number.isFinite(max)) return null;
  const window = Math.round(max);
  if (used < 0 || window <= 0 || window > MAX_TOKENS) return null;
  return { used: Math.min(Math.round(used), window), max: window };
}

/** A stored figure read back; anything that does not validate reads as none. */
export function storedContext(text: string | null): ContextFigure | null {
  if (!text) return null;
  try {
    const v = JSON.parse(text) as { used?: unknown; max?: unknown; estimated?: unknown };
    const f = contextFigure(v.used, v.max);
    return f ? { ...f, estimated: v.estimated === true } : null;
  } catch { return null; }
}

/** Whether a model the user configured can be an argument's value as it is: one short word that is not a flag. */
export const isArgumentSafe = (id: string): boolean => id.length <= 100 && /^[^\s\p{C}-][^\s\p{C}]*$/u.test(id);

/** One model entry, or null when its id is not a plain identifier. The name is one line of at most 80 characters. */
export function cleanModel(id: unknown, name: unknown): AssistantModel | null {
  if (typeof id !== "string" || !ID.test(id)) return null;
  const line = typeof name === "string" ? Array.from(name.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]+/gu, " ").replace(/\s+/g, " ").trim()).slice(0, 80).join("").toWellFormed() : "";
  return { id, name: line || id };
}

/** A model list from entries of any shape: invalid ones and repeated ids are dropped, and the list is capped. */
export function cleanModels(entries: unknown, pick: (entry: Record<string, unknown>) => [unknown, unknown]): AssistantModel[] {
  if (!Array.isArray(entries)) return [];
  const out: AssistantModel[] = [], seen = new Set<string>();
  for (const entry of entries) {
    if (!entry || typeof entry !== "object") continue;
    const m = cleanModel(...pick(entry as Record<string, unknown>));
    if (!m || seen.has(m.id)) continue;
    seen.add(m.id); out.push(m);
    if (out.length >= MAX_MODELS) break;
  }
  return out;
}

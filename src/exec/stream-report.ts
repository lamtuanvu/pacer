/**
 * The report of a headless Claude Code attempt. Its stdout is stream-json (one JSON event per line), so the
 * report is the final `result` event's text, not the raw events. Plain lines before the first event (pacer's
 * own worktree and environment lines) are kept; anything that is not a stream-json run returns null.
 */
export function claudeStreamReport(stdout: string): string | null {
  const lines = stdout.split("\n");
  const lead: string[] = [];
  let result: string | null = null, events = false;
  for (const line of lines) {
    const t = line.trim();
    if (t.startsWith("{")) {
      let event: unknown;
      try { event = JSON.parse(t); } catch { if (!events) lead.push(line); continue; }
      if (!event || typeof event !== "object") continue;
      events = true;
      const e = event as { type?: unknown; result?: unknown };
      if (e.type === "result" && typeof e.result === "string") result = e.result;
    } else if (!events) lead.push(line);
  }
  if (!events || result === null) return null;
  return [lead.join("\n").trim(), result.trim()].filter(Boolean).join("\n\n");
}

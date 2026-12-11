/**
 * The report of a headless Claude Code attempt. Its stdout is stream-json (one JSON event per line), so the
 * report is the final `result` event's text, not the raw events. Plain lines before the first event (pacer's
 * own worktree and environment lines) are kept. A stream that ended before its `result` event (the agent was
 * stopped once it had reported, or it died) reports the agent's last text instead, or says that it ended
 * without one: the stored report never holds raw events. Anything that is not a stream-json run returns null.
 */
const STREAM_EVENTS = new Set(["system", "assistant", "user", "result", "stream_event"]);
export const NO_FINAL_RESULT = "The agent's session ended before it gave its final result.";

/** The text parts of an assistant event's message, joined; null when it has none (a tool call, say). */
function assistantText(event: { type?: unknown; message?: unknown }): string | null {
  if (event.type !== "assistant" || !event.message || typeof event.message !== "object") return null;
  const content = (event.message as { content?: unknown }).content;
  if (!Array.isArray(content)) return null;
  const text = content.flatMap(part => part && typeof part === "object" && (part as { type?: unknown }).type === "text" && typeof (part as { text?: unknown }).text === "string"
    ? [(part as { text: string }).text] : []).join("\n").trim();
  return text || null;
}

export function claudeStreamReport(agent: string, stdout: string): string | null {
  if (agent !== "claude-code") return null;
  const lines = stdout.split("\n");
  const lead: string[] = [];
  let result: string | null = null, last: string | null = null, events = false;
  for (const line of lines) {
    const t = line.trim();
    if (t.startsWith("{")) {
      let event: unknown;
      try { event = JSON.parse(t); } catch { if (!events) lead.push(line); continue; }
      const e = event as { type?: unknown; result?: unknown; message?: unknown } | null;
      // Preserve the runner's preamble up to its first recognized stream event.
      if (!e || typeof e !== "object" || typeof e.type !== "string" || !STREAM_EVENTS.has(e.type)) { if (!events) lead.push(line); continue; }
      events = true;
      if (e.type === "result" && typeof e.result === "string") result = e.result;
      last = assistantText(e) ?? last;
    } else if (!events) lead.push(line);
  }
  if (!events) return null;
  return [lead.join("\n").trim(), (result ?? last ?? NO_FINAL_RESULT).trim()].filter(Boolean).join("\n\n");
}

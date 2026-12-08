import type { TurnView } from "./types";

export type ToolCategory = "read" | "usage" | "route" | "activity" | "proposal" | "other";

interface JournalBase { id: string; turnId: string; seq: number; rev: number }
export type JournalItem =
  | (JournalBase & { kind: "question"; text: string })
  | (JournalBase & { kind: "tool"; name: string; category: ToolCategory; verb: string; target: string; state: "running" | "done" | "failed"; ms: number | null; output: string | null; truncated: boolean })
  | (JournalBase & { kind: "answer"; text: string; state: TurnView["state"] })
  | (JournalBase & { kind: "proposal"; cardId: string })
  | (JournalBase & { kind: "notice"; text: string });
export type ToolItem = Extract<JournalItem, { kind: "tool" }>;

/** The most tool output the app is sent for one call. */
export const APP_OUTPUT_CAP_BYTES = 2048;

/** Clip to the cap in bytes, never inside a UTF-8 character. */
export function clipForApp(content: string): { output: string; truncated: boolean } {
  const bytes = Buffer.from(content, "utf8");
  if (bytes.length <= APP_OUTPUT_CAP_BYTES) return { output: content, truncated: false };
  let end = APP_OUTPUT_CAP_BYTES;
  // Step back over continuation bytes (10xxxxxx) so the cut lands on a character start.
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end--;
  return { output: bytes.subarray(0, end).toString("utf8"), truncated: true };
}

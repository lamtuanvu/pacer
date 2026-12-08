import type { Readable } from "node:stream";

export const MAX_LINE_BYTES = 1024 * 1024;
/** How much of each end of a dropped line is kept, enough to find a JSON-RPC id. */
const DROPPED_END = 256;

/**
 * Split a child's stream into lines, dropping any line over 1 MiB so a plugin cannot grow the buffer. `dropped` gets
 * the first and last characters of such a line once it ends.
 */
export function readLines(stream: Readable, receive: (line: string) => void, log: (m: string) => void, isOver: () => boolean, dropped?: (head: string, tail: string) => void): void {
  let buffer = "", over: { head: string; tail: string } | undefined;
  const drop = () => { if (over) dropped?.(over.head, over.tail); over = undefined; };
  stream.setEncoding("utf8");
  stream.on("data", (chunk: string) => {
    if (isOver()) return;
    let offset = 0;
    while (offset < chunk.length) {
      const newline = chunk.indexOf("\n", offset);
      const end = newline < 0 ? chunk.length : newline;
      const part = chunk.slice(offset, end);
      if (over) over.tail = (over.tail + part).slice(-DROPPED_END);
      else if (Buffer.byteLength(buffer) + Buffer.byteLength(part) > MAX_LINE_BYTES) {
        const line = buffer + part;
        over = { head: line.slice(0, DROPPED_END), tail: line.slice(-DROPPED_END) };
        buffer = "";
        log("dropped a line over 1 MiB");
      } else buffer += part;
      if (newline < 0) break;
      if (over) drop();
      else receive(buffer.replace(/\r$/, ""));
      buffer = ""; offset = newline + 1;
    }
  });
  stream.on("end", () => {
    if (!isOver()) { if (over) drop(); else if (buffer) receive(buffer); }
    buffer = "";
  });
}

/**
 * The request a dropped line answered, from its ends: `{"id":7,"result":...` or `...,"id":7}`. Undefined when it was
 * not a reply, or no id is there.
 */
export function droppedReplyId(head: string, tail: string): number | undefined {
  const start = /^\s*\{/.test(head) ? head.split(/"(?:result|error)"\s*:/) : [];
  if (start.length > 1 && !start[0]!.includes('"method"')) {
    const id = /"id"\s*:\s*(\d{1,15})\s*,/.exec(start[0]!) ?? /"id"\s*:\s*(\d{1,15})\s*\}\s*$/.exec(tail);
    if (id) return Number(id[1]);
  }
  return undefined;
}

import { httpStatus, toApiError } from "../api/errors";
import { beginReportUpload, REPORT_MAX_BYTES } from "../canvas/report";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";

const tooLarge = () => new CoreError("too_large", "Report exceeds 2 MiB");

/** The body, at most `REPORT_MAX_BYTES` of it, within `ms`. */
async function readBody(req: Request, ms: number): Promise<Uint8Array> {
  if (Number(req.headers.get("Content-Length")) > REPORT_MAX_BYTES) throw tooLarge();
  const reader = req.body?.getReader();
  if (!reader) throw new CoreError("invalid_input", "Report body is required");
  const chunks: Uint8Array[] = [];
  let size = 0, late = false;
  const timer = setTimeout(() => { late = true; void reader.cancel().catch(() => {}); }, ms);
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (late) throw new CoreError("conflict", "Report upload expired");
      if (done) return Buffer.concat(chunks);
      size += value.byteLength;
      if (size > REPORT_MAX_BYTES) throw tooLarge();
      chunks.push(value);
    }
  } finally {
    clearTimeout(timer);
    await reader.cancel().catch(() => {});
  }
}

/** POST /v3/canvas/report/<request_id>: a page's layout report (src/canvas/report.ts). Called only after the service's own
 *  Host, authentication and Origin checks; the worker token says it is the page that was asked. */
export async function canvasReportRoute(req: Request, ctx: Ctx): Promise<Response | null> {
  const match = /^\/v3\/canvas\/report\/([0-9a-f-]{36})$/.exec(new URL(req.url).pathname);
  if (!match) return null;
  if (req.method !== "POST") return new Response("method not allowed\n", { status: 405 });
  try {
    const upload = beginReportUpload(ctx, match[1]!, req.headers.get("X-Pacer-Client-Worker") ?? "");
    try { upload.accept(await readBody(req, 10_000)); } finally { upload.release(); }
    return Response.json({ result: { ok: true } }, { headers: { "X-Pacer": "1" } });
  } catch (error) {
    const body = toApiError(error);
    return Response.json({ error: body }, { status: httpStatus(body.code), headers: { "X-Pacer": "1" } });
  }
}

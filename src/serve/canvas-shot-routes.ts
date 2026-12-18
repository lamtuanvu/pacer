// GET /v3/canvas/<project>/shots/<id>: a picture of a comparison (a built screen, or a board at the same size) after app auth.
import { httpStatus, toApiError } from "../api/protocol";
import { CoreError } from "../core/errors";
import { shotFile } from "../canvas/shots";
import type { Ctx } from "../types";

/** Called only after the service has checked Host and bearer/cookie/Origin auth, like the run artifacts' route. */
export async function canvasShotRoute(req: Request, ctx: Ctx): Promise<Response | null> {
  const match = new URL(req.url).pathname.match(/^\/v3\/canvas\/(cnv_[a-z2-7]{10})\/shots\/([^/]*)$/);
  if (!match) return null;
  try {
    if (req.method !== "GET") return new Response("Method not allowed", { status: 405 });
    const file = shotFile(ctx, match[1]!, match[2]!);
    if (!file) throw new CoreError("not_found", `unknown picture ${match[2]}`);
    return new Response(Bun.file(file), {
      headers: { "Content-Type": "image/png", "X-Content-Type-Options": "nosniff", "Content-Security-Policy": "default-src 'none'", "Cache-Control": "no-store", "Content-Disposition": "inline" },
    });
  } catch (error) {
    const value = toApiError(error);
    return Response.json({ error: value }, { status: httpStatus(value.code) });
  }
}

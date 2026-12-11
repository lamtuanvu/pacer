import { z } from "zod";
import { verifyResultSchema } from "../canvas/verify-schema";
import type { MethodDef } from "./protocol";

/**
 * What a plugin that declares `canvas.projects` may ask of the host during one call that names a project (protocol 1.13.0):
 * a layout report of the built screen of that project on a loopback address, and the recording of a comparison. The project is
 * the one the call's input named, which the host has already checked for the caller (an executor's own worktree only); the
 * plugin names no project, view or path. The plugin makes no request itself: the host loads the address.
 */
const method = (description: string, params: z.ZodTypeAny, result: z.ZodTypeAny, deadlineMs: number): MethodDef => ({ description, params, result, deadlineMs });

export const BUILT_REPORT_FILE = "report.json";

export const CANVAS_METHODS: Record<string, MethodDef> = {
  "capability.canvas.urlReport": method(
    "Load a built screen in a headless browser of the host's own and report its layout, with the bridge's report function (the same one that measures a board), at a viewport and theme. Only http://127.0.0.1:<port>/, http://[::1]:<port>/ and http://localhost:<port>/ are loaded, and never a port pacer itself listens on; any other address is `invalid_input` and nothing starts. A page that goes to another host fails the call with `not_allowed`, and a request to another host is blocked. The report (the host's layout report of the project's board, `board` and its current `hash` filled in) is written as `report.json` in the call's read-only tree named `built`; read it with capability.fs.tree.read. `screenshot` is the path of a PNG of the built screen and `boardScreenshot` one of the board in the call's view at the same size, null when it was not made, and `boardScreenshotWhy` says why. The page report has 30 s and the board's picture the rest of a 45 s budget. Fails `unavailable` with reason no_renderer, timeout (its message names the limit hit) or report_failed. The host remembers this report for the call: `capability.canvas.verifyRecord` is accepted only for a board and address reported in the same call.",
    z.object({ board: z.string().min(1).max(128), url: z.string().min(1).max(2048), viewport: z.object({ w: z.number().int().min(1).max(8000), h: z.number().int().min(1).max(8000) }).strict(), theme: z.enum(["light", "dark"]) }).strict(),
    z.object({ report: z.literal(BUILT_REPORT_FILE), elements: z.number().int().min(0), truncated: z.boolean(), hash: z.string(), screenshot: z.string().nullable(), boardScreenshot: z.string().nullable(), boardScreenshotWhy: z.string().nullable() }).strict(),
    60_000),
  "capability.canvas.verifyRecord": method(
    "Record the latest comparison of a built screen with a board of the call's project, replacing the one before. Accepted only for a board and `url` that `capability.canvas.urlReport` reported in this same call; the host sets `hash` from the board and handoff files it read itself, refuses a result whose hash or counts do not fit that report and the handoff's points, and records it with the board. For a canvas build checking its handed-off content, the original approved board shows the result, pictures and failed attempts, including when the board belongs to a design run. For other comparisons an executor's result for a board its task changed stays on that task's view. A result for a board the task left as the base view has it is the base board's (the board the agent compared against), kept with `from` naming the task's view so it is shown as that task's check and never as the person's; it replaces the base board's latest result, the person's included, and the same holds for a failed attempt (ruling P3-R39). The host shows its counts on the board and marks it stale once the board's content is no longer the one it was compared with (`hash`). It is a record of what the plugin found: it never marks a board or a task reviewed.",
    z.object({ board: z.string().min(1).max(128), result: verifyResultSchema }).strict(),
    z.object({ ok: z.literal(true) }).strict(),
    5_000),
};
export const CANVAS_METHOD_CAPABILITY: Record<string, "canvas.projects"> = Object.fromEntries(Object.keys(CANVAS_METHODS).map(name => [name, "canvas.projects" as const]));

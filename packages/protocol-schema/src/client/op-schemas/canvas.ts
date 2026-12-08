import { schema, type OpSchema } from "./types";
import { anchorSchema, BOARD_STATUSES, boardId, COMMENT_TEXT_LIMIT, PROJECT_THREAD_LIMIT, projectId, SEND_MODES, view } from "../params/canvas";
import { z } from "zod";

// A portable syntactic pre-check for clients: a POSIX root, or a Windows drive or UNC path. This package cannot import node:path, so the service enforces the platform rule (isAbsolute) on every op that takes one: canvas.project.open and create (path), canvas.project.export (out).
const absPath = z.string().min(1).max(4096).refine(p => (p.startsWith("/") || /^(?:[A-Za-z]:[\\/]|\\\\)/.test(p)) && !p.includes("\0"), "must be an absolute path");
const expectRev = z.number().int().nonnegative();
const hash = z.string().regex(/^[0-9a-f]{64}$/);
const threadId = z.string().regex(/^cth_[a-z2-7]{10}$/);
const lease = z.string().regex(/^cat_[a-z2-7]{10}$/);
/** Batch ids joined with "."; long enough for a project's every thread sent on its own. */
const handOver = z.string().max(32_000).regex(/^cbt_[a-z2-7]{10}(\.cbt_[a-z2-7]{10})*$/);
const revision = z.string().regex(/^[0-9a-f]{64}$/);
const text = z.string().min(1).max(COMMENT_TEXT_LIMIT);
/** Made by the client, once per comment: a call repeated because its answer was lost stores nothing more. */
const requestId = z.string().min(1).max(128);
const PAGE = 500;

const renderParams = z.object({ id: projectId, board: boardId, view: view.optional(), viewport: z.object({ w: z.number().int().min(1).max(4096), h: z.number().int().min(1).max(8192) }).optional(), theme: z.enum(["light", "dark"]).optional() });

const boardSet = z.object({
  id: projectId,
  board: boardId,
  expect_rev: expectRev,
  title: z.string().max(256).optional(),
  x: z.number().finite().optional(),
  y: z.number().finite().optional(),
  w: z.number().finite().positive().optional(),
  h: z.number().finite().positive().optional(),
  section: z.string().max(128).nullable().optional(),
  viewport: z.enum(["phone", "tablet", "desktop"]).nullable().optional(),
  status: z.enum(BOARD_STATUSES).optional(),
  variant_of: boardId.nullable().optional(),
});


export const canvasOps = {
  "canvas.project.list": schema({ description: "List the open canvas projects: id, name, base folder, revision, number of base boards and the index error. A project is one entry however many checkouts it was opened from. Executors see only projects in their own worktree.", params: z.object({}) }),
  "canvas.project.open": schema({ description: "Open a canvas project folder (one containing canvas.json) by absolute path; idempotent. A folder without canvas.json is not_found (create it with canvas.project.create). The project is identified by its repository and relative path, so the same folder in the main checkout and in any worktree is one project; the main checkout's copy is its base view. Executors may open only paths inside their own worktree.", params: z.object({ path: absPath }) }),
  "canvas.project.create": schema({ description: "Create a canvas project: writes an empty canvas.json in the folder (created if missing) and opens it. Refuses a folder that already has canvas.json with conflict.", params: z.object({ path: absPath, name: z.string().trim().min(1).max(128) }) }),
  "canvas.project.get": schema({ description: "A canvas project's state (project row, views and boards, incoming ones included) plus preview_base, the token path its boards are served under, and attachments, the agent attached to each view. A board whose file says approved without a matching approval by the person is shown as ready with status_note.", params: z.object({ id: projectId }) }),
  "canvas.project.set": schema({ description: "Change a canvas project's settings; only for the person. send_mode batch (the default) keeps comments as drafts until canvas.comment.send; immediate sends each one as the person writes it.", params: z.object({ id: projectId, send_mode: z.enum(SEND_MODES) }) }),
  "canvas.project.close": schema({ description: "Close a canvas project: it leaves the list and its preview token stops working; its boards are reported removed. Files, revisions and the id are kept; opening the folder again reuses the id.", params: z.object({ id: projectId }) }),
  "canvas.project.export": schema({ description: "Copy canvas.json, the boards it lists and the assets folder (default system/) into out, which must be outside the project and empty or absent, and write the comment threads as comments.json (for agents, without the person's unsent comments; last; refused when the project folder already has one). Nothing else is copied; links are not followed.", params: z.object({ id: projectId, out: absPath }) }),
  "canvas.board.list": schema({ description: "A canvas project's boards: base boards and incoming boards from task views and other checkouts.", params: z.object({ id: projectId }) }),
  "canvas.board.get": schema({ description: "One board in a view plus preview_url. Without a view, base; for an executor, its own changed copy when it has one.", params: z.object({ id: projectId, board: boardId, view: view.optional() }) }),
  "canvas.board.report": schema({ description: "Have a pacer page that shows this project's canvas render a board out of sight and report its computed layout: for each element its selector, rectangle, colours, font, sizes, overflow, role and accessible name. Returns the report file's path, whether it was truncated, and how many elements it has. The same board content, shared files, viewport and theme give the stored report. Without a viewport, the board's own size; without a theme, light. Takes up to 15 seconds. unavailable: no_renderer when no page shows the canvas, timeout, report_failed.", params: renderParams }),
  "canvas.board.screenshot": schema({ description: "Show a board in a headless Chrome, Chromium, Edge or Brave on the machine that runs pacer, with no network, and return the path, width and height of a PNG of it. The same board content, shared files, viewport and theme give the stored picture. Without a viewport, the board's own size; without a theme, light. Takes up to 20 seconds. unavailable: no_renderer when no such browser is installed or it does not start, timeout, screenshot_failed.", params: renderParams }),
  "canvas.board.set": schema({ description: "Change a board's index entry: title, position, size, section, viewport, status or variant_of (null clears the optional ones). Takes expect_rev; a stale revision returns conflict. Status approved needs the human participant and records the person's approval of the board's current content; any other status clears it.", params: boardSet }),
  "canvas.board.remove": schema({ description: "Remove a board from the index; its file stays. Boards that were variants of it lose variant_of. Takes expect_rev.", params: z.object({ id: projectId, board: boardId, expect_rev: expectRev }) }),
  "canvas.board.revisions": schema({ description: "Recorded revisions of a board's file (content hash, author, time), oldest first; optionally one view only.", params: z.object({ id: projectId, board: boardId, view: view.optional() }) }),
  "canvas.board.restore": schema({ description: "Write a recorded revision of a board back to its file in the base view, atomically, and record it as a new revision by restore. Takes expect_rev. A revision whose stored content no longer matches its hash is refused before the file is touched.", params: z.object({ id: projectId, board: boardId, hash, expect_rev: expectRev }) }),
  "canvas.attach": schema({ description: "Attach the calling agent to a view of a canvas project (default: the caller's own view, else base), so the person's comments reach it. Returns the attachment with its lease, which canvas.comment.wait and canvas.detach take; attaching again with the lease renews it. A view held by a live attachment returns conflict; one not renewed for 60 s is replaced. Executors attach only to their own view.", params: z.object({ id: projectId, view: view.optional(), lease: lease.optional() }) }),
  "canvas.detach": schema({ description: "Release the caller's attachment. Takes the lease canvas.attach returned; a lease that is no longer held is not an error.", params: z.object({ id: projectId, lease, view: view.optional() }) }),
  "canvas.comment.list": schema({ description: "A canvas project's comment threads, oldest first, optionally only one board's, state's or delivery state's; more is true when threads follow (pass the last id as after). Threads delivered to the caller become read: a task is recognized by its identity, a session by the lease it passes. Listing also confirms the listed comments a wait handed to the caller. Agents see only comments the person has sent. Executors see threads on the base view and their own, and those sent to them from another.", params: z.object({
    id: projectId, board: boardId.optional(), state: z.enum(["open", "addressed", "resolved"]).optional(),
    delivery: z.enum(["draft", "queued", "delivered", "read", "addressed"]).optional(),
    lease: lease.optional(), after: threadId.optional(), limit: z.number().int().min(1).max(PAGE).optional(),
  }) }),
  "canvas.comment.add": schema({ description: "Add a comment thread at a place on a board; only for the person. It stays a draft until canvas.comment.send, or is sent at once when the project's send_mode is immediate (batch then says how it was delivered). A call repeated with the same request_id, which the client makes, returns the thread it already added.", params: z.object({ id: projectId, anchor: anchorSchema, text, request_id: requestId.optional() }) }),
  "canvas.comment.reply": schema({ description: "Reply on a comment thread. The person's reply on a sent thread makes it a draft again (sent at once when the project's send_mode is immediate). An attached session passes its lease, which confirms it has the comments a wait handed over; a task needs none. Takes an optional expect_rev, the thread's revision. A call repeated with the same request_id, which the client makes, adds nothing.", params: z.object({ thread: threadId, text, lease: lease.optional(), expect_rev: expectRev.optional(), request_id: requestId.optional() }) }),
  "canvas.comment.setState": schema({ description: "Set a comment thread's state. Agents may only mark it addressed, naming as revision the content hash of a recorded revision of the thread's board; resolving and reopening are for the person. Takes an optional expect_rev, the thread's revision.", params: z.object({ thread: threadId, state: z.enum(["open", "addressed", "resolved"]), revision: revision.optional(), expect_rev: expectRev.optional() }) }),
  "canvas.comment.send": schema({ description: "Send draft comment threads to the agent on their view; only for the person. Sends every unresolved draft, or only one view's or the named threads. new_agent starts a new task for them instead, also taking comments still queued for an agent that did not pick them up; they must then be on one view. Returns one batch per view with the path it took; a batch no agent can take now stays queued with the reason and is retried.", params: z.object({ id: projectId, view: view.optional(), threads: z.array(threadId).min(1).max(PROJECT_THREAD_LIMIT).optional(), new_agent: z.boolean().optional() }) }),
  "canvas.comment.wait": schema({ description: "Wait for the person's comments; only for the attached caller, which passes its lease. Returns as soon as there are comments, with hand_over naming them, or after timeout_s seconds (default 600, max 3000) with timedOut true. Pass hand_over back as confirm on the next wait to say they arrived (they become read); until they are confirmed, every wait returns them again at once. The canvas shows the agent as waiting meanwhile, and the lease is renewed. A task's wait returns the comments of every view it holds. A lease takes 4 waits at once; one more is a conflict.", params: z.object({ id: projectId, lease, view: view.optional(), confirm: handOver.nullish(), timeout_s: z.number().int().min(1).max(3000).optional() }) }),
} as const satisfies Record<string, OpSchema>;

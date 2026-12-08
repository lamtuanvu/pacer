import type { BOARD_STATUSES, SEND_MODES } from "@pacer/protocol-schema/client/params/canvas";

export type BoardStatus = (typeof BOARD_STATUSES)[number];
export type SendMode = (typeof SEND_MODES)[number];

export interface BoardEntry {
  id: string;
  file: string;
  title: string;
  x: number;
  y: number;
  w: number;
  h: number;
  section?: string;
  viewport?: "phone" | "tablet" | "desktop";
  status: BoardStatus;
  variantOf?: string;
}

/** A section of the index, in index order: boards name it in `section`. */
export interface SectionState { id: string; title: string }

export interface ProjectRow {
  id: string; root: string; repo: string | null; relPath: string | null; name: string;
  token: string; rev: number; openedAt: number; indexError: string | null;
  /** sha256 of the canvas.json last written by pacer or seen by a scan; null before either. */
  indexHash: string | null;
  /** The repository's shared git directory (real path); null outside git and for rows opened before it was recorded. */
  commonDir: string | null;
  /** `immediate` sends each comment as the person writes it; `batch` (the default) waits for "Send". */
  sendMode: SendMode;
}
/** `indexError`: this view's own canvas.json could not be read (its last good entries are used). */
export interface ViewRow { projectId: string; view: string; root: string; taskId: string | null; state: "ok" | "missing"; indexError?: string | null }
export interface RevisionRow { projectId: string; view: string; file: string; hash: string; author: string; at: number }

export interface BoardState extends BoardEntry {
  view: string;
  hash: string | null;
  problem?: "missing_file" | "too_large";
  incoming: boolean;
  author?: string;
  /** Set when the file says `approved` but no person's approval matches this content: the board is shown as `ready`. */
  status_note?: string;
}
/** `sections` come from the last good index; `branch` is the base checkout's branch, null when detached or not in git. */
export interface ProjectState { project: ProjectRow; views: ViewRow[]; boards: BoardState[]; sections: SectionState[]; branch: string | null }

export interface Attachment {
  projectId: string; view: string; kind: "task" | "session"; ref: string; participant: string;
  lease: string; hookFamily: "claude-code" | "codex" | null; taskId: string | null;
  attachedAt: number; lastSeenAt: number; waitingUntil: number | null;
}
/** What the holder is doing now; only for a `task` holder. */
export interface HolderState { taskState: string | null; worktreeExists: boolean }
export interface AttachmentInfo extends Attachment { stale: boolean; holder: HolderState | null }
export type PublicAttachment = Omit<AttachmentInfo, "lease"> & { waiting: boolean };

export type ThreadState = "open" | "addressed" | "resolved";
export type DeliveryState = "draft" | "queued" | "delivered" | "read" | "addressed";
/** `author` is a participant id. On the person's comments, `unsent` is one only they may see, `undelivered` one sent that has not reached an agent. */
export interface Comment { id: string; threadId: string; author: string; text: string; at: number; revision?: string; unsent?: true; undelivered?: true }
export interface Thread {
  id: string; projectId: string; anchor: import("@pacer/protocol-schema/client/params/canvas").Anchor; state: ThreadState; delivery: DeliveryState;
  addressedBy?: string; addressedRevision?: string;
  /** The participant the thread was last delivered to (`task:<id>` or an external session). */
  sentTo?: string;
  comments: Comment[]; rev: number; createdAt: number; updatedAt: number;
}

export type DeliveryPath = "lane" | "resume" | "session" | "queued" | "new_task";
/** `target` is the participant the batch went to (or waits for); `error` says why it is still queued. */
export interface Batch { id: string; projectId: string; view: string; threadIds: string[]; path: DeliveryPath; target: string | null; at: number; error?: string }

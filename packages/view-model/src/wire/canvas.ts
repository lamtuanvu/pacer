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
  /** The latest comparison of a built screen with this board (`verify` of the design plugin); `stale` once the board changed after it. */
  verify?: VerifySummary;
  /** The handoff written for this board (base view only): when, and whether the board has changed since. */
  handoff?: HandoffSummary;
  /** A verify of this board failed before it made a result (when): the Build tab reads why. */
  attempt?: { at: number };
}

export interface VerifySummary { matched: number; mismatches: number; at: number; stale: boolean }
/** The handoff of a board: `stale` once the board's content is not the one the handoff was written for. */
export interface HandoffSummary {
  at: number; points: number; viewport: { w: number; h: number }; theme: "light" | "dark"; stale: boolean;
  /** The task view whose folder holds it, when the base view's folder has none (a build run's handoff is on its branch only). */
  from?: string;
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

export interface ReviewContext {
  /** The open question of the run that points at this project, when one waits. */
  openQuestion: string | null;
  /** A revision the person asked for is not answered yet: comments sent to its author are open and unreplied. Approval waits. */
  revisionPending: boolean;
  /** Fan-out branches whose latest attempt failed. */
  failedBranches: string[];
  /** The boards each fan-out branch wrote, by branch name. */
  boardsByBranch: Record<string, string[]>;
}

export interface KindInfo {
  kind: string;
  title: string;
  /** The plugin that checks and serves this kind. */
  plugin: string;
  /** The plugin's state: `disabled` until the person turns the kind on. */
  state: string;
  /** On means the plugin is enabled and planner sessions may use its tools and commands. */
  enabled: boolean;
  /** Tool names planner sessions list (`plugin__<plugin>__<tool>`); none while the kind is off. */
  tools: string[];
  /** Commands planner sessions run with `pacer x <plugin> <command>`; none while the kind is off. */
  commands: string[];
  /** Names of the skills the plugin installs, and whether each is in a connected harness now. */
  skills: { name: string; installed: boolean }[];
  startWorkflow?: string;
  /** The workflow for each variant count the person can pick (`startWorkflow` is the default). */
  startVariants?: Record<string, string>;
  handoffTool?: string;
}

export interface KindPreview extends KindInfo {
  /** Nothing is changed by a preview. */
  applied: false;
  /** What turning the kind on gives, in the person's words. */
  will: {
    /** Capabilities the plugin is granted. */
    capabilities: string[];
    /** Tools planner sessions will list and commands they will run. */
    tools: string[];
    commands: string[];
    /** The only folders its tools reach: registered canvas project folders and the sources they link. */
    folders: { projects: string[]; linkedSources: string[]; note: string };
    /** Skill files written into connected harnesses, and the harnesses found. */
    harnessFiles: { harness: string; file: string }[];
  };
}

/** The last verify that failed before it made a result: what was asked and why it did not happen. */
export interface Attempt {
  url: string; code: string; message: string; hint?: string; at: number; limitMs?: number; limit?: string;
  /** The task (or checkout) view whose agent made the attempt, when it is kept on the base board (P3-R39). */
  from?: string;
}

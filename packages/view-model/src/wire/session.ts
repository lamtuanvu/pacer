import type { ApiTask } from "../read-model/types";
import type { RepoRef } from "../read-model/types";
import type { HostVersionView } from "./terminal";

export interface Capabilities {
  snapshot: boolean;
  control: boolean;
  record: boolean;
  resize: boolean;
}

export type ViewerTarget = "app" | "orca" | "here" | "terminal" | "tmux";

export interface SessionInfo {
  takeover: { available: boolean; reason?: string };
  driving: boolean;
  host: "builtin" | "orca" | "none";
  capabilities: Capabilities;
  live: boolean;
  machine: string | null;
  attempt?: number | null;
  cols: number;
  rows: number;
  controller: string | null;
  active?: string | null;
  viewers: number;
  targets: ViewerTarget[];
  attach: { cli: string; ws: string };
  hostVersion?: HostVersionView;
  sessionMinor?: number;
}

export interface AgentSession {
  id: string;
  task_id: string;
  ordinal: number;
  executor: string;
  request: string;
  cwd: string;
  createdAt: number;
  rev: number;
  attempt: number;
  nativeId?: string;
  accountKey?: string;
  model?: string | null;
  state: "starting" | "running" | "ended" | "failed";
  error?: string;
  attempts: { number: number; nativeId?: string; state: "starting" | "running" | "ended" | "failed"; error?: string }[];
  ownerTask: ApiTask;
  live: boolean;
  activity: string;
  cols: number;
  rows: number;
  controller: string | null;
  attach: { ws: string };
}

export interface AgentSessionCapabilities {
  interactive: boolean;
  resume: boolean;
  launchImages: boolean;
  liveImages: boolean;
  files: boolean;
  reason?: string;
}

export interface SessionExecutor {
  id: string;
  agent: string;
  account: string;
  version: string;
  available: boolean;
  capabilities: AgentSessionCapabilities;
  reason?: string;
}

export interface SessionPreparation {
  repo: RepoRef;
  branches: string[];
  base: string;
  checkouts: { path: string; branch: string; dirty: boolean }[];
  executors: SessionExecutor[];
}

export interface SessionFileRequest {
  id: string;
  attempt: number;
  reference: string;
}

export interface SessionFileResult {
  path: string;
  kind: "code" | "markdown" | "html";
  text: string;
  size: number;
  modified: string;
  line?: number;
  column?: number;
}
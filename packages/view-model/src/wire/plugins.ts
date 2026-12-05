import type { PluginState } from "@pacer/protocol-schema/plugin/protocol";

export type SurfaceKind = "activity" | "panelTabs" | "settings" | "status";

export interface PluginGrant {
  version: string;
  capabilities: string[];
  surfaces?: string[];
  policy?: boolean;
  workflows?: string[];
}

export interface SurfaceInfo {
  plugin: string;
  surface: SurfaceKind;
  id: string;
  title: string;
  icon: string | null;
  context: "global" | "task";
  visible: boolean;
  state: PluginState;
}

export interface PluginInfo {
  ui: Record<SurfaceKind, number>;
  surfaces: SurfaceKind[];
  id: string;
  version: string;
  publisher: string;
  tier: "free" | "commercial";
  bundled: boolean;
  enabled: boolean;
  state: PluginState;
  contributes: string[];
  capabilities: { name: string; scopes?: string[] }[];
  grant: PluginGrant | null;
  error: string | null;
  pid: number | null;
}

export interface DoctorReport {
  id: string;
  ok: boolean;
  state: PluginState;
  served: string[];
  protocol: { host: string; plugin: string | null };
  pid: number | null;
  restarts: number;
  error: string | null;
  needs: string | null;
}
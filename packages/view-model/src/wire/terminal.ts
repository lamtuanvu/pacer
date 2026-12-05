export interface HostVersionView {
  pacer: string | null;
  older: boolean;
  supported: boolean;
}

export interface TerminalRecord {
  id: string;
  kind: "shell" | "action";
  title: string;
  cwd: string;
  createdAt: number;
  rev: number;
  live: boolean;
  exit: number | null;
  cols: number;
  rows: number;
  attach: { ws: string };
  hostVersion?: HostVersionView;
}
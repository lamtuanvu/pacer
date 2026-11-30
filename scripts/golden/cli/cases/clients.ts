import type { CliCase, GoldenReply, GoldenRoute } from "../../cli";

const op = (name: string, params: unknown, result: unknown): GoldenReply => ({
  op: name,
  params,
  result,
});
const route = (
  method: GoldenRoute["method"],
  path: string,
  body: string,
  status = 200,
): GoldenRoute => ({ method, path, body, status });

const machineView = { id: "m1", name: "box", rev: 3, cloneSuspected: false };
const found = (id: string, name: string) => ({
  discoveryId: id,
  name,
  version: "1",
  lastSeen: 1,
  silenced: false,
});
const listing = (machines: unknown[] = []) => ({
  available: true,
  enabled: true,
  network: { key: "k1", label: "home", advertise: null, muted: false, name: "pacer-k3x9" },
  found: machines,
  rev: 1,
  networksRev: 1,
});
const networks = {
  current: null,
  networks: [] as unknown[],
  rev: 1,
  networksRev: 1,
};
const projectView = {
  repo: { key: "r", label: "Repo" },
  rev: 1,
  executors: ["cursor#cursor@local", "codex#codex@local"],
  available: [],
};
const desktopStatus = {
  installationId: "i1",
  current: "1.0.0",
  target: "1.1.0",
  phase: "ready",
  revision: 7,
};

/** Client-identity commands: machine, discovery, project, desktop-update, attachment and session. */
export const cases: CliCase[] = [
  // machine
  {
    name: "machine-show",
    argv: ["machine", "show"],
    home: "basic",
    service: "fake",
    replies: [op("machine.get", {}, machineView)],
  },
  {
    name: "machine-show-json",
    argv: ["machine", "show", "--json"],
    home: "basic",
    service: "fake",
    replies: [op("machine.get", {}, machineView)],
  },
  {
    name: "machine-rename",
    argv: ["machine", "rename", "New", "Name"],
    home: "basic",
    service: "fake",
    replies: [
      op("machine.get", {}, machineView),
      op("machine.set", { name: "New Name", expect_rev: 3 }, { ...machineView, name: "New Name", rev: 4 }),
    ],
  },
  { name: "machine-rotate-no", argv: ["machine", "rotate"], home: "basic", service: "none" },
  {
    name: "machine-rotate",
    argv: ["machine", "rotate", "--yes"],
    home: "basic",
    service: "fake",
    replies: [op("machine.rotate", {}, { oldId: "m1", newId: "m2" })],
  },
  { name: "machine-bogus", argv: ["machine", "bogus"], home: "basic", service: "none" },
  {
    name: "machine-rename-executor",
    argv: ["machine", "rename", "x"],
    env: { PACER_ROLE: "executor" },
    home: "basic",
    service: "none",
  },

  // discovery
  {
    name: "discovery-ls",
    argv: ["discovery"],
    home: "basic",
    service: "fake",
    replies: [op("discovery.list", {}, listing([found("abcdaaaaaaaaaaaaaaaaaa", "studio")]))],
  },
  {
    name: "discovery-ls-json",
    argv: ["discovery", "ls", "--json"],
    home: "basic",
    service: "fake",
    replies: [op("discovery.list", {}, listing([found("abcdaaaaaaaaaaaaaaaaaa", "studio")]))],
  },
  {
    name: "discovery-on",
    argv: ["discovery", "on"],
    home: "basic",
    service: "fake",
    replies: [op("discovery.set", { enabled: true }, { enabled: true, rev: 1, networksRev: 1 })],
  },
  {
    name: "discovery-network",
    argv: ["discovery", "network"],
    home: "basic",
    service: "fake",
    replies: [op("discovery.network.get", {}, networks)],
  },
  {
    name: "discovery-network-advertise-bad",
    argv: ["discovery", "network", "--advertise", "maybe"],
    home: "basic",
    service: "none",
  },
  {
    name: "discovery-pair-ambiguous",
    argv: ["discovery", "pair", "abcd"],
    home: "basic",
    service: "fake",
    replies: [
      op("discovery.list", {}, listing([
        found("abcdaaaaaaaaaaaaaaaaaa", "one"),
        found("abcdbbbbbbbbbbbbbbbbbb", "two"),
      ])),
    ],
  },
  {
    name: "discovery-pair-none",
    argv: ["discovery", "pair", "zzz"],
    home: "basic",
    service: "fake",
    replies: [op("discovery.list", {}, listing([found("abcdaaaaaaaaaaaaaaaaaa", "one")]))],
  },
  {
    name: "discovery-mute-none",
    argv: ["discovery", "mute-network"],
    home: "basic",
    service: "fake",
    replies: [op("discovery.network.get", {}, networks)],
  },

  // project strategy
  {
    name: "project-list",
    argv: ["project", "strategy", "list"],
    home: "basic",
    service: "fake",
    replies: [op("project.strategy.list", {}, [projectView])],
  },
  {
    name: "project-show",
    argv: ["project", "strategy", "show", "--repo", "r"],
    home: "basic",
    service: "fake",
    replies: [op("project.strategy.get", { repo: "r" }, projectView)],
  },
  {
    name: "project-set-empty",
    argv: ["project", "strategy", "set", "--repo", "r", "--executors", ","],
    home: "basic",
    service: "none",
  },
  {
    name: "project-set",
    argv: ["project", "strategy", "set", "--repo", "r", "--executors", "a,b"],
    home: "basic",
    service: "fake",
    replies: [
      op("project.strategy.get", { repo: "r" }, projectView),
      op("project.strategy.set", { repo: "r", expect_rev: 1, executors: ["a", "b"] }, {
        ...projectView,
        rev: 2,
      }),
    ],
  },
  {
    name: "project-remove",
    argv: ["project", "strategy", "remove", "--repo", "r"],
    home: "basic",
    service: "fake",
    replies: [
      op("project.strategy.get", { repo: "r" }, projectView),
      op("project.strategy.remove", { repo: "r", expect_rev: 1 }, {
        ...projectView,
        executors: null,
      }),
    ],
  },
  { name: "project-nope", argv: ["project", "nope"], home: "basic", service: "none" },

  // desktop update
  {
    name: "desktop-status",
    argv: ["desktop-update", "status", "--installation", "i1"],
    home: "basic",
    service: "fake",
    replies: [op("desktop.update.status", { installationId: "i1" }, desktopStatus)],
  },
  {
    name: "desktop-restart-missing",
    argv: ["desktop-update", "restart", "--installation", "i1"],
    home: "basic",
    service: "none",
  },
  {
    name: "desktop-check",
    argv: ["desktop-update", "check", "--installation", "i1", "--request-id", "req1"],
    home: "basic",
    service: "fake",
    replies: [
      op("desktop.update.status", { installationId: "i1" }, desktopStatus),
      op("desktop.update.check", { installationId: "i1", expectRevision: 7, requestId: "req1" }, desktopStatus),
    ],
  },
  {
    name: "desktop-status-none",
    argv: ["desktop-update", "status", "--installation", "i1"],
    env: { PACER_API: "inprocess" },
    home: "basic",
    service: "none",
  },

  // attachments (raw HTTP routes)
  {
    name: "attachment-list",
    argv: ["attachment", "list", "--draft", "d1"],
    home: "basic",
    service: "fake",
    routes: [route("GET", "/v3/attachments", '{"attachments":[]}')],
  },
  {
    name: "attachment-upload",
    argv: ["attachment", "upload", "--draft", "d1", "--file", "token"],
    cwd: "home",
    home: "basic",
    service: "fake",
    routes: [route("POST", "/v3/attachments", '{"id":"a1"}', 201)],
  },
  {
    name: "attachment-download",
    argv: ["attachment", "download", "--draft", "d1", "--id", "x", "--out", "out.bin"],
    cwd: "home",
    home: "basic",
    service: "fake",
    routes: [route("GET", "/v3/attachments/x", "hello")],
    normalize: [[String.raw`"[^"]*/out\.bin"`, '"OUT"']],
  },
  {
    name: "attachment-download-exists",
    argv: ["attachment", "download", "--draft", "d1", "--id", "x", "--out", "token"],
    cwd: "home",
    home: "basic",
    service: "fake",
    routes: [route("GET", "/v3/attachments/x", "hello")],
  },
  {
    name: "attachment-list-error-json",
    argv: ["attachment", "list", "--draft", "d1", "--json"],
    home: "basic",
    service: "fake",
    routes: [
      route(
        "GET",
        "/v3/attachments",
        '{"error":{"code":"invalid_input","message":"Draft not found"}}',
        400,
      ),
    ],
  },
  {
    name: "attachment-download-exists-json",
    argv: [
      "attachment", "download", "--draft", "d1", "--id", "x", "--out", "token", "--json",
    ],
    cwd: "home",
    home: "basic",
    service: "fake",
    routes: [route("GET", "/v3/attachments/x", "hello")],
  },
  { name: "attachment-nope", argv: ["attachment", "nope"], home: "basic", service: "none" },

  // sessions
  { name: "session-start-usage", argv: ["session", "start"], home: "basic", service: "none" },
  {
    name: "session-start",
    argv: ["session", "start", "--repo", "r", "--", "do", "it"],
    home: "basic",
    service: "fake",
    normalizeParams: [
      [String.raw`[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}`, "<uuid>"],
    ],
    replies: [
      op("session.prepare", { repo: "r" }, {
        executors: [{ id: "codex", available: true }],
        base: "main",
      }),
      op("session.draft.create", {}, { id: "d1" }),
      op("session.create", {
        request_id: "<uuid>",
        draftId: "d1",
        request: "do it",
        repo: "r",
        executor: "codex",
        workspace: { mode: "new", base: "main" },
        attachments: [],
      }, { task_id: "t-1" }),
    ],
  },
  {
    name: "session-end",
    argv: ["session", "end", "t-1"],
    home: "basic",
    service: "fake",
    replies: [
      op("task.get", { id: "t-1" }, { rev: 3 }),
      op("session.end", { id: "t-1", expect_rev: 3 }, { ended: true }),
    ],
  },
  { name: "session-resume-usage", argv: ["session", "resume"], home: "basic", service: "none" },
  {
    name: "session-start-exclusive",
    argv: ["session", "start", "--base", "a", "--checkout", "b", "--", "x"],
    home: "basic",
    service: "none",
  },
];

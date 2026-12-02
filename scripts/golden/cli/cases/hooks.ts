import type { CliCase } from "../../cli";

/**
 * B10-5 planner hooks: budget status (text/json/hook), the statusline hook,
 * session-start context, the subagent guard (fail-open when the strategy is
 * broken) and the local message-store stop hook (empty store allows the stop).
 */
export const cases: CliCase[] = [
  { name: "status", argv: ["status"], home: "tasks", service: "fake" },
  {
    name: "status-json",
    argv: ["status", "--json"],
    home: "tasks",
    service: "fake",
    normalize: [
      [String.raw`"generatedAt":\s*[\d.]+`, '"generatedAt": TIME'],
      [String.raw`"evaluatedAt":\s*[\d.]+`, '"evaluatedAt": TIME'],
      [String.raw`"observedAt":\s*[\d.]+`, '"observedAt": TIME'],
      [String.raw`"capturedAt":\s*[\d.]+`, '"capturedAt": TIME'],
      [String.raw`"at":\s*[\d.]+`, '"at": TIME'],
    ],
  },
  {
    name: "status-bogus",
    argv: ["status", "--bogus"],
    home: "tasks",
    service: "fake",
    normalize: [
      [String.raw`"generatedAt":\s*[\d.]+`, '"generatedAt": TIME'],
    ],
  },
  {
    name: "status-json-hook-conflict",
    argv: ["status", "--json", "--hook", "claude-code"],
    home: "tasks",
    service: "fake",
  },
  {
    name: "status-hook-nope",
    argv: ["status", "--hook", "nope"],
    home: "tasks",
    service: "fake",
  },
  {
    name: "status-hook-claude-code",
    argv: ["status", "--hook", "claude-code"],
    home: "tasks",
    service: "fake",
  },
  {
    name: "status-hook-claude-code-non-planner",
    argv: ["status", "--hook", "claude-code"],
    home: "empty",
    service: "none",
    stdin: JSON.stringify({ session_id: "sess-1", cwd: "/repo" }),
  },
  {
    name: "status-hook-claude-code-broken-strategy",
    argv: ["status", "--hook", "claude-code"],
    home: "empty",
    service: "none",
    seedFiles: { "strategy.yaml": "planner: [unclosed" },
    stdin: JSON.stringify({
      tool_name: "Agent",
      tool_input: { subagent_type: "general-purpose", prompt: "explore the repo" },
    }),
  },
  {
    name: "pacer-no-args",
    argv: [],
    home: "tasks",
    service: "fake",
  },
  {
    // The installed statusline hook takes no arguments and must never fail a prompt.
    name: "statusline",
    argv: ["statusline"],
    home: "empty",
    service: "none",
    normalize: [
      // The recorder runs under a `ts-home` sandbox; the Rust golden harness
      // runs the real binary under a `pacer-home` temp home. Normalize both.
      [String.raw`/.*?/(?:ts-home|pacer-home)/strategy\.yaml`, "/HOME/strategy.yaml"],
      [String.raw`/.*?/ts-home/strategy\.yaml`, "/HOME/strategy.yaml"],
      [String.raw`/.*?/pacer-home/strategy\.yaml`, "/HOME/strategy.yaml"],
    ],
  },
  {
    name: "statusline-rate-limits",
    argv: ["statusline"],
    home: "empty",
    service: "none",
    stdin: JSON.stringify({
      rate_limits: [
        { name: "requests", limit: 100, remaining: 50, reset_at: 1700000000 },
        { name: "tokens", limit: 10000, remaining: 5000, reset_at: 1700000000 },
      ],
    }),
    files: ["statusline_capture.json"],
    normalize: [
      // The recorder runs under a `ts-home` sandbox; the Rust golden harness
      // runs the real binary under a `pacer-home` temp home. Normalize both.
      [String.raw`/.*?/(?:ts-home|pacer-home)/strategy\.yaml`, "/HOME/strategy.yaml"],
      [String.raw`/.*?/ts-home/strategy\.yaml`, "/HOME/strategy.yaml"],
      [String.raw`/.*?/pacer-home/strategy\.yaml`, "/HOME/strategy.yaml"],
    ],
  },
  {
    name: "session-start-claude-code",
    argv: ["session-start", "--planner", "claude-code"],
    home: "empty",
    service: "none",
  },
  {
    // Broken strategy fail-opens the guard: an Agent subagent call is allowed ("").
    name: "guard-fail-open-claude-code",
    argv: ["guard", "--planner", "claude-code"],
    home: "empty",
    service: "none",
    seedFiles: { "strategy.yaml": "planner: [unclosed" },
    stdin: JSON.stringify({
      tool_name: "Agent",
      tool_input: { subagent_type: "general-purpose", prompt: "explore the repo" },
    }),
  },
  {
    name: "guard-claude-code-bash-codex",
    argv: ["guard", "--planner", "claude-code"],
    home: "empty",
    service: "none",
    stdin: JSON.stringify({
      tool_name: "Bash",
      tool_input: { command: "codex exec x" },
    }),
  },
  {
    name: "guard-claude-code-bad-json",
    argv: ["guard", "--planner", "claude-code"],
    home: "empty",
    service: "none",
    stdin: "not valid json",
  },
  {
    name: "report-status-done",
    argv: ["report", "--status", "done", "--summary", "s"],
    home: "runs",
    service: "none",
    env: {
      PACER_RUN_DIR: "{{PACER_HOME}}/runs/t-20261130-091103-abcd/1",
      PACER_REPORT_TOKEN: "owned-token",
    },
    files: ["runs/t-20261130-091103-abcd/1/held-report.json"],
    normalize: [[String.raw`"at":\s*[\d.]+`, '"at": TIME']],
  },
  {
    name: "report-usage",
    argv: ["report"],
    home: "runs",
    service: "none",
    env: {
      PACER_RUN_DIR: "{{PACER_HOME}}/runs/t-20261130-091103-abcd/1",
      PACER_REPORT_TOKEN: "owned-token",
    },
  },
  {
    name: "session-hook-stop",
    argv: ["_session-hook", "{{PACER_HOME}}/runs/t-20261130-091103-abcd/1"],
    home: "runs",
    service: "none",
    env: {
      PACER_RUN_DIR: "{{PACER_HOME}}/runs/t-20261130-091103-abcd/1",
      PACER_REPORT_TOKEN: "owned-token",
    },
    stdin: JSON.stringify({ hook_event_name: "Stop" }),
    files: ["runs/t-20261130-091103-abcd/1/session-status.json"],
    normalize: [[String.raw`"at":\s*[\d.]+`, '"at": TIME']],
  },
  {
    // Existing path that is not the agent run dir → "invalid hook destination".
    name: "session-hook-elsewhere",
    argv: ["_session-hook", "{{PACER_HOME}}"],
    home: "runs",
    service: "none",
    env: {
      PACER_RUN_DIR: "{{PACER_HOME}}/runs/t-20261130-091103-abcd/1",
      PACER_REPORT_TOKEN: "owned-token",
    },
  },
];
import type { CliCase } from "../../cli";

/** Host and executor local validation paths that need no service. */
export const cases: CliCase[] = [
  { name: "host-usage", argv: ["host", "bogus"], home: "basic", service: "none" },
  { name: "executor-models-usage", argv: ["executor", "models"], home: "basic", service: "none" },
  {
    name: "executor-set-bad-enabled",
    argv: ["executor", "set", "codex", "--enabled", "maybe"],
    home: "basic",
    service: "none",
  },
];

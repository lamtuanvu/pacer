import type { CliCase } from "../../cli";

/**
 * M3 B10-4 native admin commands (install, uninstall, integrations, setup,
 * init, service, update, orca, bench, account, runner, config, doctor,
 * strategy, plugin and the --pacer-* desktop flags).
 *
 * Cases are local argument-validation / refusal paths (exit 2) that need no
 * service, or op-backed reads against the fake service with declared ops so the
 * recorder is deterministic.
 */
export const cases: CliCase[] = [
  // install / uninstall / integrations refusals (plan3.ts)
  {
    name: "install-executor",
    argv: ["install", "claude-code"],
    env: { PACER_ROLE: "executor" },
    home: "basic",
    service: "none",
  },
  { name: "install-unknown", argv: ["install", "nope"], home: "basic", service: "none" },
  {
    name: "install-both-mcp",
    argv: ["install", "claude-code", "--mcp", "--no-mcp"],
    home: "basic",
    service: "none",
  },
  { name: "uninstall-unknown", argv: ["uninstall", "nope"], home: "basic", service: "none" },
  { name: "integrations-usage", argv: ["integrations", "run"], home: "basic", service: "none" },

  // setup / init
  { name: "init-unknown", argv: ["init", "bogus"], home: "basic", service: "none" },

  // orca / bench local validation
  { name: "orca-usage", argv: ["orca", "run"], home: "basic", service: "none" },
  { name: "bench-unknown-flag", argv: ["bench", "--bogus"], home: "basic", service: "none" },

  // desktop flags with arguments (src/cli.ts)
  { name: "identity-arg", argv: ["--pacer-identity", "x"], home: "basic", service: "none" },
  {
    name: "native-transport-arg",
    argv: ["--pacer-native-transport-test", "x"],
    home: "basic",
    service: "none",
  },
];
// Tool and command calls through the native process owner (`PACER_HOST_SOCKET`): Core checks the same limits there.
import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import { callPluginTool, runPluginCommand } from "../src/plugins/tool-call";
import { readTask } from "../src/tasks/store";
import { EXAMPLE, executor, ODD, toolsHome } from "./fixtures/plugin-tools";
import { relayOwner } from "./fixtures/native-owner-relay";

test("calls through the native owner carry the caller, its folder and the result limits", async () => {
  const ctx = await toolsHome(), socket = join(ctx.pacerHome, "run", "host.sock");
  mkdirSync(join(ctx.pacerHome, "run"), { recursive: true, mode: 0o700 });
  ctx.env.PACER_HOST_SOCKET = socket;
  const relay = await relayOwner(socket);
  try {
    const task = executor(ctx), caller = { kind: "executor", taskId: task.id, workdir: task.worktree } as const;
    writeFileSync(join(task.worktree, "who"), "this task");
    expect(readTask(ctx, task.id)?.worktree).toBe(task.worktree);
    expect((await callPluginTool(ctx, EXAMPLE, "read-file", { path: "who" }, caller))).toEqual({ content: [{ type: "text", text: "this task" }], isError: false });
    expect((await callPluginTool(ctx, EXAMPLE, "read-file", { path: ".git/config" }, caller)).isError).toBe(true);
    expect((await callPluginTool(ctx, EXAMPLE, "read-file", { path: "who" }, { kind: "user" })).isError).toBe(true);
    expect(JSON.parse((await callPluginTool(ctx, ODD, "caller", {}, caller)).content[0]!.text)).toEqual(caller);
    for (const tool of ["big", "malformed", "refuse"]) expect((await callPluginTool(ctx, ODD, tool, {}, caller)).isError).toBe(true);
    const hung = await callPluginTool(ctx, ODD, "hang", {}, caller, { deadlineMs: 1500 });
    expect(hung.content[0]!.text).toContain("plugin_timeout");
    expect(await runPluginCommand(ctx, EXAMPLE, "echo", ["a", "b"], undefined, caller)).toEqual({ stdout: "a\nb\n", stderr: "", exitCode: 0 });
    await expect(runPluginCommand(ctx, ODD, "malformed", [], undefined, caller)).rejects.toMatchObject({ code: "plugin_refused" });
    expect(pluginRegistry(ctx).list(ctx).find(plugin => plugin.id === ODD)?.pid).toBeNull();
  } finally {
    await relay.close();
    await shutdownPlugins(ctx);
  }
}, 60_000);

import { canvasCheck, commandRun, mcpToolCall, workflowDefinitions, type Handler, type HostClient } from "@pacer/plugin";
import { check, checkForHost } from "./tools/check";
import { critiqueRubric } from "./tools/critique-rubric";
import { handoff } from "./tools/handoff";
import { systemInit } from "./tools/system-init";
import { systemRead } from "./tools/system-read";
import { verify } from "./tools/verify";
import { manifest } from "./manifest";
import { pageAfter } from "./workflows";

export { manifest } from "./manifest";

const NOT_YET = "The design tools are not available in this build yet.";
const text = (value: string, isError = false) => ({ content: [{ type: "text" as const, text: value }], isError });

/** The tools of this build; the others say they are not available yet . */
const TOOLS: Record<string, (input: Record<string, unknown>, host: HostClient) => Promise<unknown>> = {
  "system-read": systemRead,
  "system-init": systemInit,
  "check": check,
  "critique-rubric": critiqueRubric,
  "handoff": handoff,
  "verify": verify,
};

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** `--project X --mode Y --from Z --force` as the tools' input. */
export function inputOfArgv(argv: readonly string[]): Record<string, unknown> {
  const input: Record<string, unknown> = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    const [flag, joined] = arg.startsWith("--") ? [arg.slice(2).split("=", 1)[0]!, arg.includes("=") ? arg.slice(arg.indexOf("=") + 1) : undefined] : [undefined, undefined];
    if (flag === undefined || !["project", "mode", "from", "force", "board", "boards", "url", "theme", "viewport", "run", "view"].includes(flag)) throw new Error(`unexpected argument ${JSON.stringify(arg)}; flags are --project, --board, --boards, --url, --theme, --viewport, --run, --view, --mode, --from and --force`);
    if (Object.hasOwn(input, flag)) throw new Error(`--${flag} is given twice`);
    if (flag === "force") { input.force = joined === undefined ? true : joined === "true"; continue; }
    const value = joined ?? argv[++i];
    if (value === undefined) throw new Error(`--${flag} needs a value`);
    if (flag === "viewport") {
      const m = /^(\d+)x(\d+)$/.exec(value);
      if (!m) throw new Error("--viewport is <width>x<height>, for example 390x844");
      input.viewport = { w: Number(m[1]), h: Number(m[2]) };
      continue;
    }
    input[flag] = flag === "boards" ? value.split(",").map(b => b.trim()).filter(Boolean) : value;
  }
  return input;
}

async function run(name: string, input: Record<string, unknown>, host: HostClient): Promise<{ ok: true; text: string } | { ok: false; text: string }> {
  const tool = TOOLS[name];
  if (!tool) return { ok: false, text: NOT_YET };
  try { return { ok: true, text: JSON.stringify(await tool(input, host), null, 2) }; }
  catch (error) { return { ok: false, text: message(error) }; }
}

export const handlers: Record<string, Handler> = {
  ...workflowDefinitions(params => {
    const resolved = pageAfter(params.after);
    if (!resolved) return { workflows: [] };
    const { page, next } = resolved;
    return { workflows: [{ name: page.name, version: page.version, source: page.source, prompts: page.prompts }], ...(next ? { next } : {}) };
  }),
  ...mcpToolCall(async (params, _signal, host) => {
    const input = typeof params.input === "object" && params.input !== null && !Array.isArray(params.input) ? params.input as Record<string, unknown> : {};
    const result = await run(params.name, input, host);
    return text(result.text, !result.ok);
  }),
  ...commandRun(async (params, _signal, host) => {
    let input: Record<string, unknown>;
    try { input = inputOfArgv(params.argv); } catch (error) { return { stdout: "", stderr: `${message(error)}\n`, exitCode: 2 }; }
    const result = await run(params.name, input, host);
    return result.ok ? { stdout: `${result.text}\n`, stderr: "", exitCode: 0 } : { stdout: "", stderr: `${result.text}\n`, exitCode: 1 };
  }),
  // A check that cannot read the board throws: the host then says it failed, and a board is never reported clean by a checker that checked nothing.
  ...canvasCheck(async (params, _signal, host) => ({ findings: (await checkForHost(params, host)).map(f => ({ ...f, message: f.message.slice(0, 500) })) })),
};

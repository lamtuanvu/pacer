import { render } from "preact";
import { AssistantSettingsSection } from "../../app/src/screens/settings/AssistantSettings";
import { TaskContext } from "../../app/src/screens/task-shared";
import { ApiError } from "../../app/src/data/api";
import { initialState } from "../../app/src/data/store";
import { assistantEntry } from "../../app/src/shell/assistant-entry";
import { DensityContext } from "../../app/src/ds/Density";

// Browser fixture for Settings › Assistant: stubbed candidates with a pacer and an unchecked executor row.
const w = window as any;
w.settingsCalls = [] as unknown[];
w.selftestCalls = [] as unknown[];
w.entryRequests = [] as unknown[];
assistantEntry.listen(request => w.entryRequests.push(request));
const caps = (models: string, liveTools: boolean) => ({ liveTools, resume: true, contextUsage: false, models });
// `?already-executor` starts with the executor backend saved so Save must not re-prompt.
// `?auth-fail` keeps the Claude Code row unchecked and makes selftest return an auth failure.
const alreadyExecutor = location.search.includes("already-executor");
const authFail = location.search.includes("auth-fail");
w.assistantSettings = alreadyExecutor
  ? { rev: 2, account: "oc", backend: "executor", runner: null, limits: { turnsPerDay: 50 }, retention: { days: 30 } }
  : authFail
    ? { rev: 2, account: "claude-auth", backend: "executor", runner: null, limits: { turnsPerDay: 50 }, retention: { days: 30 } }
    : { rev: 2, account: null, backend: "pacer", runner: null, limits: { turnsPerDay: 50 }, retention: { days: 30 } };
w.candidates = {
  accounts: [
    { account: "localmodel", backend: "pacer", available: true, liveTools: true, models: [{ id: "qwen", name: "Qwen" }], capabilities: caps("configured", true), runners: [{ id: "opencode#localmodel", model: "qwen" }, { id: "opencode#big", model: "qwen-big" }], isPlanner: false },
    {
      account: "oc", backend: "executor", cli: "opencode",
      available: alreadyExecutor,
      liveTools: alreadyExecutor,
      ...(alreadyExecutor ? {} : { reason: "oc has not passed the ask-mode check yet." }),
      capabilities: caps("none", alreadyExecutor), models: [{ id: "glm", name: "GLM" }], runners: [{ id: "opencode#oc", model: "glm" }], isPlanner: false,
    },
    {
      account: "claude-digest", backend: "executor", cli: "claude-code",
      available: true, liveTools: false, capabilities: caps("reported", false),
      models: [{ id: "sonnet", name: "Sonnet" }], runners: [{ id: "claude#claude-digest", model: "sonnet" }], isPlanner: false,
    },
    ...(authFail ? [{
      account: "claude-auth", backend: "executor" as const, cli: "claude-code" as const,
      available: false, liveTools: false,
      reason: "claude-auth failed the ask-mode check: Failed to authenticate: this login reached its time limit and cannot be renewed",
      models: [{ id: "sonnet", name: "Sonnet" }], runners: [{ id: "claude#claude-auth", model: "sonnet" }], isPlanner: false,
    }] : []),
  ],
  reads: [
    "Counts, attention items, the pacing mode and whether delegation is paused.",
    "Titles, states, executors and times of tasks, with their decisions, attempts and review state.",
  ],
};
w.assistantToday = { available: false, today: { turns: 0, input: 0, output: 0 } };
w.authReason = "Failed to authenticate: this login reached its time limit and cannot be renewed";

const api = {
  async call(op: string, params: unknown) {
    if (op === "assistant.settings.get") return w.assistantSettings;
    if (op === "assistant.settings.set") {
      w.settingsCalls.push(params);
      const { expect_rev, limits, retention, ...next } = params as { account?: string | null; backend?: string; runner?: string | null; model?: string | null; expect_rev: number; limits?: { turnsPerDay: number }; retention?: { days: number } };
      if (expect_rev !== w.assistantSettings.rev) throw new ApiError("conflict", "Assistant settings changed since you loaded them.", "Reload the settings and try again.");
      w.assistantSettings = {
        ...w.assistantSettings,
        rev: w.assistantSettings.rev + 1,
        ...next,
        limits: { ...w.assistantSettings.limits, ...limits },
        retention: { ...w.assistantSettings.retention, ...retention },
      };
      return w.assistantSettings;
    }
    if (op === "assistant.candidates") return w.candidates;
    if (op === "assistant.status") return w.assistantToday;
    if (op === "assistant.selftest") {
      w.selftestCalls.push(params);
      const account = (params as { account: string }).account;
      if (authFail) {
        return { passed: false, reason: w.authReason };
      }
      w.candidates = {
        ...w.candidates,
        accounts: w.candidates.accounts.map((row: { account: string; backend: string }) =>
          row.account === account && row.backend === "executor"
            ? { ...row, available: true, liveTools: true, reason: undefined }
            : row),
      };
      return { passed: true };
    }
    if (op === "assistant.delete") return {};
    return {};
  },
  hello: async () => ({}),
  snapshot: async () => ({}),
};

render(
  <DensityContext.Provider value="compact">
    <TaskContext.Provider value={{ api: api as any, state: { ...initialState(), connected: true } }}>
      <div className="u3-settings" id="settings-root"><AssistantSettingsSection /></div>
    </TaskContext.Provider>
  </DensityContext.Provider>,
  document.getElementById("app")!,
);

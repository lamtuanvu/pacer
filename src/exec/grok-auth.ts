import { spawn } from "node:child_process";

/** Authenticate over ACP without creating a session, granting tools or transmitting a task. */
export function grokAcpAuthenticated(path: string, cwd: string, env: NodeJS.ProcessEnv): Promise<boolean> {
  return new Promise(resolve => {
    const child = spawn(path, ["agent", "stdio"], { cwd, env, stdio: ["pipe", "pipe", "ignore"] });
    const deadline = setTimeout(() => finish(false), 5000);
    let settled = false, buffered = "", received = 0, expected = 1;
    function finish(ok: boolean) {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      child.kill("SIGKILL");
      resolve(ok);
    }
    function request(id: number, method: string, params: unknown) {
      child.stdin.write(JSON.stringify({jsonrpc:"2.0", id, method, params}) + "\n");
    }
    child.once("error", () => finish(false));
    child.once("close", () => finish(false));
    child.stdin.on("error", () => finish(false));
    child.stdout.setEncoding("utf8").on("data", (chunk: string) => {
      received += Buffer.byteLength(chunk);
      if (received > 64 * 1024) return finish(false);
      buffered += chunk;
      let newline;
      while (!settled && (newline = buffered.indexOf("\n")) >= 0) {
        const line = buffered.slice(0, newline);
        buffered = buffered.slice(newline + 1);
        try {
          const message = JSON.parse(line);
          if (message.jsonrpc !== "2.0" || message.id !== expected || message.method) continue;
          if (message.error || !message.result || typeof message.result !== "object") return finish(false);
          if (expected === 2) return finish(true);
          const methods = message.result.authMethods.map((method: {id:string}) => method.id);
          const methodId = env.XAI_API_KEY && methods.includes("xai.api_key") ? "xai.api_key" : "cached_token";
          if (!methods.includes(methodId)) return finish(false);
          expected = 2;
          request(2, "authenticate", {methodId, _meta:{headless:true}});
        } catch { return finish(false); }
      }
    });
    request(1, "initialize", {protocolVersion:1, clientCapabilities:{}});
  });
}

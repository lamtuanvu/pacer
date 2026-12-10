/**
 * The inline check before a design run (and while one waits): "Claude Code needs a one-time check [Verify now]", the result in
 * words, and Connect when the account's hooks are missing. Nothing here starts work; Verify runs a short check of the agent.
 */
import { useState } from "preact/hooks";
import { Button, ButtonLink } from "../../ds/Button";
import { CONNECT_HREF, DISPATCHER_HREF, verifyControl, type Readiness } from "../../data/control-check";
import { Disclosure } from "../../ds/Controls";
import { executorLabel } from "../../../../src/view-model/words";
import { Glyph } from "./Glyph";
import { SEVERITY_WORDS } from "./findings-model";

type Caller = { call<T>(op: string, params?: unknown): Promise<T> };

export function ControlCheck({ api, repo, readiness, onVerified, compact = false }: {
  api: Caller; repo: string; readiness: Readiness; onVerified: () => void; compact?: boolean;
}) {
  const [phase, setPhase] = useState<{ name: "idle" } | { name: "checking" } | { name: "failed"; text: string; action: "connect" | "retry"; detail?: string }>({ name: "idle" });
  if (readiness.state === "ready" || readiness.state === "unknown") return null;
  if (readiness.state === "unavailable") return <div className="cv-notice cv-notice--warn" role="status" data-control-check="unavailable">
    <Glyph d={SEVERITY_WORDS.warn.glyph} /><span className="cv-notice__text"><span>{readiness.text}</span>
      <span><ButtonLink size="sm" href={DISPATCHER_HREF}>Open Dispatcher settings</ButtonLink></span></span></div>;
  const runner = readiness.runner;
  const verify = async () => {
    setPhase({ name: "checking" });
    const result = await verifyControl(api, repo, runner);
    if (result.ok) { setPhase({ name: "idle" }); onVerified(); return; }
    setPhase({ name: "failed", text: result.text, action: result.action, ...(result.detail ? { detail: result.detail } : {}) });
  };
  const failed = phase.name === "failed" ? phase : null;
  return <div className={`cv-notice ${failed ? "cv-notice--bad" : "cv-notice--warn"}${compact ? " cv-notice--compact" : ""}`} role="status" data-control-check={failed ? "failed" : "needs-check"}>
    <Glyph d={(failed ? SEVERITY_WORDS.block : SEVERITY_WORDS.warn).glyph} />
    <span className="cv-notice__text">
      <span>{failed ? failed.text : phase.name === "checking" ? `Checking ${executorLabel(runner)}… this takes a few seconds and uses a little of its quota.` : readiness.text}</span>
      <span className="cv-notice__actions">
        {failed?.action === "connect" && <ButtonLink size="sm" href={CONNECT_HREF}>Connect</ButtonLink>}
        <Button size="sm" busy={phase.name === "checking"} onClick={() => void verify()}>{failed ? "Try again" : "Verify now"}</Button>
        {/* Never a dead end: another agent may be the one to verify. */}
        <ButtonLink size="sm" variant="quiet" href={DISPATCHER_HREF}>Choose another agent</ButtonLink>
      </span>
      {failed?.detail && <Disclosure summary="Details"><code className="cv-mono">{failed.detail}</code></Disclosure>}
    </span>
  </div>;
}

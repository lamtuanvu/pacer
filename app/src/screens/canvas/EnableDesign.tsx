/** The consent screen for a canvas kind (board CanvasEnable): what turning it on does, in three effects, before the one primary action. */
import { useEffect, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { Dialog } from "../../ds/Dialog";
import { Disclosure } from "../../ds/Controls";
import type { KindInfo, KindPreview } from "../../data/canvas";
import { Glyph } from "./Glyph";
import { SEVERITY_WORDS } from "./findings-model";

/** A capability in plain words; one the app has no words for shows its name only. */
const CAPABILITY_WORDS: Record<string, string> = {
  "canvas.projects": "reach your registered canvas project folders and the design system sources they link",
  "fs.tree": "read and write the files inside the folders it is given",
};
/** Paths are shown with ~ so nothing the screen says holds a machine's home folder. */
export const tilde = (path: string): string => path.replace(/^(?:\/Users|\/home)\/[^/]+(?=\/|$)/, "~");
const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
/** The first line of a failure is what failed. */
const firstLine = (text: string) => text.split("\n")[0]!.trim();

type Phase = "reading" | "ready" | "applying" | "failed" | "unreadable";

/** The permissions the plain words of effect 1 describe; any other is listed openly instead. */
const KNOWN_REACH = ["canvas.projects", "fs.tree"];

export function EnableDesign({ kind, preview, enable, onClose, narrow }: {
  kind: Pick<KindInfo, "kind" | "title" | "plugin">;
  preview: (kind: string) => Promise<KindPreview>;
  enable: (kind: string) => Promise<void>;
  /** `closed` leaves a failed attempt without claiming that nothing changed. */
  onClose: (result: "cancelled" | "done" | "closed") => void;
  narrow: boolean;
}) {
  const [phase, setPhase] = useState<Phase>("reading");
  const [will, setWill] = useState<KindPreview["will"] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  // Nothing is changed by reading what it would do.
  useEffect(() => {
    let active = true;
    setPhase("reading"); setProblem(null);
    preview(kind.kind).then(p => { if (active) { setWill(p.will); setPhase("ready"); } },
      (e: unknown) => { if (active) { setProblem(e instanceof Error ? e.message : String(e)); setPhase("unreadable"); } });
    return () => { active = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once per attempt
  }, [kind.kind, attempt]);
  const apply = async () => {
    setPhase("applying"); setProblem(null);
    try { await enable(kind.kind); onClose("done"); }
    catch (e) { setProblem(e instanceof Error ? e.message : String(e)); setPhase("failed"); }
  };
  const applying = phase === "applying";
  const title = `Turn on ${kind.title}`;
  // Escape cancels while the dialog is idle; while it applies it does nothing, and the status text says why.
  const close = () => { if (!applying) onClose("cancelled"); };
  const harnesses = will?.harnessFiles ?? [];
  return <Dialog title={title} close={close} showClose={false} sheet={narrow}>
    <div className="cv-enable">
      <p className="cv-cap">One step. Nothing changes until you confirm. This is what will happen:</p>
      {phase === "failed" && problem && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} />
        <span className="cv-notice__text"><strong>Not turned on</strong><span>{firstLine(problem)}</span><span>Anything already applied stays in place; Try again finishes the rest.</span></span></div>}
      {phase === "unreadable" && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} />
        <span className="cv-notice__text"><strong>This could not be read</strong><span>{problem}</span></span></div>}
      {phase === "reading" && <p className="cv-cap" role="status">Reading what {kind.title} will do…</p>}
      {will && <>
        <ol className="cv-effects">
          <li className="cv-effect"><span className="cv-effect__n" aria-hidden="true">1</span>
            <div className="cv-effect__body"><strong>Agents can draw boards and check them</strong>
              {will.capabilities.every(c => KNOWN_REACH.includes(c))
                ? <span>{kind.title} reads and writes only your canvas project folders, and only reads the design system files they point at. To check a screen it can open pages served on this computer.</span>
                : <span>{kind.title} is granted these permissions: {will.capabilities.map(c => CAPABILITY_WORDS[c] ?? c).join("; ")}.</span>}
            </div></li>
          <li className="cv-effect"><span className="cv-effect__n" aria-hidden="true">2</span>
            <div className="cv-effect__body"><strong>Your planner gets {kind.title.toLowerCase()} tools</strong>
              <span>New planner sessions can use {plural(will.tools.length, "design tool", "design tools")} and {plural(will.commands.length, "command", "commands")}. Sessions already open are not changed.</span>
            </div></li>
          <li className="cv-effect"><span className="cv-effect__n" aria-hidden="true">3</span>
            <div className="cv-effect__body">
              <strong>{harnesses.length ? `The ${kind.title.toLowerCase()} guide is added to ${harnesses.map(h => h.harness).join(", ")}` : `The ${kind.title.toLowerCase()} guide is added to your agents`}</strong>
              <span>{harnesses.length ? "One instruction file each, so agents know how to draw boards." : "No agent is connected yet; the guide is added when you connect one."}</span>
            </div></li>
        </ol>
        <Disclosure summary="Details: the exact permissions, tools and files">
          <div className="cv-reach">
            <span className="cv-label">Plugin and permissions</span>
            <span><code className="cv-mono">{kind.plugin}</code></span>
            {[...will.capabilities].sort((a, b) => Object.keys(CAPABILITY_WORDS).indexOf(a) - Object.keys(CAPABILITY_WORDS).indexOf(b)).map(c => <span key={c} className="cv-effect__cap"><code className="cv-mono cv-chip">{c}</code>{CAPABILITY_WORDS[c] && <span>{CAPABILITY_WORDS[c]}</span>}</span>)}
            <span className="cv-label">Planner tools</span>
            <span className="cv-chips">{will.tools.map(t => <code key={t} className="cv-mono cv-chip">{t}</code>)}</span>
            <span className="cv-label">Commands</span>
            <span className="cv-chips">{will.commands.map(c => <code key={c} className="cv-mono cv-chip">{c}</code>)}</span>
            {harnesses.length > 0 && <><span className="cv-label">Files written</span>
              {harnesses.map(h => <span key={h.harness} className="cv-harness"><span className="cv-label">{h.harness}</span><code className="cv-mono">{tilde(h.file)}</code></span>)}</>}
            <span className="cv-label">Where its tools can reach</span>
            <span className="cv-cap">{will.folders.note}</span>
            {will.folders.projects.map(f => <code key={f} className="cv-mono">{tilde(f)}</code>)}
            {will.folders.linkedSources.map(f => <code key={f} className="cv-mono">{tilde(f)} (linked source)</code>)}
          </div>
        </Disclosure>
        <p className="cv-cap">Turn it off any time with Turn off {kind.title} in the canvas toolbar. That undoes all three.</p>
      </>}
      {applying && <p className="cv-cap" role="status">Turning on: enabling the plugin, opting in tools, installing the skill</p>}
      <div className="cv-enable__actions">
        {phase === "failed" || phase === "unreadable"
          ? <><Button data-autofocus="" onClick={() => onClose("closed")}>Close</Button>
            <Button variant="primary" onClick={() => phase === "failed" ? void apply() : setAttempt(n => n + 1)}>Try again</Button></>
          : <><Button data-autofocus="" disabled={applying} onClick={close}>Cancel</Button>
            <Button variant="primary" busy={applying} disabled={phase === "reading"} onClick={() => void apply()}>{applying ? "Turning on…" : title}</Button></>}
      </div>
    </div>
  </Dialog>;
}

/** The way back (board CanvasEnable promises it): what turning a kind off does, asked before it is done. */
export function DisableDesign({ kind, disable, onClose, narrow }: {
  kind: Pick<KindInfo, "kind" | "title">;
  disable: (kind: string) => Promise<void>;
  onClose: (result: "cancelled" | "done" | "closed") => void;
  narrow: boolean;
}) {
  const [phase, setPhase] = useState<"ready" | "applying" | "failed">("ready");
  const [problem, setProblem] = useState<string | null>(null);
  const apply = async () => {
    setPhase("applying"); setProblem(null);
    try { await disable(kind.kind); onClose("done"); }
    catch (e) { setProblem(e instanceof Error ? e.message : String(e)); setPhase("failed"); }
  };
  const applying = phase === "applying";
  const title = `Turn off ${kind.title}`;
  return <Dialog title={title} close={() => { if (!applying) onClose("cancelled"); }} showClose={false} sheet={narrow}>
    <div className="cv-enable">
      <p className="cv-cap">One step. Nothing changes until you confirm. This is what will happen:</p>
      {phase === "failed" && problem && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} />
        <span className="cv-notice__text"><strong>Not turned off</strong><span>{firstLine(problem)}</span><span>Anything already undone stays undone; Try again finishes the rest.</span></span></div>}
      <ol className="cv-effects">
        <li className="cv-effect"><span className="cv-effect__n" aria-hidden="true">1</span>
          <div className="cv-effect__body"><strong>Planner sessions stop listing its tools</strong><span>New planner sessions no longer list its tools or commands.</span></div></li>
        <li className="cv-effect"><span className="cv-effect__n" aria-hidden="true">2</span>
          <div className="cv-effect__body"><strong>The plugin is disabled</strong><span>Its checks stop, and no board is held back by it.</span></div></li>
        <li className="cv-effect"><span className="cv-effect__n" aria-hidden="true">3</span>
          <div className="cv-effect__body"><strong>The skill is removed from connected harnesses</strong><span>A skill file you edited is left in place.</span></div></li>
      </ol>
      {applying && <p className="cv-cap" role="status">Turning off: removing the tools, disabling the plugin, removing the skill</p>}
      <div className="cv-enable__actions">
        {phase === "failed"
          ? <><Button data-autofocus="" onClick={() => onClose("closed")}>Close</Button><Button variant="primary" onClick={() => void apply()}>Try again</Button></>
          : <><Button data-autofocus="" disabled={applying} onClick={() => onClose("cancelled")}>Cancel</Button>
            <Button variant="primary" busy={applying} onClick={() => void apply()}>{applying ? "Turning off…" : title}</Button></>}
      </div>
    </div>
  </Dialog>;
}

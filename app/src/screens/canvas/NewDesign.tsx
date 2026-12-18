/** The New design dialog (board CanvasNewDesign): a brief, a repository, an optional name and a variant count, then one start. A person's action only; the service picks the folder. */
import { useRef, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { TextArea, TextInput, Field } from "../../ds/Controls";
import { Dialog } from "../../ds/Dialog";
import { SegmentedControl } from "../../ds/Patterns";
import type { KindInfo, StartedRun, StartParams } from "../../data/canvas";
import { Glyph } from "./Glyph";
import { SEVERITY_WORDS } from "./findings-model";
import { tilde } from "./EnableDesign";

export interface NewDesignDraft { brief: string; repo: string; title: string; variants: number }
export const blankDraft: NewDesignDraft = { brief: "", repo: "", title: "", variants: 2 };
export type NewDesignResult = { started: StartedRun; folder: string } | "cancelled" | "turn-on";
export interface RepoChoice { path: string; label: string; unreachable?: boolean }

/** The variant counts the kind offers, in order; a service that does not say offers 1 to 3. */
export const variantCounts = (kind: Pick<KindInfo, "startVariants">): number[] => {
  const counts = Object.keys(kind.startVariants ?? {}).map(Number).filter(n => Number.isInteger(n) && n > 0).sort((a, b) => a - b);
  return counts.length ? counts : [1, 2, 3];
};
const listWords = (counts: number[]) => counts.length < 2 ? String(counts[0] ?? "") : `${counts.slice(0, -1).join(", ")} or ${counts.at(-1)}`;

/** The folder name the service will pick for a title: lowercase, other characters become `-`, at most 48 characters (a preview; the service decides). */
export function slugPreview(text: string): string {
  return text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 48).replace(/-+$/g, "");
}
const firstLine = (text: string) => text.split("\n")[0]!.trim().slice(0, 120);

/** The folder this start would get among folders already known, and what to say about it. */
export function folderPreview(kind: string, draft: Pick<NewDesignDraft, "brief" | "title">, taken: readonly string[]): { folder: string | null; note: string } {
  const slug = slugPreview(draft.title.trim() || firstLine(draft.brief));
  if (!slug) return { folder: null, note: "The folder is named from the first line of the brief." };
  const base = `${kind}/${slug}/`;
  let folder = base;
  for (let n = 2; taken.includes(folder); n++) folder = `${kind}/${slug.slice(0, 48 - String(n).length - 1).replace(/-+$/g, "")}-${n}/`;
  return { folder, note: folder === base ? "Each run gets its own folder." : `${base} is taken, so this run gets -${folder.match(/-(\d+)\/$/)![1]}.` };
}

type Phase = { name: "idle" } | { name: "starting" } | { name: "failed"; message: string; answered: boolean } | { name: "off" };
const errorOf = (e: unknown): { message: string; code?: string } => {
  const code = typeof (e as { code?: unknown })?.code === "string" ? (e as { code: string }).code : undefined;
  return { message: e instanceof Error ? e.message : String(e), ...(code ? { code } : {}) };
};

export function NewDesign({ kind, repos, taken, draft, onDraft, start, onClose, narrow }: {
  kind: Pick<KindInfo, "kind" | "title" | "enabled" | "startVariants">;
  repos: readonly RepoChoice[];
  /** Project folders already known (`design/signup-flow/`), so the preview can say a name is taken. */
  taken: readonly string[];
  draft: NewDesignDraft;
  onDraft: (draft: NewDesignDraft) => void;
  start: (params: StartParams) => Promise<StartedRun>;
  onClose: (result: NewDesignResult) => void;
  narrow: boolean;
}) {
  const [phase, setPhase] = useState<Phase>(kind.enabled ? { name: "idle" } : { name: "off" });
  const [touched, setTouched] = useState(false);
  const submitting = useRef(false);
  const counts = variantCounts(kind);
  const blank = !draft.brief.trim();
  const starting = phase.name === "starting";
  const off = phase.name === "off";
  const repo = repos.find(r => r.path === draft.repo) ?? null;
  const briefError = touched && blank ? "Write a brief to start." : undefined;
  const { folder, note } = folderPreview(kind.kind, draft, taken);
  const set = (patch: Partial<NewDesignDraft>) => onDraft({ ...draft, ...patch });
  const submit = async (e?: Event) => {
    e?.preventDefault();
    if (blank) { setTouched(true); return; }
    if (starting || off || !repo || submitting.current) return;
    submitting.current = true;
    setPhase({ name: "starting" });
    try {
      const params: StartParams = { kind: kind.kind, repo: repo.path, brief: draft.brief.trim(), inputs: { variants: draft.variants }, ...(draft.title.trim() ? { title: draft.title.trim() } : {}) };
      const started = await start(params);
      onClose({ started, folder: started.project_path });
    } catch (err) {
      const { message, code } = errorOf(err);
      // "Nothing was created" is said only for refusals the service makes before it writes anything.
      setPhase(code === "not_allowed" && /^Turn on /i.test(message) ? { name: "off" } : { name: "failed", message, answered: code !== undefined && ["not_allowed", "invalid_input", "not_found"].includes(code) });
    } finally { submitting.current = false; }
  };
  const status = starting ? "Starting the run. Cancel is off until it has started." : off ? `Turn on ${kind.title} to start.` : blank ? "Write a brief to start."
    : !repo ? "Choose a repository to start." : "Opens the canvas when the run has started.";
  return <Dialog title="New design" close={() => { if (!starting) onClose("cancelled"); }} showClose={narrow} sheet={narrow} fill={narrow}>
    <form className="cv-enable cv-new" onSubmit={e => void submit(e)} noValidate>
      <div className="cv-new__body">
      <p className="cv-cap">Starts a design run in this repository. Agents draw the boards on the canvas; you review them there.</p>
      {off && <div className="cv-notice cv-notice--warn" role="alert"><Glyph d={SEVERITY_WORDS.warn.glyph} />
        <span className="cv-notice__text"><strong>Turn on {kind.title} first</strong><span>{kind.title} is off, so no run was started and nothing was created. Your brief is kept.</span>
          <span><Button type="button" onClick={() => onClose("turn-on")}>Turn on {kind.title}</Button></span></span></div>}
      {phase.name === "failed" && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} />
        <span className="cv-notice__text"><strong>Couldn't start the run</strong>
          <span>{phase.answered ? `${phase.message.split("\n")[0]} Nothing was created. Your brief is kept.` : "The service did not answer. The run may have started: check Runs before you try again. Your brief is kept."}</span></span></div>}
      <Field label={<>Brief <span className="cv-cap">· required</span></>} help="What to design, for whom, and the screens you want. The first line names the folder."
        error={briefError && <><Glyph d={SEVERITY_WORDS.block.glyph} /> {briefError}</>}>
        <TextArea value={draft.brief} rows={4} required aria-required="true" disabled={starting} data-autofocus="" placeholder="Describe what to design: for whom, which screens, what it must do."
          onInput={e => set({ brief: (e.currentTarget as HTMLTextAreaElement).value })} onBlur={() => setTouched(true)} />
      </Field>
      <Field label="Repository" help={repos.length ? undefined : "pacer knows no repository yet. Start a task in one first."}>
        <ChoicePicker variant="repository" required searchable value={repo?.path ?? ""} placeholder="Choose a repository…" disabled={starting}
          options={repos.map(r => ({ value: r.path, label: r.label, description: tilde(r.path), disabled: r.unreachable === true, ...(r.unreachable ? { reason: "Unreachable" } : {}) }))}
          onValueChange={value => set({ repo: value })} />
      </Field>
      <Field label={<>Name <span className="cv-cap">· optional</span></>}>
        <TextInput value={draft.title} maxLength={120} disabled={starting} placeholder="Defaults to the first line of the brief" onInput={e => set({ title: (e.currentTarget as HTMLInputElement).value })} />
      </Field>
      <div className="cv-note" data-folder=""><span className="cv-label">Folder</span>{folder && <code className="cv-mono">{folder}</code>}<span className="cv-cap">{note}</span></div>
      <div className="cv-new__variants">
        <span className="cv-label">Variants</span>
        <SegmentedControl label="Variants" value={String(draft.variants)} disabled={starting} onChange={v => set({ variants: Number(v) })}
          options={counts.map(n => ({ value: String(n), label: <>{draft.variants === n && <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12.500l4.500 4.500L19 7.500" /></svg>}{n}</> }))} />
        <span className="cv-cap">Each variant is a separate agent task and a separate incoming board. {draft.variants} chosen; {listWords(counts)}.</span>
      </div>
      <div className="cv-note" data-design-system=""><span className="cv-label">Design system</span>
        <span>Set up by the run, not chosen here. It links tokens or components your brief points at, or creates a neutral starter. Change it afterwards on the System tab.</span></div>
      </div>
      <div className="cv-enable__actions cv-new__actions">
        <span className="cv-cap cv-new__status" role="status" aria-live="polite">{status}</span>
        <Button type="button" disabled={starting} onClick={() => onClose("cancelled")}>Cancel</Button>
        <Button type="submit" variant="primary" busy={starting} disabled={blank || !repo || off}>{starting ? "Starting…" : phase.name === "failed" ? "Try again" : "Start design run"}</Button>
      </div>
    </form>
  </Dialog>;
}

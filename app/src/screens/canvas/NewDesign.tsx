/**
 * The New design dialog (board CanvasStart, frame 2): a brief, the repository folder, a variant count and, while Design is off, the
 * person's consent to turn it on, then one Start. Start turns Design on (when ticked) and starts the run in one call; the service picks
 * the project folder. Every refusal is said next to the field it is about, and the brief is always kept.
 */
import { useEffect, useRef, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { Checkbox, TextArea, Field } from "../../ds/Controls";
import { Dialog } from "../../ds/Dialog";
import { SegmentedControl } from "../../ds/Patterns";
import type { KindInfo, StartedRun, StartParams } from "../../data/canvas";
import { Glyph } from "./Glyph";
import { SEVERITY_WORDS } from "./findings-model";
import { FolderPicker, type FolderChoice } from "./FolderPicker";
import { ControlCheck } from "./ControlCheck";
import type { Readiness } from "../../data/control-check";

export interface NewDesignDraft { brief: string; repo: string; variants: number; consent: boolean }
export const blankDraft: NewDesignDraft = { brief: "", repo: "", variants: 2, consent: true };
export type NewDesignResult = { started: StartedRun; folder: string; repo: string } | "cancelled";
export type RepoChoice = FolderChoice;

/** The variant counts the kind offers, in order; a service that does not say offers 1 to 3. */
export const variantCounts = (kind: Pick<KindInfo, "startVariants">): number[] => {
  const counts = Object.keys(kind.startVariants ?? {}).map(Number).filter(n => Number.isInteger(n) && n > 0).sort((a, b) => a - b);
  return counts.length ? counts : [1, 2, 3];
};

/** The folder name the service will pick for a title: lowercase, other characters become `-`, at most 48 characters (a preview; the service decides). */
export function slugPreview(text: string): string {
  const full = text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  if (full.length <= 48) return full;
  const cut = full.slice(0, 49), at = cut.lastIndexOf("-");
  return (at > 0 ? cut.slice(0, at) : full.slice(0, 48)).replace(/-+$/g, "");
}

type Failure = { field: "repo" | "consent" | null; message: string; answered: boolean };
type Phase = { name: "idle" } | { name: "starting" } | { name: "failed"; failure: Failure };
const errorOf = (e: unknown): { message: string; code?: string; field?: string } => {
  const x = e as { code?: unknown; data?: { field?: unknown } } | null;
  const code = typeof x?.code === "string" ? x.code : undefined;
  const field = typeof x?.data?.field === "string" ? x.data.field : undefined;
  return { message: e instanceof Error ? e.message : String(e), ...(code ? { code } : {}), ...(field ? { field } : {}) };
};
/** A service answer in the dialog's words: which field it is about, and whether nothing was created. */
export function failureOf(e: unknown, title: string): Failure {
  const { message, code, field } = errorOf(e);
  const answered = code !== undefined && ["not_allowed", "invalid_input", "not_found", "conflict"].includes(code);
  if (field === "repo") return { field: "repo", message: message.split("\n")[0]!, answered };
  if (code === "not_allowed" && /^Turn on /i.test(message)) return { field: "consent", message: `${title} is off. Start turns it on with your consent below.`, answered };
  return { field: null, message: message.split("\n")[0]!, answered };
}

export function NewDesign({ kind, folders, draft, onDraft, start, onClose, narrow, readiness: readReadiness, api }: {
  kind: Pick<KindInfo, "kind" | "title" | "enabled" | "startVariants">;
  folders: readonly FolderChoice[];
  draft: NewDesignDraft;
  onDraft: (draft: NewDesignDraft) => void;
  start: (params: StartParams) => Promise<StartedRun>;
  onClose: (result: NewDesignResult) => void;
  narrow: boolean;
  /** Whether an agent can run the run's checked steps in a folder; absent where the service cannot say. */
  readiness?: ((repo: string) => Promise<Readiness>) | undefined;
  api?: { call<T>(op: string, params?: unknown): Promise<T> } | undefined;
}) {
  const [phase, setPhase] = useState<Phase>({ name: "idle" });
  // The service can say the kind is off while the list said on: the consent is asked for from then on.
  const [askConsent, setAskConsent] = useState(!kind.enabled);
  const [touched, setTouched] = useState(false);
  const submitting = useRef(false);
  // Before Start: can an agent run this run's steps here? A run that no agent may start would only sit in the queue.
  const [ready, setReady] = useState<{ repo: string; value: Readiness } | null>(null);
  const [checkRevision, setCheckRevision] = useState(0);
  useEffect(() => {
    if (!readReadiness || !draft.repo) { setReady(null); return; }
    let active = true;
    void readReadiness(draft.repo).then(value => { if (active) setReady({ repo: draft.repo, value }); });
    return () => { active = false; };
  }, [draft.repo, checkRevision]);
  const readiness: Readiness = ready && ready.repo === draft.repo ? ready.value : { state: "unknown" };
  // Until the answer comes, Start waits too (at most a few seconds: a read that fails or hangs never locks the person out).
  const [slow, setSlow] = useState(false);
  useEffect(() => { setSlow(false); if (!readReadiness || !draft.repo) return; const t = setTimeout(() => setSlow(true), 8000); return () => clearTimeout(t); }, [draft.repo, checkRevision]);
  const checking = !!readReadiness && !!draft.repo && !(ready && ready.repo === draft.repo) && !slow;
  const notReady = readiness.state === "needs-check" || readiness.state === "unavailable" || checking;
  const counts = variantCounts(kind);
  const blank = !draft.brief.trim();
  const starting = phase.name === "starting";
  const failure = phase.name === "failed" ? phase.failure : null;
  const noConsent = askConsent && !draft.consent;
  const briefError = touched && blank ? "Write a brief to start." : undefined;
  const repoError = failure?.field === "repo" ? failure.message : undefined;
  const consentError = failure?.field === "consent" ? failure.message : noConsent && touched ? `${kind.title} stays off, so nothing can start. Tick Turn on ${kind.title} to start.` : undefined;
  const set = (patch: Partial<NewDesignDraft>) => {
    onDraft({ ...draft, ...patch });
    // A change to the field an answer was about clears that answer; the others stay until the next Start.
    if (failure && ((failure.field === "repo" && "repo" in patch) || (failure.field === "consent" && "consent" in patch))) setPhase({ name: "idle" });
  };
  const submit = async (e?: Event) => {
    e?.preventDefault();
    setTouched(true);
    if (blank || starting || !draft.repo || noConsent || notReady || submitting.current) return;
    submitting.current = true;
    setPhase({ name: "starting" });
    try {
      const params: StartParams = { kind: kind.kind, repo: draft.repo, brief: draft.brief.trim(), inputs: { variants: draft.variants }, ...(askConsent && draft.consent ? { enable: true } : {}) };
      const started = await start(params);
      onClose({ started, folder: started.project_path, repo: draft.repo });
    } catch (err) {
      const next = failureOf(err, kind.title);
      if (next.field === "consent") { setAskConsent(true); if (!draft.consent) onDraft({ ...draft, consent: true }); }
      setPhase({ name: "failed", failure: next });
    } finally { submitting.current = false; }
  };
  const status = starting ? `Starting the run${askConsent ? ` and turning ${kind.title} on` : ""}…` : blank ? "Write a brief to start." : !draft.repo ? "Choose a folder to start."
    : noConsent ? `Tick Turn on ${kind.title} to start.` : checking ? "Checking that an agent can run this here…" : readiness.state === "unavailable" ? "No agent can run this here yet; see Dispatcher settings above."
    : readiness.state === "needs-check" ? "Verify an agent above to start." : "The canvas opens on the new project at once.";
  return <Dialog title="New design" close={() => { if (!starting) onClose("cancelled"); }} showClose sheet={narrow} fill={narrow}>
    <form className="cv-enable cv-new" onSubmit={e => void submit(e)} noValidate>
      <div className="cv-new__body">
      {failure && failure.field === null && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} />
        <span className="cv-notice__text"><strong>Couldn't start the run</strong>
          <span>{failure.answered ? `${failure.message} Nothing was created. Your brief is kept.` : "The service did not answer. The run may have started: check Runs before you try again. Your brief is kept."}</span></span></div>}
      <Field label="Brief" help="What to design, for whom, and the screens you want."
        error={briefError && <><Glyph d={SEVERITY_WORDS.block.glyph} /> {briefError}</>}>
        <TextArea value={draft.brief} rows={3} required aria-required="true" disabled={starting} data-autofocus="" placeholder="A pricing page with three plans and a comparison table. Friendly, not corporate."
          onInput={e => set({ brief: (e.currentTarget as HTMLTextAreaElement).value })} onBlur={() => setTouched(true)} />
      </Field>
      <div className="pc-field field cv-new__repo">
        <label htmlFor="cv-new-repo">Repository</label>
        <FolderPicker id="cv-new-repo" value={draft.repo} folders={folders} disabled={starting} invalid={!!repoError} describedBy={repoError ? "cv-new-repo-error" : "cv-new-repo-help"} onChange={repo => set({ repo })} />
        {repoError ? <small id="cv-new-repo-error" className="pc-field__error" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} /> {repoError} Choose another folder, or paste its path.</small>
          : <small id="cv-new-repo-help">{folders.length ? "A git repository. pacer adds it to your repositories when you choose it." : "Paste the full path of a git repository. pacer adds it to your repositories when you choose it."}</small>}
      </div>
      {api && draft.repo && <ControlCheck api={api} repo={draft.repo} readiness={readiness} onVerified={() => setCheckRevision(n => n + 1)} />}
      <div className="cv-new__variants">
        <span className="cv-new__variants-label"><span className="cv-label">Variants</span><span className="cv-cap">· how many different takes to draw</span></span>
        <SegmentedControl label="Variants" value={String(draft.variants)} disabled={starting} onChange={v => set({ variants: Number(v) })}
          options={counts.map(n => ({ value: String(n), label: String(n) }))} />
      </div>
      {askConsent && <div className={`cv-consent${consentError ? " cv-consent--error" : ""}`}>
        <Checkbox checked={draft.consent} disabled={starting} onChange={e => set({ consent: (e.currentTarget as HTMLInputElement).checked })}
          aria-describedby={consentError ? "cv-consent-error" : undefined}
          label={<strong>Turn on {kind.title}</strong>}
          help={`Lets agents draw boards and run design checks. It turns on the ${kind.title.toLowerCase()} plugin for pacer, gives planner sessions its tools and installs its skill in connected harnesses. You can turn it off from the canvas toolbar.`} />
        {consentError && <small id="cv-consent-error" className="pc-field__error" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} /> {consentError}</small>}
      </div>}
      </div>
      <div className="cv-enable__actions cv-new__actions">
        <span className="cv-cap cv-new__status" role="status" aria-live="polite">{status}</span>
        <Button type="button" disabled={starting} onClick={() => onClose("cancelled")}>Cancel</Button>
        <Button type="submit" variant="primary" busy={starting} disabled={blank || !draft.repo || noConsent || notReady}>{starting ? "Starting…" : failure && failure.field === null ? "Try again" : "Start"}</Button>
      </div>
    </form>
  </Dialog>;
}

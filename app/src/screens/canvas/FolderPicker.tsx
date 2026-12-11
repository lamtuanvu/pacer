/**
 * The repository folder of a new design (board CanvasStart, frame 2): "Choose a folder…" opens recent folders (repositories pacer
 * knows, and folders this person used before) and a field to paste a folder path. The service checks the folder when the run starts;
 * pacer does not have to know it yet. There is no Browse: the desktop shell gives its page no file dialog.
 */
import { useEffect, useRef, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { TextInput } from "../../ds/Controls";
import { SelectableRow } from "../../ds/Patterns";
import { tilde } from "./EnableDesign";

export interface FolderChoice { path: string; label: string; unreachable?: boolean }

const RECENT_KEY = "pacer.canvas.folders";
const RECENT_MAX = 8;
/** The last folder name of a path: what a row is called when pacer knows no label for it. */
export const folderName = (path: string): string => path.replace(/\/+$/, "").split("/").filter(Boolean).at(-1) ?? path;

/** Folders this person started a design in on this device, newest first. */
export function usedFolders(): string[] {
  try {
    const value: unknown = JSON.parse(globalThis.localStorage?.getItem(RECENT_KEY) ?? "[]");
    return Array.isArray(value) ? value.filter((v): v is string => typeof v === "string" && v.startsWith("/")).slice(0, RECENT_MAX) : [];
  } catch { return []; }
}
/** Remembers a folder a design run started in, so the next New design lists it first. */
export function rememberFolder(path: string): void {
  try { globalThis.localStorage?.setItem(RECENT_KEY, JSON.stringify([path, ...usedFolders().filter(p => p !== path)].slice(0, RECENT_MAX))); } catch { /* storage unavailable: the repository list still has it */ }
}

/** Recent folders: those used here first, then the repositories pacer knows; one row per path. */
export function recentFolders(known: readonly FolderChoice[], used: readonly string[] = usedFolders()): FolderChoice[] {
  const trim = (p: string) => p.length > 1 ? p.replace(/\/+$/, "") : p;
  const byPath = new Map(known.map(k => [trim(k.path), k]));
  const out: FolderChoice[] = [];
  for (const path of used.map(trim)) out.push(byPath.get(path) ?? { path, label: folderName(path) });
  for (const k of known) if (!out.some(o => trim(o.path) === trim(k.path))) out.push(k);
  return out;
}

export function FolderPicker({ value, folders, disabled, invalid, describedBy, onChange, id }: {
  value: string; folders: readonly FolderChoice[]; disabled?: boolean; invalid?: boolean; describedBy?: string | undefined; id?: string;
  onChange: (path: string) => void;
}) {
  const [open, setOpen] = useState(false), [typed, setTyped] = useState(""), [typedError, setTypedError] = useState<string | null>(null);
  const wrap = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null);
  const chosen = folders.find(f => f.path === value) ?? (value ? { path: value, label: folderName(value) } : null);
  const close = (focus = true) => { setOpen(false); setTyped(""); setTypedError(null); if (focus) trigger.current?.focus(); };
  const choose = (path: string) => { onChange(path); close(); };
  const usePasted = (e: Event) => {
    e.preventDefault();
    e.stopPropagation();
    const path = typed.trim();
    if (!path) { setTypedError("Paste the folder's full path."); return; }
    if (!path.startsWith("/")) { setTypedError("Use the full path, starting with /."); return; }
    choose(path.length > 1 ? path.replace(/\/+$/, "") : path);
  };
  useEffect(() => {
    if (!open || typeof document === "undefined") return;
    const outside = (e: Event) => { if (!wrap.current?.contains(e.target as Node | null)) close(false); };
    document.addEventListener("pointerdown", outside, true);
    return () => document.removeEventListener("pointerdown", outside, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- close only resets local state
  }, [open]);
  return <div ref={wrap} className="cv-picker cv-folder" onKeyDown={e => { if (e.key === "Escape" && open) { e.preventDefault(); e.stopPropagation(); close(); } }}
    onFocusOut={e => { const next = e.relatedTarget as Node | null; if (open && next && !wrap.current?.contains(next)) close(false); }}>
    <Button ref={trigger} id={id} type="button" className="cv-pick cv-folder__trigger" disabled={disabled} aria-expanded={open} aria-controls={open ? "cv-folder-menu" : undefined}
      aria-invalid={invalid || undefined} aria-describedby={describedBy} onClick={() => open ? close() : setOpen(true)}>
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h6l2 2h10v11H3z" /></svg>
      {chosen ? <span className="cv-folder__chosen"><strong>{chosen.label}</strong><code className="cv-mono cv-muted">{tilde(chosen.path)}</code></span>
        : <span className="cv-pick__none">Choose a folder…</span>}
      <span className="cv-grow" />
      <svg className="cv-pick__chevron" viewBox="0 0 24 24" aria-hidden="true"><path d={open ? "M18 15l-6-6-6 6" : "M6 9l6 6 6-6"} /></svg>
    </Button>
    {open && <div id="cv-folder-menu" className="cv-menu cv-folder__menu">
      {folders.length > 0 && <>
        <span className="cv-label cv-menu__note" id="cv-folder-recent">Recent folders</span>
        <div role="group" aria-labelledby="cv-folder-recent">
          {folders.map(f => <SelectableRow key={f.path} type="button" layout="list" disabled={f.unreachable === true} aria-current={f.path === value ? "true" : undefined}
            aria-label={`${f.label}, ${tilde(f.path)}${f.unreachable ? ", not reachable now" : ""}`} onClick={() => choose(f.path)}>
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h6l2 2h10v11H3z" /></svg>
            <span className="cv-menu__text"><strong>{f.label}</strong><code className="cv-mono cv-muted">{tilde(f.path)}</code></span>
            {f.unreachable && <span className="cv-cap">Not reachable</span>}
          </SelectableRow>)}
        </div>
        <span className="cv-menu__rule" aria-hidden="true" />
      </>}
      {/* A div, not a form: this sits inside the New design form, and Enter here must choose the folder, not start the run. */}
      <div className="cv-open-folder cv-folder__paste" onKeyDown={e => { if (e.key === "Enter") usePasted(e); }}>
        <label className="cv-open-folder__field"><span className="cv-label">Paste a folder path</span>
          <TextInput value={typed} autoFocus={folders.length === 0} spellcheck={false} placeholder="/path/to/repository" aria-invalid={typedError ? true : undefined}
            aria-describedby={typedError ? "cv-folder-paste-error" : undefined}
            onInput={e => { setTyped((e.currentTarget as HTMLInputElement).value); setTypedError(null); }} />
        </label>
        <Button type="button" size="sm" onClick={usePasted}>Use folder</Button>
        {typedError && <span id="cv-folder-paste-error" className="cv-error" role="alert">{typedError}</span>}
      </div>
    </div>}
  </div>;
}

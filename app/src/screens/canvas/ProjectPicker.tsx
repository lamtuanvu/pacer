/** The project picker: open projects by name, an unreadable index said in words, and opening a folder by path. */
import { useEffect, useRef, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { SelectableRow } from "../../ds/Patterns";
import { Pill } from "../../ds/Pill";
import { SearchInput, TextInput } from "../../ds/Controls";
import type { ProjectSummary } from "../../data/canvas";

/** Open a folder that already has a canvas.json, by its absolute path. */
export function OpenFolderForm({ onOpen, autoFocus = false }: { onOpen: (path: string) => Promise<void>; autoFocus?: boolean }) {
  const [path, setPath] = useState(""), [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null);
  const submit = async (e: Event) => {
    e.preventDefault();
    const value = path.trim();
    if (!value) { setError("Enter the folder's full path."); return; }
    setBusy(true); setError(null);
    try { await onOpen(value); setPath(""); } catch (err) { setError(err instanceof Error ? err.message : String(err)); } finally { setBusy(false); }
  };
  return <form className="cv-open-folder" onSubmit={submit}>
    <label className="cv-open-folder__field"><span className="cv-label">Folder</span>
      <TextInput value={path} onInput={e => setPath((e.currentTarget as HTMLInputElement).value)} placeholder="/path/to/design/project" aria-describedby={error ? "cv-open-folder-error" : undefined} autoFocus={autoFocus} {...(autoFocus ? { "data-autofocus": "" } : {})} spellcheck={false} />
    </label>
    <Button type="submit" size="sm" busy={busy}>Open folder</Button>
    {error && <span id="cv-open-folder-error" className="cv-error" role="alert">{error}</span>}
  </form>;
}

export function ProjectPicker({ projects, error, current, onChoose, onOpenFolder, triggerRef }: {
  /** Set to the picker's button, for a caller that moves focus to it (a project just opened). */
  triggerRef?: { current: HTMLButtonElement | null };
  projects: ProjectSummary[];
  /** Why the project list could not be read, if it could not. */
  error: string | null;
  current: { id: string; name: string } | null;
  onChoose: (id: string) => void;
  onOpenFolder: (path: string) => Promise<void>;
}) {
  const [open, setOpen] = useState(false), [find, setFind] = useState(""), [folder, setFolder] = useState(false);
  const wrap = useRef<HTMLDivElement>(null), own = useRef<HTMLButtonElement>(null), trigger = triggerRef ?? own;
  const close = (focus = true) => { setOpen(false); setFolder(false); setFind(""); if (focus) trigger.current?.focus(); };
  const shown = projects.filter(p => !find.trim() || `${p.name} ${p.root}`.toLowerCase().includes(find.trim().toLowerCase()));
  const label = current ? `Project: ${current.name}. Change project` : "Project: none open. Choose a project";
  // The menu closes on Escape, on a choice, on a pointer press outside it, and when focus moves to a
  // known element outside it. Safari and WKWebView do not focus a button on click, so focus leaving
  // for nowhere (relatedTarget null) happens before a click on an item lands; it must not close.
  useEffect(() => {
    if (!open || typeof document === "undefined") return;
    const outside = (e: Event) => { if (!wrap.current?.contains(e.target as Node | null)) close(false); };
    document.addEventListener("pointerdown", outside, true);
    return () => document.removeEventListener("pointerdown", outside, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- close only resets local state
  }, [open]);
  return <div ref={wrap} className="cv-picker" onKeyDown={e => { if (e.key === "Escape" && open) { e.stopPropagation(); close(); } }}
    onFocusOut={e => { const next = e.relatedTarget as Node | null; if (open && next && !wrap.current?.contains(next)) close(false); }}>
    <Button ref={trigger} size="sm" className="cv-pick" aria-expanded={open} aria-controls={open ? "cv-project-menu" : undefined} aria-label={label} title={current?.name} onClick={() => open ? close() : setOpen(true)}>
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 3v18M17 3v18M3 7h18M3 17h18" /></svg>
      <span className={current ? "cv-pick__name" : "cv-pick__none"}>{current?.name ?? "No project"}</span>
      <svg className="cv-pick__chevron" viewBox="0 0 24 24" aria-hidden="true"><path d={open ? "M18 15l-6-6-6 6" : "M6 9l6 6 6-6"} /></svg>
    </Button>
    {open && <div id="cv-project-menu" className="cv-menu">
      <SearchInput label="Find a project" placeholder="Find a project" value={find} autoFocus onInput={e => setFind((e.currentTarget as HTMLInputElement).value)} />
      {/* A plain list of buttons: Tab moves between projects, Enter opens one. */}
      <div role="group" aria-label="Canvas projects">
        {shown.map(p => <SelectableRow key={p.id} layout="list" aria-current={p.id === current?.id ? "true" : undefined}
          aria-label={`${p.name}, ${p.index_error ? "index unreadable" : `${p.boards} ${p.boards === 1 ? "board" : "boards"}`}${p.id === current?.id ? ", current" : ""}`}
          onClick={() => { onChoose(p.id); close(); }}>
          <span className="cv-menu__text"><strong>{p.name}</strong><code className="cv-mono cv-muted">{p.root}</code></span>
          {p.index_error ? <Pill tone="warn">Index unreadable</Pill> : <span className="cv-cap">{p.boards} {p.boards === 1 ? "board" : "boards"}</span>}
        </SelectableRow>)}
        {error && <p className="cv-error cv-menu__empty" role="alert">Projects could not be listed: {error}</p>}
        {!shown.length && !error && <p className="cv-cap cv-menu__empty">{projects.length ? "No project matches." : "No projects are open yet."}</p>}
      </div>
      <span className="cv-menu__rule" aria-hidden="true" />
      {folder ? <OpenFolderForm autoFocus onOpen={async path => { await onOpenFolder(path); close(); }} />
        : <SelectableRow layout="list" onClick={() => setFolder(true)}>Open a design folder…</SelectableRow>}
    </div>}
  </div>;
}

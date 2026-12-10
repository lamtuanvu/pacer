/** "Add a repository folder…": registers a git repository by its path (repo.add), so a picker can list it without a task having run there. */
import { useState } from "preact/hooks";
import { Button } from "../ds/Button";
import { TextInput } from "../ds/Controls";
import type { RepoRef } from "../../../src/api/read-model/types";

export function AddRepository({ add, onAdded }: { add: (path: string) => Promise<RepoRef>; onAdded: (repo: RepoRef) => void }) {
  const [open, setOpen] = useState(false), [path, setPath] = useState(""), [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null);
  const submit = async () => {
    const value = path.trim();
    if (!value.startsWith("/")) { setError("Paste the folder's full path, starting with /."); return; }
    setBusy(true); setError(null);
    try { const repo = await add(value.length > 1 ? value.replace(/\/+$/, "") : value); setPath(""); setOpen(false); onAdded(repo); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };
  if (!open) return <Button variant="text" size="sm" className="pc-add-repo__open" onClick={() => setOpen(true)}>Add a repository folder…</Button>;
  return <div className="pc-add-repo" onKeyDown={e => { if (e.key === "Enter" && (e.target as HTMLElement | null)?.tagName?.toUpperCase() === "INPUT") { e.preventDefault(); e.stopPropagation(); void submit(); } if (e.key === "Escape") { e.stopPropagation(); setOpen(false); } }}>
    <TextInput aria-label="Repository folder" value={path} autoFocus spellcheck={false} placeholder="/path/to/repository" disabled={busy}
      aria-invalid={error ? true : undefined} aria-describedby={error ? "pc-add-repo-error" : undefined}
      onInput={e => { setPath((e.currentTarget as HTMLInputElement).value); setError(null); }} />
    <Button size="sm" busy={busy} onClick={() => void submit()}>Add</Button>
    <Button size="sm" variant="quiet" disabled={busy} onClick={() => { setOpen(false); setError(null); }}>Cancel</Button>
    {error && <span id="pc-add-repo-error" className="pc-field__error" role="alert">{error}</span>}
  </div>;
}

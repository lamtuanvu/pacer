/**
 * Opening a design folder (board CanvasStart, frames 1 and 4): a dialog that takes the folder's path, and, for a folder exported from
 * Claude Design (canvas.json version 3), the plain choice the service offers: open it read-only, or import an editable copy next to it.
 */
import { useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { Disclosure } from "../../ds/Controls";
import { Dialog } from "../../ds/Dialog";
import { Glyph } from "./Glyph";
import { SEVERITY_WORDS } from "./findings-model";
import { OpenFolderForm } from "./ProjectPicker";
import { tilde } from "./EnableDesign";

/** What the service said about a Claude Design export (canvas.project.open's conflict data). */
export interface ExportChoiceData { path: string; title?: string; boards?: number; version?: number; editsVersion?: number; importPath?: string }

/** The export a refused open names, or null when the refusal is about something else. */
export function exportChoiceOf(error: unknown, path: string): ExportChoiceData | null {
  const x = error as { code?: unknown; data?: Record<string, unknown> } | null;
  const data = x?.data;
  if (x?.code !== "conflict" || !data || data.choice !== "claude_design_export") return null;
  const num = (v: unknown) => typeof v === "number" && Number.isFinite(v) ? v : undefined;
  const str = (v: unknown) => typeof v === "string" && v ? v : undefined;
  const out: ExportChoiceData = { path };
  const title = str(data.title), boards = num(data.boards), version = num(data.version), editsVersion = num(data.edits_version), importPath = str(data.import_path);
  return { ...out, ...(title ? { title } : {}), ...(boards !== undefined ? { boards } : {}), ...(version !== undefined ? { version } : {}), ...(editsVersion !== undefined ? { editsVersion } : {}), ...(importPath ? { importPath } : {}) };
}

export function OpenDesignFolder({ onOpen, onClose, narrow }: { onOpen: (path: string) => Promise<void>; onClose: () => void; narrow: boolean }) {
  return <Dialog title="Open a design folder" close={onClose} sheet={narrow} fill={false}>
    <div className="cv-enable">
      <p className="cv-cap">A folder with a canvas.json, from pacer or exported from Claude Design. Paste its full path.</p>
      <OpenFolderForm autoFocus onOpen={async path => { await onOpen(path); }} />
      <div className="cv-enable__actions"><Button onClick={onClose}>Cancel</Button></div>
    </div>
  </Dialog>;
}

export function ExportChoice({ choice, choose, onClose, narrow }: {
  choice: ExportChoiceData;
  choose: (mode: "read_only" | "import") => Promise<void>;
  onClose: () => void;
  narrow: boolean;
}) {
  const [busy, setBusy] = useState<"read_only" | "import" | null>(null), [failed, setFailed] = useState<string | null>(null);
  const run = async (mode: "read_only" | "import") => {
    setBusy(mode); setFailed(null);
    try { await choose(mode); } catch (e) { setFailed(e instanceof Error ? e.message : String(e)); } finally { setBusy(null); }
  };
  const copyName = choice.importPath ? choice.importPath.replace(/\/+$/, "").split("/").at(-1) : null;
  return <Dialog title="This folder was exported from Claude Design" close={() => { if (!busy) onClose(); }} sheet={narrow}>
    <div className="cv-enable cv-export">
      <p>It uses a newer file format than pacer edits. You can still use it:</p>
      <ul className="cv-effects">
        <li className="cv-effect"><span className="cv-effect__body"><strong>Open read-only</strong><span className="cv-cap">Look at all the boards and leave comments. pacer never writes to it, and agents' design tools can only read it.</span></span></li>
        <li className="cv-effect"><span className="cv-effect__body"><strong>Import a copy</strong><span className="cv-cap">Makes an editable pacer project next to it{copyName ? <>, in <code className="cv-mono">{copyName}</code></> : ""}. Your original folder is not changed.</span></span></li>
      </ul>
      <Disclosure summary="Details">
        <div className="cv-reach">
          <span><code className="cv-mono">{tilde(choice.path)}</code></span>
          {choice.title && <span>Named “{choice.title}”{choice.boards !== undefined ? `, ${choice.boards} ${choice.boards === 1 ? "board" : "boards"}` : ""}.</span>}
          <span>Its canvas.json is version {choice.version ?? 3}; pacer edits version {choice.editsVersion ?? 1}.</span>
          {choice.importPath && <span>A copy goes to <code className="cv-mono">{tilde(choice.importPath)}</code></span>}
        </div>
      </Disclosure>
      {failed && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={SEVERITY_WORDS.block.glyph} /><span className="cv-notice__text"><strong>That didn't work</strong><span>{failed} The folder was not changed.</span></span></div>}
      <div className="cv-enable__actions">
        <Button disabled={!!busy} onClick={onClose}>Cancel</Button>
        <Button busy={busy === "read_only"} disabled={!!busy} onClick={() => void run("read_only")}>Open read-only</Button>
        <Button variant="primary" busy={busy === "import"} disabled={!!busy} onClick={() => void run("import")}>Import a copy</Button>
      </div>
    </div>
  </Dialog>;
}

/** Two revisions of one board side by side; restore the older one. Each preview loads through ?rev=<hash>. */
import { useEffect, useRef } from "preact/hooks";
import { Button, IconButton } from "../../ds/Button";
import type { BoardState } from "../../../../src/canvas/scan";
import { PreviewFrame, previewSrc } from "./BoardFrame";
import { clock } from "../../../../src/view-model/time";
import { revisionAuthor, type NumberedRevision } from "./SidePanel";

/** Each side is at most this wide on screen; the board is scaled to fit. */
const SIDE_WIDTH = 480;

export function RevisionCompare({ board, previewBase, origin, older, newer, currentN, onRestore, onClose, busy }: {
  board: BoardState; previewBase: string; origin: string; older: NumberedRevision; newer: NumberedRevision; currentN: number;
  onRestore: (revision: NumberedRevision) => void; onClose: () => void; busy: boolean;
}) {
  const close = useRef<HTMLButtonElement>(null);
  useEffect(() => { close.current?.focus(); }, [older.hash, newer.hash]);
  const scale = Math.min(1, SIDE_WIDTH / Math.max(1, board.w));
  const title = (r: NumberedRevision) => `Revision ${r.n}${r.n === currentN ? " · current" : ""}`;
  const side = (r: NumberedRevision) => <figure className="cv-compare__side">
    <figcaption className="cv-board__head cv-compare__caption"><span className="cv-board__title">{title(r)}</span><span className="cv-cap">· {revisionAuthor(r.author)} · {clock(r.at / 1000, Date.now() / 1000)}</span></figcaption>
    <div className="cv-board__box">
      <svg className="cv-sizer" aria-hidden="true" width={board.w * scale} height={board.h * scale} />
      <PreviewFrame src={previewSrc(previewBase, board, r.hash, origin)} title={`${board.title || board.id}, ${title(r)}`} width={board.w} height={board.h} scale={scale} />
    </div>
  </figure>;
  return <section className="cv-compare" aria-labelledby="cv-compare-title" onKeyDown={e => { if (e.key === "Escape") { e.stopPropagation(); onClose(); } }}>
    <div className="cv-compare__bar">
      <h2 id="cv-compare-title" className="cv-selected__title">{board.title || board.id}</h2>
      <span className="cv-cap">· comparing revision {older.n} with revision {newer.n}{newer.n === currentN ? " (current)" : ""}</span>
      <span className="cv-grow" />
      {older.n !== currentN && !board.incoming && <Button size="sm" disabled={busy} onClick={() => onRestore(older)}>Restore revision {older.n}</Button>}
      <IconButton ref={close} size="sm" variant="quiet" icon="close" aria-label="Close compare" title="Close compare (Esc)" onClick={onClose} />
    </div>
    <div className="cv-compare__sides">{side(older)}{side(newer)}</div>
  </section>;
}

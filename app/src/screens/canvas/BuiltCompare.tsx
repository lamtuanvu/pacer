/** The built screen against its board (board CanvasVerify): two pictures at the same size, side by side or under one slider. */
import { useRef, useState } from "preact/hooks";
import type { ComponentChildren } from "preact";
import type { BoardState } from "@pacer/view-model/wire/canvas";
import { IconButton } from "../../ds/Button";
import { Glyph } from "./Glyph";
import { SEVERITY_WORDS } from "./findings-model";
import type { Compared } from "../../data/canvas";
import { clock, size, type Diff, type Rect } from "./verify-model";

/** The slider's divider moves this many percent for an arrow key. */
export const SLIDER_STEP = 5;
const clamp = (n: number) => Math.min(100, Math.max(0, n));

/** What the handle says (its value text): which side is which, and where the divider is. */
export const sliderValueText = (at: number): string => `Board on the left, built screen on the right, divided at ${at}%`;
/** The divider's position in words (the percentage of the board that shows from the left). */
export const sliderWords = (at: number): string => at >= 100 ? "Only the board shows" : at <= 0 ? "Only the built screen shows" : `Board ${at}%, built screen ${100 - at}%`;

/** The key's new position, or null when the key is not the slider's. Home shows only the board, End only the built screen. */
export function sliderKey(key: string, at: number): number | null {
  return key === "ArrowLeft" || key === "ArrowDown" ? clamp(at - SLIDER_STEP) : key === "ArrowRight" || key === "ArrowUp" ? clamp(at + SLIDER_STEP)
    : key === "Home" ? 100 : key === "End" ? 0 : null;
}

/** The pictures as object URLs (the page made them from blobs it read through the API client), or why there are none. */
export type PicturesState = { state: "loading" } | { state: "error" } | { state: "ready"; built: string | null; board: string | null };

interface Props {
  board: BoardState; compared: Compared; mode: "side" | "slider"; pictures: PicturesState;
  /** The difference the person selected in the Build tab: outlined in both pictures and named under them. */
  picked: Diff | null;
}

/**
 * The element's outline over a picture, drawn from its rectangle in page pixels. The picture spans `w` page pixels across and `hh` down, so the
 * box is an SVG on that coordinate system (it scales with the picture) and the name sits at the box's corner by a percentage shift of a layer
 * that is as large as the picture. Two tones, as on the board: the picture under it may be any colour.
 */
function Outline({ rect, name, w, hh }: { rect: Rect | undefined; name: string; w: number; hh: number }) {
  if (!rect) return null;
  return <div className={`cv-eo${rect.y / hh < 0.08 ? " cv-eo--in" : ""}`} data-outline="">
    <svg className="cv-eo__svg" viewBox={`0 0 ${w} ${hh}`} preserveAspectRatio="none" aria-hidden="true">
      <rect className="cv-eo__halo" x={rect.x} y={rect.y} width={rect.w} height={rect.h} vectorEffect="non-scaling-stroke" />
      <rect className="cv-eo__box" x={rect.x} y={rect.y} width={rect.w} height={rect.h} vectorEffect="non-scaling-stroke" />
    </svg>
    <span className="cv-eo__anchor" style={{ transform: `translate(${Math.round((rect.x / w) * 10000) / 100}%, ${Math.round((rect.y / hh) * 10000) / 100}%)` }}><span className="cv-eo__t">{name}</span></span>
  </div>;
}

function Picture({ src, name, w, onShape, onMissing, children }: { src: string; name: string; w: number; onShape: (hh: number) => void; onMissing: () => void; children?: ComponentChildren }) {
  return <div className="cv-shotf"><img className="cv-shot" src={src} alt={name} onError={onMissing}
    onLoad={e => { const i = e.currentTarget; if (i.naturalWidth > 0) onShape(w * (i.naturalHeight / i.naturalWidth)); }} />{children}</div>;
}

function Slider({ built, boardSrc, w, hh, name, picked, onShape, onMissing }: { built: string; boardSrc: string; w: number; hh: number; name: { board: string; built: string }; picked: Diff | null; onShape: (hh: number) => void; onMissing: () => void }) {
  const [at, setAt] = useState(50), box = useRef<HTMLDivElement>(null);
  const move = (clientX: number) => { const r = box.current?.getBoundingClientRect(); if (r && r.width > 0) setAt(Math.round(clamp(((clientX - r.left) / r.width) * 100))); };
  const handle = useRef<HTMLButtonElement>(null);
  return <div className="cv-slider" ref={box} style={{ aspectRatio: `${w} / ${hh}` }} onPointerDown={e => { e.preventDefault(); e.currentTarget.setPointerCapture?.(e.pointerId); move(e.clientX); handle.current?.focus(); }} onPointerMove={e => { if (e.buttons) move(e.clientX); }}>
    <img className="cv-shot cv-slider__img" draggable={"false" as unknown as boolean} src={built} alt={name.built} onError={onMissing} onLoad={e => { const i = e.currentTarget; if (i.naturalWidth > 0) onShape(w * (i.naturalHeight / i.naturalWidth)); }} />
    <div className="cv-slider__clip" style={{ clipPath: `inset(0 0 0 ${at}%)` }}>{picked && <Outline rect={picked.rects?.built} name={picked.selector} w={w} hh={hh} />}</div>
    <img className="cv-shot cv-slider__img" draggable={"false" as unknown as boolean} src={boardSrc} alt={name.board} style={{ clipPath: `inset(0 ${100 - at}% 0 0)` }} onError={onMissing} />
    <div className="cv-slider__clip" style={{ clipPath: `inset(0 ${100 - at}% 0 0)` }}>{picked && <Outline rect={picked.rects?.board} name={picked.selector} w={w} hh={hh} />}</div>
    <span className="cv-slider__tag cv-slider__tag--l">Board</span><span className="cv-slider__tag cv-slider__tag--r">Built</span>
    {/* A layer as wide as the picture, shifted by the divider's share of it: the line and the 44 px handle sit at its left edge. */}
    <div className="cv-slider__divider" style={{ transform: `translateX(${at}%)` }}>
      <span className="cv-slider__bar" aria-hidden="true" />
      <IconButton ref={handle} size="md" variant="secondary" className="cv-slider__handle" role="slider" aria-label="Comparison position" aria-orientation="horizontal" aria-valuemin={0} aria-valuemax={100} aria-valuenow={at} aria-valuetext={sliderValueText(at)}
        onPointerDown={e => e.stopPropagation()}
        onKeyDown={e => { const next = sliderKey(e.key, at); if (next !== null) { e.preventDefault(); setAt(next); } }}>
        <svg className="cv-slider__glyph" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 4v16M8 8l-4 4 4 4M16 8l4 4-4 4" /></svg>
      </IconButton>
    </div>
    <span className="sr-only" role="status" aria-live="polite">{sliderWords(at)}</span>
  </div>;
}

export function BuiltCompare({ board, compared, mode, pictures, picked }: Props) {
  const [missing, setMissing] = useState(false);
  const [hh, setHh] = useState<number | null>(null);
  const shots = compared.shots, title = board.title || board.id;
  const w = shots?.viewport.w ?? 1, h = shots?.viewport.h ?? 1, tall = hh ?? h;
  const nameBoard = `${title} as designed, ${size({ w, h })}`, nameBuilt = `Built screen at ${compared.result.url}, ${size({ w, h })}`;
  const stale = compared.stale || !!board.handoff?.stale;
  const banner = stale && <div className="cv-notice cv-notice--warn cv-compare__note" role="status"><Glyph d={SEVERITY_WORDS.warn.glyph} />
    <span className="cv-notice__text"><strong>Out of date</strong><span>These pictures were made {clock(compared.result.at)}, before the board changed. They show the old handoff.</span></span></div>;
  const hint = picked
    ? <p className="cv-cap cv-compare__hint">The outline and its label name <code className="cv-mono">{picked.selector}</code>, the selected difference, in both pictures.{picked.rects?.board && picked.rects?.built ? "" : ` ${picked.rects?.built ? "The board has no position for it." : picked.rects?.board ? "It was not found on the built screen." : "Its position was not recorded."}`}</p>
    : <p className="cv-cap cv-compare__hint">Select a difference in the Build tab to outline its element in both pictures.</p>;
  let body;
  if (pictures.state === "loading") body = <p className="cv-cap cv-pad" role="status">Loading the pictures…</p>;
  else if (!shots || pictures.state === "error" || pictures.built === null || pictures.board === null || missing)
    body = <p className="cv-cap cv-pad" role="status">{!shots || shots.built === null ? "The built screen's picture was not kept." : shots.board === null ? "The board's picture at this size could not be made, so there is nothing to put beside the built screen." : "A picture could not be loaded."}</p>;
  else if (mode === "side") {
    body = <div className="cv-compare__sides">
      <figure className="cv-compare__side"><figcaption><strong>Board</strong><span className="cv-cap">{title} as designed · {size({ w, h })}</span></figcaption>
        <Picture src={pictures.board} name={nameBoard} w={w} onShape={setHh} onMissing={() => setMissing(true)}>{picked && <Outline rect={picked.rects?.board} name={picked.selector} w={w} hh={tall} />}</Picture></figure>
      <figure className="cv-compare__side"><figcaption><strong>Built screen</strong><span className="cv-cap">{compared.result.url} · {size({ w, h })}</span></figcaption>
        <Picture src={pictures.built} name={nameBuilt} w={w} onShape={setHh} onMissing={() => setMissing(true)}>{picked && <Outline rect={picked.rects?.built} name={picked.selector} w={w} hh={tall} />}</Picture></figure>
    </div>;
  } else {
    body = <div className="cv-compare__one"><Slider built={pictures.built} boardSrc={pictures.board} w={w} hh={tall} name={{ board: nameBoard, built: nameBuilt }} picked={picked} onShape={setHh} onMissing={() => setMissing(true)} />
      <p className="cv-cap">Left and Right arrow keys move the divider by {SLIDER_STEP}%. Home shows only the board, End only the built screen.</p></div>;
  }
  return <section className="cv-compare cv-built" aria-label={`Built screen compared with ${title}`}>{banner}{body}{hint}</section>;
}

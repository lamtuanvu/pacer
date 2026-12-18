/** A 24 px outline glyph from a path; decoration only, so it is hidden from assistive technology. */
export function Glyph({ d }: { d: string }) {
  return <svg className="cv-glyph" viewBox="0 0 24 24" aria-hidden="true"><path d={d} /></svg>;
}

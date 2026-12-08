/** The System tab (board CanvasSystem): tokens as text with their values, components with their example in a sandboxed preview, and the empty state. */
import { useEffect, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { SegmentedControl } from "../../ds/Patterns";
import type { SystemView } from "../../data/canvas";
import { Glyph } from "./Glyph";
import { assetSrc, examplePath, shortHash, titleCase, tokenGroups, type TokenGroup } from "./system-model";

const LAYOUT = "M3 4h18v16H3zM3 9h18M9 9v11";

function Tokens({ groups }: { groups: TokenGroup[] }) {
  return <>{groups.filter(g => g.rows.length).map(g => <section key={g.id} className="cv-tokens" aria-label={g.title}>
    <span className="cv-label">{g.title} · {g.rows.length}</span>
    <ul className="cv-tokens__list">
      {g.rows.map(r => <li key={r.name} className="cv-token">
        {r.sample?.colour !== undefined && <svg className="cv-sw" viewBox="0 0 32 32" aria-hidden="true"><rect width="32" height="32" fill={r.sample.colour} /></svg>}
        {r.sample?.size !== undefined && <svg className="cv-aa" viewBox="0 0 56 40" aria-hidden="true"><text x="28" y="28" textAnchor="middle" fontSize={Math.min(r.sample.size, 28)}>Aa</text></svg>}
        <span className="cv-token__name"><code className="cv-mono">{r.name}</code></span>
        <span className="cv-token__value cv-mono">{r.value}{r.dark !== undefined && <span className="cv-muted">dark {r.dark}</span>}</span>
        {r.sample?.space !== undefined && <svg className="cv-bar" viewBox="0 0 32 12" aria-hidden="true"><rect width={Math.min(r.sample.space, 32)} height="12" /></svg>}
      </li>)}
    </ul>
  </section>)}</>;
}

function Components({ system, previewBase, origin }: { system: SystemView; previewBase: string; origin: string }) {
  if (!system.components.length) return <p className="cv-cap cv-pad">This system has no component examples yet. Add HTML files to system/components/.</p>;
  return <div className="cv-components">{system.components.map(c => {
    const name = titleCase(c.name);
    return <section key={c.name} className="cv-cmp" aria-label={name}>
      <strong>{name}</strong>
      <span className="cv-cap">Example file: <code className="cv-mono">{examplePath(c.example)}</code></span>
      {/* No scripts and no network: the example is the project's own markup, shown as it is. */}
      <iframe className="cv-cmp__frame" title={`${name}, example in a sandboxed preview`} sandbox="" referrerpolicy="no-referrer" loading="lazy" src={assetSrc(previewBase, "base", c.example, origin)} />
      <span className="cv-cap">Sandboxed preview: no scripts, no network, no access to pacer.</span>
    </section>;
  })}</div>;
}

export function SystemPanel({ projectId, rev, read, create, previewBase, origin, say }: {
  projectId: string;
  /** Changes when the project's files may have: the system is read again. */
  rev: number;
  read: () => Promise<SystemView | null>;
  create: () => Promise<void>;
  previewBase: string; origin: string;
  say: (words: string) => void;
}) {
  const [system, setSystem] = useState<SystemView | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const [view, setView] = useState<"tokens" | "components">("tokens");
  const [creating, setCreating] = useState(false);
  const [again, setAgain] = useState(0);
  useEffect(() => {
    let active = true;
    setError(null);
    read().then(s => { if (active) setSystem(s); }, (e: unknown) => { if (active) { setSystem(undefined); setError(e instanceof Error ? e.message : String(e)); } });
    return () => { active = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- read is the store's; the project and its revision are what change
  }, [projectId, rev, again]);
  const make = async () => {
    setCreating(true); setError(null);
    try { await create(); say("Design system created"); setAgain(n => n + 1); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setCreating(false); }
  };
  if (error && !system) return <div className="cv-empty" role="alert"><strong>The design system could not be read</strong><p className="cv-cap">{error}</p>
    <Button onClick={() => setAgain(n => n + 1)}>Try again</Button></div>;
  if (system === undefined) return <p className="cv-cap cv-pad" role="status">Reading the design system…</p>;
  if (system === null) return <div className="cv-empty">
    <Glyph d={LAYOUT} />
    <h3 className="cv-empty__title">No design system yet</h3>
    <p className="cv-cap">A design system lists the colours, type, spacing and components this project's boards should use. Checks compare boards with it.</p>
    {error && <p className="cv-error" role="alert">{error}</p>}
    <Button variant="primary" busy={creating} onClick={() => void make()}>Create design system</Button>
    <span className="cv-cap">Writes a neutral starter system to system/tokens.json for you or an agent to edit. An agent can do this too.</span>
  </div>;
  return <div className="cv-system">
    <div className="cv-system__head"><strong>Design system</strong><code className="cv-mono">{system.files.tokens}</code>
      {system.source && <span className="cv-cap">Source: <code className="cv-mono">{system.source}</code>{system.sourceHash ? <> · source hash <code className="cv-mono">{shortHash(system.sourceHash)}</code></> : null}</span>}</div>
    <div className="cv-pad"><SegmentedControl label="System view" value={view} onChange={v => setView(v as "tokens" | "components")}
      options={[{ value: "tokens", label: "Tokens" }, { value: "components", label: "Components" }]} /></div>
    {view === "tokens" ? <Tokens groups={tokenGroups(system)} /> : <Components system={system} previewBase={previewBase} origin={origin} />}
  </div>;
}

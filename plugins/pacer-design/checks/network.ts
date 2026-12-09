import { cssRefs, decodeEntities, type HtmlDoc } from "./html";
import type { Finding } from "./types";

/** The address with what a browser ignores removed (whitespace and control characters anywhere, `\` as `/`). */
export const cleanUrl = (value: string): string => decodeEntities(value).replace(/[\u0000- \u007f]/g, "").replace(/\\/g, "/");
/** `http:`, `https:` or protocol-relative. */
export const isRemote = (value: string): boolean => /^(?:https?:)?\/\//i.test(cleanUrl(value)) || /^https?:/i.test(cleanUrl(value));

const SVG_LOADERS = new Set(["image", "use", "feimage"]);
const LOADING_REL = /\b(stylesheet|preload|modulepreload|prefetch|icon|manifest)\b/i;
const block = (selector: string, what: string, where: string): Finding => ({
  rule: "network.reference", severity: "block", message: `${what} loads ${where}: boards use local files only, with no network`, ...(selector ? { selector } : {}),
});

/** Remote addresses in `src`, a stylesheet's `href`, `url()` and `@import`, in the board and in the stylesheets it links. */
export function networkFindings(doc: HtmlDoc, sheets: readonly { path: string; selector: string; text: string }[]): Finding[] {
  const out: Finding[] = [];
  const cut = (v: string) => cleanUrl(v).slice(0, 80);
  for (const node of doc.nodes) {
    const a = node.attrs;
    for (const name of ["src", "poster", "data"]) if (a[name] !== undefined && isRemote(a[name]!)) out.push(block(node.selector, `<${node.tag}> ${name}`, cut(a[name]!)));
    if (a.srcset !== undefined) for (const part of a.srcset.slice(0, 4096).split(",")) { const url = part.trim().split(/\s+/)[0] ?? ""; if (url && isRemote(url)) out.push(block(node.selector, `<${node.tag}> srcset`, cut(url))); }
    if (a.href !== undefined && (node.tag === "base" || (node.tag === "link" && LOADING_REL.test(a.rel ?? ""))) && isRemote(a.href)) out.push(block(node.selector, `<${node.tag}> href`, cut(a.href)));
    if (SVG_LOADERS.has(node.tag)) for (const name of ["href", "xlink:href"]) if (a[name] !== undefined && isRemote(a[name]!)) out.push(block(node.selector, `<${node.tag}> ${name}`, cut(a[name]!)));
  }
  for (const { selector, where, ref } of doc.inline) if (isRemote(ref.value)) out.push(block(selector, `${where} ${ref.kind === "import" ? "@import" : "url()"}`, cut(ref.value)));
  for (const sheet of sheets) for (const ref of cssRefs(sheet.text)) if (isRemote(ref.value)) out.push(block(sheet.selector, `${sheet.path} (stylesheet this board links) ${ref.kind === "import" ? "@import" : "url()"}`, cut(ref.value)));
  return out;
}

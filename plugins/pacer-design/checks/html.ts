/**
 * A small tolerant HTML reader for the board checks: elements, attributes, `<style>` text and the selector the layout report
 * would give each element. A board is hostile input, so everything is bounded and one pass: no recursion, no backtracking
 * regex on the board's own text, attribute values cut at ATTR_MAX, depth and element counts capped.
 */
export const ATTR_NAME_MAX = 64, HTML_MAX = 2_000_000, NODES_MAX = 20_000, ATTR_MAX = 4096, ATTRS_MAX = 64, DEPTH_MAX = 256, STYLE_MAX = 1_000_000, SELECTOR_MAX = 512;

export interface HtmlNode {
  tag: string;
  attrs: Record<string, string>;
  parent: HtmlNode | null;
  /** Position among same-tag siblings, from 1. */
  nth: number;
  selector: string;
  classes: Set<string>;
}
export interface HtmlDoc {
  nodes: HtmlNode[];
  styles: { text: string; node: HtmlNode }[];
  /** What the style attributes and `<style>` blocks load, read once. */
  inline: { selector: string; where: "style attribute" | "<style>"; ref: CssRef }[];
  /** What was left unread because of a limit, for one `info` finding. */
  limits: string[];
}

const VOID = new Set(["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"]);
const RAW = new Set(["script", "style", "textarea", "title"]);
const HEAD_TAGS = new Set(["title", "meta", "link", "style", "base"]);
const BLOCK = new Set(["address", "article", "aside", "blockquote", "div", "dl", "fieldset", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "main", "nav", "ol", "p", "pre", "section", "table", "ul"]);
const CLOSES: Record<string, ReadonlySet<string>> = {
  li: new Set(["li"]), dt: new Set(["dt", "dd"]), dd: new Set(["dt", "dd"]), option: new Set(["option"]), optgroup: new Set(["option", "optgroup"]),
  tr: new Set(["tr", "td", "th"]), td: new Set(["td", "th"]), th: new Set(["td", "th"]), thead: new Set(["tbody", "tfoot"]), tbody: new Set(["thead", "tbody", "tfoot"]),
};
const asciiLower = (s: string) => s.replace(/[A-Z]/g, c => String.fromCharCode(c.charCodeAt(0) + 32));

const NAMED: Record<string, string> = { amp: "&", quot: '"', apos: "'", lt: "<", gt: ">", colon: ":", sol: "/", tab: "\t", newline: "\n", lpar: "(", rpar: ")", period: ".", semi: ";" };
/** Character references of an attribute value (`&#104;ttp` is `http`). */
export function decodeEntities(value: string): string {
  return value.replace(/&(?:#x([0-9a-f]{1,6})|#([0-9]{1,7})|([a-z]{2,8}));?/gi, (match, hex, dec, name) => {
    if (name !== undefined) return Object.hasOwn(NAMED, name.toLowerCase()) ? NAMED[name.toLowerCase()]! : match;
    const code = hex !== undefined ? parseInt(hex, 16) : parseInt(dec, 10);
    return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : match;
  });
}

const NAME_START = /[A-Za-z]/, SPACE = /[\s/]/;

export function parseHtml(source: string): HtmlDoc {
  const limits: string[] = [];
  let html = source;
  if (html.length > HTML_MAX) { html = html.slice(0, HTML_MAX); limits.push(`the board is larger than ${HTML_MAX} characters, so only the first ${HTML_MAX} were read`); }
  const lower = asciiLower(html);
  const nodes: HtmlNode[] = [];
  const styles: HtmlDoc["styles"] = [];
  const counts = new Map<HtmlNode, Map<string, number>>();
  let styleTotal = 0;

  const make = (tag: string, parent: HtmlNode | null): HtmlNode => {
    const node: HtmlNode = { tag, attrs: Object.create(null), parent, nth: 1, selector: "", classes: new Set() };
    if (parent) {
      let per = counts.get(parent); if (!per) counts.set(parent, per = new Map());
      node.nth = (per.get(tag) ?? 0) + 1; per.set(tag, node.nth);
    }
    nodes.push(node);
    return node;
  };
  const root = make("html", null);
  const stack: HtmlNode[] = [root];
  let head: HtmlNode | null = null, body: HtmlNode | null = null, inBody = false, nodeCapHit = false;
  const top = () => stack[stack.length - 1]!;
  const openHead = () => { head ??= make("head", root); if (!stack.includes(head)) stack.push(head); };
  const openBody = () => {
    while (stack.length > 1) stack.pop();
    body ??= make("body", root); stack.push(body); inBody = true;
  };

  let i = 0;
  const n = html.length;
  while (i < n) {
    const lt = html.indexOf("<", i);
    if (lt < 0) break;
    i = lt + 1;
    const c = html[i];
    if (c === "!" || c === "?") {
      if (html.startsWith("!--", i)) { const end = html.indexOf("-->", i + 3); i = end < 0 ? n : end + 3; }
      else { const end = html.indexOf(">", i); i = end < 0 ? n : end + 1; }
      continue;
    }
    if (c === "/") {
      i++;
      let j = i;
      while (j < n && /[A-Za-z0-9:-]/.test(html[j]!)) j++;
      const tag = lower.slice(i, j);
      const end = html.indexOf(">", j);
      i = end < 0 ? n : end + 1;
      if (!tag || tag === "html" || tag === "body") continue;
      if (tag === "head") { const k = stack.indexOf(head!); if (head && k > 0) stack.length = k; continue; }
      for (let k = stack.length - 1; k > 0 && stack.length - k <= 64; k--) if (stack[k]!.tag === tag) { stack.length = k; break; }
      continue;
    }
    if (c === undefined || !NAME_START.test(c)) continue;
    let j = i;
    while (j < n && /[A-Za-z0-9:-]/.test(html[j]!)) j++;
    const tag = lower.slice(i, j);
    i = j;
    // Attributes: names up to the next space, `=`, `>` or `/`; values quoted or bare.
    const attrs: Record<string, string> = Object.create(null);
    let count = 0;
    while (i < n) {
      while (i < n && SPACE.test(html[i]!)) i++;
      if (i >= n || html[i] === ">") break;
      let k = i;
      while (k < n && !/[\s=>/]/.test(html[k]!)) k++;
      const name = k - i > ATTR_NAME_MAX ? "" : lower.slice(i, k);
      i = k;
      while (i < n && /\s/.test(html[i]!)) i++;
      if (!name && html[i] !== "=" && k === i) { i++; continue; }
      let value = "";
      if (html[i] === "=") {
        i++;
        while (i < n && /\s/.test(html[i]!)) i++;
        const q = html[i];
        if (q === '"' || q === "'") {
          const end = html.indexOf(q, i + 1);
          value = html.slice(i + 1, end < 0 ? n : Math.min(end, i + 1 + ATTR_MAX));
          i = end < 0 ? n : end + 1;
        } else {
          k = i;
          while (k < n && !/[\s>]/.test(html[k]!) && k - i < ATTR_MAX) k++;
          value = html.slice(i, k);
          while (k < n && !/[\s>]/.test(html[k]!)) k++;
          i = k;
        }
      }
      if (name && count < ATTRS_MAX && !Object.hasOwn(attrs, name)) { attrs[name] = decodeEntities(value); count++; }
    }
    const end = html.indexOf(">", i);
    const selfClosed = html[(end < 0 ? n : end) - 1] === "/";
    i = end < 0 ? n : end + 1;

    // Structure the browser would add or end implicitly.
    if (tag === "html") { Object.assign(root.attrs, attrs); continue; }
    if (tag === "head") { openHead(); Object.assign(head!.attrs, attrs); continue; }
    if (tag === "body") { openBody(); Object.assign(body!.attrs, attrs); continue; }
    if (stack.length === 1 || (head !== null && top() === head && !HEAD_TAGS.has(tag))) {
      if (!inBody && HEAD_TAGS.has(tag)) openHead(); else openBody();
    }
    const closes = CLOSES[tag];
    while (stack.length > 1 && ((closes?.has(top().tag)) || (top().tag === "p" && BLOCK.has(tag)))) stack.pop();
    if (nodes.length >= NODES_MAX) {
      if (!nodeCapHit) { nodeCapHit = true; limits.push(`the board has more than ${NODES_MAX} elements, so the rest were not checked`); }
      if (RAW.has(tag)) { const close = lower.indexOf(`</${tag}`, i); i = close < 0 ? n : close; }
      continue;
    }
    const node = make(tag, top());
    node.attrs = attrs;
    if (attrs.class) for (const cls of attrs.class.slice(0, 1024).split(/\s+/)) if (cls) node.classes.add(cls);
    if (RAW.has(tag) && !selfClosed) {
      const close = lower.indexOf(`</${tag}`, i);
      const stop = close < 0 ? n : close;
      if (tag === "style") {
        const text = html.slice(i, Math.min(stop, i + 262_144));
        if (styleTotal + text.length <= STYLE_MAX) { styles.push({ text, node }); styleTotal += text.length; } else if (!limits.some(l => l.startsWith("style"))) limits.push("style text beyond 1000000 characters was not read");
      }
      i = stop;
      continue;
    }
    if (!VOID.has(tag) && !selfClosed && stack.length < DEPTH_MAX) stack.push(node);
    else if (!VOID.has(tag) && !selfClosed && !limits.some(l => l.includes("nested"))) limits.push(`elements are nested more than ${DEPTH_MAX} deep, so the deeper ones were read as siblings`);
  }

  // Selectors as the layout report writes them: `#id` when the id is unique, else the parent's path and the tag.
  const ids = new Map<string, number>();
  for (const node of nodes) { const id = node.attrs.id; if (id) ids.set(id, (ids.get(id) ?? 0) + 1); }
  for (const node of nodes) {
    const id = node.attrs.id;
    let s = "";
    if (id && ids.get(id) === 1 && /^[A-Za-z_][A-Za-z0-9_-]*$/.test(id)) s = `#${id}`;
    else if (!node.parent) s = node.tag;
    else if (node.parent.selector) {
      const siblings = counts.get(node.parent)?.get(node.tag) ?? 1;
      s = `${node.parent.selector} > ${node.tag}${siblings > 1 ? `:nth-of-type(${node.nth})` : ""}`;
    }
    node.selector = s.length > SELECTOR_MAX ? "" : s;
  }
  const inline: HtmlDoc["inline"] = [];
  for (const node of nodes) if (node.attrs.style) for (const ref of cssRefs(node.attrs.style)) inline.push({ selector: node.selector, where: "style attribute", ref });
  for (const style of styles) for (const ref of cssRefs(style.text)) inline.push({ selector: style.node.selector, where: "<style>", ref });
  return { nodes, styles, inline, limits };
}

// ---- CSS text (style attributes, <style> blocks, linked stylesheets) ----

/** Comments removed and escapes (`\68 ttp`) decoded, so a scan sees what the browser would. Linear. */
export function normalizeCss(css: string): string {
  let out = "", i = 0;
  for (;;) {
    const open = css.indexOf("/*", i);
    if (open < 0) { out += css.slice(i); break; }
    out += css.slice(i, open) + " ";
    const close = css.indexOf("*/", open + 2);
    if (close < 0) break;
    i = close + 2;
  }
  return out.replace(/\\([0-9a-fA-F]{1,6})[ \t\n\f\r]?|\\([^\n])/g, (_m, hex, ch) => {
    if (hex === undefined) return ch;
    const code = parseInt(hex, 16);
    return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : "";
  });
}

export interface CssRef { kind: "url" | "import"; value: string }
const REF_MAX = 2000, VALUE_MAX = 4096, CSS_MAX = 2_000_000, CACHE_MAX = 64;
const cache = new Map<string, CssRef[]>();

/**
 * The addresses a stylesheet loads: `url()`, `@import` and the strings of `image-set()`. One pass: each match continues
 * after what it consumed, so the cost is linear in the text however many `url(` it repeats.
 */
export function cssRefs(raw: string): CssRef[] {
  const hit = raw.length <= 200_000 ? cache.get(raw) : undefined;
  if (hit) return hit;
  const css = normalizeCss(raw.length > CSS_MAX ? raw.slice(0, CSS_MAX) : raw), low = asciiLower(css), refs: CssRef[] = [];
  const read = (from: number): { value: string; end: number } => {
    let k = from;
    while (k < css.length && /\s/.test(css[k]!) && k - from < VALUE_MAX) k++;
    const q = css[k];
    if (q === '"' || q === "'") { const e = css.indexOf(q, k + 1); const stop = e < 0 || e - k > VALUE_MAX ? Math.min(css.length, k + 1 + VALUE_MAX) : e; return { value: css.slice(k + 1, stop), end: e < 0 || e - k > VALUE_MAX ? stop : e + 1 }; }
    let e = k;
    while (e < css.length && css[e] !== ")" && e - k < VALUE_MAX) e++;
    return { value: css.slice(k, e).trim(), end: Math.max(e, from + 1) };
  };
  const scan = /url\(|@import|image-set\(/g;
  for (let m = scan.exec(low); m !== null && refs.length < REF_MAX; m = scan.exec(low)) {
    if (m[0] === "url(") { const r = read(m.index + 4); refs.push({ kind: "url", value: r.value }); scan.lastIndex = r.end; }
    else if (m[0] === "@import") {
      let k = m.index + 7;
      while (k < css.length && /\s/.test(css[k]!) && k - m.index < VALUE_MAX) k++;
      if (low.startsWith("url(", k)) { scan.lastIndex = k; continue; } // read as a url on the next match
      const r = read(k);
      refs.push({ kind: "import", value: r.value });
      scan.lastIndex = Math.max(r.end, k);
    } else {
      const from = m.index + 10, close = css.indexOf(")", from), stop = close < 0 ? Math.min(css.length, from + 2048) : Math.min(close, from + 2048);
      for (const s of css.slice(from, stop).matchAll(/["']([^"']{1,1000})["']/g)) refs.push({ kind: "url", value: s[1]! });
      scan.lastIndex = Math.max(stop, from);
    }
  }
  if (raw.length <= 200_000) { if (cache.size >= CACHE_MAX) cache.clear(); cache.set(raw, refs); }
  return refs;
}

/** `property: value` pairs, cruder than a parser and enough for the colour checks. Linear. */
export function declarations(raw: string): { prop: string; value: string }[] {
  const out: { prop: string; value: string }[] = [];
  for (const part of normalizeCss(raw).split(/[;{}]/)) {
    const colon = part.indexOf(":");
    if (colon <= 0 || out.length >= 20_000) continue;
    const prop = part.slice(0, colon).trim().toLowerCase();
    if (prop.length > 64 || !/^-{0,2}[a-z][a-z0-9-]*$/.test(prop)) continue;
    out.push({ prop, value: part.slice(colon + 1, colon + 1 + 2048).trim() });
  }
  return out;
}

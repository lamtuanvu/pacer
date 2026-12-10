// The bridge script the preview route inlines into board HTML (phase 2). It lets the canvas page
// ask a board frame for the element under a click, find anchored elements, highlight and scroll.
// It reads no storage, makes no requests, defines no globals (one IIFE) and only talks over the
// MessagePort the canvas page transfers in the first `pacer-canvas-init` message. It listens in the
// capture phase before any board script and stops that message: hygiene against naive boards only.
// A hostile board runs first and can patch prototypes (MessagePort onmessage, Event, Function.call)
// to take the port or spoof hits. The security property is therefore on the host: every port
// message is untrusted, schema-validated, bounded, rate-capped and never consent; a board can only
// speak for its own frame's channel. The selector builder and message validation are the pure
// functions of bridge-protocol.ts, embedded as text (see the guards in test/canvas-bridge.test.ts).
import { scriptLiteral } from "./script-literal";
import { BRIDGE_INIT_TYPE, BRIDGE_VERSION, LIMITS, buildSelector, parseToFrame } from "./bridge-protocol";
import { REPORT } from "./report-schema";

export { BRIDGE_VERSION } from "./bridge-protocol";

/**
 * The layout report's collector: how one element is described (`layoutOf`) and which elements are walked and in what order (`walker`).
 * Shared by the bridge and by the loopback report (url-report.ts), so a board and a built screen are measured by one function.
 * `pageColour` gives the colour the browser renders behind everything: the root's background, else the body's, else (nothing
 * paints the page) the canvas colour of the page's colour scheme, read from a probe element of its own tag that asks for
 * `Canvas` under the root's scheme and is removed at once.
 * It expects `win`, `doc`, `mark`, `LIMITS` and `REPORT` in scope.
 */
export const LAYOUT_SOURCE = `function words(s) { return String(s || "").slice(0, 10000).replace(/\\s+/g, " ").trim().slice(0, LIMITS.text).trim(); }
function px(v) { v = parseFloat(v); return isFinite(v) ? Math.round(v * 100) / 100 : 0; }
var ROLES = { BUTTON: "button", SUMMARY: "button", H1: "heading", H2: "heading", H3: "heading", H4: "heading", H5: "heading", H6: "heading", IMG: "img", NAV: "navigation", MAIN: "main", ASIDE: "complementary", UL: "list", OL: "list", LI: "listitem", TABLE: "table", TR: "row", TD: "cell", TH: "columnheader", TEXTAREA: "textbox", SELECT: "combobox", OPTION: "option", DIALOG: "dialog", FORM: "form", HR: "separator", PROGRESS: "progressbar", METER: "meter", FIELDSET: "group" };
var INPUTS = { checkbox: "checkbox", radio: "radio", range: "slider", number: "spinbutton", search: "searchbox", button: "button", submit: "button", reset: "button", image: "button" };
function roleOf(el, tag) {
  var r = words(el.getAttribute("role")).toLowerCase().split(" ")[0].slice(0, 64);
  if (r) return r;
  if (tag === "A" || tag === "AREA") return el.getAttribute("href") === null ? null : "link";
  if (tag === "INPUT") return INPUTS[el.type] || "textbox";
  return ROLES[tag] || null;
}
function inside(el) {
  var s = words(el.textContent), q = s ? null : el.querySelector("[aria-label],img[alt]");
  return s || q && words(q.getAttribute("aria-label") || q.getAttribute("alt")) || "";
}
function nameOf(el, tag, role) {
  var by = el.getAttribute("aria-labelledby"), s = "", i, n;
  if (by) {
    by = by.trim().split(/\\s+/);
    for (i = 0; i < by.length && i < 10; i++) if ((n = doc.getElementById(by[i]))) s += " " + (n.getAttribute("aria-label") || words(n.textContent));
  }
  s = words(s) || words(el.getAttribute("aria-label"));
  if (!s && (tag === "IMG" || tag === "AREA" || el.type === "image")) s = words(el.getAttribute("alt"));
  if (!s && el.labels) for (i = 0; i < el.labels.length && i < 10; i++) s = words(s + " " + el.labels[i].textContent);
  if (!s && tag === "INPUT" && role === "button") s = words(el.value || el.type);
  if (!s && /^svg$/i.test(tag) && (n = el.querySelector("title"))) s = words(n.textContent);
  if (!s && /^(button|link|heading|tab|menuitem|option|checkbox|radio|switch|cell|columnheader|rowheader|treeitem|tooltip)$/.test(role)) s = inside(el);
  return s || words(el.getAttribute("title")) || words(el.getAttribute("placeholder")) || null;
}
function layoutOf(el, selector) {
  var c, r, n, i, s = "", tag = el.tagName, role, size, wide, tall, flow;
  if ((mark && mark.contains(el)) || el.ownerSVGElement || !el.getClientRects().length || (c = win.getComputedStyle(el)).visibility !== "visible") return null;
  r = el.getBoundingClientRect();
  for (i = 0, n = el.firstChild; n && i < 50 && s.length < 1000; i++, n = n.nextSibling) if (n.nodeType === 3) s += " " + n.data.slice(0, 1000);
  role = roleOf(el, tag);
  size = px(c.fontSize);
  wide = el.clientWidth > 0 && el.scrollWidth - el.clientWidth > 1;
  tall = el.clientHeight > 0 && el.scrollHeight - el.clientHeight > 1;
  flow = c.flexDirection && /^column/.test(c.flexDirection) && /flex/.test(c.display) ? c.rowGap : c.columnGap;
  function box(a, b) { return ["Top", "Right", "Bottom", "Left"].map(function (k) { return px(c[a + k + b]); }); }
  function corner(k) { var v = c["border" + k + "Radius"]; return /^[^ ]*%/.test(v) ? px(parseFloat(v) * r.width / 100) : px(v); }
  return {
    selector: selector, tag: tag.toLowerCase().slice(0, 64), rect: { x: px(r.left + (win.pageXOffset || 0)), y: px(r.top + (win.pageYOffset || 0)), w: px(r.width), h: px(r.height) }, text: words(s),
    color: c.color.slice(0, REPORT.style), background: (c.backgroundColor + (c.backgroundImage === "none" ? "" : " " + c.backgroundImage.slice(0, 10000).replace(/url\\((?:"[^"]*"?|[^)]*)\\)?/g, "url()"))).slice(0, REPORT.style),
    fontFamily: c.fontFamily.slice(0, REPORT.style), fontSize: size, fontWeight: px(c.fontWeight), lineHeight: px(parseFloat(c.lineHeight) || size * 1.2),
    radius: ["TopLeft", "TopRight", "BottomRight", "BottomLeft"].map(corner), padding: box("padding", ""),
    gap: /flex|grid/.test(c.display) ? px(flow) : null,
    overflowX: wide, overflowY: tall, clipped: wide && /hidden|clip/.test(c.overflowX) || tall && /hidden|clip/.test(c.overflowY),
    role: role, name: nameOf(el, tag, role), focusable: el.tabIndex >= 0 && !el.disabled, href: tag === "A" || tag === "AREA" ? (el.getAttribute("href") || "").slice(0, REPORT.href) || null : null
  };
}
function walker() {
  var all = doc.querySelectorAll("*"), n = Math.min(all.length, REPORT.scan), ids = Object.create(null), nth = new Map(), paths = new Map(), i, id;
  for (i = 0; i < n; i++) if ((id = all[i].getAttribute("id"))) ids[id] = (ids[id] || 0) + 1;
  function count(p) {
    var k = Object.create(null), c = p.children, j, t;
    for (j = 0; j < c.length; j++) { t = c[j].tagName; nth.set(c[j], k[t] = (k[t] || 0) + 1); }
    for (j = 0; j < c.length; j++) if (k[c[j].tagName] === 1) nth.set(c[j], 0);
  }
  return { all: all, n: n, path: function (el) {
    var id = el.getAttribute("id"), p = el.parentElement, t = el.tagName.toLowerCase(), s = "";
    if (id && ids[id] === 1 && /^[A-Za-z_][A-Za-z0-9_-]*$/.test(id)) s = "#" + id;
    else if (!/^[a-z][a-z0-9-]*$/.test(t)) s = "";
    else if (!p) s = t;
    else if (paths.get(p)) {
      if (!nth.has(el)) count(p);
      s = paths.get(p) + " > " + t + (nth.get(el) ? ":nth-of-type(" + nth.get(el) + ")" : "");
    }
    if (s.length > LIMITS.selector) s = "";
    paths.set(el, s);
    return s;
  } };
}
function pageColour() {
  function see(el) { return el ? String(win.getComputedStyle(el).backgroundColor || "") : ""; }
  function clear(c) { return !c || c === "transparent" || /(a\\(.*,|\\/) 0\\)$/.test(c); }
  var c = see(doc.documentElement), p;
  if (clear(c)) c = see(doc.body);
  if (clear(c) && doc.documentElement) {
    p = doc.createElement("pacer-probe");
    p.style.cssText = "position:absolute;color-scheme:inherit!important;background-color:Canvas!important";
    doc.documentElement.appendChild(p);
    try { c = see(p); } finally { p.remove(); }
  }
  return c.slice(0, REPORT.style);
}`;

const BODY = `
var win = window, doc = document, host = win.parent;
var post = MessagePort.prototype.postMessage;
var PICK = ["click", "pointerdown", "mousedown"];
var port = null, done = false, pick = false, mark = null, queued = false, last = "";
function count(s) { try { return doc.querySelectorAll(s).length; } catch (e) { return 0; } }
function norm(el) { return (el.textContent || "").slice(0, 10000).replace(/\\s+/g, " ").trim(); }
function send(m) { if (port) { try { post.call(port, m); } catch (e) {} } }
function hitOf(el) {
  if (!el || el.nodeType !== 1) return null;
  var sel = buildSelector(el, count);
  if (!sel) return null;
  var r = el.getBoundingClientRect();
  return { selector: sel, text: norm(el).slice(0, LIMITS.text).trim(), rect: { x: r.left + (win.pageXOffset || 0), y: r.top + (win.pageYOffset || 0), w: r.width, h: r.height } };
}
function bySel(s) { try { return hitOf(doc.querySelector(s)); } catch (e) { return null; } }
var budget = 0;
function starts(el, t) {
  var n = el.tagName;
  if (n === "SCRIPT" || n === "STYLE" || n === "NOSCRIPT") return false;
  var x = el.textContent || "";
  budget -= x.length;
  return x.length <= 10000 && budget >= 0 && x.replace(/\\s+/g, " ").trim().indexOf(t) === 0;
}
function byText(t) {
  budget = 2000000;
  var all = doc.body ? doc.body.getElementsByTagName("*") : [], n = Math.min(all.length, 2000), m = null, i;
  for (i = 0; i < n && budget >= 0; i++) { if (starts(all[i], t)) { m = all[i]; break; } }
  while (m) {
    var next = null, j;
    for (j = 0; j < m.children.length && j < 2000; j++) { if (starts(m.children[j], t)) { next = m.children[j]; break; } }
    if (!next) break;
    m = next;
  }
  return hitOf(m);
}
// While a report goes out nothing else does: the host's rate limit could drop a part of it.
var reporting = false;
var scrolling = false;
function scrolled() {
  if (scrolling) return;
  scrolling = true;
  setTimeout(function () { scrolling = false; if (!reporting) send({ t: "scrolled", x: win.pageXOffset || 0, y: win.pageYOffset || 0 }); }, 50);
}
function stop(el) {
  var n = el.tagName.toUpperCase(), r = el.getBoundingClientRect(), c = el.firstChild, i;
  if ((mark && mark.contains(el)) || el.ownerSVGElement || r.width <= 0 || r.height <= 0 || /^(SCRIPT|STYLE|NOSCRIPT|OPTION)$/.test(n)) return false;
  if (/^(A|BUTTON|INPUT|SELECT|TEXTAREA|IMG|SVG|VIDEO|CANVAS)$/.test(n)) return true;
  for (i = 0; c && i < 50; i++, c = c.nextSibling) if (c.nodeType === 3 && /\\S/.test(c.data)) return true;
  return false;
}
function step(from, by) {
  var all = doc.body ? doc.body.getElementsByTagName("*") : [], n = Math.min(all.length, 2000), at = by > 0 ? -1 : n, i, h = null;
  if (from !== null) { try { var el = doc.querySelector(from); for (i = 0; i < n; i++) if (all[i] === el) at = i; } catch (e) {} }
  for (i = at + by; i >= 0 && i < n; i += by) {
    if (!stop(all[i])) continue;
    var r = all[i].getBoundingClientRect();
    if (r.top < 0 || r.bottom > win.innerHeight) win.scrollTo({ top: r.top + (win.pageYOffset || 0) - win.innerHeight / 3, behavior: "instant" });
    if ((h = hitOf(all[i]))) return h;
  }
  return null;
}
function size() { var e = doc.documentElement; return { w: Math.ceil(e.scrollWidth), h: Math.ceil(e.scrollHeight) }; }
function resized() {
  if (queued) return;
  queued = true;
  win.requestAnimationFrame(function () {
    queued = false;
    var s = size(), k = s.w + "x" + s.h;
    if (k !== last && !reporting) { last = k; send({ t: "resized", size: s }); }
  });
}
function onClick(e) {
  if (!e.isTrusted) return;
  e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation();
  if (e.type !== "click") return;
  send({ t: "hit", hit: hitOf(doc.elementFromPoint(e.clientX, e.clientY)), point: { x: e.clientX + (win.pageXOffset || 0), y: e.clientY + (win.pageYOffset || 0) } });
}
function highlight(s) {
  if (mark) { mark.remove(); mark = null; }
  if (s === null) return;
  var el = null;
  try { el = doc.querySelector(s); } catch (e) {}
  if (!el) return;
  var r = el.getBoundingClientRect();
  mark = doc.createElement("div");
  mark.style.cssText = "position:absolute;pointer-events:none;z-index:2147483647;outline:2px solid #2f7bff;outline-offset:1px;left:" + (r.left + (win.pageXOffset || 0)) + "px;top:" + (r.top + (win.pageYOffset || 0)) + "px;width:" + r.width + "px;height:" + r.height + "px";
  // The element is named by its selector, above it (below it at the top of the page); text only, never markup.
  var name = doc.createElement("span");
  name.textContent = s;
  name.style.cssText = "position:absolute;left:-2px;" + (r.top < 22 ? "top:100%;margin-top:3px" : "bottom:100%;margin-bottom:3px") + ";max-width:320px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis;padding:0 5px;background:#18181b;color:#ffffff;font:600 11px/16px ui-monospace,Menlo,monospace;border-radius:3px";
  mark.appendChild(name);
  doc.documentElement.appendChild(mark);
}
${LAYOUT_SOURCE}
function report(id) {
  if (reporting) return;
  reporting = true;
  function start() {
    // A frame in a process of its own is told its size a moment after it loads.
    if (win.innerWidth === 0) return setTimeout(start, 50);
    var w = walker(), at = 0, seq = 0, out = 0, total = 0, cut = w.all.length > w.n;
    function tick() {
      var els = [], size = 0, stop = Math.min(w.n, at + 1000), el, one, len;
      for (; at < stop && els.length < REPORT.chunk && size < REPORT.size; at++) {
        one = null;
        try { el = w.all[at]; one = layoutOf(el, w.path(el)); if (el.shadowRoot) cut = true; } catch (e) { cut = true; }
        if (!one) continue;
        len = JSON.stringify(one).length;
        if (out >= REPORT.elements || total + len > REPORT.total) { cut = true; at = w.n; break; }
        els.push(one); out++; size += len; total += len;
      }
      var m = { t: "report", id: id, seq: seq, last: at >= w.n, truncated: cut, elements: els };
      if (m.last) try { m.pageBackground = pageColour(); } catch (e) {}
      if (m.last || els.length) { seq++; send(m); }
      if (at >= w.n) { reporting = false; resized(); } else setTimeout(tick, 40);
    }
    tick();
  }
  size();
  if (!doc.fonts || !doc.fonts.ready) return start();
  var go = function () { go = function () {}; start(); };
  doc.fonts.ready.then(function () { go(); });
  setTimeout(function () { go(); }, 1500);
}
function onMessage(e) {
  var m = parseToFrame(e.data);
  if (!m) return;
  if (m.t === "pick") {
    if (m.on !== pick) for (var k = 0; k < PICK.length; k++) win[m.on ? "addEventListener" : "removeEventListener"](PICK[k], onClick, true);
    pick = m.on;
  } else if (m.t === "locate") {
    send({ t: "located", id: m.id, items: m.anchors.map(function (a) { return { key: a.key, bySelector: a.selector ? bySel(a.selector) : null, byText: a.text ? byText(a.text) : null }; }) });
  } else if (m.t === "probe") {
    var at = doc.elementFromPoint(m.x, m.y);
    send({ t: "element", id: m.id, hit: at === doc.body || at === doc.documentElement ? null : hitOf(at) });
  } else if (m.t === "step") {
    send({ t: "element", id: m.id, hit: step(m.from, m.by) });
  } else if (m.t === "report") {
    report(m.id);
  } else if (m.t === "highlight") {
    highlight(m.selector);
  } else if (m.t === "scroll") {
    try { var el = doc.querySelector(m.selector); if (el) el.scrollIntoView({ block: "center", inline: "nearest" }); } catch (e) {}
  }
}
function onInit(e) {
  var d = e.data;
  if (!e.isTrusted || host === win || e.source !== host || !d || d.t !== ${scriptLiteral(BRIDGE_INIT_TYPE)} || d.v !== ${BRIDGE_VERSION}) return;
  e.stopImmediatePropagation();
  if (done) return;
  done = true;
  if (!e.ports || !e.ports[0]) return;
  port = e.ports[0];
  port.onmessage = onMessage;
  var s = size();
  last = s.w + "x" + s.h;
  send({ t: "ready", v: ${BRIDGE_VERSION}, size: s });
  win.addEventListener("scroll", scrolled);
  if (win.ResizeObserver) new win.ResizeObserver(resized).observe(doc.documentElement);
}
win.addEventListener("message", onInit, true);
`;

/** Indentation is dropped: the script is inlined into every board, and no string in it spans lines. */
export const BRIDGE_SOURCE = `(function(){"use strict";var LIMITS=${scriptLiteral(LIMITS)};var REPORT=${scriptLiteral(REPORT)};var buildSelector=${buildSelector.toString()};var parseToFrame=${parseToFrame.toString()};${BODY}})();`.replace(/\n +/g, "\n");


/**
 * The same layout report for a page that is not a board: the built screen on a loopback address. pacer evaluates this in an
 * isolated world of the page (its own copies of the built-in objects, so the page's scripts cannot patch what runs here), after
 * the page's fonts are ready or 1.5 s, and gets one JSON text back: `{ v: 1, truncated, elements, pageBackground }` within the
 * report's limits. Nothing is installed in the page (a page that paints no background of its own gets a probe element for
 * one moment, to read its canvas colour) and nothing is sent from it.
 */
export const PAGE_REPORT_SOURCE = `(async function(){"use strict";var win=window,doc=document,mark=null;var LIMITS=${scriptLiteral(LIMITS)};var REPORT=${scriptLiteral(REPORT)};
${LAYOUT_SOURCE}
if (doc.fonts && doc.fonts.ready) await Promise.race([doc.fonts.ready, new Promise(function (r) { setTimeout(r, 1500); })]);
var w = walker(), els = [], out = 0, total = 0, cut = w.all.length > w.n, at, el, one, len;
for (at = 0; at < w.n; at++) {
  one = null;
  try { el = w.all[at]; one = layoutOf(el, w.path(el)); if (el.shadowRoot) cut = true; } catch (e) { cut = true; }
  if (!one) continue;
  len = JSON.stringify(one).length;
  if (out >= REPORT.elements || total + len > REPORT.total) { cut = true; break; }
  els.push(one); out++; total += len;
}
var page = "";
try { page = pageColour(); } catch (e) {}
return JSON.stringify(page ? { v: 1, truncated: cut, elements: els, pageBackground: page } : { v: 1, truncated: cut, elements: els });
})()`.replace(/\n +/g, "\n");

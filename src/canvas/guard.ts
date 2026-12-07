// The guard: the first script in every board response, before the bridge and any board code. A CSP cannot
// stop everything a board can use to reach the network. WebRTC ignores it, `frame-src 'none'` does not cover
// a `srcdoc` frame (whose new global would bring WebRTC back), and Firefox and WebKit let
// `<link rel=preconnect>` and `dns-prefetch` through. The guard takes those away. Chromium also gets the
// Connection-Allowlist header, which covers all of it.
//
// It holds only because nothing of the board's runs before it (see the placement in canvas-preview-routes.ts)
// and `defuse` has removed from the board's own markup what no script can stop in time. After it has run, the
// board may replace any prototype, so what matters calls only functions it took first, through `A`.
//
//  1. WebRTC, WebTransport, XSLT and popups are removed from the global.
//  2. No new global: frames are removed in the microtask after they appear, before they can load, in the document
//     and in every shadow root. Shadow roots the guard cannot see (declarative ones) are not parsed.
//  3. No <link> element exists, so none can hint at a host. A <meta> with the same attributes stands in for it, and for a
//     stylesheet the guard keeps a <style> after it that imports the sheet. That part only helps boards: nothing depends on it.
//  4. The Trusted Types default policy cleans every HTML string the board parses, and refuses javascript: addresses.
//  5. A click with a modifier or another button does nothing: the sandbox lets it open a tab, at any address.

/** Attributes only harmful in a board, written in its own markup. An attribute's name cannot be escaped in HTML. */
const ATTRS = /(?:srcdoc|shadowrootmode)(?=\s*=)/gi;
const LINK = /<link(?=[\s/>])/gi;
/** The same word to JavaScript and JSON (the last letter as a Unicode escape), another one to the HTML parser. */
const spell = (word: string) => `${word.slice(0, -1)}\\u00${word.charCodeAt(word.length - 1).toString(16)}`;

const entities = (s: string) => s.replace(/&quot;/gi, '"').replace(/&#39;/g, "'").replace(/&amp;/gi, "&");
const attr = (s: string) => s.replace(/&(?!\w+;|#)/g, "&amp;").replace(/"/g, "&quot;");
/** A CSS string in raw <style> text: everything that could end the string or the element is escaped. */
const cssString = (s: string) => `"${s.replace(/["\\<>\x00-\x1f]/g, c => `\\${c.charCodeAt(0).toString(16)} `)}"`;

/** The board's markup without what the guard could not stop in time: links, `srcdoc` and declarative shadow roots. Links the
 *  parser finds become stand-ins (see 3 above). Every one left, in a script or where the parser and a browser might disagree,
 *  is respelled, whatever it is part of: safe in markup, and the same program in a script. JSX takes no escapes in a name,
 *  but does take the space. Works on bytes as latin1, so every other byte is kept. */
export function defuse(html: string): string {
  let out = html;
  if (LINK.test(out)) {
    try {
      out = new HTMLRewriter().on("link", { element(e) {
        if (e.namespaceURI !== "http://www.w3.org/1999/xhtml") return;
        const rel = (e.getAttribute("rel") ?? "").toLowerCase().split(/\s+/), href = e.getAttribute("href")?.trim(), media = e.getAttribute("media");
        // <meta> is void and allowed in <head> like <link>, so the rest of the page parses as it did.
        e.tagName = "meta";
        if (!href || !rel.includes("stylesheet") || rel.includes("alternate")) return;
        const on = e.hasAttribute("disabled") ? "not all" : media;
        e.after(`<style data-pacer-sheet${on === null ? "" : ` media="${attr(on)}"`}>@import ${cssString(entities(href))};</style>`, { html: true });
      } }).transform(out) as unknown as string;
    } catch { out = html.replace(LINK, "<meta"); }
  }
  LINK.lastIndex = 0;
  return out.replace(LINK, m => m === "<Link" ? "< Link" : spell(m)).replace(ATTRS, spell);
}

const BODY = `
var w = window, d = document, A = Reflect.apply, O = Object.defineProperty, S = String, D = Document.prototype, E = Element.prototype;
var exec = RegExp.prototype.exec, swap = RegExp.prototype[Symbol.replace], get = E.getAttribute, remove = E.remove;
var MO = MutationObserver, observe = MO.prototype.observe, make = D.createElement, makeNS = D.createElementNS, attach = E.attachShadow;
var text = Object.getOwnPropertyDescriptor(Node.prototype, "textContent").set, find = DocumentFragment.prototype.querySelector;
function is(re, s) { return A(exec, re, [s]) !== null; }
function hook(o, k, v) { O(o, k, { __proto__: null, value: v, writable: true, configurable: true }); }
function kill(o, k, v) { try { O(o, k, { __proto__: null, value: v, writable: false, configurable: false }); } catch (e) {} }
Object.getOwnPropertyNames(w).concat("RTCPeerConnection", "webkitRTCPeerConnection", "mozRTCPeerConnection").forEach(function (k) {
  if (/RTC|^WebTransport|^WebSocketStream$|^XSLTProcessor$/.test(k)) kill(w, k);
});
kill(w, "open", function () { return null; });
[w.Element, w.ShadowRoot, w.Document, w.TrustedHTML].forEach(function (c) {
  if (c) [c, c.prototype].forEach(function (o) {
    Object.getOwnPropertyNames(o).forEach(function (k) { if (/^(?!inner|outer|insertAdj|get).*HTML|^fromLiteral$/.test(k)) kill(o, k); });
  });
});
function own(re) { hook(re, "exec", exec); hook(re, "flags", "gi"); hook(re, "global", true); hook(re, "unicode", false); return re; }
var LINK = own(/<([^\\s<>\\/:]*:)?link(?=[\\s\\/>])/gi), ATTRS = own(/srcdoc|shadowrootmode|<!entity|<!attlist/gi);
function clean(s) { return A(swap, ATTRS, [A(swap, LINK, [S(s), "<$1meta"]), "x-$&"]); }
if (w.trustedTypes) {
  try { w.trustedTypes.createPolicy("default", { __proto__: null, createHTML: clean, createScript: function (s, t, k) { return is(/^location/i, S(k)) ? null : S(s); }, createScriptURL: function (s) { return S(s); } }); } catch (e) {}
  kill(w, "trustedTypes");
}
var json = JSON.stringify;
function sheets(root, all) {
  all.forEach(function (s, e) { if (!root.contains(e) || !e.matches(SHEET)) { s.remove(); all.delete(e); } });
  root.querySelectorAll(SHEET).forEach(function (e) {
    var s = all.get(e), n = e.nextElementSibling, rule = "@import " + json(e.getAttribute("href")) + ";", m = e.hasAttribute("disabled") ? "not all" : e.getAttribute("media") || "";
    if (!s) {
      s = n && n.matches("style[data-pacer-sheet]") ? n : d.createElement("style");
      all.set(e, s);
      ["load", "error"].forEach(function (k) { s.addEventListener(k, function () { e.dispatchEvent(new Event(k)); }); });
      s.rule = s === n ? rule : "";
    }
    if (s.rule !== rule) s.textContent = s.rule = rule;
    if (s.media !== m) s.media = m;
    if (!s.isConnected) e.after(s);
  });
}
var SHEET = "meta[rel~=stylesheet i][href]:not([rel~=alternate i],[href=''])";
function watch(root, find) {
  var all = new Map();
  A(observe, new MO(function () {
    var e;
    while ((e = A(find, root, ["iframe,frame"]))) A(remove, e, []);
    sheets(root, all);
  }), [root, { __proto__: null, childList: true, subtree: true, attributes: true, attributeFilter: ["rel", "href", "media", "disabled"] }]);
}
watch(d, D.querySelector);
hook(E, "attachShadow", function attachShadow(i) {
  var r = A(attach, this, [{ __proto__: null, mode: "open", delegatesFocus: i.delegatesFocus, slotAssignment: i.slotAssignment || "named", clonable: false, serializable: false }]);
  watch(r, find);
  return r;
});
["rel", "href", "disabled"].forEach(function (k) {
  O(HTMLMetaElement.prototype, k, { __proto__: null, configurable: true,
    get: function () { var v = this.getAttribute(k); return k === "disabled" ? v !== null : k === "href" && v ? new URL(v, d.baseURI).href : v || ""; },
    set: function (v) { if (k === "disabled") this.toggleAttribute(k, !!v); else this.setAttribute(k, v); } });
});
hook(D, "createElement", function createElement(n, o) { n = S(n); return is(/^link$/i, n) ? A(make, this, ["meta"]) : A(make, this, [n, o]); });
hook(D, "createElementNS", function createElementNS(u, n, o) { n = S(n); return A(makeNS, this, [u, is(/^([^:]*:)?link$/i, n) ? "meta" : n, o]); });
var I = DOMImplementation.prototype, makeDoc = I.createDocument;
hook(I, "createDocument", function createDocument(u, n, t) { n = n === null ? n : S(n); return A(makeDoc, this, [u, n !== null && is(/^([^:]*:)?link$/i, n) ? "meta" : n, t]); });
var C = CustomElementRegistry.prototype, def = C.define;
hook(C, "define", function define(n, c, o) { var x = o && o.extends; return A(def, this, [n, c, { __proto__: null, extends: x === undefined || is(/^link$/i, x = S(x)) ? undefined : x }]); });
var frag = Range.prototype.createContextualFragment, inside = Range.prototype.selectNodeContents, before = Node.prototype.insertBefore;
function write() {
  var h = "", i, s = d.currentScript, r = d.createRange(), p = s && s.parentNode || d.body || d.documentElement;
  for (i = 0; i < arguments.length; i++) h += S(arguments[i]);
  if (this !== d) return;
  A(inside, r, [p]);
  A(before, p, [A(frag, r, [clean(h)]), s && s.parentNode === p ? s : null]);
}
hook(D, "write", write);
hook(D, "writeln", function writeln() { A(write, this, arguments); });
hook(D, "open", function open() { if (this === d && d.body) A(text, d.body, [""]); return this; });
hook(D, "close", function close() {});
function read(o, k) { return Object.getOwnPropertyDescriptor(o.prototype, k).get; }
var Url = URL, here = w.location.origin, originOf = read(URL, "origin"), nameOf = read(Element, "localName"), typeOf = read(Event, "type"), keys = ["button", "ctrlKey", "metaKey", "shiftKey", "altKey"].map(function (k) { return read(MouseEvent, k); }), controlOf = read(HTMLLabelElement, "control"), getNS = E.getAttributeNS;
var ups = [[Element, "assignedSlot"], [Text, "assignedSlot"], [Node, "parentNode"], [ShadowRoot, "host"]].map(function (u) { return read(u[0], u[1]); });
function isLink(n) { try { return is(/^(a|area)$/, A(nameOf, n, [])); } catch (e) { return false; } }
function hrefOf(n) { var h = A(get, n, ["href"]); return h === null ? A(getNS, n, ["http://www.w3.org/1999/xlink", "href"]) : h; }
function away(n) {
  if (!isLink(n)) return false;
  var h = hrefOf(n), o;
  if (h === null) return false;
  try { o = A(originOf, new Url(h, here), []); } catch (e) { return false; }
  return o !== "null" && o !== here;
}
function up(n) { for (var i = 0, p; i < 4; i++) { try { if ((p = A(ups[i], n, []))) return p; } catch (e) {} } return null; }
function linkOf(n, inner) {
  for (var c; n; n = up(n)) {
    if (isLink(n)) return n;
    try { if (!inner && (c = A(controlOf, n, [])) && (c = linkOf(c, true))) return c; } catch (e) {}
  }
  return null;
}
var T = EventTarget.prototype, H = HTMLElement.prototype, dispatch = T.dispatchEvent, click = H.click, path = Event.prototype.composedPath, prevent = Event.prototype.preventDefault, Ev = MouseEvent, mine;
// The browser follows no link for the right button, so the page decides first and the guard follows a local link itself.
function press(t, l) {
  var ev = new Ev("click", { __proto__: null, bubbles: true, cancelable: true, composed: true, button: 2 }), go, h;
  mine = ev;
  O(ev, "button", { __proto__: null, value: 0 });
  go = A(dispatch, t, [ev]);
  h = hrefOf(l);
  if (go && h !== null && !away(l)) w.location.assign(h);
  return go;
}
hook(T, "dispatchEvent", function dispatchEvent(e) {
  var t = this || w, l = A(typeOf, e, []) === "click" ? linkOf(t) : null;
  return l ? press(t, l) : A(dispatch, t, [e]);
});
hook(H, "click", function () { var l = linkOf(this); if (l) press(this, l); else A(click, this, []); });
// On any element: composedPath does not show a link that <use> draws.
function odd(e) { for (var i = 0; i < 5; i++) if (A(keys[i], e, [])) return true; return false; }
["click", "auxclick", "mousedown"].forEach(function (k) {
  w.addEventListener(k, function (e) {
    try { if (k !== "mousedown" && e !== mine && odd(e)) return A(prevent, e, []); } catch (x) {}
    for (var p = A(path, e, []), i = 0; i < p.length; i++) if (away(p[i])) return A(prevent, e, []);
  }, true);
});
`;

/** Indentation is dropped, as in the bridge: the script is inlined into every board. */
export const GUARD_SOURCE = `(function(){"use strict";${BODY}})();`.replace(/\n +/g, "\n");

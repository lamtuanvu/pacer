// The bridge script the preview route inlines into board HTML (phase 2). It lets the canvas page
// ask a board frame for the element under a click, find anchored elements, highlight and scroll.
// It reads no storage, makes no requests, defines no globals (one IIFE) and only talks over the
// MessagePort the canvas page transfers in the first `pacer-canvas-init` message. It listens in the
// capture phase before any board script and stops that message, so the board never sees the port. The selector
// builder and message validation are the pure functions of bridge-protocol.ts, embedded as text.
import { BRIDGE_INIT_TYPE, BRIDGE_VERSION, buildSelector, parseToFrame } from "./bridge-protocol";

export { BRIDGE_VERSION } from "./bridge-protocol";

const BODY = `
var win = window, doc = document, host = win.parent;
var post = MessagePort.prototype.postMessage;
var port = null, done = false, pick = false, mark = null, queued = false, last = "";
function count(s) { try { return doc.querySelectorAll(s).length; } catch (e) { return 0; } }
function norm(el) { return (el.textContent || "").replace(/\\s+/g, " ").trim(); }
function send(m) { if (port) { try { post.call(port, m); } catch (e) {} } }
function hitOf(el) {
  if (!el || el.nodeType !== 1) return null;
  var sel = buildSelector(el, count);
  if (!sel) return null;
  var r = el.getBoundingClientRect();
  return { selector: sel, text: norm(el).slice(0, 200).trim(), rect: { x: r.left + (win.pageXOffset || 0), y: r.top + (win.pageYOffset || 0), w: r.width, h: r.height } };
}
function bySel(s) { try { return hitOf(doc.querySelector(s)); } catch (e) { return null; } }
function starts(el, t) { var n = el.tagName; return n !== "SCRIPT" && n !== "STYLE" && n !== "NOSCRIPT" && norm(el).indexOf(t) === 0; }
function byText(t) {
  var all = doc.body ? doc.body.getElementsByTagName("*") : [], n = Math.min(all.length, 3000), m = null, i;
  for (i = 0; i < n; i++) { if (starts(all[i], t)) { m = all[i]; break; } }
  while (m) {
    var next = null, j;
    for (j = 0; j < m.children.length; j++) { if (starts(m.children[j], t)) { next = m.children[j]; break; } }
    if (!next) break;
    m = next;
  }
  return hitOf(m);
}
function size() { var e = doc.documentElement; return { w: Math.ceil(e.scrollWidth), h: Math.ceil(e.scrollHeight) }; }
function resized() {
  if (queued) return;
  queued = true;
  win.requestAnimationFrame(function () {
    queued = false;
    var s = size(), k = s.w + "x" + s.h;
    if (k !== last) { last = k; send({ t: "resized", size: s }); }
  });
}
function onClick(e) {
  if (!e.isTrusted) return;
  e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation();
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
  doc.documentElement.appendChild(mark);
}
function onMessage(e) {
  var m = parseToFrame(e.data);
  if (!m) return;
  if (m.t === "pick") {
    if (m.on && !pick) win.addEventListener("click", onClick, true);
    if (!m.on && pick) win.removeEventListener("click", onClick, true);
    pick = m.on;
  } else if (m.t === "locate") {
    send({ t: "located", id: m.id, items: m.anchors.map(function (a) { return { key: a.key, bySelector: a.selector ? bySel(a.selector) : null, byText: a.text ? byText(a.text) : null }; }) });
  } else if (m.t === "highlight") {
    highlight(m.selector);
  } else if (m.t === "scroll") {
    try { var el = doc.querySelector(m.selector); if (el) el.scrollIntoView({ block: "center", inline: "nearest" }); } catch (e) {}
  }
}
function onInit(e) {
  var d = e.data;
  if (!e.isTrusted || host === win || e.source !== host || !d || d.t !== ${JSON.stringify(BRIDGE_INIT_TYPE)} || d.v !== ${BRIDGE_VERSION}) return;
  e.stopImmediatePropagation();
  if (done) return;
  done = true;
  if (!e.ports || !e.ports[0]) return;
  port = e.ports[0];
  port.onmessage = onMessage;
  var s = size();
  last = s.w + "x" + s.h;
  send({ t: "ready", v: ${BRIDGE_VERSION}, size: s });
  if (win.ResizeObserver) new win.ResizeObserver(resized).observe(doc.documentElement);
}
win.addEventListener("message", onInit, true);
`;

export const BRIDGE_SOURCE = `(function(){"use strict";var buildSelector=${buildSelector.toString()};var parseToFrame=${parseToFrame.toString()};${BODY}})();`;

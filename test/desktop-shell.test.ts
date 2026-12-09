import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const script = readFileSync(new URL("../desktop/ui/shell.js", import.meta.url), "utf8");
const html = readFileSync(new URL("../desktop/ui/index.html", import.meta.url), "utf8");
const deliver = readFileSync(new URL("../desktop/ui/shell-deliver.js", import.meta.url), "utf8").trimEnd();
/** `early` deliveries arrive as the native shell sends them before the deferred shell script runs. */
function shell(search: string, early: [string, unknown][] = []) {
  const elements = new Map<string, any>();
  const timers: (() => void)[] = [];
  const timeouts = new Map<number, { at: number; fn: () => void }>();
  let now = 0, nextTimeout = 1;
  let focused: any = null;
  const location = { search, href: `tauri://localhost/index.html${search}` };
  const append = (...children: any[]) => {
    for (const child of children) if (child.id) elements.set(`#${child.id}`, child);
  };
  const document = {
    createElement(tag: string) { return { tag, hidden: false, textContent: "", className: "", append }; },
    querySelector(selector: string) {
      if (!elements.has(selector)) {
        const tag = selector.startsWith("#") ? html.match(new RegExp(`<[^>]+id="${selector.slice(1)}"[^>]*>`))?.[0] || "" : "";
        const listeners = new Map<string, () => void>();
        const element: any = {
          append, before: append, tag: tag.match(/^<(\w+)/)?.[1] || "",
          hidden: /\bhidden\b/.test(tag), checked: /\bchecked\b/.test(tag), disabled: /\bdisabled\b/.test(tag),
          href: tag.match(/href="([^"]*)"/)?.[1] || "", value: "", textContent: "", breaks: 0, attributes: new Map<string, string>(),
          setAttribute(name: string, value: string) { element.attributes.set(name, value); },
          removeAttribute(name: string) { element.attributes.delete(name); },
          getAttribute(name: string) { return element.attributes.get(name) ?? null; },
          set innerHTML(_: string) { throw new Error("Shell details must use textContent"); },
          replaceChildren(...nodes: any[]) {
            element.textContent = nodes.map(node => typeof node === "string" ? node : node.textContent).join("");
            element.breaks = nodes.filter(node => node?.tag === "wbr").length;
            element.children = nodes;
          },
          focus() { focused = element; },
          addEventListener(event: string, listener: () => void) { listeners.set(event, listener); },
          dispatch(event: string) { listeners.get(event)?.(); },
        };
        elements.set(selector, element);
      }
      return elements.get(selector);
    },
    body: { classList: { add() {} } },
    readyState: early.length ? "interactive" : "complete",
  };
  const windowListeners = new Map<string, () => void>();
  const loadListeners: (() => void)[] = [];
  const window: any = { addEventListener(event: string, listener: () => void) { if (event === "load") loadListeners.push(listener); else windowListeners.set(event, listener); } };
  const context = { document, window, location, URLSearchParams,
    Date: { now: () => now }, setInterval: (fn: () => void) => timers.push(fn), clearInterval() {},
    setTimeout: (fn: () => void, ms: number) => { timeouts.set(nextTimeout, { at: now + ms, fn }); return nextTimeout++; },
    clearTimeout: (id: number) => timeouts.delete(id) };
  const send = (name: string, data: unknown) => runInNewContext(`${deliver}(${JSON.stringify(name)}, ${JSON.stringify(data)});`, context);
  for (const [name, data] of early) send(name, data);
  runInNewContext(script, context);
  return { element: document.querySelector, render: window.renderShell, takeover: window.renderTakeover, location, send, window,
    load() { document.readyState = "complete"; for (const listener of loadListeners.splice(0)) listener(); },
    focused: () => focused, windowEvent: (event: string) => windowListeners.get(event)?.(),
    wait(ms: number) {
      now += ms;
      for (const [id, timeout] of [...timeouts]) if (timeout.at <= now) { timeouts.delete(id); timeout.fn(); }
    },
    advance(seconds: number) { now += seconds * 1000; timers.at(-1)?.(); } };
}

const PAGE_NONCE = Array.from({ length: 64 }, (_, i) => (i % 16).toString(16)).join("");
const inspection = {
  currentPath: "/tmp/pacer-fixture/a-rather-long-checkout-directory/.local/bin/pacer",
  currentVersion: "0.2.4", replacementPath: "/Applications/pacer.app/Contents/Resources/pacer",
  label: "com.pacer.serve", port: 4317, dataHome: "/tmp/pacer-fixture/.pacer", work: { tasks: 2, terminals: null },
};
const internal = /\b(prepared|stopping|switched|verifying|restoring|committed|recovery-failed|redetect|interrupted:|identity|verify:|helper:)\b/;

test("takeover offer has its own heading, no spinner and a tray pointer", () => {
  const page = shell("?state=takeover");
  expect(page.element("h1").textContent).toBe("Use the app's service");
  expect(page.element("#spinner").hidden).toBe(true);
  expect(page.element("#takeover").hidden).toBe(false);
  expect(page.element("#message").hidden).toBe(true);
  // A later diagnosis render (for example after the tray reloads) keeps the decision page.
  page.render({ page: "takeover" });
  expect(page.element("h1").textContent).toBe("Use the app's service");
  expect(page.element("#takeover").hidden).toBe(false);
  page.render({ page: "starting" });
  expect(page.element("#takeover").hidden).toBe(true);
  const tray = shell("?state=takeover&compact=1");
  expect(tray.element("#takeover").hidden).toBe(true);
  expect(tray.element("#message").textContent).toBe("Open the pacer window to review replacing the service.");
  // The tray has its own short progress status, not the window's "continues on its own" copy.
  const progress = shell("?state=takeoverProgress&compact=1").element("#message").textContent;
  expect(progress).toBe("pacer is replacing the service. Open the pacer window for details.");
  expect(progress).not.toContain("This window");
});

test("takeover details are literal, fully readable and use one spelling for unknown values", () => {
  const page = shell("?state=takeover");
  page.takeover({ inspection, progress: null, token: PAGE_NONCE });
  expect(page.element("#takeover-current").textContent).toBe(inspection.currentPath);
  // Paths may break only after each separator.
  expect(page.element("#takeover-current").breaks).toBe(inspection.currentPath.split("/").length - 1);
  // Each segment stays whole, so a path never breaks at a hyphen inside a name.
  const segments = page.element("#takeover-current").children.filter((node: any) => node.tag === "span");
  expect(segments.map((node: any) => node.textContent)).toEqual(inspection.currentPath.split("/").filter(Boolean));
  expect(segments.every((node: any) => node.className === "path-part")).toBe(true);
  // A service label breaks only after a dot, never inside its hash.
  const label = "com.pacer.live.83f409bc51037fedfe821ca66eec969d.service";
  page.takeover({ inspection: { ...inspection, label }, progress: null, token: PAGE_NONCE });
  expect(page.element("#takeover-label").textContent).toBe(label);
  expect(page.element("#takeover-label").breaks).toBe(4);
  expect(page.element("#takeover-label").children.filter((node: any) => node.tag === "span").map((node: any) => node.textContent))
    .toEqual(["com.", "pacer.", "live.", "83f409bc51037fedfe821ca66eec969d.", "service"]);
  expect(page.element("#takeover-replacement").textContent).toBe(inspection.replacementPath);
  expect(page.element("#takeover-home").textContent).toBe(inspection.dataHome);
  expect(page.element("#takeover-version").textContent).toBe("0.2.4");
  expect(page.element("#takeover-port").textContent).toBe("4317");
  expect(page.element("#takeover-tasks").textContent).toBe("2");
  expect(page.element("#takeover-terminals").textContent).toBe("Unknown");
  page.takeover({ inspection: null, progress: null, token: PAGE_NONCE });
  for (const id of ["#takeover-current", "#takeover-version", "#takeover-port", "#takeover-tasks"]) expect(page.element(id).textContent).toBe("Unknown");
  expect(html).not.toMatch(/>unknown</);
  const path = '/tmp/<img src=x onerror="alert(1)">/pacer';
  page.takeover({ inspection: { ...inspection, currentPath: path }, progress: null, token: PAGE_NONCE });
  expect(page.element("#takeover-current").textContent).toBe(path);
});

test("takeover actions are buttons that navigate only with the injected single-use token", () => {
  // Explicit tabindex keeps them on the Tab order in WKWebView without Full Keyboard Access.
  expect(html).toMatch(/<input id="takeover-relink" type="checkbox" tabindex="0">/);
  expect(html).toMatch(/<button type="button" id="takeover-confirm" class="button primary" tabindex="0">Use the app's service<\/button>/);
  expect(html).toMatch(/<button type="button" id="takeover-dismiss" class="button" tabindex="0">Not now<\/button>/);
  expect(html).toMatch(/<button type="button" id="takeover-continue" class="button primary" tabindex="0"[^>]*>Continue current service<\/button>/);
  expect(html).toMatch(/<button type="button" id="takeover-retry" class="button" tabindex="0"[^>]*>Review service replacement<\/button>/);
  expect(html).not.toMatch(/action\/takeover-/);
  const page = shell("?state=takeover");
  const before = page.location.href;
  // No actions, and no navigation, until the native shell supplies a token.
  expect(page.element("#takeover-actions").hidden).toBe(true);
  page.element("#takeover-confirm").dispatch("click");
  expect(page.location.href).toBe(before);
  page.takeover({ inspection, progress: null, token: PAGE_NONCE });
  expect(page.element("#takeover-actions").hidden).toBe(false);
  expect(page.element("#takeover-relink").checked).toBe(false);
  page.element("#takeover-relink").checked = true;
  page.wait(1000);
  page.element("#takeover-confirm").dispatch("click");
  expect(page.location.href).toBe(`tauri://localhost/action/takeover-confirm?relink=1&token=${PAGE_NONCE}`);
  // The token is used once, focus moves to the status and the choice is locked.
  expect(page.element("#takeover-actions").hidden).toBe(true);
  expect(page.element("#takeover-relink").disabled).toBe(true);
  expect(page.focused()).toBe(page.element("#takeover-progress"));
  page.location.href = before;
  page.element("#takeover-dismiss").dispatch("click");
  expect(page.location.href).toBe(before);
  page.takeover({ inspection, progress: null, token: PAGE_NONCE });
  page.element("#takeover-dismiss").dispatch("click");
  expect(page.location.href).toBe(`tauri://localhost/action/takeover-dismiss?token=${PAGE_NONCE}`);
});

test("takeover confirm ignores clicks for a second after the offer appears or regains focus", () => {
  const page = shell("?state=takeover");
  const before = page.location.href;
  page.takeover({ inspection, progress: null, token: PAGE_NONCE });
  // During the hold the button says it is unavailable, stays focusable and keeps its name.
  const confirm = page.element("#takeover-confirm");
  expect(confirm.getAttribute("aria-disabled")).toBe("true");
  expect(confirm.disabled).toBe(false);
  page.wait(999);
  expect(confirm.getAttribute("aria-disabled")).toBe("true");
  confirm.dispatch("click");
  // Ignored, not consumed: the actions and token stay.
  expect(page.location.href).toBe(before);
  expect(page.element("#takeover-actions").hidden).toBe(false);
  // A periodic re-render with the same token keeps the page armed.
  page.wait(1);
  expect(confirm.getAttribute("aria-disabled")).toBeNull();
  page.takeover({ inspection, progress: null, token: PAGE_NONCE });
  expect(confirm.getAttribute("aria-disabled")).toBeNull();
  // Regaining focus shows the hold again until it ends.
  page.windowEvent("focus");
  expect(confirm.getAttribute("aria-disabled")).toBe("true");
  page.element("#takeover-confirm").dispatch("click");
  expect(page.location.href).toBe(before);
  page.wait(1000);
  expect(confirm.getAttribute("aria-disabled")).toBeNull();
  page.element("#takeover-confirm").dispatch("click");
  expect(page.location.href).toBe(`tauri://localhost/action/takeover-confirm?relink=0&token=${PAGE_NONCE}`);
  // A new candidate brings a new token and a new delay.
  const next = shell("?state=takeover");
  next.takeover({ inspection, progress: null, token: PAGE_NONCE });
  next.wait(1000);
  next.takeover({ inspection, progress: null, token: PAGE_NONCE.replace("0", "f") });
  next.element("#takeover-confirm").dispatch("click");
  expect(next.location.href).toBe("tauri://localhost/index.html?state=takeover");
  // Not now is never delayed.
  next.element("#takeover-dismiss").dispatch("click");
  expect(next.location.href).toContain("takeover-dismiss");
});

test("takeover progress is plain copy, keeps focus and re-enables the offer only after an error", () => {
  const page = shell("?state=takeover");
  page.takeover({ inspection, progress: null, token: PAGE_NONCE });
  const copy = {
    prepared: "Checking the current service…", stopping: "Stopping the current service…",
    switched: "Starting the app's service…", verifying: "Checking the app's service…",
    restoring: "Restoring your current service…", committed: "The app's service is running.",
  };
  for (const [state, text] of Object.entries(copy)) {
    page.takeover({ inspection, progress: { state, error: "verify:unavailable" }, token: null });
    expect(page.element("#takeover-progress").textContent).toBe(text);
    expect(page.element("#takeover-progress").textContent).not.toMatch(internal);
    expect(page.element("#takeover-actions").hidden).toBe(true);
    expect(page.element("#takeover-relink").disabled).toBe(true);
  }
  expect(page.focused()).toBe(page.element("#takeover-progress"));
  page.takeover({ inspection, progress: { state: "committed", error: "relink" }, token: null });
  expect(page.element("#takeover-progress").textContent).toBe("The app's service is running, but the terminal command still runs the other build.");
  page.takeover({ inspection, progress: { state: "error", error: null }, token: PAGE_NONCE });
  expect(page.element("#takeover-progress").textContent).toBe("The service wasn't replaced, and nothing was changed. You can try again.");
  expect(page.element("#takeover-actions").hidden).toBe(false);
  expect(page.element("#takeover-relink").disabled).toBe(false);
  page.takeover({ inspection, progress: { state: "unheard-of" }, token: null });
  expect(page.element("#takeover-progress").textContent).toBe("Replacing the service…");
});

test("takeover outcomes explain reasons in plain copy and never show codes or update wording", () => {
  for (const [reason, text] of [
    ["redetect:identity", "The service changed after you reviewed it, so pacer left it as it was."],
    ["verify:unavailable", "The app's service didn't start correctly, so pacer put your current service back."],
    ["interrupted:switch-registration", "The replacement was interrupted, so pacer put your current service back."],
    ["stop-original:identity", "pacer couldn't stop the current service, so it kept it running."],
    ["helper:io", "pacer put your current service back."],
    [null, "pacer put your current service back."],
  ]) {
    const page = shell("?state=takeoverRestored");
    page.render({ page: "takeoverRestored", error: reason });
    expect(page.element("h1").textContent).toBe("Kept your current service");
    expect(page.element("#message").textContent).toBe(text);
    expect(page.element("#message").textContent).not.toMatch(internal);
    expect(page.element("#takeover-restored").hidden).toBe(false);
    expect(page.element("#spinner").hidden).toBe(true);
  }
  const restored = shell("?state=takeoverRestored");
  restored.render({ page: "takeoverRestored", error: "verify:unavailable" });
  expect(restored.element("#takeover-restored-actions").hidden).toBe(true);
  // The note describes the button, so it appears only with it.
  expect(restored.element("#takeover-continue-note").hidden).toBe(true);
  restored.takeover({ inspection: null, progress: null, token: PAGE_NONCE });
  expect(restored.element("#takeover-restored-actions").hidden).toBe(false);
  expect(restored.element("#takeover-continue-note").hidden).toBe(false);
  expect(html).toContain("Continuing hides this offer for this build of the current service.");
  restored.element("#takeover-continue").dispatch("click");
  expect(restored.location.href).toBe(`tauri://localhost/action/takeover-dismiss?token=${PAGE_NONCE}`);
  // Review carries the same single-use token, to the action that keeps the offer.
  expect(html).toContain("Review service replacement opens it again; nothing changes until you confirm it.");
  const retry = shell("?state=takeoverRestored");
  retry.render({ page: "takeoverRestored", error: "stop-original:identity" });
  const untouched = retry.location.href;
  retry.element("#takeover-retry").dispatch("click");
  expect(retry.location.href).toBe(untouched);
  retry.takeover({ inspection: null, progress: null, token: PAGE_NONCE });
  retry.element("#takeover-retry").dispatch("click");
  expect(retry.location.href).toBe(`tauri://localhost/action/takeover-retry?token=${PAGE_NONCE}`);
  // The token is used once: a second click does nothing.
  retry.location.href = untouched;
  retry.element("#takeover-retry").dispatch("click");
  retry.element("#takeover-continue").dispatch("click");
  expect(retry.location.href).toBe(untouched);

  const failed = shell("?state=takeoverFailed");
  failed.render({ page: "takeoverFailed", error: "restore-registration:identity" });
  expect(failed.element("h1").textContent).toBe("Service replacement needs attention");
  expect(failed.element("#message").textContent).toContain("couldn't put your previous service back on its own");
  expect(failed.element("#message").textContent).toContain("leave those files as they are");
  expect(failed.element("#message").textContent).not.toMatch(/update|internal|restore-registration/i);
  expect(failed.element("#report-issue").hidden).toBe(false);
  expect(shell("?state=takeoverFailed&compact=1").element("#message").textContent).toContain("github.com/lamtuanvu/pacer/issues");
  // A record pacer cannot read is kept as evidence and never claimed as a failed restore.
  const unreadable = shell("?state=takeoverFailed");
  unreadable.render({ page: "takeoverFailed", error: "journal:unreadable" });
  expect(unreadable.element("h1").textContent).toBe("Service replacement needs attention");
  expect(unreadable.element("#message").textContent).toBe("pacer couldn't read its record of a service replacement, so it can't tell which service is set up. pacer kept that record in your pacer folder; leave those files as they are. Quit pacer, then report the problem.");
  expect(unreadable.element("#report-issue").hidden).toBe(false);
  // An unfinished record from another app copy or before a restart is left alone, not recovered.
  const foreign = shell("?state=takeoverFailed");
  foreign.render({ page: "takeoverFailed", error: "journal:foreign" });
  expect(foreign.element("h1").textContent).toBe("Service replacement needs attention");
  expect(foreign.element("#message").textContent).toBe("pacer found an unfinished service replacement that this app didn't start since your Mac last started up, so it won't change the service on its own. pacer kept the record in your pacer folder; leave those files as they are. Quit pacer, then report the problem.");
  expect(foreign.element("#message").textContent).not.toMatch(/journal|foreign|boot/i);
  expect(foreign.element("#report-issue").hidden).toBe(false);

  const progress = shell("?state=takeoverProgress");
  expect(progress.element("h1").textContent).toBe("Replacing the pacer service");
  expect(progress.element("#message").textContent).not.toMatch(/update/i);
  expect(progress.element("#spinner").hidden).toBe(false);
  expect(progress.element("#takeover").hidden).toBe(true);
});

test("takeover warning is body text with warning tokens and a text label", () => {
  expect(html).toMatch(/<p class="callout-warn"><strong>Warning:<\/strong> pacer cannot confirm this build is idle\. Running work may be interrupted\.<\/p>/);
  const css = readFileSync(new URL("../desktop/ui/shell.css", import.meta.url), "utf8");
  expect(css).toMatch(/\.callout-warn \{[^}]*var\(--warn-bg\)[^}]*var\(--warn-fg\)/);
  expect(css).not.toMatch(/\.callout-warn \{[^}]*font-size/);
  expect(css).toMatch(/\.button:focus-visible \{ outline: 2px solid var\(--focus\)/);
});

test("takeover paths and labels break only at separators and never clip", () => {
  const css = readFileSync(new URL("../desktop/ui/shell.css", import.meta.url), "utf8");
  // Segments never break inside; a segment wider than the column scrolls instead (UI-11).
  expect(css).toMatch(/\.path--wrap \{ white-space: normal; overflow-x: auto; \}/);
  expect(css).toMatch(/\.path-part \{ white-space: nowrap; \}/);
  expect(css).not.toMatch(/overflow-wrap: anywhere; overflow-x/);
});

test("takeover detail labels align with their values", () => {
  const css = readFileSync(new URL("../desktop/ui/shell.css", import.meta.url), "utf8");
  // The grid reset must win over the stacked list margins, by specificity and order.
  const reset = css.indexOf(".install-details.install-details--grid dt, .install-details.install-details--grid dd { margin: 0; }");
  expect(reset).toBeGreaterThan(-1);
  expect(reset).toBeGreaterThan(css.indexOf(".install-details dt {"));
  expect(reset).toBeGreaterThan(css.indexOf(".install-details dd {"));
});

test("takeover counts sit under the warning, above the pinned choice", () => {
  const section = html.slice(html.indexOf('<section id="takeover"'), html.indexOf('<section id="takeover-restored"'));
  const order = ["callout-warn", 'id="takeover-tasks"', 'id="takeover-terminals"', 'id="takeover-current"', 'class="takeover-choice"'].map(text => section.indexOf(text));
  expect(order.every(index => index > -1)).toBe(true);
  expect([...order].sort((a, b) => a - b)).toEqual(order);
});

test("a held confirm button looks unavailable with the app's disabled style", () => {
  const css = readFileSync(new URL("../desktop/ui/shell.css", import.meta.url), "utf8");
  expect(css).toMatch(/\.button\[aria-disabled="true"\], \.button\.primary\[aria-disabled="true"\]:hover \{ opacity: 0\.5; cursor: not-allowed; \}/);
});

test("takeover disabled choice and progress focus are visible with shell tokens", () => {
  const css = readFileSync(new URL("../desktop/ui/shell.css", import.meta.url), "utf8");
  expect(css).toMatch(/\.consent-row input:disabled::before \{[^}]*var\(--line\)[^}]*\}/);
  expect(css).toMatch(/\.consent-row input:checked:disabled::before \{[^}]*var\(--ink-muted\)[^}]*\}/);
  expect(css).toMatch(/\.consent-row input:disabled \+ label \{[^}]*color: var\(--ink-muted\)/);
  expect(css).toMatch(/#takeover-progress:focus-visible \{ outline: 2px solid var\(--focus\); outline-offset: 2px; \}/);
});

test("takeover choice stays visible at the default window height", () => {
  // Checkbox, status and actions stay pinned to the bottom of the window while the details scroll.
  expect(html).toMatch(/<div class="takeover-choice">\s*<div class="consent-row">[\s\S]*id="takeover-progress"[\s\S]*id="takeover-actions"[\s\S]*?<\/div>\s*<\/div>\s*<\/section>/);
  const css = readFileSync(new URL("../desktop/ui/shell.css", import.meta.url), "utf8");
  expect(css).toMatch(/\.takeover-choice \{ position: sticky; bottom: 0;[^}]*background: var\(--surface-page\)/);
});

test("recoverable states show only automatic starting status", () => {
  for (const state of ["not_installed", "stopped", "busy", "starting", "ready", "unavailable", "startFailed"]) {
    const page = shell(`?state=${state}`);
    expect(page.element("h1").textContent).toBe("Starting pacer…");
    expect(page.element("#message").hidden).toBe(true);
    expect(page.element("#privacy").hidden).toBe(true);
    expect(page.element("#install-help").hidden).toBe(true);
  }
  const html = readFileSync(new URL("../desktop/ui/index.html", import.meta.url), "utf8");
  expect(html).not.toMatch(/Try again|Start pacer|Restart pacer|pacer service install|id="command"/);
});

test("permission preview uses only the basename and an OS settings link", () => {
  const page = shell("?state=permission&path=/Volumes/External/Project");
  expect(page.element("#message").textContent).toBe("macOS needs your permission for pacer to read Project. Click Allow in the macOS dialog.");
  expect(page.element("#privacy").hidden).toBe(false);
  const html = readFileSync(new URL("../desktop/ui/index.html", import.meta.url), "utf8");
  expect(html).toContain('href="x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders"');
  page.render({ page: "permission" });
  expect(page.element("#message").textContent).toContain("your external drive");
  page.render({ page: "starting" });
  expect(page.element("#privacy").hidden).toBe(true);
  expect(page.element("#message").hidden).toBe(true);
});

test("consent detection preview and incompatible installs have no recovery buttons", () => {
  expect(shell("?state=busy&prompt=1").element("#message").textContent).toContain("Click Allow");
  for (const state of ["oldService", "oldApp", "protocol"]) {
    const page = shell(`?state=${state}`);
    expect(page.element("#message").textContent).toContain("Install");
    expect(page.element("#privacy").hidden).toBe(true);
  }
});

test("older live service explains missing screens and keeps current work reachable", () => {
  const page = shell("?state=outdatedService&installed=0.9.0&version=0.10.0");
  expect(page.element("h1").textContent).toBe("Your service needs an update");
  // Persistent workbench design §9 keeps an actionable version warning and
  // Continue current work; the bundled page gates individual features on hello.ops.
  // docs/specs/2026-10-31-persistent-workbench-design.md
  expect(page.element("#message").textContent).toContain("The running service is older than this app");
  expect(page.element("#message").textContent).toContain("Update it for the current controls");
  expect(page.element("#live-service-version").textContent).toBe("0.9.0");
  expect(page.element("#desktop-release-version").textContent).toBe("0.10.0");
  expect(page.element("#outdated-service").hidden).toBe(false);
  expect(page.element("#continue-old-service").href).toBe("tauri://localhost/action/continue-old-service");
  expect(page.element("#service-update-guide").hidden).toBe(false);
  expect(page.element("#spinner").hidden).toBe(true);
  page.render({page:"starting"});
  expect(page.element("#outdated-service").hidden).toBe(true);
});

test("missing service release is never presented as current", () => {
  const page = shell("?state=unverifiedService&version=0.10.0");
  expect(page.element("h1").textContent).toBe("Check the service version");
  expect(page.element("#live-service-version").textContent).toBe("Unknown");
  expect(page.element("#outdated-service").hidden).toBe(false);
});

test("shell uses the server page's current design tokens", () => {
  const tokens = readFileSync(new URL("../app/src/ds/tokens.css", import.meta.url), "utf8");
  const css = readFileSync(new URL("../desktop/ui/shell.css", import.meta.url), "utf8");
  expect(css.startsWith(tokens)).toBe(true);
});

test("Starting pacer shows a subtle spinner that stops for reduced motion", async () => {
  const html = await Bun.file("desktop/ui/index.html").text(), css = await Bun.file("desktop/ui/shell.css").text(), js = await Bun.file("desktop/ui/shell.js").text();
  expect(html).toContain('id="spinner"');
  expect(css).toMatch(/\.spinner\s*\{[^}]*animation:\s*pacer-spin/);
  expect(css).toMatch(/prefers-reduced-motion:\s*reduce\)\s*\{\s*\.spinner\s*\{[^}]*animation:\s*none/);
  // Progress pages (installing, rolling back) keep the spinner; the other pages stop it.
  expect(js).toContain("document.querySelector('#spinner').hidden = permission || (Boolean(pages[detail.page]) && !progress.includes(detail.page));");
  expect(js).toMatch(/progress\s*=\s*\[[^\]]*'installing'[^\]]*'rollingBack'/);
});


test("stuck sign-in explains the failure, logs and background retries without a spinner", () => {
  const page = shell("?state=stuck");
  page.render({ page: "stuck", error: "Session exchange failed (HTTP 401)" });
  expect(page.element("h1").textContent).toContain("could not finish signing in");
  expect(page.element("#message").textContent).toContain("Session exchange failed (HTTP 401)");
  expect(page.element("#message").textContent).toContain("Retrying automatically");
  expect(page.element("#message").textContent).toContain("~/Library/Logs/pacer/desktop.log");
  expect(page.element("#message").hidden).toBe(false);
  expect(page.element("#spinner").hidden).toBe(true);
  page.render({ page: "starting" });
  expect(page.element("#message").hidden).toBe(true);
  expect(page.element("#spinner").hidden).toBe(false);
});

test("missing CLI page names the cause and links the install guide", () => {
  const page = shell("?state=install");
  expect(page.element("h1").textContent).toBe("pacer needs its command-line tool");
  expect(page.element("#message").textContent).toBe("The pacer app runs its background service through the pacer command-line tool, which isn't installed. Install it and this window continues on its own.");
  expect(page.element("#install-help").hidden).toBe(false);
  expect(page.element("#spinner").hidden).toBe(true);
  const html = readFileSync(new URL("../desktop/ui/index.html", import.meta.url), "utf8");
  expect(html).toContain('id="install-help" href="https://github.com/lamtuanvu/pacer/blob/main/docs/install.md"');
  page.render({ page: "starting" });
  expect(page.element("#install-help").hidden).toBe(true);
});

test("foreign service page names the other pacer folder", () => {
  const page = shell("?state=foreign&path=~/other-pacer");
  expect(page.element("h1").textContent).toBe("Another pacer is running");
  expect(page.element("#message").textContent).toBe("The background service belongs to the pacer folder ~/other-pacer, and this app uses a different one.");
  expect(page.element("#foreign").hidden).toBe(false);
  expect(html).toMatch(/<section id="foreign" hidden>[\s\S]*<code>pacer service uninstall<\/code>[\s\S]*<\/section>/);
  expect(page.element("#install-help").hidden).toBe(true);
  expect(page.element("#spinner").hidden).toBe(true);
  page.render({ page: "starting" });
  expect(page.element("#foreign").hidden).toBe(true);
});

test("foreign service page names the ports when only the port differs", () => {
  const page = shell("?state=foreign&path=~/.pacer&port=5000&appPort=4317");
  expect(page.element("h1").textContent).toBe("Another pacer is running");
  expect(page.element("#message").textContent).toBe("The background service for the pacer folder ~/.pacer runs on port 5000, and this app uses port 4317.");
  expect(page.element("#foreign").hidden).toBe(false);
});

test.each([
  ["welcome", "Your planner plans. Your other agents do the work.", "#begin", "begin"],
  ["consent", "Here's what pacer will change", "#agree", "consent?path=0"],
  ["existing", "You already have pacer", "#use-app", "use-app"],
  ["incomplete", "This copy of pacer is incomplete", "#download", "download"],
])("%s shows its title and primary action", (state, title, action, sentinel) => {
  const page = shell(`?state=${state}`);
  expect(page.element("h1").textContent).toBe(title);
  expect(page.element(action).href).toBe(`tauri://localhost/action/${sentinel}`);
  expect(page.element(`#${state}`).hidden).toBe(false);
  expect(page.element("#spinner").hidden).toBe(true);
  page.render({ page: "starting" });
  expect(page.element(`#${state}`).hidden).toBe(true);
  expect(page.element("#spinner").hidden).toBe(false);
});

test("consent offers PATH changes only when needed and a shell file is available", () => {
  const page = shell("?state=consent&onPath=false&rc=~%2F.zshrc");
  expect(page.element("#path-row").hidden).toBe(false);
  expect(page.element("#rc").textContent).toBe("~/.zshrc");
  expect(page.element("#path").checked).toBe(false);
  for (const detail of [{ onPath: true, rc: "~/.zshrc" }, { onPath: false }, { rc: "~/.zshrc" }]) {
    page.render({ page: "consent", ...detail });
    expect(page.element("#path-row").hidden).toBe(true);
    expect(page.element("#agree").href).toBe("tauri://localhost/action/consent?path=0");
  }
});

test("PATH choice updates consent, survives refreshes and resets after leaving consent", () => {
  const page = shell("?state=consent");
  const detail = { page: "consent", onPath: false, rc: "~/.bashrc" };
  page.render(detail);
  page.element("#path").checked = true;
  page.element("#path").dispatch("change");
  expect(page.element("#agree").href).toBe("tauri://localhost/action/consent?path=1");
  page.render(detail);
  expect(page.element("#path").checked).toBe(true);
  expect(page.element("#agree").href).toBe("tauri://localhost/action/consent?path=1");
  page.element("#path").checked = false;
  page.element("#path").dispatch("change");
  expect(page.element("#agree").href).toBe("tauri://localhost/action/consent?path=0");
  page.element("#path").checked = true;
  page.render({ page: "welcome" });
  page.render(detail);
  expect(page.element("#path").checked).toBe(false);
});

test("existing installs render paths and versions as literal text", () => {
  const page = shell("?state=existing");
  const path = '/tmp/<img src=x onerror="alert(1)">/pacer';
  page.render({ page: "existing", path, installed: "0.2.2", version: "0.2.3" });
  expect(page.element("#existing-path").textContent).toBe(path);
  expect(page.element("#installed-version").textContent).toBe("0.2.2");
  expect(page.element("#app-version").textContent).toBe("0.2.3");
  expect(page.element("#keep-mine").href).toBe("tauri://localhost/action/keep-mine");
});

test("first-run markup supplies steps, consent controls, back navigation and recovery copy", () => {
  expect(html).toMatch(/<ol\b[^>]*>[\s\S]*?<li>[\s\S]*?<li>[\s\S]*?<li>[\s\S]*?<\/ol>/);
  expect(html).toContain("Takes about three minutes. Nothing changes until you agree.");
  expect(html).toMatch(/<input[^>]*id="service"[^>]*checked[^>]*disabled/);
  expect(html).toMatch(/<label[^>]*for="service"/);
  expect(html).toMatch(/<input[^>]*id="terminal"[^>]*checked[^>]*disabled/);
  expect(html).toMatch(/<label[^>]*for="terminal"/);
  expect(html).toMatch(/<label[^>]*for="path"/);
  expect(html).toContain('# &gt;&gt;&gt; pacer &gt;&gt;&gt;\nexport PATH="$HOME/.local/bin:$PATH"\n# &lt;&lt;&lt; pacer &lt;&lt;&lt;');
  expect(html).toContain('href="tauri://localhost/index.html?state=welcome"');
  expect(html).toContain("Homebrew");
  expect(html).toContain("brew uninstall pacer");
  const page = shell("?state=incomplete");
  expect(page.element("#message").textContent).toBe("The app runs pacer through a command-line tool that should come inside it, and it's missing. Download pacer again and replace this app. Your settings are kept.");
});


test("relink offers recreation and a dismissal for this launch", () => {
  const page = shell("?state=relink");
  expect(page.element("h1").textContent).toBe("pacer's terminal command was removed");
  expect(page.element("#relink").hidden).toBe(false);
  expect(page.element("#recreate-link").textContent).toBe("Recreate it");
  expect(page.element("#recreate-link").href).toBe("tauri://localhost/action/relink");
  expect(page.element("#skip-relink").textContent).toBe("Not now");
  expect(page.element("#skip-relink").href).toBe("tauri://localhost/index.html?state=starting");
  expect(page.element("#spinner").hidden).toBe(true);
  page.render({ page: "permission" });
  expect(page.element("#relink").hidden).toBe(true);
  page.render({ page: "starting" });
  expect(page.element("#relink").hidden).toBe(true);
  expect(page.element("#spinner").hidden).toBe(false);
});

test("an old helper's launch distinguishes installation and rollback without private errors", () => {
  const copy = { installing: "Installing update", rollingBack: "Restoring the previous version" };
  for (const [state, title] of Object.entries(copy)) {
    const page = shell(`?state=${state}`); page.render({ page: state, error: "private-path-and-nonce" });
    expect(page.element("h1").textContent).toBe(title);
    expect(page.element("#message").textContent).not.toContain("private-path-and-nonce");
    expect(page.element("#privacy").hidden).toBe(true); expect(page.element("#install-help").hidden).toBe(true);
  }
  // The tray popover has no report button, so its text names where to report.
  expect(shell("?state=takeoverFailed&compact=1").element("#message").textContent).toContain("report the problem at github.com/lamtuanvu/pacer/issues.");
  expect(shell("?state=takeoverFailed").element("#message").textContent).not.toContain("github.com");
});

test("the page that shows why the service did not start offers Try again", () => {
  const page = shell("?state=stuck");
  expect(page.element("#retry-service").hidden).toBe(false);
  expect(page.element("#retry-service").textContent).toBe("Try again");
  expect(page.element("#retry-service").href).toBe("tauri://localhost/action/retry-service");
  page.render({ page: "starting" });
  expect(page.element("#retry-service").hidden).toBe(true);
  expect(shell("?state=stuck&compact=1").element("#retry-service").hidden).toBe(true);
});

test("reduced motion keeps a visible static spinner arc and the report action is centred", async () => {
  const css = await Bun.file("desktop/ui/shell.css").text();
  expect(css).not.toMatch(/prefers-reduced-motion:\s*reduce\)\s*\{\s*\.spinner\s*\{[^}]*border-top-color/);
  expect(css).toMatch(/\.actions--center\s*\{\s*justify-content:\s*center/);
});

test("fixture shell excludes the production global singleton socket before registering plugins",()=>{
 const source=readFileSync(new URL("../desktop/src-tauri/src/main.rs",import.meta.url),"utf8");
 expect(source).toMatch(/#\[cfg\(not\(feature\s*=\s*"ota-fixture"\)\)\]\s*let app = app\.plugin\(tauri_plugin_single_instance::init/);
 expect(source).toContain('identity["fixtureIsolationProtocol"] = serde_json::json!(1)');
});

test("fixture shell isolates webview storage and excludes global OS integrations",()=>{
 const source=readFileSync(new URL("../desktop/src-tauri/src/main.rs",import.meta.url),"utf8");
 // Persistent workbench design §5: main and tray each load a bundled page;
 // the former service-page builder is gone. Check isolation on every builder.
 // docs/specs/2026-10-31-persistent-workbench-design.md
 const builders = [...source.matchAll(/tauri::WebviewWindowBuilder::new\(app, "(main|tray|service-guidance)",([\s\S]*?)\.build\(\)/g)];
 expect(builders.map(match => match[1]).sort()).toEqual(["main", "service-guidance", "tray"]);
 expect(source.match(/tauri::WebviewWindowBuilder::new\(/g)).toHaveLength(builders.length);
 for (const [, , builder] of builders) {
   expect(builder).toMatch(/WebviewUrl::App\(/);
   expect(builder).toMatch(/\.incognito\(cfg!\(feature\s*=\s*"ota-fixture"\)\)/);
 }
 expect(source).toMatch(/#\[cfg\(not\(feature\s*=\s*"ota-fixture"\)\)\]\s*let app = app\s*\.plugin\(tauri_plugin_deep_link/);
 expect(source).toContain('fn launch_at_login(_app: &AppHandle, _enabled: bool)');
 expect(source).toContain('Launch at login is unavailable in isolated fixtures');
 expect(source).toMatch(/#\[cfg\(not\(feature\s*=\s*"ota-fixture"\)\)\]\s*\{\s*let links = handle.clone/);
 expect(source).toContain('fn notify(_app: &AppHandle, _notification: notifications::Notification) {}');
});

test("older or unverified service guidance is local, bounded and does not offer reconciliation", () => {
  const html = readFileSync(new URL("../desktop/ui/index.html", import.meta.url), "utf8");
  const guidance = html.split('<section id="outdated-service"')[1].split('</section>')[0];
  expect(guidance).toContain('Service ownership and active work are unknown');
  expect(guidance).toContain('terminal sessions');
  expect(guidance).toContain('installation documentation');
  expect(guidance).not.toContain('pacer update');
  expect(guidance).not.toContain('brew upgrade');
  expect(guidance).not.toContain('npm install');
  expect(guidance).toContain('external service');
  expect(guidance).not.toContain('reconcile-confirm');
});


test("bundled fallback guidance is available on connection and recovery states", () => {
  for (const state of ["unavailable", "startFailed", "oldService", "oldApp", "protocol", "stuck", "sessionExpired"]) {
    const page = shell(`?state=${state}`);
    expect(page.element("#service-fallback").hidden).toBe(false);
  }
  const guidance = html.split('<section id="service-fallback"')[1].split('</section>')[0];
  expect(guidance).toContain('installation documentation');
  expect(guidance).not.toMatch(/pacer update|brew upgrade|npm install|action\//);
  expect(shell('?state=welcome').element('#service-fallback').hidden).toBe(true);
});

test("native service guidance has an independent fixed bundled window", () => {
  const source = readFileSync(new URL("../desktop/src-tauri/src/main.rs", import.meta.url), "utf8");
  const menu = readFileSync(new URL("../desktop/src-tauri/src/app_menu.rs", import.meta.url), "utf8");
  const fallback = readFileSync(new URL("../desktop/ui/service-guidance.html", import.meta.url), "utf8");
  expect(menu).toContain('"native.service-guidance" => crate::show_service_guidance(app)');
  expect(source).toContain('("service-guidance", "Service guidance…", true)');
  expect(source).toContain('"service-guidance" => show_service_guidance(app)');
  expect(source).toContain('WebviewUrl::App("service-guidance.html".into())');
  expect(source).toContain('.on_navigation(|_| false)');
  expect(source).toContain('window.set_focus()');
  expect(fallback).toContain("doesn't wait for running tasks or terminal sessions");
  expect(fallback).not.toMatch(/<script|action\/|<form|<button|<a\s/i);
});

test("a restored outcome sent before the deferred shell script runs is shown once the document loads", () => {
  // WebKit reports the bundled document loaded while it is still interactive, so the
  // native shell's only render of a held state can arrive before renderShell exists.
  const token = "c".repeat(64);
  const page = shell("", [
    ["renderShell", { page: "takeoverRestored", error: "verify:unavailable" }],
    ["renderTakeover", { inspection, progress: null, token }],
  ]);
  expect(page.element("h1").textContent).toBe("Starting pacer…");
  page.load();
  expect(page.element("h1").textContent).toBe("Kept your current service");
  expect(page.element("#takeover-restored").hidden).toBe(false);
  expect(page.element("#spinner").hidden).toBe(true);
  expect(page.element("#takeover-restored-actions").hidden).toBe(false);
  // The waiting payload, including the token, was never exposed on window.
  expect(JSON.stringify(page.window.__pacerShellDeliveries)).toBe('{"renderShell":1,"renderTakeover":1}');
  page.element("#takeover-continue").dispatch("click");
  expect(page.location.href).toBe(`tauri://localhost/action/takeover-dismiss?token=${token}`);
});

test("a waiting early delivery never replaces a newer state", () => {
  const page = shell("", [["renderShell", { page: "takeoverProgress" }]]);
  page.send("renderShell", { page: "takeoverRestored" });
  page.load();
  expect(page.element("h1").textContent).toBe("Kept your current service");
  // A direct render after the script ran also supersedes a delivery still waiting for load.
  const late = shell("", [["renderShell", { page: "takeoverProgress" }]]);
  late.send("renderShell", { page: "takeoverRestored" });
  late.load();
  late.send("renderShell", { page: "starting" });
  expect(late.element("h1").textContent).toBe("Starting pacer…");
  const direct = shell("", [["renderShell", { page: "takeoverProgress" }]]);
  direct.send("renderShell", { page: "takeoverRestored" });
  expect(direct.element("h1").textContent).toBe("Kept your current service");
  direct.load();
  expect(direct.element("h1").textContent).toBe("Kept your current service");
});

test("deliveries to a loaded shell render immediately", () => {
  const page = shell("");
  page.send("renderShell", { page: "takeoverRestored" });
  expect(page.element("h1").textContent).toBe("Kept your current service");
});

test("every page shown while the service is down offers the app's own update and the download", () => {
  const label = (id: string) => html.match(new RegExp(`id="${id}"[^>]*>([^<]*)<`))?.[1];
  expect(label("install-latest")).toBe("Install the latest version");
  expect(label("download-latest")).toBe("Download the latest version");
  for (const state of ["stuck", "unavailable", "startFailed", "sessionExpired", "protocol", "oldService", "oldApp", "outdatedService", "unverifiedService", "foreign", "takeoverFailed", "install"]) {
    const page = shell(`?state=${state}`);
    expect(page.element("#app-update").hidden).toBe(false);
    expect(page.element("#install-latest").hidden).toBe(false);
    expect(page.element("#install-latest").href).toBe("tauri://localhost/action/install-latest");
    expect(page.element("#download-latest").hidden).toBe(false);
    expect(page.element("#download-latest").href).toBe("tauri://localhost/action/download");
  }
  // The incomplete page has its own download button.
  const incomplete = shell("?state=incomplete");
  expect(incomplete.element("#app-update").hidden).toBe(false);
  expect(incomplete.element("#download-latest").hidden).toBe(true);
  for (const state of ["starting", "welcome", "consent", "existing", "relink", "takeover", "takeoverProgress"]) {
    expect(shell(`?state=${state}`).element("#app-update").hidden).toBe(true);
  }
  // The previous updater's progress pages may still be running a step: the download only.
  for (const state of ["installing", "rollingBack"]) {
    const page = shell(`?state=${state}`);
    expect(page.element("#app-update").hidden).toBe(false);
    expect(page.element("#install-latest").hidden).toBe(true);
    expect(page.element("#download-latest").hidden).toBe(false);
  }
  // The tray popover offers the update too: before the app first reaches the service it shows
  // only this shell. A permission prompt asks only for permission.
  const tray = shell("?state=stuck&compact=1");
  expect(tray.element("#app-update").hidden).toBe(false);
  expect(tray.element("#install-latest").hidden).toBe(false);
  tray.send("renderAppUpdate", { phase: "available", current: "1.0.0", version: "1.2.0", received: 0, total: null, failure: null, location: null });
  expect(tray.element("#app-update-status").textContent).toContain("1.2.0 is available");
  expect(shell("?state=starting&compact=1").element("#app-update").hidden).toBe(true);
  expect(shell("?state=stuck&prompt=1").element("#app-update").hidden).toBe(true);
});

test("the service pages show the app's update state, and offer only the download where installing cannot work", () => {
  const page = shell("?state=stuck");
  const state = (patch: Record<string, unknown>) => ({ phase: "idle", current: "1.0.0", version: null, received: 0, total: null, failure: null, location: null, ...patch });
  page.send("renderAppUpdate", state({ phase: "available", version: "1.2.0" }));
  expect(page.element("#app-update-status").textContent).toBe("pacer 1.2.0 is available. Installing it restarts the app.");
  expect(page.element("#app-update-status").hidden).toBe(false);
  expect(page.element("#install-latest").className).toBe("button primary");
  page.send("renderAppUpdate", state({ phase: "downloading", version: "1.2.0", received: 50, total: 200 }));
  expect(page.element("#app-update-status").textContent).toBe("Downloading pacer 1.2.0… 25%");
  expect(page.element("#install-latest").hidden).toBe(true);
  expect(page.element("#download-latest").hidden).toBe(false);
  page.send("renderAppUpdate", state({ phase: "failed", version: "1.2.0", failure: { kind: "network", message: "reqwest: private" } }));
  expect(page.element("#app-update-status").textContent).toContain("couldn't reach the update server");
  expect(page.element("#app-update-status").textContent).not.toContain("reqwest");
  expect(page.element("#install-latest").hidden).toBe(false);
  // On the sign-in page the install stays the one primary; it is also the update's retry.
  expect(page.element("#install-latest").className).toBe("button primary");
  expect(page.element("#retry-service").className).toBe("button");
  page.send("renderAppUpdate", state({ phase: "failed", failure: { kind: "permission", message: "x" } }));
  expect(page.element("#install-latest").hidden).toBe(true);
  page.send("renderAppUpdate", state({ phase: "unsupported", location: "translocated" }));
  expect(page.element("#app-update-status").textContent).toContain("Applications folder");
  expect(page.element("#install-latest").hidden).toBe(true);
  expect(page.element("#download-latest").hidden).toBe(false);
  page.send("renderAppUpdate", state({ phase: "upToDate" }));
  expect(page.element("#app-update-status").textContent).toBe("pacer 1.0.0 is the latest version.");
  // The previous updater's progress pages offer the download only, and say nothing else.
  for (const phase of ["idle", "available", "failed", "upToDate"]) {
    const progress = shell("?state=installing");
    progress.send("renderAppUpdate", state({ phase, version: "1.2.0" }));
    expect(progress.element("#app-update-status").textContent).toBe("If this doesn't finish, download the latest version.");
  }
  // Leaving for a page that is not a failure hides it; coming back shows the last state.
  page.render({ page: "starting" });
  expect(page.element("#app-update").hidden).toBe(true);
  page.render({ page: "protocol" });
  expect(page.element("#app-update").hidden).toBe(false);
  expect(page.element("#app-update-status").textContent).toBe("pacer 1.0.0 is the latest version.");
});

test("each service page has exactly one primary action in view", () => {
  // The fake document only knows elements by id, so read each button's section from the markup.
  const section = (id: string) => id === "retry-service" ? "app-update" : id === "report-issue" ? "" : [...html.matchAll(/<section id="([^"]+)"[\s\S]*?<\/section>/g)].find(match => match[0].includes(`id="${id}"`))![1]!;
  const primaries = (page: ReturnType<typeof shell>) => ["install-latest", "retry-service", "continue-old-service", "report-issue", "download"].filter(id => {
    const element = page.element(`#${id}`);
    if (id !== "report-issue" && page.element(`#${section(id)}`).hidden) return false;
    const initial = html.match(new RegExp(`id="${id}" class="([^"]*)"`))?.[1] || "";
    return !element.hidden && (element.className || initial) === "button primary";
  });
  // "Try again" joins the update's own action row rather than a row of its own.
  expect(script).toContain("document.querySelector('#download-latest').before(retry)");
  const state = (patch: Record<string, unknown>) => ({ phase: "idle", current: "1.0.0", version: null, received: 0, total: null, failure: null, location: null, ...patch });
  for (const phase of ["idle", "available", "upToDate", "failed"]) {
    const page = shell("?state=stuck");
    page.send("renderAppUpdate", state({ phase, version: "1.2.0" }));
    expect(primaries(page)).toEqual([phase === "available" || phase === "failed" ? "install-latest" : "retry-service"]);
  }
  const blocked = shell("?state=stuck");
  blocked.send("renderAppUpdate", state({ phase: "downloading", version: "1.2.0" }));
  expect(primaries(blocked)).toEqual(["retry-service"]);
  for (const [name, own] of [["outdatedService", "continue-old-service"], ["takeoverFailed", "report-issue"], ["incomplete", "download"]]) {
    const page = shell(`?state=${name}`);
    page.send("renderAppUpdate", state({}));
    expect(primaries(page)).toEqual([own!]);
    if (name === "incomplete") continue;
    page.send("renderAppUpdate", state({ phase: "available", version: "1.2.0" }));
    expect(primaries(page)).toEqual(["install-latest"]);
  }
});

test("an update state sent before the deferred shell script runs is shown once the document loads", () => {
  const page = shell("", [["renderShell", { page: "stuck" }], ["renderAppUpdate", { phase: "available", current: "1.0.0", version: "1.2.0" }]]);
  page.load();
  expect(page.element("#app-update").hidden).toBe(false);
  expect(page.element("#app-update-status").textContent).toContain("1.2.0");
});

test("the native shell gates the update actions to the pages the bundled shell shows them on", () => {
  const logic = readFileSync(new URL("../desktop/src-tauri/src/logic.rs", import.meta.url), "utf8");
  const js = readFileSync(new URL("../desktop/ui/shell.js", import.meta.url), "utf8");
  const native = logic.match(/pub const SERVICE_FAILURE_PAGES: \[&str; \d+\] = \[([\s\S]*?)\];/)![1]!.match(/"(\w+)"/g)!.map(s => s.slice(1, -1));
  const bundled = js.match(/const updatePages = \[([^\]]*)\]/)![1]!.match(/'(\w+)'/g)!.map(s => s.slice(1, -1));
  expect(bundled.sort()).toEqual(native.sort());
  expect(native).toContain("takeoverFailed");
  const nativeDownload = logic.match(/pub const DOWNLOAD_ONLY_PAGES: \[&str; \d+\] = \[([^\]]*)\]/)![1]!.match(/"(\w+)"/g)!.map(s => s.slice(1, -1));
  const bundledDownload = js.match(/const downloadOnlyPages = \[([^\]]*)\]/)![1]!.match(/'(\w+)'/g)!.map(s => s.slice(1, -1));
  expect(bundledDownload.sort()).toEqual(nativeDownload.sort());
  expect(logic).toContain('"/action/install-latest" => Some(ShellAction::InstallLatest)');
});

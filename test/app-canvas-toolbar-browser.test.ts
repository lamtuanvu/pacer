// The canvas toolbar in a real browser, in the real app frame (rail, main, the right panel): no control is ever cut off or under the panel,
// at the desktop widths people use, with a board selected, in comment mode and with the built screen's Compare shown (UI-16; board Canvas,
// "Narrow toolbar": New design is always in view). PACER_TEST_BROWSER names a Chrome; PACER_TEST_SHOTS, a folder for the screenshots.
import { expect, test } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { chromium, type Page } from "playwright-core";
import { generateTokensCss, readTokens } from "../app/tokens-gen";

const browserPath = process.env.PACER_TEST_BROWSER;
const shots = process.env.PACER_TEST_SHOTS;
const browserTest = test.skipIf(!browserPath);

async function bundle() {
  const build = await Bun.build({ entrypoints: ["test/fixtures/app-canvas-toolbar-browser.tsx"], target: "browser", splitting: false, plugins: [{ name: "stub-terminal", setup(builder) {
    builder.onResolve({ filter: /term\/LazyTerminal$/ }, () => ({ path: "stub", namespace: "terminal-stub" }));
    builder.onLoad({ filter: /.*/, namespace: "terminal-stub" }, () => ({ resolveDir: process.cwd(), loader: "js", contents: `export const LazyTerminal = () => null;` }));
  } }] });
  if (!build.success) throw new Error(build.logs.map(String).join("\n"));
  const css = [generateTokensCss(readTokens("app/src/ds")), ...await Promise.all(["app/src/ds/components.css", "app/src/ds/feedback.css", "app/src/styles.css"].map(path => Bun.file(path).text()))].join("\n");
  return { source: await build.outputs[0]!.text(), css };
}

async function open(page: Page, built: { source: string; css: string }, path: string) {
  await page.route("http://pacer.test/**", route => route.fulfill({ contentType: "text/html", body: '<!doctype html><title>canvas</title><div id="app"></div>' }));
  await page.goto(`http://pacer.test/${path}`);
  await page.evaluate(css => { document.head.insertAdjacentHTML("beforeend", `<style>${css}</style>`); }, built.css);
  await page.evaluate(async code => { const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" })); await import(url); URL.revokeObjectURL(url); }, built.source);
  await page.locator(".cv-toolbar").waitFor();
  await page.getByRole("button", { name: "New design" }).first().waitFor();
}

/** Every control the toolbar shows: whole, inside the toolbar, and left of the side panel. Returns the ones that are not. */
const clipped = (page: Page) => page.evaluate(() => {
  const bar = document.querySelector(".cv-toolbar")!.getBoundingClientRect();
  const panel = document.querySelector(".pc-side-panel--right")?.getBoundingClientRect();
  const right = Math.min(bar.right, panel && panel.left > bar.left ? panel.left : Infinity);
  const shown = [...document.querySelectorAll<HTMLElement>(".cv-toolbar button, .cv-toolbar [role='button'], .cv-toolbar code")].filter(el => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== "hidden" && !el.closest("[role='menu'], .cv-menu");
  });
  return shown.flatMap(el => {
    const r = el.getBoundingClientRect();
    const name = (el.getAttribute("aria-label") ?? el.textContent ?? "").trim().slice(0, 40);
    // A code element (the path or the view's name) may give way with an ellipsis, but the view name keeps its whole short name.
    if (el.tagName === "CODE" && el.classList.contains("cv-toolbar__where")) return [];
    const cut = el.tagName === "CODE" && name === "base" ? el.scrollWidth > el.clientWidth + 1 : false;
    return r.right > right + 0.5 || r.left < bar.left - 0.5 || cut ? [`${name} (${Math.round(r.left)}–${Math.round(r.right)}, edge ${Math.round(right)}${cut ? ", cut" : ""})`] : [];
  });
});

// The widths the review measured, and every 20 px between 1024 and 1600 so no step is missed.
const WIDTHS = [...new Set([1024, 1280, 1340, 1440, 1600, ...Array.from({ length: 29 }, (_, i) => 1024 + i * 20)])].sort((a, b) => a - b);
const SHOT_WIDTHS = new Set([1024, 1280, 1340, 1440, 1600]);
const STATES = [
  { name: "project", path: "#/canvas/cnv_abcdefghij" },
  { name: "long-branch", path: "?branch=feature%2Flong-lived-design-canvases#/canvas/cnv_abcdefghij" },
  { name: "board", path: "#/canvas/cnv_abcdefghij/sign-in-a" },
  { name: "comment", path: "#/canvas/cnv_abcdefghij/sign-in-a", comment: true },
  { name: "compare", path: "?built#/canvas/cnv_abcdefghij/sign-in-a", compare: true },
] as const;

browserTest("F3: no toolbar control is cut off or under the side panel at 1024 to 1600 px, with a board selected, in comment mode or with Compare shown", async () => {
  const built = await bundle();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  const failures: string[] = [];
  try {
    if (shots) mkdirSync(shots, { recursive: true });
    for (const width of WIDTHS) for (const state of STATES) {
      const page = await browser.newPage({ viewport: { width, height: 900 } });
      try {
        await open(page, built, state.path);
        if ("comment" in state) {
          const chip = page.getByRole("button", { name: "Comment mode" });
          if (await chip.isVisible()) await chip.click();
          else { await page.locator(".cv-toolbar__narrow").getByRole("button", { name: /^View/ }).click(); await page.locator("#cv-view-menu").getByLabel("Comment mode").check(); await page.keyboard.press("Escape"); }
          await page.locator(".cv-stage.is-commenting").waitFor();
        }
        if ("compare" in state) {
          await page.getByRole("button", { name: "Compare" }).first().click();
          await page.locator(".cv-toolbar--built").waitFor();
        }
        await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
        const cut = await clipped(page);
        if (cut.length) failures.push(`${width} ${state.name}: ${cut.join("; ")}`);
        expect(await page.getByRole("button", { name: "New design" }).first().isVisible()).toBe(true);
        if (shots && SHOT_WIDTHS.has(width)) await page.screenshot({ path: join(shots, `toolbar-${width}-${state.name}.png`) });
      } finally { await page.close(); }
    }
  } finally { await browser.close(); }
  expect(failures).toEqual([]);
}, 180_000);

browserTest("F2: Escape in the New design folder menu closes the menu, not the dialog, and focus returns to the folder button", async () => {
  const built = await bundle();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await open(page, built, "#/canvas/cnv_abcdefghij");
    await page.getByRole("button", { name: "New design" }).first().click();
    const dialog = page.getByRole("dialog", { name: "New design" });
    await dialog.waitFor();
    await dialog.locator(".cv-folder__trigger").click();
    await page.locator("#cv-folder-menu").waitFor();
    await page.keyboard.press("Escape");
    await page.locator("#cv-folder-menu").waitFor({ state: "detached" });
    expect(await dialog.isVisible()).toBe(true);
    expect(await page.evaluate(() => document.activeElement?.classList.contains("cv-folder__trigger"))).toBe(true);
    // A second Escape, outside the menu, is the dialog's own.
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "hidden" });
  } finally { await browser.close(); }
}, 60_000);

browserTest("F8: Open a design folder puts focus in its Folder field, not on Close", async () => {
  const built = await bundle();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await page.route("http://pacer.test/**", route => route.fulfill({ contentType: "text/html", body: '<!doctype html><title>canvas</title><div id="app"></div>' }));
    await page.goto("http://pacer.test/#/canvas");
    await page.evaluate(css => { document.head.insertAdjacentHTML("beforeend", `<style>${css}</style>`); }, built.css);
    await page.evaluate(async code => { const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" })); await import(url); URL.revokeObjectURL(url); }, built.source);
    await page.getByRole("button", { name: "Open a design folder…" }).click();
    await page.getByRole("dialog", { name: "Open a design folder" }).waitFor();
    await page.waitForFunction(() => (document.activeElement as HTMLInputElement | null)?.placeholder === "/path/to/design/project", undefined, { timeout: 3000 });
  } finally { await browser.close(); }
}, 60_000);

browserTest("F9: a tab picked from the side panel's +N menu takes focus, from the mouse and from the keyboard", async () => {
  const built = await bundle();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    for (const keyboard of [false, true]) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
      await open(page, built, "#/canvas/cnv_abcdefghij/sign-in-a");
      const more = page.getByRole("button", { name: /more tabs$/ });
      await more.waitFor();
      if (keyboard) { await more.focus(); await page.keyboard.press("Enter"); } else await more.click();
      const item = page.getByRole("menuitem", { name: /Revisions/ });
      await item.waitFor();

      if (keyboard) {
        // The menu puts focus on its first item; the arrow keys move to Revisions.
        await page.waitForFunction(() => document.activeElement?.getAttribute("role") === "menuitem");
        for (let i = 0; i < 4 && !(await page.evaluate(() => /Revisions/.test(document.activeElement?.textContent ?? ""))); i++) await page.keyboard.press("ArrowDown");
        await page.keyboard.press("Enter");
      } else await item.click();
      await page.waitForFunction(() => document.activeElement?.getAttribute("role") === "tab" && /Revisions/.test(document.activeElement.textContent ?? ""), undefined, { timeout: 3000 });
      await page.close();
    }
  } finally { await browser.close(); }
}, 60_000);

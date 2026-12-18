import { expect, test } from "bun:test";
import { chromium } from "playwright-core";
import { join } from "node:path";
import { generateTokensCss, readTokens } from "../app/tokens-gen";

// Run with PACER_TEST_BROWSER pointing to a local Chromium/Chrome executable; without it the browser surface is skipped.
const browserPath = process.env.PACER_TEST_BROWSER;
const browserTest = test.skipIf(!browserPath);

browserTest("PanelTabs never clips a tab: what does not fit whole moves into the menu, from 280 to 375 px", async () => {
  const build = await Bun.build({ entrypoints: ["test/fixtures/ui/panel-tabs-entry.tsx"], target: "browser", minify: true });
  expect(build.success).toBe(true);
  const script = await build.outputs[0]!.text();
  const css = generateTokensCss(readTokens(join(import.meta.dir, "../app/src/ds"))) + await Bun.file(join(import.meta.dir, "../app/src/ds/components.css")).text();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage();
    await page.setContent(`<style>${css}</style><body class="pc-app"><div id="root"></div></body>`);
    await page.addScriptTag({ content: script });
    for (const width of [200, 240, 280, 300, 320, 375, 1000]) for (const value of ["boards", "revisions", "comments"]) {
      await page.evaluate(([w, v]) => (window as unknown as { show(w: number, v: string): void }).show(w as number, v as string), [width, value]);
      await page.waitForTimeout(150);
      const state = await page.evaluate(() => {
        const labels = [...document.querySelectorAll<HTMLElement>(".pc-panel-tabs__label")];
        const tabs = [...document.querySelectorAll<HTMLElement>('[role="tab"]')];
        const strip = document.querySelector<HTMLElement>(".pc-panel-tabs__list")!;
        const edge = strip.getBoundingClientRect().right;
        return { clipped: [...labels.filter(l => l.scrollWidth > l.clientWidth + 1), ...tabs.filter(t => t.getBoundingClientRect().right > edge + 1)].map(l => l.textContent), tabs: tabs.map(t => t.textContent), overflow: strip.scrollWidth > strip.clientWidth + 1, stripWidth: Math.round(strip.clientWidth), widths: tabs.map(t => Math.round(t.getBoundingClientRect().width)), moreWidth: Math.round(document.querySelector('.pc-panel-tabs__more')?.getBoundingClientRect().width ?? 0),
          selected: document.querySelector('[role="tab"][aria-selected="true"]')?.textContent ?? null, more: document.querySelector(".pc-panel-tabs__more")?.textContent ?? null };
      });
      expect(state.clipped, `${width}/${value}`).toEqual([]);
      expect(state.overflow, `${width}/${value}`).toBe(false);
      // At 320 px and up, with one of the first four chosen, those four show and only Comments is in the menu (a chosen Comments takes a place, so three show).
      if (width >= 320 && value !== "comments") expect(state.tabs.length, `${width}/${value} visible ${JSON.stringify(state)}`).toBeGreaterThanOrEqual(4);
      // The chosen tab stays in the strip, and every tab is in the strip or the menu button counts the rest.
      expect(state.selected, `${width}/${value}`).not.toBeNull();
      expect(state.tabs.length + (state.more ? Number(/\+(\d+)/.exec(state.more)![1]) : 0), `${width}/${value}`).toBe(5);
    }
  } finally { await browser.close(); }
});

browserTest("the canvas strip drops tabs by priority (ruling P3-R35): Revisions waits in the menu at 320 px only while Build is open", async () => {
  const build = await Bun.build({ entrypoints: ["test/fixtures/ui/panel-tabs-entry.tsx"], target: "browser", minify: true });
  expect(build.success).toBe(true);
  const script = await build.outputs[0]!.text();
  const css = generateTokensCss(readTokens(join(import.meta.dir, "../app/src/ds"))) + await Bun.file(join(import.meta.dir, "../app/src/ds/components.css")).text();
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true });
  try {
    const page = await browser.newPage();
    await page.setContent(`<style>${css}</style><body class="pc-app"><div id="root"></div></body>`);
    await page.addScriptTag({ content: script });
    const strip = async (width: number, value: string) => {
      await page.evaluate(([w, v]) => (window as unknown as { showCanvas(w: number, v: string): void }).showCanvas(w as number, v as string), [width, value]);
      await page.waitForTimeout(150);
      return page.evaluate(() => ({
        tabs: [...document.querySelectorAll<HTMLElement>('[role="tab"] .pc-panel-tabs__label')].map(l => l.textContent),
        more: document.querySelector(".pc-panel-tabs__more")?.textContent ?? null,
        clipped: [...document.querySelectorAll<HTMLElement>(".pc-panel-tabs__label")].filter(l => l.scrollWidth > l.clientWidth + 1).length,
      }));
    };
    // Not Build: the four that stay, in the board's order.
    const plain = await strip(320, "boards");
    expect(plain.tabs).toEqual(["Boards", "Findings", "System", "Revisions"]);
    expect(plain.more).toBe("+2");
    // Build selected: it stays, Revisions goes, the other three keep their places and the order is the board's.
    const built = await strip(320, "build");
    expect(built.tabs).toEqual(["Boards", "Findings", "System", "Build"]);
    expect(built.more).toBe("+2");
    for (const s of [plain, built]) expect(s.clipped).toBe(0);
    // Wide: the order is the board's, Build before Revisions.
    const wide = await strip(1000, "boards");
    expect(wide.tabs).toEqual(["Boards", "Findings", "System", "Build", "Revisions"]);
  } finally { await browser.close(); }
});

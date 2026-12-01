import { expect, test } from "bun:test";
import { chromium } from "playwright-core";
import { buildApp } from "../app/build";

// Run with PACER_TEST_BROWSER pointing to a local Chromium/Chrome executable; without it these checks skip.
const browserPath = process.env.PACER_TEST_BROWSER;
const browserTest = test.skipIf(!browserPath);

browserTest("workspace.css does not kill Settings or Setup left-panel scrolling at 1440x520", async () => {
  const css = (await Promise.all([
    "app/src/ds/tokens.css",
    "app/src/ds/components.css",
    "app/src/styles.css",
    "app/src/shell/panels/work-panels.css",
    "app/src/screens/settings/settings.css",
    "app/src/screens/workspace/workspace.css",
  ].map(path => Bun.file(path).text()))).join("\n");
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true, timeout: 20_000 });
  try {
    for (const kind of ["settings", "setup"] as const) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 520 } });
      const inner = kind === "settings"
        ? `<nav class="pc-settings-nav" aria-label="Settings">${Array.from({ length: 40 }, (_, i) =>
            `<a class="pc-settings-nav__item" href="#/settings/${i}">Settings item ${i}</a>`).join("")}<a class="pc-settings-nav__item" href="#/settings/last">Last settings item</a></nav>`
        : `<section class="pc-setup-rail">${Array.from({ length: 40 }, (_, i) =>
            `<p>Setup row ${i}</p>`).join("")}<button class="pc-btn" type="button">Last setup item</button></section>`;
      const label = kind === "settings" ? "Settings" : "Setup steps";
      // Cached hidden workspace list must not trigger :has(...) overflow:hidden on Setup/Settings.
      await page.setContent(`<!doctype html><style>${css}
        html,body,#root{height:100%;margin:0}
        .pc-app{display:flex;height:100%}
        .pc-main{flex:1;min-width:0}
        .pc-side-panel--left{display:flex;flex-direction:column;width:240px;height:100%;min-height:0}
      </style>
      <div class="pc-app" id="root">
        <aside class="pc-side-panel pc-side-panel--left pc-side-panel--wide" aria-label="${label}">
          <div class="pc-side-panel__content">
            <div class="pc-frame-slot">
              <div class="pc-view-slot" hidden inert><div class="pc-workspace-list"><div class="pc-workspace-list__body">Cached workspace</div></div></div>
              <div class="pc-view-slot">${inner}</div>
            </div>
          </div>
        </aside>
        <main class="pc-main"><p>Main</p></main>
      </div>`);
      const slot = page.locator(".pc-frame-slot");
      const contentEl = page.locator(".pc-side-panel__content");
      const shape = await page.evaluate(() => {
        const panel = document.querySelector(".pc-side-panel--left")!;
        return {
          hasHiddenList: !!document.querySelector(".pc-view-slot[hidden] .pc-workspace-list"),
          hasVisibleList: !!document.querySelector(".pc-view-slot:not([hidden]) > .pc-workspace-list"),
          contentOverflow: getComputedStyle(panel.querySelector(".pc-side-panel__content")!).overflowY,
          slotOverflow: getComputedStyle(panel.querySelector(".pc-frame-slot")!).overflowY,
        };
      });
      expect(shape.hasHiddenList).toBe(true);
      expect(shape.hasVisibleList).toBe(false);
      expect(shape.contentOverflow).not.toBe("hidden");
      expect(shape.slotOverflow).not.toBe("hidden");
      const scrollers = [slot, contentEl];
      let scrolled = false;
      for (const scroller of scrollers) {
        const overflow = await scroller.evaluate(el => getComputedStyle(el).overflowY);
        if (overflow === "hidden") continue;
        const max = await scroller.evaluate(el => el.scrollHeight - el.clientHeight);
        if (max <= 8) continue;
        await scroller.evaluate(el => { el.scrollTop = el.scrollHeight; });
        const top = await scroller.evaluate(el => el.scrollTop);
        expect(top, `${kind} ${overflow}`).toBeGreaterThan(8);
        scrolled = true;
        break;
      }
      expect(scrolled, `${kind} must scroll with a cached hidden workspace list present`).toBe(true);
      const last = kind === "settings"
        ? page.getByRole("link", { name: "Last settings item" })
        : page.getByRole("button", { name: "Last setup item" });
      const lastBox = (await last.boundingBox())!;
      const panelBox = (await page.locator(".pc-side-panel--left").boundingBox())!;
      expect(lastBox.y + lastBox.height).toBeLessThanOrEqual(panelBox.y + panelBox.height + 2);
      await page.close();
    }
  } finally {
    await browser.close();
  }
});
async function openOrganizePage(
  width: number,
  height: number,
  theme: "light" | "dark" = "dark",
  opts: { pointer?: "fine" | "coarse" } = {},
) {
  const result = await Bun.build({
    entrypoints: ["test/fixtures/workspace-organize-browser.tsx"],
    target: "browser",
    format: "esm",
    tsconfig: "app/tsconfig.json",
  });
  expect(result.success).toBe(true);
  const css = (await buildApp()).find(f => f.path === "app.css")!.text;
  const browser = await chromium.launch({ executablePath: browserPath!, headless: true, timeout: 20_000 });
  const page = await browser.newPage({ viewport: { width, height }, colorScheme: theme });
  page.setDefaultTimeout(5_000);
  if (opts.pointer) {
    await page.addInitScript(kind => {
      const native = window.matchMedia.bind(window);
      window.matchMedia = ((query: string) => {
        const coarse = kind === "coarse";
        if (/pointer:\s*coarse/.test(query)) return { matches: coarse, media: query, onchange: null, addListener() {}, removeListener() {}, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return false; } } as MediaQueryList;
        if (/pointer:\s*fine/.test(query)) return { matches: !coarse, media: query, onchange: null, addListener() {}, removeListener() {}, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return false; } } as MediaQueryList;
        if (/hover:\s*none/.test(query)) return { matches: coarse, media: query, onchange: null, addListener() {}, removeListener() {}, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return false; } } as MediaQueryList;
        return native(query);
      }) as typeof window.matchMedia;
    }, opts.pointer);
  }
  await page.route("http://pacer.test/**", r => r.fulfill({ contentType: "text/html", body: '<!doctype html><div id="app"></div>' }));
  await page.goto("http://pacer.test/#/workspace");
  await page.addStyleTag({ content: css });
  await page.addScriptTag({ type: "module", content: await result.outputs[0]!.text() });
  await page.evaluate(t => { document.documentElement.dataset.theme = t; }, theme);
  await page.locator(".pc-workspace-list").waitFor();
  return { browser, page };
}

function barMetrics() {
  return {
    bar: (() => {
      const bar = document.querySelector(".pc-workspace-list__bar") as HTMLElement | null;
      if (!bar) return null;
      const r = bar.getBoundingClientRect();
      const nav = document.querySelector(".pc-bottom-bar")?.getBoundingClientRect();
      const ask = document.querySelector(".pc-aurora-launcher")?.getBoundingClientRect();
      const dismiss = Array.from(bar.querySelectorAll("button")).find(btn => /Dismiss|Undo/.test(btn.textContent || ""))?.getBoundingClientRect();
      const askHitsBar = !!(ask && ask.width > 1 && ask.height > 1 && (
        r.left < ask.right - 0.5 && ask.left < r.right - 0.5 && r.top < ask.bottom - 0.5 && ask.top < r.bottom - 0.5
      ));
      const askHitsAction = !!(ask && dismiss && ask.width > 1 && ask.height > 1 && (
        dismiss.left < ask.right - 0.5 && ask.left < dismiss.right - 0.5 && dismiss.top < ask.bottom - 0.5 && ask.top < dismiss.bottom - 0.5
      ));
      return {
        top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height,
        ask: ask ? { top: ask.top, bottom: ask.bottom, left: ask.left, right: ask.right, width: ask.width, height: ask.height } : null,
        dismiss: dismiss ? { top: dismiss.top, bottom: dismiss.bottom, left: dismiss.left, right: dismiss.right } : null,
        inViewport: r.top >= 0 && r.bottom <= innerHeight && r.left >= 0 && r.right <= innerWidth,
        aboveNav: !nav || r.bottom <= nav.top + 1,
        clearOfAsk: !ask || ask.width < 1 || ask.height < 1 || (!askHitsBar && !askHitsAction),
        askHitsBar,
        askHitsAction,
      };
    })(),
    list: (() => {
      const list = document.querySelector(".pc-workspace-list") as HTMLElement | null;
      const body = document.querySelector(".pc-workspace-list__body") as HTMLElement | null;
      if (!list || !body) return null;
      return {
        listHeight: list.getBoundingClientRect().height,
        bodyScroll: body.scrollHeight > body.clientHeight + 1,
        scrollWidth: list.scrollWidth,
        clientWidth: list.clientWidth,
        overflowX: list.scrollWidth > list.clientWidth + 1,
      };
    })(),
  };
}

function cardControlOverlap() {
  const card = document.querySelector(".pc-workspace-card");
  if (!card) return null;
  const targets = Array.from(card.querySelectorAll(".pc-workspace-card__more, .pc-workspace-session-icon, .pc-workspace-card__agent, .pc-workspace-tries, .pc-workspace-session-toggle"));
  const boxes = targets.map(el => {
    const r = el.getBoundingClientRect();
    return {
      name: el.getAttribute("aria-label") || el.className || el.tagName,
      left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height,
    };
  }).filter(item => item.width > 0 && item.height > 0);
  const overlaps = [];
  const overlapDetail = [];
  for (let i = 0; i < boxes.length; i++) {
    for (let j = i + 1; j < boxes.length; j++) {
      const a = boxes[i];
      const b = boxes[j];
      if (a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5) {
        overlaps.push(`${a.name} ∩ ${b.name}`);
        overlapDetail.push({ a, b });
      }
    }
  }
  const more = card.querySelector(".pc-workspace-card__more");
  const footer = card.querySelector(".pc-workspace-card__footer");
  const moreInFooter = !!(more && footer && footer.contains(more));
  const acts = card.querySelector(".pc-workspace-card__acts");
  return {
    overlaps,
    overlapDetail,
    boxes,
    moreInFooter,
    hasActs: !!acts,
    moreWidth: more ? more.getBoundingClientRect().width : 0,
  };
}

browserTest("pinned bulk bar stays clear of Ask pacer and inside the viewport", async () => {
  const evidence: Record<string, unknown> = {};
  for (const width of [1440, 375] as const) {
    const height = width === 375 ? 812 : 900;
    const { browser, page } = await openOrganizePage(width, height);
    try {
      await page.getByRole("button", { name: "Select", exact: true }).click();
      const cards = page.locator(".pc-workspace-card");
      await cards.first().waitFor();
      const count = await cards.count();
      for (let i = 0; i < Math.min(count, 6); i++) {
        await cards.nth(i).locator('input[type="checkbox"]').click({ force: true });
      }
      await page.locator(".pc-workspace-list__bar").waitFor();
      const top = await page.evaluate(barMetrics);
      await page.locator(".pc-workspace-list__body").evaluate(node => { node.scrollTop = node.scrollHeight / 2; }).catch(() => {});
      if (width === 375) await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight / 2));
      const mid = await page.evaluate(barMetrics);
      evidence[`${width}-top`] = top;
      evidence[`${width}-mid`] = mid;
      expect(top.bar?.inViewport).toBe(true);
      expect(mid.bar?.inViewport).toBe(true);
      expect(top.bar?.clearOfAsk).toBe(true);
      expect(mid.bar?.clearOfAsk).toBe(true);
      expect(top.bar?.askHitsBar).toBe(false);
      expect(top.bar?.askHitsAction).toBe(false);
      expect(top.list?.overflowX).toBe(false);
      expect(mid.list?.overflowX).toBe(false);
      if (width === 1440) expect(top.list?.bodyScroll || mid.list?.bodyScroll).toBe(true);
    } finally {
      await browser.close();
    }
  }
  if (process.env.PACER_ORG_EVIDENCE) {
    await Bun.write(`${process.env.PACER_ORG_EVIDENCE}/bar-rects.json`, JSON.stringify(evidence, null, 2));
  }
});

browserTest("card title More and footer controls never overlap in idle/hover/select", async () => {
  const evidence: Record<string, unknown> = {};
  for (const width of [1440, 375] as const) {
    const height = width === 375 ? 812 : 900;
    const { browser, page } = await openOrganizePage(width, height);
    try {
      if (width === 1440) {
        await page.evaluate(() => {
          const panel = document.querySelector(".pc-side-panel--left") as HTMLElement | null;
          if (panel) {
            panel.style.setProperty("--pc-panel-width", "260");
            panel.style.width = "260px";
            panel.style.flexBasis = "260px";
          }
        });
        await page.waitForTimeout(80);
      }
      const card = page.locator(".pc-workspace-card").first();
      await card.waitFor();
      const idle = await page.evaluate(cardControlOverlap);
      await card.hover();
      await page.waitForTimeout(40);
      const hover = await page.evaluate(cardControlOverlap);
      await page.getByRole("button", { name: "Select", exact: true }).click();
      await card.locator('input[type="checkbox"]').click({ force: true });
      const select = await page.evaluate(cardControlOverlap);
      evidence[`${width}`] = { idle, hover, select };
      if (process.env.PACER_ORG_EVIDENCE) {
        await Bun.write(`${process.env.PACER_ORG_EVIDENCE}/control-overlap.json`, JSON.stringify(evidence, null, 2));
      }
      for (const [label, state] of [["idle", idle], ["hover", hover], ["select", select]] as const) {
        expect(state?.overlaps ?? [`missing:${label}`], label).toEqual([]);
        expect(state?.moreInFooter, label).toBe(false);
        expect(state?.hasActs, label).toBe(false);
        expect((state?.moreWidth ?? 0) > 0, label).toBe(true);
      }
      if (width === 375) {
        const hits = await page.evaluate(() => {
          const more = document.querySelector(".pc-workspace-card__more .pc-action-menu__trigger") as HTMLElement | null;
          const session = document.querySelector(".pc-workspace-session-icon") as HTMLElement | null;
          const mark = session?.querySelector(".pc-agent-mark, span[aria-hidden='true']:not(.pc-workspace-dot)") as HTMLElement | null;
          const moreBox = more?.getBoundingClientRect();
          const sessionBox = session?.getBoundingClientRect();
          const markBox = mark?.getBoundingClientRect();
          const moreSvg = more?.querySelector("svg")?.getBoundingClientRect();
          return {
            more: moreBox ? { w: moreBox.width, h: moreBox.height } : null,
            session: sessionBox ? { w: sessionBox.width, h: sessionBox.height } : null,
            visual: markBox ? { w: markBox.width, h: markBox.height } : moreSvg ? { w: moreSvg.width, h: moreSvg.height } : null,
          };
        });
        evidence[`${width}-hits`] = hits;
        expect(hits.more?.w).toBeGreaterThanOrEqual(44);
        expect(hits.more?.h).toBeGreaterThanOrEqual(44);
        if (hits.session) {
          expect(hits.session.w).toBeGreaterThanOrEqual(44);
          expect(hits.session.h).toBeGreaterThanOrEqual(44);
        }
        if (hits.visual) {
          expect(hits.visual.w).toBeLessThanOrEqual(24);
          expect(hits.visual.h).toBeLessThanOrEqual(24);
        }
      }
      const idleHeight = await card.evaluate(node => node.getBoundingClientRect().height);
      await card.hover();
      const hoverHeight = await card.evaluate(node => node.getBoundingClientRect().height);
      expect(Math.abs(hoverHeight - idleHeight)).toBeLessThanOrEqual(1);
      const overflowX = await page.evaluate(() => {
        const list = document.querySelector(".pc-workspace-list") as HTMLElement;
        return list.scrollWidth > list.clientWidth + 1;
      });
      expect(overflowX).toBe(false);
      if (process.env.PACER_ORG_EVIDENCE) {
        await page.screenshot({ path: `${process.env.PACER_ORG_EVIDENCE}/overlap-${width}.png` });
      }
    } finally {
      await browser.close();
    }
  }
  if (process.env.PACER_ORG_EVIDENCE) {
    await Bun.write(`${process.env.PACER_ORG_EVIDENCE}/control-overlap.json`, JSON.stringify(evidence, null, 2));
  }
});

browserTest("six session icons stay capped with +N and never overlap footer controls", async () => {
  const cases: Array<{ width: number; height: number; panel?: number; pointer: "fine" | "coarse"; maxIcons: number }> = [
    { width: 1440, height: 900, panel: 260, pointer: "fine", maxIcons: 2 },
    { width: 1440, height: 900, panel: 260, pointer: "coarse", maxIcons: 1 },
    { width: 375, height: 812, pointer: "fine", maxIcons: 1 },
    { width: 375, height: 812, pointer: "coarse", maxIcons: 1 },
  ];
  const evidence: Record<string, unknown> = {};
  for (const scenario of cases) {
    const { browser, page } = await openOrganizePage(scenario.width, scenario.height, "dark", { pointer: scenario.pointer });
    try {
      if (scenario.panel) {
        await page.evaluate(width => {
          const panel = document.querySelector(".pc-side-panel--left") as HTMLElement | null;
          if (!panel) return;
          panel.style.setProperty("--pc-panel-width", String(width));
          panel.style.width = `${width}px`;
          panel.style.flexBasis = `${width}px`;
        }, scenario.panel);
        await page.waitForTimeout(40);
      }
      const card = page.locator(".pc-workspace-card").filter({ hasText: "Organize fixture task 0" }).first();
      await card.waitFor();
      // Ensure the collapsed strip is showing (toggle once if expanded by default).
      if (await card.locator(".pc-workspace-session-icons").count() === 0) {
        await card.locator(".pc-workspace-session-toggle").click();
      }
      const key = `${scenario.panel ?? scenario.width}-${scenario.pointer}`;
      const metrics = await card.evaluate(node => {
        const icons = node.querySelectorAll(".pc-workspace-session-icon");
        const more = node.querySelector(".pc-workspace-session-more");
        const footer = node.querySelector(".pc-workspace-card__footer") as HTMLElement | null;
        const controls = Array.from(node.querySelectorAll(
          ".pc-workspace-session-icon, .pc-workspace-session-more, .pc-workspace-card__agent, .pc-workspace-tries, .pc-workspace-session-toggle",
        )).map(el => {
          const r = el.getBoundingClientRect();
          return {
            name: el.getAttribute("aria-label") || el.className,
            left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height,
          };
        }).filter(item => item.width > 0 && item.height > 0);
        const overlaps = [];
        for (let i = 0; i < controls.length; i++) {
          for (let j = i + 1; j < controls.length; j++) {
            const a = controls[i]!, b = controls[j]!;
            if (a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5) {
              overlaps.push(`${a.name} ∩ ${b.name}`);
            }
          }
        }
        return {
          iconCount: icons.length,
          more: more?.textContent || null,
          toggle: footer?.querySelector(".pc-workspace-session-toggle")?.textContent || null,
          overlaps,
          overflowX: footer ? footer.scrollWidth > footer.clientWidth + 1 : null,
        };
      });
      evidence[key] = metrics;
      expect(metrics.iconCount, key).toBeLessThanOrEqual(scenario.maxIcons);
      expect(metrics.more, key).toMatch(/^\+\d+$/);
      expect(metrics.toggle, key).toMatch(/6 sessions/);
      expect(metrics.overlaps, key).toEqual([]);
      expect(metrics.overflowX, key).toBe(false);
    } finally {
      await browser.close();
    }
  }
  if (process.env.PACER_ORG_EVIDENCE) {
    await Bun.write(`${process.env.PACER_ORG_EVIDENCE}/session-strip.json`, JSON.stringify(evidence, null, 2));
  }
});

browserTest("a retried card with extra sessions keeps +N clear of the agent name at narrow panel widths", async () => {
  for (const scenario of [{ width: 1440, panel: 272 }, { width: 1440, panel: 200 }, { width: 375, panel: 0 }]) {
    const { browser, page } = await openOrganizePage(scenario.width, 900, "dark", { pointer: "fine" });
    try {
      if (scenario.panel) {
        await page.evaluate(width => {
          const panel = document.querySelector(".pc-side-panel--left") as HTMLElement;
          panel.style.width = `${width}px`;
          panel.style.flexBasis = `${width}px`;
        }, scenario.panel);
        await page.waitForTimeout(40);
      }
      const card = page.locator(".pc-workspace-card").filter({ hasText: "Organize fixture task 0" }).first();
      await card.waitFor();
      if (await card.locator(".pc-workspace-session-icons").count() === 0) await card.locator(".pc-workspace-session-toggle").click();
      await card.locator(".pc-workspace-session-more").waitFor();
      await card.locator(".pc-workspace-tries").waitFor();
      const key = String(scenario.panel || scenario.width);
      expect(await page.evaluate(cardControlOverlap).then(r => r?.overlaps), key).toEqual([]);
      const metrics = await card.evaluate(node => {
        const box = (selector: string) => node.querySelector(selector)!.getBoundingClientRect();
        const strip = node.querySelector(".pc-workspace-session-icons") as HTMLElement;
        const items = Array.from(node.querySelectorAll(".pc-workspace-card__footer > *")).map(el => el.getBoundingClientRect());
        const hit = items.some((a, i) => items.slice(i + 1).some(b => a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5));
        const footer = box(".pc-workspace-card__footer");
        return {
          hit,
          stripClipped: box(".pc-workspace-session-more").right > strip.getBoundingClientRect().right + 0.5,
          inside: items.every(r => r.left >= footer.left - 0.5 && r.right <= footer.right + 0.5),
        };
      });
      expect(metrics, key).toEqual({ hit: false, stripClipped: false, inside: true });
      if (process.env.PACER_ORG_EVIDENCE) await card.screenshot({ path: `${process.env.PACER_ORG_EVIDENCE}/retry-card-${key}.png` });
    } finally {
      await browser.close();
    }
  }
});

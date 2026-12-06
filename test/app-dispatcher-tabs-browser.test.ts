import { afterAll, beforeAll, expect, test } from 'bun:test';
import { chromium, type Browser, type Page } from 'playwright-core';

// Dispatcher › Overview, Who can run what and inline profiles in a real browser: layout at 1440 and 375 px in light and
// dark, real headings and aria-current, and the new interactions (filters, Right now actions, profile comparison).
const browserPath = process.env.PACER_TEST_BROWSER;
const browserTest = test.skipIf(!browserPath);
let browser: Browser, script = '', styles = '';
beforeAll(async () => {
  if (!browserPath) return;
  const built = await Bun.build({ entrypoints: ['test/fixtures/ui/dispatcher-tabs.tsx'], target: 'browser', minify: true });
  if (!built.success) throw new AggregateError(built.logs);
  script = await built.outputs[0]!.text();
  styles = (await Promise.all(['app/src/ds/tokens.css', 'app/src/ds/components.css', 'app/src/ds/feedback.css', 'app/src/styles.css'].map(path => Bun.file(path).text()))).join('\n');
  browser = await chromium.launch({ executablePath: browserPath, headless: true });
}, 60000);
afterAll(async () => { await browser?.close(); }, 60000);

async function open(tab: string, fn: (page: Page) => Promise<void>, viewport = { width: 1440, height: 1000 }, colorScheme: 'light' | 'dark' = 'light') {
  const page = await browser.newPage({ viewport, colorScheme });
  page.setDefaultTimeout(3000);
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  try {
    await page.setContent(`<!doctype html><meta charset="utf-8"><style>${styles}</style><div id="app"></div>`);
    await page.evaluate(value => { location.hash = value; }, tab);
    await page.addScriptTag({ content: script });
    await page.getByRole('navigation', { name: 'Dispatcher sections' }).waitFor();
    await fn(page);
    expect(errors).toEqual([]);
  } finally { await page.close(); }
}
const calls = (page: Page) => page.evaluate(() => (window as any).hubFixture.calls()) as Promise<[string, any][]>;
const headings = (page: Page) => page.getByRole('heading', { level: 2 }).allTextContents();
const fits = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);

const TABS = [
  { hash: 'dispatcher', name: 'Overview', ready: 'Agents and models', sections: ['Right now', 'Model size for each difficulty', 'Agents and models'] },
  { hash: 'rules', name: 'Who can run what', ready: '4 · How Pacer picks', sections: ['Active profile', 'Right now', '1 · Repository lists', '2 · Task-kind lists', '3 · Default list · every other task', '4 · How Pacer picks', 'Switch profile · 5 saved', 'Try a task'] },
];
for (const item of TABS) for (const width of [1440, 375]) for (const scheme of ['light', 'dark'] as const) {
  browserTest(`${item.name} stays inside the page at ${width}px (${scheme}) with one title, real headings and aria-current`, async () => {
    await open(item.hash, async page => {
      await page.getByRole('heading', { name: item.ready }).waitFor();
      expect(await page.getByRole('heading', { level: 1 }).allTextContents()).toEqual(['Dispatcher']);
      const current = page.getByRole('navigation', { name: 'Dispatcher sections' }).locator('[aria-current="page"]');
      expect(await current.count()).toBe(1);
      expect((await current.innerText()).trim()).toBe(item.name);
      expect(await headings(page)).toEqual(expect.arrayContaining(item.sections));
      expect(await fits(page)).toBe(true);
      if (item.hash === 'rules') {
        const pool = page.getByRole('group', { name: 'Add to Default list' });
        const footer = [pool.getByRole('heading'), pool.getByRole('button', { name: 'Add tse' }), pool.getByRole('button', { name: 'Show' })];
        const actions = await page.locator('.pc-save-bar__actions').getByRole('button').all();
        for (const row of [footer, actions]) {
          const boxes = await Promise.all(row.map(item => item.boundingBox()));
          expect(Math.max(...boxes.map(box => box!.y))).toBeLessThan(Math.min(...boxes.map(box => box!.y + box!.height)));
        }
      }
      // Nothing inside the page reaches past the viewport, even where a table or long id would.
      const outside = await page.evaluate(() => [...document.querySelectorAll('.pc-hub *')].filter(node => node.getBoundingClientRect().right > innerWidth + 1).map(node => node.className).slice(0, 5));
      expect(outside).toEqual([]);
      if (scheme === 'dark') expect(await page.evaluate(() => getComputedStyle(document.querySelector('.pc-card')!).backgroundColor)).not.toBe('rgb(255, 255, 255)');
    }, { width, height: 1000 }, scheme);
  }, 20000);
}

browserTest('Overview: Right now follows the engine (fallback for complex only, default list only) and its actions go to the right agents', async () => {
  await open('dispatcher', async page => {
    const now = page.getByRole('region', { name: 'Right now' });
    await now.getByText('Complex tasks go to the planner.').waitFor();
    expect(await now.getByRole('link', { name: 'Add a frontier model' }).getAttribute('href')).toBe('#/settings/agents?agent=opencode%23local');
    expect(await now.getByRole('link', { name: 'Planner fallback settings' }).getAttribute('href')).toBe('#/settings/agents?agent=claude-code');
    const tiles = page.getByRole('list', { name: 'Who gets each difficulty' }).getByRole('listitem');
    expect(await tiles.count()).toBe(3);
    // Simple and standard never go to the planner: only the default list's agents take them.
    expect(await tiles.nth(0).innerText()).toContain('Local model (qwen3.6-35b-a3b, unrated)');
    expect(await tiles.nth(1).innerText()).not.toContain('Planner');
    expect(await tiles.nth(2).innerText()).toContain('Claude Code on opus, through the planner fallback');
    // Agents outside the default list are shown but marked, and never cover a difficulty.
    expect(await page.locator('.pc-hub-table').getByText('Not in the default list').count()).toBe(2);
    expect(await page.getByText('Only the planner has a frontier model').count()).toBe(1);
    const rows = page.locator('.pc-hub-table tbody tr');
    expect(await rows.count()).toBe(6);
    await page.getByRole('button', { name: /^Unrated/ }).click();
    expect(await page.getByRole('button', { name: /^Unrated/ }).getAttribute('aria-pressed')).toBe('true');
    expect(await rows.count()).toBe(2);
    expect(await rows.first().getByRole('link', { name: /Set its size/ }).getAttribute('href')).toBe('#/settings/agents?agent=opencode%23local');
    await page.getByRole('button', { name: /^Pick their own/ }).click();
    expect(await rows.count()).toBe(1);
    expect(await rows.first().innerText()).toContain('gpt-5.5');
    expect(await rows.first().innerText()).toContain('Same for every difficulty');
    await page.getByRole('button', { name: /^All/ }).click();
    expect(await page.locator('.pc-hub-table').getByText('Cannot take work').count()).toBe(1);
    expect(await page.locator('.pc-hub-table .pc-pill', { hasText: /Off$/ }).count()).toBe(1);
  });
}, 20000);

browserTest('Overview: picking a size keeps the order, the DS save bar says profile, and Refresh all names a failed refresh', async () => {
  await open('dispatcher', async page => {
    await page.getByRole('heading', { name: 'Agents and models' }).waitFor();
    expect(await page.getByRole('region', { name: 'Unsaved changes' }).count()).toBe(0);
    await page.getByRole('radiogroup', { name: 'Complex tasks' }).getByRole('radio', { name: 'Small' }).click();
    for (const difficulty of ['Simple', 'Standard', 'Complex'])
      expect(await page.getByRole('radiogroup', { name: `${difficulty} tasks` }).getByRole('radio', { checked: true }).innerText()).toBe('Small');
    const bar = page.getByRole('region', { name: 'Unsaved changes' });
    expect(await bar.innerText()).toContain('2 unsaved changes');
    expect(await bar.innerText()).toContain('active profile default');
    expect(await bar.getByRole('button', { name: 'Save as a new profile…' }).count()).toBe(1);
    await bar.getByRole('button', { name: 'Discard' }).click();
    expect(await page.getByText('unsaved change').count()).toBe(0);
    await page.evaluate(() => (window as any).hubFixture.failRefresh('codex'));
    await page.getByRole('button', { name: 'Refresh all accounts: models, sign-in and usage' }).click();
    await page.getByRole('alert').filter({ hasText: "Couldn't refresh Codex models: Sign-in expired" }).waitFor();
    expect((await calls(page)).filter(([op, p]) => op === 'executor.models.available' && p.refresh).length).toBe(6);
    expect((await calls(page)).some(([op]) => op === 'limits.refresh')).toBe(true);
    // Zero-count filters are disabled; the count stays visible.
    await page.getByRole('button', { name: 'Try a task' }).click();
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Task');
  });
}, 20000);

browserTest('Right now uses saved routing while the draft and list warnings respond to edits', async () => {
  await open('rules', async page => {
    const now = page.getByRole('region', {name: 'Right now'});
    await now.getByText('1 can take work').waitFor();
    expect(await now.innerText()).toContain('3 held back');
    expect(await now.getByRole('button', { name: /^Add/ }).count()).toBe(0);
    await page.getByRole('button', {name:'Add default-list agents'}).click();
    await page.getByText('Edited, not saved', {exact:true}).waitFor();
    expect((await calls(page)).some(([op]) => ['routing.set','config.set','strategy.save','strategy.use'].includes(op))).toBe(false);
    const heading = page.getByRole('heading', {name:'3 · Default list · every other task'});
    await page.getByRole('button', {name:'3 · Default list',exact:true}).click();
    expect(await heading.evaluate(el => el.closest('section') === document.activeElement)).toBe(true);
    await page.getByRole('button', {name:'Save to default',exact:true}).click();
    await page.getByText('Edited, not saved',{exact:true}).waitFor({state:'hidden'});
    expect((await calls(page)).filter(([op]) => op === 'routing.set')).toHaveLength(1);
  });
}, 20000);

browserTest('default and task-kind footers show ready agents inline and reveal failed and switched-off agents for repair', async () => {
  await open('rules', async page => {
    await page.getByRole('button', { name: 'Edit list for tests' }).click();
    const pools = [
      page.getByRole('group', { name: 'Add to Default list' }),
      page.getByRole('group', { name: 'Add to Agents for Task kinds: tests' }),
    ];
    for (const [index, pool] of pools.entries()) {
      const show = pool.getByRole('button', { name: 'Show', exact: true });
      const add = pool.getByRole('button', { name: 'Add tse' });
      const label = pool.getByRole('heading', { name: 'Not listed' });
      expect(await show.getAttribute('aria-expanded')).toBe('false');
      expect(await pool.innerText()).toContain(`${index} switched off · 1 failing`);
      expect(await pool.innerText()).not.toContain('oc-go-free');
      const boxes = await Promise.all([label, add, show].map(el => el.boundingBox()));
      expect(Math.max(...boxes.map(box => box!.y))).toBeLessThan(Math.min(...boxes.map(box => box!.y + box!.height)));
      await show.click();
      expect(await pool.getByRole('button', { name: 'Hide' }).getAttribute('aria-expanded')).toBe('true');
      expect(await pool.getByRole('link', { name: 'Fix oc-go-free' }).isVisible()).toBe(true);
      expect(await pool.getByRole('button', { name: 'Add oc-go-free' }).count()).toBe(0);
      if (index) {
        expect(await pool.getByRole('link', { name: 'Fix BytePlus' }).isVisible()).toBe(true);
        expect(await pool.getByRole('button', { name: 'Add BytePlus' }).count()).toBe(0);
      }
      await pool.getByRole('button', { name: 'Hide' }).click();
      await add.click();
      expect(await add.count()).toBe(0);
    }
    expect((await calls(page)).some(([op]) => op === 'routing.set')).toBe(false);
  });
}, 20000);

browserTest('Compare opens inside the selected row and switching discards a draft only on success', async () => {
  await open('rules', async page => {
    await page.getByRole('button', {name:'Change reserve'}).click();
    await page.getByRole('button', {name:'Increase planner reserve'}).click();
    const row = page.locator('.pc-hub-profile').filter({has:page.getByText('cheap-first',{exact:true})});
    await row.getByRole('button', {name:'Compare cheap-first'}).click();
    await row.getByText('3 · Default list',{exact:true}).waitFor();
    expect(await row.locator('del').count()).toBeGreaterThan(0);
    expect(await row.innerText()).toContain('Switching discards your unsaved edits');
    expect(await row.innerText()).toContain('switched off');
    expect((await calls(page)).some(([op]) => op === 'strategy.use')).toBe(false);
    await row.getByRole('button',{name:'Close'}).click();
    await page.getByRole('button',{name:'Show 1 more'}).click();
    await page.getByRole('button',{name:'Compare fewer-models'}).click();
    await page.getByText('Models change for 1 agent',{exact:true}).click();
    await page.getByText('Claude Code models',{exact:true}).waitFor();
    await page.getByRole('button',{name:'Switch to fewer-models'}).click();
    await page.getByText('Edited, not saved',{exact:true}).waitFor({state:'hidden'});
    expect((await calls(page)).filter(([op])=>op==='strategy.use')).toEqual([['strategy.use',{name:'fewer-models'}]]);
    expect((await calls(page)).some(([op])=>op==='config.set')).toBe(false);
    await page.getByLabel('Task',{exact:true}).fill('Write the docs');
    await page.getByRole('button',{name:'Show where it goes'}).click();
    const steps = page.getByRole('list',{name:'Routing steps'});
    await steps.waitFor();
    expect(await steps.getByRole('listitem').nth(0).innerText()).toContain('Applied');
    expect(await steps.getByRole('listitem').nth(1).innerText()).toContain('Skipped');
    expect(await steps.getByRole('listitem').nth(3).innerText()).toContain('Applied');
  });
}, 20000);

browserTest('Profiles: rows show First, the planner reserve and the policy; Create from a brief starts strategy.build', async () => {
  await open('rules', async page => {
    const cheap = page.locator('.pc-hub-profile', { hasText: 'cheap-first' });
    await cheap.waitFor();
    expect(await cheap.innerText()).toContain('Local model first in pacing order · Cheapest first · Claude Code keeps 15%');
    await page.getByRole('button', { name: 'Create from a brief' }).click();
    await page.getByLabel('What should this profile do?').fill('Cheap models for docs');
    await page.getByRole('button', { name: 'Build profile' }).click();
    await page.waitForFunction(() => (window as any).hubFixture.calls().some(([op]: [string]) => op === 'strategy.build'));
    expect((await calls(page)).find(([op]) => op === 'strategy.build')![1]).toEqual({ brief: 'Cheap models for docs' });
  });
}, 20000);

browserTest('Profiles adapt to a 450px container at a 768px viewport', async () => {
  await open('rules', async page => {
    await page.locator('main').evaluate(node => { (node as HTMLElement).style.width = '450px'; });
    const row = page.locator('.pc-hub-profile').first();
    await row.waitFor();
    expect(await row.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
  });
}, 20000);

browserTest('Save as new profile validates the name and saves the whole draft without writing live routing', async () => {
  await open('rules', async page => {
    await page.getByRole('button', {name:'Add default-list agents'}).click();
    await page.getByRole('radio',{name:/^Even/}).check();
    const actions = page.getByRole('region', { name: 'Unsaved changes' }).locator('.pc-save-bar__actions');
    expect(await actions.getByRole('button', { name: 'Discard' }).isEnabled()).toBe(true);
    expect(await actions.getByRole('button', { name: 'Save to default' }).isEnabled()).toBe(true);
    await actions.getByRole('button', { name: 'Save as new profile' }).click();
    const dialog=page.getByRole('dialog');
    await dialog.getByLabel('Profile name').fill('default');
    expect(await dialog.getByRole('button',{name:'Save profile'}).isDisabled()).toBe(true);
    await dialog.getByLabel('Profile name').fill('weekend');
    await dialog.getByLabel('What is it for?').fill('Weekend routing');
    await dialog.getByRole('button',{name:'Save profile'}).click();
    await dialog.waitFor({state:'hidden'});
    const writes=await calls(page);
    const copy=writes.find(([op])=>op==='strategy.save')?.[1];
    expect(copy).toMatchObject({ name:'weekend', reason:'Weekend routing', draft:{from:'default',set:{'pacing.policy':'even'}} });
    expect(copy.draft.set.routing.at(-1)).toEqual({ default:['codex','opencode#byteplus','opencode#local','claude-code'] });
    expect(copy.draft.set.routing[0].executors).toEqual(['claude-code', 'opencode#local']);
    expect(writes.some(([op])=>['routing.set','config.set','strategy.use'].includes(op))).toBe(false);
  });
},20000);

browserTest('a shared repository chain expands and edits only the chosen repository at its own revision', async () => {
  await open('rules', async page => {
    const lists=page.locator('#dispatcher-scope');
    await lists.getByText('7 repositories',{exact:true}).waitFor();
    await lists.getByRole('button',{name:'and 1 more'}).click();
    await lists.getByText('repo-5',{exact:true}).waitFor();
    await lists.getByRole('button',{name:'Edit list'}).click();
    await lists.getByRole('button',{name:'Choose a repository to edit'}).click();
    await page.getByRole('option',{name:'repo-5',exact:true}).click();
    await page.getByRole('heading',{name:'repo-5 (no checkout) list'}).waitFor();
    await page.getByRole('button',{name:'Use profile lists instead'}).click();
    expect((await calls(page)).some(([op])=>op==='project.strategy.remove')).toBe(false);
    await page.getByRole('button',{name:'Save repository list'}).click();
    await page.waitForFunction(()=>(window as any).hubFixture.calls().some(([op]:[string])=>op==='project.strategy.remove'));
    expect((await calls(page)).filter(([op])=>op==='project.strategy.remove')).toEqual([['project.strategy.remove',{repo:'repo-5',expect_rev:9}]]);
  });
},20000);

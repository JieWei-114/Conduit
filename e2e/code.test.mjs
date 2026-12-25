// The map of the user's code: made from a folder written here.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { mkdirSync, realpathSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit, tempDir } from './lib/conduit.mjs';

let c, browser, page, dir;
const names = async () => {
  const s = await c.mcpSession();
  const all = (await s.rpc('tools/list', {})).msg.result.tools.map((t) => t.name);
  await s.close();
  return all;
};

before(async () => {
  dir = join(realpathSync(tempDir('conduit-code-e2e')), 'shop');
  mkdirSync(join(dir, 'src'), { recursive: true });
  mkdirSync(join(dir, 'dist'));
  writeFileSync(join(dir, '.gitignore'), 'dist\n');
  writeFileSync(join(dir, 'dist/out.js'), 'function parcelCost() {}');
  writeFileSync(join(dir, 'src/cost.ts'), '/** What a parcel costs by its weight. */\nexport function parcelCost(grams: number) { return grams * 2; }\n');
  writeFileSync(join(dir, 'src/cart.ts'), "import { parcelCost } from './cost';\nexport class Cart {\n  total() { return parcelCost(5); }\n}\n");
  c = await startConduit();
  browser = await launchBrowser();
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

describe('the code map', () => {
  it('is added in the window, finds by what something does, and leads to what uses it', async () => {
    page = await c.page(browser, { tab: 'AI' });
    await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Code' }).click();
    await page.getByText('No code yet').waitFor();
    await page.getByLabel('A folder of code').fill('/');
    await page.getByRole('button', { name: 'Add', exact: true }).click();
    await page.getByText(/holds everything of yours/).waitFor();
    await page.getByLabel('A folder of code').fill(dir);
    await page.getByRole('button', { name: 'Add', exact: true }).click();
    await page.getByText(/2 files, 6 lines, 3 definitions/).waitFor();
    await page.getByLabel('Find in the code').fill('price by weight of a parcel');
    await page.getByRole('list', { name: 'Found' }).getByRole('button', { name: /^parcelCost/ }).click();
    const one = page.getByRole('article', { name: 'parcelCost' });
    await one.getByRole('button', { name: /Cart\.total src\/cart\.ts:3/ }).click();
    await page.getByRole('article', { name: 'Cart.total' }).getByRole('button', { name: /parcelCost/ }).waitFor();
  });

  it('answers an assistant, and follows the files as they change', async () => {
    const found = (await c.mcp('code_find', { q: 'parcelCost' })).json.found[0];
    assert.deepEqual([found.at, found.usedBy], ['src/cost.ts:2', [{ name: 'Cart.total', at: 'src/cart.ts:3', test: null }]]);
    writeFileSync(join(dir, 'src/late.ts'), "import { parcelCost } from './cost';\nexport const late = () => parcelCost(9);\n");
    await new Promise((r) => setTimeout(r, 2100));
    assert.equal((await c.mcp('code_find', { q: 'parcelCost' })).json.found[0].usedBy.length, 2);
    assert.match((await c.mcp('code_map', {})).json.map, /^src\/cost\.ts/);
  });

  it('is off an assistant’s list once no folder is left', async () => {
    assert.ok((await names()).includes('code_find'));
    await page.getByRole('button', { name: 'Take off' }).click();
    await page.waitForTimeout(700);
    await page.getByRole('button', { name: /Click again/ }).click();
    await page.getByText('No code yet').waitFor();
    assert.ok(!(await names()).includes('code_find'));
    assert.match((await c.mcp('code_find', { q: 'x' })).text, /added no folder/);
  });
});

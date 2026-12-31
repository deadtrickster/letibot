// The token sheet: the reference pictures, plus the two rules that are not pictures - nothing the
// page says is wrong, and every syntax colour clears 4.5:1 on the ground it is drawn on.
import { expect, test } from '@playwright/test';
import { assertNoSidewaysScroll, contrastRatio, watchConsole } from './check.mjs';

const MIN_RATIO = 4.5;

test('@shot the token sheet holds and says nothing', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'web look - tokens' })).toBeVisible();
  await assertNoSidewaysScroll(page, 'the token sheet');
  await expect(page).toHaveScreenshot('tokens.png', { fullPage: true });
  watch.assert();
});

// Measured on the rendered page: the sheet asks for its bands with `color-mix()`, and a browser
// that resolves them differently from `scripts/gen-tokens-css.py` is what this catches.
for (const theme of ['light', 'dark']) {
  test(`every syntax colour clears ${MIN_RATIO}:1 on every ground (${theme})`, async ({ page }) => {
    const watch = watchConsole(page);
    await page.goto(`/?theme=${theme}`);
    const probes = await page.$$eval('#syntax td[data-fg]', (cells) =>
      cells.map((cell) => ({
        role: cell.dataset.fg,
        ground: cell.dataset.ground,
        color: getComputedStyle(cell).color,
        background: getComputedStyle(cell).backgroundColor,
      })),
    );
    expect(probes.length, 'the sheet drew no syntax probes').toBeGreaterThan(0);
    const measured = probes.map((probe) => ({ ...probe, ratio: contrastRatio(probe.color, probe.background) }));
    console.log(measured.map((m) => `${m.role} on ${m.ground} = ${m.ratio.toFixed(2)}`).join('\n'));
    const under = measured.filter((m) => m.ratio < MIN_RATIO);
    expect(
      under,
      `under ${MIN_RATIO}:1: ${under.map((m) => `${m.role} on ${m.ground} = ${m.ratio.toFixed(2)}`).join(', ')}`,
    ).toEqual([]);
    watch.assert();
  });
}

// The card's numbers are git's, its word marks are on both sides, and the fade is only drawn while
// there is more to the right. These are the three things a picture review cannot check.
test('the diff card adds up, marks both sides, and fades only when there is more', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/?theme=dark');

  const resolve = page.locator('#diffs > .diff', { hasText: 'resolve.rs' }).first();
  // The header's counts are the rows the card draws, so they cannot drift from the diff.
  const head = await resolve.locator('.counts').innerText();
  const adds = await resolve.locator('.ln.add').count();
  const dels = await resolve.locator('.ln.del').count();
  expect(head.replace(/\s+/g, ' ')).toBe(`+${adds} -${dels}`);
  expect(await resolve.locator('.w-add').count(), 'no word mark on the added side').toBeGreaterThan(0);
  expect(await resolve.locator('.w-del').count(), 'no word mark on the deleted side').toBeGreaterThan(0);

  // The missing final newline is its own row: no number, no backslash, not the code's text.
  const nonl = page.locator('#diffs .nonl-row');
  await expect(nonl.first()).toBeVisible();
  expect(await nonl.first().innerText()).not.toContain('\\');
  expect(await nonl.first().locator('.no, .nn').allInnerTexts()).toEqual(['', '']);

  // A zero side is dropped from the counts.
  const deleted = page.locator('#diffs > .diff', { hasText: 'goes-away.rs' }).first();
  expect(await deleted.locator('.counts').innerText()).toBe('-214');
  const renamed = page.locator('#diffs > .diff', { hasText: 'new-name.rs' }).first();
  expect(await renamed.locator('.counts').count()).toBe(0);

  // The fade is drawn while there is more to the right, and gone at the end of the scroll.
  await page.setViewportSize({ width: 390, height: 844 });
  const wrap = resolve.locator('.fade-wrap');
  await expect(wrap).toHaveAttribute('data-more', '');
  await resolve.locator('.scroller').evaluate((el) => {
    el.scrollLeft = el.scrollWidth;
  });
  await expect(wrap).not.toHaveAttribute('data-more', '');
  watch.assert();
});

// The switch: the OS until it is flipped, and the flip survives a reload. `sessionStorage` throws
// in the artifactd viewer frame, so this also proves the page remembers when storage is refused.
test('the theme choice follows the OS until it is flipped, and a reload keeps the flip', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/');
  await expect(page.locator('html')).not.toHaveAttribute('data-theme', /.+/);

  await page.getByRole('button', { name: 'dark' }).click();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
  await expect(page.getByRole('button', { name: 'dark' })).toHaveAttribute('aria-pressed', 'true');

  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');

  await page.getByRole('button', { name: 'OS' }).click();
  await page.reload();
  await expect(page.locator('html')).not.toHaveAttribute('data-theme', /.+/);
  watch.assert();
});

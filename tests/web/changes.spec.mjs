// The Changes page: one reference picture per device and theme, then the behaviour a picture cannot
// prove - the address follows n/p, j/k moves the ring, Side by side and Ignore white space re-render
// the same data, a fold keeps the scroll place, and a long path stays readable and copyable.
import { expect, test } from '@playwright/test';
import { assertNoSidewaysScroll, watchConsole } from './check.mjs';

const RANGE_FILES = 8;

test('@shot the changes page holds and says nothing', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  await expect(page.getByRole('heading', { name: 'Commits' })).toBeVisible();
  await assertNoSidewaysScroll(page, 'the changes page');
  await expect(page).toHaveScreenshot('changes.png', { fullPage: true });
  watch.assert();
});

test('the range is the branch, and its counts are the files it lists', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  const rows = page.locator('#file-list > li');
  await expect(rows).toHaveCount(RANGE_FILES);
  await expect(page.locator('#range-counts')).toContainText(`${RANGE_FILES} files`);
  // All changes is pinned first and is where the page opens.
  await expect(page.locator('#commit-list > li').first()).toContainText('All changes');
  await expect(page.locator('#commit-list a[aria-current="true"]')).toContainText('All changes');
  watch.assert();
});

test('n and p move commits and the address follows', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  await page.locator('body').click({ position: { x: 5, y: 5 } });

  await page.keyboard.press('n');
  await expect(page).toHaveURL(/#commit\/[0-9a-f]{9,}$/);
  await expect(page.locator('#crumb-what')).toContainText('topic');
  const first = await page.evaluate(() => location.hash);
  await expect(page.locator('#commit-list a[aria-current="true"]')).not.toContainText('All changes');
  // The list is oldest first, so Next from All changes lands on the oldest commit.
  await expect(page.locator('#commit-list li:nth-child(2) a')).toHaveAttribute('aria-current', 'true');

  await page.keyboard.press('n');
  await expect(page).not.toHaveURL(new RegExp(`${first}$`));
  await page.keyboard.press('p');
  await expect(page).toHaveURL(new RegExp(`${first}$`));

  // The address is the view: opening it cold lands on the same commit.
  await page.goto(`/changes.html${first}`);
  await expect(page.locator('#crumb-what')).toContainText(first.slice('#commit/'.length, '#commit/'.length + 9));
  watch.assert();
});

test('j and k move the ring, and the first card is not ringed until asked', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  await expect(page.locator('.diff.focused')).toHaveCount(0);
  await page.keyboard.press('j');
  await expect(page.locator('.diff.focused')).toHaveCount(1);
  const firstPath = await page.locator('.diff.focused').getAttribute('data-path');
  await page.keyboard.press('j');
  const secondPath = await page.locator('.diff.focused').getAttribute('data-path');
  expect(secondPath).not.toBe(firstPath);
  await page.keyboard.press('k');
  await expect(page.locator('.diff.focused')).toHaveAttribute('data-path', firstPath);
  watch.assert();
});

test('Side by side re-renders the same lines in two panes, and is not offered on a phone', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  await page.getByRole('button', { name: 'Side by side' }).click();
  await expect(page.getByRole('button', { name: 'Side by side' })).toHaveAttribute('aria-pressed', 'true');
  expect(await page.locator('.diff.sbs').count()).toBeGreaterThan(0);
  expect(await page.locator('.sbs-row').count()).toBeGreaterThan(0);
  // The counts did not change: it is the same change drawn twice, not a different range.
  await expect(page.locator('#range-counts')).toContainText(`${RANGE_FILES} files`);

  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByRole('button', { name: 'Side by side' })).toBeHidden();
  watch.assert();
});

test('Ignore white space changes the counts it claims to', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  const before = await page.locator('#range-counts').innerText();
  await page.getByRole('button', { name: 'Ignore white space' }).click();
  await expect(page.getByRole('button', { name: 'Ignore white space' })).toHaveAttribute('aria-pressed', 'true');
  const after = await page.locator('#range-counts').innerText();
  expect(after).not.toBe(before);
  expect(after).toContain('whitespace ignored');
  await expect(page.locator('#file-list > li')).toHaveCount(RANGE_FILES - 1);
  watch.assert();
});

test('a folded file expands, and a long path ellipsises but stays whole in the title', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  const folded = page.locator('.diff', { hasText: 'goes-away.rs' }).first();
  await expect(folded).toBeVisible();
  expect(await folded.locator('.ln').count()).toBe(0);
  await expect(folded.locator('.none')).toContainText('folded - 214 lines');
  // The note about rows that did not fit is read only once the rows are open.
  await expect(folded).not.toContainText('did not fit');
  await folded.locator('button.fold').click();
  expect(await folded.locator('.ln').count()).toBeGreaterThan(0);
  await expect(folded).toContainText('did not fit');

  // A binary and a rename with no edits have nothing to open, so no button at all.
  await expect(page.locator('.diff', { hasText: 'blob.dat' }).first().locator('button.fold')).toHaveCount(0);
  await expect(page.locator('.diff', { hasText: 'new-name.rs' }).first().locator('button.fold')).toHaveCount(0);

  const path = page.locator('.diff .path').filter({ hasText: 'a_really_long_module_name' }).first();
  await expect(path).toHaveAttribute('title', /a_really_long_module_name_that_never_fits/);
  watch.assert();
});

test('back restores the scroll place', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  await page.evaluate(() => window.scrollTo(0, 600));
  await page.locator('#commit-list a').nth(1).click();
  await expect(page).toHaveURL(/#commit\//);
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.goBack();
  await expect(page).toHaveURL(/changes\.html$/);
  await expect
    .poll(() => page.evaluate(() => Math.round(window.scrollY)))
    .toBeGreaterThan(300);
  watch.assert();
});

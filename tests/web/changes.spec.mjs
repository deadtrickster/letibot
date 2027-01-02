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
  // A desk width: at 390 the button is not offered at all, which the end of this test checks.
  await page.setViewportSize({ width: 1280, height: 800 });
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
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto('/changes.html');
  const folded = page.locator('.diff', { hasText: 'goes-away.rs' }).first();
  await expect(folded).toBeVisible();
  // The rows are in the card so its `+` has something to open, and none of them is shown.
  expect(await folded.locator('.ln').count()).toBeGreaterThan(0);
  await expect(folded.locator('.ln').first()).toBeHidden();
  await expect(folded.locator('.fold-note')).toContainText('folded - 214 lines');
  // The note about rows that did not fit is read only once the rows are open.
  await expect(folded.locator('.fold-note')).not.toContainText('did not fit');
  await folded.locator('button.fold').click();
  await expect(folded.locator('.ln').first()).toBeVisible();
  await expect(folded.locator('.body')).toContainText('did not fit');

  // A binary and a rename with no edits have nothing to open, so no button at all.
  await expect(page.locator('.diff', { hasText: 'blob.dat' }).first().locator('button.fold')).toHaveCount(0);
  await expect(page.locator('.diff', { hasText: 'new-name.rs' }).first().locator('button.fold')).toHaveCount(0);

  const path = page.locator('.diff .path').filter({ hasText: 'a_really_long_module_name' }).first();
  await expect(path).toHaveAttribute('title', /a_really_long_module_name_that_never_fits/);
  watch.assert();
});

test('one commit selected names that commit and its title, not the branch', async ({ page }) => {
  const watch = watchConsole(page);
  // A desk width, where the commit list is open and its rows are what a reader clicks.
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto('/changes.html');
  await page.locator('#commit-list a').nth(1).click();
  await expect(page).toHaveURL(/#commit\//);
  const sha = (await page.evaluate(() => location.hash)).slice('#commit/'.length);
  // The range is that commit against its parent: the head is a sha, and the title sits beside it.
  await expect(page.locator('#range-head-ref')).toHaveText(sha.slice(0, 9));
  const subject = (await page.locator('#commit-list a[aria-current="true"] .subject').textContent()).trim();
  expect(subject.length).toBeGreaterThan(0);
  await expect(page.locator('#range-subject')).toHaveText(subject);
  watch.assert();
});

test('Side by side carries the marks, the dots and the fold button the one column has', async ({ page }) => {
  const watch = watchConsole(page);
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto('/changes.html');
  const marks = (root) =>
    page.evaluate((sel) => {
      const card = [...document.querySelectorAll('.diff')].find((c) => c.dataset.path === sel);
      return {
        add: card.querySelectorAll('.w-add').length,
        del: card.querySelectorAll('.w-del').length,
        dots: card.querySelectorAll('.ws').length,
        fold: (card.querySelector('.fold-row button') || {}).textContent || '',
      };
    }, root);
  const one = { resolve: await marks('src/resolve.rs'), notes: await marks('docs/notes.md') };
  expect(one.resolve.add).toBeGreaterThan(0);
  expect(one.notes.dots).toBeGreaterThan(0);
  expect(one.resolve.fold).toMatch(/^Show \d+ lines$/);

  await page.getByRole('button', { name: 'Side by side' }).click();
  expect(await marks('src/resolve.rs')).toEqual(one.resolve);
  expect(await marks('docs/notes.md')).toEqual(one.notes);
  // The sign is back, so colour is not the only thing that tells the sides apart.
  expect(await page.locator('.diff.sbs .half.del .sign').first().innerText()).toBe('-');
  expect(await page.locator('.diff.sbs .half.add .sign').first().innerText()).toBe('+');
  watch.assert();
});

test('a folded lockfile has a button and opens like any other file', async ({ page }) => {
  const watch = watchConsole(page);
  await page.goto('/changes.html');
  const lock = page.locator('.diff[data-path="Cargo.lock"]');
  await expect(lock.locator('button.fold')).toHaveText('+');
  await expect(lock.locator('.fold-note')).toContainText('folded - generated');
  await lock.locator('button.fold').click();
  await expect(lock.locator('button.fold')).toHaveText('-');
  expect(await lock.locator('.ln').count()).toBeGreaterThan(0);
  watch.assert();
});

test('a phone list says it opens, and a dropped folder leaves its dots', async ({ page }) => {
  const watch = watchConsole(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/changes.html');
  const summary = page.locator('#commits-details > summary');
  await expect(page.locator('#commits-details')).not.toHaveAttribute('open', '');
  expect(await summary.evaluate((s) => getComputedStyle(s, '::before').content)).toContain('\u25b8');
  await summary.click();
  expect(await summary.evaluate((s) => getComputedStyle(s, '::before').content)).toContain('\u25be');

  // The long path loses its folders on a phone but keeps `…/`, and the whole path in the title.
  const path = page.locator('.diff .path').filter({ hasText: 'a_really_long_module_name' }).first();
  await expect(path.locator('.dirs-short')).toBeVisible();
  await expect(path.locator('.dirs-short')).toHaveText('\u2026/');
  await expect(path.locator('.dirs')).toBeHidden();
  await expect(path).toHaveAttribute('title', /a_really_long_module_name/);
  watch.assert();
});

test('1440 shows the folded line only while the list is folded, and the file list keeps its dots', async ({ page }) => {
  const watch = watchConsole(page);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto('/changes.html');
  // On a desk the list is open, so the row itself says which commit is selected.
  await expect(page.locator('#commits-note')).toBeHidden();
  // The 320px column drops a long path's folders; `…/` stays in front of the name.
  const row = page.locator('#file-list li').filter({ hasText: 'a_really_long_module_name' }).first();
  await expect(row.locator('.dirs-short')).toBeVisible();
  await expect(row.locator('.dirs-short')).toHaveText('\u2026/');
  await expect(row.locator('.dirs')).toBeHidden();
  await expect(row.locator('.path')).toHaveAttribute('title', /crates\/bridge\/src\/head_api\//);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/changes.html');
  await expect(page.locator('#commits-note')).toBeVisible();
  watch.assert();
});

test('back restores the scroll place', async ({ page }) => {
  const watch = watchConsole(page);
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto('/changes.html');
  await page.evaluate(() => window.scrollTo(0, 600));
  // `n` moves the commit without moving the scroll, so the place the reader left is their own;
  // clicking a row scrolls it into view first, which would remember the top instead.
  await page.keyboard.press('n');
  await expect(page).toHaveURL(/#commit\//);
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.goBack();
  await expect(page).toHaveURL(/changes\.html$/);
  await expect
    .poll(() => page.evaluate(() => Math.round(window.scrollY)))
    .toBeGreaterThan(300);
  watch.assert();
});

test('at 720 and 900 the code takes the width: the lists fold above it', async ({ page }) => {
  const watch = watchConsole(page);
  for (const width of [720, 900]) {
    await page.setViewportSize({ width, height: 900 });
    await page.goto('/changes.html');
    await expect(page.getByRole('heading', { name: 'Commits' })).toBeVisible();
    const pane = await page.locator('#diffs').boundingBox();
    // A typical line is about 80 columns of 12.5px mono plus the gutters.
    expect(pane.width, `the diff pane at ${width}`).toBeGreaterThanOrEqual(width - 40);
    const lists = await page.locator('#files').boundingBox();
    expect(lists.y, `the file list sits above the diffs at ${width}`).toBeLessThan(pane.y);
    await expect(page.locator('#files-details')).not.toHaveAttribute('open', '');
    await expect(page.getByRole('button', { name: 'Side by side' })).toBeHidden();
    await assertNoSidewaysScroll(page, `the changes page at ${width}`);
  }
  // Split view is offered where each half still holds a line.
  await page.setViewportSize({ width: 1100, height: 900 });
  await expect(page.getByRole('button', { name: 'Side by side' })).toBeHidden();
  await page.setViewportSize({ width: 1280, height: 800 });
  await expect(page.getByRole('button', { name: 'Side by side' })).toBeVisible();
  watch.assert();
});

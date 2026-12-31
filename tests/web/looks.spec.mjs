// The extra looks: the widths the operator reads, in both themes, including the unfolded foldable
// band (600–900), which is a primary width here and not a fallback.
import { expect, test } from '@playwright/test';
import { assertNoSidewaysScroll, watchConsole } from './check.mjs';
import { LOOK_HEIGHTS, LOOK_WIDTHS } from './playwright.config.mjs';

// Phone landscape is the shape a phone is in when it is propped up, and it is the one width where
// a two-column layout turns into a sideways page.
const LOOKS = [
  ...LOOK_WIDTHS.map((width) => ({ width, height: LOOK_HEIGHTS[width] })),
  { width: 844, height: 390 },
];

for (const look of LOOKS) {
  for (const theme of ['light', 'dark']) {
    test(`the sheet at ${look.width}x${look.height} ${theme}`, async ({ page }) => {
      const watch = watchConsole(page);
      await page.setViewportSize({ width: look.width, height: look.height });
      await page.goto(`/?theme=${theme}`);
      await expect(page.getByRole('heading', { name: 'web look - tokens' })).toBeVisible();
      await assertNoSidewaysScroll(page, `the sheet at ${look.width}x${look.height} ${theme}`);
      await expect(page).toHaveScreenshot(`sheet-${look.width}x${look.height}-${theme}.png`, { fullPage: true });
      watch.assert();
    });

    test(`the changes page at ${look.width}x${look.height} ${theme}`, async ({ page }) => {
      const watch = watchConsole(page);
      await page.setViewportSize({ width: look.width, height: look.height });
      await page.goto(`/changes.html?theme=${theme}`);
      await expect(page.getByRole('heading', { name: 'Commits' })).toBeVisible();
      await assertNoSidewaysScroll(page, `the changes page at ${look.width}x${look.height} ${theme}`);
      await expect(page).toHaveScreenshot(`changes-${look.width}x${look.height}-${theme}.png`, { fullPage: true });
      watch.assert();
    });
  }
}

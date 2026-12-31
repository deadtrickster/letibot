// The shot matrix. Reference pictures are desktop and phone in both themes; the extra looks cover
// the widths the operator actually reads, including the unfolded foldable band, which is a primary
// width and not a edge case.
//
// Behaviour (console errors, no sideways scroll, measured contrast) runs in the light projects,
// which is where a page's text and links are judged; the dark projects take pictures only, because
// behaviour does not depend on the palette.
import { defineConfig } from '@playwright/test';

const VIEWPORTS = {
  desktop: { width: 1280, height: 800 },
  phone: { width: 390, height: 844 },
};

const reference = (device, colorScheme) => ({
  name: `${device}-${colorScheme}`,
  testIgnore: 'looks.spec.mjs',
  grep: colorScheme === 'dark' ? /@shot/ : undefined,
  use: {
    viewport: VIEWPORTS[device],
    colorScheme,
    hasTouch: device === 'phone',
    isMobile: device === 'phone',
  },
});

// 390, 600, 720, 900, 1440 and phone landscape, both themes: `looks.spec.mjs` walks these and names
// each picture after the width, so one project holds them all.
const LOOK_WIDTHS = [390, 600, 720, 900, 1280, 1440];
const LOOK_HEIGHTS = { 390: 844, 600: 900, 720: 900, 900: 1200, 1280: 800, 1440: 900 };

export default defineConfig({
  testDir: '.',
  outputDir: process.env.OUT || 'results',
  fullyParallel: true,
  workers: 4,
  reporter: [['list']],
  timeout: 30_000,
  snapshotPathTemplate: 'shots/{projectName}/{arg}{ext}',
  expect: {
    toHaveScreenshot: {
      animations: 'disabled',
      caret: 'hide',
      stylePath: 'still.css',
      // A little slack for font hinting between machines; a moved rule, a wrong colour or a
      // truncated word is far more than this.
      maxDiffPixels: 40,
    },
  },
  use: {
    // The page under test: `run.sh` serves the bundle and names it here.
    baseURL: process.env.URL || 'http://127.0.0.1:8811',
    timezoneId: 'UTC',
    locale: 'en-GB',
  },
  projects: [
    reference('desktop', 'light'),
    reference('phone', 'light'),
    reference('desktop', 'dark'),
    reference('phone', 'dark'),
    {
      name: 'looks',
      testMatch: 'looks.spec.mjs',
      use: { viewport: VIEWPORTS.desktop, colorScheme: 'light' },
    },
  ],
});

export { LOOK_WIDTHS, LOOK_HEIGHTS };

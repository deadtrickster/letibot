// The three checks that hold on every page in this family, so no spec forgets one.
import { expect } from '@playwright/test';

/**
 * Collect what the page says is wrong; `assert()` is for `afterEach`. A console error, an exception
 * or a failed request is red even when the picture looks right - a page whose worker died loses
 * its colour on somebody's machine.
 */
export function watchConsole(page) {
  const problems = [];
  page.on('console', (message) => {
    if (message.type() === 'error') problems.push(`console.error: ${message.text()}`);
  });
  page.on('pageerror', (error) => problems.push(`page error: ${error.message}`));
  page.on('requestfailed', (request) => {
    const failure = request.failure();
    problems.push(`request failed: ${request.method()} ${request.url()} - ${failure ? failure.errorText : 'no reason given'}`);
  });
  return {
    problems,
    assert() {
      expect(problems, 'the page said something was wrong:\n' + problems.join('\n')).toEqual([]);
    },
  };
}

/**
 * The page itself must not scroll sideways; a wide thing inside a scroll container (a log, a diff
 * body) is fine. These pages are read on a phone, where 20px too wide makes the screen a drag.
 */
export async function assertNoSidewaysScroll(page, label = '') {
  const measured = await page.evaluate(() => {
    const doc = document.documentElement;
    return {
      pageScroll: doc.scrollWidth - doc.clientWidth,
      bodyScroll: document.body.scrollWidth - document.body.clientWidth,
      wide: Array.from(document.querySelectorAll('body *'))
        .filter((el) => el.getBoundingClientRect().right > doc.clientWidth + 1)
        // Name only what nothing scrolls: an element inside an `overflow` container is where a wide
        // line is supposed to live, and naming it would blame the wrong card.
        .filter((el) => {
          for (let owner = el.parentElement; owner && owner !== document.body; owner = owner.parentElement)
            if (getComputedStyle(owner).overflowX !== 'visible') return false;
          return true;
        })
        .slice(0, 6)
        .map((el) => `${el.tagName.toLowerCase()}${el.id ? '#' + el.id : ''}${
          el.className && typeof el.className === 'string' ? '.' + el.className.trim().split(/\s+/)[0] : ''
        }`),
    };
  });
  expect(
    Math.max(measured.pageScroll, measured.bodyScroll),
    `${label} scrolls sideways; elements past the right edge: ${measured.wide.join(', ') || 'none named'}`,
  ).toBeLessThanOrEqual(1);
}

/** WCAG contrast from two computed colours, as the browser spells them. An alpha is flattened onto
 *  the ground beneath, which is what a reader's eye does with a tint. */
export function contrastRatio(foreground, background) {
  const fg = parseColor(foreground);
  const bg = parseColor(background);
  const flat = fg.a >= 1 ? fg.rgb : mixOnto(fg, bg);
  const one = luminance(flat);
  const two = luminance(bg.rgb);
  const hi = Math.max(one, two);
  const lo = Math.min(one, two);
  return (hi + 0.05) / (lo + 0.05);
}

// `color-mix()` computes to `color(srgb 0..1 ...)`, which is a colour and not a bug.
function parseColor(text) {
  const srgb = /^color\(srgb ([^)]+)\)$/.exec(text);
  if (srgb) {
    const rgb = srgb[1].split(/[\s/]+/).filter((s) => s !== '').slice(0, 3).map((n) => Number(n) * 255);
    if (rgb.length !== 3 || rgb.some((n) => Number.isNaN(n))) throw new Error(`not a colour: ${text}`);
    return { rgb, a: 1 };
  }
  const m = /rgba?\(([^)]+)\)/.exec(text);
  if (!m) throw new Error(`not an rgb colour: ${text}`);
  const parts = m[1].split(/[\s,/]+/).filter((s) => s !== '').map(Number);
  const rgb = parts.slice(0, 3);
  const a = parts.length > 3 ? parts[3] : 1;
  if (rgb.some((n) => Number.isNaN(n))) throw new Error(`not an rgb colour: ${text}`);
  return { rgb, a };
}

function mixOnto(fg, bg) {
  return fg.rgb.map((c, i) => c * fg.a + bg.rgb[i] * (1 - fg.a));
}

function luminance(rgb) {
  const [r, g, b] = rgb.map((c) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

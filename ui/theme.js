// `data-theme` on the root element is what the sheet reads, and no attribute means the OS decides.
// `sessionStorage` and `localStorage` THROW in the artifactd viewer frame (sandboxed without
// `allow-same-origin`), so memory falls back to `window.name`, which survives a reload there.
(function (global) {
  'use strict';

  var KEY = 'letibot.theme';
  var NAME_PREFIX = 'letibot-theme:';

  function root() {
    return document.documentElement;
  }

  // The one place a sandboxed frame can keep a word across a reload.
  function fromName() {
    try {
      var name = global.name || '';
      return name.indexOf(NAME_PREFIX) === 0 ? name.slice(NAME_PREFIX.length) : null;
    } catch (e) {
      return null;
    }
  }

  function toName(theme) {
    try {
      global.name = theme ? NAME_PREFIX + theme : '';
    } catch (e) {
      // A frame that will not let us name it keeps the choice for this load only.
    }
  }

  function fromStorage() {
    try {
      return global.localStorage.getItem(KEY);
    } catch (e) {
      return null;
    }
  }

  function toStorage(theme) {
    try {
      if (theme) global.localStorage.setItem(KEY, theme);
      else global.localStorage.removeItem(KEY);
    } catch (e) {
      // The sandbox forbids it; `window.name` already has it.
    }
  }

  // `?theme=dark` is what a shot and a shared link use: it wins for this load without overwriting
  // the stored word.
  function fromUrl() {
    try {
      var q = new URL(global.location.href).searchParams.get('theme');
      return q === 'light' || q === 'dark' ? q : null;
    } catch (e) {
      return null;
    }
  }

  function stored() {
    return fromName() || fromStorage();
  }

  /** The theme in force: the chosen word, or `null` when the OS decides. */
  function current() {
    var theme = root().getAttribute('data-theme');
    return theme === 'light' || theme === 'dark' ? theme : null;
  }

  /** Paint the choice. `null` gives the page back to `prefers-color-scheme`. */
  function apply(theme) {
    if (theme === 'light' || theme === 'dark') root().setAttribute('data-theme', theme);
    else root().removeAttribute('data-theme');
    root().dispatchEvent(new CustomEvent('letibot-theme', { detail: { theme: currentTheme() } }));
  }

  /** What the page is drawn in right now, always a word: `null` resolved through the OS. */
  function currentTheme() {
    var chosen = current();
    if (chosen) return chosen;
    return global.matchMedia && global.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }

  /** The person's choice: `null` means they never made one, so the OS still decides. */
  function chosen() {
    return fromUrl() || stored();
  }

  /** Remember a choice (`null` forgets it) and paint it. */
  function set(theme) {
    toName(theme);
    toStorage(theme);
    apply(theme);
  }

  /** Paint whatever was remembered, and start following the OS again when it changes under us. */
  function start() {
    apply(chosen());
    if (global.matchMedia) {
      var mq = global.matchMedia('(prefers-color-scheme: dark)');
      var onChange = function () {
        if (!current()) apply(null);
      };
      if (mq.addEventListener) mq.addEventListener('change', onChange);
      else if (mq.addListener) mq.addListener(onChange);
    }
  }

  global.LetibotTheme = {
    start: start,
    apply: apply,
    set: set,
    chosen: chosen,
    current: current,
    currentTheme: currentTheme,
  };
})(window);

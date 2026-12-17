// A blocking, same-origin script so the first paint (including sign-in) uses the saved appearance.
// Classic-script top-level `const` stays off globalThis, so the API is assigned there explicitly
// for appearance.js and the cross-tab storage listener.
globalThis.appearance = (() => {
  const key = 'superlab.appearance';
  const choices = {
    mode: ['system', 'dark', 'light'],
    theme: ['obsidian', 'dusk', 'marine', 'pine', 'rose', 'ember'],
    canvas: ['theme', 'neutral', 'pure'],
    accent: ['theme', 'mint', 'blue', 'violet', 'pink', 'orange', 'gold'],
    font: ['inter', 'system'],
  };
  const renamed = { astra: 'obsidian', iris: 'dusk', ocean: 'marine', grove: 'pine' };
  const defaults = { mode: 'dark', theme: 'obsidian', canvas: 'theme', accent: 'theme', font: 'inter' };
  const root = document.documentElement;

  function apply(settings) {
    for (const [name, options] of Object.entries(choices)) {
      let value = settings?.[name];
      if (name === 'theme') value = renamed[value] ?? value;
      root.dataset[name] = options.includes(value) ? value : defaults[name];
    }
  }

  try {
    apply(JSON.parse(localStorage.getItem(key)));
  } catch {
    apply(defaults);
  }

  function save(patch) {
    apply({ ...root.dataset, ...patch });
    document.dispatchEvent(new CustomEvent('superlab-appearance'));
    try {
      localStorage.setItem(key, JSON.stringify(Object.fromEntries(Object.keys(choices).map((name) => [name, root.dataset[name]]))));
      return true;
    } catch {
      return false;
    }
  }
  return { choices, defaults, save };
})();

/* Bridges SteamDB's browser-extension content script to ExxaTools.
   The page CSP cannot reach extension.steamdb.info, so API calls are queued
   for the Rust CDP pump; extension storage and localization are local shims. */
(() => {
  if (window.__exxaSteamDBBridge) return;
  window.__exxaSteamDBBridge = true;
  window.__exxaSteamDBRequests = window.__exxaSteamDBRequests || [];
  window.__exxaSteamDBResponses = window.__exxaSteamDBResponses || {};

  const messages = window.__exxaSteamDBMessages || {};
  const resources = window.__exxaSteamDBResources || {};
  const pending = new Map();
  let sequence = 0;

  setInterval(() => {
    const responses = window.__exxaSteamDBResponses || {};
    for (const id of Object.keys(responses)) {
      const resolve = pending.get(id);
      if (!resolve) {
        delete responses[id];
        continue;
      }
      pending.delete(id);
      const response = responses[id];
      delete responses[id];
      resolve(response);
    }
  }, 120);

  const substitutions = (text, names, values) => {
    let out = String(text || '');
    const list = Array.isArray(values) ? values : [];
    for (const [name, spec] of Object.entries(names || {})) {
      const index = Number.parseInt(String(spec.content || '$1').replace('$', ''), 10) - 1;
      const value = list[index] == null ? '' : String(list[index]);
      out = out.replaceAll('$' + name + '$', value);
    }
    list.forEach((value, index) => {
      out = out.replaceAll('$' + (index + 1) + '$', String(value));
    });
    return out;
  };

  const sendMessage = (message) => {
    const query = message && message.contentScriptQuery;
    if (query !== 'GetApp' && query !== 'GetAppPrice') {
      return Promise.resolve({ success: false, error: 'unsupported in the Steam client bridge' });
    }
    const id = 'steamdb:' + (++sequence) + ':' + Math.random().toString(36).slice(2, 8);
    window.__exxaSteamDBRequests.push({
      id,
      query,
      appid: String(message.appid || ''),
      currency: String(message.currency || ''),
    });
    return new Promise((resolve) => pending.set(id, resolve));
  };

  const api = {
    storage: {
      sync: {
        get(defaults) {
          return Promise.resolve({ ...(defaults || {}) });
        },
        set() {
          return Promise.resolve();
        },
      },
    },
    i18n: {
      getUILanguage() {
        return navigator.language || 'en';
      },
      getMessage(name, values) {
        if (name === '@@bidi_dir') return 'ltr';
        const entry = messages[name];
        if (!entry) return name;
        return substitutions(entry.message, entry.placeholders, values);
      },
    },
    runtime: {
      getURL(path) {
        if (path === 'scripts/store/subscriptions.js' && resources[path]) {
          return 'data:text/javascript;charset=utf-8,' + encodeURIComponent(resources[path]);
        }
        if (resources[path]) {
          return 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(resources[path]);
        }
        return 'data:text/plain;charset=utf-8,';
      },
      sendMessage(message) {
        return sendMessage(message);
      },
    },
  };

  Object.defineProperty(window, 'browser', {
    value: api,
    configurable: true,
    writable: true,
  });
})();

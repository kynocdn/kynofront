// tests/js/console_switch.test.js — behavioural tests for the
// KynoCDN Console switch (issue #423).
//
// The admin UI has no JavaScript test runner, so this file drives
// `assets/app.js` itself: the script is evaluated in a `vm` context
// with a minimal DOM stub, and the handlers it registers are driven
// the way a browser would drive them. That keeps the test honest — it
// exercises the file that is served to the operator, not a copy of
// its logic.
//
// The DOM stub models the shape that matters for this feature: the
// switch, the controls it gates, the identity group and the hint that
// explains the locked state.
//
// Run with: node --test tests/js/

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const APP_JS = path.join(__dirname, '..', '..', 'assets', 'app.js');

/// A minimal class list.
function classList(classes) {
  const set = new Set(classes);
  return {
    add: (c) => set.add(c),
    remove: (c) => set.delete(c),
    contains: (c) => set.has(c),
    toggle: (c, force) => {
      const on = force === undefined ? !set.has(c) : !!force;
      if (on) set.add(c);
      else set.delete(c);
      return on;
    },
  };
}

/// Whether `el` answers to `selector`.
///
/// The stub understands the shapes the feature uses: `[attribute]`
/// and `[attribute=value]`.
function matchesSelector(el, selector) {
  const m = /^\[([^\]=]+)(?:=([^\]]*))?\]$/.exec(selector);
  if (!m) return false;
  const [, attr, raw] = m;
  const value = raw === undefined ? undefined : raw.replace(/^["']|["']$/g, '');
  if (!(attr in el.attrs)) return false;
  if (value === undefined) return true;
  return el.attrs[attr] === value;
}

/// A minimal element: attributes, a dataset, a class list, a checked
/// flag and a disabled flag.
function makeEl({
  tag = 'div',
  attrs = {},
  classes = [],
  checked = false,
  disabled = false,
} = {}) {
  return {
    tagName: tag,
    attrs: Object.assign({}, attrs),
    dataset: {},
    classList: classList(classes),
    checked,
    disabled,
    hidden: false,
    getAttribute(name) {
      return name in this.attrs ? this.attrs[name] : null;
    },
    setAttribute(name, value) {
      this.attrs[name] = String(value);
    },
    removeAttribute(name) {
      delete this.attrs[name];
    },
    hasAttribute(name) {
      return name in this.attrs;
    },
    matches(selector) {
      return matchesSelector(this, selector);
    },
  };
}

/// The markup the panel renders: the switch, the controls it gates,
/// the identity group and the hint that explains the locked state.
///
/// `needsToken` says whether the stored access token can be used: a
/// token that cannot travel in a request header keeps the rotate
/// button disabled, and the switch must not make it clickable.
function page({ enabled = false, needsToken = true } = {}) {
  const toggle = makeEl({
    tag: 'input',
    attrs: { 'data-console-toggle': '', name: 'dashboard_console_enabled' },
    checked: enabled,
  });

  const nodeKey = makeEl({
    tag: 'input',
    attrs: { 'data-console-off': '', id: 'dashboard-node-key' },
    disabled: !enabled,
  });
  const reveal = makeEl({
    tag: 'button',
    attrs: { 'data-console-off': '', 'data-testid': 'dashboard-node-key-reveal' },
    disabled: !enabled,
  });
  const rotateAttrs = { 'data-console-off': '', 'data-testid': 'dashboard-rotate' };
  if (needsToken) rotateAttrs['data-console-needs-token'] = '';
  const rotate = makeEl({
    tag: 'button',
    attrs: rotateAttrs,
    disabled: !enabled || needsToken,
  });
  const reconnect = makeEl({
    tag: 'button',
    attrs: { 'data-console-off': '', 'data-testid': 'dashboard-reconnect' },
    disabled: !enabled,
  });

  const identity = makeEl({
    tag: 'fieldset',
    attrs: { 'data-console-identity': '', 'data-testid': 'dashboard-node-identity' },
  });
  const hint = makeEl({
    tag: 'p',
    attrs: { 'data-console-locked-hint': '' },
    hidden: enabled,
  });

  return { toggle, nodeKey, reveal, rotate, reconnect, identity, hint };
}

/// Load `assets/app.js` with a stubbed DOM.
function loadApp(options = {}) {
  const ui = page(options);
  const listeners = {};

  const document = {
    readyState: 'complete',
    addEventListener(type, fn) {
      (listeners[type] = listeners[type] || []).push(fn);
    },
    querySelector(sel) {
      if (sel === '[data-console-toggle]') return ui.toggle;
      if (sel === '[data-console-identity]') return ui.identity;
      if (sel === '[data-console-locked-hint]') return ui.hint;
      return null;
    },
    querySelectorAll(sel) {
      if (sel === '[data-console-off]') {
        return [ui.nodeKey, ui.reveal, ui.rotate, ui.reconnect];
      }
      return [];
    },
    getElementById() {
      return null;
    },
  };

  const sandbox = {
    document,
    console,
    Promise,
    JSON,
    Date,
    Error,
    String,
    Array,
    setTimeout,
    clearTimeout,
    AbortController,
    fetch() {
      return Promise.reject(new Error('network error'));
    },
    window: {
      setTimeout,
      clearTimeout,
      innerWidth: 1024,
      location: { search: '', pathname: '/settings' },
      history: {
        pushState() {},
        replaceState() {},
      },
      addEventListener(type, fn) {
        (listeners[type] = listeners[type] || []).push(fn);
      },
      localStorage: {
        getItem: () => null,
        setItem: () => {},
      },
    },
  };
  sandbox.window.document = document;
  vm.createContext(sandbox);
  vm.runInContext(fs.readFileSync(APP_JS, 'utf8'), sandbox);

  return { ...ui, listeners };
}

/// Flip the switch the way a browser would.
function flip(app) {
  app.toggle.checked = !app.toggle.checked;
  for (const h of app.listeners.change || []) {
    h({ target: app.toggle });
  }
}

test('the node identity is inoperable while the console is off', () => {
  const app = loadApp({ enabled: false });

  assert.equal(app.nodeKey.disabled, true, 'the node key input is disabled');
  assert.equal(app.reveal.disabled, true, 'the reveal button is disabled');
  assert.equal(app.rotate.disabled, true, 'the rotate button is disabled');
  assert.equal(app.reconnect.disabled, true, 'the reconnect button is disabled');
});

test('the node identity is operable while the console is on', () => {
  const app = loadApp({ enabled: true, needsToken: false });

  assert.equal(app.nodeKey.disabled, false, 'the node key input is enabled');
  assert.equal(app.reveal.disabled, false, 'the reveal button is enabled');
  assert.equal(app.rotate.disabled, false, 'the rotate button is enabled');
  assert.equal(app.reconnect.disabled, false, 'the reconnect button is enabled');
});

test('flipping the switch lifts the gate without a reload', () => {
  const app = loadApp({ enabled: false, needsToken: false });

  flip(app);

  assert.equal(app.nodeKey.disabled, false, 'the node key input is enabled');
  assert.equal(app.reveal.disabled, false, 'the reveal button is enabled');
  assert.equal(app.rotate.disabled, false, 'the rotate button is enabled');
  assert.equal(app.reconnect.disabled, false, 'the reconnect button is enabled');
});

test('the switch does not make the rotate button clickable', () => {
  const app = loadApp({ enabled: false, needsToken: true });

  flip(app);

  assert.equal(
    app.rotate.disabled,
    true,
    'the rotate button keeps the reason it has of its own'
  );
  assert.equal(app.nodeKey.disabled, false, 'the other controls are lifted');
});

test('the identity group is dimmed while the console is off', () => {
  const app = loadApp({ enabled: false });

  assert.equal(
    app.identity.classList.contains('opacity-60'),
    true,
    'the identity group says that it does not work'
  );

  flip(app);

  assert.equal(
    app.identity.classList.contains('opacity-60'),
    false,
    'the identity group works again'
  );
});

test('the locked hint is hidden once the console is on', () => {
  const app = loadApp({ enabled: false });

  assert.equal(app.hint.hidden, false, 'the hint explains the locked state');

  flip(app);

  assert.equal(app.hint.hidden, true, 'the hint is gone');
});

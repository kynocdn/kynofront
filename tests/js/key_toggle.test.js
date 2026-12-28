// tests/js/key_toggle.test.js — behavioural tests for the eye that
// reveals a masked key.
//
// The admin UI has no JavaScript test runner, so this file drives
// `assets/app.js` itself: the script is evaluated in a `vm` context
// with a minimal DOM stub, and the handler it registers is driven the
// way a browser would drive it. That keeps the test honest — it
// exercises the file that is served to the operator, not a copy of
// its logic.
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

/// The markup of a masked key field: the input, the eye button and the
/// two icons the button swaps between.
function page({ id = 'badbots-abuseipdb-key' } = {}) {
  const input = { id, type: 'password' };
  // The open eye is what the button shows while the value is hidden.
  const open = { classList: classList([]) };
  const closed = { classList: classList(['hidden']) };

  const button = {
    dataset: { togglePassword: id },
    attrs: { 'data-toggle-password': id, 'aria-pressed': 'false' },
    classList: classList([]),
    getAttribute(name) {
      return name in this.attrs ? this.attrs[name] : null;
    },
    setAttribute(name, value) {
      this.attrs[name] = String(value);
    },
    hasAttribute(name) {
      return name in this.attrs;
    },
    matches(selector) {
      return selector === '[data-toggle-password]';
    },
    closest(selector) {
      return selector === '[data-toggle-password]' ? button : null;
    },
    querySelector(selector) {
      if (selector === '[data-eye-open]') return open;
      if (selector === '[data-eye-closed]') return closed;
      return null;
    },
  };

  return { input, button, open, closed };
}

/// Load `assets/app.js` with a stubbed DOM.
function loadApp() {
  const ui = page();
  const listeners = {};

  const document = {
    readyState: 'complete',
    addEventListener(type, fn) {
      (listeners[type] = listeners[type] || []).push(fn);
    },
    querySelector() {
      return null;
    },
    querySelectorAll() {
      return [];
    },
    getElementById(id) {
      return id === ui.input.id ? ui.input : null;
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

/// Click the eye the way a browser would.
function click(app) {
  for (const h of app.listeners.click || []) {
    h({ target: app.button });
  }
}

test('the key field starts masked', () => {
  const app = loadApp();

  assert.equal(app.input.type, 'password', 'the value is hidden');
  assert.equal(
    app.open.classList.contains('hidden'),
    false,
    'the open eye says the value is hidden'
  );
  assert.equal(
    app.closed.classList.contains('hidden'),
    true,
    'the crossed-out eye is the one that is not shown'
  );
});

test('the eye reveals the key and the icons follow', () => {
  const app = loadApp();

  click(app);

  assert.equal(app.input.type, 'text', 'the value is readable now');
  assert.equal(
    app.open.classList.contains('hidden'),
    true,
    'the open eye is gone while the value is readable'
  );
  assert.equal(
    app.closed.classList.contains('hidden'),
    false,
    'the crossed-out eye says the value is readable'
  );
  assert.equal(
    app.button.getAttribute('aria-pressed'),
    'true',
    'the button says that it is pressed'
  );
});

test('the eye hides the key again', () => {
  const app = loadApp();

  click(app);
  click(app);

  assert.equal(app.input.type, 'password', 'the value is hidden again');
  assert.equal(
    app.open.classList.contains('hidden'),
    false,
    'the open eye is back'
  );
  assert.equal(
    app.button.getAttribute('aria-pressed'),
    'false',
    'the button is not pressed any more'
  );
});

// CommonJS entry point, and parity between the CJS and ESM export lists.
'use strict';
const assert = require('node:assert/strict');
const { test } = require('node:test');

test('require() works and exposes the same API as import', async () => {
  const cjs = require('computer-use-native');
  const esm = await import('computer-use-native');
  assert.deepEqual(Object.keys(esm).sort(), [...Object.keys(cjs), 'default'].sort());
  for (const key of Object.keys(cjs)) assert.equal(esm[key], cjs[key], key);
  assert.equal(esm.default, cjs, 'the default export is the CommonJS module itself');
  assert.equal(typeof cjs.Computer.mock, 'function');
  assert.equal(cjs.convert, undefined, 'internal helpers stay private');

  const computer = cjs.Computer.mock();
  computer.clickSync(1, 2);
  assert.equal(computer.mock.events().length, 3);
});

test('the adapters subpath matches the main entry', async () => {
  const cjs = require('computer-use-native/adapters');
  const esm = await import('computer-use-native/adapters');
  const main = require('computer-use-native');
  assert.deepEqual(Object.keys(esm).sort(), [...Object.keys(cjs), 'default'].sort());
  assert.equal(esm.default, cjs);
  for (const key of Object.keys(cjs)) {
    assert.equal(esm[key], cjs[key], key);
    assert.equal(main[key], cjs[key], key);
  }
});

test('package.json declares every platform and no install-time scripts', () => {
  const pkg = require('computer-use-native/package.json');
  assert.deepEqual(pkg.napi.targets, ['aarch64-apple-darwin', 'x86_64-apple-darwin', 'x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu']);
  assert.deepEqual(pkg.os, ['darwin', 'win32', 'linux']);
  for (const hook of ['preinstall', 'install', 'postinstall']) assert.equal(pkg.scripts[hook], undefined);
  for (const [platform, os, arch] of [['darwin-arm64', 'darwin', 'arm64'], ['darwin-x64', 'darwin', 'x64'], ['win32-x64-msvc', 'win32', 'x64']]) {
    const sub = require(`../npm/${platform}/package.json`);
    assert.equal(sub.name, `${pkg.name}-${platform}`);
    assert.equal(sub.version, pkg.version);
    assert.deepEqual([sub.os, sub.cpu], [[os], [arch]]);
    assert.equal(sub.main, `computer-use.${platform}.node`);
  }
});

test('require and import share one native instance and one set of classes', async () => {
  const cjs = require('computer-use-native');
  const esm = await import('computer-use-native');
  const fromEsm = esm.Computer.mock();
  assert.ok(fromEsm instanceof cjs.Computer);
  const error = await fromEsm.press('gone').catch((e) => e);
  assert.ok(error instanceof cjs.StaleElementError && error instanceof esm.StaleElementError);
  assert.ok(error instanceof cjs.ComputerUseError);
  assert.ok((await cjs.Computer.mock().screenshot()) instanceof esm.Screenshot);
  // One addon: a frame captured through one entry point is the same Buffer through the other.
  const a = await fromEsm.screenshot();
  const b = cjs.Computer.mock().screenshotSync();
  assert.equal(a.pixels, b.pixels);
  // Loading through a second require function (as another package would) still shares it.
  const again = require('node:module').createRequire(__filename)('computer-use-native');
  assert.equal(again.Computer, cjs.Computer);
});

test('the loader tries every candidate and explains what went wrong', () => {
  const native = require('../lib/native.cjs');
  assert.match(native.__path, /computer-use\.(darwin-(arm64|x64)|win32-x64-msvc|linux-(arm64|x64)-gnu)\.node$/);
  assert.ok(!Object.keys(native).includes('__path') && !Object.keys(native).includes('__load'));
  const load = native.__load;

  const notFound = (name) => Object.assign(new Error(`Cannot find module '${name}'\nRequire stack:\n- x`), { code: 'MODULE_NOT_FOUND' });
  const fakeRequire = (table) => {
    const req = (name) => {
      const entry = table[name];
      if (entry === undefined) throw notFound(name);
      if (entry instanceof Error) throw entry;
      return entry;
    };
    req.resolve = (name) => `/resolved/${name}`;
    return req;
  };

  // The second candidate is used when the first is absent.
  const addon = {};
  assert.equal(load(['/local/a.node', 'pkg-b'], fakeRequire({ 'pkg-b': addon })), addon);
  assert.equal(addon.__path, '/resolved/pkg-b');

  // A local build that exists but cannot be loaded no longer hides a working package.
  const dlopen = Object.assign(new Error('dlopen(/local/a.node, 0x0001): incompatible architecture'), { code: 'ERR_DLOPEN_FAILED' });
  const fallback = {};
  assert.equal(load(['/local/a.node', 'pkg-b'], fakeRequire({ '/local/a.node': dlopen, 'pkg-b': fallback })), fallback);

  // Nothing installed.
  assert.throws(
    () => load(['/local/a.node', 'pkg-b'], fakeRequire({})),
    (error) => {
      assert.equal(error.code, 'ERR_COMPUTER_USE_NO_BINARY');
      assert.match(error.message, /\/local\/a\.node: Cannot find module/);
      assert.match(error.message, /pkg-b: Cannot find module/);
      assert.match(error.message, /optional dependency/);
      return true;
    },
  );

  // Found but broken: the message says so instead of suggesting a reinstall of something absent.
  const inner = Object.assign(new Error("Cannot find module './missing-dep'"), { code: 'MODULE_NOT_FOUND' });
  assert.throws(
    () => load(['/local/a.node', 'pkg-b'], fakeRequire({ '/local/a.node': dlopen, 'pkg-b': inner })),
    (error) => {
      assert.equal(error.code, 'ERR_COMPUTER_USE_NO_BINARY');
      assert.match(error.message, /incompatible architecture/);
      assert.match(error.message, /missing-dep/);
      assert.match(error.message, /could not be loaded/);
      return true;
    },
  );
});

test('the test hooks stay out of the public surface and the typings', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const cjs = require('computer-use-native');
  assert.ok(Object.keys(cjs).every((key) => !key.startsWith('_')));
  for (const file of ['index.d.ts', 'native.d.ts', 'adapters.d.ts']) {
    const text = fs.readFileSync(path.join(__dirname, '..', 'lib', file), 'utf8');
    assert.ok(!/_test|_mockSetFrame/.test(text), `${file} mentions a test hook`);
  }
});

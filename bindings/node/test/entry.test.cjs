// CommonJS entry point, and parity between the CJS and ESM export lists.
'use strict';
const assert = require('node:assert/strict');
const { test } = require('node:test');

test('require() works and exposes the same API as import', async () => {
  const cjs = require('computer-use-native');
  const esm = await import('computer-use-native');
  assert.deepEqual(Object.keys(esm).sort(), Object.keys(cjs).sort());
  for (const key of Object.keys(cjs)) assert.equal(esm[key], cjs[key], key);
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
  assert.deepEqual(Object.keys(esm).sort(), Object.keys(cjs).sort());
  for (const key of Object.keys(cjs)) {
    assert.equal(esm[key], cjs[key], key);
    assert.equal(main[key], cjs[key], key);
  }
});

test('package.json declares both platforms and no install-time scripts', () => {
  const pkg = require('computer-use-native/package.json');
  assert.deepEqual(pkg.napi.targets, ['aarch64-apple-darwin', 'x86_64-apple-darwin']);
  assert.deepEqual(pkg.os, ['darwin']);
  for (const hook of ['preinstall', 'install', 'postinstall']) assert.equal(pkg.scripts[hook], undefined);
  for (const arch of ['arm64', 'x64']) {
    const sub = require(`../npm/darwin-${arch}/package.json`);
    assert.equal(sub.name, `${pkg.name}-darwin-${arch}`);
    assert.equal(sub.version, pkg.version);
    assert.deepEqual([sub.os, sub.cpu], [['darwin'], [arch]]);
    assert.equal(sub.main, `computer-use.darwin-${arch}.node`);
  }
});

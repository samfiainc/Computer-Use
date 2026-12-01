'use strict';
// Loads the native addon: a local build next to package.json first (development and
// `npm run build`), then the prebuilt per-platform package installed as an optional dependency.
//
// A candidate that exists but cannot be loaded (wrong architecture, a stale build against a
// newer macOS, a truncated download) does not stop the search: the next candidate is tried and
// every failure is reported together if none loads.

const path = require('node:path');

const { platform, arch } = process;
// napi-rs names Windows builds by ABI and Linux builds by libc; macOS has neither suffix.
const isGlibc = platform === 'linux' && Boolean(process.report?.getReport().header.glibcVersionRuntime);
const triple = platform === 'win32'
  ? `${platform}-${arch}-msvc`
  : platform === 'linux'
    ? `linux-${arch}-${isGlibc ? 'gnu' : 'musl'}`
    : `${platform}-${arch}`;
const SUPPORTED = new Set([
  'darwin-arm64',
  'darwin-x64',
  'win32-x64-msvc',
  'linux-arm64-gnu',
  'linux-x64-gnu',
]);

/** Where the addon may be, in order of preference. */
function candidates() {
  return [path.join(__dirname, '..', `computer-use.${triple}.node`), `computer-use-native-${triple}`];
}

function load(list = candidates(), req = require) {
  const attempts = [];
  let broken = false;
  for (const candidate of list) {
    try {
      const addon = req(candidate);
      // Which file was loaded; `require.resolve` of a platform package gives its `.node`.
      let file = candidate;
      try {
        file = req.resolve(candidate);
      } catch {
        // Keep the candidate name.
      }
      Object.defineProperty(addon, '__path', { value: file, enumerable: false, configurable: true });
      return addon;
    } catch (error) {
      // Only "this candidate itself is not installed" is an ordinary miss.
      const missing =
        error && error.code === 'MODULE_NOT_FOUND' && String(error.message).includes(`'${candidate}'`);
      if (!missing) broken = true;
      attempts.push(`  ${candidate}: ${String(error && error.message).split('\n')[0]}`);
    }
  }
  const hint = !SUPPORTED.has(triple)
    ? `Supported builds are ${[...SUPPORTED].join(', ')}; Linux support currently requires glibc.`
    : broken
      ? 'A binary was found but could not be loaded; rebuild it with `npm run build` in the package directory (needs a Rust toolchain) or reinstall the package.'
      : 'Reinstall so the optional dependency for this platform is fetched, or run `npm run build` in the package directory (needs a Rust toolchain).';
  const error = new Error(`computer-use-native: no native binary for ${triple}.\n${attempts.join('\n')}\n${hint}`);
  error.code = 'ERR_COMPUTER_USE_NO_BINARY';
  throw error;
}

module.exports = load();
// For the loader's own tests; not part of the API.
Object.defineProperty(module.exports, '__load', { value: load, enumerable: false, configurable: true });

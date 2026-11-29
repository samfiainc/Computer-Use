'use strict';
// Loads the native addon: a local build next to package.json first (development and
// `npm run build`), then the prebuilt per-platform package installed as an optional dependency.

const path = require('node:path');

const { platform, arch } = process;
const triple = `${platform}-${arch}`;
const SUPPORTED = new Set(['darwin-arm64', 'darwin-x64']);

function load() {
  const attempts = [];
  const candidates = [
    path.join(__dirname, '..', `computer-use.${triple}.node`),
    `computer-use-native-${triple}`,
  ];
  for (const candidate of candidates) {
    try {
      return require(candidate);
    } catch (error) {
      if (error && error.code !== 'MODULE_NOT_FOUND') throw error;
      attempts.push(`  ${candidate}: ${error.message.split('\n')[0]}`);
    }
  }
  const hint = SUPPORTED.has(triple)
    ? 'Reinstall so the optional dependency for this platform is fetched, or run `npm run build` in the package directory (needs a Rust toolchain).'
    : `Prebuilt binaries exist for ${[...SUPPORTED].join(' and ')} only.`;
  const error = new Error(
    `computer-use-native: no native binary for ${triple}.\n${attempts.join('\n')}\n${hint}`,
  );
  error.code = 'ERR_COMPUTER_USE_NO_BINARY';
  throw error;
}

module.exports = load();

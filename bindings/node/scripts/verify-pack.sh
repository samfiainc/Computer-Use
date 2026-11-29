#!/usr/bin/env bash
# Packaging reality check. Publishes nothing and installs nothing outside target/.
#
#   1. builds the release addon (skip with --no-build) and runs the test suite against it;
#   2. packs the platform package the way `napi artifacts` would fill it, and the main package
#      the way `napi pre-publish` would rewrite it (optionalDependencies on every platform
#      package at the same version);
#   3. checks the contents of both tarballs;
#   4. installs the two tarballs, offline, into a throwaway project and runs a smoke test
#      through require() and through import, the cross-language conformance vectors
#      (crates/cu-ffi/conformance/vectors.json) against the installed package, plus a tsc
#      check of the installed typings under `node16` and `bundler` resolution, with every
#      Node.js >= 18.17 it can find.
#
# Usage: scripts/verify-pack.sh [--no-build] [--no-test]
#   NODE_BINARIES=/path/to/node:/other/node   extra Node.js binaries to verify with
#   CARGO_TARGET_DIR                          defaults to <repo>/target/bindings-node
set -euo pipefail

BUILD=1
TEST=1
for arg in "$@"; do
  case "$arg" in
    --no-build) BUILD=0 ;;
    --no-test) TEST=0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

LANE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO="$(cd "$LANE/../.." && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target/bindings-node}"
WORK="$REPO/target/bindings-node/verify-pack"
FIXTURES="$LANE/scripts/verify-pack"
VECTORS="${CU_CONFORMANCE_VECTORS:-$REPO/crates/cu-ffi/conformance/vectors.json}"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) PLATFORM=darwin-arm64 ;;
  Darwin-x86_64) PLATFORM=darwin-x64 ;;
  *) echo "verify-pack needs macOS (found $(uname -s)-$(uname -m))" >&2; exit 2 ;;
esac
ADDON="computer-use.$PLATFORM.node"

step() { printf '\n== %s\n' "$*"; }
fail() { echo "FAILED: $*" >&2; exit 1; }

cd "$LANE"
NAME="$(node -p "require('./package.json').name")"
VERSION="$(node -p "require('./package.json').version")"

if [ "$BUILD" = 1 ]; then
  step "release build"
  npm run --silent build
fi
[ -f "$LANE/$ADDON" ] || fail "$ADDON is missing; run without --no-build"

if [ "$TEST" = 1 ]; then
  step "test suite against the release build"
  CU_NODE_EXPECT_RELEASE=1 npm test --silent >"$REPO/target/bindings-node/verify-pack-test.log" 2>&1 \
    || { tail -60 "$REPO/target/bindings-node/verify-pack-test.log"; fail "npm test"; }
  grep -E '^ℹ (tests|pass|fail|skipped)' "$REPO/target/bindings-node/verify-pack-test.log" | tr '\n' ' '; echo
fi

rm -rf "$WORK"
mkdir -p "$WORK/tarballs" "$WORK/stage"

step "pack $NAME-$PLATFORM (as napi artifacts fills it)"
cp -R "$LANE/npm/$PLATFORM" "$WORK/stage/platform"
cp "$LANE/$ADDON" "$WORK/stage/platform/$ADDON"
(cd "$WORK/stage/platform" && npm pack --silent --pack-destination "$WORK/tarballs" >/dev/null)
PLATFORM_TGZ="$WORK/tarballs/$NAME-$PLATFORM-$VERSION.tgz"
[ -f "$PLATFORM_TGZ" ] || fail "platform tarball not produced"

step "pack $NAME (as napi pre-publish rewrites it)"
# First from the real directory, local addon and all, to prove the `files` whitelist holds...
(cd "$LANE" && npm pack --silent --ignore-scripts --pack-destination "$WORK/stage" >/dev/null)
tar -xzf "$WORK/stage/$NAME-$VERSION.tgz" -C "$WORK/stage"
# ...then again with the optionalDependencies a release adds. The committed manifest must not
# carry them: `npm install` in a checkout would ask the registry for packages that are built
# from this very checkout.
node - "$WORK/stage/package/package.json" "$LANE" <<'JS'
const fs = require('node:fs');
const path = require('node:path');
const [file, lane] = process.argv.slice(2);
const pkg = JSON.parse(fs.readFileSync(file, 'utf8'));
if (pkg.optionalDependencies) throw new Error('the committed package.json must not declare optionalDependencies');
pkg.optionalDependencies = {};
for (const dir of fs.readdirSync(path.join(lane, 'npm')).sort()) {
  const sub = JSON.parse(fs.readFileSync(path.join(lane, 'npm', dir, 'package.json'), 'utf8'));
  if (sub.version !== pkg.version) throw new Error(`${sub.name} is ${sub.version}, expected ${pkg.version}`);
  pkg.optionalDependencies[sub.name] = sub.version;
}
fs.writeFileSync(file, `${JSON.stringify(pkg, null, 2)}\n`);
JS
(cd "$WORK/stage/package" && npm pack --silent --ignore-scripts --pack-destination "$WORK/tarballs" >/dev/null)
MAIN_TGZ="$WORK/tarballs/$NAME-$VERSION.tgz"
[ -f "$MAIN_TGZ" ] || fail "main tarball not produced"

step "tarball contents"
tar -tzf "$MAIN_TGZ" | sort >"$WORK/main.files"
tar -tzf "$PLATFORM_TGZ" | sort >"$WORK/platform.files"
sed 's/^/  main      /' "$WORK/main.files"
sed 's/^/  platform  /' "$WORK/platform.files"
node - "$WORK" "$LANE" "$ADDON" <<'JS'
const fs = require('node:fs');
const path = require('node:path');
const [work, lane, addon] = process.argv.slice(2);
const list = (name) => fs.readFileSync(path.join(work, name), 'utf8').trim().split('\n');
const expectMain = ['package/README.md', 'package/package.json', ...fs.readdirSync(path.join(lane, 'lib')).map((f) => `package/lib/${f}`)].sort();
const main = list('main.files');
const extra = main.filter((f) => !expectMain.includes(f));
const missing = expectMain.filter((f) => !main.includes(f));
if (extra.length || missing.length) throw new Error(`main tarball: unexpected ${JSON.stringify(extra)}, missing ${JSON.stringify(missing)}`);
for (const needed of ['index.cjs', 'index.mjs', 'index.d.ts', 'adapters.cjs', 'adapters.mjs', 'adapters.d.ts', 'native.cjs', 'native.d.ts', 'errors.cjs', 'fit.cjs', 'abort.cjs']) {
  if (!main.includes(`package/lib/${needed}`)) throw new Error(`main tarball lacks lib/${needed}`);
}
if (main.some((f) => f.endsWith('.node'))) throw new Error('main tarball contains a native binary');
const platform = list('platform.files');
const expectPlatform = ['package/README.md', `package/${addon}`, 'package/package.json'].sort();
if (JSON.stringify(platform) !== JSON.stringify(expectPlatform)) throw new Error(`platform tarball: ${JSON.stringify(platform)}`);
console.log(`  ok: ${main.length} files in the main package, the addon only in the platform package`);
JS

# Every Node.js >= 18.17 on this machine: PATH, Homebrew kegs, nvm, fnm, volta, plus NODE_BINARIES.
find_nodes() {
  {
    which -a node 2>/dev/null || true
    ls -d /opt/homebrew/opt/node@*/bin/node /usr/local/opt/node@*/bin/node 2>/dev/null || true
    ls -d "$HOME"/.nvm/versions/node/*/bin/node 2>/dev/null || true
    ls -d "$HOME"/.local/share/fnm/node-versions/*/installation/bin/node 2>/dev/null || true
    ls -d "$HOME/Library/Application Support/fnm/node-versions"/*/installation/bin/node 2>/dev/null || true
    ls -d "$HOME"/.volta/tools/image/node/*/bin/node 2>/dev/null || true
    printf '%s\n' "${NODE_BINARIES:-}" | tr ':' '\n'
  } | while IFS= read -r candidate; do
    [ -n "$candidate" ] && [ -x "$candidate" ] || continue
    real="$(cd "$(dirname "$candidate")" && pwd -P)/$(basename "$candidate")"
    # Resolve the last symlink so one installation is not verified twice.
    real="$(node -p 'require("node:fs").realpathSync(process.argv[1])' "$real")"
    echo "$real"
  done | sort -u
}

VERIFIED=0
while IFS= read -r NODE; do
  NODE_VERSION="$("$NODE" -p 'process.versions.node')"
  if ! "$NODE" -e 'const [a, b] = process.versions.node.split(".").map(Number); process.exit(a > 18 || (a === 18 && b >= 17) ? 0 : 1)'; then
    echo "skipping $NODE ($NODE_VERSION): older than 18.17"
    continue
  fi
  step "install and smoke test with Node.js $NODE_VERSION ($NODE)"
  PROJECT="$WORK/project-$NODE_VERSION"
  mkdir -p "$PROJECT"
  cat >"$PROJECT/package.json" <<JSON
{ "name": "verify-pack-consumer", "version": "0.0.0", "private": true }
JSON
  NODE_BIN_DIR="$(dirname "$NODE")"
  # Offline: the two tarballs are everything a consumer needs at run time. The platform
  # package for the other architecture is an optional dependency that is simply absent.
  (cd "$PROJECT" && PATH="$NODE_BIN_DIR:$PATH" npm install --silent --offline --no-audit --no-fund --ignore-scripts \
    "$MAIN_TGZ" "$PLATFORM_TGZ") || fail "npm install of the tarballs (Node.js $NODE_VERSION)"
  [ ! -e "$PROJECT/node_modules/$NAME/$ADDON" ] || fail "the main package carries a local addon"
  [ -f "$PROJECT/node_modules/$NAME-$PLATFORM/$ADDON" ] || fail "the platform package was not installed"
  DEPS="$(cd "$PROJECT" && "$NODE" -p "Object.keys(require('$NAME/package.json').dependencies || {}).length")"
  [ "$DEPS" = 0 ] || fail "the main package has runtime dependencies"
  cp "$FIXTURES/smoke.cjs" "$FIXTURES/smoke.mjs" "$PROJECT/"
  (cd "$PROJECT" && "$NODE" smoke.cjs) || fail "smoke.cjs (Node.js $NODE_VERSION)"
  (cd "$PROJECT" && "$NODE" smoke.mjs) || fail "smoke.mjs (Node.js $NODE_VERSION)"

  # The conformance vectors, replayed by the suite's own runner against the installed package
  # (the runner imports "computer-use-native", which from here is node_modules).
  [ -f "$VECTORS" ] || fail "conformance vectors not found at $VECTORS"
  cp "$LANE/test/conformance.test.mjs" "$PROJECT/conformance.test.mjs"
  (cd "$PROJECT" && CU_CONFORMANCE_VECTORS="$VECTORS" CU_CONFORMANCE_EXPECT_PACKAGE="$PROJECT/node_modules/$NAME" \
    "$NODE" --test conformance.test.mjs >"$PROJECT/conformance.log" 2>&1) \
    || { tail -40 "$PROJECT/conformance.log"; fail "conformance vectors (Node.js $NODE_VERSION)"; }
  grep -E 'steps replayed' "$PROJECT/conformance.log" | sed 's/^ℹ /conformance ok: /'

  # Typings as a consumer sees them: ESM and CommonJS importers, node16 and bundler resolution.
  cp "$FIXTURES/consumer.ts" "$PROJECT/consumer.mts"
  cp "$FIXTURES/consumer.ts" "$PROJECT/consumer.cts"
  cp "$FIXTURES/consumer.ts" "$PROJECT/consumer.ts"
  for mode in node16 bundler; do
    if [ "$mode" = node16 ]; then
      MODULE=node16; INCLUDE='"consumer.mts", "consumer.cts"'
    else
      MODULE=esnext; INCLUDE='"consumer.ts"'
    fi
    cat >"$PROJECT/tsconfig.$mode.json" <<JSON
{
  "compilerOptions": {
    "target": "ES2022", "module": "$MODULE", "moduleResolution": "$mode", "strict": true, "noEmit": true,
    "skipLibCheck": false, "esModuleInterop": true, "lib": ["ES2022", "ESNext.Disposable"],
    "types": ["node"], "typeRoots": ["$LANE/node_modules/@types"]
  },
  "include": [$INCLUDE]
}
JSON
    (cd "$PROJECT" && "$NODE" "$LANE/node_modules/typescript/bin/tsc" -p "tsconfig.$mode.json") \
      || fail "tsc with moduleResolution $mode (Node.js $NODE_VERSION)"
    echo "tsc ok (moduleResolution $mode)"
  done
  # The typings that were checked are the installed ones.
  (cd "$PROJECT" && "$NODE" "$LANE/node_modules/typescript/bin/tsc" -p tsconfig.node16.json --listFiles \
    | grep -q "$PROJECT/node_modules/$NAME/lib/index.d.ts") || fail "tsc did not read the installed typings"
  VERIFIED=$((VERIFIED + 1))
done < <(find_nodes)

[ "$VERIFIED" -gt 0 ] || fail "no Node.js >= 18.17 found"
step "verified with $VERIFIED Node.js installation(s); tarballs are in $WORK/tarballs"

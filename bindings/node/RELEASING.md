# Releasing `computer-use-native`

Nothing has been published yet. This is the manual procedure, followed by what an automated
pipeline would need. Four npm packages make up a release, always at the same version:

| Package | Contents | Source |
| --- | --- | --- |
| `computer-use-native` | `lib/` (JavaScript, typings) and the README | `bindings/node/` |
| `computer-use-native-darwin-arm64` | `computer-use.darwin-arm64.node` | `bindings/node/npm/darwin-arm64/` |
| `computer-use-native-darwin-x64` | `computer-use.darwin-x64.node` | `bindings/node/npm/darwin-x64/` |
| `computer-use-native-win32-x64-msvc` | `computer-use.win32-x64-msvc.node` | `bindings/node/npm/win32-x64-msvc/` |

The main package has no runtime dependencies. It finds the addon through
`optionalDependencies` on the platform packages; npm installs only the one whose `os` /
`cpu` match. `lib/native.cjs` prefers a locally built addon next to `package.json` (which only
exists in a checkout) and otherwise loads the platform package.

## Before the first release

- **Add a licence file.** `package.json` says MIT, but neither this directory nor the
  repository root has a `LICENSE`. npm packs `LICENSE` automatically when it sits next to
  `package.json`; the platform packages need it listed in `files` (or copied in) as well.
- The README links to files elsewhere in the repository with relative paths
  (`../../crates/...`). They work on GitHub; check how they render on npmjs.com and switch to
  absolute URLs if they do not.
- Own the three package names on npm (or move everything under a scope, which means renaming
  in `package.json` (`name`, `napi.packageName`), both `npm/*/package.json`, `lib/native.cjs`
  and the tests that mention the names).
- The addon is built with `debug = "line-tables-only"` so that panic messages and crash
  reports have file and line. It is about 5 MB per architecture; `strip -x` shrinks it at the
  cost of those line numbers. Decide before publishing, not after.
- Those line tables, and every panic message, contain absolute source paths of the machine
  that built the binary (the checkout and `~/.cargo/registry`). Build release binaries with
  `RUSTFLAGS="--remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$(git rev-parse --show-toplevel)=/src"`
  (CI runners make this mostly moot, a laptop does not). The dylib's install name is an
  absolute path of the build output as well, and rustc's own `-install_name` wins over one
  passed from `build.rs`, so step 2 rewrites it after the build.

- The addon links `cu-bridge` (`crates/cu-ffi/bridge`), the layer shared with the C and Python
  bindings. A release of this package and a release of those must be cut from the same
  commit, or at least from commits with the same `cu_bridge::BRIDGE_VERSION`: the conformance
  vectors are what says the surfaces agree, and `test/conformance.test.mjs` refuses a vector
  file whose version it does not know.

## 1. Bump the version

The same version string goes in five places:

- `bindings/node/package.json` (`version`)
- `bindings/node/npm/darwin-arm64/package.json`
- `bindings/node/npm/darwin-x64/package.json`
- `bindings/node/npm/win32-x64-msvc/package.json`
- `bindings/node/Cargo.toml` (`version`; not published anywhere, kept in step for crash reports)

`npx napi version` copies the root version into the `npm/*` manifests. Then refresh the lock
file with `npm install --package-lock-only`. `test/entry.test.cjs` fails if the three manifests
disagree, and `scripts/verify-pack.sh` refuses to pack if they do.

## 2. Build both architectures

(The Windows binary, `computer-use.win32-x64-msvc.node`, is built the same way with
`npm run build` on a Windows x64 machine with the MSVC toolchain, as the `node binding
(windows-latest)` CI job does.)

On a Mac with Xcode's command-line tools and a Rust toolchain that has both targets
(`rustup target add aarch64-apple-darwin x86_64-apple-darwin`):

```sh
cd bindings/node
npm ci
export CARGO_TARGET_DIR="$PWD/../../target/bindings-node"
npm run build -- --target aarch64-apple-darwin    # computer-use.darwin-arm64.node
npm run build -- --target x86_64-apple-darwin     # computer-use.darwin-x64.node
```

Both commands regenerate `lib/native.d.ts`; it must come out unchanged (`git diff --exit-code
lib/native.d.ts`), otherwise the committed typings are stale.

Replace the install name, which is the absolute build path, and confirm the (ad-hoc) signature
survived and no local path is left:

```sh
for f in computer-use.darwin-*.node; do
  install_name_tool -id "$f" "$f" && codesign --verify "$f"
done
strings computer-use.darwin-*.node | grep -c "$HOME"    # 0 when built with the remap flags above
```

Check each binary:

```sh
file computer-use.darwin-*.node                    # Mach-O 64-bit dynamically linked shared library arm64 / x86_64
otool -L computer-use.darwin-arm64.node            # its own file name, then system frameworks and /usr/lib only
otool -l computer-use.darwin-arm64.node | grep -A4 LC_BUILD_VERSION   # minos: the minimum macOS
```

The minimum macOS version comes from `MACOSX_DEPLOYMENT_TARGET` at build time; unset, the Rust
default applies (11.0 for arm64 today), which is lower than what the capture backend's
ScreenCaptureKit needs (12.3). Set it explicitly to the real floor and state it in the README.

The release profile sets `panic = "unwind"` on purpose (see `Cargo.toml`). Do not "align" it
with the root workspace's `panic = "abort"`: the test suite (`test/panic.test.mjs`) fails if a
Rust panic can kill the host process.

## 3. Test what was built

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
npm run typecheck
scripts/verify-pack.sh --no-build
```

`verify-pack.sh` runs the whole test suite against the release addon, packs the main package
and the host architecture's platform package exactly as steps 4 and 5 produce them, inspects
the tarballs, installs them offline into a scratch project under `target/` and checks the
installed package through `require`, through `import`, through the cross-language conformance
vectors (`crates/cu-ffi/conformance/vectors.json`, replayed by `test/conformance.test.mjs`
from inside the scratch project; `CU_CONFORMANCE_VECTORS` selects another copy) and through
`tsc` (`node16` and `bundler` resolution), with every Node.js >= 18.17 found on the machine
(add more with `NODE_BINARIES=/path/a/node:/path/b/node`). It only covers the architecture it runs on: run it
on an Intel Mac too, or on Apple silicon with an x64 Node.js under Rosetta
(`NODE_BINARIES=/path/to/x64/node`, after building the x64 target), before trusting the x64
package. The tests use the mock backend only. Nothing in this procedure drives the real
machine; do a short manual check of `Computer.system()` separately.

## 4. Put the binaries into the platform packages

```sh
mkdir -p artifacts && cp computer-use.darwin-*.node artifacts/
npx napi artifacts --output-dir artifacts --npm-dir npm
ls npm/darwin-arm64 npm/darwin-x64                 # each now holds its .node next to package.json
```

`napi artifacts` copies `computer-use.<platform>.node` into `npm/<platform>/`. The copies are
ignored by git (`*.node`), as is `artifacts/`.

## 5. Publish: platform packages first, the main package last

A main package that is installable before its platform packages exist resolves to a package
without a binary, and npm caches that resolution. So:

```sh
(cd npm/darwin-arm64 && npm publish --access public)
(cd npm/darwin-x64   && npm publish --access public)
npm publish --access public                        # in bindings/node
```

The last command runs the `prepublishOnly` script, `napi prepublish -t npm --no-gh-release`,
which does three things:

1. checks that every target listed in `napi.targets` has its `npm/<platform>` package with the
   binary in place;
2. writes `optionalDependencies` for both platform packages, pinned to the release version,
   into `package.json` (this is why the committed manifest has none: with them, `npm install`
   in a checkout would ask the registry for packages that are built from that checkout);
3. publishes the platform packages itself.

Because of (3) the two explicit platform publishes above are optional: `napi prepublish` does
them in the right order. Pick one way and stick to it. If the platform packages were published
by hand, run the final step as
`npx napi prepublish -t npm --no-gh-release --skip-optional-publish && npm publish --access public --ignore-scripts`
so nothing is published twice. To rehearse, `npx napi prepublish -t npm --no-gh-release --dry-run`
validates without writing, and `npm publish --dry-run` shows the tarball.

Afterwards `package.json` carries the `optionalDependencies` that step (2) wrote. Do not commit
them: `git checkout package.json`.

Then, from an empty directory on each architecture:

```sh
npm init -y && npm install computer-use-native
node -e "const { Computer } = require('computer-use-native'); console.log(Computer.mock().kind)"
```

## What CI would need

No workflow exists for this package. One would need:

- **Runners.** `macos-14` or later (Apple silicon) builds and tests arm64 natively. For x64
  either a second, Intel runner (`macos-13`) that builds and tests natively, or cross-compiling
  on the arm64 runner (`rustup target add x86_64-apple-darwin`; the Xcode toolchain links both)
  and running the tests under Rosetta with an x64 Node.js. Cross-compiled but untested is not
  enough: the binary has to be loaded once.
- **Toolchains.** Stable Rust (at least the `rust-version` in `Cargo.toml`) with both Apple
  targets; Node.js 18.17 (the `engines` floor), the current LTS and the current release as a
  test matrix; `npm ci` in `bindings/node` for `@napi-rs/cli` and TypeScript.
- **Jobs.** Per architecture: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`, `npm run build -- --target <triple>`, `npm run typecheck`,
  `scripts/verify-pack.sh --no-build`, then upload `computer-use.<platform>.node` as an
  artifact. The suite needs no Screen Recording or Accessibility permission and no window
  server: it never touches the machine. It does need Unix sockets in the temp directory (the
  daemon and subscription tests host a daemon over a mock), `ps` (thread counts in the leak
  tests) and the ability to spawn `node` (process-lifetime tests). Trigger the job on changes
  under `crates/` too, not only `bindings/node/`: the conformance vectors and `cu-bridge`
  live there.
- **Publish job** (on a version tag, after both build jobs): download the two artifacts into
  `artifacts/`, `npx napi artifacts`, publish as in step 5.
- **Credentials.** Prefer npm trusted publishing (OIDC): the job needs `id-token: write`, each
  of the three packages needs the repository and workflow registered as a trusted publisher on
  npmjs.com, and provenance attestations are then attached automatically. With a token
  instead: a granular automation token limited to the three packages in `NODE_AUTH_TOKEN`,
  plus `npm publish --provenance` (which still needs `id-token: write`). Provenance requires
  the `repository` field of each manifest to match the repository the workflow runs in; all
  three already point at it with `directory: bindings/node`.
- **Guards.** Fail the publish job when the tag and the four version strings disagree, or when
  `lib/native.d.ts` differs after the build.

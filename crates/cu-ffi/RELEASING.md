# Releasing the C library

Nothing here is automated yet and nothing is published by any script in this directory. A
release of the C library is a tarball per platform holding what `scripts/install.sh` lays out
under a prefix.

## What a release contains

```
lib/libcu_ffi.dylib            install name @rpath/libcu_ffi.dylib, built with panic=unwind
lib/libcu_ffi.a
include/computer_use.h         generated; must match the library exactly
include/module.modulemap       `import ComputerUse` for Swift
lib/pkgconfig/computer_use.pc
lib/cmake/ComputerUse/{ComputerUseConfig.cmake,ComputerUseVersion.txt,ComputerUseStaticLibs.txt}
```

## Manual steps

1. **Clean checkout of the release commit.** The build reads sibling crates from the working
   tree; uncommitted edits would end up in the library.
2. **Version.** The library version is the workspace version (`[workspace.package] version` in
   the root `Cargo.toml`, which this crate inherits); `bridge/Cargo.toml` (`cu-bridge`) carries
   its own `version` and must be set to the same value. `cu_version()` reports it.
3. **ABI and vocabulary versions.**
   - `CU_ABI_VERSION` (`src/computer.rs`) changes only when an existing function, struct
     layout or constant changes incompatibly. Additions keep it. It is 1.
   - `BRIDGE_VERSION` (`bridge/src/lib.rs`, `cu_bridge_version()`) changes when an existing
     JSON option or result of the settle / wait / step / observer / annotate / diff functions
     changes meaning. It is also the `version` of `conformance/vectors.json`, and the Python
     and Node packages built from the same commit must report the same number.
4. **Header.** `scripts/generate-header.sh`, then `git diff --exit-code include/`. Review the
   diff of `include/computer_use.h` against the previous release tag: only additions unless
   `CU_ABI_VERSION` was bumped. Known exception: the flag arguments of `cu_mock_events_json`,
   `cu_mock_set_trusted`, `cu_perform_batch` and `cu_observation_text` went from `bool` to
   `uint8_t` without a bump — the two are passed identically by value on every supported
   target and C callers compile unchanged; only Go/Swift sources passing `false` need `0`.
5. **Tests** (mock backend only; nothing touches the machine):

   ```sh
   export CARGO_TARGET_DIR=$PWD/target/cu-ffi
   cargo fmt -p cu-ffi -p cu-bridge --check
   cargo clippy -p cu-ffi -p cu-bridge --all-targets -- -D warnings
   cargo test -p cu-bridge                   # unit tests + the Rust reference for the vectors
   cargo test -p cu-ffi                      # ABI tests, header drift, C/C++/Swift/Go/CMake examples,
                                             # the vectors through the C ABI, 10k-round memory bound
   cargo test -p cu-ffi --no-default-features   # the mock/daemon-only library
   ```

6. **Conformance.** `cargo test -p cu-bridge --test conformance` and
   `cargo test -p cu-ffi --test conformance` must pass on the unchanged
   `conformance/vectors.json`, and so must the Python and Node runners from the same commit
   (`bindings/python/tests/test_conformance.py`, `bindings/node/test/conformance.test.mjs`).
   If the vectors had to be re-recorded, read the diff: a changed expectation is a behaviour
   change in every binding.
7. **Install check.** `scripts/verify-install.sh` builds the release library with unwinding,
   installs it under `<target>/cu-ffi-install`, and builds `examples/c/example.c` and
   `examples/c/selftest.c` against the installed files only — via the pkg-config file and the
   CMake package, dynamically and statically — then runs them. `selftest` fails unless a
   deliberate panic comes back as `CU_ERR_PANIC` and the library keeps working.
8. **Per architecture.** Repeat 5–7 for `aarch64-apple-darwin` and `x86_64-apple-darwin`
   (`CARGO_FLAGS="--target x86_64-apple-darwin"`; the artifacts are then under
   `target/<triple>/release`, which `install.sh` does not look in yet — see below). To ship one
   universal library, `lipo -create` the two dylibs and the two archives.
9. **Sign and package.** `codesign --sign "Developer ID Application: …" --options runtime
   lib/libcu_ffi.dylib` (the host app's signature covers a static link), notarize if the
   tarball is distributed outside a signed app, `tar` the prefix, record `shasum -a 256`.
10. **Tag** the commit and attach the tarballs to the release by hand.

## Panic strategy — do not skip

The workspace `[profile.release]` sets `panic = "abort"`. A library loaded into somebody
else's process must not abort it, so `install.sh` overrides that with
`CARGO_PROFILE_RELEASE_PANIC=unwind` for its own build. Any other build recipe for a
distributed library must do the same; `cu_panic_aborts()` must return 0 in what ships
(`selftest` prints the strategy). `CU_FFI_PANIC=abort` exists for embedders who knowingly
prefer a crash.

## What CI would need (no workflow is checked in from this lane)

- **Runners:** macOS arm64 and macOS x86_64 (or one arm64 runner with the
  `x86_64-apple-darwin` target and Rosetta to run the x86_64 tests). The `system` feature
  links ScreenCaptureKit, Vision and AppKit, so the full library builds only on macOS 12.3+
  SDKs. A Linux runner can build and test `--no-default-features` (mock + daemon client),
  which keeps the non-macOS path compiling.
- **Toolchain:** the workspace MSRV (`rust-version` in the root manifest; sibling crates
  currently need 1.88), `rustfmt`, `clippy`; a C11 and a C++17 compiler; `cmake` ≥ 3.16.
  `swiftc` and `go` are optional — the example tests skip when they are missing, so install
  them on at least one runner. `pkg-config` is optional (`verify-install.sh` reads the `.pc`
  file directly without it).
- **Jobs:** steps 5–7 above on every pull request; header drift (`cargo test -p cu-ffi --test
  header`) and the three conformance runners as required checks; on a tag, steps 8–9 and
  upload of the tarballs.
- **No machine access needed:** every test runs on the mock backend or an in-process mock
  daemon. CI must not set `CU_LIVE_TESTS`.
- **Secrets, for the tag job only:** a Developer ID certificate and notarization credentials.

## Known gaps

- `install.sh` reads `<target>/release`, so a cross-compiled build (`--target …`) needs its
  artifacts copied by hand or the script extended.
- No Windows or Linux shared library is produced or tested here; the daemon client and the
  event functions are Unix-only and return `CU_ERR_UNSUPPORTED` elsewhere.
- The repository has no `LICENSE` file yet; add one before shipping a tarball.

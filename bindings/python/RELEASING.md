# Releasing the Python package

Manual steps for publishing `computer-use` to PyPI, and what a CI job would need to do the
same. Nothing here is automated yet; no workflow files exist for this package.

All commands run from `bindings/python`. Use a build directory of your own:

```sh
export CARGO_TARGET_DIR="$(git rev-parse --show-toplevel)/target/bindings-python"
```

## What gets published

| Artifact | Tag | Covers |
| --- | --- | --- |
| wheel | `cp311-abi3-macosx_12_0_arm64` | CPython 3.11+ on Apple silicon |
| wheel | `cp311-abi3-macosx_12_0_x86_64` | CPython 3.11+ on Intel |
| (or one wheel) | `cp311-abi3-macosx_12_0_universal2` | both, in a file twice the size |
| sdist | `computer_use-X.Y.Z.tar.gz` | everything else that has Rust 1.88+ |

One abi3 wheel per architecture serves every CPython from 3.11 on, so there is no
per-interpreter build matrix; the matrix that matters is the *test* matrix (below).

The macOS floor is 12.3: the extension links ScreenCaptureKit unconditionally. pip can only
express whole major versions from macOS 11 on, so the wheels are tagged `macosx_12_0`
(`[tool.maturin.target.*] macos-deployment-target` in `pyproject.toml`) and
`computer_use/__init__.py` turns the loader failure on 12.0 - 12.2 into a readable
`ImportError`. Do not lower the deployment target without making that link weak first.

The sdist is self-contained: maturin copies every path dependency (`crates/cu-*`,
`crates/computer-use`, and `crates/cu-ffi/bridge`, the `cu-bridge` crate shared with the C and
Node bindings, which lives inside the `cu-ffi` directory without `cu-ffi` itself being
shipped) and the root workspace `Cargo.toml` they inherit from into the tarball,
next to `bindings/python/Cargo.lock`. It is assembled from the **working tree**, not from git,
so build releases from a clean checkout of the release commit (`git status --short` empty).

## 1. Bump the version

The version lives in one place, `[package] version` in `bindings/python/Cargo.toml`:

- `pyproject.toml` declares `dynamic = ["version"]`, so maturin reads it from there;
- `computer_use.__version__` is `env!("CARGO_PKG_VERSION")`;
- `bindings/python/Cargo.lock` records it for the `computer-use-python` package: run any
  cargo build afterwards and commit the updated lock file.

`tests/test_packaging.py` fails if `__version__` and the installed metadata disagree. Use PEP 440 compatible versions
(`0.2.0`, `0.2.0-rc1` becomes `0.2.0rc1`). The toolkit crates under `crates/` have their own
versions in their own manifests; this package tracks them only through path dependencies.

Before tagging, check that nothing published was renamed or removed: the Python API is
additive-only (`python/computer_use/_native.pyi` and `aio.pyi` are the reference, and
`tests/test_mock_controls.py` pins the recorded-event shape byte for byte). The option names
and report shapes of settle / wait / step / observer / annotate / diff are shared with the C
and Node bindings through `cu-bridge`; `computer_use.BRIDGE_VERSION` is their version and
`tests/test_conformance.py` replays the cross-language vectors
(`crates/cu-ffi/conformance/vectors.json`) through the public API. A release must pass them:
a failure there means the bindings have drifted apart.

## 2. Build

```sh
python3 -m venv .venv-build && .venv-build/bin/pip install 'maturin>=1.9.4,<2' twine
rm -rf dist

# Apple silicon (native on an arm64 Mac)
.venv-build/bin/maturin build --release -o dist

# Intel: needs the Rust target once (`rustup target add x86_64-apple-darwin`)
.venv-build/bin/maturin build --release -o dist --target x86_64-apple-darwin

# or, instead of the two above, a single fat wheel (needs both Rust targets)
.venv-build/bin/maturin build --release -o dist --target universal2-apple-darwin

.venv-build/bin/maturin sdist -o dist
.venv-build/bin/twine check dist/*
```

`[profile.release]` in `Cargo.toml` (LTO, one codegen unit, `panic = "unwind"`) applies to all
of them. `panic = "unwind"` is load-bearing: with `abort`, a Rust panic would kill the user's
interpreter. `tests/test_panics.py` proves the built artifact unwinds, which is one reason the
suite must run against the installed wheel and not only a development build.

The x86_64 wheel can be built on Apple silicon but only tested there under Rosetta with an
x86_64 CPython; prefer testing it on an Intel machine or runner.

## 3. Verify the artifacts

```sh
scripts/verify-artifacts.sh
```

The script (re-runnable; everything goes to `$CARGO_TARGET_DIR/verify`, wiped on each run):

1. builds the wheel and the sdist with the build venv (`.venv-build`, created if missing);
2. inspects the wheel: tag `cp311-abi3-macosx_*`, `py.typed`, `_native.pyi`, `aio.py`,
   `aio.pyi` and `_results.py` present, one extension module, no stray files, `otool -L`
   shows no libpython and only system libraries, and the platform tag equals the Mach-O
   minimum OS version;
3. inspects the sdist: `pyproject.toml`, `Cargo.lock`, the Python sources, and the manifest
   and sources of every path dependency, at the path `cargo metadata` resolves it to; no
   build products;
4. runs `twine check` on both;
5. for **every CPython >= 3.11 found on the machine** (Homebrew, python.org framework, pyenv,
   uv, mise, asdf, conda; override with `PYTHONS="/path/python3.12 ..."`): creates a fresh
   venv, installs the wheel, copies `tests/` to a scratch directory and runs the whole suite
   from there, after asserting that `computer_use` was imported from the venv and not from
   the source tree; then does the same in a second fresh venv with `pip install <sdist>`,
   which compiles the extension from the tarball alone in pip's isolated build environment
   (crates.io and PyPI are the only network access). The copied tests are outside the
   repository, so the script points `CU_CONFORMANCE_VECTORS` at
   `crates/cu-ffi/conformance/vectors.json` and fails unless every conformance case passed
   against the installed artifact (run by hand without that variable, outside a checkout,
   `tests/test_conformance.py` skips with a message saying so);
6. prints an interpreter x artifact table of passed / failed / skipped counts and exits
   non-zero on any failure.

`SKIP_SDIST=1` skips the second compile. numpy and Pillow are installed only as binary wheels;
on a CPython too new to have them, the tests that need them skip and the table shows it.

The suite drives `Computer.mock()` and `MockDaemon` only: it sends no input, needs no
permissions and is safe to run anywhere. `tests/test_cancel.py` starts child interpreters and
sends them SIGINT (to check Ctrl-C handling), and `tests/test_subscription.py` /
`tests/test_aio.py` open Unix sockets in the temp directory; a sandbox must allow both. There is no automated test of the real backend from
Python; before a release, on a Mac you can touch, run by hand at least:

```sh
python -c "import computer_use as cu; c = cu.Computer(); print(c.permissions(), c.size(), c.screenshot().size, len(c.observe()))"
```

Also run the Rust-side checks:

```sh
export PYO3_PYTHON="$PWD/.venv-build/bin/python"
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cargo +1.88.0 check --locked        # the MSRV declared in Cargo.toml
```

## 4. Publish

```sh
.venv-build/bin/twine upload --repository testpypi dist/*    # rehearse first
python3 -m venv /tmp/try && /tmp/try/bin/pip install -i https://test.pypi.org/simple/ \
    --extra-index-url https://pypi.org/simple computer-use==X.Y.Z
.venv-build/bin/twine upload dist/*
git tag python-vX.Y.Z && git push origin python-vX.Y.Z
```

Files on PyPI are immutable: a bad upload can only be yanked and replaced by a new version.

Open items to settle before the first upload:

- The repository has no `LICENSE` file, so neither artifact carries the licence text that
  `MIT OR Apache-2.0` requires to accompany copies. Add `LICENSE-MIT` / `LICENSE-APACHE` at
  the repository root and list them under `[project] license-files` in `pyproject.toml`
  (maturin then puts them in both artifacts).
- Confirm the PyPI project name `computer-use` is available or owned.
- The wheel embeds a CycloneDX SBOM (`*.dist-info/sboms/`), generated by maturin from
  `Cargo.lock`. Keep it unless there is a reason not to publish the dependency list.

## What CI would need

No workflow exists for this package (the workflows directory belongs to another owner). A
job that reproduces the steps above needs:

**Runners.** `macos-14` or later (arm64) for the arm64 wheel and the sdist, and an Intel
runner (`macos-13`) for the x86_64 wheel, so that each wheel is tested on the architecture it
targets. A universal2 wheel built on one arm64 runner is possible but leaves the x86_64 half
untested. Linux and Windows runners are useful only to check that the sdist still compiles
there (every backend call then raises `UnsupportedError`); no wheels are published for them.

**Toolchains.** Rust stable (and 1.88.0 for the MSRV check) with the `x86_64-apple-darwin`
target where cross-building; Xcode command line tools (the macOS SDK provides the frameworks
the extension links); CPython 3.11, 3.12, 3.13 and 3.14 via `actions/setup-python`, with the
newest pre-release added as allowed-to-fail. maturin and twine from PyPI
(`PyO3/maturin-action` wraps the build; `pip install maturin` is equivalent).

**Jobs.**

1. *Build*: per architecture, `maturin build --release`, plus `maturin sdist` once; upload
   the files as workflow artifacts.
2. *Test*: per architecture and CPython version, download the artifacts and run
   `PYTHONS="$(which python)" scripts/verify-artifacts.sh`-equivalent steps: install into a
   fresh venv, run pytest from outside the source tree. The script already does build +
   inspect + test in one go and can simply be called with `PYTHONS` listing the
   `setup-python` interpreters.
3. *Lint*: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
   with `PYO3_PYTHON` set, and the MSRV check.
4. *Publish*: only on a `python-v*` tag, after 1-3 pass, from the artifacts built in job 1
   (never rebuilt at publish time).

**Secrets and publishing.** Prefer PyPI Trusted Publishing (OIDC) over an API token: register
the repository, workflow file name and an environment (for example `pypi`) as a trusted
publisher in the PyPI project settings, give the publish job `permissions: id-token: write`
and that environment, and use `pypa/gh-action-pypi-publish`; no secret is stored. Protect the
environment with required reviewers so a tag alone cannot publish. If a token must be used
instead, scope it to this one project and store it as an environment secret, not a
repository secret. The same setup against TestPyPI gives a rehearsal target.

**Caching.** Cache `~/.cargo/registry`, `~/.cargo/git` and the target directory keyed on
`bindings/python/Cargo.lock`; a cold release build with fat LTO takes a few minutes per
architecture.

The test jobs need no macOS permissions (Screen Recording, Accessibility) because nothing
outside the mock is exercised; hosted runners could not grant them anyway.

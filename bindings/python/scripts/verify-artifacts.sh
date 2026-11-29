#!/usr/bin/env bash
# Build the wheel and the sdist, inspect them, and run the full test suite against each
# INSTALLED artifact under every CPython >= 3.11 found on this machine.
#
#   scripts/verify-artifacts.sh                 # everything
#   SKIP_SDIST=1 scripts/verify-artifacts.sh    # wheel only (no second compile)
#   PYTHONS="/path/a/python3.12 /path/b/python3.13" scripts/verify-artifacts.sh
#
# Re-runnable: all output goes to $OUT (default <repo>/target/bindings-python/verify), which is
# wiped at the start. Installs nothing outside $OUT and the lane's build venv, publishes
# nothing, and never touches the real machine: the suite only drives Computer.mock().
# Exit status is non-zero if any check or any test run fails.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"          # bindings/python
REPO="$(cd "$HERE/../.." && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target/bindings-python}"
OUT="${OUT:-$CARGO_TARGET_DIR/verify}"
BUILD_VENV="${BUILD_VENV:-$HERE/.venv-build}"
TEST_DEPS="${TEST_DEPS:-pytest numpy pillow}"
MIN_MINOR=11

say()  { printf '\n==> %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; FAILED=1; }
FAILED=0

# ----- interpreters ---------------------------------------------------------------------------

py_info() {  # prints "<major.minor.micro> <realpath>" for a usable CPython >= 3.11, else nothing
    "$1" - <<'PY' 2>/dev/null || true
import os, platform, sys
if platform.python_implementation() == "CPython" and sys.version_info >= (3, 11):
    print(platform.python_version(), os.path.realpath(sys.executable))
PY
}

discover() {
    local dirs=(/opt/homebrew/bin /usr/local/bin /usr/bin "$HOME/.local/bin"
                /Library/Frameworks/Python.framework/Versions/*/bin
                /opt/homebrew/opt/python@3*/bin /usr/local/opt/python@3*/bin
                "$HOME"/.pyenv/versions/*/bin "$HOME"/.local/share/uv/python/*/bin
                "$HOME"/.local/share/mise/installs/python/*/bin "$HOME"/.asdf/installs/python/*/bin
                "$HOME"/miniconda3/bin "$HOME"/anaconda3/bin "$HOME"/miniforge3/bin
                "$HOME"/miniconda3/envs/*/bin "$HOME"/anaconda3/envs/*/bin "$HOME"/miniforge3/envs/*/bin
                /opt/homebrew/Caskroom/miniconda/base/bin /opt/homebrew/Caskroom/miniconda/base/envs/*/bin)
    local d f
    for d in "${dirs[@]}"; do
        [ -d "$d" ] || continue
        for f in "$d"/python3 "$d"/python3.[0-9] "$d"/python3.[0-9][0-9] "$d"/python3.[0-9][0-9]t; do
            [ -x "$f" ] && echo "$f"
        done
    done
    if command -v uv >/dev/null 2>&1; then
        uv python list --only-installed 2>/dev/null | awk '{print $2}' || true
    fi
}

INTERPRETERS=()   # "<version> <realpath>", unique by realpath
SEEN=" "
for candidate in ${PYTHONS:-$(discover)}; do
    info="$(py_info "$candidate")"
    [ -n "$info" ] || continue
    real="${info#* }"
    case "$SEEN" in *" $real "*) continue ;; esac
    SEEN="$SEEN$real "
    INTERPRETERS+=("$info")
done
[ "${#INTERPRETERS[@]}" -gt 0 ] || { echo "no CPython >= 3.$MIN_MINOR found" >&2; exit 2; }
say "interpreters"
printf '  %s\n' "${INTERPRETERS[@]}"

# ----- build ----------------------------------------------------------------------------------

rm -rf "$OUT"
mkdir -p "$OUT/dist"
if [ ! -x "$BUILD_VENV/bin/maturin" ]; then
    say "creating build venv $BUILD_VENV"
    "${INTERPRETERS[0]#* }" -m venv "$BUILD_VENV"
    "$BUILD_VENV/bin/python" -m pip install -q --upgrade pip
    "$BUILD_VENV/bin/python" -m pip install -q 'maturin>=1.9.4,<2' twine
fi
"$BUILD_VENV/bin/python" -m twine --version >/dev/null 2>&1 || "$BUILD_VENV/bin/python" -m pip install -q twine

say "building wheel and sdist"
(cd "$HERE" && "$BUILD_VENV/bin/maturin" build --release -o "$OUT/dist" >"$OUT/build-wheel.log" 2>&1) \
    || { tail -30 "$OUT/build-wheel.log"; exit 1; }
(cd "$HERE" && "$BUILD_VENV/bin/maturin" sdist -o "$OUT/dist" >"$OUT/build-sdist.log" 2>&1) \
    || { tail -30 "$OUT/build-sdist.log"; exit 1; }
WHEEL="$(ls "$OUT"/dist/*.whl)"
SDIST="$(ls "$OUT"/dist/*.tar.gz)"
echo "  $(basename "$WHEEL")  $(du -h "$WHEEL" | cut -f1)"
echo "  $(basename "$SDIST")  $(du -h "$SDIST" | cut -f1)"

# ----- inspect --------------------------------------------------------------------------------

say "inspecting the wheel"
case "$(basename "$WHEEL")" in
    computer_use-*-cp311-abi3-macosx_*_arm64.whl|computer_use-*-cp311-abi3-macosx_*_x86_64.whl|computer_use-*-cp311-abi3-macosx_*_universal2.whl) ;;
    *) fail "unexpected wheel tag: $(basename "$WHEEL")" ;;
esac
unzip -Z1 "$WHEEL" | sort >"$OUT/wheel-files.txt"
for needed in computer_use/__init__.py computer_use/_native.abi3.so computer_use/_native.pyi \
              computer_use/py.typed computer_use/errors.py computer_use/pyautogui.py computer_use/tools.py \
              computer_use/aio.py computer_use/aio.pyi computer_use/_results.py; do
    grep -qx "$needed" "$OUT/wheel-files.txt" || fail "wheel lacks $needed"
done
stray="$(grep -Ev '^computer_use/[A-Za-z_]+\.(py|pyi)$|^computer_use/py\.typed$|^computer_use/_native\.abi3\.so$|^computer_use-[0-9][^/]*\.dist-info/' "$OUT/wheel-files.txt" || true)"
[ -z "$stray" ] || fail "stray files in the wheel: $stray"
[ "$(grep -c '\.so$' "$OUT/wheel-files.txt")" = 1 ] || fail "expected exactly one extension module"
mkdir -p "$OUT/unpacked" && unzip -q -o "$WHEEL" -d "$OUT/unpacked"
otool -L "$OUT/unpacked/computer_use/_native.abi3.so" >"$OUT/otool.txt"
if grep -Eiq 'libpython|Python\.framework' "$OUT/otool.txt"; then fail "the extension links libpython"; fi
if grep -Evq '^\S|/System/Library/|/usr/lib/|@rpath/computer_use' "$OUT/otool.txt"; then
    fail "the extension links a non-system library: $(grep -Ev '^\S|/System/Library/|/usr/lib/|@rpath/computer_use' "$OUT/otool.txt")"
fi
# The wheel's platform tag must match the Mach-O minimum OS, or pip would install a wheel
# that cannot load.
minos="$(otool -l "$OUT/unpacked/computer_use/_native.abi3.so" | awk '/LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}')"
tagos="$(basename "$WHEEL" | sed -E 's/.*macosx_([0-9]+)_([0-9]+)_.*/\1.\2/')"
[ "$minos" = "$tagos" ] || fail "wheel tag says macOS $tagos but the binary's minimum is $minos"
echo "  tag ok, $(wc -l <"$OUT/wheel-files.txt" | tr -d ' ') files, no libpython, min macOS $minos"

say "inspecting the sdist"
tar tzf "$SDIST" | sed 's|^[^/]*/||' | sort >"$OUT/sdist-files.txt"
for needed in pyproject.toml PKG-INFO Cargo.toml bindings/python/Cargo.toml bindings/python/Cargo.lock \
              bindings/python/src/lib.rs python/computer_use/__init__.py python/computer_use/py.typed \
              python/computer_use/_native.pyi; do
    grep -qx "$needed" "$OUT/sdist-files.txt" || fail "sdist lacks $needed"
done
# Every path dependency (a package without a registry source) must ship, at the path cargo
# resolves it to: not all of them sit directly under crates/ (cu-bridge is crates/cu-ffi/bridge).
(cd "$HERE" && cargo metadata --format-version 1 --locked 2>"$OUT/metadata.log") |
"$BUILD_VENV/bin/python" -c '
import json, os, sys
repo = os.path.realpath(sys.argv[1])
for package in json.load(sys.stdin)["packages"]:
    if package["source"] is None:
        print(package["name"], os.path.relpath(os.path.realpath(package["manifest_path"]), repo))
' "$REPO" >"$OUT/path-deps.txt" || { cat "$OUT/metadata.log" >&2; fail "cargo metadata"; }
[ "$(wc -l <"$OUT/path-deps.txt")" -gt 5 ] || fail "implausibly few path dependencies: $(cat "$OUT/path-deps.txt")"
while read -r crate manifest; do
    grep -qx "$manifest" "$OUT/sdist-files.txt" || fail "sdist lacks path dependency $crate ($manifest)"
    # Its sources too, not only the manifest.
    grep -q "^$(dirname "$manifest")/src/.*\.rs$" "$OUT/sdist-files.txt" || fail "sdist lacks the sources of $crate"
done <"$OUT/path-deps.txt"
if grep -Eq '(^|/)(target|\.venv[^/]*|dist|__pycache__)/|\.so$|\.whl$|\.png$' "$OUT/sdist-files.txt"; then
    fail "build products in the sdist: $(grep -E '(^|/)(target|\.venv[^/]*|dist|__pycache__)/|\.so$|\.whl$|\.png$' "$OUT/sdist-files.txt" | head -5)"
fi
echo "  $(wc -l <"$OUT/sdist-files.txt" | tr -d ' ') files, all $(wc -l <"$OUT/path-deps.txt" | tr -d ' ') path dependencies present"

say "twine check"
"$BUILD_VENV/bin/python" -m twine check "$WHEEL" "$SDIST" || fail "twine check"

# ----- install and test -----------------------------------------------------------------------

VECTORS="$REPO/crates/cu-ffi/conformance/vectors.json"
[ -f "$VECTORS" ] || { echo "missing $VECTORS" >&2; exit 2; }
VECTOR_CASES="$("$BUILD_VENV/bin/python" -c 'import json, sys; print(len(json.load(open(sys.argv[1]))["cases"]))' "$VECTORS")"
MATRIX="$OUT/matrix.txt"
printf '%-12s %-9s %-7s %-7s %-7s %-7s %s\n' python artifact passed failed skipped errors result >"$MATRIX"

run_suite() {  # <version> <python> <label> <artifact>
    local version="$1" python="$2" label="$3" artifact="$4"
    local venv="$OUT/venvs/$version-$label" work="$OUT/run/$version-$label"
    say "CPython $version: $label ($(basename "$artifact"))"
    rm -rf "$venv" "$work" && mkdir -p "$work"
    "$python" -m venv "$venv"
    "$venv/bin/python" -m pip install -q --upgrade pip >/dev/null
    # The sdist compiles here, in pip's isolated build environment, from the tarball alone.
    if ! CARGO_TARGET_DIR="$OUT/sdist-target" "$venv/bin/python" -m pip install -q "$artifact" >"$work/install.log" 2>&1; then
        tail -30 "$work/install.log"
        printf '%-12s %-9s %-7s %-7s %-7s %-7s %s\n' "$version" "$label" - - - - "INSTALL FAILED" >>"$MATRIX"
        FAILED=1
        return
    fi
    for dep in $TEST_DEPS; do  # numpy / pillow may have no wheel for a brand-new CPython
        "$venv/bin/python" -m pip install -q --only-binary=:all: "$dep" >>"$work/install.log" 2>&1 \
            || echo "  note: $dep not installable here; tests needing it will skip"
    done
    # Run from a scratch directory holding only a copy of the tests, so the source tree's
    # python/ directory cannot be imported by accident. The copy is outside the repository, so
    # the cross-language conformance vectors are pointed at explicitly.
    cp -R "$HERE/tests" "$work/tests"
    (
        cd "$work"
        "$venv/bin/python" - "$venv" "$HERE" <<'PY'
import os, sys
import computer_use
from computer_use import _native
venv, lane = (os.path.realpath(p) for p in sys.argv[1:3])
for module in (computer_use, _native):
    path = os.path.realpath(module.__file__)
    assert path.startswith(venv + os.sep), f"{module.__name__} imported from {path}, not the venv"
    assert not path.startswith(lane + os.sep), path
print(f"  installed at {os.path.dirname(os.path.realpath(computer_use.__file__))}")
PY
        CU_CONFORMANCE_VECTORS="$VECTORS" \
            "$venv/bin/python" -m pytest tests -q -p no:cacheprovider -ra >pytest.log 2>&1
    ) && status=ok || status=FAILED
    # The vectors must have been replayed against this artifact, not skipped.
    if [ "$status" = ok ]; then
        (cd "$work" && CU_CONFORMANCE_VECTORS="$VECTORS" "$venv/bin/python" -m pytest \
            tests/test_conformance.py -q -p no:cacheprovider -rA >conformance.log 2>&1) || status=FAILED
        cases="$(grep -c '^PASSED tests/test_conformance.py::test_conformance\[' "$work/conformance.log" || true)"
        if [ "$cases" != "$VECTOR_CASES" ]; then
            fail "conformance: $cases of $VECTOR_CASES cases passed"
            status=FAILED
        else
            echo "  conformance: $cases/$VECTOR_CASES cases"
        fi
    fi
    local summary
    summary="$(tail -1 "$work/pytest.log" 2>/dev/null || true)"
    count() { echo "$summary" | grep -Eo "[0-9]+ $1" | grep -Eo '[0-9]+' || echo 0; }
    [ "$status" = ok ] || { tail -40 "$work/pytest.log" 2>/dev/null || true; FAILED=1; }
    echo "  $summary"
    printf '%-12s %-9s %-7s %-7s %-7s %-7s %s\n' "$version" "$label" \
        "$(count passed)" "$(count failed)" "$(count skipped)" "$(count 'errors?')" "$status" >>"$MATRIX"
}

for info in "${INTERPRETERS[@]}"; do
    version="${info%% *}"
    python="${info#* }"
    run_suite "$version" "$python" wheel "$WHEEL"
    [ -n "${SKIP_SDIST:-}" ] || run_suite "$version" "$python" sdist "$SDIST"
done

say "matrix ($MATRIX)"
cat "$MATRIX"
if [ "$FAILED" != 0 ]; then echo; echo "VERIFICATION FAILED"; exit 1; fi
echo; echo "all artifacts verified"

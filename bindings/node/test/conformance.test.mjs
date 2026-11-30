// The cross-language conformance vectors, replayed through the PUBLIC JavaScript API.
//
// `crates/cu-ffi/conformance/vectors.json` is one file of cases that the Rust reference, the C
// ABI, the Python package and this package must all answer identically (format and the
// normalised result of every operation: `crates/cu-ffi/conformance/README.md`). Nothing here
// reaches into the native addon: if the public API cannot produce an answer, the case fails.
//
// The vectors are found next to the repository checkout, or at `CU_CONFORMANCE_VECTORS`
// (which is how `scripts/verify-pack.sh` runs this very file against the installed tarballs).
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { Computer, InvalidArgumentError } from 'computer-use-native';

/** The `cu_bridge::BRIDGE_VERSION` this runner implements. */
const VERSION = 1;

const here = path.dirname(fileURLToPath(import.meta.url));
const fromEnv = process.env.CU_CONFORMANCE_VECTORS;
const vectorsPath = fromEnv || path.join(here, '..', '..', '..', 'crates', 'cu-ffi', 'conformance', 'vectors.json');
const available = fs.existsSync(vectorsPath);
if (fromEnv && !available) throw new Error(`CU_CONFORMANCE_VECTORS points at ${fromEnv}, which does not exist`);

// When the caller says which copy of the package must be under test (verify-pack.sh: the
// installed tarball), make sure that is the one this file resolved.
const expectedPackage = process.env.CU_CONFORMANCE_EXPECT_PACKAGE;
if (expectedPackage) {
  const resolved = fs.realpathSync(createRequire(import.meta.url).resolve('computer-use-native'));
  assert.ok(
    resolved.startsWith(fs.realpathSync(expectedPackage) + path.sep),
    `conformance would run against ${resolved}, not ${expectedPackage}`,
  );
}

/** camelCase keys (this package's results) to the snake_case keys the vectors are written in. */
function snake(value) {
  if (Array.isArray(value)) return value.map(snake);
  if (value === null || typeof value !== 'object') return value;
  return Object.fromEntries(Object.entries(value).map(([k, v]) => [k.replace(/[A-Z]/g, (c) => `_${c.toLowerCase()}`), snake(v)]));
}

/** JSON equality with numbers by value (`1` equals `1.0`, `0` equals `-0`); key order is irrelevant. */
function same(a, b) {
  if (typeof a === 'number' && typeof b === 'number') return a === b;
  if (Array.isArray(a) || Array.isArray(b)) {
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((v, i) => same(v, b[i]));
  }
  if (a !== null && b !== null && typeof a === 'object' && typeof b === 'object') {
    const keys = Object.keys(a);
    return keys.length === Object.keys(b).length && keys.every((k) => Object.hasOwn(b, k) && same(a[k], b[k]));
  }
  return a === b;
}

const invalid = (message) => new InvalidArgumentError(`invalid argument: ${message}`);

/**
 * Every key of `object` must be one the one-shot `observe()` options bag has. The typed
 * options object of `computer.observe()` follows the JavaScript convention of ignoring
 * properties it does not know, while the vectors define an unknown option as
 * `invalid_argument` (which `observer()`, `step()` and the other bridge-backed calls do
 * enforce natively). Like the click-count domain below, that rule of the vector operation is
 * applied here, so a misspelt key in a vector can never be silently dropped by the runner.
 */
function only(object, allowed, what) {
  for (const key of Object.keys(object ?? {})) {
    if (!allowed.includes(key)) throw invalid(`unknown ${what} ${JSON.stringify(key)}`);
  }
  return object ?? {};
}

// The argument domains of the input primitives, as the README's table gives them. The Rust
// reference runner checks these itself as well (they are properties of the vector operations).
const BUTTONS = ['left', 'right', 'middle'];
const MODIFIERS = ['cmd', 'shift', 'alt', 'ctrl', 'fn'];

function button(step) {
  const name = step.button ?? 'left';
  if (!BUTTONS.includes(name)) throw invalid(`unknown button ${name}`);
  return name;
}

function modifiers(step) {
  const names = step.modifiers ?? [];
  for (const name of names) if (!MODIFIERS.includes(name)) throw invalid(`unknown modifier ${name}`);
  return names;
}

const turnSummary = (turn) => {
  const { observation, ...summary } = turn;
  assert.equal(typeof observation.click, 'function', 'a turn carries its Observation');
  return snake(summary);
};

/** One case: a fresh mock, no observer, no named frames. */
class Case {
  computer = Computer.mock();
  observer = null;
  frames = new Map();

  frame(name) {
    const frame = this.frames.get(name);
    if (!frame) throw invalid(`no frame named ${JSON.stringify(name)}`);
    return frame;
  }

  /** Run one step through the public API and return its normalised result (`null` when it has none). */
  async run(step) {
    const { computer } = this;
    const { mock } = computer;
    switch (step.op) {
      // --- Input primitives: the typed methods ---------------------------------------------
      case 'click': {
        const count = step.count ?? 1;
        if (!Number.isInteger(count) || count < 1 || count > 3) throw invalid('count must be 1, 2 or 3');
        const held = modifiers(step);
        await computer.click(step.x, step.y, { button: button(step), count, modifiers: held.length ? held : undefined });
        return null;
      }
      case 'mouse_move':
        await computer.move(step.x, step.y);
        return null;
      case 'scroll':
        await computer.scroll(step.dx ?? 0, step.dy ?? 0, step.at ?? undefined);
        return null;
      case 'drag':
        await computer.drag(step.path, { button: button(step), durationMs: step.duration_ms ?? 0 });
        return null;
      case 'type_text':
        await computer.type(step.text);
        return null;
      case 'key':
        await computer.key(step.chord);
        return null;
      case 'key_down':
      case 'key_up': {
        const held = modifiers(step);
        const options = held.length ? { modifiers: held } : undefined;
        await (step.op === 'key_down' ? computer.keyDown(step.key, options) : computer.keyUp(step.key, options));
        return null;
      }
      case 'release_all':
        await computer.releaseAll();
        return null;
      case 'perform':
        await computer.perform(step.action);
        return null;
      case 'batch': {
        const stop = step.stop_on_error ?? true;
        const steps = [];
        let completed = 0;
        let failed = false;
        for (const action of step.actions) {
          if (stop && failed) {
            steps.push({ status: 'skipped' });
            continue;
          }
          try {
            await computer.perform(action);
            completed += 1;
            steps.push({ status: 'ok' });
          } catch (error) {
            failed = true;
            steps.push({ status: 'error', code: error.code });
          }
        }
        return { completed, steps };
      }

      // --- The mock ------------------------------------------------------------------------
      case 'take_events':
        return mock.canonicalEvents({ take: true });
      case 'clear_events':
        mock.clearEvents();
        return null;
      case 'event_count':
        return mock.events().length;
      case 'release_all_count':
        return mock.releaseAllCount();
      case 'set_trusted':
        mock.setTrusted(step.trusted ?? true);
        return null;
      case 'set_tree':
        mock.setTree(step.tree);
        return null;
      case 'set_text':
        mock.setText(step.regions);
        return null;

      // --- Queries and observations --------------------------------------------------------
      case 'query':
        return (await computer.find(step.selector)).map((e) => ({ role: e.role, label: e.label, id: e.id }));
      case 'observe': {
        const options = only(step.options, ['ocr', 'screenshot'], 'observe option');
        const render = only(step.render, ['format', 'coords', 'token_budget', 'max_elements'], 'render option');
        const observation = await computer.observe({
          ocr: options.ocr,
          screenshot: options.screenshot,
          format: render.format,
          coords: render.coords,
          tokenBudget: render.token_budget,
          maxElements: render.max_elements,
        });
        return { text: observation.text, marks: observation.marks.map((m) => m.index) };
      }
      case 'click_mark':
        if (!computer.lastObservation) throw invalid('no observation yet');
        await computer.clickMark(step.index);
        return null;
      case 'observer_new':
        this.observer = computer.observer(step.options);
        return null;
      case 'observer_observe':
        if (!this.observer) throw invalid('no observer');
        return turnSummary(await this.observer.observe(step.render));
      case 'observer_reset':
        if (!this.observer) throw invalid('no observer');
        this.observer.reset();
        return null;

      // --- Waiting and steps ---------------------------------------------------------------
      case 'settle': {
        const report = await computer.settle(step.options);
        return { outcome: report.outcome, changed: report.changed, net_changed: report.netChanged };
      }
      case 'act_and_settle': {
        const report = await computer.actAndSettle(step.actions, step.options);
        return { effect: report.effect, performed: report.performed };
      }
      case 'wait_for':
        return { value: snake((await computer.waitFor(step.condition, step.options)).value) };
      case 'step': {
        let observer;
        if (step.observer) {
          if (!this.observer) throw invalid('no observer');
          observer = this.observer;
        }
        const { actions, ...rest } = step.request;
        const result = await computer.step(actions, { ...rest, observer });
        return {
          performed: result.performed,
          effect: result.effect,
          waited: result.waited ? { value: snake(result.waited.value) } : null,
          observation: result.observation ? turnSummary(result.observation) : null,
        };
      }

      // --- Frames --------------------------------------------------------------------------
      case 'capture': {
        const shot = await computer.screenshot();
        this.frames.set(step.as, shot);
        return { width: shot.width, height: shot.height };
      }
      case 'annotate':
        this.frames.set(step.as, await this.frame(step.frame).annotate(step.marks, step.style));
        return null;
      case 'annotate_observation':
        if (!computer.lastObservation) throw invalid('no observation yet');
        this.frames.set(step.as, await this.frame(step.frame).annotate(computer.lastObservation, step.style));
        return null;
      case 'hash':
        return this.frame(step.frame).contentHash();
      case 'diff':
        return snake(await this.frame(step.a).diff(this.frame(step.b), step.options));

      default:
        throw new Error(`the Node runner does not implement op ${JSON.stringify(step.op)}`);
    }
  }
}

const show = (value) => JSON.stringify(value);

test('conformance vectors', { skip: available ? false : `no vectors at ${vectorsPath} (set CU_CONFORMANCE_VECTORS)` }, async (t) => {
  const doc = JSON.parse(fs.readFileSync(vectorsPath, 'utf8'));
  assert.equal(doc.version, VERSION, `vectors are version ${doc.version}; this runner knows version ${VERSION}`);
  let steps = 0;
  for (const vector of doc.cases) {
    await t.test(vector.name, async () => {
      const state = new Case();
      for (const [index, step] of vector.steps.entries()) {
        steps += 1;
        const where = `${vector.name} step ${index} (${step.op})`;
        let result;
        let error;
        try {
          result = await state.run(step);
        } catch (caught) {
          error = caught;
        }
        if (error && !('code' in error && typeof error.code === 'string' && error.name !== 'Error')) {
          // A runner bug or an unknown op, not an answer of the API.
          throw new Error(`${where}: ${error.stack ?? error}`);
        }
        if ('expect_error' in step) {
          assert.ok(error, `${where}: expected error ${step.expect_error}, got ${show(result)}`);
          assert.equal(error.code, step.expect_error, `${where}: ${error.message}`);
        } else {
          assert.equal(error, undefined, `${where}: unexpected ${error?.code}: ${error?.message}`);
          if ('expect' in step) {
            // Through JSON, as the other runners see it: drops `undefined`, keeps null.
            const got = JSON.parse(JSON.stringify(result ?? null));
            assert.ok(same(got, step.expect), `${where}:\n  got      ${show(got)}\n  expected ${show(step.expect)}`);
          }
        }
      }
    });
  }
  const total = doc.cases.reduce((n, c) => n + c.steps.length, 0);
  assert.ok(total > 50, 'the vector file looks truncated');
  assert.equal(steps, total, 'every step of every case was replayed');
  t.diagnostic(`${doc.cases.length} cases, ${steps} steps replayed from ${vectorsPath}`);
});

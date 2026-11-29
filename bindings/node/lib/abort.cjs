'use strict';
// AbortSignal plumbing shared by every promise-returning call.
//
// Nothing here can stop native work that has already begun: aborting settles the JavaScript
// promise early and, through `onAbort`, tells a cancellable native operation to give up.

const { InvalidArgumentError } = require('./errors.cjs');

/** Why `signal` aborted: its `reason`, or the standard `AbortError` when a polyfill has none. */
function abortReason(signal) {
  return signal.reason !== undefined ? signal.reason : new DOMException('This operation was aborted', 'AbortError');
}

/** `options.signal` checked for shape; `undefined` when there is none. Throws on a non-signal. */
function signalOf(options) {
  const signal = options != null && typeof options === 'object' ? options.signal : undefined;
  if (signal == null) return undefined;
  if (
    typeof signal !== 'object' ||
    typeof signal.aborted !== 'boolean' ||
    typeof signal.addEventListener !== 'function' ||
    typeof signal.removeEventListener !== 'function'
  ) {
    throw new InvalidArgumentError('invalid argument: signal must be an AbortSignal');
  }
  return signal;
}

/**
 * Run `start()` (which returns a promise or a value) under `signal`.
 *
 * - No signal: just `start()`, as a promise.
 * - Already aborted: rejects with the signal's reason and never calls `start`.
 * - Aborted while pending: calls `onAbort(reason)` once (if given), then rejects with the
 *   reason at once. `start`'s own promise keeps running unobserved; its late result or error
 *   is dropped. `onAbort` is where a natively cancellable operation is told to stop.
 * - Otherwise settles as `start()` does.
 *
 * The abort listener is removed on every path, so one long-lived signal can serve any number
 * of calls.
 *
 * @template T
 * @param {AbortSignal | undefined} signal already validated (see `signalOf`)
 * @param {() => T | PromiseLike<T>} start
 * @param {(reason: unknown) => void} [onAbort]
 * @returns {Promise<T>}
 */
function abortable(signal, start, onAbort) {
  if (signal === undefined) {
    try {
      return Promise.resolve(start());
    } catch (error) {
      return Promise.reject(error);
    }
  }
  if (signal.aborted) return Promise.reject(abortReason(signal));
  return new Promise((resolve, reject) => {
    let settled = false;
    const onabort = () => {
      if (settled) return;
      settled = true;
      signal.removeEventListener('abort', onabort);
      const reason = abortReason(signal);
      if (onAbort) {
        try {
          onAbort(reason);
        } catch {
          // The caller is owed the abort reason, not a failure of the cancel hook.
        }
      }
      reject(reason);
    };
    signal.addEventListener('abort', onabort);
    const finish = (settle, value) => {
      if (settled) return;
      settled = true;
      signal.removeEventListener('abort', onabort);
      settle(value);
    };
    let pending;
    try {
      pending = Promise.resolve(start());
    } catch (error) {
      pending = Promise.reject(error);
    }
    pending.then(
      (value) => finish(resolve, value),
      (error) => finish(reject, error),
    );
  });
}

/** A timer that honours `signal`. */
function sleep(ms, signal) {
  let timer;
  return abortable(
    signal,
    () => new Promise((resolve) => (timer = setTimeout(resolve, ms))),
    () => clearTimeout(timer),
  );
}

module.exports = { abortable, abortReason, signalOf, sleep };

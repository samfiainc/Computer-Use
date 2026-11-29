'use strict';
// Error classes. Every failure of the toolkit surfaces as a ComputerUseError subclass whose
// `.code` is the stable snake_case code of `cu_core::Error` (plus `ambiguous` for selectors).

const TAG = 'cu-error:';

class ComputerUseError extends Error {
  constructor(message, code = 'other', details) {
    super(message);
    this.name = new.target.name;
    this.code = code;
    if (details) Object.assign(this, details);
  }
}

const define = (name, code) => {
  const cls = class extends ComputerUseError {
    constructor(message, details) {
      super(message, code, details);
    }
  };
  Object.defineProperty(cls, 'name', { value: name });
  cls.code = code;
  return cls;
};

/** A macOS privacy permission is missing; `.permission` names it. */
const PermissionDeniedError = define('PermissionDeniedError', 'permission_denied');
const NotFoundError = define('NotFoundError', 'not_found');
/** `.timeoutMs` is how long the operation waited. */
const TimeoutError = define('TimeoutError', 'timeout');
const UnsupportedError = define('UnsupportedError', 'unsupported');
const InvalidArgumentError = define('InvalidArgumentError', 'invalid_argument');
/** The element handle no longer refers to a live UI element. */
const StaleElementError = define('StaleElementError', 'stale_element');
/** A safety policy refused the action. */
const BlockedError = define('BlockedError', 'blocked');
const CancelledError = define('CancelledError', 'cancelled');
/** An OS call failed; `.platformCode` is the native status. */
const PlatformError = define('PlatformError', 'platform');
const IoError = define('IoError', 'io');
/** A selector that must match one element matched `.count` of them. */
const AmbiguousError = define('AmbiguousError', 'ambiguous');
/**
 * A bug in the native layer, contained: a Rust panic or an N-API call that failed
 * unexpectedly. The process and the objects involved stay usable.
 */
const InternalError = define('InternalError', 'internal');

const BY_CODE = new Map(
  [
    PermissionDeniedError,
    NotFoundError,
    TimeoutError,
    UnsupportedError,
    InvalidArgumentError,
    StaleElementError,
    BlockedError,
    CancelledError,
    PlatformError,
    IoError,
    AmbiguousError,
    InternalError,
  ].map((cls) => [cls.code, cls]),
);

/** Turn whatever the native layer threw into the matching error class. */
function convert(error) {
  if (error instanceof ComputerUseError) return error;
  const message = error && typeof error.message === 'string' ? error.message : '';
  if (!message.startsWith(TAG)) {
    // N-API argument conversion failures (wrong JS type for a parameter) carry codes such as
    // `NumberExpected` or `InvalidArg`.
    if (error && typeof error.code === 'string' && /Expected$|^InvalidArg$/.test(error.code)) {
      return new InvalidArgumentError(message, { cause: error });
    }
    // Anything else the addon throws untagged is a failure inside napi-rs or a Rust panic
    // caught by a `#[napi(catch_unwind)]` trampoline; both arrive as `GenericFailure`.
    if (error && error.code === 'GenericFailure') {
      return new InternalError(`internal error: ${message}`, { cause: error });
    }
    return error;
  }
  let payload;
  try {
    payload = JSON.parse(message.slice(TAG.length));
  } catch {
    return error;
  }
  const { code, message: text, ...details } = payload;
  const cls = BY_CODE.get(code);
  return cls ? new cls(text, details) : new ComputerUseError(text, code, details);
}

module.exports = {
  ComputerUseError,
  PermissionDeniedError,
  NotFoundError,
  TimeoutError,
  UnsupportedError,
  InvalidArgumentError,
  StaleElementError,
  BlockedError,
  CancelledError,
  PlatformError,
  IoError,
  AmbiguousError,
  InternalError,
  convert,
};

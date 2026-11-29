'use strict';
// Screenshot size limits shared by the core API and the provider adapters.

const native = require('./native.cjs');
const { convert, InvalidArgumentError } = require('./errors.cjs');

/** Named size limits for encoded screenshots. */
const FIT_PRESETS = Object.freeze({
  /** Anthropic standard vision tier: long edge <= 1568 px, <= 1.15 MP. */
  claude: Object.freeze({ maxLongEdge: 1568, maxPixels: 1_150_000 }),
  /** Anthropic high-resolution tier: long edge <= 2576 px, <= 3.75 MP. */
  'claude-high-res': Object.freeze({ maxLongEdge: 2576, maxPixels: 3_750_000 }),
  /** OpenAI: long edge <= 1600 px. */
  openai: Object.freeze({ maxLongEdge: 1600 }),
  /** One pixel per point: undoes Retina scaling, so image coordinates equal point offsets. */
  points: Object.freeze({ maxPixelsPerPoint: 1 }),
});

function resolveFit(fit) {
  if (fit == null) return undefined;
  if (typeof fit === 'string') {
    const preset = FIT_PRESETS[fit];
    if (!preset) throw new InvalidArgumentError(`invalid argument: unknown fit preset ${JSON.stringify(fit)}`);
    return preset;
  }
  return fit;
}

/** The size `fit` shrinks a `width` x `height` pixel image to. */
function fitSize(width, height, pixelsPerPoint, fit) {
  try {
    const [w, h] = native.fitSize(width, height, pixelsPerPoint ?? 1, resolveFit(fit) ?? {});
    return { width: w, height: h };
  } catch (error) {
    throw convert(error);
  }
}

module.exports = { FIT_PRESETS, resolveFit, fitSize };

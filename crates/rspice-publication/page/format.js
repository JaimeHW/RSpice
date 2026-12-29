// How numbers are written: significant digits, SI prefixes, and tick labels.

const PREFIXES = ['f', 'p', 'n', 'µ', 'm', '', 'k', 'M', 'G', 'T'];
const LOWEST = -5;
const HIGHEST = 4;

/** Units that take a prefix. The others (dB, degrees, per cent) are written plainly. */
const PREFIXED = /^(V|A|Ω|s|Hz|F|H|W|S|J|C|K|T|N|m|g|Pa|eV|Wb|VA|bit|rad)(\/.*|√.*|·.*)?$/;
const takesPrefix = (unit) => PREFIXED.test(unit || '');

/** The power of 1000 whose prefix fits a value. */
const thousands = (value) =>
  Math.max(LOWEST, Math.min(HIGHEST, Math.floor(Math.log10(Math.abs(value)) / 3 + 1e-9)));

export const clamp = (value, low, high) => Math.max(low, Math.min(high, value));

export const minus = (text) => text.replace(/-/g, '−');

/** A value with `digits` significant digits and no exponent. */
export function significant(value, digits) {
  const rounded = +value.toPrecision(digits);
  const size = Math.abs(rounded);
  if (!size) return '0';
  const decimals = digits - 1 - Math.floor(Math.log10(size) + 1e-12);
  return minus(rounded.toFixed(Math.max(0, Math.min(12, decimals))));
}

/** The number and the unit, apart: ['998.2', 'mV']. */
export function split(value, unit = '', digits = 4) {
  if (value == null || Number.isNaN(value)) return ['–', ''];
  if (!isFinite(value)) return [value < 0 ? '−∞' : '∞', unit];
  if (!takesPrefix(unit)) {
    const size = Math.abs(value);
    const plain = size && (size < 1e-3 || size >= 1e9);
    return [plain ? minus(value.toExponential(2)) : significant(value, digits), unit];
  }
  if (!value) return ['0', unit];
  let power = thousands(value);
  let scaled = value / 10 ** (3 * power);
  if (Math.abs(+scaled.toPrecision(digits)) >= 1000 && power < HIGHEST) {
    power += 1;
    scaled /= 1000;
  }
  const small = Math.abs(+scaled.toPrecision(digits)) < 1e-3;
  const text = small ? minus(value.toExponential(2)) : significant(scaled, digits);
  return [text, (small ? '' : PREFIXES[power - LOWEST]) + unit];
}

/** 998.2 mV */
export function withUnit(value, unit = '', digits = 4) {
  const [number, scaled] = split(value, unit, digits);
  return number + (scaled === '°' ? '' : scaled && ' ') + scaled;
}

/** 998.2m, for a place that names the unit elsewhere. */
export function short(value, unit) {
  const [number, scaled] = split(value, unit);
  return takesPrefix(unit) ? number + scaled.slice(0, scaled.length - unit.length) : number;
}

/** 10 kHz in place of 10.00 kHz, for a tick or a limit that is a round number. */
export const round = (text) => text.replace(/(\.\d*?)0+(?= |$)/, '$1').replace(/\.(?= |$)/, '');

/** Evenly spaced round numbers from `low` to `high`, about `count` of them. */
export function ticks(low, high, count) {
  const width = high - low;
  if (!(width > 0) || !isFinite(width)) return [low];
  const rough = width / Math.max(1, count);
  const power = 10 ** Math.floor(Math.log10(rough));
  const size = rough / power;
  const step = (size < 1.5 ? 1 : size < 3.5 ? 2 : size < 7.5 ? 5 : 10) * power;
  const first = Math.ceil(low / step - 1e-9);
  const out = [];
  // The number of ticks is known, so rounding can never make this run on.
  const total = Math.min(60, Math.floor((high - first * step) / step + 1e-6) + 1);
  for (let k = 0; k < total; k++) out.push((first + k) * step || 0);
  return out;
}

/** One prefix for all of them, and as many decimals as tell them apart. */
export function tickLabels(values, unit = '') {
  const largest = Math.max(...values.map(Math.abs));
  const step =
    values.length > 1
      ? Math.min(...values.slice(1).map((v, i) => Math.abs(v - values[i])))
      : largest || 1;
  const prefixed = takesPrefix(unit) && largest > 0;
  const power = prefixed ? thousands(largest) : 0;
  const scale = 10 ** (3 * power);
  if (largest / scale >= 1e7 || (largest && largest / scale < 1e-4)) {
    // Far outside the prefixes, or a plain number with many zeros.
    const digits = Math.max(1, Math.ceil(Math.log10(largest / step) - 1e-6));
    const text = (v) => (v ? minus(v.toExponential(Math.min(12, digits))) : '0');
    return { labels: values.map(text), unit };
  }
  const decimals = Math.max(0, Math.min(12, Math.ceil(-Math.log10(step / scale) - 1e-6)));
  return {
    labels: values.map((v) => (v ? minus((v / scale).toFixed(decimals)) : '0')),
    unit: (prefixed ? PREFIXES[power - LOWEST] : '') + unit,
  };
}

/** Cuts the middle of a long name, because the ends of a path tell most. */
export function middle(text, length) {
  const letters = [...text];
  if (letters.length <= length) return text;
  const head = Math.ceil((length - 1) / 2);
  return `${letters.slice(0, head).join('')}…${letters.slice(-Math.floor((length - 1) / 2)).join('')}`;
}

/** Keeps a number and its unit on one line. */
export const joined = (text) =>
  text.replace(/(\d) (?=(?:[kMGmµnpf]?(?:Hz|V|A|F|H|W|S|s|Ω)|dB|%)(?![a-z]))/g, '$1\u00a0');

/** 38 KB */
export function fileSize(bytes) {
  if (bytes < 1000) return `${bytes} bytes`;
  const [value, unit] = bytes < 999_500 ? [bytes / 1e3, 'KB'] : [bytes / 1e6, 'MB'];
  return `${value < 9.95 && unit === 'MB' ? value.toFixed(1) : Math.round(value)} ${unit}`;
}

/** 3 files, 1 file */
export const counted = (count, one, many = `${one}s`) =>
  `${count.toLocaleString('en')} ${count === 1 ? one : many}`;

// Curves of any length. A curve is cut into blocks and has coarser copies with
// the lowest and highest value of each group of samples. A view starts at the
// coarsest copy and goes finer until every pixel has an entry of its own, so it
// needs only the blocks that it shows.

/** Entries in a full block, as in the format. */
export const BLOCK = 65_536;

/** The first index from `from` to `to` whose x is not before `x`, or `to`. */
function firstNotBefore(xs, x, from, to, falling) {
  while (from < to) {
    const mid = (from + to) >> 1;
    if (falling ? xs[mid] > x : xs[mid] < x) from = mid + 1;
    else to = mid;
  }
  return from;
}

/**
 * The next finer level that is worth loading, or -1 when `level` will do.
 *
 * `every` holds the samples behind one entry of each level, finest first, and
 * `entries` is how many entries of `level` are in view.
 */
export function finer(every, level, entries, pixels) {
  if (level === 0 || entries >= pixels) return -1;
  let next = level - 1;
  while (next > 0 && (entries * every[level]) / every[next] < pixels) next -= 1;
  return next;
}

/** One column of numbers at one level: single values, or pairs of low and high. */
class Column {
  constructor(store, blocks, length, pairs) {
    this.store = store;
    this.blocks = blocks;
    this.length = length;
    this.pairs = pairs;
    /** By the bytes they look at, so a file that the store drops is really gone. */
    this.views = new WeakMap();
  }

  /** Block `index` as a typed array, or null while it is not here. */
  block(index) {
    const { file, at = 0 } = this.blocks[index];
    const bytes = this.store.numbers(file);
    if (!bytes) return null;
    let views = this.views.get(bytes);
    if (!views) this.views.set(bytes, (views = new Map()));
    let view = views.get(index);
    if (!view) {
      const count = Math.min(BLOCK, this.length - index * BLOCK);
      view = this.pairs
        ? new Float32Array(bytes, at, count * 2)
        : new Float64Array(bytes, at, count);
      views.set(index, view);
    }
    return view;
  }

  /** Adds the files that entries `from` to `to` still need. */
  missing(from, to, files) {
    for (let b = Math.floor(from / BLOCK); b <= Math.floor(to / BLOCK); b++) {
      if (!this.store.numbers(this.blocks[b].file)) files.add(this.blocks[b].file);
    }
  }

  /** One value of a level of single values. */
  value(index) {
    return this.block(Math.floor(index / BLOCK))?.[index % BLOCK];
  }
}

const logs = new WeakMap();
/** log10 of a block, worked out once. A value that has none becomes NaN. */
function logarithms(block) {
  let out = logs.get(block);
  if (!out) {
    out = Float64Array.from(block, (v) => (v > 0 ? Math.log10(v) : NaN));
    logs.set(block, out);
  }
  return out;
}

/** The columns of one `Data` of the description. */
export class Series {
  constructor(store, data) {
    this.store = store;
    this.length = data.length;
    this.falling = data.order === 'falling';
    /** A loop or an up-and-down sweep: x cannot be searched. */
    this.free = data.order === 'free';
    const level = (every, x, columns, pairs) => {
      const length = Math.ceil(data.length / every);
      return {
        every,
        length,
        x: new Column(store, x, length, false),
        columns: columns.map((blocks) => new Column(store, blocks, length, pairs)),
      };
    };
    /** Finest first. */
    this.levels = [
      level(1, data.x, data.columns, false),
      ...(data.levels ?? []).map((coarse) => level(coarse.every, coarse.x, coarse.columns, true)),
    ];
    this.every = this.levels.map((entry) => entry.every);
    this.coarsest = this.levels.length - 1;
  }

  /** Loads what is needed to show all of some columns. */
  open(columns) {
    const files = new Set();
    const top = this.levels[this.coarsest];
    if (!this.length) return Promise.resolve();
    top.x.missing(0, top.length - 1, files);
    for (const c of columns) top.columns[c].missing(0, top.length - 1, files);
    return this.load(files);
  }

  /** Loads all samples of some columns, for a curve that x cannot search. */
  openAll(columns) {
    const files = new Set();
    const { x, columns: all, length } = this.levels[0];
    if (!length) return Promise.resolve();
    x.missing(0, length - 1, files);
    for (const c of columns) all[c].missing(0, length - 1, files);
    return this.load(files);
  }

  load(files) {
    return Promise.all([...files].map((file) => this.store.loadNumbers(file)));
  }

  /** The lowest and highest finite x. */
  extent(log) {
    let [low, high] = [Infinity, -Infinity];
    const take = (v) => {
      if (!isFinite(v) || (log && v <= 0)) return;
      if (v < low) low = v;
      if (v > high) high = v;
    };
    const { x, length } = this.levels[this.coarsest];
    for (let b = 0; b * BLOCK < length; b++) {
      const block = x.block(b);
      if (this.free || log) block.forEach(take);
      else [block[0], block.at(-1)].forEach(take);
    }
    return [low, high];
  }

  /**
   * Entries of a level around `x0` to `x1`, one more on each side. Null, and
   * the files in `files`, when the blocks that tell are not here.
   */
  #range(level, x0, x1, within, files) {
    const { x, length } = this.levels[level];
    const seek = (value) => {
      let [from, to] = within;
      // Blocks begin in order, so the last one that begins before x holds it.
      while (Math.floor(from / BLOCK) < Math.floor((to - 1) / BLOCK)) {
        const next = (Math.floor(from / BLOCK) + 1) * BLOCK;
        const head = x.value(next);
        if (head === undefined) return x.missing(next, next, files);
        if (this.falling ? head > value : head < value) from = next;
        else to = next;
      }
      const at = Math.floor(from / BLOCK) * BLOCK;
      const block = x.block(at / BLOCK);
      if (!block) return x.missing(from, from, files);
      return at + firstNotBefore(block, value, from - at, Math.min(to - at, block.length), this.falling);
    };
    const [first, last] = this.falling ? [x1, x0] : [x0, x1];
    const from = seek(first);
    const to = seek(last);
    if (from === undefined || to === undefined) return null;
    return [Math.max(0, from - 1), Math.min(length - 1, to)];
  }

  /** The entries of level `to` that lie behind a range of entries of `from`. */
  #below(range, from, to) {
    const ratio = this.every[from] / this.every[to];
    return [
      Math.floor(range[0] * ratio),
      Math.min(this.levels[to].length, Math.ceil((range[1] + 1) * ratio)),
    ];
  }

  /**
   * What a view from `x0` to `x1` draws of a column: the finest entries that
   * are here, in parts of one block each. The files of finer ones go into
   * `files`. With `log`, the x of the parts are logarithms.
   */
  parts(column, x0, x1, pixels, log, files) {
    if (!this.length) return [];
    let level = this.coarsest;
    let range;
    if (this.free) {
      range = [0, this.length - 1];
    } else {
      range = this.#range(level, x0, x1, [0, this.levels[level].length], files);
      if (!range) return [];
      for (;;) {
        const next = finer(this.every, level, range[1] - range[0] - 1, pixels);
        if (next < 0) break;
        const within = this.#below(range, level, next);
        const { x, columns } = this.levels[next];
        const needed = new Set();
        x.missing(within[0], within[1] - 1, needed);
        columns[column].missing(within[0], within[1] - 1, needed);
        if (needed.size) {
          needed.forEach((file) => files.add(file));
          break;
        }
        range = this.#range(next, x0, x1, within, files);
        level = next;
      }
    }
    const { x, columns } = this.levels[level];
    const parts = [];
    for (let b = Math.floor(range[0] / BLOCK); b * BLOCK <= range[1]; b++) {
      const xs = x.block(b);
      const ys = columns[column].block(b);
      if (!xs || !ys) continue;
      parts.push({
        x: log ? logarithms(xs) : xs,
        y: ys,
        from: Math.max(0, range[0] - b * BLOCK),
        to: Math.min(xs.length - 1, range[1] - b * BLOCK),
        pairs: level > 0,
      });
    }
    return parts;
  }

  /**
   * The index of the first sample that is not before `x`, or `length`.
   * Undefined, and the files in `files`, while its block is not here.
   */
  locate(x, files) {
    let within = [0, this.levels[this.coarsest].length];
    for (let level = this.coarsest; ; level = 0) {
      const range = this.#range(level, x, x, within, files);
      if (!range) return undefined;
      if (level === 0) {
        const last = this.levels[0].x.value(range[1]);
        if (last === undefined) return this.levels[0].x.missing(range[1], range[1], files);
        return (this.falling ? last > x : last < x) ? range[1] + 1 : range[1];
      }
      within = this.#below(range, level, 0);
    }
  }

  /** The value of a column at `x`: a number, NaN outside, or undefined while it loads. */
  read(column, x, { log = false, hold = false } = {}, files) {
    if (!this.length) return NaN;
    if (this.free) return this.#crossings(column, x, log);
    const i = this.locate(x, files);
    if (i === undefined) return undefined;
    const { x: xs, columns } = this.levels[0];
    const ys = columns[column];
    ys.missing(Math.max(0, i - 1), Math.min(this.length - 1, i), files);
    xs.missing(Math.max(0, i - 1), Math.min(this.length - 1, i), files);
    if (i === this.length) return NaN;
    const [x1, y1] = [xs.value(i), ys.value(i)];
    if (x1 === undefined || y1 === undefined) return undefined;
    if (x1 === x) return y1;
    if (i === 0) return NaN;
    const [x0, y0] = [xs.value(i - 1), ys.value(i - 1)];
    if (x0 === undefined || y0 === undefined) return undefined;
    return hold ? y0 : between(x0, y0, x1, y1, x, log);
  }

  /** Every value that a loop has at `x`, a few at most. */
  #crossings(column, x, log) {
    const out = [];
    let [x0, y0] = [NaN, NaN];
    for (let b = 0; b * BLOCK < this.length; b++) {
      const xs = this.levels[0].x.block(b);
      const ys = this.levels[0].columns[column].block(b);
      if (!xs || !ys) return undefined;
      for (let i = 0; i < xs.length && out.length < 4; i++) {
        if ((x0 <= x && xs[i] > x) || (x0 >= x && xs[i] < x)) {
          out.push(between(x0, y0, xs[i], ys[i], x, log));
        }
        x0 = xs[i];
        y0 = ys[i];
      }
    }
    return out;
  }

  /** How far apart the samples around `x` are, as well as it is known. */
  spacing(x) {
    if (this.free || this.length < 6) return 0;
    const none = new Set();
    const top = this.coarsest;
    const around = this.#range(top, x, x, [0, this.levels[top].length], none);
    if (!around) return 0;
    for (const [level, { x: xs, every, length }] of this.levels.entries()) {
      const range = level === top ? around : this.#range(level, x, x, this.#below(around, top, level), none);
      if (!range) continue;
      const from = Math.max(0, range[0] - 1);
      const to = Math.min(length - 1, range[1] + 1);
      const [a, b] = [xs.value(from), xs.value(to)];
      if (a !== undefined && b !== undefined && to > from) {
        return Math.abs(b - a) / (to - from) / every;
      }
    }
    return 0;
  }
}

function between(x0, y0, x1, y1, x, log) {
  const part = log ? Math.log10(x / x0) / Math.log10(x1 / x0) : (x - x0) / (x1 - x0);
  return y0 + (y1 - y0) * part;
}

// Curves as columns of pixels. However many samples a curve has, a graph shows
// one lowest and one highest value in each column, so that is what is drawn
// and what the vertical axis fits.

/**
 * The lowest and highest value in each of `width` columns, in the curve's own
 * unit. A column that the curve does not reach holds Infinity and -Infinity.
 *
 * `left` is the position at the left edge and `scale` the columns per unit of
 * position. `hold` keeps each value until the next sample.
 */
export function spans(parts, left, scale, width, hold = false) {
  const low = new Float64Array(width).fill(Infinity);
  const high = new Float64Array(width).fill(-Infinity);

  const take = (column, a, b) => {
    if (a < low[column]) low[column] = a;
    if (a > high[column]) high[column] = a;
    if (b < low[column]) low[column] = b;
    if (b > high[column]) high[column] = b;
  };
  const last = width - 1;
  /** A straight line between two points. */
  const line = (x0, y0, x1, y1) => {
    if (x0 > x1) return line(x1, y1, x0, y0);
    if (x1 < 0 || x0 > width) return;
    const first = Math.floor(x0);
    const end = Math.floor(x1);
    if (first === end) return take(Math.min(first, last), y0, y1);
    const slope = (y1 - y0) / (x1 - x0);
    for (let c = Math.max(0, first); c <= end && c <= last; c++) {
      take(c, c === first ? y0 : y0 + slope * (c - x0), c === end ? y1 : y0 + slope * (c + 1 - x0));
    }
  };
  /** Everything between two positions, from a coarser copy. */
  const band = (x0, x1, a, b) => {
    const [from, to] = x0 < x1 ? [x0, x1] : [x1, x0];
    if (to < 0 || from > width) return;
    for (let c = Math.max(0, Math.floor(from)); c <= to && c <= last; c++) take(c, a, b);
  };

  // The sample before, or a gap.
  let [px, py] = [NaN, NaN];
  // The group before, when the values are pairs.
  let [plow, phigh] = [NaN, NaN];
  let alone = false;
  for (const { x, y, from, to, pairs } of parts) {
    if (pairs) {
      for (let i = from; i <= to; i++) {
        const at = (x[i] - left) * scale;
        if (plow === plow && at === at) band(px, at, plow, phigh);
        [px, plow, phigh] = [at, y[2 * i], y[2 * i + 1]];
      }
      continue;
    }
    for (let i = from; i <= to; i++) {
      const at = (x[i] - left) * scale;
      const value = y[i];
      if (!(value - value === 0) || !(at - at === 0)) {
        // Infinite or missing. A sample between two gaps still shows as a point.
        if (alone && px >= 0 && px <= width) take(Math.min(Math.floor(px), last), py, py);
        px = NaN;
        alone = false;
        continue;
      }
      if (px === px) {
        const before = px | 0;
        const column = at | 0;
        if (hold) {
          line(px, py, at, py);
          line(at, py, at, value);
        } else if (column - before === 1 && px >= 0 && column < width) {
          // Most steps of a curve go to the next column.
          const between = py + ((value - py) * (column - px)) / (at - px);
          take(before, py, between);
          take(column, between, value);
        } else {
          line(px, py, at, value);
        }
        alone = false;
      } else {
        alone = true;
      }
      px = at;
      py = value;
      // Samples that share a column need only the lowest and the highest of them.
      if (!(at >= 0 && at < width)) continue;
      const column = at | 0;
      let [least, most] = [value, value];
      let end = i;
      while (end < to) {
        const next = (x[end + 1] - left) * scale;
        const height = y[end + 1];
        if ((next | 0) !== column || !(next >= 0) || !(height - height === 0)) break;
        end++;
        px = next;
        py = height;
        if (height < least) least = height;
        if (height > most) most = height;
      }
      if (end > i) {
        take(column, least, most);
        alone = false;
        i = end;
      }
    }
  }
  if (alone && px >= 0 && px <= width) take(Math.min(Math.floor(px), last), py, py);
  if (plow === plow && px <= width) band(px, px, plow, phigh);
  return { low, high };
}

/** The lowest and highest finite value of several sets of columns. */
export function extent(sets, positive = false) {
  let [a, b] = [Infinity, -Infinity];
  for (const { low, high } of sets) {
    for (let c = 0; c < low.length; c++) {
      if (low[c] < a && (!positive || low[c] > 0)) a = low[c];
      if (high[c] > b) b = high[c];
    }
  }
  return [a, b];
}

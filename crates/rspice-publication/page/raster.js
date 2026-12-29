// Draws curves from their columns, straight into pixels. A canvas needs about
// 180 ms to stroke 200 curves of 4,000 samples. This needs about 10 ms, so a
// crowded graph still follows the pointer.

// The pixels column after column, because a curve is drawn column by column.
let pixels = new Uint32Array(0);
let picture = null;
let smooth = true;
const sheet = document.createElement('canvas');
// The heights of the curve, with room on both sides for the width of the pen.
let top = new Float64Array(0);
let bottom = new Float64Array(0);

/** Starts an empty picture. In a crowd of curves the smooth edges of steep ones are left out. */
export function begin(width, height, crowd) {
  smooth = !crowd;
  if (picture?.width !== width || picture.height !== height) {
    sheet.width = width;
    sheet.height = height;
    picture = new ImageData(width, height);
    pixels = new Uint32Array(width * height);
  } else {
    pixels.fill(0);
  }
}

/** Puts the picture on a canvas whose unit is one device pixel. */
export function finish(context, x, y) {
  const { width, height } = picture;
  const rows = new Uint32Array(picture.data.buffer);
  // In strips of a few rows, so that both sides stay in the processor's cache.
  for (let first = 0; first < height; first += 16) {
    const end = Math.min(height, first + 16);
    for (let column = 0; column < width; column++) {
      for (let row = first, from = column * height + first, to = first * width + column; row < end; row++, from++, to += width) rows[to] = pixels[from];
    }
  }
  sheet.getContext('2d').putImageData(picture, 0, 0);
  context.drawImage(sheet, x, y);
}

/** A share of a pixel that no eye can tell from all of it. */
const SOLID = 0.996;

/** Lays a colour with `cover` from 0 to 1 over one pixel. */
function blend(index, rgb, cover) {
  const under = pixels[index];
  const below = under >>> 24;
  if (cover >= SOLID) {
    pixels[index] = rgb | 0xff000000;
  } else if (below === 0) {
    pixels[index] = rgb | ((cover * 255 + 0.5) << 24);
  } else {
    const alpha = below === 255 ? 1 : cover + (below / 255) * (1 - cover);
    const part = cover / alpha;
    const r = under & 255;
    const g = (under >>> 8) & 255;
    const b = (under >>> 16) & 255;
    pixels[index] =
      (r + ((rgb & 255) - r) * part + 0.5) |
      ((g + (((rgb >>> 8) & 255) - g) * part + 0.5) << 8) |
      ((b + (((rgb >>> 16) & 255) - b) * part + 0.5) << 16) |
      ((alpha * 255 + 0.5) << 24);
  }
}

/** Colours one column from `from` to `to`, partly where it ends inside a pixel. */
function fill(column, from, to, rgb, cover) {
  const { height } = picture;
  if (!(to > 0 && from < height)) return;
  const start = column * height;
  let first = Math.floor(from);
  let last = Math.ceil(to) - 1;
  if (first === last) {
    blend(start + first, rgb, (to - from) * cover);
    return;
  }
  if (first < 0) first = 0;
  else if (first < from) blend(start + first++, rgb, (first - from) * cover);
  if (last >= height) last = height - 1;
  else if (last + 1 > to) blend(start + last, rgb, (to - last--) * cover);
  const solid = rgb | 0xff000000;
  for (let index = start + first; index <= start + last; index++) {
    if (cover >= SOLID) pixels[index] = solid;
    else blend(index, rgb, cover);
  }
}

/** Beyond every height. A column without the curve reaches from here to minus this. */
const NOWHERE = 1e7;

/**
 * Draws one curve. `place` turns a value into a height in pixels, `thick` is
 * the line width in pixels, and `dash` holds lengths drawn and left out.
 */
export function draw({ low, high }, place, colour, thick, alpha = 1, dash = null) {
  const width = low.length;
  const rgb = colour[0] | (colour[1] << 8) | (colour[2] << 16);
  const half = thick / 2;
  // The pen is a disc, so a neighbour's part of the curve reaches this column too:
  // fully while the disc covers the column, and with a paler edge where it ends.
  const reach = Math.max(0, Math.floor(half - 0.5));
  const edge = smooth ? half - 0.5 - reach : 0;
  const drop = Array.from({ length: reach + 1 }, (_, k) => Math.sqrt(half * half - k * k));
  const side = reach + 1;
  if (top.length < width + 2 * side) {
    top = new Float64Array(width + 2 * side);
    bottom = new Float64Array(width + 2 * side);
  }
  top.fill(NOWHERE);
  bottom.fill(-NOWHERE);
  for (let c = 0; c < width; c++) {
    if (low[c] > high[c]) continue;
    // Far outside the graph, a curve only has to stay outside.
    const a = place(high[c]);
    const b = place(low[c]);
    top[c + side] = a < -1e6 ? -1e6 : a > 1e6 ? 1e6 : a;
    bottom[c + side] = b < -1e6 ? -1e6 : b > 1e6 ? 1e6 : b;
  }
  const period = dash?.reduce((sum, length) => sum + length, 0) || 0;
  let along = 0;
  for (let c = 0; c < width; c++) {
    const i = c + side;
    let a = top[i] - half;
    let b = bottom[i] + half;
    for (let k = 1; k <= reach; k++) {
      a = Math.min(a, top[i - k] - drop[k], top[i + k] - drop[k]);
      b = Math.max(b, bottom[i - k] + drop[k], bottom[i + k] + drop[k]);
    }
    if (period) {
      if (bottom[i] >= top[i]) along += Math.max(1, bottom[i] - top[i]);
      let at = along % period;
      let on = true;
      for (let k = 0; k < dash.length && at >= dash[k]; k++) {
        at -= dash[k];
        on = !on;
      }
      if (!on) continue;
    }
    if (b >= a) fill(c, a, b, rgb, alpha);
    if (edge <= 0) continue;
    const from = top[i - side] < top[i + side] ? top[i - side] : top[i + side];
    const to = bottom[i - side] > bottom[i + side] ? bottom[i - side] : bottom[i + side];
    if (to < from) continue;
    if (b < a) fill(c, from, to, rgb, alpha * edge);
    else {
      if (from < a) fill(c, from, to < a ? to : a, rgb, alpha * edge);
      if (to > b) fill(c, from > b ? from : b, to, rgb, alpha * edge);
    }
  }
}

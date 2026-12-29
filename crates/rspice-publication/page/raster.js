// Draws curves from their columns, straight into pixels. A canvas needs about
// 180 ms to stroke 200 curves of 4,000 samples. This needs about 10 ms, so a
// crowded graph still follows the pointer.

let pixels = new Uint32Array(0);
let picture = null;
const sheet = document.createElement('canvas');
let top = new Float32Array(0);
let bottom = new Float32Array(0);

/** Starts an empty picture. */
export function begin(width, height) {
  if (sheet.width !== width || sheet.height !== height || !picture) {
    sheet.width = width;
    sheet.height = height;
    picture = new ImageData(width, height);
    pixels = new Uint32Array(picture.data.buffer);
    top = new Float32Array(width);
    bottom = new Float32Array(width);
  } else {
    pixels.fill(0);
  }
}

/** Puts the picture on a canvas whose unit is one device pixel. */
export function finish(context, x, y) {
  sheet.getContext('2d').putImageData(picture, 0, 0);
  context.drawImage(sheet, x, y);
}

/** Lays a colour with `cover` from 0 to 1 over one pixel. */
function blend(index, rgb, cover) {
  const under = pixels[index];
  if (cover >= 0.996) {
    pixels[index] = rgb | 0xff000000;
    return;
  }
  const below = (under >>> 24) / 255;
  if (!below) {
    pixels[index] = rgb | (Math.round(cover * 255) << 24);
    return;
  }
  const alpha = cover + below * (1 - cover);
  const part = cover / alpha;
  const mix = (shift) => {
    const a = (under >>> shift) & 255;
    return Math.round(a + (((rgb >>> shift) & 255) - a) * part) << shift;
  };
  pixels[index] = mix(0) | mix(8) | mix(16) | (Math.round(alpha * 255) << 24);
}

/** Colours one column from `from` to `to`, partly where it ends inside a pixel. */
function fill(column, from, to, rgb, cover) {
  const { width, height } = picture;
  const first = Math.max(0, Math.floor(from));
  const last = Math.min(height - 1, Math.ceil(to) - 1);
  for (let y = first, index = first * width + column; y <= last; y++, index += width) {
    const part = Math.min(y + 1, to) - Math.max(y, from);
    blend(index, rgb, part >= 1 ? cover : part * cover);
  }
}

/**
 * Draws one curve. `place` turns a value into a height in pixels, `thick` is
 * the line width in pixels, and `dash` holds lengths drawn and left out.
 */
export function draw({ low, high }, place, colour, thick, alpha = 1, dash = null) {
  const width = low.length;
  const { height } = picture;
  const rgb = colour[0] | (colour[1] << 8) | (colour[2] << 16);
  const half = thick / 2;
  for (let c = 0; c < width; c++) {
    if (low[c] > high[c]) {
      top[c] = Infinity;
      bottom[c] = -Infinity;
    } else {
      // Far outside the graph, a curve only has to stay outside.
      top[c] = Math.max(-1e6, Math.min(1e6, place(high[c])));
      bottom[c] = Math.max(-1e6, Math.min(1e6, place(low[c])));
    }
  }
  // The pen is a disc, so a neighbour's part of the curve reaches this column too:
  // fully while the disc covers the column, and with a paler edge where it ends.
  const reach = Math.max(0, Math.floor(half - 0.5));
  const edge = half - 0.5 - reach;
  const drop = Array.from({ length: reach + 1 }, (_, k) => Math.sqrt(half * half - k * k));
  const period = dash?.reduce((sum, length) => sum + length, 0) || 0;
  let along = 0;
  for (let c = 0; c < width; c++) {
    let [a, b] = [top[c] - half, bottom[c] + half];
    for (let k = 1; k <= reach; k++) {
      if (c >= k) {
        a = Math.min(a, top[c - k] - drop[k]);
        b = Math.max(b, bottom[c - k] + drop[k]);
      }
      if (c + k < width) {
        a = Math.min(a, top[c + k] - drop[k]);
        b = Math.max(b, bottom[c + k] + drop[k]);
      }
    }
    if (period) {
      if (bottom[c] >= top[c]) along += Math.max(1, bottom[c] - top[c]);
      let at = along % period;
      let on = true;
      for (const length of dash) {
        if (at < length) break;
        at -= length;
        on = !on;
      }
      if (!on) continue;
    }
    const core = b >= a;
    if (core && b > 0 && a < height) fill(c, a, b, rgb, alpha);
    if (edge <= 0) continue;
    const k = reach + 1;
    const from = Math.min(c >= k ? top[c - k] : Infinity, c + k < width ? top[c + k] : Infinity);
    const to = Math.max(c >= k ? bottom[c - k] : -Infinity, c + k < width ? bottom[c + k] : -Infinity);
    if (!(to >= from)) continue;
    if (!core) fill(c, from, to, rgb, alpha * edge);
    else {
      if (from < a) fill(c, from, Math.min(to, a), rgb, alpha * edge);
      if (to > b) fill(c, Math.max(from, b), to, rgb, alpha * edge);
    }
  }
}

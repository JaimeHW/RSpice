// Curves that each have their own x and y: Smith charts, polar plots, Nyquist
// plots, eye diagrams, one value against another, boxes, and poles and zeros.

import { clear, frames, h } from './dom.js';
import { focus, lights, litNet, watch } from './focus.js';
import { minus, round, significant, tickLabels, ticks, withUnit } from './format.js';
import { wheelZoom, zoomKeys } from './hands.js';
import { BLUE, css, ink, shade } from './ink.js';
import { BLOCK, Series } from './series.js';
import { halo } from './strips.js';
import { rootSign } from './roots.js';

const SMALL = '400 11.5px Mono, Plex, Signs';
const clamp = (value, low, high) => Math.max(low, Math.min(high, value));
/** Drawing that takes longer than this waits until the reader stops moving, in ms. */
const SLOW = 12;

const polar = (a, b) =>
  `${significant(Math.hypot(a, b), 4)} ∠ ${minus(((Math.atan2(b, a) * 180) / Math.PI).toFixed(1))}°`;

/** The impedance that belongs to a reflection. */
export function impedance(a, b, reference) {
  const d = (1 - a) ** 2 + b * b;
  return [(reference * (1 - a * a - b * b)) / d, (2 * reference * b) / d];
}

export class Plane {
  /** `content` is a plane of the description, or what `roots.js` makes of poles and zeros. */
  constructor(host, content, view, hooks) {
    view.off ??= new Set();
    Object.assign(this, { host, content, view, hooks });
    this.grid = content.grid ?? 'square';
    this.round = this.grid === 'smith' || this.grid === 'polar';
    this.equal = this.round || content.equal || this.grid === 'unit-circle';
    this.x = content.x ?? {};
    this.y = content.y ?? {};
    this.boxes = content.boxes ?? [];
    this.marks = content.marks ?? [];
    const series = (content.data ?? []).map((data) => new Series(hooks.store, data));
    this.curves = (content.curves ?? []).map((curve, i) => ({
      name: '',
      net: '',
      opacity: 1,
      style: 'line',
      ...curve,
      key: `0.${i}`,
      series: series[curve.data],
      columns: [curve.x, curve.y],
      points: curve.points ?? null,
    }));
    const title = !this.round && !this.y.name;
    this.margin = this.round
      ? { left: 14, right: 14, top: 8, bottom: 8 }
      : { left: 60, right: 16, top: 4, bottom: this.x.name ? 40 : 24 };
    this.title = title ? hooks.title : this.y.name || hooks.title;
    this.hit = null;
    this.ask = frames((all) => this.host.isConnected && this.ready && (all ? this.draw() : this.overlay()));
    this.#build();
    this.stop = watch((what) => what !== 'pointer' && this.ask(true));
    this.resize = new ResizeObserver(() => this.ask(true));
    this.resize.observe(host);
  }

  get signals() {
    return this.curves.filter((curve) => curve.name && !curve.quiet);
  }

  shows(curve) {
    return !this.view.off.has(curve.key);
  }

  #build() {
    const { host, hooks } = this;
    host.classList.add('fg', 'pc');
    this.unitText = h('i');
    this.reading = h('span.rd');
    this.buttons = this.signals.slice(0, 40).map((curve) => {
      const button = h(
        'button.tr',
        { title: `${curve.name}. Click to hide or show it.`, onclick: () => this.toggle(curve) },
        curve.mark ? h('em.mk', { style: { color: css(curve.colour) } }, rootSign(curve.mark)) : h('em', { style: { '--c': css(curve.colour) } }),
        h('span', null, h('bdi', null, curve.name)),
      );
      return { signal: curve, button: lights(button, { net: curve.net }), swatch: button.firstChild };
    });
    this.legend = h('div.lg', null, h('b', { dir: 'auto' }, this.title), this.unitText, ...this.buttons.map((b) => b.button), this.reading);
    this.base = h('canvas');
    this.lines = h('canvas');
    this.window = h('div.pw', null, this.lines);
    this.over = h('canvas.oa');
    this.plot = h('div.pl', null, this.base, this.window, this.over);
    host.replaceChildren(h('div.gr', null, this.legend, this.plot));
    host.tabIndex = hooks.embed ? -1 : 0;
    host.setAttribute('role', 'group');
    const names = this.signals.map((curve) => curve.name).join(', ');
    host.setAttribute('aria-label', `${hooks.title}. ${names && `${names}. `}Plus and minus zoom, 0 fits.`);
    this.#hands();
    if (!hooks.embed) zoomKeys(host, this);
  }

  async start() {
    const columns = new Map();
    for (const { series, columns: used } of this.curves) {
      if (!series) continue;
      if (!columns.has(series)) columns.set(series, new Set());
      used.forEach((column) => columns.get(series).add(column));
    }
    await Promise.all([
      ...[...columns].map(([series, used]) => series.openAll(used)),
      document.fonts.ready,
    ]);
    if (this.ended) return;
    for (const curve of this.curves) {
      const { series } = curve;
      if (!series) continue;
      const level = series.levels[0];
      const blocks = Array.from({ length: Math.ceil(series.length / BLOCK) }, (_, i) => i);
      // The view has to keep its numbers, because every point is drawn.
      curve.points = blocks.map((b) => ({
        p: level.x.block(b),
        x: level.columns[curve.columns[0]].block(b),
        y: level.columns[curve.columns[1]].block(b),
      }));
    }
    this.ready = true;
    this.draw();
  }

  toggle(curve) {
    const { off } = this.view;
    if (!off.delete(curve.key)) off.add(curve.key);
    this.ask(true);
    this.hooks.changed();
  }

  // -------------------------------------------------------------- the window

  /** All that is shown, or what the author chose to show first. */
  #whole(everything) {
    if (this.grid === 'smith') return [-1.12, 1.12, -1.12, 1.12];
    const { range: across } = this.x;
    const { range: up } = this.y;
    let [a, b, c, d] = [Infinity, -Infinity, Infinity, -Infinity];
    const take = (x, y) => {
      if (!isFinite(x) || !isFinite(y)) return;
      if (x < a) a = x;
      if (x > b) b = x;
      if (y < c) c = y;
      if (y > d) d = y;
    };
    for (const curve of this.curves) {
      if (!this.shows(curve)) continue;
      for (const { x, y } of curve.points ?? []) for (let i = 0; i < x.length; i++) take(x[i], y[i]);
    }
    this.boxes.forEach(({ at, outside = [] }, i) => {
      for (const v of [...at, ...outside]) {
        take(i - 0.6, v);
        take(i + 0.6, v);
      }
    });
    for (const mask of this.content.masks ?? []) mask.forEach(([x, y]) => take(x, y));
    for (const { at } of this.marks) take(...at);
    for (const point of this.content.keep ?? []) take(...point);
    if (a > b) [a, b, c, d] = [0, 1, 0, 1];
    if (this.grid === 'polar') {
      const reach = Math.max(...[a, b, c, d].map(Math.abs)) * 1.12 || 1;
      return [-reach, reach, -reach, reach];
    }
    const across0 = (b - a || Math.abs(b) || 1) * 0.07;
    const up0 = (d - c || Math.abs(d) || 1) * 0.1;
    const all = [
      ...(this.boxes.length ? [a, b] : [a - across0, b + across0]),
      c - up0,
      d + up0,
    ];
    return everything ? all : [...(across ?? all.slice(0, 2)), ...(up ?? all.slice(2))];
  }

  /** The window as it fits the pane, with equal units where the plot asks for them. */
  #settle() {
    let [a, b, c, d] = this.view.plane ?? this.#whole();
    const { left, right, top, bottom } = this.margin;
    const w = this.width - left - right;
    const tall = this.height - top - bottom;
    if (this.equal && w > 0 && tall > 0) {
      const scale = Math.max((b - a) / w, (d - c) / tall);
      const [x, y] = [(a + b) / 2, (c + d) / 2];
      [a, b, c, d] = [x - (scale * w) / 2, x + (scale * w) / 2, y - (scale * tall) / 2, y + (scale * tall) / 2];
    }
    this.shown = [a, b, c, d];
  }

  across(x) {
    const [a, b] = this.shown;
    return this.margin.left + ((x - a) / (b - a)) * (this.width - this.margin.left - this.margin.right);
  }

  up(y) {
    const [, , c, d] = this.shown;
    return this.height - this.margin.bottom - ((y - c) / (d - c)) * (this.height - this.margin.top - this.margin.bottom);
  }

  #under([px, py]) {
    const [a, b, c, d] = this.shown;
    const { left, right, top, bottom } = this.margin;
    return [
      a + ((px - left) / (this.width - left - right)) * (b - a),
      c + ((this.height - bottom - py) / (this.height - top - bottom)) * (d - c),
    ];
  }

  #zoomAt(pixel, factor) {
    const [x, y] = this.#under(pixel);
    const [a, b, c, d] = this.shown;
    const wide = this.boxes.length ? 1 : factor;
    const next = [x - (x - a) * wide, x + (b - x) * wide, y - (y - c) * factor, y + (d - y) * factor];
    const all = this.#whole(true);
    if (next[3] - next[2] < (all[3] - all[2]) * 1e-6) return;
    const out = factor > 1 && next[3] - next[2] >= (all[3] - all[2]) * 1.02 && next[1] - next[0] >= (all[1] - all[0]) * 1.02;
    this.look(out ? null : next);
  }

  look(plane) {
    this.view.plane = plane;
    this.ask(true);
    this.hooks.changed();
  }

  zoom(factor) {
    const { left, right, top, bottom } = this.margin;
    const middle = [(left + this.width - right) / 2, (top + this.height - bottom) / 2];
    this.#zoomAt(middle, factor < 1 ? 0.6 : 1 / 0.6);
  }

  fit() {
    this.look(null);
  }

  // ------------------------------------------------------------- the drawing

  draw(ratio = devicePixelRatio || 1) {
    this.ratio = ratio;
    this.width = this.plot.clientWidth;
    this.height = this.plot.clientHeight;
    if (this.width < 40 || this.height < 40) return;
    this.#settle();
    const g = clear(this.base, this.width, this.height, ratio);
    g.font = SMALL;
    g.lineJoin = 'round';
    if (this.grid === 'smith') this.#smith(g);
    else if (this.grid === 'polar') this.#polar(g);
    else this.#square(g);
    this.#lines(ratio);
    this.overlay();
  }

  /**
   * The curves have a canvas of their own. When they take long to draw, it
   * moves and stretches with the window, and is drawn again when it rests.
   */
  #lines(ratio) {
    const { left, right, top, bottom } = this.margin;
    const [w, tall] = [this.width - left - right, this.height - top - bottom];
    Object.assign(this.window.style, { left: `${left}px`, top: `${top}px`, width: `${w}px`, height: `${tall}px` });
    const same = this.drawn && this.drawn.w === w && this.drawn.tall === tall && this.drawn.paper === ink.paper;
    clearTimeout(this.rest);
    if (same && this.cost > SLOW && ratio === this.drawn.ratio && performance.now() - this.drawn.when < 400) {
      const [a, b, c, d] = this.drawn.shown;
      const x = this.across(a) - left;
      const y = this.up(d) - top;
      const sx = (this.across(b) - this.across(a)) / w;
      const sy = (this.up(c) - this.up(d)) / tall;
      this.lines.style.transform = `translate(${x}px, ${y}px) scale(${sx}, ${sy})`;
      this.drawn.when = performance.now();
      this.rest = setTimeout(() => {
        this.drawn = null;
        this.ask(true);
      }, 120);
      return;
    }
    const began = performance.now();
    const g = clear(this.lines, w, tall, ratio);
    this.lines.style.transform = '';
    g.translate(-left, -top);
    this.#paint(g);
    // Reading a pixel makes the browser finish, so the time is the whole time.
    if (this.count > 20_000) g.getImageData(0, 0, 1, 1);
    this.cost = performance.now() - began;
    this.drawn = { shown: this.shown, w, tall, ratio, paper: ink.paper, when: performance.now() };
  }

  #circle(g, x, y, radius, colour, width = 1) {
    g.beginPath();
    g.arc(this.across(x), this.up(y), Math.abs(this.across(x + radius) - this.across(x)), 0, 7);
    g.strokeStyle = colour;
    g.lineWidth = width;
    g.stroke();
  }

  #line(g, x0, y0, x1, y1, colour, width = 1) {
    g.beginPath();
    g.moveTo(x0, y0);
    g.lineTo(x1, y1);
    g.strokeStyle = colour;
    g.lineWidth = width;
    g.stroke();
  }

  #smith(g) {
    const reference = this.content.reference ?? 1;
    const X = (x) => this.across(x);
    const Y = (y) => this.up(y);
    g.save();
    g.beginPath();
    g.arc(X(0), Y(0), X(1) - X(0), 0, 7);
    g.clip();
    for (const r of [0.2, 0.5, 1, 2, 5]) this.#circle(g, r / (1 + r), 0, 1 / (1 + r), ink.grid);
    for (const x of [0.2, 0.5, 1, 2, 5]) {
      this.#circle(g, 1, 1 / x, 1 / x, ink.grid);
      this.#circle(g, 1, -1 / x, 1 / x, ink.grid);
    }
    this.#line(g, X(-1), Y(0), X(1), Y(0), ink.frame);
    g.restore();
    this.#circle(g, 0, 0, 1, ink.frame, 1.2);
    g.fillStyle = ink.axis;
    g.textAlign = 'center';
    const say = (part) => minus(String(+(part * reference).toPrecision(3)));
    for (const r of [0, 0.2, 0.5, 1, 2, 5]) g.fillText(say(r), X((r - 1) / (r + 1)) + (r ? 0 : 13), Y(0) + 14);
    for (const x of [0.5, 1, 2]) {
      const angle = 2 * Math.atan(1 / x);
      const [c, s] = [Math.cos(angle), Math.sin(angle)];
      g.fillText(`+j${say(x)}`, X(c * 1.07), Y(s * 1.06) + 4);
      g.fillText(`−j${say(x)}`, X(c * 1.07), Y(-s * 1.06) + 4);
    }
    this.unitText.textContent = '';
  }

  #polar(g) {
    const [a, b, c, d] = this.shown;
    const [, step = 1] = ticks(0, (Math.min(b - a, d - c) / 2) * 0.95, 4);
    // The rings end where the curves do, and only those in the window are drawn.
    const far = Math.floor((this.#whole(true)[3] * 0.95) / step) * step || step;
    const near = Math.hypot(Math.max(a, 0, -b), Math.max(c, 0, -d));
    const reach = Math.min(far, Math.hypot(Math.max(-a, b), Math.max(-c, d)));
    const rings = [];
    for (let i = Math.max(1, Math.ceil(near / step)); i * step <= reach * 1.000001; i++) rings.push(i * step);
    const X = (x) => this.across(x);
    const Y = (y) => this.up(y);
    rings.forEach((v) => this.#circle(g, 0, 0, v, ink.grid));
    const { labels } = tickLabels(rings.length ? rings : [1]);
    for (let angle = 0; angle < 360; angle += 30) {
      const [c, s] = [Math.cos((angle * Math.PI) / 180), Math.sin((angle * Math.PI) / 180)];
      this.#line(g, X(0), Y(0), X(far * c), Y(far * s), ink.grid);
      if (angle === 90) continue;
      g.fillStyle = ink.axis;
      g.textAlign = 'center';
      g.fillText(`${minus(String(angle > 180 ? angle - 360 : angle))}°`, X(far * 1.08 * c), Y(far * 1.07 * s) + 4);
    }
    g.fillStyle = ink.axis;
    g.textAlign = 'left';
    rings.forEach((v, i) => g.fillText(labels[i], X(v * Math.cos(1.31)) + 4, Y(v * Math.sin(1.31)) + 4));
    this.unitText.textContent = '';
  }

  #square(g) {
    const [a, b, c, d] = this.shown;
    const { left, right, top, bottom } = this.margin;
    const [end, floor] = [this.width - right, this.height - bottom];
    const X = (x) => this.across(x);
    const Y = (y) => this.up(y);
    const { scale } = this.content;
    const across = Math.max(3, Math.floor((end - left) / 92));
    const upward = Math.max(2, Math.floor((floor - top) / 36));
    const named = (values, unit) => (scale ? { labels: values.map(scale.label), unit: '' } : tickLabels(values.length ? values : [0], unit));
    const ys = scale ? scale.ticks(c, d, upward) : ticks(c, d, upward);
    const yn = named(ys, this.y.unit);
    this.unitText.textContent = yn.unit;
    if (scale) {
      // One pale line for each decade.
      for (let v = Math.ceil(a); v <= b; v++) this.#line(g, X(v), top, X(v), floor, ink.fine);
      for (let v = Math.ceil(c); v <= d; v++) this.#line(g, left, Y(v), end, Y(v), ink.fine);
    }
    ys.forEach((v, i) => {
      this.#line(g, left, Y(v), end, Y(v), v === 0 ? ink.frame : ink.grid);
      g.fillStyle = ink.axis;
      g.textAlign = 'right';
      g.fillText(yn.labels[i], left - 9, Math.max(11, Y(v) + 4));
    });
    g.textAlign = 'center';
    if (this.boxes.length) {
      this.boxes.forEach((box, i) => {
        g.fillStyle = ink.axis;
        g.fillText(box.name, X(i), floor + 16);
      });
    } else {
      const xs = scale ? scale.ticks(a, b, across) : ticks(a, b, across);
      const xn = named(xs, this.x.unit);
      xs.forEach((v, i) => {
        this.#line(g, X(v), top, X(v), floor, v === 0 ? ink.frame : ink.grid);
        const text = xn.labels[i] + (xn.unit ? ` ${xn.unit}` : '');
        g.fillStyle = ink.axis;
        g.fillText(text, Math.min(this.width - g.measureText(text).width / 2 - 2, X(v)), floor + 16);
      });
    }
    g.strokeStyle = ink.frame;
    g.lineWidth = 1;
    g.strokeRect(left, top, end - left, floor - top);
    if (this.x.name) {
      g.font = '400 12px Plex, Signs';
      g.fillStyle = ink.axis;
      g.textAlign = 'center';
      g.fillText(this.x.name, (left + end) / 2, floor + 33);
      g.font = SMALL;
    }
  }

  /** Masks, boxes and curves. */
  #paint(g) {
    const X = (x) => this.across(x);
    const Y = (y) => this.up(y);
    g.lineJoin = 'round';
    if (this.grid === 'unit-circle') this.#circle(g, 0, 0, 1, ink.frame, 1.2);
    for (const mask of this.content.masks ?? []) {
      g.beginPath();
      mask.forEach(([x, y]) => g.lineTo(X(x), Y(y)));
      g.closePath();
      g.globalAlpha = 0.25;
      g.fillStyle = ink.limit;
      g.fill();
      g.globalAlpha = 1;
      g.strokeStyle = ink.limit;
      g.lineWidth = 1.2;
      g.stroke();
    }
    this.boxes.forEach((box, i) => {
      const half = Math.min(46, (X(1) - X(0)) * 0.32);
      const x = X(i);
      const at = box.at.map(Y);
      const colour = css(shade(BLUE));
      this.#line(g, x, at[0], x, at[1], colour, 1.4);
      this.#line(g, x, at[3], x, at[4], colour, 1.4);
      this.#line(g, x - half / 2, at[0], x + half / 2, at[0], colour, 1.4);
      this.#line(g, x - half / 2, at[4], x + half / 2, at[4], colour, 1.4);
      g.fillStyle = ink.box;
      g.fillRect(x - half, at[3], half * 2, at[1] - at[3]);
      g.strokeStyle = colour;
      g.lineWidth = 1.4;
      g.strokeRect(x - half, at[3], half * 2, at[1] - at[3]);
      this.#line(g, x - half, at[2], x + half, at[2], ink.text, 2);
      g.fillStyle = colour;
      for (const v of box.outside ?? []) {
        g.beginPath();
        g.arc(x, Y(v), 2.4, 0, 7);
        g.fill();
      }
    });
    const net = litNet();
    const shown = this.curves.filter((curve) => this.shows(curve));
    const dim = net && shown.some((curve) => curve.net === net);
    this.count = 0;
    for (const curve of shown) {
      const lit = dim && curve.net === net;
      g.strokeStyle = g.fillStyle = css(shade(curve.colour));
      g.globalAlpha = curve.opacity * (dim && !lit ? 0.25 : 1);
      // The many passes of an eye diagram are thinner than a curve of its own.
      g.lineWidth = lit ? 2.8 : curve.opacity < 1 ? 1.1 : 1.8;
      if (curve.mark) this.#roots(g, curve);
      else if (curve.style === 'dots') this.#dots(g, curve);
      else this.#curve(g, curve);
      g.globalAlpha = 1;
    }
  }

  #curve(g, curve) {
    const [a, , , d] = this.shown;
    const [left, top] = [this.margin.left, this.margin.top];
    const kx = this.across(a + 1) - this.across(a);
    const ky = this.up(d) - this.up(d - 1);
    let [px, py] = [NaN, NaN];
    g.beginPath();
    for (const { x, y } of curve.points) {
      this.count += x.length;
      for (let i = 0; i < x.length; i++) {
        const [qx, qy] = [left + (x[i] - a) * kx, top + (y[i] - d) * ky];
        if (!isFinite(qx) || !isFinite(qy)) {
          // Passes of an eye diagram are drawn one by one, so it is brighter where many meet.
          if (px === px && curve.opacity < 1) {
            g.stroke();
            g.beginPath();
          }
          px = NaN;
          continue;
        }
        if (px === px) {
          if (Math.abs(qx - px) + Math.abs(qy - py) < 0.4) continue;
          g.lineTo(qx, qy);
        } else g.moveTo(qx, qy);
        px = qx;
        py = qy;
      }
    }
    g.stroke();
  }

  #dots(g, curve) {
    const many = this.count > 5_000 || curve.points.reduce((sum, { x }) => sum + x.length, 0) > 5_000;
    for (const { x, y } of curve.points) {
      this.count += x.length;
      if (!many) g.beginPath();
      for (let i = 0; i < x.length; i++) {
        const [px, py] = [this.across(x[i]), this.up(y[i])];
        if (many) g.fillRect(px - 1, py - 1, 2, 2);
        else if (isFinite(px + py)) {
          g.moveTo(px + 3, py);
          g.arc(px, py, 3, 0, 7);
        }
      }
      if (!many) g.fill();
    }
  }

  /** Crosses, circles or dots, with how often a root is repeated. */
  #roots(g, curve) {
    const [{ x, y }] = curve.points;
    g.lineWidth = 2;
    for (let i = 0; i < x.length; i++) {
      const [px, py] = [this.across(x[i]), this.up(y[i])];
      g.beginPath();
      if (curve.mark === 'cross') {
        g.moveTo(px - 5.5, py - 5.5);
        g.lineTo(px + 5.5, py + 5.5);
        g.moveTo(px + 5.5, py - 5.5);
        g.lineTo(px - 5.5, py + 5.5);
      } else g.arc(px, py, curve.mark === 'dot' ? 3.5 : 5.5, 0, 7);
      if (curve.mark === 'dot') g.fill();
      else g.stroke();
      if (curve.times[i] < 2) continue;
      g.font = '500 12px Mono, Plex, Signs';
      g.textAlign = 'left';
      const colour = g.fillStyle;
      g.fillStyle = ink.text;
      g.fillText(`×${curve.times[i]}`, px + 9, py - 8);
      g.fillStyle = colour;
    }
  }

  /** The point under the pointer, a box being drawn, and the marks. */
  overlay() {
    if (!this.shown) return;
    const g = clear(this.over, this.width, this.height, this.ratio);
    const { left, right, top, bottom } = this.margin;
    for (const mark of this.marks) {
      const [x, y] = [this.across(mark.at[0]), this.up(mark.at[1])];
      if (x < left || x > this.width - right || y < top || y > this.height - bottom) continue;
      const lit = mark.value != null && focus.value === `${this.hooks.result}:${mark.value}`;
      g.beginPath();
      g.arc(x, y, lit ? 5.5 : 4, 0, 7);
      g.fillStyle = ink.back;
      g.fill();
      g.strokeStyle = lit ? ink.a : ink.bus;
      g.lineWidth = 1.6;
      g.stroke();
      const room = x + 24 + mark.text.length * 7 < this.width - right;
      halo(g, mark.text, x + (room ? 11 : -11), y - 8, lit ? ink.a : ink.text, room ? 'left' : 'right');
    }
    for (const { signal, button } of this.buttons) {
      button.classList.toggle('off', !this.shows(signal));
      button.setAttribute('aria-pressed', this.shows(signal));
    }
    if (this.selection) {
      const [a, b, c, d] = this.selection;
      g.fillStyle = '#f2b82422';
      g.strokeStyle = ink.a;
      g.lineWidth = 1;
      g.fillRect(Math.min(a, c), Math.min(b, d), Math.abs(a - c), Math.abs(b - d));
      g.strokeRect(Math.min(a, c), Math.min(b, d), Math.abs(a - c), Math.abs(b - d));
    }
    this.reading.textContent = this.#read(g);
  }

  /** Marks the point under the pointer and says what it is. */
  #read(g) {
    const { hit } = this;
    if (!hit) return this.content.about ?? '';
    if (hit.box != null) {
      const { name, at } = this.boxes[hit.box];
      const say = (v) => withUnit(v, this.y.unit);
      return `${name}: lowest ${say(at[0])}, middle ${say(at[2])}, highest ${say(at[4])}`;
    }
    const curve = this.curves[hit.curve];
    const { p, x, y } = curve.points[hit.part];
    const [vx, vy] = [x[hit.i], y[hit.i]];
    g.beginPath();
    g.arc(this.across(vx), this.up(vy), curve.mark ? 10 : 5, 0, 7);
    g.fillStyle = curve.mark ? '#ffffff1f' : css(shade(curve.colour));
    g.fill();
    g.strokeStyle = ink.text;
    g.lineWidth = 1.6;
    g.stroke();
    const words = [];
    if (this.signals.length > 1 && curve.name) words.push(curve.one ?? curve.name);
    if (curve.point) {
      const { name = '', unit = '' } = curve.point;
      words.push(unit ? withUnit(p[hit.i], unit) : `${name} ${Number.isInteger(p[hit.i]) ? p[hit.i] : significant(p[hit.i], 7)}`.trim());
    }
    if (curve.say) words.push(curve.say(hit.i));
    else if (this.grid === 'square' && !this.content.equal) {
      words.push(withUnit(vx, this.x.unit) + (curve.point ? '' : ','), withUnit(vy, this.y.unit));
    } else {
      words.push(polar(vx, vy));
      if (this.grid === 'smith' && this.content.reference) {
        const [r, reactance] = impedance(vx, vy, this.content.reference);
        words.push(`${withUnit(r, 'Ω', 3)} ${reactance < 0 ? '−' : '+'} j ${withUnit(Math.abs(reactance), 'Ω', 3)}`);
      }
    }
    return words.join('  ');
  }

  /** Marks a point, as when its row in the panel is under the pointer. */
  mark(curve, i) {
    this.hit = curve == null ? null : { curve, part: 0, i };
    this.ask(false);
  }

  // ----------------------------------------------------------- the pointer

  #near([px, py]) {
    if (this.boxes.length) {
      const i = Math.round(this.#under([px, py])[0]);
      return this.boxes[i] ? { box: i } : null;
    }
    const [x, y] = this.#under([px, py]);
    const kx = this.across(1) - this.across(0);
    const ky = this.up(1) - this.up(0);
    let best = 900;
    let hit = null;
    this.curves.forEach((curve, c) => {
      if (!this.shows(curve) || curve.quiet) return;
      curve.points.forEach((part, k) => {
        for (let i = 0; i < part.x.length; i++) {
          const away = ((part.x[i] - x) * kx) ** 2 + ((part.y[i] - y) * ky) ** 2;
          if (away < best) {
            best = away;
            hit = { curve: c, part: k, i };
          }
        }
      });
    });
    return hit;
  }

  #point(at) {
    this.hit = this.ready ? this.#near(at) : null;
    this.hooks.hit?.(this.hit);
    const point = this.hit?.curve != null && this.curves[this.hit.curve];
    this.hooks.at?.(point && point.point ? point.points[this.hit.part].p[this.hit.i] : null);
    this.ask(false);
  }

  #hands() {
    const pad = this.over;
    const { hooks } = this;
    const place = (event) => {
      const box = pad.getBoundingClientRect();
      return [event.clientX - box.left, event.clientY - box.top];
    };
    const fingers = new Map();
    let gap = 0;
    let panning = null;
    const spread = () => {
      const [p, q] = [...fingers.values()];
      return [Math.hypot(p[0] - q[0], p[1] - q[1]), [(p[0] + q[0]) / 2, (p[1] + q[1]) / 2]];
    };
    pad.addEventListener('pointerdown', (event) => {
      if (!this.ready) return;
      const at = place(event);
      if (event.pointerType === 'touch') {
        fingers.set(event.pointerId, at);
        if (fingers.size === 2) [gap] = spread();
        else this.#point(at);
        return;
      }
      if (event.button === 2) return;
      event.preventDefault();
      if (!hooks.embed) this.host.focus({ preventScroll: true });
      pad.setPointerCapture(event.pointerId);
      if (event.shiftKey || event.button === 1 || this.round) panning = { at, shown: [...this.shown] };
      else this.selection = [...at, ...at];
    });
    pad.addEventListener('pointermove', (event) => {
      if (!this.ready) return;
      const at = place(event);
      if (event.pointerType === 'touch') {
        if (!fingers.has(event.pointerId)) return;
        fingers.set(event.pointerId, at);
        if (fingers.size === 2) {
          const [now, middle] = spread();
          if (gap && now) this.#zoomAt(middle, gap / now);
          gap = now;
        } else this.#point(at);
        return;
      }
      if (panning) {
        const [dx, dy] = [panning.at[0] - at[0], panning.at[1] - at[1]];
        if (!panning.moved && Math.hypot(dx, dy) < 3) return;
        panning.moved = true;
        const [a, b, c, d] = panning.shown;
        const { left, right, top, bottom } = this.margin;
        const x = (dx / (this.width - left - right)) * (b - a);
        const y = (-dy / (this.height - top - bottom)) * (d - c);
        this.hit = null;
        this.look([a + x, b + x, c + y, d + y]);
        return;
      }
      if (this.selection) {
        this.selection.splice(2, 2, ...at);
        this.ask(false);
        return;
      }
      this.#point(at);
    });
    const lift = (event) => {
      fingers.delete(event.pointerId);
      panning = null;
      if (this.selection) {
        const [a, b, c, d] = this.selection;
        this.selection = null;
        if (Math.abs(a - c) > 8 && Math.abs(b - d) > 8) {
          const [x0, y0] = this.#under([Math.min(a, c), Math.max(b, d)]);
          const [x1, y1] = this.#under([Math.max(a, c), Math.min(b, d)]);
          this.look([x0, x1, y0, y1]);
        }
      }
      this.ask(false);
    };
    pad.addEventListener('pointerup', lift);
    pad.addEventListener('pointercancel', lift);
    pad.addEventListener('pointerleave', (event) => {
      if (event.pointerType === 'touch' || this.selection || panning) return;
      this.hit = null;
      hooks.hit?.(null);
      hooks.at?.(null);
      this.ask(false);
    });
    pad.addEventListener('dblclick', () => this.fit());
    pad.addEventListener('wheel', (event) => {
      if (!this.ready) return;
      if (hooks.embed && !event.ctrlKey && !event.metaKey) return hooks.hint();
      event.preventDefault();
      this.#zoomAt(place(event), wheelZoom(event));
    }, { passive: false });
  }

  // --------------------------------------------------------------- the rest

  picture() {
    this.cost = 0;
    this.draw(2);
    const canvas = h('canvas');
    const g = clear(canvas, this.width, this.height + 27, 2);
    g.fillStyle = ink.back;
    g.fillRect(0, 0, this.width, this.height + 27);
    g.font = '600 13px Plex, Signs';
    g.fillStyle = ink.text;
    g.fillText(this.title, 12, 18);
    let x = 12 + g.measureText(this.title).width + 20;
    for (const { signal } of this.buttons) {
      if (!this.shows(signal)) continue;
      g.fillStyle = css(shade(signal.colour));
      g.fillRect(x, 12, 13, 3);
      g.fillStyle = ink.text;
      g.font = '400 12.5px Plex, Signs';
      g.fillText(signal.name, x + 19, 18);
      x += 33 + g.measureText(signal.name).width;
    }
    const { left, top } = this.margin;
    g.drawImage(this.base, 0, 27, this.width, this.height);
    g.drawImage(this.lines, left, 27 + top, this.lines.width / 2, this.lines.height / 2);
    g.drawImage(this.over, 0, 27, this.width, this.height);
    this.draw();
    return canvas;
  }

  end() {
    this.ended = true;
    clearTimeout(this.rest);
    this.stop();
    this.resize.disconnect();
  }
}

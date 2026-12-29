// The schematic: moves and zooms at the pointer, and knows its parts and nets.

import { h, svg } from './dom.js';
import { onCanvas, outline } from './drawing.js';
import { focus, light, litNet, watch } from './focus.js';
import { wheelZoom } from './hands.js';

/** Pixels for one grid step at most when the whole sheet is shown. */
const LARGEST = 36;
/** Letters smaller than this many pixels are left out. */
const SMALLEST = 4.8;
const STEP = 1000;

export class Sheet {
  /**
   * `hooks`: `open(block, sheet)` for a click on a block, `part(name)` and
   * `net(name)` for a click on those, `about(net)` for the words in the tip.
   */
  constructor(host, drawing, { top, design, view, embed, hooks }) {
    Object.assign(this, { host, drawing, top, design, view, embed, hooks });
    this.window = null;
    this.tip = h('div.tip', { hidden: true });
    this.notes = [];
    this.#build();
    host.replaceChildren(this.svg, this.tip);
    this.#hands();
    this.stop = watch((what) => (what === 'net' || what === 'pinned' || what === 'part') && this.#light());
    this.resize = new ResizeObserver(() => this.settle());
    this.resize.observe(host);
    this.#light();
  }

  // ------------------------------------------------------------ the drawing

  #build() {
    const [x, y, w, height] = this.drawing.bounds;
    this.svg = svg('svg', {
      role: 'group',
      tabindex: this.embed ? null : 0,
      'aria-label': 'Schematic. The arrow keys move it, plus and minus zoom, 0 fits.',
    });
    // A dot at every grid step, as far as anyone can move the sheet.
    const far = 4 * Math.max(w, height);
    const start = (v) => Math.floor((v - far) / STEP) * STEP - STEP / 2;
    this.grid = svg('g', null,
      svg('defs', null, svg('pattern', { id: 'dots', width: STEP, height: STEP, x: start(x), y: start(y), patternUnits: 'userSpaceOnUse' },
        svg('circle', { cx: STEP / 2, cy: STEP / 2, r: 38 }))),
      svg('rect', { x: start(x), y: start(y), width: w + 2 * far, height: height + 2 * far, fill: 'url(#dots)' }));
    /** Texts by their size, to leave out the ones nobody could read. */
    this.texts = new Map();
    this.parts = new Map();
    this.nets = new Map();
    this.items = new WeakMap();
    const items = svg('g');
    for (const item of this.drawing.items) items.append(this.#item(item));
    this.written = svg('g', { class: 'notes' });
    this.svg.append(this.grid, items, this.written);
  }

  #item(item) {
    const group = svg('g');
    if (item.is === 'other') {
      this.#shapes(group, item);
      return group;
    }
    this.items.set(group, item);
    if (item.is === 'part') {
      const [x, y, width, height] = item.area;
      group.setAttribute('class', 'part');
      group.append(svg('rect', { class: 'area', x, y, width, height }));
      this.#shapes(group, item);
      add(this.parts, this.top.path + item.name, group);
      if (item.opens != null && !this.embed) {
        group.classList.add('opens');
        group.setAttribute('tabindex', 0);
        group.setAttribute('role', 'button');
        group.setAttribute('aria-label', `Open ${item.name}${item.value ? `, ${item.value}` : ''}`);
      }
      return group;
    }
    group.setAttribute('class', 'net');
    this.#shapes(group, item);
    // A wire is thin, so a wider line that nobody sees answers to the pointer.
    const wires = item.shapes.filter((shape) => shape.is === 'path' && shape.width && !shape.filled);
    if (wires.length) group.append(svg('path', { class: 'hit', d: wires.map((shape) => outline(shape.steps)).join('') }));
    add(this.nets, this.design.netName(this.top, item.name), group);
    return group;
  }

  /** Lines of one look share an element, because a large sheet has many of them. */
  #shapes(group, item) {
    const lines = new Map();
    for (const shape of item.shapes) {
      if (shape.is === 'text') {
        group.append(this.#text(shape));
        continue;
      }
      const box = item.opens != null && !shape.filled && shape.ink === 'symbol' && isBox(shape.steps);
      const dash = shape.dash?.join(' ') ?? '';
      const key = `${shape.ink} ${shape.width ?? 0} ${!!shape.filled} ${dash} ${box}`;
      let line = lines.get(key);
      if (!line) {
        line = svg('path', { class: `${shape.ink}${shape.filled ? ' filled' : ''}${box ? ' box' : ''}`, 'stroke-dasharray': dash || null });
        line.style.strokeWidth = shape.width ? `max(${shape.width}px, var(--thin))` : 0;
        lines.set(key, line);
        group.append(line);
      }
      line.setAttribute('d', (line.getAttribute('d') ?? '') + outline(shape.steps));
    }
  }

  #text({ ink = '', at: [x, y], text, size, align = 'start', turn, mono, bold, bar }) {
    const looks = [ink, mono && 'mono', bold && 'bold', bar && 'bar'].filter(Boolean).join(' ');
    const element = svg('text', {
      class: looks,
      x,
      y,
      'font-size': size,
      'text-anchor': align === 'start' ? null : align,
      transform: turn ? `rotate(${turn} ${x} ${y})` : null,
    }, text);
    add(this.texts, size, element);
    return element;
  }

  /** Writes values on the sheet, and lights what they are about. */
  annotate(circuit) {
    this.circuit = circuit;
    this.notes = (circuit?.notes ?? []).filter((note) => note.sheet === this.top.sheet && (note.path ?? '') === this.top.path);
    this.written.replaceChildren(
      ...this.notes.map(({ at: [x, y], align = 'start', text }) => svg('text', { x, y, 'text-anchor': align }, text)),
    );
    const mark = (groups, names = []) => {
      for (const [name, elements] of groups) elements.forEach((element) => element.classList.toggle('marked', names.includes(name)));
    };
    mark(this.parts, circuit?.lit_parts);
    mark(this.nets, circuit?.lit_nets);
  }

  #light() {
    const net = litNet();
    if (net !== this.net) {
      this.nets.get(this.net)?.forEach((element) => element.classList.remove('lit'));
      this.nets.get(net)?.forEach((element) => element.classList.add('lit'));
      this.net = net;
    }
    if (focus.part !== this.part) {
      this.parts.get(this.part)?.forEach((element) => element.classList.remove('lit'));
      this.parts.get(focus.part)?.forEach((element) => element.classList.add('lit'));
      this.part = focus.part;
    }
  }

  // -------------------------------------------------------------- the window

  /** Pixels for one unit. */
  get scale() {
    return this.width / this.window[2];
  }

  #show() {
    const { scale } = this;
    this.svg.setAttribute('viewBox', this.window.join(' '));
    this.svg.style.setProperty('--thin', `${0.75 / scale}px`);
    this.grid.style.display = STEP * scale < 4 ? 'none' : '';
    for (const [size, elements] of this.texts) {
      const display = size * scale < SMALLEST ? 'none' : '';
      if (elements.display === display) continue;
      elements.display = display;
      elements.forEach((element) => (element.style.display = display));
    }
    this.view.window = this.free ? [...this.window] : null;
  }

  /** Keeps the middle of the sheet when the pane changes size. */
  settle() {
    this.width = this.host.clientWidth;
    this.height = this.host.clientHeight;
    if (!this.width || !this.height) return;
    const before = this.view.window;
    if (!before) return this.fit();
    const [x, y] = [before[0] + before[2] / 2, before[1] + before[3] / 2];
    const each = Math.max(before[2] / this.width, before[3] / this.height);
    this.window = [x - (this.width * each) / 2, y - (this.height * each) / 2, this.width * each, this.height * each];
    this.free = true;
    this.#show();
  }

  fit() {
    if (!this.width || !this.height) return;
    // Room for the names that stand at the edge.
    const rim = 600;
    const [x, y, w, tall] = this.drawing.bounds;
    const scale = Math.min(this.width / (w + 2 * rim), this.height / (tall + 2 * rim), LARGEST / STEP);
    const size = [this.width / scale, this.height / scale];
    this.free = false;
    this.window = [x + (w - size[0]) / 2, y + (tall - size[1]) / 2, ...size];
    this.#show();
  }

  /** Zooms at a point that is given in parts of the pane. */
  zoom(factor, across = 0.5, down = 0.5) {
    const [x, y, w, height] = this.window;
    const [next, tall] = [w * factor, height * factor];
    const [, , all, high] = this.drawing.bounds;
    if (next < 4 * STEP || next > Math.max(all, (high * this.width) / this.height) * 4) return;
    this.window = [x + (w - next) * across, y + (height - tall) * down, next, tall];
    this.free = true;
    this.#show();
  }

  #move(across, down) {
    this.window[0] += across * this.window[2];
    this.window[1] += down * this.window[3];
    this.free = true;
    this.#show();
  }

  // ----------------------------------------------------------- the pointer

  #hands() {
    const { svg: pad, host, hooks } = this;
    const place = (event) => {
      const box = pad.getBoundingClientRect();
      return [(event.clientX - box.left) / box.width, (event.clientY - box.top) / box.height];
    };
    const fingers = new Map();
    let gap = 0;
    let moved = 0;
    pad.addEventListener('pointerdown', (event) => {
      if (event.button) return;
      fingers.set(event.pointerId, place(event));
      if (fingers.size === 1) moved = 0;
      else gap = spread(fingers);
    });
    pad.addEventListener('pointermove', (event) => {
      if (!fingers.has(event.pointerId)) return this.#point(event);
      const from = fingers.get(event.pointerId);
      const to = place(event);
      fingers.set(event.pointerId, to);
      const [dx, dy] = [to[0] - from[0], to[1] - from[1]];
      moved += Math.hypot(dx * this.width, dy * this.height);
      if (fingers.size === 2) {
        const [a, b] = [...fingers.values()];
        const now = spread(fingers);
        this.#move(-dx / 2, -dy / 2);
        if (gap && now) this.zoom(gap / now, (a[0] + b[0]) / 2, (a[1] + b[1]) / 2);
        gap = now;
        return;
      }
      // One finger scrolls a phone's page, unless the sheet has the pane to itself.
      if (event.pointerType === 'touch' && getComputedStyle(host).touchAction !== 'none') return;
      if (moved < 4) return;
      if (!pad.hasPointerCapture(event.pointerId)) pad.setPointerCapture(event.pointerId);
      host.classList.add('held');
      this.tip.hidden = true;
      this.#move(-dx, -dy);
    });
    const lift = (event) => {
      fingers.delete(event.pointerId);
      host.classList.remove('held');
    };
    pad.addEventListener('pointerup', lift);
    pad.addEventListener('pointercancel', lift);
    pad.addEventListener('pointerleave', (event) => {
      if (event.pointerType === 'touch') return lift(event);
      light('net', null);
      this.tip.hidden = true;
    });
    pad.addEventListener('wheel', (event) => {
      if (this.embed && !event.ctrlKey && !event.metaKey) return hooks.hint();
      event.preventDefault();
      this.zoom(wheelZoom(event), ...place(event));
    }, { passive: false });
    pad.addEventListener('dblclick', (event) => {
      if (this.#under(event.target)?.opens == null) this.fit();
    });
    pad.addEventListener('click', (event) => {
      if (moved > 4) return;
      const item = this.#under(event.target);
      if (item?.opens != null && !this.embed) return hooks.open(item.name, item.opens);
      if (item?.is === 'part') return hooks.part(this.top.path + item.name);
      hooks.net(item ? this.design.netName(this.top, item.name) : null);
    });
    pad.addEventListener('keydown', (event) => {
      const item = this.#under(event.target);
      if (item?.opens != null && (event.key === 'Enter' || event.key === ' ')) {
        event.preventDefault();
        hooks.open(item.name, item.opens);
        return;
      }
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      const act = {
        ArrowLeft: () => this.#move(-0.08, 0),
        ArrowRight: () => this.#move(0.08, 0),
        ArrowUp: () => this.#move(0, -0.08),
        ArrowDown: () => this.#move(0, 0.08),
        '+': () => this.zoom(0.8),
        '=': () => this.zoom(0.8),
        '-': () => this.zoom(1.25),
        0: () => this.fit(),
      }[event.key];
      if (!act) return;
      event.preventDefault();
      act();
    });
  }

  #under(target) {
    return this.items.get(target.closest('.part, .net'));
  }

  /** Names what is under the pointer. */
  #point(event) {
    if (event.pointerType === 'touch') return;
    const item = this.#under(event.target);
    const net = item?.is === 'net' ? this.design.netName(this.top, item.name) : null;
    light('net', net);
    this.tip.hidden = !item;
    if (!item) return;
    let about;
    if (net) about = this.circuit?.nets?.[net] ?? this.hooks.about(net);
    else about = [item.value, item.opens != null && !this.embed && 'Click to open it.'].filter(Boolean).join('. ').replace('..', '.');
    this.tip.replaceChildren(h('bdi', null, net ? `Net ${net}` : item.name), h('i', { dir: 'auto' }, about));
    const box = this.host.getBoundingClientRect();
    const [x, y] = [event.clientX - box.left, event.clientY - box.top];
    this.tip.style.left = `${Math.max(4, Math.min(x + 12, box.width - this.tip.offsetWidth - 8))}px`;
    this.tip.style.top = `${Math.min(y + 14, box.height - this.tip.offsetHeight - 4)}px`;
  }

  // --------------------------------------------------------------- the rest

  /** The sheet as it stands in the pane, at twice the size. */
  picture() {
    return onCanvas(this.drawing, this.notes, this.window, this.scale * 2);
  }

  end() {
    this.stop();
    this.resize.disconnect();
    light('net', null);
  }
}

const add = (map, key, element) => {
  if (!map.has(key)) map.set(key, []);
  map.get(key).push(element);
};

const spread = (fingers) => {
  const [a, b] = [...fingers.values()];
  return Math.hypot(a[0] - b[0], a[1] - b[1]);
};

/** A closed outline of level and upright lines, as a block has. */
function isBox(steps) {
  if (steps.at(-1) !== 'Z' || !steps[0].M) return false;
  let [x, y] = steps[0].M;
  return steps.slice(1, -1).every((step) => {
    const to = step.L;
    const straight = to && (to[0] === x || to[1] === y);
    if (to) [x, y] = to;
    return straight;
  });
}

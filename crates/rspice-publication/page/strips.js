// Graphs above each other that share their horizontal axis.
//
// Curves are drawn on one canvas and the pointer, the cursors and the marks'
// highlights on another, so reading a value never redraws a curve.

import { AXIS, RIGHT, degrees, fitted, loopExtent, ticksAcross } from './axes.js';
import { clear, frames, h } from './dom.js';
import { focus, light, lights, watch } from './focus.js';
import { clamp, middle, round, tickLabels, ticks, withUnit } from './format.js';
import { hands, tags } from './hands.js';
import { css, ink, shade } from './ink.js';
import { cursorTable, paintAxis, rowReading, showReadings, written } from './readings.js';
import { paintRow } from './strip.js';
import { Series } from './series.js';
import { spans } from './spans.js';

const LEGEND = 27;
/** So many buttons fit in the widest legend. The list in the panel has the rest. */
const LEGEND_BUTTONS = 40;

const inOrder = (a, b) => (a < b ? [a, b] : [b, a]);

export class Strips {
  /**
   * `view` is what the reader chose here (zoom, cursors, hidden traces) and
   * outlives the graph. `hooks` tells the pane around it what happens.
   */
  constructor(host, content, view, hooks) {
    Object.assign(view, { y: view.y ?? {}, off: view.off ?? new Set(), radix: view.radix ?? {} });
    this.host = host;
    this.view = view;
    this.hooks = hooks;
    this.content = content;
    this.unit = content.x.unit ?? '';
    this.log = !!content.x.log;
    this.series = content.data.map((data) => new Series(hooks.store, data));
    this.rows = content.strips.map((strip, i) => this.#row(strip, i));
    this.left = 54;
    this.width = 0;
    /** Rises when more numbers arrive, so nothing drawn from fewer is kept. */
    this.arrived = 0;
    this.waiting = new Set();
    this.selection = null;
    this.grabbed = -1;
    this.panning = null;
    this.ask = frames((all) => this.host.isConnected && this.ready && (all ? this.draw() : this.overlay()));
    this.#build();
    this.stop = watch((what) => this.ask(what !== 'pointer'));
    this.resize = new ResizeObserver(() => {
      if (!this.ready || !host.clientHeight) return;
      this.layout();
      this.ask(true);
    });
    this.resize.observe(host);
  }

  position(x) {
    return this.log ? Math.log10(x) : x;
  }

  value(position) {
    return this.log ? 10 ** position : position;
  }

  #row(strip, index) {
    const key = (i) => `${index}.${i}`;
    return {
      index,
      name: strip.y.name ?? '',
      unit: strip.y.unit ?? '',
      log: !!strip.y.log,
      range: strip.y.range,
      weight: strip.height ?? 1,
      fromZero: strip.from_zero,
      bars: strip.bars,
      levels: strip.levels ?? [],
      marks: strip.marks ?? [],
      lanes: strip.lanes?.length ? strip.lanes.map((lane, i) => ({ ...lane, key: key(i), events: null, file: lane.events })) : null,
      traces: (strip.traces ?? []).map((trace, i) => ({
        ...trace,
        net: trace.net ?? '',
        style: trace.style ?? 'line',
        key: key(i),
        runs: trace.runs.map((run) => ({ name: run.name ?? '', series: this.series[run.data], column: run.y })),
      })),
    };
  }

  /** Traces and digital signals, for the list in the panel. */
  get signals() {
    return this.rows.flatMap((row) => (row.lanes ?? row.traces).filter((signal) => signal.name));
  }

  shows(signal) {
    return !this.view.off.has(signal.key);
  }

  // ------------------------------------------------------------- the numbers

  /** Loads what the whole graph needs, then draws it. */
  async start() {
    const columns = new Map();
    for (const { series, column } of this.rows.flatMap((row) => row.traces.flatMap((trace) => trace.runs))) {
      if (!columns.has(series)) columns.set(series, new Set());
      columns.get(series).add(column);
    }
    const lanes = this.rows.flatMap((row) => row.lanes ?? []);
    await Promise.all([
      ...[...columns].map(([series, used]) => (series.free ? series.openAll(used) : series.open(used))),
      ...lanes.map(async (lane) => (lane.events = await this.hooks.store.json(lane.file))),
      document.fonts.ready,
    ]);
    if (this.ended) return;
    this.#limits([...columns.keys()], lanes);
    this.ready = true;
    this.layout();
    this.draw();
  }

  /** The ends of the horizontal axis, and what it shows first. */
  #limits(used, lanes) {
    let [low, high] = [Infinity, -Infinity];
    const take = (x) => {
      if (!isFinite(x) || (this.log && x <= 0)) return;
      low = Math.min(low, x);
      high = Math.max(high, x);
    };
    for (const series of used) series.extent(this.log).forEach(take);
    for (const lane of lanes) [lane.events.at[0], lane.events.at.at(-1)].forEach(take);
    for (const { bars } of this.rows) {
      if (!bars?.bars.length) continue;
      // The width of a bar stays free on each side, so a limit does not lie on the frame.
      const width = bars.bars[0][1] - bars.bars[0][0];
      const all = [...bars.bars.flatMap(([from, to]) => [from, to]), ...(bars.limits ?? [])];
      take(all.reduce((a, b) => Math.min(a, b)) - width);
      take(all.reduce((a, b) => Math.max(a, b)) + width);
    }
    const first = this.content.x.range;
    first?.forEach(take);
    if (!(high >= low)) [low, high] = this.log ? [1, 10] : [0, 1];
    if (low === high) {
      const room = Math.abs(low) * 0.5 || 1;
      [low, high] = this.log ? [low / 2, high * 2] : [low - room, high + room];
    }
    const stems = this.rows.flatMap((row) => row.traces).find((trace) => trace.style === 'stems');
    if (stems && !this.log) {
      // Half a step on each side, so the first and the last line stand free.
      const { series } = stems.runs[0];
      this.stems = series;
      const half = (high - low) / Math.max(1, series.length - 1) / 2;
      low -= half;
      high += half;
    }
    this.start0 = this.position(low);
    this.end0 = this.position(high);
    this.gap = Infinity;
    for (const { events } of lanes) {
      for (let i = 1; i < events.at.length; i++) {
        const gap = events.at[i] - events.at[i - 1];
        if (gap > 0 && gap < this.gap) this.gap = gap;
      }
    }
    this.used = used.filter((series) => !series.free);
    const [a, b] = this.view.x ?? first ?? [low, high];
    this.x0 = clamp(this.position(a), this.start0, this.end0);
    this.x1 = clamp(this.position(b), this.start0, this.end0);
    if (!(this.x1 > this.x0)) [this.x0, this.x1] = [this.start0, this.end0];
    if (this.view.cursors?.some((x) => !(this.position(x) >= this.start0 && this.position(x) <= this.end0))) {
      this.view.cursors = null;
    }
  }

  /** Loads files that a view or a reading turned out to need, then draws again. */
  fetch(files) {
    const wanted = [...files].filter((file) => !this.waiting.has(file));
    if (!wanted.length) return;
    wanted.forEach((file) => this.waiting.add(file));
    Promise.all(wanted.map((file) => this.hooks.store.loadNumbers(file)))
      .then(() => {
        this.arrived += 1;
        this.hooks.failed(null);
        this.ask(true);
      })
      .catch(() => this.hooks.failed(() => this.ask(true)))
      .finally(() => wanted.forEach((file) => this.waiting.delete(file)));
  }

  /** The value of a run at x. Undefined while its numbers load. */
  read(trace, run, x, files) {
    const options = { log: this.log, hold: trace.style === 'steps' };
    return run.series.read(run.column, x, options, files);
  }

  // -------------------------------------------------------------- the window

  get whole() {
    const slack = (this.end0 - this.start0) * 1e-9;
    return this.x0 <= this.start0 + slack && this.x1 >= this.end0 - slack;
  }

  /** The narrowest view: a few samples. */
  narrowest(at) {
    const all = this.end0 - this.start0;
    const x = this.value(at);
    const gaps = this.used.map((series) => series.spacing(x)).filter((gap) => gap > 0);
    if (isFinite(this.gap)) gaps.push(this.gap);
    if (!gaps.length) return all / 50;
    const gap = Math.min(...gaps) * 4;
    return clamp(this.log ? gap / Math.abs(x) / Math.LN10 : gap, all * 1e-12, all);
  }

  /** Shows positions `a` to `b`, as far as there is something to show. */
  look(a, b) {
    const middle = (a + b) / 2;
    const half = Math.min(this.end0 - this.start0, Math.max(this.narrowest(middle), b - a)) / 2;
    let [from, to] = [middle - half, middle + half];
    if (from < this.start0) [from, to] = [this.start0, to + this.start0 - from];
    if (to > this.end0) [from, to] = [from - (to - this.end0), this.end0];
    this.x0 = Math.max(this.start0, from);
    this.x1 = Math.min(this.end0, to);
    this.view.x = this.whole ? null : [this.value(this.x0), this.value(this.x1)];
    this.ask(true);
    this.hooks.changed();
  }

  zoom(factor) {
    const cursors = this.view.cursors?.map((x) => this.position(x));
    const inside = cursors?.every((x) => x >= this.x0 && x <= this.x1);
    const at = inside ? (cursors[0] + cursors[1]) / 2 : (this.x0 + this.x1) / 2;
    const half = ((this.x1 - this.x0) / 2) * factor;
    this.look(at - half, at + half);
  }

  fit() {
    this.view.y = {};
    this.look(this.start0, this.end0);
  }

  pan(part) {
    const by = (this.x1 - this.x0) * part;
    this.look(this.x0 + by, this.x1 + by);
  }

  /** Where x is, in pixels from the left. */
  across(x) {
    return this.left + ((this.position(x) - this.x0) / (this.x1 - this.x0)) * this.plotWidth;
  }

  /** The position at a distance from the left. */
  under(pixel) {
    return this.x0 + clamp((pixel - this.left) / this.plotWidth, 0, 1) * (this.x1 - this.x0);
  }

  get plotWidth() {
    return this.width - this.left - RIGHT;
  }

  /** The x under the pointer. A spectrum only has values at its lines. */
  pointed(pixel) {
    const x = this.value(this.under(pixel));
    if (!this.stems) return x;
    const xs = this.stems.levels[0].x;
    const i = this.stems.locate(x, new Set()) ?? 0;
    const near = [i - 1, i].filter((k) => k >= 0 && k < this.stems.length).map((k) => xs.value(k));
    return near.sort((a, b) => Math.abs(a - x) - Math.abs(b - x))[0] ?? x;
  }

  /** Turns values of a row into heights in pixels. */
  up(row) {
    const [a, b] = row.log ? row.shown.map(Math.log10) : row.shown;
    const scale = (row.height - 6) / (b - a);
    return row.log ? (v) => 3 + (b - Math.log10(v)) * scale : (v) => 3 + (b - v) * scale;
  }

  inside(x) {
    const at = this.position(x);
    return at >= this.x0 && at <= this.x1;
  }

  // ------------------------------------------------------------ the elements

  #build() {
    const { host, hooks } = this;
    host.classList.add('fg');
    this.box = h('div.strips');
    this.axisCanvas = h('canvas');
    this.overview = h('div.ov', { hidden: true }, h('i'));
    this.tags = ['A', 'B'].map((label, j) =>
      h(`button.ct.${label.toLowerCase()}`, { role: 'slider', 'aria-label': `Cursor ${label}`, 'data-c': j, hidden: true }),
    );
    this.axis = h('div.axis', null, this.axisCanvas, this.overview, ...this.tags);
    host.replaceChildren(this.box, this.axis);
    host.tabIndex = hooks.embed ? -1 : 0;
    host.setAttribute('role', 'group');
    const names = this.rows.map((row) => {
      const signals = (row.lanes ?? row.traces).slice(0, 8).map((signal) => signal.name || 'every run');
      return `${row.name}: ${signals.join(', ')}`;
    });
    host.setAttribute(
      'aria-label',
      `${hooks.title}. ${names.join('. ')}. Plus and minus zoom, the arrow keys move along, 0 fits, C places two cursors.`,
    );
    for (const row of this.rows) this.#buildRow(row);
    tags(this);
  }

  #buildRow(row) {
    row.base = h('canvas');
    row.over = h('canvas.oa');
    row.plot = h('div.pl', null, row.base, row.over);
    row.unitText = h('i');
    row.reading = h('span.rd');
    row.more = h('button.more', { hidden: true, title: 'List every trace', onclick: () => this.hooks.listTraces() });
    row.buttons = (row.lanes ?? row.traces)
      .filter((signal) => signal.name)
      .slice(0, LEGEND_BUTTONS)
      .map((signal) => {
        const values = [h('u'), h('u'), h('u')];
        const button = h(
          'button.tr',
          { title: `${signal.name}. Click to hide or show it.`, onclick: (event) => this.toggle(signal, event.altKey) },
          h(signal.dash?.length ? 'em.ds' : 'em', { style: { '--c': css(signal.colour) } }),
          h('span', null, h('bdi', null, middle(signal.name, 26))),
          ...values,
        );
        return { signal, button, values, swatch: button.firstChild };
      });
    for (const { signal, button } of row.buttons) lights(button, { net: signal.net });
    row.legend = h('div.lg', null, h('b', { dir: 'auto' }, row.name), row.unitText, ...row.buttons.map((b) => b.button), row.more, row.reading);
    if (row.lanes?.some((lane) => lane.bits > 1)) {
      const kinds = { hex: 'hex', dec: 'decimal', bin: 'binary' };
      const order = Object.keys(kinds);
      const name = () => `Buses in ${kinds[this.view.radix[row.index] ?? 'hex']}`;
      row.format = h('button.fmt', {
        title: 'Change how bus values are written',
        onclick: () => {
          const next = order[(order.indexOf(this.view.radix[row.index] ?? 'hex') + 1) % order.length];
          this.view.radix[row.index] = next;
          row.format.textContent = name();
          this.ask(true);
        },
      }, name());
      row.legend.append(row.format);
    }
    this.box.append(h('div.gr', null, row.legend, row.plot));
    hands(this, row);
  }

  /** Hides or shows a signal. `only` leaves it alone on the graph, and brings the others back. */
  toggle(signal, only = false) {
    const { off } = this.view;
    if (only) {
      const others = this.signals.filter((other) => other !== signal);
      const alone = !off.has(signal.key) && others.every((other) => off.has(other.key));
      off.clear();
      if (!alone) others.forEach((other) => off.add(other.key));
    } else if (!off.delete(signal.key)) off.add(signal.key);
    this.layout();
    this.ask(true);
    this.hooks.changed();
  }

  /** Places two cursors, or takes them away. */
  toggleCursors() {
    if (this.view.cursors) this.view.cursors = null;
    else {
      const wanted = this.content.cursors;
      const fits = wanted?.every((x) => this.inside(x));
      const at = (part) => this.value(this.x0 + (this.x1 - this.x0) * part);
      this.view.cursors = fits ? [...wanted] : [at(0.3), at(0.65)];
    }
    this.fold();
    this.ask(false);
    this.hooks.changed();
    return !!this.view.cursors;
  }

  // -------------------------------------------------------------- the layout

  /** Shares the height among the rows. When they do not fit, they scroll and the axis stays. */
  layout() {
    const { rows, host, box } = this;
    const room = host.clientHeight - AXIS - LEGEND * rows.length - 8;
    const least = rows.map((row) => {
      if (row.lanes) return row.lanes.filter((lane) => this.shows(lane)).length * 22 + 8;
      return rows.length < 4 ? 50 : 74;
    });
    const weight = rows.map((row) =>
      row.lanes ? Math.max(1, row.lanes.filter((lane) => this.shows(lane)).length / 4) : row.weight,
    );
    const heights = [...least];
    // Rows that need more than their share take it first, and the others share the rest.
    let open = rows.map((_, i) => i);
    let free = room;
    for (;;) {
      const share = free / open.reduce((sum, i) => sum + weight[i], 0);
      const tight = open.find((i) => weight[i] * share < least[i]);
      if (tight === undefined) {
        open.forEach((i) => (heights[i] = Math.floor(weight[i] * share)));
        break;
      }
      free -= least[tight];
      open = open.filter((i) => i !== tight);
      if (!open.length) break;
    }
    this.scrolls = least.reduce((sum, value) => sum + value, 0) > room + 1;
    host.classList.toggle('over', this.scrolls);
    box.style.overflowY = this.scrolls ? 'auto' : 'hidden';
    this.width = box.clientWidth || 800;
    rows.forEach((row, i) => {
      row.height = heights[i];
      row.plot.style.height = `${heights[i]}px`;
    });
    this.fold();
  }

  /** Names that do not fit in a title row wait behind a "+187" button. */
  fold() {
    for (const row of this.rows) {
      const total = (row.lanes ?? row.traces).filter((signal) => signal.name).length;
      const width = row.legend.clientWidth;
      if (!total || !width) continue;
      if (!row.widths) {
        row.buttons.forEach(({ button, values }) => {
          button.hidden = false;
          values.forEach((value) => (value.textContent = ''));
        });
        row.widths = row.buttons.map(({ button }) => button.offsetWidth + 14);
      }
      const readings = this.view.cursors && !this.host.closest('.open') ? 210 : 62;
      const room = width - (total > 1 ? 52 : 0);
      let used = row.legend.firstChild.offsetWidth + row.unitText.offsetWidth + 34 + (row.format?.offsetWidth ?? 0);
      let fit = 0;
      for (const each of row.widths) {
        used += each + readings;
        if (used > room && fit) break;
        fit += 1;
      }
      row.buttons.forEach(({ button }, i) => (button.hidden = i >= fit));
      row.more.hidden = fit >= total;
      row.more.textContent = `+${total - fit}`;
    }
  }

  // ------------------------------------------------------------- the drawing

  /** Draws everything. `ratio` is the number of device pixels for one CSS pixel. */
  draw(ratio = devicePixelRatio || 1) {
    this.ratio = ratio;
    const files = new Set();
    let across;
    // The labels decide where the graph begins, and that decides the labels, so twice at most.
    for (let turn = 0; turn < 2; turn++) {
      for (const row of this.rows) this.#measure(row, files);
      across = ticksAcross(this);
      const left = Math.max(54, Math.ceil(Math.max(...this.rows.map((row) => row.labelWidth)) / 8) * 8);
      if (left === this.left) break;
      this.left = left;
    }
    for (const row of this.rows) paintRow(this, row, across);
    this.#paintOverview();
    this.across0 = across;
    this.overlay();
    this.fetch(files);
  }

  /** Works out what a row shows and how far its axis goes. */
  #measure(row, files) {
    if (row.lanes) {
      row.shown = [0, 1];
      row.ticks = [];
      row.labels = [];
      row.unitText.textContent = '';
      row.labelWidth = Math.max(...row.lanes.map((lane) => Math.min(22, lane.name.length))) * 7.1 + 16;
      return;
    }
    const columns = Math.max(1, Math.round(this.plotWidth * this.ratio));
    const [x0, x1] = [this.value(this.x0), this.value(this.x1)];
    const key = `${x0} ${x1} ${columns} ${this.arrived}`;
    row.samples = 0;
    const sets = [];
    for (const trace of row.traces) {
      if (!this.shows(trace)) continue;
      for (const run of trace.runs) {
        if (run.key !== key) {
          run.key = key;
          run.parts = run.series.parts(run.column, x0, x1, columns, this.log, files);
          run.count = run.parts.reduce((sum, part) => sum + part.to - part.from + 1, 0);
          run.columns = run.series.free
            ? loopExtent(this, run.parts, columns)
            : spans(run.parts, this.x0, columns / (this.x1 - this.x0), columns, trace.style === 'steps');
        }
        row.samples += run.count;
        sets.push(run.columns);
      }
    }
    const chosen = this.view.y[row.index] ?? (this.whole && row.range);
    row.shown = chosen && !(row.log && chosen[0] <= 0) ? chosen : fitted(this, row, sets);
    const [a, b] = row.shown;
    const count = clamp(Math.floor(row.height / 34), 2, 9);
    if (row.log && Math.log10(b / a) > 1.3) {
      row.ticks = [];
      for (let decade = Math.ceil(Math.log10(a)); decade <= Math.log10(b); decade++) row.ticks.push(10 ** decade);
      row.labels = row.ticks.map((v) => round(withUnit(v, row.unit, 3)));
      row.unitText.textContent = '';
      row.decades = true;
    } else {
      row.ticks = row.unit === '°' && b - a > 150 ? degrees(a, b, count) : ticks(a, b, count);
      const { labels, unit } = tickLabels(row.ticks, row.unit);
      row.labels = labels;
      row.unitText.textContent = unit;
      row.decades = false;
    }
    row.labelWidth = Math.max(0, ...row.labels.map((label) => label.length)) * 7 + 18;
  }

  /** The bar under the graphs that shows which part of the whole is in view. */
  #paintOverview() {
    const all = this.end0 - this.start0;
    this.overview.hidden = this.whole || this.hooks.embed;
    this.overview.style.left = `${this.left}px`;
    this.overview.style.width = `${this.plotWidth}px`;
    const { style } = this.overview.firstChild;
    style.left = `${((this.x0 - this.start0) / all) * 100}%`;
    style.width = `${Math.max(1.2, ((this.x1 - this.x0) / all) * 100)}%`;
  }

  // ----------------------------------------------------------- the pointer

  /** An x written as finely as the pointer can set it. */
  precisely(x) {
    const step = (this.x1 - this.x0) / Math.max(1, this.plotWidth);
    const fine = Math.abs(this.log ? x * (10 ** step - 1) : step);
    if (!x || !isFinite(x)) return withUnit(x, this.unit);
    const wanted = Math.floor(Math.log10(Math.abs(x))) - Math.floor(Math.log10(fine));
    return withUnit(x, this.unit, clamp(wanted, 3, 12));
  }

  /** Where the pointer is on this axis, also when it is over a graph beside this one. */
  get pointer() {
    const at = focus.pointer;
    if (!at || at.key !== this.hooks.key || !this.inside(at.x)) return null;
    return this.selection || this.panning || this.grabbed >= 0 ? null : at;
  }

  /** Everything that follows the pointer. */
  overlay() {
    const pointer = this.pointer;
    const cursors = this.view.cursors;
    const files = new Set();
    for (const row of this.rows) {
      const g = clear(row.over, this.width, row.height, this.ratio);
      const upright = (x, colour, dash = []) => {
        g.setLineDash(dash);
        g.strokeStyle = colour;
        g.lineWidth = 1;
        g.beginPath();
        g.moveTo(this.across(x), dash.length ? 3 : 0);
        g.lineTo(this.across(x), dash.length ? row.height - 3 : row.height);
        g.stroke();
        g.setLineDash([]);
      };
      if (pointer) upright(pointer.x, ink.pointer, [3, 3]);
      cursors?.forEach((x, i) => this.inside(x) && upright(x, i ? ink.b : ink.a));
      if (this.selection) this.#paintSelection(g, row);
      row.reading.textContent = rowReading(this, row, g, pointer, files);
      showReadings(this, row, pointer, files);
    }
    paintAxis(this, pointer);
    const at = cursors?.[0] ?? pointer?.x ?? null;
    this.hooks.at?.(at);
    this.hooks.readings?.(cursors && cursorTable(this, cursors, files));
    this.hooks.values?.(at == null ? null : (signal) => written(this, signal, at, files));
    if (!files.size) return;
    // A cursor waits for its numbers. The pointer may be gone before they come.
    clearTimeout(this.pause);
    if (cursors) this.fetch(files);
    else this.pause = setTimeout(() => this.fetch(files), 120);
  }

  #paintSelection(g, row) {
    const { row: origin, from, to, kind } = this.selection;
    if (origin !== row && kind !== 'across') return;
    let [a, b] = inOrder(from[0], to[0]);
    let [c, d] = inOrder(from[1], to[1]);
    if (kind === 'up') [a, b] = [this.left, this.width - RIGHT];
    if (kind === 'across') [c, d] = [3, row.height - 3];
    g.fillStyle = '#f2b82422';
    g.strokeStyle = ink.a;
    g.lineWidth = 1;
    g.fillRect(a, c, b - a, d - c);
    g.strokeRect(a, c, b - a, d - c);
  }

  // --------------------------------------------------------------- the rest

  /** Changes the vertical range of a row, or fits it when `range` is null. */
  stretch(row, range) {
    if (range) this.view.y[row.index] = range;
    else delete this.view.y[row.index];
    this.ask(true);
    this.hooks.changed();
  }

  /** Draws the graphs and their legends on a canvas of their own. */
  picture() {
    const ratio = 2;
    this.draw(ratio);
    const heights = this.rows.map((row) => row.height + LEGEND);
    const canvas = h('canvas');
    const g = clear(canvas, this.width, heights.reduce((a, b) => a + b, 0) + AXIS, ratio);
    g.fillStyle = ink.back;
    g.fillRect(0, 0, this.width, canvas.height);
    let top = 0;
    for (const [i, row] of this.rows.entries()) {
      let x = 12;
      const write = (text, font, colour, room) => {
        g.font = font;
        g.fillStyle = colour;
        g.fillText(text, x, top + 18);
        x += g.measureText(text).width + room;
      };
      g.textAlign = 'left';
      write(row.name, '600 13px Plex, Signs', ink.text, 6);
      write(row.unitText.textContent, '400 12px Plex, Signs', ink.axis, 14);
      for (const { signal } of row.buttons) {
        if (!this.shows(signal) || x > this.width - 120) continue;
        g.fillStyle = css(shade(signal.colour));
        g.fillRect(x, top + 12, 13, 3);
        x += 19;
        write(middle(signal.name, 26), '400 12.5px Plex, Signs', ink.text, 14);
      }
      for (const layer of [row.base, row.over]) g.drawImage(layer, 0, top + LEGEND, this.width, row.height);
      top += heights[i];
    }
    g.drawImage(this.axisCanvas, 0, top, this.width, AXIS - 6);
    this.draw();
    return canvas;
  }

  end() {
    this.ended = true;
    clearTimeout(this.pause);
    this.stop();
    this.resize.disconnect();
    if (focus.pointer?.graph === this) light('pointer', null);
  }
}

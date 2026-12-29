// Graphs above each other that share their horizontal axis.
//
// Curves are drawn on one canvas and the pointer, the cursors and the marks'
// highlights on another, so reading a value never redraws a curve.

import { $, clear, frames, h, icon, press } from './dom.js';
import { focus, light, lights, litNet, watch } from './focus.js';
import { middle, round, short, tickLabels, ticks, withUnit } from './format.js';
import { hands, tags } from './hands.js';
import { css, ink, shade } from './ink.js';
import { digits, paintLanes, valueAt } from './lanes.js';
import * as raster from './raster.js';
import { Series } from './series.js';
import { extent, spans } from './spans.js';

const LEGEND = 27;
const AXIS = 33;
/** Room to the right of the graphs. */
const RIGHT = 16;
/** More samples than this in one graph are drawn pixel by pixel. */
const DENSE = 12_000;
/** With more curves than this in one graph, none stands out by its edges. */
const CROWD = 60;
/** So many buttons fit in the widest legend. The list in the panel has the rest. */
const LEGEND_BUTTONS = 40;
const SMALL = '400 11.5px Mono, Plex, Signs';
const LABEL = '500 12.5px Plex, Signs';

const clamp = (value, low, high) => Math.max(low, Math.min(high, value));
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
      across = this.#ticksAcross();
      const left = Math.max(54, Math.ceil(Math.max(...this.rows.map((row) => row.labelWidth)) / 8) * 8);
      if (left === this.left) break;
      this.left = left;
    }
    for (const row of this.rows) this.#paint(row, across);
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
            ? this.#loopExtent(run.parts, columns)
            : spans(run.parts, this.x0, columns / (this.x1 - this.x0), columns, trace.style === 'steps');
        }
        row.samples += run.count;
        sets.push(run.columns);
      }
    }
    const chosen = this.view.y[row.index] ?? (this.whole && row.range);
    row.shown = chosen && !(row.log && chosen[0] <= 0) ? chosen : this.#fitted(row, sets);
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

  /** A loop has two values in most columns, so only its range is known by column. */
  #loopExtent(parts, columns) {
    const low = new Float64Array(columns).fill(Infinity);
    const high = new Float64Array(columns).fill(-Infinity);
    for (const { x, y } of parts) {
      for (let i = 0; i < x.length; i++) {
        if (!(x[i] >= this.x0 && x[i] <= this.x1) || !isFinite(y[i])) continue;
        const c = Math.min(columns - 1, Math.floor(((x[i] - this.x0) / (this.x1 - this.x0)) * columns));
        low[c] = Math.min(low[c], y[i]);
        high[c] = Math.max(high[c], y[i]);
      }
    }
    return { low, high };
  }

  /** The vertical range follows what is in view. */
  #fitted(row, sets) {
    let [low, high] = extent(sets, row.log);
    const take = (v) => {
      low = Math.min(low, v);
      high = Math.max(high, v);
    };
    for (const [from, to, height] of row.bars?.bars ?? []) {
      if (this.position(to) > this.x0 && this.position(from) < this.x1) take(height);
    }
    if (row.bars) take(0);
    if (!(low <= high) || (row.log && low <= 0)) [low, high] = row.log ? [1, 10] : [0, 1];
    const size = high - low;
    for (const { at } of row.levels) {
      const near = at > low - size * 0.6 && at < high + size * 0.6;
      if ((this.whole || near) && (!row.log || at > 0)) take(at);
    }
    if (row.fromZero && this.whole && !row.log) take(0);
    if (row.log) {
      const [a, b] = [Math.log10(low), Math.log10(high)];
      const room = Math.max(b - a, 0.05) * 0.07;
      return [10 ** (a - room), 10 ** (b + room)];
    }
    let room = high - low;
    // A constant with rounding errors is a flat line, not noise that fills the graph.
    if (room <= Math.max(Math.abs(low), Math.abs(high)) * 1e-9) room = Math.abs(high) * 0.1 || 1;
    if (row.bars) return [Math.min(0, low), high + room * 0.14];
    return [low - room * 0.09, high + room * 0.11];
  }

  /** Ticks of the horizontal axis. */
  #ticksAcross() {
    const { x0, x1 } = this;
    const [low, high] = [this.value(x0), this.value(x1)];
    let count = Math.max(2, Math.floor(this.plotWidth / 105));
    if (this.log && x1 - x0 > 0.95) {
      const major = [];
      const minor = [];
      for (let decade = Math.floor(x0); decade <= Math.ceil(x1); decade++) {
        for (let k = 1; k < 10; k++) {
          const at = decade + Math.log10(k);
          if (at < x0 - 1e-9 || at > x1 + 1e-9) continue;
          const labelled = k === 1 || (x1 - x0 < 2.4 && (k === 2 || k === 5));
          (labelled ? major : minor).push(k * 10 ** decade);
        }
      }
      return { major, minor, labels: major.map((v) => round(withUnit(v, this.unit, 3))) };
    }
    for (;;) {
      const major = ticks(low, high, count);
      const { labels, unit } = tickLabels(major, this.unit);
      const texts = labels.map((label) => (unit ? `${label} ${unit}` : label));
      const widest = Math.max(...texts.map((text) => text.length)) * 7 + 14;
      // A deep zoom needs long labels, and then fewer of them.
      if (count > 1 && widest * major.length > this.plotWidth) {
        count = Math.min(count - 1, Math.floor(this.plotWidth / widest));
        if (count >= 1) continue;
      }
      const step = major.length > 1 ? (major[1] - major[0]) / 5 : 0;
      const minor = [];
      if (step) {
        for (let k = -5; k < major.length * 5; k++) {
          const v = major[0] + step * k;
          if (v >= low && v <= high) minor.push(v);
        }
      }
      return { major, minor, labels: texts };
    }
  }

  #paint(row, across) {
    const { width, left } = this;
    const { height } = row;
    const g = clear(row.base, width, height, this.ratio);
    const end = width - RIGHT;
    const bottom = height - 3;
    const y = row.lanes ? null : this.up(row);
    g.font = SMALL;
    g.lineWidth = 1;
    const upright = (values, colour) => {
      g.strokeStyle = colour;
      g.beginPath();
      for (const v of values) {
        g.moveTo(this.across(v), 3);
        g.lineTo(this.across(v), bottom);
      }
      g.stroke();
    };
    const level = (v, colour) => {
      g.strokeStyle = colour;
      g.beginPath();
      g.moveTo(left, y(v));
      g.lineTo(end, y(v));
      g.stroke();
    };
    upright(across.minor, ink.fine);
    if (!row.lanes && row.ticks.length > 1 && !row.decades) {
      const step = (row.ticks[1] - row.ticks[0]) / 5;
      for (let k = -5; k < row.ticks.length * 5; k++) {
        const v = row.ticks[0] + step * k;
        if (k % 5 && v > row.shown[0] && v < row.shown[1]) level(v, ink.fine);
      }
    }
    upright(across.major, ink.grid);
    row.ticks.forEach((v, i) => {
      level(v, v === 0 && !row.bars ? ink.frame : ink.grid);
      g.fillStyle = ink.axis;
      g.textAlign = 'right';
      g.fillText(row.labels[i], left - 9, clamp(y(v) + 4, 11, height - 3));
    });
    g.strokeStyle = ink.frame;
    g.strokeRect(left, 3, end - left, height - 6);
    if (row.lanes) return paintLanes(this, row, g, end);

    g.save();
    g.beginPath();
    g.rect(left, 3, end - left, height - 6);
    g.clip();
    g.lineJoin = 'round';
    for (const [from, to, size] of row.bars?.bars ?? []) {
      g.fillStyle = css(shade(row.bars.colour));
      const [a, b] = [this.across(from), this.across(to)];
      g.fillRect(a + 1, y(size), Math.max(1, b - a - 2), y(0) - y(size));
    }
    g.setLineDash([5, 4]);
    g.lineWidth = 1.5;
    upright((row.bars?.limits ?? []).filter((x) => this.inside(x)), ink.limit);
    row.levels.forEach(({ at }) => level(at, ink.limit));
    g.setLineDash([]);
    this.#curves(row, g, y);
    g.restore();
    this.#labels(row, g, y, end);
  }

  #curves(row, g, y) {
    const net = litNet();
    const shown = row.traces.filter((trace) => this.shows(trace));
    const dim = net && shown.some((trace) => trace.net === net);
    const dense = row.samples > DENSE;
    const { ratio } = this;
    const heights = (v) => (y(v) - 3) * ratio;
    let open = false;
    const room = [this.plotWidth * ratio, (row.height - 6) * ratio].map(Math.round);
    if (room.some((side) => side < 1)) return;
    if (dense) raster.begin(...room, shown.reduce((sum, trace) => sum + trace.runs.length, 0) > CROWD);
    // Many runs of one trace make a band, so they lie under the single curves.
    for (const trace of shown.sort((a, b) => (b.runs.length > 1) - (a.runs.length > 1))) {
      const family = trace.runs.length > 1;
      const lit = dim && trace.net === net;
      const colour = shade(trace.colour);
      const fade = family ? clamp(24 / trace.runs.length, 0.05, 1) : 1;
      const alpha = dim && !lit ? 0.25 * fade : fade;
      const thick = lit ? 2.8 : family ? (trace.runs.length < 20 ? 1.4 : 1) : 1.8;
      for (const run of trace.runs) {
        const pairs = run.parts.some((part) => part.pairs);
        if (!run.series.free && trace.style !== 'dots' && (dense || pairs)) {
          if (!dense && !open) raster.begin(...room);
          open = true;
          const columns = trace.style === 'stems' ? fromBelow(run.columns, row.shown[0]) : run.columns;
          raster.draw(columns, heights, colour, thick * ratio, alpha, trace.dash?.map((v) => v * ratio));
          continue;
        }
        g.globalAlpha = alpha;
        g.strokeStyle = g.fillStyle = css(colour);
        g.lineWidth = thick;
        g.setLineDash(trace.dash ?? []);
        this.#stroke(g, trace, run, y, row);
        g.setLineDash([]);
        g.globalAlpha = 1;
      }
    }
    if (open) {
      g.save();
      g.setTransform(1, 0, 0, 1, 0, 0);
      raster.finish(g, Math.round(this.left * ratio), Math.round(3 * ratio));
      g.restore();
    }
  }

  /** Draws the samples of one run as lines on a canvas. */
  #stroke(g, trace, run, y, row) {
    const scale = this.plotWidth / (this.x1 - this.x0);
    const at = (x) => this.left + (x - this.x0) * scale;
    const { style } = trace;
    const spots = [];
    const base = row.height;
    let pen = false;
    let [lastX, lastY] = [0, 0];
    let begun = null;
    g.beginPath();
    for (const { x, y: ys, from, to } of run.parts) {
      for (let i = from; i <= to; i++) {
        const [px, py] = [at(x[i]), y(ys[i])];
        if (!isFinite(px) || !isFinite(py)) {
          if (pen && begun) spots.push(begun);
          pen = false;
          continue;
        }
        if (style === 'dots') {
          g.moveTo(px + 2.4, py);
          g.arc(px, py, 2.4, 0, 7);
          continue;
        }
        if (style === 'stems') {
          g.moveTo(px, base);
          g.lineTo(px, py);
          spots.push([px, py]);
          continue;
        }
        if (!pen) {
          g.moveTo(px, py);
          begun = [px, py];
        } else {
          // A loop can have far more samples than pixels.
          if (run.series.free && Math.abs(px - lastX) + Math.abs(py - lastY) < 0.4) continue;
          if (style === 'steps') g.lineTo(px, lastY);
          g.lineTo(px, py);
          begun = null;
        }
        pen = true;
        [lastX, lastY] = [px, py];
      }
    }
    if (pen && begun) spots.push(begun);
    if (style === 'dots') g.fill();
    else g.stroke();
    // Zoomed in to single samples, the samples show.
    if (style === 'line' && run.count < 40 && run.series.length > 60 && !this.whole) {
      for (const { x, y: ys, from, to } of run.parts) {
        for (let i = from; i <= to; i++) spots.push([at(x[i]), y(ys[i])]);
      }
    }
    if (!spots.length) return;
    g.beginPath();
    const size = style === 'stems' ? 3.6 : 2.6;
    for (const [px, py] of spots) {
      if (!isFinite(py)) continue;
      g.moveTo(px + size, py);
      g.arc(px, py, size, 0, 7);
    }
    g.fill();
  }

  /** Marks, limits and their texts. A text steps aside for a curve and for another text. */
  #labels(row, g, y, end) {
    const placed = [];
    const curves = row.traces.filter((trace) => this.shows(trace) && trace.runs.length === 1 && !trace.runs[0].series.free && trace.style !== 'stems');
    const crossed = (x, v, w) => {
      const from = Math.max(0, Math.floor((x - this.left) * this.ratio));
      const to = Math.ceil((x + w - this.left) * this.ratio);
      let count = 0;
      for (const { runs: [{ columns }] } of curves.slice(0, 12)) {
        for (let c = from; c <= to && c < columns.low.length; c += 4) {
          if (columns.low[c] <= columns.high[c] && y(columns.high[c]) < v + 4 && y(columns.low[c]) > v - 12) count++;
        }
      }
      return count;
    };
    const clearOf = (x, v, w) =>
      v > 12 && v < row.height - 4 &&
      !placed.some(([a, b, c]) => x < a + c + 6 && x + w + 6 > a && Math.abs(v - b) < 17);
    const place = (options, w) => {
      let best = [options[0][0], clamp(options[0][1], 13, row.height - 5)];
      let least = Infinity;
      for (const [x, v] of options) {
        const count = clearOf(x, v, w) ? crossed(x, v, w) : Infinity;
        if (count < least) [best, least] = [[x, v], count];
      }
      placed.push([...best, w]);
      return best;
    };
    g.font = LABEL;
    for (const mark of row.marks) {
      const [x, value] = mark.at;
      const [px, py] = [this.across(x), y(value)];
      if (!this.inside(x) || !(py > -20 && py < row.height + 20)) continue;
      const w = g.measureText(mark.text).width;
      const lit = mark.value != null && focus.value === `${this.hooks.result}:${mark.value}`;
      const sides = [px + 11, px - 11 - w].filter((left) => left > this.left && left + w < end - 4);
      const heights = [py + 4, py - 8, py + 18, py - 26, py + 36];
      const options = (sides.length ? sides : [px + 11]).flatMap((left) => heights.map((v) => [left, v]));
      const [tx, ty] = place(options, w);
      g.beginPath();
      g.arc(px, py, lit ? 5.5 : 4, 0, 7);
      g.fillStyle = ink.back;
      g.fill();
      g.strokeStyle = lit ? ink.a : ink.bus;
      g.lineWidth = 1.6;
      g.stroke();
      halo(g, mark.text, tx, ty, lit ? ink.a : ink.text);
    }
    for (const { at, text } of row.levels) {
      const py = y(at);
      if (!(py >= 0 && py <= row.height)) continue;
      const w = g.measureText(text).width;
      const x = end - 8 - w;
      halo(g, text, ...place([[x, py - 7], [x, py + 16]], w), ink.limit);
    }
    (row.bars?.limits ?? []).forEach((v, i) => {
      if (!this.inside(v)) return;
      const text = `Limit ${round(withUnit(v, this.unit))}`;
      const w = g.measureText(text).width;
      const x = i ? this.across(v) - 8 - w : this.across(v) + 8;
      halo(g, text, ...place([[x, 18], [x, 34]], w), ink.limit);
    });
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
      row.reading.textContent = this.#rowReading(row, g, pointer, files);
      this.#readings(row, pointer, files);
    }
    this.#paintAxis(pointer);
    const at = cursors?.[0] ?? pointer?.x ?? null;
    this.hooks.at?.(at);
    this.hooks.readings?.(cursors && this.#table(cursors, files));
    this.hooks.values?.(at == null ? null : (signal) => this.#written(signal, at, files));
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

  /** The run of a band under the pointer, or the bar of a histogram. */
  #rowReading(row, g, pointer, files) {
    if (row.bars && pointer) {
      const bar = row.bars.bars.find(([from, to]) => pointer.x >= from && pointer.x < to);
      return bar ? `${bar[2]} from ${withUnit(bar[0], this.unit)} to ${withUnit(bar[1], this.unit)}` : '';
    }
    const trace = row.traces.find((each) => each.runs.length > 1 && this.shows(each));
    if (!trace) return '';
    const idle = `${trace.runs.length.toLocaleString('en')} runs. Point at one to name it.`;
    if (pointer?.graph !== this || pointer.row !== row) return idle;
    const y = this.up(row);
    let near = null;
    let distance = 26;
    for (const run of trace.runs) {
      for (const value of [this.read(trace, run, pointer.x, files)].flat()) {
        const away = Math.abs(y(value) - pointer.y);
        if (away < distance) [near, distance] = [{ run, value }, away];
      }
    }
    if (!near) return idle;
    g.save();
    g.beginPath();
    g.rect(this.left, 3, this.plotWidth, row.height - 6);
    g.clip();
    g.strokeStyle = ink.text;
    g.lineWidth = 2.2;
    if (near.run.parts.some((part) => part.pairs)) {
      raster.begin(near.run.columns.low.length, Math.round((row.height - 6) * this.ratio));
      raster.draw(near.run.columns, (v) => (y(v) - 3) * this.ratio, ink.paper ? [0, 0, 0] : [255, 255, 255], 2.2 * this.ratio);
      g.setTransform(1, 0, 0, 1, 0, 0);
      raster.finish(g, Math.round(this.left * this.ratio), Math.round(3 * this.ratio));
    } else this.#stroke(g, trace, near.run, y, row);
    g.restore();
    return `${near.run.name}  ${withUnit(near.value, row.unit)}`;
  }

  /** A value as it stands in the legend and in the lists. */
  #written(signal, x, files) {
    if (signal.events) return digits(valueAt(signal.events, x), this.view.radix[+signal.key.split('.')[0]]);
    if (signal.runs.length > 1) return '';
    const row = this.rows[+signal.key.split('.')[0]];
    return this.#say(this.read(signal, signal.runs[0], x, files), row.unit);
  }

  #say(value, unit) {
    if (value === undefined) return '…';
    if (Array.isArray(value)) return value.map((v) => short(v, unit)).join(' / ') || '–';
    return short(value, unit);
  }

  /** The values beside the names in the title row. */
  #readings(row, pointer, files) {
    const { cursors } = this.view;
    const net = litNet();
    const lit = net && row.buttons.some(({ signal }) => signal.net === net);
    for (const { signal, button, values } of row.buttons) {
      const off = !this.shows(signal);
      button.classList.toggle('off', off);
      button.setAttribute('aria-pressed', !off);
      if (button.hidden) continue;
      button.classList.toggle('dim', !!lit && !off && signal.net !== net);
      button.classList.toggle('c2', !!cursors);
      const say = (x) => middle(this.#written(signal, x, files), row.lanes ? 12 : 40);
      if (cursors) {
        const [a, b] = cursors;
        values[0].textContent = say(a);
        values[1].textContent = say(b);
        values[2].textContent = this.#difference(signal, row, a, b, files, 'Δ ');
      } else {
        values[0].textContent = pointer ? say(pointer.x) : '';
        values[1].textContent = values[2].textContent = '';
      }
    }
  }

  #difference(signal, row, a, b, files, sign = '') {
    if (signal.events || signal.runs.length > 1) return '';
    const [from, to] = [a, b].map((x) => this.read(signal, signal.runs[0], x, files));
    return typeof from === 'number' && typeof to === 'number' ? sign + short(to - from, row.unit) : '';
  }

  /** The table of cursor readings in the panel. */
  #table([a, b], files) {
    const rows = [];
    for (const row of this.rows) {
      for (const signal of row.lanes ?? row.traces) {
        if (!signal.name || !this.shows(signal) || signal.runs?.length > 1) continue;
        // Past a few dozen nobody reads the table, and the list of traces has them all.
        if (rows.length === 40) return { apart: withUnit(b - a, this.unit), rows };
        rows.push({
          name: signal.name,
          unit: row.unit,
          colour: signal.colour,
          values: [a, b].map((x) => middle(this.#written(signal, x, files), row.lanes ? 9 : 40)).concat(this.#difference(signal, row, a, b, files)),
        });
      }
    }
    return { apart: withUnit(b - a, this.unit), rows };
  }

  /** The numbers under the graphs, with the places of the pointer and the cursors. */
  #paintAxis(pointer) {
    const width = this.axis.clientWidth || this.width;
    const g = clear(this.axisCanvas, width, AXIS - 6, this.ratio);
    const taken = [];
    const { cursors } = this.view;
    this.tags.forEach((tag, i) => {
      tag.hidden = !cursors;
      if (!cursors) return;
      const x = cursors[i];
      const other = cursors[1 - i];
      const text = `${'AB'[i]} ${this.precisely(x)}`;
      const inside = this.inside(x);
      let w = text.length * 7.3 + 12;
      const [px, po] = [this.across(x), this.across(other)];
      const near = inside && this.inside(other) && Math.abs(px - po) < w + 4;
      const half = (px + po) / 2;
      let left = px - w / 2;
      if (near) left = px < po || (px === po && !i) ? half - w - 1 : half + 1;
      const before = this.position(x) < this.x0;
      if (!inside) {
        // Outside the view, a tag waits at the edge and leads back to its cursor.
        w += 15;
        const beside = i === 1 && !this.inside(other) && this.position(other) < this.x0 === before;
        left = before ? this.left + (beside ? w + 11 : 0) : width - RIGHT - w - (beside ? w + 11 : 0);
      }
      left = clamp(left, 0, width - w);
      tag.classList.toggle('gone', !inside);
      tag.textContent = inside ? text : before ? `◂ ${text}` : `${text} ▸`;
      tag.style.left = `${left}px`;
      tag.style.width = `${w}px`;
      tag.setAttribute('aria-valuenow', x);
      tag.setAttribute('aria-valuetext', this.precisely(x));
      taken.push([left, left + w]);
    });
    g.textAlign = 'center';
    if (pointer) {
      const text = this.precisely(pointer.x);
      const w = text.length * 7.3 + 12;
      const left = clamp(this.across(pointer.x) - w / 2, this.left, width - w);
      g.fillStyle = ink.pointerBack;
      g.fillRect(left, 3, w, 19);
      g.font = '500 12px Mono, Plex, Signs';
      g.fillStyle = ink.text;
      g.fillText(text, left + w / 2, 17);
      taken.push([left, left + w]);
    } else if (cursors?.every((x) => this.inside(x))) {
      const text = `Δ ${withUnit(cursors[1] - cursors[0], this.unit)}`;
      const w = text.length * 7;
      const at = (this.across(cursors[0]) + this.across(cursors[1])) / 2;
      if (!taken.some(([a, b]) => at - w / 2 - 8 < b && at + w / 2 + 8 > a)) {
        g.font = SMALL;
        g.fillStyle = ink.text;
        g.fillText(text, at, 17);
        taken.push([at - w / 2, at + w / 2]);
      }
    }
    g.font = SMALL;
    g.fillStyle = ink.axis;
    g.textAlign = 'left';
    let last = -99;
    this.across0.major.forEach((v, i) => {
      const text = this.across0.labels[i];
      const w = text.length * 7;
      const left = Math.min(this.across(v) - w / 2, width - 2 - w);
      if (left < last + 14 || left < 0 || taken.some(([a, b]) => left - 7 < b && left + w + 7 > a)) return;
      last = left + w;
      g.fillText(text, left, 17);
    });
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

/** 90 and 180 degrees divide a circle better than 100. */
function degrees(low, high, count) {
  const rough = (high - low) / count;
  const step = rough > 120 ? 180 : rough > 55 ? 90 : 45;
  const out = [];
  for (let v = Math.ceil(low / step) * step; v <= high; v += step) out.push(v);
  return out;
}

/** The lines of a spectrum stand on the lower edge. */
function fromBelow({ low, high }, edge) {
  return { low: low.map((v, i) => (v <= high[i] ? edge : v)), high };
}

/** A text with a dark edge, so a line under it does not cut it. */
export function halo(g, text, x, y, colour, align = 'left') {
  g.font = LABEL;
  g.textAlign = align;
  g.lineJoin = 'round';
  g.lineWidth = 5;
  g.strokeStyle = ink.back;
  g.strokeText(text, x, y);
  g.fillStyle = colour;
  g.fillText(text, x, y);
}

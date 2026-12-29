// What is on screen: the circuit above, and the chosen graphs below it.

import { h } from './dom.js';
import { CircuitPane } from './circuit.js';
import { FigurePane } from './figure.js';
import { focus, light } from './focus.js';

/** A pane that is narrower than this lays its panel over the graph. */
const NARROW = 700;
const phone = matchMedia('(max-width: 680px)');

export class View {
  /** `changed` is called when the reader changes something that an address can hold. */
  constructor(root, design, store, { embed = false, changed = () => {} } = {}) {
    Object.assign(this, { root, design, store, embed });
    this.ready = false;
    this.changed = () => this.ready && changed();
    /** What the reader chose for each figure. It outlives the pane. */
    this.views = new Map();
    /** The figures on screen, as entries of the design. */
    this.chosen = [];
    this.panes = new Map();
    this.split = 0.5;
    this.circuit = new CircuitPane(design, {}, this);
    this.graphs = h('div.graphs');
    this.grip = h('div.grip', {
      role: 'separator',
      'aria-orientation': 'horizontal',
      'aria-label': 'Divide the page between the circuit and the graph',
      tabindex: embed ? -1 : 0,
    });
    this.note = h('div.hint', { hidden: true }, 'Hold Ctrl to zoom');
    root.replaceChildren(this.circuit.element, h('div.low', null, this.graphs), this.grip, ...(embed ? [this.note] : []));
    this.#divide();
    this.resize = new ResizeObserver(() => {
      this.#arrange();
      this.#panels();
    });
    this.resize.observe(this.graphs);
    this.resize.observe(root);
    // What a pane asks of the page around it.
    for (const ask of ['hint', 'plot', 'findPart', 'aboutNet', 'showTop']) this[ask] = this[ask].bind(this);
  }

  viewOf(entry) {
    if (!this.views.has(entry.id)) this.views.set(entry.id, {});
    return this.views.get(entry.id);
  }

  get top() {
    return this.circuit.top;
  }

  // ---------------------------------------------------------- what is chosen

  /** Shows a sheet, a text or the notes. `asked` when the reader chose it in the list. */
  showTop(top, asked = false) {
    const enlarged = this.enlarged && this.enlarged !== this.circuit;
    this.circuit.show(top);
    this.#shape();
    if (asked && enlarged) this.enlarge(this.circuit);
    this.#panels();
    if (asked && phone.matches) this.circuit.element.scrollIntoView();
    this.changed();
  }

  /** Shows figures, in the order of the list. Those already on screen keep their zoom. */
  showFigures(entries, asked = false) {
    const before = this.chosen;
    const { enlarged } = this;
    this.chosen = this.design.figures.filter((entry) => entries.includes(entry));
    for (const [entry, pane] of this.panes) {
      if (this.chosen.includes(entry)) continue;
      if (enlarged === pane) this.enlarged = null;
      pane.end();
      this.panes.delete(entry);
    }
    const drawn = this.chosen.filter((entry) => entry.figure.content.is !== 'circuit');
    // The panes stand in the page before they load, because a graph needs its size.
    this.root.classList.toggle('many', this.chosen.length > 1);
    drawn.forEach((entry, i) => {
      if (!this.panes.has(entry)) this.panes.set(entry, new FigurePane(entry, this.viewOf(entry), this));
      const { element } = this.panes.get(entry);
      if (this.graphs.children[i] !== element) this.graphs.insertBefore(element, this.graphs.children[i] ?? null);
    });
    const listed = this.chosen.find((entry) => entry.figure.content.is === 'circuit');
    this.circuit.annotate(listed ?? this.chosen.find((entry) => entry.figure.on_circuit), !!listed);
    light('value', null);

    const fresh = this.chosen.find((entry) => !before.includes(entry)) ?? this.chosen[0];
    const pane = fresh && (this.panes.get(fresh) ?? this.circuit);
    this.#shape();
    if (asked && enlarged && pane) this.enlarge(pane === this.circuit && !this.panes.size ? null : pane);
    this.#arrange();
    this.#panels();
    if (asked && pane && phone.matches) pane.element.scrollIntoView();
    this.changed();
  }

  close(pane) {
    this.showFigures(this.chosen.filter((entry) => entry !== pane.entry));
  }

  /** A click on a net keeps it lit, and shows a graph of it when none is on screen. */
  plot(net) {
    if (!net || net === focus.pinned) return light('pinned', null);
    light('pinned', net);
    const others = this.design.figuresOf(net);
    if (!others.length || others.some((entry) => this.chosen.includes(entry))) return;
    if (this.enlarged) this.enlarge(null);
    this.showFigures([others[0]]);
  }

  aboutNet(net) {
    const found = this.design.figuresOf(net);
    if (!found.length) return '';
    return found.some((entry) => this.chosen.includes(entry)) ? 'Click to keep it highlighted' : 'Click to see it on a graph';
  }

  /** Shows the row of a part in the tables and lists on screen. */
  findPart(part) {
    for (const { graph } of this.panes.values()) graph.find?.(part);
    for (const row of this.root.querySelectorAll('.info [data-part]')) {
      if (row.dataset.part !== part) continue;
      row.scrollIntoView({ block: 'nearest' });
      row.classList.add('now');
      setTimeout(() => row.classList.remove('now'), 1200);
    }
  }

  // --------------------------------------------------------------- the panes

  get #all() {
    return [this.circuit, ...this.panes.values()];
  }

  /** Gives one pane the whole window, or takes it back. */
  enlarge(pane) {
    if (this.embed) return;
    this.enlarged = pane && pane !== this.enlarged ? pane : null;
    for (const each of this.#all) {
      const on = each === this.enlarged;
      each.element.classList.toggle('large', on);
      if (!each.maxButton) continue;
      each.maxButton.classList.toggle('on', on);
      each.maxButton.setAttribute('aria-pressed', on);
      each.maxButton.title = on ? 'Back to the normal size' : 'Enlarge';
    }
    this.#panels();
  }

  toggleInfo(pane, on = !pane.element.classList.contains('open')) {
    this.viewOf(pane.entry).info = on;
    this.#panels();
  }

  /** The panel starts open beside a single wide graph. */
  #panels() {
    for (const pane of this.#all) {
      const { element, entry } = pane;
      const slim = element.clientWidth < NARROW;
      element.classList.toggle('slim', slim);
      if (!pane.infoButton) continue;
      const start = pane === this.circuit || (!slim && this.panes.size === 1);
      pane.open(this.viewOf(entry).info ?? start);
    }
  }

  /** The number of columns that brings the graphs closest to a good shape. */
  #arrange() {
    const { graphs } = this;
    const panes = [...graphs.children];
    const [n, width, height] = [panes.length, graphs.clientWidth, graphs.clientHeight];
    if (!n || !width) return;
    if (phone.matches) {
      graphs.style.gridTemplate = '';
      panes.forEach(({ style }) => (style.gridRow = style.gridColumn = ''));
      return;
    }
    let best = [Infinity, 1];
    for (let columns = 1; columns <= Math.min(n, 5); columns++) {
      const rows = Math.ceil(n / columns);
      const [w, tall] = [width / columns, height / rows];
      const score = Math.abs(Math.log(w / tall / 1.35)) + (columns * rows - n) * 0.1 + (w < 340 ? 3 : 0) + (tall < 150 ? 2 : 0);
      if (score < best[0]) best = [score, columns];
    }
    const [, columns] = best;
    const rows = Math.ceil(n / columns);
    const free = columns * rows - n;
    graphs.style.gridTemplate = `repeat(${rows}, minmax(${rows > 1 ? 170 : 0}px, 1fr)) / repeat(${columns}, minmax(0, 1fr))`;
    panes.forEach(({ style }, i) => {
      // One free place goes to the first graph, and more of them to the last.
      const tall = free === 1 && rows === 2;
      style.gridRow = tall && !i ? 'span 2' : '';
      style.gridColumn = free && !tall && i === n - 1 ? `span ${free + 1}` : '';
    });
  }

  /** With no circuit or no graph, the other one has the window. */
  #shape() {
    const { root, grip, split } = this;
    const none = !this.top && !this.circuit.entry;
    const one = none || !this.panes.size;
    root.classList.toggle('no-top', none);
    root.classList.toggle('no-low', !this.panes.size);
    root.style.gridTemplateRows = one ? 'minmax(0, 1fr)' : `minmax(0, ${split}fr) minmax(0, ${1 - split}fr)`;
    grip.hidden = one;
    grip.style.top = `calc(${split * 100}% - 4px)`;
    grip.setAttribute('aria-valuenow', Math.round(split * 100));
  }

  #divide() {
    const { grip, root } = this;
    const cut = (part) => {
      this.split = Math.max(0.15, Math.min(0.85, part));
      this.#shape();
    };
    grip.addEventListener('pointerdown', (event) => {
      event.preventDefault();
      grip.setPointerCapture(event.pointerId);
      const box = root.getBoundingClientRect();
      const move = (next) => cut((next.clientY - box.top) / box.height);
      grip.addEventListener('pointermove', move);
      grip.addEventListener('lostpointercapture', () => grip.removeEventListener('pointermove', move), { once: true });
    });
    grip.addEventListener('dblclick', () => cut(0.5));
    grip.addEventListener('keydown', (event) => {
      const by = { ArrowUp: -0.04, ArrowDown: 0.04 }[event.key];
      if (!by) return;
      event.preventDefault();
      cut(this.split + by);
    });
  }

  /** Says how to zoom in a frame, where the wheel belongs to the page around it. */
  hint() {
    this.note.hidden = false;
    clearTimeout(this.hinting);
    this.hinting = setTimeout(() => (this.note.hidden = true), 1100);
  }

  /** Draws everything again, sharper and in the colours of paper, or as it was. */
  paper(on) {
    this.circuit.sheet?.settle();
    for (const { graph } of this.panes.values()) {
      if (!graph.ready) continue;
      graph.paper?.(on);
      graph.layout?.();
      graph.draw?.(on ? 3 : undefined);
    }
  }
}

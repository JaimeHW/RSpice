// A pane with one graph or table: its title row, the graph, and the panel.

import { h, icon, press, save } from './dom.js';
import { deliver, figureFiles } from './downloads.js';
import { joined } from './format.js';
import { Info } from './info.js';
import { Plane } from './plane.js';
import { rootsPlane } from './roots.js';
import { Strips } from './strips.js';
import { Table } from './table.js';

export const tool = (which, title, onclick) => h('button.ico', { title, 'aria-label': title, onclick }, icon(which));
export const gap = () => h('s');

/** The words a graph that ran before the last change carries. */
export const STALE = 'Simulated before the last schematic change';

/** Gives the picture of a canvas to the visitor. */
export const savePicture = (canvas, title) => canvas.toBlob((blob) => save(blob, `${title.replace(/[\\/:*?"<>|]+/g, ' ')}.png`));

/** Names that stand for the same axis, so the pointer shows on all of them. */
function axisOf({ result, figure: { content } }) {
  if (content.is !== 'strips') return null;
  const { unit = '', log } = content.x;
  return unit === 'Hz' ? `Hz ${!!log}` : `${result} ${unit}`;
}

/** Where the readings of a network stand before anybody points at the graph. */
function firstFrequency({ set, figure }) {
  const own = figure.content.cursors ? figure : set.figures.find(({ content }) => content.is === 'strips' && content.x.unit === 'Hz' && content.cursors);
  return own?.content.cursors[0];
}

export class FigurePane {
  /** `view` is what the reader chose for this graph, and `pane` the page around it. */
  constructor(entry, view, pane) {
    const { figure, title, set } = entry;
    const { content } = figure;
    const { store, embed } = pane;
    Object.assign(this, { entry, view, pane });
    const kind = content.is;
    this.body = h('div.cv.fig');
    const hooks = {
      store,
      embed,
      title,
      result: entry.result,
      key: axisOf(entry),
      changed: pane.changed,
      hint: pane.hint,
      failed: (again) => this.#failed(again),
      toggleCursors: () => this.#cursors(),
      listTraces: () => this.#listTraces(),
      at: (x) => this.info?.network?.show(x),
      readings: (readings) => this.info?.showCursors(readings),
      values: (read) => this.info?.showValues(read),
      hit: (hit) => this.info?.showHit(hit),
    };
    if (kind === 'table') this.graph = new Table(this.body, content, view, hooks);
    else if (kind === 'roots') this.graph = new Plane(this.body, rootsPlane(content), view, hooks);
    else if (kind === 'plane') this.graph = new Plane(this.body, content, view, hooks);
    else this.graph = new Strips(this.body, content, view, hooks);

    this.element = h('section.pane', { 'aria-label': title });
    if (embed) this.element.append(this.body);
    else {
      const extra = kind === 'strips' && content.strips.some((strip) => (strip.traces?.length ?? 0) > 8);
      this.info = new Info(entry, { store, extra, first: content.network && firstFrequency(entry) });
      this.info.graph = this.graph;
      this.element.append(
        h('header', { ondblclick: (event) => event.target.closest('button, input') || pane.enlarge(this) },
          h('b.nm', { title: `${title}, ${set.name}`, dir: 'auto' }, title),
          set.stale ? h('p.say.old', null, icon('warning'), STALE) : h('p.say', { dir: 'auto' }, joined(set.about ?? '')),
          this.#tools(kind)),
        h('div.bd', null, this.body, this.info.any && this.info.element));
    }
    this.start();
  }

  #tools(kind) {
    const { graph, entry, pane, info } = this;
    const { content } = entry.figure;
    const files = figureFiles(entry, pane.store);
    const tools = [];
    if (kind === 'strips') {
      this.ab = h('button.ico.ab', { 'aria-pressed': !!this.view.cursors, title: 'Measure with two cursors (C)', 'aria-label': 'Measure with two cursors', onclick: () => this.#cursors() }, 'A|B');
      this.ab.classList.toggle('on', !!this.view.cursors);
      tools.push(this.ab);
    }
    if (kind === 'table') {
      if (graph.searched) {
        const words = content.rows.here?.some((row) => row.part) ?? true ? 'Find a part' : 'Find a row';
        const seek = h('input.fld.seek', { placeholder: words, 'aria-label': words, oninput: () => graph.seek(seek.value) });
        tools.push(seek, gap());
      }
    } else {
      const out = tool('out', 'Zoom out', () => graph.zoom(2));
      const more = tool('in', 'Zoom in. Or drag a box on the graph, or turn the wheel.', () => graph.zoom(0.5));
      out.classList.add('zoom');
      more.classList.add('zoom');
      tools.push(out, more, tool('fit', 'Fit', () => graph.fit()), gap());
      tools.push(tool('picture', 'Save picture', () => graph.ready && savePicture(graph.picture(), entry.title)));
    }
    if (files.length) {
      const data = tool('download', 'Download the data', async () => {
        data.disabled = true;
        try {
          await deliver(files, `${files[0].name.replace(/\.\w+$/, '')}.zip`);
        } catch {
          this.#failed(() => data.click(), 'The data could not be loaded.');
        }
        data.disabled = false;
      });
      tools.push(data);
    }
    tools.push(gap());
    if (info.any) {
      this.infoButton = h('button.txt.inf', { title: info.title, onclick: () => pane.toggleInfo(this) }, icon('info'), 'Info', info.bad > 0 && h('u'));
      tools.push(this.infoButton);
    }
    this.maxButton = tool('enlarge', 'Enlarge', () => pane.enlarge(this));
    this.maxButton.classList.add('max');
    const close = tool('close', 'Close this graph', () => pane.close(this));
    close.classList.add('shut');
    tools.push(this.maxButton, close);
    return h('span.tools', null, tools);
  }

  /** Loads the numbers and draws. Says so when that takes a moment. */
  async start() {
    const slow = setTimeout(() => {
      this.waiting = h('p.wait', null, 'Loading…');
      this.body.append(this.waiting);
    }, 400);
    try {
      await this.graph.start();
      this.#failed(null);
    } catch (error) {
      console.error(error);
      this.#failed(() => this.start());
    }
    clearTimeout(slow);
    this.waiting?.remove();
  }

  /** Says that something is missing. The rest of the page goes on. */
  #failed(again, words = 'Part of this could not be loaded.') {
    this.problem?.remove();
    this.problem = null;
    if (!again) return;
    this.problem = h('p.problem', { role: 'alert' }, icon('warning'), words, h('button', { onclick: () => { this.#failed(null); again(); } }, 'Try again'));
    this.body.parentElement.append(this.problem);
  }

  #cursors() {
    if (this.graph.ready && this.ab) press(this.ab, this.graph.toggleCursors());
  }

  #listTraces() {
    this.pane.toggleInfo(this, true);
    this.info.toggleSignals(this.graph);
    this.graph.ask(false);
  }

  /** Opens or closes the panel. */
  open(on) {
    if (this.element.classList.contains('open') !== on) {
      this.element.classList.toggle('open', on);
      this.graph.fold?.();
    }
    if (this.infoButton) press(this.infoButton, on);
  }

  end() {
    this.graph.end();
    this.info?.end();
    this.element.remove();
  }
}

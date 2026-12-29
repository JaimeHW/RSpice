// A table that fills its pane. Only the rows near the screen are in the page,
// so a table can be as long as the analysis.

import { h, svg } from './dom.js';
import { lights } from './focus.js';
import { split } from './format.js';
import { cellOf, sorted } from './rows.js';
import { Series } from './series.js';

/** Rows that are put into the page together. */
const CHUNK = 50;
/** The height of a row in a table that scrolls, as in the style sheet. */
const ROW = 25;
/** Browsers cannot scroll further than some 17 million pixels. */
const PAGE = 100_000;
/** A table that is longer than this can be searched. */
const SEARCHED = 40;
/** So many rows go on paper. */
const PRINTED = 2000;

const chevron = () => svg('svg', { viewBox: '0 0 8 8', 'aria-hidden': 'true' }, svg('path', { d: 'M1 2.5l3 3 3-3' }));

export class Table {
  constructor(host, content, view, hooks) {
    Object.assign(this, { host, content, view, hooks });
    this.columns = content.columns;
    this.sort = view.sort ?? (content.sort == null ? null : { column: content.sort, down: true });
    this.query = '';
    this.page = 0;
  }

  async start() {
    const { rows } = this.content;
    if (rows.samples) {
      this.series = new Series(this.hooks.store, rows.samples.data);
      this.count = this.series.length;
      await this.#samples(0, Math.min(this.count, CHUNK));
    } else {
      this.rows = rows.here ?? (await this.hooks.store.json(rows.file));
      this.count = this.rows.length;
    }
    if (this.ended) return;
    this.ready = true;
    this.#build();
    this.#order();
  }

  /** Whether the pane offers a box to search in. */
  get searched() {
    const { rows } = this.content;
    return !rows.samples && (rows.here?.length ?? Infinity) > SEARCHED;
  }

  // ----------------------------------------------------------- the elements

  #build() {
    this.bars = this.columns.findIndex((column) => column.bars);
    if (this.bars >= 0) {
      const values = this.rows.map(({ cells }) => cellOf(cells[this.bars], this.columns[this.bars].unit).number ?? 0);
      const low = values.reduce((a, b) => Math.min(a, b), 0);
      const high = values.reduce((a, b) => Math.max(a, b), 0);
      this.scale = [low, high - low || 1];
    }
    const columns = this.#widths();
    this.table = h('table', { style: this.least }, columns, this.#head());
    this.box = h('div.tb', { tabindex: 0 }, this.table);
    this.host.classList.add('tw');
    this.host.replaceChildren(this.box);
    if (this.series && this.count > PAGE) this.host.append(this.#pages());
    // Rows are written when they come near, and taken out again when they are far away.
    this.near = new IntersectionObserver((entries) => {
      for (const { target, isIntersecting } of entries) {
        if (isIntersecting) this.#fill(target);
        else this.#empty(target);
      }
    }, { root: this.box, rootMargin: '800px' });
  }

  /**
   * Room for what each column holds. The column with bars takes the rest, and a
   * table that needs more than the pane has scrolls sideways.
   */
  #widths() {
    const { columns, bars } = this;
    // The units of a column stand below each other, so all are as wide as the longest.
    this.units = [];
    const needs = columns.map((column, i) => {
      let [text, digits, units] = [0, this.rows ? 0 : 10, column.unit ? column.unit.length + 1 : 0];
      for (const { cells } of this.rows ?? []) {
        const { number, unit, text: words = '' } = cellOf(cells[i], column.unit);
        if (number === undefined) text = Math.max(text, words.length);
        else {
          const [value, name] = split(number, unit);
          digits = Math.max(digits, value.length);
          units = Math.max(units, name.length);
        }
      }
      this.units[i] = units;
      const cell = Math.max(Math.min(34, text) * (i ? 7 : 7.8), digits && digits * 7.4 + units * 10.7 + 5);
      const edge = i === columns.length - 1 ? 24 : digits ? 8 : 16;
      return Math.round(Math.max(cell, column.name.length * 6.4 + 14) + edge);
    });
    const sum = (list) => list.reduce((all, need) => all + need, bars >= 0 ? 100 : 0);
    const [all, few] = [sum(needs), sum(needs.filter((_, i) => !columns[i].optional))];
    const width = (need) => (bars >= 0 ? `${need + 4}px` : `${(need / all) * 100}%`);
    this.least = { '--all': `${all}px`, '--few': `${few}px` };
    return h('colgroup', null, columns.flatMap((column, i) => [
      h(`col${column.optional ? '.opt' : ''}`, { style: { width: width(needs[i]) } }),
      i === bars && h('col'),
    ]));
  }

  #head() {
    this.heads = this.columns.map((column, i) => {
      const kind = `${column.numbers ? '.n' : ''}${i === this.bars ? '.w' : ''}${column.optional ? '.opt' : ''}`;
      const name = h('bdi', null, column.name);
      if (this.series) return h(`th${kind}`, { scope: 'col' }, name);
      return h(`th${kind}`, { scope: 'col' }, h('button', { title: 'Sort by this column', onclick: () => this.#sortBy(i) }, name, chevron()));
    });
    return h('thead', null, h('tr', null, this.heads.flatMap((head, i) => [head, i === this.bars && h('td')])));
  }

  /** Steps through a table of samples that is too long to scroll. */
  #pages() {
    const pages = Math.ceil(this.count / PAGE);
    const say = () => {
      const from = this.page * PAGE;
      return `Rows ${(from + 1).toLocaleString('en')} to ${Math.min(this.count, from + PAGE).toLocaleString('en')} of ${this.count.toLocaleString('en')}`;
    };
    const text = h('span', { 'aria-live': 'polite' }, say());
    const go = (by) => {
      this.page = Math.max(0, Math.min(pages - 1, this.page + by));
      text.textContent = say();
      [back.disabled, on.disabled] = [this.page === 0, this.page === pages - 1];
      this.#order();
    };
    const back = h('button.txt', { onclick: () => go(-1), disabled: true }, 'Earlier');
    const on = h('button.txt', { onclick: () => go(1) }, 'Later');
    return h('div.pages', null, text, back, on);
  }

  // --------------------------------------------------------------- the order

  #sortBy(column) {
    this.sort = { column, down: this.sort?.column === column ? !this.sort.down : true };
    this.view.sort = this.sort;
    this.#order();
  }

  /** Shows the rows that have a text in one of their cells. */
  seek(query) {
    this.query = query.trim().toLowerCase();
    if (this.ready) this.#order();
  }

  #order() {
    const { sort, query } = this;
    let shown;
    if (this.series) {
      shown = { length: Math.min(PAGE, this.count - this.page * PAGE) };
    } else {
      shown = sort ? sorted(this.rows, sort.column, sort.down) : this.rows.map((_, i) => i);
      if (query) {
        shown = shown.filter((i) => this.rows[i].cells.some((cell) => cellOf(cell).text?.toLowerCase().includes(query)));
      }
    }
    this.shown = shown;
    this.heads.forEach((head, i) => {
      const on = sort?.column === i && !this.series;
      const numbers = this.columns[i].numbers;
      head.classList.toggle('on', on);
      head.classList.toggle('up', on && sort.down !== !!numbers);
      if (on) head.setAttribute('aria-sort', sort.down === !!numbers ? 'descending' : 'ascending');
      else head.removeAttribute('aria-sort');
    });
    this.near.disconnect();
    this.table.querySelectorAll('tbody').forEach((body) => body.remove());
    this.box.scrollTop = 0;
    this.table.style.setProperty('--rows', shown.length + 1);
    // A short table grows to fill the pane, so its rows have no fixed height.
    this.whole = shown.length <= CHUNK;
    this.table.classList.toggle('long', !this.whole);
    this.table.setAttribute('aria-rowcount', shown.length + 1);
    if (!shown.length) {
      this.table.append(h('tbody', null, h('tr.nil', null, h('td', { colspan: this.columns.length + 1 }, query ? 'Nothing has that name.' : 'This table is empty.'))));
      return;
    }
    for (let from = 0; from < shown.length; from += CHUNK) {
      const body = h('tbody', { 'data-from': from });
      this.table.append(body);
      if (this.whole) this.#fill(body);
      else {
        this.#empty(body);
        this.near.observe(body);
      }
    }
  }

  #empty(body) {
    const rows = Math.min(CHUNK, this.shown.length - body.dataset.from);
    body.replaceChildren(h('tr.away', { style: { height: `${rows * ROW}px` } }));
  }

  async #fill(body) {
    const from = +body.dataset.from;
    const to = Math.min(this.shown.length, from + CHUNK);
    if (this.series) {
      const start = this.page * PAGE;
      try {
        await this.#samples(start + from, start + to);
      } catch {
        this.hooks.failed(() => this.#fill(body));
        return;
      }
      this.hooks.failed(null);
      if (!body.isConnected) return;
    }
    const rows = [];
    for (let i = from; i < to; i++) rows.push(this.#row(i));
    body.replaceChildren(...rows);
  }

  /** Loads the blocks that hold some samples. */
  #samples(from, to) {
    const files = new Set();
    const { x, columns } = this.series.levels[0];
    x.missing(from, to - 1, files);
    this.content.rows.samples.columns.forEach((column) => columns[column].missing(from, to - 1, files));
    return this.series.load(files);
  }

  #row(place) {
    const { columns } = this;
    let cells;
    let part;
    if (this.series) {
      const i = this.page * PAGE + place;
      const { x, columns: all } = this.series.levels[0];
      cells = [x.value(i), ...this.content.rows.samples.columns.map((column) => all[column].value(i))];
    } else {
      const row = this.rows[this.shown[place]];
      ({ cells, part } = row);
    }
    const digits = this.series ? 7 : 4;
    const row = h('tr', { 'aria-rowindex': place + 2 }, columns.flatMap((column, i) => {
      const cell = cellOf(cells[i], column.unit);
      const kind = `${column.numbers ? '.n' : ''}${column.optional ? '.opt' : ''}`;
      const out = [];
      if (cell.number !== undefined) {
        const [number, unit] = split(cell.number, cell.unit, digits);
        out.push(h(`td${kind}${cell.number ? '' : '.z'}`, null, h('b', null, number), unit && h('i', { style: { 'min-width': `${this.units[i] * 0.82}em` } }, unit)));
      } else {
        out.push(h(`${i ? 'td' : 'th'}${kind}`, { title: cell.text, scope: i ? null : 'row' }, h('bdi', null, cell.text)));
      }
      if (i === this.bars) out.push(this.#bar(cell.number));
      return out;
    }));
    if (part) {
      row.dataset.part = part;
      lights(row, { part });
    }
    return row;
  }

  #bar(value) {
    const [low, all] = this.scale;
    const bar = h('td.b', { style: { '--zero': `${(-low / all) * 100}%` } });
    if (value) {
      bar.append(h('s', { style: { left: `${((Math.min(0, value) - low) / all) * 100}%`, width: `${(Math.abs(value) / all) * 100}%` } }));
    }
    return bar;
  }

  // --------------------------------------------------------------- the rest

  /** Brings the row of a part into view. */
  find(part) {
    if (this.series || !this.ready) return;
    const place = this.shown.findIndex((i) => this.rows[i].part === part);
    if (place < 0) return;
    if (!this.whole) this.box.scrollTop = Math.max(0, place * ROW - this.box.clientHeight / 2);
    // The rows are written once the browser has seen that they are near.
    setTimeout(() => {
      const row = [...this.table.querySelectorAll('tr[data-part]')].find((each) => each.dataset.part === part);
      row?.scrollIntoView({ block: 'nearest' });
      row?.classList.add('now');
      setTimeout(() => row?.classList.remove('now'), 1200);
    }, 60);
  }

  /** Paper has no scroll bar, so the first rows are all written. */
  paper(on) {
    if (this.whole) return;
    if (!on) return this.#order();
    this.near.disconnect();
    const bodies = [...this.table.querySelectorAll('tbody')];
    bodies.splice(PRINTED / CHUNK).forEach((body) => body.remove());
    bodies.forEach((body) => this.#fill(body));
  }

  end() {
    this.ended = true;
    this.near?.disconnect();
  }
}

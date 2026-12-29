// The panel beside a graph or a circuit: cursor readings, measured values and
// their limits, the author's note, and lists of values.

import { h, icon, name } from './dom.js';
import { light, lights } from './focus.js';
import { joined, middle, minus, significant, withUnit } from './format.js';
import { css } from './ink.js';
import { rootRows, rootSign } from './roots.js';
import { Series } from './series.js';

const SIGNS = {
  pass: () => h('span.pass', { title: 'Within the limit' }, icon('pass')),
  fail: () => h('span.fail', { title: 'Outside the limit' }, icon('close')),
  unknown: () => h('span.none', { title: 'Not measured' }, icon('none')),
  'no-limit': () => h('span'),
};
export const failed = () => SIGNS.fail();

/** The number of a value stands out from its unit. */
function strong(text) {
  const [, number, rest] = /^([−+-]?[\d.,]+(?: ± j [\d.,]+)?)?([^]*)$/.exec(joined(text));
  return number ? [h('b', null, number), rest] : [rest];
}

function measured(result, { index, name: title, value, limit, verdict = 'no-limit', why }) {
  const about = why || (limit && (/^\d[\d,]* of /.test(limit) ? limit : `Limit: ${limit}`));
  const row = h(
    `div${verdict === 'fail' ? '.bad' : ''}`,
    null,
    h('dt', null, name(joined(title))),
    h('dd', null, value ? strong(value) : 'Not measured'),
    value ? SIGNS[verdict]() : SIGNS.unknown(),
    about && h('i', { dir: 'auto' }, joined(about)),
  );
  return lights(row, { value: `${result}:${index}` });
}

function list({ name: title, about, rows }) {
  return [
    title && h('h4', null, name(title), h('i', { dir: 'auto' }, about ?? '')),
    h('dl.ls', null, rows.map((row) => {
      const line = h('div', null,
        h('dt', null, name(joined(row.name))),
        h('dd', null, strong(row.value)),
        row.about && h('i', { dir: 'auto' }, joined(row.about)));
      if (row.part) line.dataset.part = row.part;
      return lights(line, { net: row.net, part: row.part });
    })),
  ];
}

/** Poles and zeros. A row and its marks on the plane light up together. */
function roots(info, content) {
  const rows = rootRows(content);
  info.roots = [];
  return h('dl.ls', null, rows.map((row) => {
    const line = h('div', null,
      h('dt', null, h('em', { style: { color: css(row.colour) } }, rootSign(row.mark)), name(row.name)),
      h('dd', null, strong(row.value)),
      row.about && h('i', null, row.about));
    line.addEventListener('mouseenter', () => info.graph?.mark(...row.roots[0]));
    line.addEventListener('mouseleave', () => info.graph?.mark(null));
    info.roots.push([line, row.roots]);
    return line;
  }));
}

export class Info {
  /** `entry` is a figure of the design, and `extra` says that the graph has more names than fit. */
  constructor(entry, { store, extra, first }) {
    const { figure, values, note, result } = entry;
    const { content } = figure;
    this.entry = entry;
    this.bad = values.filter((value) => value.verdict === 'fail').length;
    this.cursors = h('div.cur', { hidden: true });
    this.signals = h('div.tl', { hidden: true });
    this.element = h('div.info', { role: 'region', 'aria-label': 'Values' }, this.cursors, this.signals);
    const has = values.length || note.length || figure.lists?.length || content.network || content.is === 'roots';
    this.any = !!(has || extra);
    if (values.length) this.element.append(h('dl', null, values.map((value) => measured(result, value))));
    note.forEach((text) => this.element.append(h('p', { dir: 'auto' }, joined(text))));
    if (content.is === 'roots') this.element.append(roots(this, content));
    for (const each of figure.lists ?? []) this.element.append(...list(each).filter(Boolean));
    if (content.network) {
      this.network = new Network(content, store, first);
      this.element.append(this.network.element);
    }
  }

  /** The button that opens the panel says when something is outside its limit. */
  get title() {
    if (this.bad > 1) return `${this.bad} values are outside their limits`;
    return this.bad ? 'One value is outside its limit' : 'Show or hide the values';
  }

  /** Readings at the two cursors. */
  showCursors(readings) {
    this.cursors.hidden = !readings;
    if (!readings) return;
    this.cursors.replaceChildren(h('table', null,
      h('tr', null, h('th', null, `Δ ${readings.apart}`), h('th.a', null, 'A'), h('th', null, 'B'), h('th', null, 'B − A')),
      readings.rows.map((row) => h('tr', null,
        h('td', { title: row.name }, h('em', { style: { background: css(row.colour) } }), name(middle(row.name, 13)), h('i', null, ` ${row.unit}`)),
        row.values.map((value) => h('td', null, value))))));
  }

  /** Lights the row of the root under the pointer. */
  showHit(hit) {
    for (const [line, places] of this.roots ?? []) {
      line.classList.toggle('on', !!hit && places.some(([curve, i]) => curve === hit.curve && i === hit.i));
    }
  }

  /** The list of every trace, to find and to hide. */
  toggleSignals(graph) {
    const { signals: box } = this;
    box.hidden = !box.hidden;
    if (box.hidden) {
      this.values = null;
      return;
    }
    const all = graph.signals;
    const { off } = graph.view;
    const rows = all.map((signal) => {
      const reading = h('u');
      const button = h('button', { title: signal.name, onclick: () => { graph.toggle(signal); mark(); } },
        h('em', { style: { '--c': css(signal.colour) } }), h('span', null, name(middle(signal.name, 30))), reading);
      lights(button, { net: signal.net });
      return { signal, button, reading, name: signal.name.toLowerCase() };
    });
    const mark = () => rows.forEach(({ signal, button }) => {
      button.classList.toggle('off', off.has(signal.key));
      button.setAttribute('aria-pressed', !off.has(signal.key));
    });
    const every = (on) => () => {
      off.clear();
      if (!on) all.forEach((signal) => off.add(signal.key));
      mark();
      graph.layout?.();
      graph.ask(true);
      graph.hooks.changed();
    };
    const seek = h('input.fld', { placeholder: 'Find a trace', 'aria-label': 'Find a trace', oninput: () => {
      const query = seek.value.trim().toLowerCase();
      rows.forEach((row) => (row.button.hidden = !row.name.includes(query)));
    } });
    box.replaceChildren(
      h('h4', null, `${all.length} traces`, h('button', { onclick: every(true) }, 'Show all'), h('button', { onclick: every(false) }, 'Hide all')),
      ...(all.length > 20 ? [seek] : []),
      h('div', null, rows.map((row) => row.button)),
    );
    mark();
    this.values = rows;
    box.scrollIntoView({ block: 'nearest' });
  }

  /** The value of every trace in the list at the pointer. */
  showValues(read) {
    const box = this.values && this.signals.lastChild;
    if (!box || this.signals.hidden) return;
    // The rows in sight are enough, because a reading costs a search in the samples.
    const from = box.scrollTop;
    for (const { signal, button, reading } of this.values) {
      const at = button.offsetTop - box.offsetTop;
      const seen = !button.hidden && at > from - 24 && at < from + box.clientHeight;
      if (seen || !read) reading.textContent = read && seen ? read(signal) : '';
    }
  }

  end() {
    light('value', null);
  }
}

/** Every parameter of a network at one frequency. */
class Network {
  constructor(content, store, first) {
    const { data, parameters } = content.network;
    this.parameters = parameters;
    this.series = new Series(store, content.data[data]);
    this.first = first;
    this.at = null;
    this.element = h('div.np');
    this.series.openAll(parameters.flatMap(({ real, imaginary }) => [real, imaginary])).then(() => {
      this.ready = true;
      this.show(this.at);
    }, () => {});
  }

  /** Shows a frequency, or the one the author left when there is none. */
  show(frequency) {
    this.at = frequency;
    if (!this.ready || !this.series.length) return;
    const [low, high] = this.series.extent(false);
    const x = Math.min(high, Math.max(low, frequency ?? this.first ?? Math.sqrt(low * high)));
    const i = Math.min(this.series.length - 1, this.series.locate(x, new Set()));
    const xs = this.series.levels[0].x;
    const [a, b] = [Math.max(0, i - 1), i];
    const part = xs.value(b) === x || a === b ? 1 : Math.log(x / xs.value(a)) / Math.log(xs.value(b) / xs.value(a));
    const rows = this.parameters.map(({ name: title, colour, real, imaginary }) => {
      const at = (k) => [real, imaginary].map((column) => this.series.levels[0].columns[column].value(k));
      const [decibels, angle] = between(at(a), at(b), part);
      return h('tr', null,
        h('th', { scope: 'row' }, h('em', { style: { background: css(colour) } }), title),
        h('td', null, significant(decibels, 4)),
        h('td', null, significant(10 ** (decibels / 20), 4)),
        h('td', null, `${minus(angle.toFixed(1))}°`));
    });
    this.element.replaceChildren(h('table', null,
      h('caption', null, `At ${withUnit(x, 'Hz')}`),
      h('tr', null, h('th'), ['dB', 'Magnitude', 'Angle'].map((head) => h('th', { scope: 'col' }, head))),
      rows));
  }
}

/** Decibels and degrees between two samples, the short way around the circle. */
function between(from, to, part) {
  const size = (z) => 20 * Math.log10(Math.hypot(...z));
  const angle = (z) => (Math.atan2(z[1], z[0]) * 180) / Math.PI;
  let turn = angle(to) - angle(from);
  if (turn > 180) turn -= 360;
  if (turn < -180) turn += 360;
  let at = angle(from) + turn * part;
  if (at > 180) at -= 360;
  if (at < -180) at += 360;
  return [size(from) + (size(to) - size(from)) * part, at];
}

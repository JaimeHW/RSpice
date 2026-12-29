// The numbers of a graph or a table as files: CSV for curves and tables, VCD
// for digital signals. Numbers are written with every digit they have.

import { rowsOf } from './rows.js';
import { BLOCK, Series } from './series.js';

/** Text is handed over in pieces of about this many characters. */
const PIECE = 4e6;

/** Joins lines into a file without holding all of them. */
class Writer {
  #pieces = [];
  #lines = [];
  #length = 0;

  line(text) {
    this.#lines.push(text);
    this.#length += text.length;
    if (this.#length < PIECE) return;
    this.#close();
  }

  #close() {
    // The browser keeps a Blob outside the memory of the page.
    this.#pieces.push(new Blob([this.#lines.join('\n'), '\n']));
    this.#lines = [];
    this.#length = 0;
  }

  file(type) {
    if (this.#lines.length) this.#close();
    return new Blob(this.#pieces, { type });
  }
}

/** Lets the page answer between two blocks. */
const rest = () => new Promise((done) => setTimeout(done));

/** A text as one field. A spreadsheet would run one that begins as a formula. */
export function field(text) {
  const plain = /^[=+@\t\r-]/.test(text) ? ` ${text}` : text;
  return /[",\n\r]/.test(plain) ? `"${plain.replaceAll('"', '""')}"` : plain;
}

/** A number with all its digits. A missing one leaves the field empty. */
export function number(value) {
  if (value - value === 0) return String(value);
  return Number.isNaN(value) || value === undefined ? '' : value > 0 ? 'inf' : '-inf';
}

const withUnit = (name, unit) => (unit ? `${name} (${unit})` : name);

/** The columns that each `data` of a graph shows, with their names. */
export function columnsOf(content) {
  const out = content.data.map(() => []);
  const add = (data, column, name) => {
    if (!out[data].some((other) => other.column === column && other.name === name)) out[data].push({ column, name });
  };
  if (content.is === 'plane') {
    content.curves?.forEach((curve, i) => {
      const [x, y] = [content.x?.name || 'x', content.y?.name || 'y'];
      const of = curve.name ? `${curve.name} ` : content.curves.length > 1 ? `${i + 1} ` : '';
      const reflection = content.grid && content.grid !== 'square';
      add(curve.data, curve.x, withUnit(of + (reflection ? 'real' : x), content.x?.unit));
      add(curve.data, curve.y, withUnit(of + (reflection ? 'imaginary' : y), content.y?.unit));
    });
    return out;
  }
  for (const strip of content.strips) {
    for (const trace of strip.traces ?? []) {
      for (const run of trace.runs) {
        const name = [trace.name || strip.y.name, run.name].filter(Boolean).join(', ');
        add(run.data, run.y, withUnit(name, strip.y.unit));
      }
    }
  }
  return out;
}

/** What the x of each `data` of a graph is. */
function firstColumn(content, data) {
  if (content.is === 'strips') return withUnit(content.x.name || { s: 'Time', Hz: 'Frequency' }[content.x.unit] || 'x', content.x.unit);
  const point = content.curves.find((curve) => curve.data === data)?.point;
  return point ? withUnit(point.name || { s: 'Time', Hz: 'Frequency' }[point.unit] || 'Point', point.unit) : 'Point';
}

/**
 * The curves of a graph. Curves that were sampled at different places each
 * have an x of their own, side by side.
 */
export async function curvesCsv(content, store) {
  const groups = columnsOf(content)
    .map((columns, i) => ({ series: new Series(store, content.data[i]), columns, x: firstColumn(content, i) }))
    .filter((group) => group.columns.length);
  const writer = new Writer();
  writer.line(groups.flatMap((group) => [group.x, ...group.columns.map((column) => column.name)]).map(field).join(','));
  const length = Math.max(0, ...groups.map((group) => group.series.length));
  for (let from = 0; from < length; from += BLOCK) {
    const blocks = [];
    // A graph with thousands of runs has more files than the page may hold, so
    // each block is read as soon as it is here.
    for (const { series, columns } of groups) {
      const level = series.levels[0];
      const here = [level.x, ...columns.map(({ column }) => level.columns[column])];
      if (from >= series.length) {
        blocks.push(...here.map(() => []));
        continue;
      }
      const files = new Set();
      here.forEach((column) => column.missing(from, from, files));
      await series.load(files);
      blocks.push(...here.map((column) => column.block(from / BLOCK)));
    }
    const rows = Math.min(BLOCK, length - from);
    for (let i = 0; i < rows; i++) writer.line(blocks.map((block) => number(block[i])).join(','));
    await rest();
  }
  return writer.file('text/csv');
}

/** A table, in the order of the description. */
export async function tableCsv(content, store) {
  const writer = new Writer();
  writer.line(content.columns.map((column) => field(withUnit(column.name, column.unit))).join(','));
  for await (const rows of rowsOf(content, store)) {
    for (const cells of rows) {
      writer.line(cells.map((cell, i) => {
        if (cell.number === undefined) return field(cell.text);
        const own = cell.unit && cell.unit !== (content.columns[i].unit ?? '');
        return number(cell.number) + (own ? ` ${cell.unit}` : '');
      }).join(','));
    }
    await rest();
  }
  return writer.file('text/csv');
}

/** The numbers of a histogram, of boxes, or of poles and zeros. */
export function smallCsv(content) {
  const writer = new Writer();
  const line = (...cells) => writer.line(cells.map((cell) => (typeof cell === 'number' ? number(cell) : field(cell))).join(','));
  if (content.is === 'roots') {
    line('Kind', withUnit('Real part', content.unit), withUnit('Imaginary part', content.unit));
    content.groups.forEach((group) => group.at.forEach((z) => line(group.one, ...z)));
  } else if (content.is === 'plane') {
    line(content.x?.name || 'Name', ...['lowest', 'lower quarter', 'middle', 'upper quarter', 'highest'].map((what) => withUnit(what, content.y?.unit)), 'outside');
    content.boxes.forEach((box) => line(box.name, ...box.at, (box.outside ?? []).map(number).join(' ')));
  } else {
    for (const { y, bars } of content.strips.filter((strip) => strip.bars)) {
      line(withUnit('From', content.x.unit), withUnit('To', content.x.unit), withUnit(y.name, y.unit));
      bars.bars.forEach((bar) => line(...bar));
    }
  }
  return writer.file('text/csv');
}

const UNITS = ['s', 'ms', 'us', 'ns', 'ps', 'fs'];

/** The longest VCD time step that all times are multiples of, 1 fs at least. */
export function timeStep(times) {
  for (let power = 0; power < 15; power++) {
    const each = 10 ** power;
    const whole = times.every((t) => Math.abs(t * each - Math.round(t * each)) <= 1e-9 * Math.max(1, Math.abs(t * each)));
    if (whole) return power;
  }
  return 15;
}

/** Digital signals, as other simulators and wave viewers read them. */
export function vcd(lanes, title) {
  const power = timeStep(lanes.flatMap((lane) => lane.events.at));
  const unit = Math.ceil(power / 3);
  const word = (text) => text.replace(/\s+/g, '_');
  const code = (i) => {
    let text = '';
    do {
      text += String.fromCharCode(33 + (i % 94));
      i = Math.floor(i / 94);
    } while (i);
    return text;
  };
  const writer = new Writer();
  writer.line(`$comment ${title.replace(/\$end/g, '')} $end`);
  writer.line(`$timescale ${10 ** (3 * unit - power)} ${UNITS[unit]} $end`);
  writer.line('$scope module top $end');
  lanes.forEach(({ name, bits }, i) => {
    const [, base, range] = /^(.*?)\s*(\[[\d:]+\])?$/.exec(name);
    const wide = range ?? (bits > 1 ? `[${bits - 1}:0]` : '');
    writer.line(`$var wire ${bits} ${code(i)} ${word(base)}${wide && ` ${wide}`} $end`);
  });
  writer.line('$upscope $end');
  writer.line('$enddefinitions $end');
  const write = ({ bits }, i, value) => (bits > 1 ? `b${value} ${code(i)}` : value + code(i));

  // All signals in one order of time.
  const next = lanes.map(() => 0);
  const ticks = lanes.map(({ events }) => events.at.map((t) => Math.round(t * 10 ** power)));
  for (;;) {
    let time = Infinity;
    next.forEach((k, i) => {
      if (k < ticks[i].length && ticks[i][k] < time) time = ticks[i][k];
    });
    if (time === Infinity) break;
    writer.line(`#${time}`);
    next.forEach((k, i) => {
      let value;
      while (k < ticks[i].length && ticks[i][k] === time) value = lanes[i].events.to[k++];
      if (value !== undefined) writer.line(write(lanes[i], i, value));
      next[i] = k;
    });
  }
  return writer.file('application/octet-stream');
}

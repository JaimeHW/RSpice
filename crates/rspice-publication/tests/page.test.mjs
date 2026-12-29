// The parts of the page's program that decide which numbers a reader gets.
// Run with: node --test crates/rspice-publication/tests/page.test.mjs

import assert from 'node:assert/strict';
import test from 'node:test';
import { crc32, inflateRawSync } from 'node:zlib';

import { curvesCsv, field, number, smallCsv, tableCsv, timeStep, vcd } from '../page/data.js';
import { digits, valueAt } from '../page/lanes.js';
import { cellOf, sorted } from '../page/rows.js';
import { BLOCK, Series, finer } from '../page/series.js';
import { extent, spans } from '../page/spans.js';
import { zip } from '../page/zip.js';

/** Numbers as the format stores them, and which files were asked for. */
class Files {
  files = [];
  here = new Set();

  add(numbers) {
    this.files.push(numbers.buffer);
    return { file: this.files.length - 1 };
  }

  numbers(file) {
    return this.here.has(file) ? this.files[file] : null;
  }

  async loadNumbers(file) {
    this.here.add(file);
    return this.files[file];
  }

  /** One `Data` with a coarser copy for each entry of `steps`. */
  data(x, columns, { order, steps = [] } = {}) {
    const cut = (values, size = BLOCK) =>
      Array.from({ length: Math.ceil(values.length / size) }, (_, b) => this.add(values.slice(b * size, (b + 1) * size)));
    const pairs = (values, every) => {
      const out = new Float32Array(Math.ceil(values.length / every) * 2);
      for (let i = 0; i < out.length / 2; i++) {
        const group = values.subarray(i * every, (i + 1) * every);
        out[2 * i] = group.reduce((a, b) => Math.min(a, b));
        out[2 * i + 1] = group.reduce((a, b) => Math.max(a, b));
      }
      return out;
    };
    return {
      length: x.length,
      order,
      x: cut(x),
      columns: columns.map((values) => cut(values)),
      levels: steps.map((every) => ({
        every,
        x: cut(x.filter((_, i) => i % every === 0)),
        columns: columns.map((values) => cut(pairs(values, every), 2 * BLOCK)),
      })),
    };
  }
}

const LONG = 1_500_000;
const PEAK = 1_234_567;

/** A long ramp in time with one sample that stands out. */
function long({ falling = false } = {}) {
  const store = new Files();
  const x = Float64Array.from({ length: LONG }, (_, i) => (falling ? LONG - i : i) * 1e-9);
  const y = Float64Array.from({ length: LONG }, (_, i) => Math.sin(i / 1e5));
  y[PEAK] = 40;
  const series = new Series(store, store.data(x, [y], { order: falling ? 'falling' : undefined, steps: [16, 256] }));
  /** What a view draws once everything it asked for is here. */
  const view = async (x0, x1, pixels) => {
    await series.open([0]);
    for (;;) {
      const files = new Set();
      const parts = series.parts(0, x0, x1, pixels, false, files);
      if (!files.size) return parts;
      await series.load(files);
    }
  };
  return { store, series, x, y, view };
}

const text = (blob) => blob.text();

test('a view takes the coarsest copy that still has an entry for every pixel', () => {
  const every = [1, 16, 256];
  assert.equal(finer(every, 2, 5860, 2000), -1);
  assert.equal(finer(every, 2, 500, 2000), 1);
  assert.equal(finer(every, 2, 3, 2000), 0);
  assert.equal(finer(every, 0, 3, 2000), -1);
});

test('all of a long curve is drawn from its coarsest copy, and no peak is lost', async () => {
  const { store, series, view } = long();
  const parts = await view(0, LONG * 1e-9, 1000);
  assert.ok(parts.every((part) => part.pairs));
  const { x, columns } = series.levels[2];
  assert.deepEqual([...store.here].sort(), [...x.blocks, ...columns[0].blocks].map(({ file }) => file).sort());
  const drawn = spans(parts, 0, 1000 / (LONG * 1e-9), 1000);
  assert.equal(extent([drawn])[1], 40);
  assert.equal(drawn.high[Math.floor((PEAK / LONG) * 1000)], 40);
});

test('a close view gets the samples themselves and loads only their blocks', async () => {
  for (const falling of [false, true]) {
    const { store, series, x, y, view } = long({ falling });
    const [from, to] = [PEAK - 100, PEAK + 100];
    const parts = await view(...[x[from], x[to]].sort((a, b) => a - b), 1000);
    assert.equal(parts.length, 1);
    const [part] = parts;
    assert.equal(part.pairs, false);
    const block = Math.floor(PEAK / BLOCK);
    assert.ok(block * BLOCK + part.from <= from && block * BLOCK + part.to >= to);
    assert.equal(part.y[PEAK - block * BLOCK], y[PEAK]);
    const samples = [...series.levels[0].x.blocks, ...series.levels[0].columns[0].blocks];
    assert.equal(samples.filter(({ file }) => store.here.has(file)).length, 2);
  }
});

test('a reading is the sample at that place, or lies between its neighbours', async () => {
  const store = new Files();
  const x = Float64Array.of(1, 2, 4, 8);
  const y = Float64Array.of(0.1, 0.3, NaN, 5);
  const series = new Series(store, store.data(x, [y]));
  await series.open([0]);
  const read = (at, how) => series.read(0, at, how, new Set());
  assert.equal(read(2), 0.3);
  assert.equal(read(1.5), 0.2);
  assert.equal(read(1.5, { hold: true }), 0.1);
  assert.equal(read(Math.SQRT2, { log: true }).toFixed(12), '0.200000000000');
  assert.ok(Number.isNaN(read(3)), 'next to a gap');
  assert.ok(Number.isNaN(read(0.5)), 'before the curve');
  assert.ok(Number.isNaN(read(9)), 'after the curve');
});

test('a loop is read at every place where it passes', async () => {
  const store = new Files();
  const x = Float64Array.of(0, 2, 0);
  const series = new Series(store, store.data(x, [Float64Array.of(0, 2, 4)], { order: 'free' }));
  await series.openAll([0]);
  assert.deepEqual(series.read(0, 1, {}, new Set()), [1, 3]);
});

test('infinite and missing values leave a gap', () => {
  const x = Float64Array.of(0, 10, 20, 30, 40, 50, 60);
  for (const nothing of [NaN, Infinity, -Infinity]) {
    const y = Float64Array.of(1, 1, nothing, 2, nothing, 3, 3);
    const { low, high } = spans([{ x, y, from: 0, to: 6, pairs: false }], 0, 1, 61);
    const drawn = Array.from(low, (v, c) => v <= high[c]);
    assert.ok(drawn.slice(0, 11).every(Boolean));
    assert.ok(!drawn.slice(11, 30).some(Boolean));
    assert.ok(drawn[30], 'a sample between two gaps is a point');
    assert.ok(!drawn.slice(31, 50).some(Boolean));
    assert.ok(drawn.slice(50).every(Boolean));
    assert.deepEqual(extent([{ low, high }]), [1, 3]);
  }
});

test('a CSV file has every digit of every sample', async () => {
  const store = new Files();
  const count = BLOCK + 3;
  const x = Float64Array.from({ length: count }, (_, i) => i / 3e9);
  const y = Float64Array.from({ length: count }, (_, i) => Math.exp(-i / 7) * 1e-15);
  [y[1], y[2], y[3]] = [NaN, Infinity, -Infinity];
  const short = [Float64Array.of(0.1 + 0.2, 5e-324), Float64Array.of(-0.1, 1.7976931348623157e308)];
  const content = {
    is: 'strips',
    x: { unit: 's' },
    data: [store.data(x, [y]), store.data(short[0], [short[1]])],
    strips: [{ y: { name: 'Voltage', unit: 'V' }, traces: [
      { name: 'V(out)', runs: [{ data: 0, y: 0, name: 'R = 1 kΩ, "cold"' }] },
      { name: 'V(in)', runs: [{ data: 1, y: 0 }] },
    ] }],
  };
  const lines = (await text(await curvesCsv(content, store))).split('\n');
  assert.equal(lines.shift(), 'Time (s),"V(out), R = 1 kΩ, ""cold"" (V)",Time (s),V(in) (V)');
  assert.equal(lines.pop(), '');
  assert.equal(lines.length, count);
  assert.equal(lines[0], '0,1e-15,0.30000000000000004,-0.1');
  assert.deepEqual(lines.slice(1, 4).map((line) => line.split(',')[1]), ['', 'inf', '-inf']);
  lines.forEach((line, i) => {
    const cells = line.split(',');
    assert.equal(cells.length, 4);
    assert.equal(Number(cells[0]), x[i]);
    if (i < 1 || i > 3) assert.equal(Number(cells[1]), y[i]);
    if (i < 2) assert.deepEqual(cells.slice(2).map(Number), [short[0][i], short[1][i]]);
    else assert.deepEqual(cells.slice(2), ['', '']);
  });
});

test('a table is written with its units and cannot run in a spreadsheet', async () => {
  assert.equal(field('=1+2'), ' =1+2');
  assert.equal(field('a,"b"\nc'), '"a,""b""\nc"');
  assert.equal(number(-0.1), '-0.1');
  const content = {
    is: 'table',
    columns: [{ name: 'Part' }, { name: 'Current', unit: 'A' }, { name: 'Region' }],
    rows: { here: [{ cells: ['@M1', 2e-15, ['saturation', 2]] }, { cells: ['V1', [3, 'V'], null] }] },
  };
  assert.equal(await text(await tableCsv(content)), 'Part,Current (A),Region\n @M1,2e-15,saturation\nV1,3 V,\n');
});

test('poles and zeros keep their digits', async () => {
  const content = { is: 'roots', unit: 'rad/s', groups: [{ one: 'Pole', at: [[-1 / 3, 2e9]] }] };
  assert.equal(await text(smallCsv(content)), 'Kind,Real part (rad/s),Imaginary part (rad/s)\nPole,-0.3333333333333333,2000000000\n');
});

test('digital signals keep their order, their times and their unknown bits', async () => {
  assert.equal(timeStep([0, 5e-9, 12.5e-9]), 10);
  assert.equal(timeStep([0, 1, 2]), 0);
  const file = await text(vcd([
    { name: 'clk', bits: 1, events: { at: [0, 5e-9, 10e-9], to: ['0', '1', '0'] } },
    { name: 'data bus[3:0]', bits: 4, events: { at: [0, 7.5e-9, 10e-9], to: ['xxxx', '10z1', '0000'] } },
  ], 'A $end of it'));
  assert.deepEqual(file.trim().split('\n'), [
    '$comment A  of it $end',
    '$timescale 100 ps $end',
    '$scope module top $end',
    '$var wire 1 ! clk $end',
    '$var wire 4 " data_bus [3:0] $end',
    '$upscope $end',
    '$enddefinitions $end',
    '#0', '0!', 'bxxxx "',
    '#50', '1!',
    '#75', 'b10z1 "',
    '#100', '0!', 'b0000 "',
  ]);
});

test('every signal of a large design has a code of its own', async () => {
  const lanes = Array.from({ length: 9000 }, (_, i) => ({ name: `s${i}`, bits: 1, events: { at: [0], to: ['1'] } }));
  const codes = (await text(vcd(lanes, ''))).match(/(?<=^\$var wire 1 )\S+/gm);
  assert.equal(codes.length, 9000);
  assert.equal(new Set(codes).size, 9000);
});

test('buses are shown without guessing unknown bits', () => {
  assert.equal(digits('1010111100', 'hex'), '2BC');
  assert.equal(digits('1010111100', 'dec'), '700');
  assert.equal(digits('1010111100', 'bin'), '1010111100');
  assert.equal(digits('101x1111', 'hex'), 'xF');
  assert.equal(digits('101x1111', 'dec'), 'x');
  assert.equal(digits('zzzzzzzz', 'hex'), 'z');
  assert.equal(digits('1'.repeat(72), 'dec'), String(2n ** 72n - 1n));
  const signal = { at: [2, 4], to: ['0', '1'] };
  assert.deepEqual([1, 2, 3.9, 4, 9].map((x) => valueAt(signal, x)), ['x', '0', '0', '1', '1']);
});

test('a table is sorted by size and keeps empty cells last', () => {
  const rows = [3, null, -5, [4, 'V'], 'text'].map((cell) => ({ cells: [cell] }));
  assert.deepEqual(sorted(rows, 0, true).slice(0, 3), [2, 3, 0]);
  assert.equal(sorted(rows, 0, true).at(-1), 1);
  assert.equal(sorted(rows, 0, false).at(-1), 1);
  assert.deepEqual(sorted(['R10', 'R9', 'R1'].map((cell) => ({ cells: [cell] })), 0, true), [2, 1, 0]);
  assert.deepEqual(cellOf(['saturation', 2]), { text: 'saturation', sort: 2 });
});

test('an archive holds what was put in it', async () => {
  const files = [
    { name: 'netlist.cir', bytes: new TextEncoder().encode('R1 in out 1k\n'.repeat(5000)) },
    { name: 'フィルター/مرشح.csv', bytes: Uint8Array.from({ length: 300_000 }, (_, i) => (i * 7919) >> 3) },
    { name: 'empty.txt', bytes: new Uint8Array() },
  ];
  const archive = Buffer.from(await (await zip(files.map(({ name, bytes }) => ({ name, make: async () => new Blob([bytes]) })))).arrayBuffer());
  const end = archive.length - 22;
  assert.equal(archive.readUInt32LE(end), 0x06054b50);
  assert.equal(archive.readUInt16LE(end + 10), files.length);
  let at = archive.readUInt32LE(end + 16);
  for (const { name, bytes } of files) {
    assert.equal(archive.readUInt32LE(at), 0x02014b50);
    const [crc, packed, size, long] = [archive.readUInt32LE(at + 16), archive.readUInt32LE(at + 20), archive.readUInt32LE(at + 24), archive.readUInt16LE(at + 28)];
    assert.equal(archive.toString('utf8', at + 46, at + 46 + long), name);
    const head = archive.readUInt32LE(at + 42);
    assert.equal(archive.readUInt32LE(head), 0x04034b50);
    // The two headers say the same.
    assert.deepEqual(archive.subarray(head + 4, head + 30), archive.subarray(at + 6, at + 32));
    const from = head + 30 + long;
    const out = inflateRawSync(archive.subarray(from, from + packed));
    assert.equal(size, bytes.length);
    assert.equal(crc, crc32(bytes));
    assert.ok(out.equals(bytes));
    at += 46 + long;
  }
  assert.equal(at, end);
});

test('a file is loaded once, and again after it failed', async (t) => {
  globalThis.navigator ??= {};
  const { Store } = await import('../page/store.js');
  const answers = [new Response('', { status: 500 }), new Response('{"a":1}')];
  const fetch = t.mock.method(globalThis, 'fetch', async () => answers.shift());
  const store = new Store('/c/slug/v1', [{ size: 7 }]);
  const both = await Promise.allSettled([store.json(0), store.json(0)]);
  assert.deepEqual(both.map(({ status }) => status), ['rejected', 'rejected']);
  assert.equal(fetch.mock.calls.length, 1);
  assert.deepEqual(await store.json(0), { a: 1 });
  assert.deepEqual(await store.json(0), { a: 1 });
  assert.deepEqual(fetch.mock.calls.map(({ arguments: [address] }) => address), ['/c/slug/v1/f/0', '/c/slug/v1/f/0']);
});

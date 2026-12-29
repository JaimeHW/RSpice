// The rows of a table: what their cells say, and in which order they stand.

import { BLOCK, Series } from './series.js';

/** What a cell says and sorts by: { text } or { number, unit } or { text, sort }. */
export function cellOf(cell, unit = '') {
  if (cell == null) return { text: '' };
  if (typeof cell === 'string') return { text: cell };
  if (typeof cell === 'number') return { number: cell, unit, sort: cell };
  const [a, b] = cell;
  return typeof a === 'number' ? { number: a, unit: b, sort: a } : { text: a, sort: b };
}

/** The order of the rows, by one column. Rows without a value come last. */
export function sorted(rows, column, down) {
  const key = rows.map(({ cells }) => cellOf(cells[column]));
  const missing = (c) => c.sort === undefined && !c.text;
  // Numbers sort by their size, because the largest effect matters most.
  const size = (c) => (c.number === undefined ? c.sort : Math.abs(c.sort));
  const compare = (a, b) => {
    if (a.sort !== undefined && b.sort !== undefined) return size(b) - size(a);
    return String(a.text ?? '').localeCompare(String(b.text ?? ''), 'en', { numeric: true });
  };
  return rows
    .map((_, i) => i)
    .sort((i, j) => {
      const [a, b] = [key[i], key[j]];
      if (missing(a) || missing(b)) return missing(a) - missing(b) || i - j;
      return (down ? compare(a, b) : compare(b, a)) || i - j;
    });
}

/** Every row of a table, in pieces, for a file. */
export async function* rowsOf(content, store) {
  const { rows } = content;
  if (!rows.samples) {
    yield (rows.here ?? (await store.json(rows.file))).map(({ cells }) => cells.map((cell, i) => cellOf(cell, content.columns[i].unit)));
    return;
  }
  const { data, columns } = rows.samples;
  const series = new Series(store, data);
  const { x, columns: all } = series.levels[0];
  for (let from = 0; from < series.length; from += BLOCK) {
    const to = Math.min(series.length, from + BLOCK);
    const files = new Set();
    x.missing(from, to - 1, files);
    columns.forEach((column) => all[column].missing(from, to - 1, files));
    await series.load(files);
    const blocks = [x, ...columns.map((column) => all[column])].map((column) => column.block(from / BLOCK));
    yield Array.from({ length: to - from }, (_, i) => blocks.map((block) => ({ number: block[i] })));
  }
}

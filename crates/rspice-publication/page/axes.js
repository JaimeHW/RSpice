// The two axes of a graph: how far they go, and their ticks.

import { round, tickLabels, ticks, withUnit } from './format.js';
import { extent } from './spans.js';

/** Room to the right of the graphs. */
export const RIGHT = 16;
/** Room for the numbers under the graphs. */
export const AXIS = 33;

/** The vertical range follows what is in view. */
export function fitted(graph, row, sets) {
  let [low, high] = extent(sets, row.log);
  const take = (v) => {
    low = Math.min(low, v);
    high = Math.max(high, v);
  };
  for (const [from, to, height] of row.bars?.bars ?? []) {
    if (graph.position(to) > graph.x0 && graph.position(from) < graph.x1) take(height);
  }
  if (row.bars) take(0);
  if (!(low <= high) || (row.log && low <= 0)) [low, high] = row.log ? [1, 10] : [0, 1];
  const size = high - low;
  for (const { at } of row.levels) {
    const near = at > low - size * 0.6 && at < high + size * 0.6;
    if ((graph.whole || near) && (!row.log || at > 0)) take(at);
  }
  if (row.fromZero && graph.whole && !row.log) take(0);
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

/** A loop has two values in most columns, so only its range is known by column. */
export function loopExtent(graph, parts, columns) {
  const low = new Float64Array(columns).fill(Infinity);
  const high = new Float64Array(columns).fill(-Infinity);
  for (const { x, y } of parts) {
    for (let i = 0; i < x.length; i++) {
      if (!(x[i] >= graph.x0 && x[i] <= graph.x1) || !isFinite(y[i])) continue;
      const c = Math.min(columns - 1, Math.floor(((x[i] - graph.x0) / (graph.x1 - graph.x0)) * columns));
      low[c] = Math.min(low[c], y[i]);
      high[c] = Math.max(high[c], y[i]);
    }
  }
  return { low, high };
}

/** Ticks of the horizontal axis. */
export function ticksAcross(graph) {
  const { x0, x1 } = graph;
  const [low, high] = [graph.value(x0), graph.value(x1)];
  let count = Math.max(2, Math.floor(graph.plotWidth / 105));
  if (graph.log && x1 - x0 > 0.95) {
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
    return { major, minor, labels: major.map((v) => round(withUnit(v, graph.unit, 3))) };
  }
  for (;;) {
    const major = ticks(low, high, count);
    const { labels, unit } = tickLabels(major, graph.unit);
    const texts = labels.map((label) => (unit ? `${label} ${unit}` : label));
    const widest = Math.max(...texts.map((text) => text.length)) * 7 + 14;
    // A deep zoom needs long labels, and then fewer of them.
    if (count > 1 && widest * major.length > graph.plotWidth) {
      count = Math.min(count - 1, Math.floor(graph.plotWidth / widest));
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

/** 90 and 180 degrees divide a circle better than 100. */
export function degrees(low, high, count) {
  const rough = (high - low) / count;
  const step = rough > 120 ? 180 : rough > 55 ? 90 : 45;
  const out = [];
  for (let v = Math.ceil(low / step) * step; v <= high; v += step) out.push(v);
  return out;
}

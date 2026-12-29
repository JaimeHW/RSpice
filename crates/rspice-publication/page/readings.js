// The values at the pointer and at the cursors, in the legends and on the axis.

import { AXIS, RIGHT } from './axes.js';
import { clear } from './dom.js';
import { litNet } from './focus.js';
import { clamp, middle, short, withUnit } from './format.js';
import { SMALL, ink } from './ink.js';
import { digits, valueAt } from './lanes.js';
import * as raster from './raster.js';
import { strokeRun } from './strip.js';

/** The run of a band under the pointer, or the bar of a histogram. */
export function rowReading(graph, row, g, pointer, files) {
  if (row.bars && pointer) {
    const bar = row.bars.bars.find(([from, to]) => pointer.x >= from && pointer.x < to);
    return bar ? `${bar[2]} from ${withUnit(bar[0], graph.unit)} to ${withUnit(bar[1], graph.unit)}` : '';
  }
  const trace = row.traces.find((each) => each.runs.length > 1 && graph.shows(each));
  if (!trace) return '';
  const idle = `${trace.runs.length.toLocaleString('en')} runs. Point at one to name it.`;
  if (pointer?.graph !== graph || pointer.row !== row) return idle;
  const y = graph.up(row);
  let near = null;
  let distance = 26;
  for (const run of trace.runs) {
    for (const value of [graph.read(trace, run, pointer.x, files)].flat()) {
      const away = Math.abs(y(value) - pointer.y);
      if (away < distance) [near, distance] = [{ run, value }, away];
    }
  }
  if (!near) return idle;
  g.save();
  g.beginPath();
  g.rect(graph.left, 3, graph.plotWidth, row.height - 6);
  g.clip();
  g.strokeStyle = ink.text;
  g.lineWidth = 2.2;
  if (near.run.parts.some((part) => part.pairs)) {
    raster.begin(near.run.columns.low.length, Math.round((row.height - 6) * graph.ratio));
    raster.draw(near.run.columns, (v) => (y(v) - 3) * graph.ratio, ink.paper ? [0, 0, 0] : [255, 255, 255], 2.2 * graph.ratio);
    g.setTransform(1, 0, 0, 1, 0, 0);
    raster.finish(g, Math.round(graph.left * graph.ratio), Math.round(3 * graph.ratio));
  } else strokeRun(graph, g, trace, near.run, y, row);
  g.restore();
  return `${near.run.name}  ${withUnit(near.value, row.unit)}`;
}

/** A value as it stands in the legend and in the lists. */
export function written(graph, signal, x, files) {
  if (signal.events) return digits(valueAt(signal.events, x), graph.view.radix[+signal.key.split('.')[0]]);
  if (signal.runs.length > 1) return '';
  const row = graph.rows[+signal.key.split('.')[0]];
  return say(graph.read(signal, signal.runs[0], x, files), row.unit);
}

function say(value, unit) {
  if (value === undefined) return '…';
  if (Array.isArray(value)) return value.map((v) => short(v, unit)).join(' / ') || '–';
  return short(value, unit);
}

/** The values beside the names in the title row. */
export function showReadings(graph, row, pointer, files) {
  const { cursors } = graph.view;
  const net = litNet();
  const lit = net && row.buttons.some(({ signal }) => signal.net === net);
  for (const { signal, button, values } of row.buttons) {
    const off = !graph.shows(signal);
    button.classList.toggle('off', off);
    button.setAttribute('aria-pressed', !off);
    if (button.hidden) continue;
    button.classList.toggle('dim', !!lit && !off && signal.net !== net);
    button.classList.toggle('c2', !!cursors);
    const say = (x) => middle(written(graph, signal, x, files), row.lanes ? 12 : 40);
    if (cursors) {
      const [a, b] = cursors;
      values[0].textContent = say(a);
      values[1].textContent = say(b);
      values[2].textContent = difference(graph, signal, row, a, b, files, 'Δ ');
    } else {
      values[0].textContent = pointer ? say(pointer.x) : '';
      values[1].textContent = values[2].textContent = '';
    }
  }
}

function difference(graph, signal, row, a, b, files, sign = '') {
  if (signal.events || signal.runs.length > 1) return '';
  const [from, to] = [a, b].map((x) => graph.read(signal, signal.runs[0], x, files));
  return typeof from === 'number' && typeof to === 'number' ? sign + short(to - from, row.unit) : '';
}

/** The table of cursor readings in the panel. */
export function cursorTable(graph, [a, b], files) {
  const rows = [];
  for (const row of graph.rows) {
    for (const signal of row.lanes ?? row.traces) {
      if (!signal.name || !graph.shows(signal) || signal.runs?.length > 1) continue;
      // Past a few dozen nobody reads the table, and the list of traces has them all.
      if (rows.length === 40) return { apart: withUnit(b - a, graph.unit), rows };
      rows.push({
        name: signal.name,
        unit: row.unit,
        colour: signal.colour,
        values: [a, b].map((x) => middle(written(graph, signal, x, files), row.lanes ? 9 : 40)).concat(difference(graph, signal, row, a, b, files)),
      });
    }
  }
  return { apart: withUnit(b - a, graph.unit), rows };
}

/** The numbers under the graphs, with the places of the pointer and the cursors. */
export function paintAxis(graph, pointer) {
  const width = graph.axis.clientWidth || graph.width;
  const g = clear(graph.axisCanvas, width, AXIS - 6, graph.ratio);
  const taken = [];
  const { cursors } = graph.view;
  graph.tags.forEach((tag, i) => {
    tag.hidden = !cursors;
    if (!cursors) return;
    const x = cursors[i];
    const other = cursors[1 - i];
    const text = `${'AB'[i]} ${graph.precisely(x)}`;
    const inside = graph.inside(x);
    let w = text.length * 7.3 + 12;
    const [px, po] = [graph.across(x), graph.across(other)];
    const near = inside && graph.inside(other) && Math.abs(px - po) < w + 4;
    const half = (px + po) / 2;
    let left = px - w / 2;
    if (near) left = px < po || (px === po && !i) ? half - w - 1 : half + 1;
    const before = graph.position(x) < graph.x0;
    if (!inside) {
      // Outside the view, a tag waits at the edge and leads back to its cursor.
      w += 15;
      const beside = i === 1 && !graph.inside(other) && graph.position(other) < graph.x0 === before;
      left = before ? graph.left + (beside ? w + 11 : 0) : width - RIGHT - w - (beside ? w + 11 : 0);
    }
    left = clamp(left, 0, width - w);
    tag.classList.toggle('gone', !inside);
    tag.textContent = inside ? text : before ? `◂ ${text}` : `${text} ▸`;
    tag.style.left = `${left}px`;
    tag.style.width = `${w}px`;
    tag.setAttribute('aria-valuenow', x);
    tag.setAttribute('aria-valuetext', graph.precisely(x));
    taken.push([left, left + w]);
  });
  g.textAlign = 'center';
  if (pointer) {
    const text = graph.precisely(pointer.x);
    const w = text.length * 7.3 + 12;
    const left = clamp(graph.across(pointer.x) - w / 2, graph.left, width - w);
    g.fillStyle = ink.pointerBack;
    g.fillRect(left, 3, w, 19);
    g.font = '500 12px Mono, Plex, Signs';
    g.fillStyle = ink.text;
    g.fillText(text, left + w / 2, 17);
    taken.push([left, left + w]);
  } else if (cursors?.every((x) => graph.inside(x))) {
    const text = `Δ ${withUnit(cursors[1] - cursors[0], graph.unit)}`;
    const w = text.length * 7;
    const at = (graph.across(cursors[0]) + graph.across(cursors[1])) / 2;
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
  graph.across0.major.forEach((v, i) => {
    const text = graph.across0.labels[i];
    const w = text.length * 7;
    const left = Math.min(graph.across(v) - w / 2, width - 2 - w);
    if (left < last + 14 || left < 0 || taken.some(([a, b]) => left - 7 < b && left + w + 7 > a)) return;
    last = left + w;
    g.fillText(text, left, 17);
  });
}

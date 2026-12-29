// One graph of several above each other: its grid, bars, curves and marks.

import { clear } from './dom.js';
import { focus, litNet } from './focus.js';
import { clamp, round, withUnit } from './format.js';
import { LABEL, SMALL, css, halo, ink, shade } from './ink.js';
import { paintLanes } from './lanes.js';
import * as raster from './raster.js';

/** More samples than this in one graph are drawn pixel by pixel. */
const DENSE = 12_000;
/** With more curves than this in one graph, none stands out by its edges. */
const CROWD = 60;

export function paintRow(graph, row, across) {
  const { width, left } = graph;
  const { height } = row;
  const g = clear(row.base, width, height, graph.ratio);
  const end = left + graph.plotWidth;
  const bottom = height - 3;
  const y = row.lanes ? null : graph.up(row);
  g.font = SMALL;
  g.lineWidth = 1;
  const upright = (values, colour) => {
    g.strokeStyle = colour;
    g.beginPath();
    for (const v of values) {
      g.moveTo(graph.across(v), 3);
      g.lineTo(graph.across(v), bottom);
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
  if (row.lanes) return paintLanes(graph, row, g, end);

  g.save();
  g.beginPath();
  g.rect(left, 3, end - left, height - 6);
  g.clip();
  g.lineJoin = 'round';
  for (const [from, to, size] of row.bars?.bars ?? []) {
    g.fillStyle = css(shade(row.bars.colour));
    const [a, b] = [graph.across(from), graph.across(to)];
    g.fillRect(a + 1, y(size), Math.max(1, b - a - 2), y(0) - y(size));
  }
  g.setLineDash([5, 4]);
  g.lineWidth = 1.5;
  upright((row.bars?.limits ?? []).filter((x) => graph.inside(x)), ink.limit);
  row.levels.forEach(({ at }) => level(at, ink.limit));
  g.setLineDash([]);
  curves(graph, row, g, y);
  g.restore();
  labels(graph, row, g, y, end);
}

function curves(graph, row, g, y) {
  const net = litNet();
  const shown = row.traces.filter((trace) => graph.shows(trace));
  const dim = net && shown.some((trace) => trace.net === net);
  const dense = row.samples > DENSE;
  const { ratio } = graph;
  const heights = (v) => (y(v) - 3) * ratio;
  let open = false;
  const room = [graph.plotWidth * ratio, (row.height - 6) * ratio].map(Math.round);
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
      strokeRun(graph, g, trace, run, y, row);
      g.setLineDash([]);
      g.globalAlpha = 1;
    }
  }
  if (open) {
    g.save();
    g.setTransform(1, 0, 0, 1, 0, 0);
    raster.finish(g, Math.round(graph.left * ratio), Math.round(3 * ratio));
    g.restore();
  }
}

/** Draws the samples of one run as lines on a canvas. */
export function strokeRun(graph, g, trace, run, y, row) {
  const scale = graph.plotWidth / (graph.x1 - graph.x0);
  const at = (x) => graph.left + (x - graph.x0) * scale;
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
  if (style === 'line' && run.count < 40 && run.series.length > 60 && !graph.whole) {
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
function labels(graph, row, g, y, end) {
  const placed = [];
  const curves = row.traces.filter((trace) => graph.shows(trace) && trace.runs.length === 1 && !trace.runs[0].series.free && trace.style !== 'stems');
  const crossed = (x, v, w) => {
    const from = Math.max(0, Math.floor((x - graph.left) * graph.ratio));
    const to = Math.ceil((x + w - graph.left) * graph.ratio);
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
    const [px, py] = [graph.across(x), y(value)];
    if (!graph.inside(x) || !(py > -20 && py < row.height + 20)) continue;
    const w = g.measureText(mark.text).width;
    const lit = mark.value != null && focus.value === `${graph.hooks.result}:${mark.value}`;
    const sides = [px + 11, px - 11 - w].filter((left) => left > graph.left && left + w < end - 4);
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
    if (!graph.inside(v)) return;
    const text = `Limit ${round(withUnit(v, graph.unit))}`;
    const w = g.measureText(text).width;
    const x = i ? graph.across(v) - 8 - w : graph.across(v) + 8;
    halo(g, text, ...place([[x, 18], [x, 34]], w), ink.limit);
  });
}

/** The lines of a spectrum stand on the lower edge. */
function fromBelow({ low, high }, edge) {
  return { low: low.map((v, i) => (v <= high[i] ? edge : v)), high };
}

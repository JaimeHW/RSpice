// What lies under the curves of a plane: a Smith chart, the rings of a polar
// plot, or a square grid with its numbers.

import { minus, tickLabels, ticks } from './format.js';
import { SMALL, ink } from './ink.js';

/** Draws the grid that the plane asks for. */
export function paintGrid(graph, g) {
  if (graph.grid === 'smith') smith(graph, g);
  else if (graph.grid === 'polar') polar(graph, g);
  else square(graph, g);
}

export function circle(graph, g, x, y, radius, colour, width = 1) {
  g.beginPath();
  g.arc(graph.across(x), graph.up(y), Math.abs(graph.across(x + radius) - graph.across(x)), 0, 7);
  g.strokeStyle = colour;
  g.lineWidth = width;
  g.stroke();
}

export function line(g, x0, y0, x1, y1, colour, width = 1) {
  g.beginPath();
  g.moveTo(x0, y0);
  g.lineTo(x1, y1);
  g.strokeStyle = colour;
  g.lineWidth = width;
  g.stroke();
}

function smith(graph, g) {
  const reference = graph.content.reference ?? 1;
  const X = (x) => graph.across(x);
  const Y = (y) => graph.up(y);
  g.save();
  g.beginPath();
  g.arc(X(0), Y(0), X(1) - X(0), 0, 7);
  g.clip();
  for (const r of [0.2, 0.5, 1, 2, 5]) circle(graph, g, r / (1 + r), 0, 1 / (1 + r), ink.grid);
  for (const x of [0.2, 0.5, 1, 2, 5]) {
    circle(graph, g, 1, 1 / x, 1 / x, ink.grid);
    circle(graph, g, 1, -1 / x, 1 / x, ink.grid);
  }
  line(g, X(-1), Y(0), X(1), Y(0), ink.frame);
  g.restore();
  circle(graph, g, 0, 0, 1, ink.frame, 1.2);
  g.fillStyle = ink.axis;
  g.textAlign = 'center';
  const say = (part) => minus(String(+(part * reference).toPrecision(3)));
  for (const r of [0, 0.2, 0.5, 1, 2, 5]) g.fillText(say(r), X((r - 1) / (r + 1)) + (r ? 0 : 13), Y(0) + 14);
  for (const x of [0.5, 1, 2]) {
    const angle = 2 * Math.atan(1 / x);
    const [c, s] = [Math.cos(angle), Math.sin(angle)];
    g.fillText(`+j${say(x)}`, X(c * 1.07), Y(s * 1.06) + 4);
    g.fillText(`−j${say(x)}`, X(c * 1.07), Y(-s * 1.06) + 4);
  }
  graph.unitText.textContent = '';
}

function polar(graph, g) {
  const [a, b, c, d] = graph.shown;
  const [, step = 1] = ticks(0, (Math.min(b - a, d - c) / 2) * 0.95, 4);
  // The rings end where the curves do, and only those in the window are drawn.
  const far = Math.floor((graph.whole(true)[3] * 0.95) / step) * step || step;
  const near = Math.hypot(Math.max(a, 0, -b), Math.max(c, 0, -d));
  const reach = Math.min(far, Math.hypot(Math.max(-a, b), Math.max(-c, d)));
  const rings = [];
  for (let i = Math.max(1, Math.ceil(near / step)); i * step <= reach * 1.000001; i++) rings.push(i * step);
  const X = (x) => graph.across(x);
  const Y = (y) => graph.up(y);
  rings.forEach((v) => circle(graph, g, 0, 0, v, ink.grid));
  const { labels } = tickLabels(rings.length ? rings : [1]);
  for (let angle = 0; angle < 360; angle += 30) {
    const [c, s] = [Math.cos((angle * Math.PI) / 180), Math.sin((angle * Math.PI) / 180)];
    line(g, X(0), Y(0), X(far * c), Y(far * s), ink.grid);
    if (angle === 90) continue;
    g.fillStyle = ink.axis;
    g.textAlign = 'center';
    g.fillText(`${minus(String(angle > 180 ? angle - 360 : angle))}°`, X(far * 1.08 * c), Y(far * 1.07 * s) + 4);
  }
  g.fillStyle = ink.axis;
  g.textAlign = 'left';
  rings.forEach((v, i) => g.fillText(labels[i], X(v * Math.cos(1.31)) + 4, Y(v * Math.sin(1.31)) + 4));
  graph.unitText.textContent = '';
}

function square(graph, g) {
  const [a, b, c, d] = graph.shown;
  const { left, right, top, bottom } = graph.margin;
  const [end, floor] = [graph.width - right, graph.height - bottom];
  const X = (x) => graph.across(x);
  const Y = (y) => graph.up(y);
  const { scale } = graph.content;
  const across = Math.max(3, Math.floor((end - left) / 92));
  const upward = Math.max(2, Math.floor((floor - top) / 36));
  const named = (values, unit) => (scale ? { labels: values.map(scale.label), unit: '' } : tickLabels(values.length ? values : [0], unit));
  const ys = scale ? scale.ticks(c, d, upward) : ticks(c, d, upward);
  const yn = named(ys, graph.y.unit);
  graph.unitText.textContent = yn.unit;
  if (scale) {
    // One pale line for each decade.
    for (let v = Math.ceil(a); v <= b; v++) line(g, X(v), top, X(v), floor, ink.fine);
    for (let v = Math.ceil(c); v <= d; v++) line(g, left, Y(v), end, Y(v), ink.fine);
  }
  ys.forEach((v, i) => {
    line(g, left, Y(v), end, Y(v), v === 0 ? ink.frame : ink.grid);
    g.fillStyle = ink.axis;
    g.textAlign = 'right';
    g.fillText(yn.labels[i], left - 9, Math.max(11, Y(v) + 4));
  });
  g.textAlign = 'center';
  if (graph.boxes.length) {
    graph.boxes.forEach((box, i) => {
      g.fillStyle = ink.axis;
      g.fillText(box.name, X(i), floor + 16);
    });
  } else {
    const xs = scale ? scale.ticks(a, b, across) : ticks(a, b, across);
    const xn = named(xs, graph.x.unit);
    xs.forEach((v, i) => {
      line(g, X(v), top, X(v), floor, v === 0 ? ink.frame : ink.grid);
      const text = xn.labels[i] + (xn.unit ? ` ${xn.unit}` : '');
      g.fillStyle = ink.axis;
      g.fillText(text, Math.min(graph.width - g.measureText(text).width / 2 - 2, X(v)), floor + 16);
    });
  }
  g.strokeStyle = ink.frame;
  g.lineWidth = 1;
  g.strokeRect(left, top, end - left, floor - top);
  if (graph.x.name) {
    g.font = '400 12px Plex, Signs';
    g.fillStyle = ink.axis;
    g.textAlign = 'center';
    g.fillText(graph.x.name, (left + end) / 2, floor + 33);
    g.font = SMALL;
  }
}

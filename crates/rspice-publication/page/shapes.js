// What stands on the grid of a plane: masks, boxes, curves, dots and roots.

import { litNet } from './focus.js';
import { circle, line } from './grids.js';
import { BLUE, css, ink, shade } from './ink.js';

/** Masks, boxes and curves. */
export function paintShapes(graph, g) {
  const X = (x) => graph.across(x);
  const Y = (y) => graph.up(y);
  g.lineJoin = 'round';
  if (graph.grid === 'unit-circle') circle(graph, g, 0, 0, 1, ink.frame, 1.2);
  for (const mask of graph.content.masks ?? []) {
    g.beginPath();
    mask.forEach(([x, y]) => g.lineTo(X(x), Y(y)));
    g.closePath();
    g.globalAlpha = 0.25;
    g.fillStyle = ink.limit;
    g.fill();
    g.globalAlpha = 1;
    g.strokeStyle = ink.limit;
    g.lineWidth = 1.2;
    g.stroke();
  }
  graph.boxes.forEach((box, i) => {
    const half = Math.min(46, (X(1) - X(0)) * 0.32);
    const x = X(i);
    const at = box.at.map(Y);
    const colour = css(shade(BLUE));
    line(g, x, at[0], x, at[1], colour, 1.4);
    line(g, x, at[3], x, at[4], colour, 1.4);
    line(g, x - half / 2, at[0], x + half / 2, at[0], colour, 1.4);
    line(g, x - half / 2, at[4], x + half / 2, at[4], colour, 1.4);
    g.fillStyle = ink.box;
    g.fillRect(x - half, at[3], half * 2, at[1] - at[3]);
    g.strokeStyle = colour;
    g.lineWidth = 1.4;
    g.strokeRect(x - half, at[3], half * 2, at[1] - at[3]);
    line(g, x - half, at[2], x + half, at[2], ink.text, 2);
    g.fillStyle = colour;
    for (const v of box.outside ?? []) {
      g.beginPath();
      g.arc(x, Y(v), 2.4, 0, 7);
      g.fill();
    }
  });
  const net = litNet();
  const shown = graph.curves.filter((curve) => graph.shows(curve));
  const dim = net && shown.some((curve) => curve.net === net);
  graph.count = 0;
  for (const curve of shown) {
    const lit = dim && curve.net === net;
    g.strokeStyle = g.fillStyle = css(shade(curve.colour));
    g.globalAlpha = curve.opacity * (dim && !lit ? 0.25 : 1);
    // The many passes of an eye diagram are thinner than a curve of its own.
    g.lineWidth = lit ? 2.8 : curve.opacity < 1 ? 1.1 : 1.8;
    if (curve.mark) roots(graph, g, curve);
    else if (curve.style === 'dots') dots(graph, g, curve);
    else path(graph, g, curve);
    g.globalAlpha = 1;
  }
}

function path(graph, g, curve) {
  const [a, , , d] = graph.shown;
  const [left, top] = [graph.margin.left, graph.margin.top];
  const kx = graph.across(a + 1) - graph.across(a);
  const ky = graph.up(d) - graph.up(d - 1);
  let [px, py] = [NaN, NaN];
  g.beginPath();
  for (const { x, y } of curve.points) {
    graph.count += x.length;
    for (let i = 0; i < x.length; i++) {
      const [qx, qy] = [left + (x[i] - a) * kx, top + (y[i] - d) * ky];
      if (!isFinite(qx) || !isFinite(qy)) {
        // Passes of an eye diagram are drawn one by one, so it is brighter where many meet.
        if (px === px && curve.opacity < 1) {
          g.stroke();
          g.beginPath();
        }
        px = NaN;
        continue;
      }
      if (px === px) {
        if (Math.abs(qx - px) + Math.abs(qy - py) < 0.4) continue;
        g.lineTo(qx, qy);
      } else g.moveTo(qx, qy);
      px = qx;
      py = qy;
    }
  }
  g.stroke();
}

function dots(graph, g, curve) {
  const many = graph.count > 5_000 || curve.points.reduce((sum, { x }) => sum + x.length, 0) > 5_000;
  for (const { x, y } of curve.points) {
    graph.count += x.length;
    if (!many) g.beginPath();
    for (let i = 0; i < x.length; i++) {
      const [px, py] = [graph.across(x[i]), graph.up(y[i])];
      if (many) g.fillRect(px - 1, py - 1, 2, 2);
      else if (isFinite(px + py)) {
        g.moveTo(px + 3, py);
        g.arc(px, py, 3, 0, 7);
      }
    }
    if (!many) g.fill();
  }
}

/** Crosses, circles or dots, with how often a root is repeated. */
function roots(graph, g, curve) {
  const [{ x, y }] = curve.points;
  g.lineWidth = 2;
  for (let i = 0; i < x.length; i++) {
    const [px, py] = [graph.across(x[i]), graph.up(y[i])];
    g.beginPath();
    if (curve.mark === 'cross') {
      g.moveTo(px - 5.5, py - 5.5);
      g.lineTo(px + 5.5, py + 5.5);
      g.moveTo(px + 5.5, py - 5.5);
      g.lineTo(px - 5.5, py + 5.5);
    } else g.arc(px, py, curve.mark === 'dot' ? 3.5 : 5.5, 0, 7);
    if (curve.mark === 'dot') g.fill();
    else g.stroke();
    if (curve.times[i] < 2) continue;
    g.font = '500 12px Mono, Plex, Signs';
    g.textAlign = 'left';
    const colour = g.fillStyle;
    g.fillStyle = ink.text;
    g.fillText(`×${curve.times[i]}`, px + 9, py - 8);
    g.fillStyle = colour;
  }
}

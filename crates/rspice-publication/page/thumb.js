// The small picture of a graph in the list.

import { clear } from './dom.js';
import { css, BLUE } from './ink.js';
import { cellOf } from './rows.js';

const WIDTH = 54;
const HEIGHT = 32;
const GREY = '#aeb8be';

/** Draws the picture from the description, or a sign for what has no curves. */
export function thumbnail(canvas, { picture, content, on_circuit: circuit }) {
  const g = clear(canvas, WIDTH, HEIGHT);
  g.lineWidth = 1.2;
  g.lineJoin = g.lineCap = 'round';
  if (picture?.length) {
    const across = (x) => 2 + (x / 255) * (WIDTH - 4);
    const down = (y) => 3 + (y / 255) * (HEIGHT - 6);
    for (const { colour, points } of picture) {
      g.strokeStyle = g.fillStyle = css(colour);
      g.beginPath();
      if (points.length === 1) {
        const [[x, y]] = points;
        g.arc(across(x), down(y), 1.2, 0, 7);
        g.fill();
        continue;
      }
      points.forEach(([x, y]) => g.lineTo(across(x), down(y)));
      g.stroke();
    }
  } else if (content.is === 'table' && circuit?.notes?.length) transistor(g);
  else if (content.is === 'table') bars(g, content);
  else if (content.is === 'circuit') amplifier(g);
}

/** Values that stand on the circuit: an operating point. */
function transistor(g) {
  g.strokeStyle = GREY;
  g.stroke(new Path2D('M11 16H21M21 9V23M21 13L29 8V3M21 19L29 24V29'));
  g.fillStyle = css(BLUE);
  g.fillRect(34, 6, 13, 2.6);
  g.fillRect(34, 24, 13, 2.6);
  g.fillRect(5, 10, 9, 2.6);
}

/** From one place to another: a transfer function. */
function amplifier(g) {
  g.strokeStyle = GREY;
  g.stroke(new Path2D('M19 7V25L35 16Z'));
  g.strokeStyle = css(BLUE);
  g.lineWidth = 1.8;
  g.stroke(new Path2D('M5 16H18M36 16H49'));
}

/** The first bars of a table, or plain rows. */
function bars(g, { columns, rows }) {
  const at = columns.findIndex((column) => column.bars);
  const values = at < 0 ? [] : (rows.here ?? []).slice(0, 6).map(({ cells }) => cellOf(cells[at]).number ?? 0);
  if (!values.length) values.push(...(at < 0 ? [1, 1, 1, 1, 1] : [5, 4, 3, 2, 1.4, 1]));
  const low = Math.min(0, ...values);
  const all = Math.max(0, ...values) - low || 1;
  const across = (v) => 5 + ((v - low) / all) * 44;
  const each = 24 / values.length;
  g.fillStyle = at < 0 ? '#5b6870' : css(BLUE);
  values.forEach((v, i) => {
    const from = across(Math.min(0, v));
    g.fillRect(from, 4 + each * (i + 0.2), Math.max(1, across(Math.max(0, v)) - from), each * 0.6);
  });
  if (at < 0) return;
  g.fillStyle = '#5b6870';
  g.fillRect(across(0) - 0.5, 3, 1, 26);
}

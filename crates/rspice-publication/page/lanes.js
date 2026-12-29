// Digital signals: levels, buses with their values, unknown and floating.

import { litNet } from './focus.js';
import { middle } from './format.js';
import { css, ink, shade } from './ink.js';

/** The index of the last change at or before `x`, or -1. */
export function changeAt(at, x) {
  let [from, to] = [0, at.length];
  while (from < to) {
    const mid = (from + to) >> 1;
    if (at[mid] <= x) from = mid + 1;
    else to = mid;
  }
  return from - 1;
}

/** The bits of a signal at `x`. Before its first change it is unknown. */
export function valueAt({ at, to }, x) {
  const i = changeAt(at, x);
  return i < 0 ? 'x' : to[i];
}

/** Bits as hexadecimal, decimal or binary. A digit with an unknown bit is x. */
export function digits(bits, radix = 'hex') {
  if (bits.length === 1) return bits;
  if (/^z+$/.test(bits)) return 'z';
  if (/^x+$/.test(bits)) return 'x';
  if (radix === 'bin') return bits;
  if (radix === 'dec') return /[xz]/.test(bits) ? 'x' : BigInt(`0b${bits}`).toString();
  return bits
    .padStart(Math.ceil(bits.length / 4) * 4, '0')
    .match(/.{4}/g)
    .map((four) => (/^z+$/.test(four) ? 'z' : /[xz]/.test(four) ? 'x' : parseInt(four, 2).toString(16).toUpperCase()))
    .join('');
}

/** Draws the lanes of a row, and their names at the left. */
export function paintLanes(graph, row, g, end) {
  const lanes = row.lanes.filter((lane) => graph.shows(lane));
  const each = (row.height - 8) / lanes.length;
  const net = litNet();
  const dim = net && lanes.some((lane) => lane.net === net);
  lanes.forEach((lane, i) => {
    const top = 4 + i * each + Math.min(7, each * 0.2);
    const bottom = 4 + (i + 1) * each - Math.min(5, each * 0.14);
    const lit = dim && lane.net === net;
    g.font = '400 11.5px Mono, Plex, Signs';
    g.textAlign = 'right';
    g.fillStyle = lit ? ink.text : ink.axis;
    g.fillText(middle(lane.name, 22), graph.left - 9, (top + bottom) / 2 + 4);
    g.save();
    g.beginPath();
    g.rect(graph.left, 3, end - graph.left, row.height - 6);
    g.clip();
    g.globalAlpha = dim && !lit ? 0.35 : 1;
    paintLane(graph, lane, g, top, bottom, end, graph.view.radix[row.index]);
    g.restore();
  });
}

function paintLane(graph, lane, g, top, bottom, end, radix) {
  const { at, to } = lane.events;
  const colour = css(shade(lane.colour));
  const middleY = (top + bottom) / 2;
  const line = (x0, y0, x1, y1, stroke, width) => {
    g.strokeStyle = stroke;
    g.lineWidth = width;
    g.beginPath();
    g.moveTo(x0, y0);
    g.lineTo(x1, y1);
    g.stroke();
  };
  let last = null;
  let i = Math.max(0, changeAt(at, graph.value(graph.x0)));
  while (i < at.length) {
    const from = Math.max(graph.left - 6, graph.across(at[i]));
    if (from > end) break;
    const until = i + 1 < at.length ? Math.min(end + 6, graph.across(at[i + 1])) : end;
    if (until - from < 2.5 && i + 1 < at.length) {
      // Many changes in a few pixels: one block, and on to the first change after it.
      let next = Math.max(i + 1, changeAt(at, graph.value(graph.under(from + 2.5))) + 1);
      let to2 = next < at.length ? graph.across(at[next]) : end;
      while (next < at.length - 1 && graph.across(at[next + 1]) - to2 < 2.5 && to2 < end) {
        next = Math.max(next + 1, changeAt(at, graph.value(graph.under(to2 + 2.5))) + 1);
        to2 = next < at.length ? graph.across(at[next]) : end;
      }
      const alpha = g.globalAlpha;
      g.globalAlpha = alpha * 0.55;
      g.fillStyle = colour;
      g.fillRect(from, top, Math.max(1, Math.min(end, to2) - from), bottom - top);
      g.globalAlpha = alpha;
      last = null;
      i = next;
      continue;
    }
    const bits = to[i];
    if (lane.bits > 1) bus(g, bits, from, until, top, bottom, graph, end, colour, radix, line);
    else {
      const y = bits === '1' ? top : bits === '0' ? bottom : middleY;
      if (bits === 'x') {
        const alpha = g.globalAlpha;
        g.globalAlpha = alpha * 0.22;
        g.fillStyle = ink.unknown;
        g.fillRect(from, top, until - from, bottom - top);
        g.globalAlpha = alpha;
      }
      if (last !== null && last !== y) line(from, last, from, y, colour, 1.6);
      line(from, y, until, y, bits === 'x' ? ink.unknown : bits === 'z' ? ink.floating : colour, 1.7);
      last = y;
    }
    i += 1;
  }
}

function bus(g, bits, from, until, top, bottom, graph, end, colour, radix, line) {
  const middleY = (top + bottom) / 2;
  if (/^z+$/.test(bits)) return line(from, middleY, until, middleY, ink.floating, 1.6);
  const unknown = bits.includes('x');
  const slant = Math.min(4, (until - from) / 2);
  g.beginPath();
  g.moveTo(from, middleY);
  g.lineTo(from + slant, top);
  g.lineTo(until - slant, top);
  g.lineTo(until, middleY);
  g.lineTo(until - slant, bottom);
  g.lineTo(from + slant, bottom);
  g.closePath();
  g.fillStyle = ink.busBack;
  g.fill();
  g.strokeStyle = unknown ? ink.unknown : colour;
  g.lineWidth = 1.3;
  g.stroke();
  // The value stands in the middle of the part that is in view.
  const [a, b] = [Math.max(from, graph.left) + 4, Math.min(until, end) - 4];
  const room = Math.floor((b - a) / 7.3);
  let text = digits(bits, radix);
  if (text.length > room) text = room >= 4 ? `${text.slice(0, room - 1)}…` : '';
  if (!text) return;
  g.font = '500 12px Mono, Plex, Signs';
  g.textAlign = 'center';
  g.fillStyle = unknown ? ink.unknown : ink.text;
  g.fillText(text, (a + b) / 2, middleY + 4.3);
}

// Poles, zeros and multipliers: the plane they lie in, and the list of them.

import { svg } from './dom.js';
import { round, significant, split, ticks, withUnit } from './format.js';

/** Roots further apart than this get logarithmic axes. */
const WIDE = 300;

/** The small sign beside the name of a group. */
export const rootSign = (mark) =>
  svg('svg', { viewBox: '0 0 12 12' }, mark === 'cross'
    ? svg('path', { d: 'M2 2l8 8M10 2l-8 8' })
    : svg('circle', { cx: 6, cy: 6, r: mark === 'dot' ? 2.4 : 4.2 }));

const written = ([re, im], unit) =>
  im ? `${withUnit(re, unit)} ${im < 0 ? '−' : '+'} j ${withUnit(Math.abs(im), unit)}` : withUnit(re, unit);

/** A pair as −905.9 ± j 405.1 Hz, both parts in the unit of the larger one. */
function paired([re, im], unit) {
  const larger = Math.max(Math.abs(re), Math.abs(im));
  const [number, scaled] = split(larger, unit);
  const scale = larger / Math.abs(parseFloat(number)) || 1;
  const power = 10 ** (3 * Math.round(Math.log10(scale) / 3));
  return `${significant(re / power, 4)} ± j ${significant(Math.abs(im) / power, 4)}${scaled && ` ${scaled}`}`;
}

/** An axis that is straight around zero and logarithmic on both sides of it. */
function bothWays(least, unit) {
  const floor = 10 ** Math.floor(Math.log10(least));
  const to = (v) => (Math.abs(v) < floor ? v / floor : Math.sign(v) * (1 + Math.log10(Math.abs(v) / floor)));
  const back = (u) => (Math.abs(u) < 1 ? u * floor : Math.sign(u) * floor * 10 ** (Math.abs(u) - 1));
  const first = Math.round(Math.log10(floor));
  return {
    to,
    label: (u) => (u ? round(withUnit(back(u), unit)) : '0'),
    ticks(a, b, count) {
      if (b - a < 2.2) return ticks(back(a), back(b), count).map(to);
      const step = [1, 2, 3, 6, 9].find((s) => (b - a) / s <= count) ?? 12;
      const out = a <= 0 && b >= 0 ? [0] : [];
      for (let decade = first; decade < first + 40; decade++) {
        const u = 1 + decade - first;
        if (decade % step || u < step * 0.6) continue;
        if (u >= a && u <= b) out.push(u);
        if (-u >= a && -u <= b) out.push(-u);
      }
      return out;
    },
  };
}

/** The roots of the description as a plane that `plane.js` draws. */
export function rootsPlane({ unit = '', grid, groups }) {
  const sizes = groups.flatMap((group) => group.at.map((z) => Math.hypot(...z))).filter((v) => v > 0);
  const wide = grid !== 'unit-circle' && sizes.length && Math.max(...sizes) / Math.min(...sizes) > WIDE;
  const scale = wide ? bothWays(Math.min(...sizes), unit) : null;
  const to = scale?.to ?? ((v) => v);
  return {
    x: { name: 'Real part', unit },
    y: { name: 'Imaginary part', unit },
    grid,
    equal: true,
    scale,
    // The vertical axis shows which roots are stable.
    keep: grid === 'unit-circle' ? [[-1, -1], [1, 1]] : [[0, 0]],
    curves: groups.map((group) => {
      const same = (z) => group.at.filter((other) => other[0] === z[0] && other[1] === z[1]).length;
      const first = (z, i) => group.at.findIndex((other) => other[0] === z[0] && other[1] === z[1]) === i;
      return {
        name: group.name,
        one: group.one,
        mark: group.mark,
        colour: group.colour,
        times: group.at.map((z, i) => (first(z, i) ? same(z) : 0)),
        points: [{ x: group.at.map((z) => to(z[0])), y: group.at.map((z) => to(z[1])) }],
        say: (i) => written(group.at[i], unit),
      };
    }),
  };
}

/** Rows for the panel. A pair of conjugate roots has one row. */
export function rootRows({ unit = '', groups }) {
  return groups.flatMap((group, g) => {
    const used = new Set();
    const rows = [];
    group.at.forEach((z, i) => {
      if (used.has(i)) return;
      const j = z[1] ? group.at.findIndex((other, k) => k > i && !used.has(k) && other[0] === z[0] && other[1] === -z[1]) : -1;
      if (j >= 0) used.add(j);
      const size = Math.hypot(...z);
      const quality = z[0] && unit ? `, Q ${significant(size / (2 * Math.abs(z[0])), 4)}` : '';
      rows.push({
        name: j >= 0 ? `${group.one}s ${i + 1}, ${j + 1}` : `${group.one} ${i + 1}`,
        value: j >= 0 ? paired(z, unit) : written(z, unit),
        about: z[1] ? withUnit(size, unit) + quality : '',
        roots: [[g, i], ...(j >= 0 ? [[g, j]] : [])],
        colour: group.colour,
        mark: group.mark,
      });
    });
    return rows;
  });
}

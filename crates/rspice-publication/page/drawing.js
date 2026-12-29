// Draws a sheet as a picture file: SVG for paper, or a canvas as on the screen.

const SCREEN = {
  back: '#0d1317',
  wire: '#5a8a88',
  bus: '#5a8a88',
  junction: '#5a8a88',
  symbol: '#cbd2d7',
  pin: '#cbd2d7',
  'part-name': '#e6e9eb',
  'part-value': '#a3aab0',
  'net-name': '#dcb155',
  'pin-name': '#93999e',
  directive: '#8d959b',
  comment: '#8d959b',
  frame: '#4b5963',
};
const PAPER = {
  back: '#ffffff',
  wire: '#2f6b68',
  bus: '#2f6b68',
  junction: '#2f6b68',
  symbol: '#14181b',
  pin: '#14181b',
  'part-name': '#14181b',
  'part-value': '#3c4449',
  'net-name': '#7a5600',
  'pin-name': '#3c4449',
  directive: '#3c4449',
  comment: '#3c4449',
  frame: '#7d868c',
};

const ANCHORS = { start: 'start', middle: 'middle', end: 'end' };

/** The `d` of a path. */
export function outline(steps) {
  return steps.map((step) => (step === 'Z' ? 'Z' : Object.entries(step).map(([letter, at]) => letter + at.join(' ')))).join('');
}

const shapesOf = (drawing) => drawing.items.flatMap((item) => item.shapes);

const escaped = (text) => text.replace(/[&<>"]/g, (c) => `&#${c.charCodeAt(0)};`);

/** The sheet as the text of an SVG file, in black and dark colours on white. */
export function svgText(drawing, title) {
  const [x, y, w, height] = drawing.bounds;
  const rim = 1000;
  const box = [x - rim, y - rim, w + 2 * rim, height + 2 * rim];
  const parts = shapesOf(drawing).map((shape) => {
    const colour = PAPER[shape.ink];
    if (shape.is === 'path') {
      const line = shape.width ? ` stroke="${colour}" stroke-width="${shape.width}"` : '';
      const dash = shape.dash?.length ? ` stroke-dasharray="${shape.dash.join(' ')}"` : '';
      return `<path d="${outline(shape.steps)}" fill="${shape.filled ? colour : 'none'}"${line}${dash}/>`;
    }
    const [tx, ty] = shape.at;
    const looks = [
      `x="${tx}" y="${ty}" font-size="${shape.size}" fill="${colour}"`,
      shape.align && shape.align !== 'start' ? `text-anchor="${ANCHORS[shape.align]}"` : '',
      shape.turn ? `transform="rotate(${shape.turn} ${tx} ${ty})"` : '',
      shape.mono ? 'font-family="IBM Plex Mono, monospace"' : '',
      weight(shape) === 400 ? '' : `font-weight="${weight(shape)}"`,
      shape.bar ? 'text-decoration="overline"' : '',
    ];
    return `<text ${looks.filter(Boolean).join(' ')}>${escaped(shape.text)}</text>`;
  });
  // A grid step is a tenth of an inch, as on a printed sheet.
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${box[2] / 10_000}in" height="${box[3] / 10_000}in" viewBox="${box.join(' ')}" font-family="IBM Plex Sans, sans-serif" stroke-linecap="round" stroke-linejoin="round">
<title>${escaped(title)}</title>
<rect x="${box[0]}" y="${box[1]}" width="${box[2]}" height="${box[3]}" fill="${PAPER.back}"/>
${parts.join('\n')}
</svg>
`;
}

/** Names of nets stand out a little, because they can be clicked. */
const weight = ({ bold, ink }) => (bold ? 600 : ink === 'net-name' ? 500 : 400);

/** Draws the part of a sheet in `box` on a canvas, `scale` pixels for one unit. */
export function onCanvas(drawing, notes, box, scale) {
  const canvas = document.createElement('canvas');
  canvas.width = Math.round(box[2] * scale);
  canvas.height = Math.round(box[3] * scale);
  const g = canvas.getContext('2d');
  g.fillStyle = SCREEN.back;
  g.fillRect(0, 0, canvas.width, canvas.height);
  g.setTransform(scale, 0, 0, scale, -box[0] * scale, -box[1] * scale);
  g.lineCap = g.lineJoin = 'round';
  const write = ({ at, text, size, align, turn, mono, ...looks }, colour) => {
    g.save();
    g.translate(...at);
    g.rotate(((turn ?? 0) * Math.PI) / 180);
    g.font = `${mono ? 500 : weight(looks)} ${size}px ${mono ? 'Mono, Plex' : 'Plex'}, Signs`;
    g.textAlign = { middle: 'center', end: 'right' }[align] ?? 'left';
    g.fillStyle = colour;
    g.fillText(text, 0, 0);
    g.restore();
  };
  for (const shape of shapesOf(drawing)) {
    const colour = SCREEN[shape.ink];
    if (shape.is === 'text') {
      write(shape, colour);
      continue;
    }
    const path = new Path2D(outline(shape.steps));
    g.fillStyle = g.strokeStyle = colour;
    if (shape.filled) g.fill(path);
    if (!shape.width) continue;
    g.lineWidth = Math.max(shape.width, 0.9 / scale);
    g.setLineDash(shape.dash ?? []);
    g.stroke(path);
    g.setLineDash([]);
  }
  for (const note of notes) write({ ...note, size: 700, mono: true }, '#76adff');
  return canvas;
}

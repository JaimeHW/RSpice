// Colours of the canvas parts: on the dark page, and on paper.

const SCREEN = {
  paper: false,
  back: '#070c10',
  grid: '#222b30',
  fine: '#11181c',
  frame: '#374147',
  axis: '#99a1a7',
  text: '#ffffff',
  limit: '#ea9344',
  pointer: '#93999e',
  pointerBack: '#2e3a41',
  a: '#f2b824',
  b: '#cdd4d9',
  unknown: '#ff6a4d',
  floating: '#76adff',
  bus: '#cbd2d7',
  busBack: '#141b20',
  box: '#1b3350',
};

const PAPER = {
  paper: true,
  back: '#ffffff',
  grid: '#d5dadd',
  fine: '#eceff1',
  frame: '#7d868c',
  axis: '#3c4449',
  text: '#14181b',
  limit: '#b4560a',
  pointer: '#666666',
  pointerBack: '#dddddd',
  a: '#8a6100',
  b: '#444444',
  unknown: '#b3261e',
  floating: '#1f5fae',
  bus: '#333333',
  busBack: '#ffffff',
  box: '#dce8f8',
};

/** The colours in use. */
export let ink = SCREEN;

export function usePaper(on) {
  ink = on ? PAPER : SCREEN;
}

/** The blue of the first trace, for what has no colour of its own. */
export const BLUE = [118, 173, 255];

const linear = (v) => ((v /= 255) <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
const brightness = ([r, g, b]) => 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);

const darker = new Map();
/** A colour of the page, dark enough to read on white when it goes on paper. */
export function shade(colour) {
  if (!ink.paper) return colour;
  const key = colour.join();
  if (!darker.has(key)) {
    let out = colour;
    while (brightness(out) > 0.17) out = out.map((v) => Math.floor(v * 0.94));
    darker.set(key, out);
  }
  return darker.get(key);
}

export const css = (colour, alpha = 1) =>
  alpha === 1 ? `rgb(${colour.join(' ')})` : `rgb(${colour.join(' ')} / ${alpha})`;

/** The writing on a graph: numbers, and the names of marks and limits. */
export const SMALL = '400 11.5px Mono, Plex, Signs';
export const LABEL = '500 12.5px Plex, Signs';

let asked;
/** Loads the fonts of a graph. A canvas does not wait for them, and keeps what it drew without them. */
export const fonts = () =>
  (asked ??= Promise.allSettled([SMALL, LABEL, '500 12px Mono', '400 12px Plex', '600 13px Plex'].map((font) => document.fonts.load(font))));

/** A text with a dark edge, so a line under it does not cut it. */
export function halo(g, text, x, y, colour, align = 'left') {
  g.font = LABEL;
  g.textAlign = align;
  g.lineJoin = 'round';
  g.lineWidth = 5;
  g.strokeStyle = ink.back;
  g.strokeText(text, x, y);
  g.fillStyle = colour;
  g.fillText(text, x, y);
}

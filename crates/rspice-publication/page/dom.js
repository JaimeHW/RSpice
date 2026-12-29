// Builds the page. Text always goes in as text, never as markup, so nothing an
// author wrote can become a link, a script or a picture.

export const $ = (selector, root = document) => root.querySelector(selector);
export const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];

/** Sets attributes. `on…` is a listener, `style` an object, false or null leaves one out. */
function set(element, attributes) {
  for (const [name, value] of Object.entries(attributes ?? {})) {
    if (value == null || value === false) continue;
    if (name.startsWith('on')) element.addEventListener(name.slice(2), value);
    else if (name === 'style') {
      for (const [key, part] of Object.entries(value)) element.style.setProperty(key, part);
    } else element.setAttribute(name, value === true ? '' : value);
  }
  return element;
}

/** h('button.txt.on', { title: 'Copy' }, 'Copy') */
export function h(name, attributes, ...children) {
  const [tag, ...classes] = name.split('.');
  const element = document.createElement(tag || 'div');
  if (classes.length) element.className = classes.join(' ');
  set(element, attributes).append(...children.flat().filter((c) => c != null && c !== false));
  return element;
}

export function svg(tag, attributes, ...children) {
  const element = document.createElementNS('http://www.w3.org/2000/svg', tag);
  set(element, attributes).append(...children);
  return element;
}

/** A name in any script, kept apart from the text around it. */
export const name = (text) => h('bdi', null, text);

const ICONS = {
  info: 'M1.5 2.5h13v11h-13zM10 2.5v11M11.8 5.3h1M11.8 7.8h1',
  page: 'M3.5 1.5h6l3 3v10h-9zM9.5 1.5v3h3',
  block: 'M4.5 4h7v8h-7zM1.5 6.2h3M1.5 9.8h3M11.5 8h3',
  code: 'M3.5 1.5h9v13h-9zM5.8 5h4.4M5.8 8h4.4M5.8 11h2.4',
  notes: 'M2.5 3h11M2.5 6.4h11M2.5 9.8h11M2.5 13.2h6',
  share: 'M5 9v4h7V9M8.5 10V2M5.5 5l3-3 3 3',
  download: 'M3 13h10M8 3v7M5 7l3 3 3-3',
  down: 'M4 6l4 4 4-4',
  in: 'M7 2.5a4.5 4.5 0 100 9 4.5 4.5 0 000-9zM10.3 10.3L14 14M7 5v4M5 7h4',
  out: 'M7 2.5a4.5 4.5 0 100 9 4.5 4.5 0 000-9zM10.3 10.3L14 14M5 7h4',
  fit: 'M2 5V2h3M11 2h3v3M14 11v3h-3M5 14H2v-3',
  open: 'M5 3l8 5-8 5z',
  pass: 'M3 8.5l3 3 7-7',
  close: 'M4 4l8 8M12 4l-8 8',
  picture: 'M2 3h12v10H2zM2 11l4-4 3 3 2-2 3 3',
  warning: 'M8 2l6.5 11.5h-13zM8 6.5v3M8 11.6v.1',
  enlarge: 'M9.5 2.5h4v4M13.5 2.5L9 7M6.5 13.5h-4v-4M2.5 13.5L7 9',
  none: 'M3 8h10',
  add: 'M8 3v10M3 8h10',
  find: 'M7 2.5a4.5 4.5 0 100 9 4.5 4.5 0 000-9zM10.3 10.3L14 14',
};

export const icon = (which) =>
  svg('svg', { class: 'i', viewBox: '0 0 16 16', 'aria-hidden': 'true' }, svg('path', { d: ICONS[which] }));

/** Marks a button that stays pressed. */
export function press(button, on) {
  button.classList.toggle('on', on);
  button.setAttribute('aria-pressed', on);
}

/** A canvas of a size in CSS pixels, cleared, with one CSS pixel as its unit. */
export function clear(canvas, width, height, ratio = devicePixelRatio || 1) {
  const [w, h2] = [Math.round(width * ratio), Math.round(height * ratio)];
  if (canvas.width !== w || canvas.height !== h2) {
    canvas.width = w;
    canvas.height = h2;
  }
  canvas.style.width = `${width}px`;
  canvas.style.height = `${height}px`;
  const context = canvas.getContext('2d');
  context.setTransform(ratio, 0, 0, ratio, 0, 0);
  context.clearRect(0, 0, width, height);
  return context;
}

/** Runs `draw(all)` once for the next frame, however often it is asked. */
export function frames(draw) {
  let asked = false;
  let all = false;
  return (everything) => {
    all ||= everything;
    if (asked) return;
    asked = true;
    const run = () => {
      const was = all;
      asked = all = false;
      draw(was);
    };
    // A hidden page gets no frames, but a print or a picture may be waiting.
    if (document.hidden) setTimeout(run, 0);
    else requestAnimationFrame(run);
  };
}

let shown = null;

/** Closes the panel that is open. True when there was one. */
export function closePanel(focus = false) {
  if (!shown) return false;
  const { button, panel } = shown;
  shown = null;
  panel.hidden = true;
  button.setAttribute('aria-expanded', 'false');
  if (focus) button.focus();
  return true;
}

/** A button and the panel it opens under itself. `fill` runs before it opens. */
export function panel(button, content, fill) {
  button.setAttribute('aria-expanded', 'false');
  content.hidden = true;
  button.addEventListener('click', () => {
    const open = shown?.panel === content;
    closePanel();
    if (open) return;
    fill?.();
    content.hidden = false;
    content.style.translate = '';
    button.setAttribute('aria-expanded', 'true');
    shown = { button, panel: content };
    const { left, right } = content.getBoundingClientRect();
    // Not innerWidth: a phone counts what sticks out as a part of the window.
    const width = document.documentElement.clientWidth;
    if (left < 8) content.style.translate = `${8 - left}px`;
    else if (right > width - 8) content.style.translate = `${width - 8 - right}px`;
  });
  return h('span.has', null, button, content);
}

addEventListener('click', (event) => {
  if (shown && !shown.panel.contains(event.target) && !shown.button.contains(event.target)) closePanel();
});

/** Copies a text and says on the button whether it worked. `field` holds the same text. */
export async function copy(button, text, field) {
  const label = button.textContent;
  let done = 'Copied';
  try {
    await navigator.clipboard.writeText(await text);
  } catch {
    // A frame may not use the clipboard, but it may select the text.
    field?.select();
    done = field ? 'Press Ctrl+C' : 'Not copied';
  }
  button.textContent = done;
  setTimeout(() => (button.textContent = label), 1400);
}

/** Gives a file to the visitor. */
export function save(blob, name) {
  const link = h('a', { href: URL.createObjectURL(blob), download: name });
  document.body.append(link);
  link.click();
  link.remove();
  // The download has its own hold on the bytes once it has begun.
  setTimeout(() => URL.revokeObjectURL(link.href), 60_000);
}

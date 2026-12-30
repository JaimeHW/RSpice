// One scroll bar for the whole page. It lies on top of what it scrolls and
// shows while the pointer is there or something moves, so the rows of a list
// or a table reach the edge of their area.

import { h } from './dom.js';

const AREAS = '.text, .graphs, .scroll, .strips, .info, .tl > div, .tb, .pop';
/** The shortest bar that is still easy to take. */
const SHORTEST = 28;

const room = (area) => area.scrollHeight - area.clientHeight;
const scrolls = (area) => room(area) > 1 && getComputedStyle(area).overflowY !== 'hidden' && getComputedStyle(area).overflowY !== 'visible';

/** The nearest area around an element that has more than it shows. */
function areaOf(element) {
  let area = element.closest?.(AREAS);
  while (area && !scrolls(area)) area = area.parentElement.closest(AREAS);
  return area;
}

export function scrollBar() {
  // Other browsers keep their own bar, which lies on top already.
  if (!CSS.supports('selector(::-webkit-scrollbar)')) return;
  const bar = h('div.bar', { hidden: true });
  document.body.append(bar);
  let area = null;
  let held = false;
  let timer;
  const place = () => {
    bar.hidden = !area?.isConnected || !scrolls(area);
    if (bar.hidden) return;
    const { left, top } = area.getBoundingClientRect();
    const { clientHeight: height, clientWidth: width, scrollTop } = area;
    const long = Math.max(SHORTEST, (height * height) / area.scrollHeight);
    bar.style.height = `${long}px`;
    bar.style.translate = `${left + area.clientLeft + width - 10}px ${top + area.clientTop + ((height - long) * scrollTop) / room(area)}px`;
  };
  const show = (next) => {
    clearTimeout(timer);
    area = next;
    place();
  };

  document.addEventListener('pointerover', ({ target, pointerType }) => {
    if (held || target === bar || pointerType === 'touch') return;
    show(areaOf(target));
  });
  document.documentElement.addEventListener('pointerleave', () => held || show(null));
  document.addEventListener('scroll', ({ target }) => {
    if (target === document || !target.matches?.(AREAS)) return;
    if (held && target !== area) return;
    show(target);
    if (!held && !target.matches(':hover') && !bar.matches(':hover')) timer = setTimeout(() => show(null), 900);
  }, { capture: true, passive: true });

  bar.addEventListener('pointerdown', (event) => {
    event.preventDefault();
    bar.setPointerCapture(event.pointerId);
    held = true;
    const [from, start] = [event.clientY, area.scrollTop];
    const each = room(area) / (area.clientHeight - bar.offsetHeight);
    const move = (next) => (area.scrollTop = start + (next.clientY - from) * each);
    bar.addEventListener('pointermove', move);
    bar.addEventListener('lostpointercapture', () => {
      held = false;
      bar.removeEventListener('pointermove', move);
    }, { once: true });
  });
  bar.addEventListener('wheel', (event) => {
    event.preventDefault();
    area.scrollTop += event.deltaY * (event.deltaMode === 1 ? 33 : 1);
  }, { passive: false });
}

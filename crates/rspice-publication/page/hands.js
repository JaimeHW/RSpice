// Pointer, wheel, touch and keyboard on graphs that share a horizontal axis.

import { light } from './focus.js';

const clamp = (value, low, high) => Math.max(low, Math.min(high, value));

/** How much one turn of the wheel, or one pinch on a touch pad, zooms. */
export function wheelZoom(event) {
  const lines = event.deltaMode === 1 ? 33 : 1;
  const by = clamp(event.deltaY * lines, -120, 120);
  // A pinch arrives as a wheel with Ctrl and small steps.
  return Math.exp(by * (event.ctrlKey && Math.abs(by) < 30 ? 0.012 : 0.0022));
}

/** The keys that every graph answers to. */
export function zoomKeys(host, graph, more = {}) {
  host.addEventListener('keydown', (event) => {
    if (event.ctrlKey || event.metaKey || event.altKey || event.target.closest('button, input')) return;
    const act = {
      '+': () => graph.zoom(0.5),
      '=': () => graph.zoom(0.5),
      '-': () => graph.zoom(2),
      0: () => graph.fit(),
      f: () => graph.fit(),
      Home: () => graph.fit(),
      ...more,
    }[event.key];
    if (!act) return;
    event.preventDefault();
    act();
  });
}

/**
 * The pointer on one row. Dragging zooms to a box, on the vertical axis it
 * moves the values, and with Shift or the middle button it moves along. Touch
 * moves the pointer line or a cursor, and two fingers zoom.
 */
export function hands(graph, row) {
  const pad = row.over;
  const { host, hooks, view } = graph;
  const place = (event) => {
    const box = pad.getBoundingClientRect();
    return [event.clientX - box.left, event.clientY - box.top];
  };
  /** The cursor under the pointer, or -1. */
  const cursorAt = (x) =>
    view.cursors?.findIndex((c) => graph.inside(c) && Math.abs(graph.across(c) - x) < 8) ?? -1;
  const point = (x, y) => light('pointer', { key: hooks.key, x: graph.pointed(x), graph, row, y });
  const fingers = new Map();
  let pinch = null;

  const dragCursor = (x) => {
    view.cursors[graph.grabbed] = graph.pointed(x);
    graph.ask(false);
  };
  /** Heights as they are spaced on the axis. */
  const spaced = (v) => (row.log ? Math.log10(v) : v);
  const unspaced = (v) => (row.log ? 10 ** v : v);
  const valueAt = (y) => {
    const [a, b] = row.shown.map(spaced);
    return b - ((y - 3) / (row.height - 6)) * (b - a);
  };

  pad.addEventListener('pointerdown', (event) => {
    if (!graph.ready) return;
    const [x, y] = place(event);
    if (event.pointerType === 'touch') {
      fingers.set(event.pointerId, [x, y]);
      if (fingers.size === 2) {
        pinch = [...fingers.values()].map(([at]) => graph.under(at));
        light('pointer', null);
        return;
      }
      graph.grabbed = cursorAt(x);
      if (graph.grabbed < 0) point(x, y);
      return;
    }
    if (event.button === 2) return;
    event.preventDefault();
    if (!hooks.embed) host.focus({ preventScroll: true });
    pad.setPointerCapture(event.pointerId);
    if (x < graph.left) {
      if (!row.lanes) graph.panning = { from: y, range: row.shown.map(spaced) };
    } else if (event.button === 1 || event.shiftKey) {
      graph.panning = { from: x, along: [graph.x0, graph.x1] };
      pad.style.cursor = 'grabbing';
    } else {
      graph.grabbed = cursorAt(x);
      if (graph.grabbed < 0) graph.selection = { row, from: [x, y], to: [x, y], kind: 'across' };
    }
  });

  pad.addEventListener('pointermove', (event) => {
    if (!graph.ready) return;
    const [x, y] = place(event);
    if (event.pointerType === 'touch') {
      if (!fingers.has(event.pointerId)) return;
      fingers.set(event.pointerId, [x, y]);
      if (pinch && fingers.size === 2) {
        const [p, q] = [...fingers.values()].map(([at]) => at);
        if (Math.abs(p - q) < 12) return;
        // The two positions stay under the two fingers.
        const each = (pinch[1] - pinch[0]) / (q - p);
        const start = pinch[0] - (p - graph.left) * each;
        graph.look(start, start + graph.plotWidth * each);
      } else if (graph.grabbed >= 0) dragCursor(x);
      else point(x, y);
      return;
    }
    if (graph.panning) {
      const { from, range, along } = graph.panning;
      if (along) {
        const by = ((from - x) / graph.plotWidth) * (along[1] - along[0]);
        graph.look(along[0] + by, along[1] + by);
      } else {
        const by = ((y - from) / (row.height - 6)) * (range[1] - range[0]);
        graph.stretch(row, range.map((v) => unspaced(v + by)));
      }
      return;
    }
    if (graph.grabbed >= 0) return dragCursor(x);
    if (graph.selection) {
      const { selection } = graph;
      selection.to = [
        clamp(x, graph.left, graph.left + graph.plotWidth),
        clamp(y, 3, row.height - 3),
      ];
      const [w, height] = [0, 1].map((k) => Math.abs(selection.to[k] - selection.from[k]));
      selection.kind = row.lanes || height < 14 ? 'across' : w < 14 ? 'up' : 'box';
      graph.ask(false);
      return;
    }
    pad.style.cursor = x < graph.left ? (row.lanes ? '' : 'ns-resize') : cursorAt(x) >= 0 ? 'ew-resize' : '';
    if (x < graph.left) light('pointer', null);
    else point(x, y);
  });

  const lift = (event) => {
    if (event.pointerType === 'touch') {
      fingers.delete(event.pointerId);
      if (fingers.size < 2) pinch = null;
      if (graph.grabbed >= 0) hooks.changed();
      graph.grabbed = -1;
      return;
    }
    if (graph.selection) {
      const { from, to, kind } = graph.selection;
      graph.selection = null;
      const [w, height] = [0, 1].map((k) => Math.abs(to[k] - from[k]));
      if (kind !== 'across' && height >= 14) {
        const ends = [valueAt(from[1]), valueAt(to[1])].map(unspaced);
        graph.stretch(row, ends.sort((a, b) => a - b));
      }
      if (kind !== 'up' && w >= 8) graph.look(...[from[0], to[0]].map((at) => graph.under(at)).sort((a, b) => a - b));
    }
    if (graph.grabbed >= 0) hooks.changed();
    graph.grabbed = -1;
    graph.panning = null;
    pad.style.cursor = '';
    graph.ask(true);
  };
  pad.addEventListener('pointerup', lift);
  pad.addEventListener('pointercancel', lift);
  pad.addEventListener('pointerleave', (event) => {
    if (event.pointerType !== 'touch' && graph.grabbed < 0 && !graph.selection && !graph.panning) light('pointer', null);
  });
  pad.addEventListener('dblclick', (event) => {
    if (place(event)[0] < graph.left) graph.stretch(row, null);
    else graph.fit();
  });

  pad.addEventListener('wheel', (event) => {
    if (!graph.ready) return;
    const held = event.ctrlKey || event.metaKey;
    if (!held && !event.shiftKey && (hooks.embed || graph.scrolls)) {
      // The page around it, or a tall stack, scrolls.
      if (hooks.embed) hooks.hint();
      return;
    }
    event.preventDefault();
    const [x, y] = place(event);
    const lines = event.deltaMode === 1 ? 33 : 1;
    if (event.shiftKey || Math.abs(event.deltaX) > Math.abs(event.deltaY)) {
      graph.pan(((event.deltaX || event.deltaY) * lines) / graph.plotWidth);
      return;
    }
    const factor = wheelZoom(event);
    if (x < graph.left && !row.lanes) {
      const at = valueAt(y);
      const [a, b] = row.shown.map((v) => at + (spaced(v) - at) * factor);
      if (b - a > Math.max(Math.abs(at), 1e-15) * 1e-9) graph.stretch(row, [a, b].map(unspaced));
      return;
    }
    const at = graph.under(x);
    graph.look(at - (at - graph.x0) * factor, at + (graph.x1 - at) * factor);
  }, { passive: false });
}

/** The two cursor tags on the axis, the bar that shows the part in view, and the keys. */
export function tags(graph) {
  const { view, hooks } = graph;
  if (hooks.embed) return;
  graph.tags.forEach((tag, i) => {
    tag.addEventListener('pointerdown', (event) => {
      event.preventDefault();
      tag.focus({ preventScroll: true });
      const at = graph.position(view.cursors[i]);
      if (tag.classList.contains('gone')) {
        const half = (graph.x1 - graph.x0) / 2;
        graph.look(at - half, at + half);
        return;
      }
      tag.setPointerCapture(event.pointerId);
      const left = graph.axis.getBoundingClientRect().left;
      const hold = event.clientX - left - graph.across(view.cursors[i]);
      graph.grabbed = i;
      const move = (next) => {
        view.cursors[i] = graph.pointed(next.clientX - left - hold);
        graph.ask(false);
      };
      const done = () => {
        tag.removeEventListener('pointermove', move);
        graph.grabbed = -1;
        graph.ask(false);
        hooks.changed();
      };
      tag.addEventListener('pointermove', move);
      tag.addEventListener('pointerup', done, { once: true });
      tag.addEventListener('pointercancel', done, { once: true });
    });
    tag.addEventListener('keydown', (event) => {
      const by = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1 }[event.key];
      if (!by) return;
      event.preventDefault();
      event.stopPropagation();
      if (graph.stems) {
        const at = graph.stems.locate(view.cursors[i], new Set()) + by;
        const x = graph.stems.levels[0].x.value(clamp(at, 0, graph.stems.length - 1));
        if (x !== undefined) view.cursors[i] = x;
      } else {
        const step = (graph.x1 - graph.x0) / (event.shiftKey ? 20 : 200);
        view.cursors[i] = graph.value(clamp(graph.position(view.cursors[i]) + by * step, graph.start0, graph.end0));
      }
      graph.ask(false);
      hooks.changed();
    });
  });

  const bar = graph.overview;
  bar.addEventListener('pointerdown', (event) => {
    event.preventDefault();
    bar.setPointerCapture(event.pointerId);
    const box = bar.getBoundingClientRect();
    const half = (graph.x1 - graph.x0) / 2;
    const at = (e) => graph.start0 + ((e.clientX - box.left) / box.width) * (graph.end0 - graph.start0);
    const start = at(event);
    const hold = start >= graph.x0 && start <= graph.x1 ? start - (graph.x0 + graph.x1) / 2 : 0;
    const move = (e) => graph.look(at(e) - hold - half, at(e) - hold + half);
    move(event);
    bar.addEventListener('pointermove', move);
    const done = () => bar.removeEventListener('pointermove', move);
    bar.addEventListener('pointerup', done, { once: true });
    bar.addEventListener('pointercancel', done, { once: true });
  });

  zoomKeys(graph.host, graph, {
    ArrowLeft: () => graph.pan(-0.1),
    ArrowRight: () => graph.pan(0.1),
    c: () => hooks.toggleCursors(),
  });
}

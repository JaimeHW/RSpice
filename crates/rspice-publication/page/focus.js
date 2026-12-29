// What is lit across the page: a net on the schematic lights up its traces, and
// the pointer on one graph shows the same moment on the others.

const watchers = new Set();

export const focus = {
  /** The net under the pointer, by its full name. */
  net: null,
  /** The net that was clicked. */
  pinned: null,
  /** The parts that a row in a list or a table names. */
  part: null,
  /** The measured value under the pointer, "result:value". */
  value: null,
  /** Where the pointer is on a graph: { key, x, graph, row, y }. */
  pointer: null,
};

export const litNet = () => focus.net || focus.pinned;

/** Calls `change(what)` whenever something is lit. Returns how to stop. */
export function watch(change) {
  watchers.add(change);
  return () => watchers.delete(change);
}

export function light(what, value) {
  if (focus[what] === value) return;
  focus[what] = value;
  watchers.forEach((change) => change(what));
}

/** Lights the net or part of a row while the pointer or the keyboard is on it. */
export function lights(element, { net, part, value }) {
  const on = () => {
    if (net) light('net', net);
    if (part) light('part', part);
    if (value) light('value', value);
  };
  const off = () => {
    if (net) light('net', null);
    if (part) light('part', null);
    if (value) light('value', null);
  };
  element.addEventListener('mouseenter', on);
  element.addEventListener('mouseleave', off);
  element.addEventListener('focus', on);
  element.addEventListener('blur', off);
  return element;
}

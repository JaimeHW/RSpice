// A netlist or another source file, with line numbers and colours. All of it is
// in the page, so the browser's own search finds everything; parts out of sight
// are neither laid out nor coloured.

import { h } from './dom.js';
import { pieces, places } from './syntax.js';

const CHUNK = 200;
const LINE = 20;

export class Source {
  constructor(host, text, language) {
    const lines = text.replace(/\r\n?/g, '\n').replace(/\n$/, '').split('\n');
    this.host = host;
    this.places = places(lines);
    const digits = String(lines.length).length;
    const longest = lines.reduce((most, line) => Math.max(most, line.length), 0);
    const colour = (part) => {
      const from = +part.dataset.from;
      part.lastChild.replaceChildren(
        ...lines.slice(from, from + CHUNK).flatMap((line, i) => [
          i ? '\n' : '',
          ...pieces(line, language).map(([piece, kind]) => (kind ? h(`span.${kind}`, null, piece) : piece)),
        ]),
      );
    };
    this.near = new IntersectionObserver((entries) => {
      for (const { target, isIntersecting } of entries) {
        if (!isIntersecting) continue;
        this.near.unobserve(target);
        colour(target);
      }
    }, { root: host, rootMargin: '600px' });
    // The sheet of lines is as wide as its longest line, so the numbers stay at the edge.
    const source = h('div.src', { style: { '--digits': digits, '--longest': longest } });
    for (let from = 0; from < lines.length; from += CHUNK) {
      const some = lines.slice(from, from + CHUNK);
      const part = h(
        'div.lines',
        { 'data-from': from, style: { 'contain-intrinsic-height': `${some.length * LINE}px` } },
        h('pre.ln', { 'aria-hidden': 'true' }, some.map((_, i) => from + i + 1).join('\n')),
        h('pre', { dir: 'ltr' }, some.join('\n')),
      );
      source.append(part);
      // The first lines have their colours at once, and the others when they come near.
      if (from) this.near.observe(part);
      else colour(part);
    }
    host.replaceChildren(source);
  }

  /** Brings a line to the top. */
  show(line) {
    this.host.scrollTop = Math.max(0, line * LINE - 10);
  }

  end() {
    this.near.disconnect();
  }
}

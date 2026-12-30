// The list on the left: the sheets as a tree, every graph with a small picture
// of itself, and the texts. Only the rows near the screen are in the page.

import { h, icon, name, panel } from './dom.js';
import { counted, middle } from './format.js';
import { failed } from './info.js';
import { STALE } from './figure.js';
import { thumbnail } from './thumb.js';

const CHUNK = 40;
/** The box to search in appears when there are more entries than this. */
const SEARCHED = 20;
const phone = matchMedia('(max-width: 680px)');

const LICENCES = {
  'all-rights-reserved': ['All rights reserved', 'You may look at this page. Ask the author before you use the design.'],
  'CC-BY-4.0': ['CC BY 4.0', 'You may use and change this, also for money. Name the author.'],
  'CC-BY-SA-4.0': ['CC BY-SA 4.0', 'You may use and change this, also for money. Name the author, and share what you make from it under the same licence.'],
  'CC0-1.0': ['CC0 1.0', 'You may do anything with this design. You do not have to name the author.'],
  'CERN-OHL-P-2.0': ['CERN-OHL-P-2.0', 'You may use, change and sell this design. Keep the author’s notices with it.'],
  'CERN-OHL-S-2.0': ['CERN-OHL-S-2.0', 'You may use, change and sell this design. Share what you make from it under the same licence.'],
  MIT: ['MIT', 'You may use, change and sell this. Keep the licence text with it.'],
};

/** The lines of the tree in front of each sheet: down, across or both. */
function rails(depths, i) {
  const out = [];
  for (let level = 1; level <= depths[i]; level++) {
    let more = false;
    for (let k = i + 1; k < depths.length && depths[k] >= level && !more; k++) more = depths[k] === level;
    out.push(level < depths[i] ? (more ? 'down' : '') : more ? 'branch' : 'last');
  }
  return out;
}

export class List {
  /** `choose(entry, how)` is called with 'show', 'beside' or 'toggle'. */
  constructor(design, { choose, report, preview }) {
    Object.assign(this, { design, choose });
    const { sheets, figures, texts, page } = design;
    const depths = sheets.map((sheet) => sheet.depth);
    this.sections = [
      ['Schematic', 28, sheets.map((sheet, i) => ({ find: sheet.name, make: () => this.#sheet(sheet, i, rails(depths, i), depths[i + 1] > depths[i]) }))],
      ['Results', 45, figures.map((entry) => ({ find: `${entry.title} ${entry.under}`, make: () => this.#figure(entry) }))],
      [texts.length > 1 ? 'Notes and files' : 'Text', 28, [
        ...design.tops.filter((top) => top.is === 'notes').map((top) => ({ find: 'notes', make: () => this.#row(top, 'notes', h('span', null, 'Notes')) })),
        ...design.tops.filter((top) => top.is === 'text').map((top) => ({ find: texts[top.text].name, make: () => this.#text(top) })),
      ]],
    ].filter(([, , entries]) => entries.length);
    for (const section of this.sections) section[2].forEach((entry) => (entry.find = entry.find.toLowerCase()));

    this.on = { top: null, figures: [] };
    this.scroll = h('nav.scroll', { 'aria-label': 'On this page' });
    const count = this.sections.reduce((sum, [, , entries]) => sum + entries.length, 0);
    const words = 'Find a sheet, graph or file';
    const seek = h('input', { placeholder: words, 'aria-label': words, oninput: () => this.#fill(seek.value.trim().toLowerCase()) });
    this.element = h('aside', null,
      count > SEARCHED && h('label.find', null, icon('find'), seek),
      this.scroll,
      page.based_on && h('p.based', { dir: 'auto' }, 'Based on ', h('a', { href: `${preview?.origin ?? ''}/${page.based_on.slug}` }, name(page.based_on.title)), ' by ', name(page.based_on.author)),
      h('footer', null, this.#licence(), h('button', { onclick: report, disabled: Boolean(preview) }, 'Report')));
    this.#fill('');
    phone.addEventListener('change', () => this.#fill(seek.value.trim().toLowerCase()));
  }

  #licence() {
    const [title, words] = LICENCES[this.design.page.licence];
    return panel(h('button', null, title), h('span.pop.licence', null, words));
  }

  /** Writes the sections, with the entries whose name has the text. */
  #fill(query) {
    this.near?.disconnect();
    this.near = new IntersectionObserver((entries) => {
      for (const { target, isIntersecting } of entries) {
        if (isIntersecting) this.#show(target);
        else if (target.firstChild) this.#hide(target);
      }
    }, { root: phone.matches ? null : this.scroll, rootMargin: '600px' });
    this.chunks = new Map();
    this.scroll.replaceChildren();
    this.scroll.classList.toggle('finding', !!query);
    const found = this.sections
      .map(([title, height, entries]) => [title, height, query ? entries.filter((entry) => entry.find.includes(query)) : entries])
      .filter(([, , shown]) => shown.length);
    this.scroll.style.setProperty('--n', found.length);
    let made = 0;
    found.forEach(([title, height, shown], i) => {
      const heading = h('h3', { style: { '--i': i } }, h('button', { onclick: () => this.#goTo(heading, i) }, title));
      this.scroll.append(heading);
      for (let from = 0; from < shown.length; from += CHUNK) {
        const some = shown.slice(from, from + CHUNK);
        const chunk = h('div.rows', { style: { '--rows': some.length, '--row': `var(--${height === 45 ? 'result' : 'entry'})` } });
        this.chunks.set(chunk, some);
        this.scroll.append(chunk);
        // What a window can show is there at once. The observer hides what is out of sight.
        if (made < 2 * CHUNK) this.#show(chunk);
        made += some.length;
        this.near.observe(chunk);
      }
    });
    if (!found.length) this.scroll.append(h('p.nil', null, 'Nothing has that name.'));
  }

  #show(chunk) {
    if (chunk.firstChild) return;
    chunk.append(...this.chunks.get(chunk).map((entry) => entry.make()));
    chunk.querySelectorAll('.it').forEach((row) => this.#mark(row));
  }

  #hide(chunk) {
    // The row that has the keyboard stays.
    if (!chunk.contains(document.activeElement)) chunk.replaceChildren();
  }

  #goTo(heading, i) {
    const first = heading.nextElementSibling;
    this.scroll.scrollTop += first.getBoundingClientRect().top - this.scroll.getBoundingClientRect().top - 30 * (i + 1);
  }

  // --------------------------------------------------------------- the rows

  #row(top, sign, ...content) {
    const row = h('button.it.s', { onclick: () => this.choose(top, 'show') }, icon(sign), content);
    row.entry = top;
    return row;
  }

  #sheet(sheet, i, lines, open) {
    const top = this.design.topOf(i);
    const count = sheet.copies.length;
    const row = this.#row(top, sheet.depth ? 'block' : 'page', h('span', null, name(middle(sheet.name, 26))), count > 1 && h('i.x', { title: `Used ${counted(count, 'time')}` }, `×${count}`));
    row.title = sheet.name;
    row.prepend(...lines.map((line) => h(line ? `s.${line}` : 's')));
    // From under its sign down to the sheets inside it.
    if (open) row.append(h(sheet.depth ? 's.stem' : 's.stem.page', { style: { left: `${21 + 16 * sheet.depth}px` } }));
    return row;
  }

  #text(top) {
    const { name: title } = this.design.texts[top.text];
    if (!top.missing) {
      const row = this.#row(top, 'code', h('span', null, name(middle(title, 28))));
      row.title = title;
      return row;
    }
    return h('div.it.s.miss', { title: 'The author did not include this file' }, icon('code'), h('span', null, name(middle(title, 24))), h('i.x', null, 'Not included'));
  }

  #figure(entry) {
    const { title, under, set, values, figure } = entry;
    const picture = h('canvas.th', { 'aria-hidden': 'true' });
    thumbnail(picture, figure);
    const bad = values.some((value) => value.verdict === 'fail');
    const row = h('button.it.g', {
      title: under ? `${title}, ${under}` : title,
      onclick: (event) => this.choose(entry, event.ctrlKey || event.metaKey ? 'toggle' : 'show'),
    }, picture, h('span', null, h('b', { dir: 'auto' }, title), h('i', { dir: 'auto' }, under)), set.stale ? h('em.st', { title: STALE }, icon('warning')) : bad && failed());
    row.entry = entry;
    const add = h('button.ad', {
      title: 'Show it beside the graph on screen',
      'aria-label': `Show ${title} beside the graph on screen`,
      onclick: () => this.choose(entry, 'beside'),
    }, icon('add'));
    return h('div.gi', null, row, add);
  }

  /** Marks what is on screen. */
  show(top, figures) {
    this.on = { top, figures };
    this.scroll.querySelectorAll('.it').forEach((row) => this.#mark(row));
  }

  #mark(row) {
    const { entry } = row;
    if (!entry) return;
    const { top, figures } = this.on;
    const on = entry.is ? entry === top || (entry.is === 'sheet' && top?.is === 'sheet' && entry.sheet === top.sheet) : figures.includes(entry);
    row.classList.toggle('on', on);
    if (on) row.setAttribute('aria-current', 'true');
    else row.removeAttribute('aria-current');
    if (row.nextSibling?.classList.contains('ad')) row.nextSibling.hidden = on;
  }
}

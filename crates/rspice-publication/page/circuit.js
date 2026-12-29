// The upper pane: a sheet of the schematic, a text, or the notes. A result that
// is a few numbers is written on the schematic, and listed in this pane.

import { copy, h, icon, name, panel, press } from './dom.js';
import { gap, savePicture, STALE, tool } from './figure.js';
import { joined } from './format.js';
import { Info } from './info.js';
import { Sheet } from './sheet.js';
import { Source } from './text.js';

export class CircuitPane {
  /** `views` keeps the window of each sheet, and `pane` is the page around it. */
  constructor(design, views, pane) {
    Object.assign(this, { design, views, pane });
    this.element = h('section.pane.circuit', { 'aria-label': 'Schematic' });
    this.top = null;
    this.entry = null;
  }

  /** Shows one of the design's `tops`, or nothing. */
  show(top) {
    const focused = this.element.contains(document.activeElement);
    this.#clear();
    this.top = top;
    this.maxButton = tool('enlarge', 'Enlarge', () => this.pane.enlarge(this));
    this.maxButton.classList.add('max');
    this.path = h('nav.path', { 'aria-label': 'Where this sheet is' });
    this.tools = h('span.tools');
    this.say = h('p.say', { dir: 'auto' });
    this.body = h('div.cv');
    this.row = h('div.bd', null, this.body);
    if (top?.is === 'sheet') this.#sheet(top);
    else if (top?.is === 'text') this.#text(this.design.texts[top.text]);
    else if (top) this.#notes();
    this.element.setAttribute('aria-label', !top || top.is === 'sheet' ? 'Schematic' : top.is === 'notes' ? 'Notes' : this.design.texts[top.text].name);
    this.element.replaceChildren(
      h('header', { ondblclick: (event) => event.target.closest('button, input') || this.pane.enlarge(this) }, this.path, this.say, this.tools),
      this.row,
    );
    if (!this.pane.embed) this.tools.append(this.maxButton);
    this.#result();
    if (focused) this.path.querySelector('.on')?.focus?.();
  }

  #clear() {
    this.showing = null;
    this.sheet?.end();
    this.source?.end();
    this.info?.end();
    this.sheet = this.source = this.info = this.infoButton = null;
  }

  // ----------------------------------------------------------- what it shows

  #sheet(top) {
    const { design, pane } = this;
    const { page, sheets } = design;
    const { embed } = pane;
    this.body.classList.add('sheet');
    const trail = design.trail(top);
    trail.forEach((step, i) => {
      if (i) this.path.append(h('i', null, '/'));
      this.path.append(i === trail.length - 1 ? this.#here(step) : h('button', { onclick: () => pane.showTop(step) }, name(this.#title(step))));
    });
    if (trail.length < 2 && !embed && page.summary) {
      this.say.textContent = joined(page.summary);
      this.say.title = page.summary;
    }
    const fit = tool('fit', 'Fit', () => this.sheet?.fit());
    if (embed) this.tools.append(fit);
    else {
      const [out, more] = [tool('out', 'Zoom out', () => this.sheet?.zoom(1.25)), tool('in', 'Zoom in', () => this.sheet?.zoom(0.8))];
      out.classList.add('zoom');
      more.classList.add('zoom');
      this.tools.append(out, more, fit, gap(), tool('picture', 'Save picture', () => this.sheet && savePicture(this.sheet.picture(), this.#title(top))));
    }
    this.#load(pane.store.json(sheets[top.sheet].drawing), (drawing) => {
      this.sheet = new Sheet(this.body, drawing, {
        top,
        design,
        embed,
        view: this.views[sheets[top.sheet].drawing] ??= {},
        hooks: {
          hint: pane.hint,
          open: (block, sheet) => pane.showTop(design.opened(top, block, sheet)),
          net: pane.plot,
          part: pane.findPart,
          about: pane.aboutNet,
        },
      });
      this.sheet.annotate(this.circuit);
    });
  }

  #title(top) {
    const { name: sheet, copies } = this.design.sheets[top.sheet];
    return copies.length > 1 ? top.title : sheet;
  }

  /** The sheet on screen. When it is used more than once, a menu of its copies. */
  #here(top) {
    const { design, pane } = this;
    const title = this.#title(top);
    if (design.sheets[top.sheet].copies.length < 2) return h('b.on', { 'aria-current': 'true' }, name(title));
    const copies = design.tops.filter((other) => other.is === 'sheet' && other.sheet === top.sheet);
    const list = h('div.pop.list');
    // A sheet can have thousands of copies, so the menu is filled when it opens.
    return panel(
      h('button.on', { title: 'Choose which copy to show' }, name(title), icon('down')),
      list,
      () => list.replaceChildren(...copies.map((other) => h('button', { class: other === top ? 'on' : null, onclick: () => pane.showTop(other) }, name(other.title)))),
    );
  }

  #text(text) {
    this.path.append(h('b.on', null, name(text.name)));
    this.say.textContent = text.about ?? '';
    this.body.classList.add('text');
    this.body.tabIndex = 0;
    const file = this.pane.store.text(text.file);
    const button = h('button.txt', { onclick: () => copy(button, file) }, 'Copy');
    this.tools.append(button);
    this.#load(file, (content) => {
      this.source = new Source(this.body, content, text.language);
      const { places } = this.source;
      if (places.length < 2) return;
      const list = h('div.pop.list', null, places.map(([place, line]) => h('button', { onclick: () => this.source.show(line) }, name(place), h('i', null, `line ${line + 1}`))));
      this.tools.prepend(panel(h('button.txt', null, 'Go to', icon('down')), list));
    });
  }

  #notes() {
    const { page, notes } = this.design;
    this.path.append(h('b.on', null, 'Notes'));
    this.body.classList.add('text');
    this.body.tabIndex = 0;
    const text = [page.summary, ...notes].filter(Boolean);
    this.body.append(h('div.doc', { dir: 'auto' }, h('h2', { dir: 'auto' }, joined(page.title)), text.map((words) => h('p', { dir: 'auto' }, joined(words)))));
  }

  /** Waits for a file. A pane that shows something else by then ignores it. */
  async #load(file, use) {
    const mine = (this.showing = {});
    try {
      const content = await file;
      if (this.showing === mine) use(content);
    } catch (error) {
      console.error(error);
      if (this.showing !== mine) return;
      this.body.replaceChildren(h('p.problem', { role: 'alert' }, icon('warning'), 'This could not be loaded.', h('button', { onclick: () => this.show(this.top) }, 'Try again')));
    }
  }

  // ------------------------------------------------------------- the result

  /** Writes a figure's values on the schematic. `listed` also shows its panel here. */
  annotate(entry, listed) {
    const { circuit } = this;
    this.circuit = entry?.figure.on_circuit;
    if (circuit !== this.circuit) this.sheet?.annotate(this.circuit);
    const next = listed ? entry : null;
    if (next === this.entry) return;
    this.entry = next;
    // The pane is built again, so that its title row and its panel belong together.
    this.show(this.top);
  }

  #result() {
    const { entry, pane } = this;
    this.element.classList.toggle('res', !!entry);
    this.element.classList.toggle('bare', !!entry && !this.top);
    if (!entry) {
      this.element.classList.remove('open');
      return;
    }
    const { set, title } = entry;
    this.say.classList.add('from');
    this.say.classList.toggle('old', !!set.stale);
    // Without a schematic the title of the pane names the result already.
    const named = this.top ? title : '';
    if (!this.top) this.path.append(h('b.on', null, name(title)));
    this.say.replaceChildren(...(set.stale
      ? [icon('warning'), named ? `${named}, ${STALE.toLowerCase()}` : STALE]
      : [joined([named, set.about].filter(Boolean).join('. '))]));
    this.info = new Info(entry, { store: pane.store });
    this.row.append(this.info.element);
    this.infoButton = h('button.txt.inf', { title: this.info.title, onclick: () => pane.toggleInfo(this) }, icon('info'), 'Info', this.info.bad > 0 && h('u'));
    const close = tool('close', 'Close this result', () => pane.close(this));
    close.classList.add('shut');
    this.maxButton.before(gap(), this.infoButton);
    this.tools.append(close);
  }

  open(on) {
    this.element.classList.toggle('open', on);
    if (this.infoButton) press(this.infoButton, on);
  }

  end() {
    this.#clear();
    this.element.remove();
  }
}

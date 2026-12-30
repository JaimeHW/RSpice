// The description of the page, with the questions the rest of the page asks it.

/** A name as it stands in an address: letters and digits of any script. */
export const slug = (text) =>
  text.normalize('NFC').toLowerCase().replace(/[^\p{L}\p{M}\p{N}]+/gu, '-').replace(/^-|-$/g, '') || 'x';

/** Gives every entry a name of its own: noise, noise-2, noise-3. */
function named(entries, nameOf) {
  const used = new Set();
  for (const entry of entries) {
    const first = nameOf(entry);
    let name = first;
    for (let n = 2; used.has(name); n++) name = `${first}-${n}`;
    used.add(name);
    entry.address = name;
  }
  return entries;
}

export class Design {
  constructor(page) {
    this.page = page;
    this.sheets = page.sheets ?? [];
    this.results = page.results ?? [];
    this.texts = page.texts ?? [];
    this.notes = page.notes ?? [];

    /** Every graph and table, in the order of the list. */
    this.figures = this.results.flatMap((set, result) => {
      const many = set.figures.length > 1;
      return set.figures.map((figure, index) => ({
        id: `${result}/${index}`,
        result,
        index,
        set,
        figure,
        title: many ? figure.name : set.name,
        under: figure.name === set.name ? (set.about ?? '') : many ? set.name : figure.name,
        values: (set.values ?? []).map((value, i) => ({ ...value, index: i })).filter((value) => (value.figure ?? 0) === index),
        note: index === (set.note_figure ?? 0) ? (set.note ?? []) : [],
      }));
    });
    named(this.figures, ({ set, figure }) => slug(set.name) + (set.figures.length > 1 ? `/${slug(figure.name)}` : ''));

    /** What the upper pane can show: each copy of a sheet, each text, the notes. */
    this.tops = [
      ...this.sheets.flatMap((sheet, i) => {
        const names = new Set(sheet.copies.map((copy) => copy.name));
        return sheet.copies.map((copy, c) => ({
          is: 'sheet',
          sheet: i,
          copy: c,
          path: copy.path ?? '',
          // Copies in different blocks can share a name, and then the path tells them apart.
          title: names.size === sheet.copies.length ? copy.name : (copy.path ?? '').replace(/\.$/, '') || copy.name,
        }));
      }),
      ...this.texts.map((text, i) => ({ is: 'text', text: i, missing: text.file == null })),
      ...(this.notes.length ? [{ is: 'notes' }] : []),
    ];
    named(this.tops.filter((top) => top.is === 'sheet'), (top) => {
      const { name, copies } = this.sheets[top.sheet];
      return slug(name) + (copies.length > 1 ? `/${slug(top.title)}` : '');
    });
    named(this.tops.filter((top) => top.is !== 'sheet'), (top) => (top.is === 'notes' ? 'notes' : slug(this.texts[top.text].name)));
  }

  figureOf(id) {
    return this.figures.find((entry) => entry.id === id);
  }

  topOf(sheet, copy = 0) {
    return this.tops.find((top) => top.is === 'sheet' && top.sheet === sheet && top.copy === copy);
  }

  /** The sheets from the top one down to this one. */
  trail(top) {
    const out = [top];
    let { depth } = this.sheets[top.sheet];
    for (let i = top.sheet - 1; i >= 0 && depth > 0; i--) {
      const { depth: above, copies } = this.sheets[i];
      if (above >= depth) continue;
      depth = above;
      // Of a sheet with copies, the one that this copy is inside.
      const paths = copies.map((copy) => copy.path ?? '');
      const inside = paths.filter((path) => out[0].path.startsWith(path) && path !== out[0].path);
      const longest = inside.sort((a, b) => b.length - a.length)[0];
      out.unshift(this.topOf(i, Math.max(0, paths.indexOf(longest))));
    }
    return out;
  }

  /** The copy of a sheet that a block on `top` opens. */
  opened(top, block, sheet) {
    const copies = this.tops.filter((other) => other.is === 'sheet' && other.sheet === sheet);
    const path = `${top.path}${block}.`;
    return (
      copies.find((copy) => copy.path === path) ??
      copies.find((copy) => copy.path.startsWith(top.path) && this.sheets[sheet].copies[copy.copy].name === block) ??
      copies.find((copy) => copy.path.startsWith(top.path)) ??
      copies[0]
    );
  }

  /** A net of a sheet by its full name. */
  netName(top, name) {
    return this.sheets[top.sheet].copies[top.copy].nets?.[name] ?? top.path + name;
  }

  /** The figures with a trace of this net, or with its voltage. */
  figuresOf(net) {
    return this.figures.filter(({ figure }) => netsOf(figure).has(net));
  }

  /** The files that the circuit needs and the author left out. */
  get missing() {
    return this.texts.filter((text) => text.file == null).map((text) => text.name);
  }
}

const nets = new WeakMap();
function netsOf(figure) {
  let found = nets.get(figure);
  if (!found) {
    const { content, on_circuit: circuit } = figure;
    const signals = [...(content.strips ?? []).flatMap((strip) => [...(strip.traces ?? []), ...(strip.lanes ?? [])]), ...(content.curves ?? [])];
    found = new Set([...signals.map((signal) => signal.net), ...Object.keys(circuit?.nets ?? {})]);
    found.delete(undefined);
    nets.set(figure, found);
  }
  return found;
}

// What is on screen, as the part of the address after "#". A reload and a link
// that was shared bring it back.

const short = (value) => String(Number(value.toPrecision(7)));
const both = (pair) => pair.map(short).join('_');

/** Letters of every script stay readable, and what an address needs is escaped. */
const escaped = (text) => encodeURIComponent(text).replaceAll('%2F', '/');

export function write(view) {
  const out = [];
  const { top, chosen } = view;
  if (top) out.push(`${top.is === 'sheet' ? 'sheet' : 'text'}=${escaped(top.address)}`);
  if (chosen.length) out.push(`graphs=${chosen.map((entry) => escaped(entry.address)).join(',')}`);
  chosen.forEach((entry, i) => {
    const { x, cursors, off, plane } = view.viewOf(entry);
    if (x) out.push(`x${i + 1}=${both(x)}`);
    if (cursors) out.push(`ab${i + 1}=${both(cursors)}`);
    if (plane) out.push(`xy${i + 1}=${both(plane)}`);
    // A long list of hidden traces would make an address that no chat keeps whole.
    if (off?.size && off.size < 40) out.push(`off${i + 1}=${[...off].join('_')}`);
  });
  return out.join('&');
}

/** What an address asks for: { top, figures }. Their views are filled in. */
export function read(text, design, view) {
  const asked = new Map(text.split('&').map((part) => {
    const at = part.indexOf('=');
    return [part.slice(0, at), part.slice(at + 1)];
  }));
  const plain = (word) => {
    try {
      return decodeURIComponent(word);
    } catch {
      return word;
    }
  };
  const numbers = (key, count) => {
    const list = (asked.get(key) ?? '').split('_').map(Number);
    return list.length === count && list.every(Number.isFinite) ? list : null;
  };
  const sheet = plain(asked.get('sheet') ?? '');
  const other = plain(asked.get('text') ?? '');
  const top = design.tops.find((each) => !each.missing && each.address === (each.is === 'sheet' ? sheet : other));
  const figures = (asked.get('graphs') ?? '')
    .split(',')
    .map((word) => design.figures.find((entry) => entry.address === plain(word)))
    .filter(Boolean);
  figures.forEach((entry, i) => {
    const mine = view.viewOf(entry);
    mine.x = numbers(`x${i + 1}`, 2);
    mine.cursors = numbers(`ab${i + 1}`, 2);
    mine.plane = numbers(`xy${i + 1}`, 4);
    const off = asked.get(`off${i + 1}`);
    if (off) mine.off = new Set(off.split('_'));
  });
  return { top, figures };
}

// The right half of the title bar: versions, Share, Download, Open in RSpice.

import { copy, h, icon, panel } from './dom.js';
import { deliver, downloads } from './downloads.js';

const day = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC' });

/** `state()` gives what is on screen, for the address. */
export function fillBar(header, { facts, design, store, state }) {
  const { slug, version, versions, preview } = facts;
  const newest = versions.find((each) => !each.removed)?.number ?? version;
  const old = version !== newest;
  const page = `/${slug}`;
  header.append(
    panel(h('button.ver', null, `Version ${version}`, icon('down')), versionMenu(page, version, versions, newest)),
    ...(old ? [h('p.old', null, icon('warning'), h('span', null, `Replaced by version ${newest}`), h('a', { href: page }, 'Open it'))] : []),
    // RSpice says so itself around a preview that it shows in a frame.
    ...(preview && window.top === window ? [h('p.old', null, h('span', null, 'Preview. Only you can see this page.'))] : []),
    h('div.acts', null, share({ page, version, old, state }), download(design, store), open(slug, version, design)),
  );
  // Nobody can follow a link to a preview.
  if (preview) header.querySelectorAll('.share, .opened').forEach((menu) => (menu.previousElementSibling.disabled = true));
}

function versionMenu(page, version, versions, newest) {
  const row = ({ number, published, changes, removed }) => {
    const words = [h('span', null, `Version ${number}`), h('i', null, day.format(published * 1000)), h('i', { dir: 'auto', title: changes }, removed ? 'Removed' : changes)];
    if (removed) return h('div.removed', null, words);
    return h('a', { class: number === version ? 'on' : null, 'aria-current': number === version ? 'true' : null, href: number === newest ? page : `${page}/v${number}` }, words);
  };
  return h('div.pop.vers', null, versions.map(row));
}

function share({ page, version, old, state }) {
  const link = h('input.fld', { id: 'link', readonly: true });
  const frame = h('input.fld', { id: 'frame', readonly: true });
  const now = h('input', { type: 'checkbox' });
  const pin = h('input', { type: 'checkbox' });
  const fill = () => {
    // An older version stays what it is, so its link names it.
    const address = `${location.origin}${page}${old || pin.checked ? `/v${version}` : ''}`;
    const shown = now.checked && state() ? `#${state()}` : '';
    link.value = address + shown;
    frame.value = `<iframe src="${`${address}?embed${shown}`.replaceAll('&', '&amp;')}" width="800" height="560"></iframe>`;
  };
  now.addEventListener('change', fill);
  pin.addEventListener('change', fill);
  const copies = (field) => {
    const button = h('button.btn', { onclick: () => copy(button, field.value, field) }, 'Copy');
    return button;
  };
  return panel(
    h('button.btn', { 'aria-label': 'Share' }, icon('share'), h('span', null, 'Share')),
    h('div.pop.share', null,
      h('label', { for: 'link' }, 'Link'), link, copies(link),
      h('label.ck', null, now, 'Open it with what is on screen now'),
      !old && h('label.ck', null, pin, `Always open version ${version}, also after an update`),
      h('label', { for: 'frame' }, 'Embed'), frame, copies(frame)),
    fill,
  );
}

/** What the circuit needs and the author left out. */
const missing = ({ missing: names }) =>
  names.length > 0 && h('p.need', { dir: 'auto' }, icon('warning'), names.length > 3
    ? `Needs ${names.length} files that are not included`
    : `Needs ${names.join(', ')}, which ${names.length > 1 ? 'are' : 'is'} not included`);

function download(design, store) {
  const rows = downloads(design, store);
  const menu = h('div.pop.menu', null, rows.flatMap(({ label, about, files, archive, last }) => {
    const say = h('i', null, about);
    const row = h('button', {
      onclick: async () => {
        row.disabled = true;
        say.textContent = 'Preparing…';
        try {
          await deliver(files, archive);
          say.textContent = about;
        } catch (error) {
          console.error(error);
          say.textContent = 'It could not be loaded';
        }
        row.disabled = false;
      },
    }, label, say);
    return [last && rows.length > 3 && h('hr'), row];
  }), missing(design));
  return panel(h('button.btn', { 'aria-label': 'Download', disabled: !rows.length }, icon('download'), h('span', null, 'Download')), menu);
}

function open(slug, version, design) {
  const what = design.texts.some((text) => text.name === 'Netlist' && text.file != null) ? 'netlist' : 'source files';
  return panel(
    h('button.btn.main', { onclick: () => (location.href = `rspice://share/${slug}/v${version}`) }, icon('open'), h('span', null, 'Open in RSpice')),
    h('div.pop.opened', null,
      h('p', null, 'RSpice should open now.'),
      missing(design),
      h('p.dim', null, 'Nothing happened? ', h('a', { href: 'https://rspice.app/download' }, 'Get RSpice'), design.texts.some((text) => text.file != null) ? `, or download the ${what}.` : '.')),
  );
}

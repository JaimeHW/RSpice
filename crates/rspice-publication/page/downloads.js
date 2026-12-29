// The files a visitor can take, made here from what the page already has.

import { curvesCsv, smallCsv, tableCsv, vcd } from './data.js';
import { save } from './dom.js';
import { svgText } from './drawing.js';
import { counted, fileSize } from './format.js';
import { zip } from './zip.js';

/** A name that every file system takes. */
const plain = (text) => text.replace(/[\\/:*?"<>|\p{Cc}]+/gu, ' ').replace(/\s+/g, ' ').replace(/^[. ]+|[. ]+$/g, '').slice(0, 120) || 'file';

/** Numbers the names that are there twice. */
function apart(files) {
  const used = new Set();
  return files.map((file) => {
    const dot = file.name.lastIndexOf('.');
    let { name } = file;
    for (let n = 2; used.has(name.toLowerCase()); n++) name = `${file.name.slice(0, dot)} ${n}${file.name.slice(dot)}`;
    used.add(name.toLowerCase());
    return { ...file, name };
  });
}

const curves = (content) => (content.strips ?? []).some((strip) => strip.traces?.length) || !!content.curves?.length;

/** The numbers of one graph or table as files. */
export function figureFiles({ title, set, figure }, store) {
  const { content } = figure;
  const name = plain(title === set.name ? title : `${set.name}, ${title}`);
  if (content.is === 'circuit') return [];
  if (content.is === 'table') return [{ name: `${name}.csv`, make: () => tableCsv(content, store) }];
  if (content.is === 'roots') return [{ name: `${name}.csv`, make: async () => smallCsv(content) }];
  const out = [];
  const lanes = (content.strips ?? []).flatMap((strip) => strip.lanes ?? []);
  if (lanes.length) {
    out.push({
      name: `${name}.vcd`,
      make: async () => vcd(await Promise.all(lanes.map(async (lane) => ({ ...lane, events: await store.json(lane.events) }))), title),
    });
  }
  if (curves(content)) out.push({ name: `${name}.csv`, make: () => curvesCsv(content, store) });
  if (content.boxes?.length || (content.strips ?? []).some((strip) => strip.bars)) {
    out.push({ name: `${name}${curves(content) ? ', bars' : ''}.csv`, make: async () => smallCsv(content) });
  }
  return out;
}

const NETLIST = 'Netlist';

/** The rows of the Download menu: { label, about, files, archive }. */
export function downloads(design, store) {
  const { page, sheets, texts, figures } = design;
  const base = plain(page.title);
  const rows = [];
  const add = (label, about, files, archive) => files.length && rows.push({ label, about, files: apart(files), archive });

  const project = page.project == null ? [] : [{ name: `${base}.rspiceproj`, size: store.size(page.project), make: () => store.blob(page.project) }];
  add('RSpice project', project.length ? fileSize(project[0].size) : '', project);

  const files = texts.filter((text) => text.file != null).map((text) => ({
    name: text.name === NETLIST ? `${base}.cir` : plain(text.name),
    size: store.size(text.file),
    netlist: text.name === NETLIST,
    make: () => store.blob(text.file),
  }));
  const about = (list, kind) => `${list.length > 1 ? `.zip, ${counted(list.length, 'file')}` : kind}, ${fileSize(list.reduce((sum, file) => sum + file.size, 0))}`;
  const netlists = files.filter((file) => file.netlist);
  const sources = files.filter((file) => !file.netlist);
  add(NETLIST, about(netlists, '.cir'), netlists, `${base}, netlists.zip`);
  add(sources.length > 1 ? 'Source files' : 'Source file', about(sources, sources[0]?.name.match(/\.\w+$/)?.[0] ?? 'text'), sources, `${base}, source files.zip`);

  const drawings = sheets.map((sheet) => ({
    name: `${sheets.length > 1 ? `${base}, ${plain(sheet.name)}` : base}.svg`,
    make: async () => new Blob([svgText(await store.json(sheet.drawing), sheet.name)], { type: 'image/svg+xml' }),
  }));
  add('Schematic', drawings.length > 1 ? `.svg, ${counted(drawings.length, 'sheet')}` : '.svg', drawings, `${base}, schematic.zip`);

  const waves = figures.flatMap((entry) => figureFiles(entry, store));
  const kinds = [...new Set(waves.map((file) => file.name.slice(file.name.lastIndexOf('.'))))].sort().join(' and ');
  add('Waveform data', waves.length > 1 ? `${kinds}, ${counted(waves.length, 'file')}` : kinds, waves, `${base}, waveform data.zip`);

  if (rows.length > 1) {
    const inside = (folder, list) => list.map((file) => ({ ...file, name: folder + file.name }));
    add('Everything', '.zip', [...project, ...files, ...inside(drawings.length > 1 ? 'Schematic/' : '', drawings), ...inside('Waveform data/', apart(waves))], `${base}.zip`);
    rows.at(-1).last = true;
  }
  return rows;
}

/** Makes one file, or an archive of several, and gives it to the visitor. */
export async function deliver(files, archive) {
  if (files.length === 1) save(await files[0].make(), files[0].name);
  else save(await zip(files), archive);
}

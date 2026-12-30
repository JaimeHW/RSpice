// Starts the page: reads the description, builds what is around the graphs, and
// shows what the address asks for.

import { read, write } from './address.js';
import { fillBar } from './bar.js';
import { Design } from './design.js';
import { $, closePanel, h, icon, name } from './dom.js';
import { usePaper } from './ink.js';
import { List } from './list.js';
import { reportWindow } from './report.js';
import { scrollBar } from './scroll.js';
import { Store } from './store.js';
import { View } from './view.js';

const facts = JSON.parse($('#facts').textContent);
const base = `${facts.preview?.root ?? ''}/${facts.slug}/v${facts.version}`;
const app = $('.app');
const main = $('main');

async function start() {
  let page;
  try {
    const response = await fetch(`${base}/page.json`);
    if (!response.ok) throw new Error(response.status);
    page = await response.json();
  } catch (error) {
    console.error(error);
    // The text of the page is here already, so it stays.
    app.classList.add('failed');
    const problem = h('p.problem', { role: 'alert' }, icon('warning'), 'The graphs could not be loaded.', h('button', {
      onclick: () => {
        problem.remove();
        app.classList.remove('failed');
        start();
      },
    }, 'Try again'));
    main.prepend(problem);
    return;
  }

  const design = new Design(page);
  const store = new Store(base, page.store);
  const { embed } = facts;
  const state = () => write(view);
  let timer;
  const changed = () => {
    list?.show(view.top, view.chosen);
    clearTimeout(timer);
    // The address follows once the reader rests. Browsers refuse a stream of changes.
    timer = setTimeout(() => history.replaceState(null, '', `${location.pathname}${location.search}#${state()}`), 250);
  };
  const view = new View(main, design, store, { embed, changed });
  let list;
  if (embed) {
    app.append(foot(page));
  } else {
    list = new List(design, {
      report: () => reportWindow(facts),
      preview: facts.preview,
      choose(entry, how) {
        if (entry.is) return view.showTop(entry, true);
        const { chosen } = view;
        if (how === 'show') return view.showFigures([entry], true);
        const others = chosen.filter((other) => other !== entry);
        view.showFigures(how === 'toggle' && others.length && chosen.includes(entry) ? others : [...chosen, entry], true);
      },
    });
    app.append(list.element);
    fillBar($('header'), { facts, design, store, state });
  }

  const show = () => {
    const asked = read(location.hash.slice(1), design, view);
    const { sheet = 0, figure } = page.opens ?? {};
    const first = figure ? design.figureOf(`${figure.result}/${figure.figure}`) : design.figures[0];
    view.showTop(asked.top ?? design.topOf(sheet) ?? design.tops.find((top) => !top.missing) ?? null);
    view.showFigures(asked.figures.length ? asked.figures : first ? [first] : []);
  };
  show();
  view.ready = true;
  list?.show(view.top, view.chosen);
  addEventListener('hashchange', () => {
    // A graph that is on screen keeps its zoom, and this link may ask for another.
    view.showFigures([]);
    show();
  });

  addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && !closePanel(true)) view.enlarge(null);
  });
  // Paper is white, so everything is drawn again in darker colours.
  const paper = (on) => {
    usePaper(on);
    document.documentElement.classList.toggle('print', on);
    view.paper(on);
  };
  addEventListener('beforeprint', () => paper(true));
  addEventListener('afterprint', () => paper(false));
}

/** Under a page in a frame: whose it is, and the way to it. */
const foot = ({ title, author }) =>
  h('footer.foot', null,
    h('img', { src: $('.brand img').src, alt: 'RSpice', width: 18, height: 18 }),
    h('b', { dir: 'auto' }, title),
    h('i', null, name(author)),
    h('a', { href: location.pathname, target: '_blank', rel: 'noopener' }, 'Open the page'));

scrollBar();
start();

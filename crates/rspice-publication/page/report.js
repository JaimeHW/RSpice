// The window that tells RSpice about a page.

import { h } from './dom.js';

const REASONS = [
  ['copy', 'It copies my work without permission'],
  ['law', 'It breaks the law'],
  ['spam', 'It tries to trick people or is spam'],
  ['other', 'Something else'],
];

export function reportWindow({ slug, version }) {
  // The server takes 8 KB, and a character can be three bytes of it.
  const text = h('textarea.fld', { rows: 3, maxlength: 2700 });
  const email = h('input.fld', { type: 'email', autocomplete: 'email' });
  const reasons = REASONS.map(([reason, words], i) => h('label', null, h('input', { type: 'radio', name: 'reason', value: reason, checked: !i }), words));
  const say = h('p.say', { role: 'status' });
  const send = h('button.btn.main', null, 'Send report');
  const cancel = h('button.btn', { type: 'button', onclick: () => dialog.close() }, 'Cancel');
  const form = h('form', {
    onsubmit: async (event) => {
      event.preventDefault();
      send.disabled = true;
      say.textContent = '';
      try {
        const response = await fetch(`/${slug}/report`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ reason: new FormData(form).get('reason'), text: text.value.trim(), email: email.value.trim(), version }),
        });
        if (response.status === 429) {
          say.textContent = 'You have sent several reports. Try again in an hour.';
          send.disabled = false;
          return;
        }
        if (!response.ok) throw new Error(response.status);
        form.replaceChildren(h('h2', null, 'Thank you'), h('p', null, 'We have your report.'), h('div', null, h('button.btn', { type: 'button', onclick: () => dialog.close() }, 'Close')));
      } catch {
        say.textContent = 'The report could not be sent. Check your connection and try again.';
        send.disabled = false;
      }
    },
  },
    h('h2', null, 'Report this page'),
    h('p', null, 'We read every report. The author is not told who sent it.'),
    reasons,
    h('label.big', null, 'What is wrong?', text),
    h('label.big', null, 'Your email, if you want an answer', email),
    say,
    h('div', null, cancel, send));
  const dialog = h('dialog.rep', { 'aria-label': 'Report this page', onclose: () => dialog.remove() }, form);
  document.body.append(dialog);
  dialog.showModal();
}

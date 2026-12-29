// The colours of netlists and source files, and the places in them worth a jump.

const NUMBER = String.raw`\d*\.?\d+(?:e[+-]?\d+)?[a-zµ]*`;
const SPICE = new RegExp(String.raw`(?<=^|[\s(={*/+,-])(?<number>${NUMBER})(?=[\s)}/*,+-]|$)`, 'gi');
const VERILOG = new RegExp(
  [
    String.raw`(?<comment>\/\/.*$)`,
    String.raw`(?<text>"(?:[^"\\]|\\.)*")`,
    String.raw`(?<special>[\`$]\w+)`,
    String.raw`(?<number>\b\d*'s?[bodh][\w?]+|\b${NUMBER}\b)`,
    String.raw`(?<word>\b(?:module|endmodule|macromodule|primitive|endprimitive|input|output|inout|reg|wire|logic|wreal|real|integer|genvar|parameter|localparam|aliasparam|assign|always|initial|analog|begin|end|if|else|for|while|repeat|case|casex|casez|endcase|default|posedge|negedge|or|and|not|function|endfunction|task|endtask|generate|endgenerate|branch|ground|electrical|discipline|enddiscipline|nature|endnature|from|exclude|inf|signed|specify|endspecify)\b)`,
  ].join('|'),
  'g',
);
const CLASS = { comment: 'c', text: 'm', special: 'd', number: 'm', word: 'k' };

/** Cuts a line into plain and coloured pieces: [text] or [text, class]. */
export function pieces(line, language) {
  if (language === 'plain') return [[line]];
  if (language === 'touchstone') return [/^\s*[!#[]/.test(line) ? [line, 'c'] : [line]];
  if (language !== 'spice') return matched(line, VERILOG);
  if (/^\s*[*]/.test(line)) return [[line, 'c']];
  const note = line.search(/(?:^|\s)[;$](?:\s|$)|;/);
  const code = note < 0 ? line : line.slice(0, note);
  const [first] = /^\s*\S*/.exec(code);
  const out = [];
  if (first) out.push([first, first.trimStart()[0] === '.' ? 'd' : first.trimStart()[0] === '+' ? undefined : 'k']);
  out.push(...matched(code.slice(first.length), SPICE));
  if (note >= 0) out.push([line.slice(note), 'c']);
  return out;
}

function matched(text, pattern) {
  const out = [];
  let end = 0;
  for (const match of text.matchAll(pattern)) {
    if (match.index > end) out.push([text.slice(end, match.index)]);
    const kind = Object.keys(match.groups).find((group) => match.groups[group] !== undefined);
    out.push([match[0], CLASS[kind]]);
    end = match.index + match[0].length;
  }
  if (end < text.length) out.push([text.slice(end)]);
  return out;
}

/** The subcircuits and modules of a file: [name, line]. */
export function places(lines) {
  return lines.flatMap((line, i) => {
    const found = /^\s*(?:\.subckt|(?:macro)?module)\s+([^\s(#;]+)/i.exec(line);
    return found ? [[found[1], i]] : [];
  });
}

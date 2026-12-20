// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

// Tokenizes Logos with the grammar of editors/vscode, as VS Code does, and names each token's
// color group from that extension's own color rules. With no arguments it checks the lines in
// `cases`; with file paths it prints every line of each file with each token's group.

import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import textmate from 'vscode-textmate';
import oniguruma from 'vscode-oniguruma';

const require = createRequire(import.meta.url);
const extension = new URL('../vscode/', import.meta.url);

await oniguruma.loadWASM(await readFile(require.resolve('vscode-oniguruma/release/onig.wasm')));
const registry = new textmate.Registry({
  onigLib: Promise.resolve({
    createOnigScanner: (patterns) => new oniguruma.OnigScanner(patterns),
    createOnigString: (text) => new oniguruma.OnigString(text),
  }),
  loadGrammar: async (scopeName) => {
    if (scopeName !== 'source.logos') return null;
    const path = new URL('syntaxes/logos.tmLanguage.json', extension);
    return textmate.parseRawGrammar(await readFile(path, 'utf8'), path.pathname);
  },
});
const grammar = await registry.loadGrammar('source.logos');

const manifest = JSON.parse(await readFile(new URL('package.json', extension), 'utf8'));
const rules = manifest.contributes.configurationDefaults[
  'editor.tokenColorCustomizations'
]['[*Dark*]'].textMateRules.map((rule) => ({
  group: rule.name.replace(/^Logos: /, ''),
  selectors: [rule.scope].flat(),
}));

// The innermost scope a rule names decides, as a theme picks the rule for the deepest scope.
function groupOf(scopes) {
  for (const scope of [...scopes].reverse()) {
    for (const { group, selectors } of rules) {
      if (selectors.some((s) => scope === s || scope.startsWith(`${s}.`))) return group;
    }
  }
  return 'none';
}

function tokenize(source) {
  let stack = textmate.INITIAL;
  return source.split('\n').map((line) => {
    const { tokens, ruleStack } = grammar.tokenizeLine(line, stack);
    stack = ruleStack;
    return tokens
      .map((t) => ({ text: line.slice(t.startIndex, t.endIndex).trim(), group: groupOf(t.scopes) }))
      .filter((t) => t.text !== '');
  });
}

const show = (tokens) => tokens.map((t) => `${t.text}⟨${t.group}⟩`).join(' ');

const C = 'comment', K = 'control flow', B = 'bracket', O = 'operator', T = 'type', A = 'edge attribute';
const L = 'literal', S = 'string', N = 'new word', R = 'read again';
const cases = [
  ['x := mut i32 5,', [['x', N], [':=', O], ['mut', A], ['i32', T], ['5', L], [',', B]]],
  ['print «{x.type} ok»,', [
    ['print', R], ['«', S], ['{', B], ['x', R], ['.', B], ['type', R], ['}', B], ['ok', S],
    ['»', S], [',', B],
  ]],
  ['f := fn (a := i32) -> i32 ( a + 1 )', [
    ['f', N], [':=', O], ['fn', K], ['(', B], ['a', N], [':=', O], ['i32', T],
    [')', B], ['->', B], ['i32', T], ['(', B], ['a', R], ['+', O], ['1', L], [')', B],
  ]],
  ['# comment', [['# comment', C]]],
  ['v.x', [['v', R], ['.', B], ['x', R]]],
  ['for i in 0..n ( if not i and b ( i ) ), for 0..n ( b )', [
    ['for', K], ['i', N], ['in', O], ['0', L], ['..', B], ['n', R], ['(', B], ['if', K],
    ['not', O], ['i', R], ['and', O], ['b', R], ['(', B], ['i', R], [')', B], [')', B],
    [',', B], ['for', K], ['0', L], ['..', B], ['n', R], ['(', B], ['b', R], [')', B],
  ]],
  ['print «{1 # note}», print «after»\ny := 2', [
    ['print', R], ['«', S], ['{', B], ['1', L], ['#', C], ['note', C], ['}', B], ['»', S], [',', B],
    ['print', R], ['«', S], ['after', S], ['»', S], ['y', N], [':=', O], ['2', L],
  ]],
  ['^ := type ( parse_rank = *.parse_rank + 1 ),', [
    ['^', N], [':=', O], ['type', K], ['(', B], ['parse_rank', R], ['=', O], ['*', O],
    ['.', B], ['parse_rank', R], ['+', O], ['1', L], [')', B], [',', B],
  ]],
  ['error.not_whole := «a power is \\{not\\} «whole {x}»»', [
    ['error', O], ['.', B], ['not_whole', N], [':=', O], ['«', S], ['a power is', S],
    ['\\{', S], ['not', S], ['\\}', S], ['«', S], ['whole {x}', S], ['»', S], ['»', S],
  ]],
  ['p := (alloc n of mut v.t ?).value, free p, move q, import file «a.logos»', [
    ['p', N], [':=', O], ['(', B], ['alloc', R], ['n', R], ['of', R], ['mut', A], ['v', R],
    ['.', B], ['t', R], ['?', L], [')', B], ['.', B], ['value', R], [',', B], ['free', K],
    ['p', R], [',', B], ['move', K], ['q', R], [',', B], ['import', K], ['file', T],
    ['«', S], ['a.logos', S], ['»', S],
  ]],
  ['x := -1.5 # «a comment\nover two lines» y', [
    ['x', N], [':=', O], ['-', O], ['1.5', L], ['# «', C], ['a comment', C],
    ['over two lines', C], ['»', C], ['y', R],
  ]],
  ['( := type (\n) := type', [
    ['(', N], [':=', O], ['type', K], ['(', B], [')', N], [':=', O], ['type', T],
  ]],
  ['print «a \\{ b», k := ) 4', [
    ['print', R], ['«', S], ['a', S], ['\\{', S], ['b', S], ['»', S], [',', B], ['k', N],
    [':=', O], [')', B], ['4', L],
  ]],
  ['print «{f({1 # x})}» y\nz := 1', [
    ['print', R], ['«', S], ['{', B], ['f', R], ['(', B], ['{', B], ['1', L], ['#', C],
    ['x', C], ['}', B], [')', B], ['}', B], ['»', S], ['y', R], ['z', N], [':=', O], ['1', L],
  ]],
  ['print «{1 # a {2} c}», print «{1 # a «b } c» d}»', [
    ['print', R], ['«', S], ['{', B], ['1', L], ['#', C], ['a', C], ['{', C], ['2', C], ['}', C],
    ['c', C], ['}', B], ['»', S], [',', B], ['print', R], ['«', S], ['{', B], ['1', L], ['#', C],
    ['a', C], ['«', C], ['b } c', C], ['»', C], ['d', C], ['}', B], ['»', S],
  ]],
  ['n := 1e3 + 0x1f + 2.5', [
    ['n', N], [':=', O], ['1e3', R], ['+', O], ['0x1f', R], ['+', O], ['2.5', L],
  ]],
  ['r := half(300) catch (e) ( 0 ), v := vec i32 ?, g := relation', [
    ['r', N], [':=', O], ['half', R], ['(', B], ['300', L], [')', B], ['catch', K], ['(', B],
    ['e', R], [')', B], ['(', B], ['0', L], [')', B], [',', B], ['v', N], [':=', O], ['vec', T],
    ['i32', T], ['?', L], [',', B], ['g', N], [':=', O], ['relation', T],
  ]],
  ['f := fn () -> error ( x.error )', [
    ['f', N], [':=', O], ['fn', K], ['(', B], [')', B], ['->', B], ['error', O], ['(', B],
    ['x', R], ['.', B], ['error', R], [')', B],
  ]],
  ['g := fn (t := type) -> type ( type t ), u := type union ( a := i32 )', [
    ['g', N], [':=', O], ['fn', K], ['(', B], ['t', N], [':=', O], ['type', T], [')', B],
    ['->', B], ['type', T], ['(', B], ['type', K], ['t', R], [')', B], [',', B], ['u', N],
    [':=', O], ['type', K], ['union', K], ['(', B], ['a', N], [':=', O], ['i32', T], [')', B],
  ]],
  ['if t != type and type is number, hashmap type -> type @t', [
    ['if', K], ['t', R], ['!=', O], ['type', T], ['and', O], ['type', T], ['is', O],
    ['number', T], [',', B], ['hashmap', T], ['type', T], ['->', B], ['type', K], ['@', O],
    ['t', R],
  ]],
  ['(a, b ) := 1, x[0 ] := 5, f( ) := 4, [ := type', [
    ['(', B], ['a', R], [',', B], ['b', R], [')', B], [':=', O], ['1', L], [',', B], ['x', R],
    ['[', B], ['0', L], [']', B], [':=', O], ['5', L], [',', B], ['f', R], ['(', B], [')', B],
    [':=', O], ['4', L], [',', B], ['[', N], [':=', O], ['type', T],
  ]],
  ['if f:type != f.lhs.:name ( (p + i)@.free() )', [
    ['if', K], ['f', R], [':', B], ['type', R], ['!=', O], ['f', R], ['.', B], ['lhs', R],
    ['.:', B], ['name', R], ['(', B], ['(', B], ['p', R], ['+', O], ['i', R], [')', B], ['@', O],
    ['.', B], ['free', R], ['(', B], [')', B], [')', B],
  ]],
  ['x::dyad.:type', [
    ['x', R], ['::', B], ['dyad', R], ['.:', B], ['type', R],
  ]],
  ['a <-> b, x:=-y', [
    ['a', R], ['<->', O], ['b', R], [',', B], ['x', N], [':=-', O], ['y', R],
  ]],
];

const files = process.argv.slice(2);
if (files.length === 0) {
  let failed = 0;
  for (const [source, expected] of cases) {
    const got = tokenize(source).flat();
    const want = expected.map(([text, group]) => ({ text, group }));
    if (show(got) !== show(want)) {
      failed += 1;
      console.log(`FAIL ${JSON.stringify(source)}\n  got  ${show(got)}\n  want ${show(want)}`);
    }
  }
  console.log(`check: ${cases.length - failed} of ${cases.length} lines get their groups`);
  process.exit(failed === 0 ? 0 : 1);
}

for (const file of files) {
  const lines = tokenize(await readFile(file, 'utf8'));
  lines.forEach((tokens, i) => console.log(`${file}:${i + 1}: ${show(tokens)}`));
}

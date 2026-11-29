# Logos for VS Code

Colors `.logos` files by the groups below. The extension sets the colors itself, so they are the same whatever color theme is on.

## Install

1. In VS Code or VSCodium, open the Command Palette (Ctrl+Shift+P) and run **Developer: Install Extension from Location...**.
2. Choose this folder, `editors/vscode`, in the main checkout, not in a worktree.
3. Run **Developer: Reload Window**.

The command stores the folder's path and uses the extension where it stands, not copied. So an edit here shows after a reload, and the extension is gone when the folder is.

Linking this folder into `~/.vscode/extensions/` (VSCodium: `~/.vscode-oss/extensions/`) is not enough once that folder holds an `extensions.json`: VSCodium 1.143 then knows only the extensions that file lists (`codium --list-extensions` leaves a linked folder out), and the command above is what adds one to it.

## The groups

| Group | Color | What gets it |
|---|---|---|
| comment | gray `#7F848E` | `# …` to the line's end, and `# «…»` to its closing `»` |
| control flow | purple `#C678DD` | `if else for while return break defer try abort move free import`, the brackets `( ) [ ] { }`, `,`, `«` `»`, and the `{` `}` that open code in a quote |
| operator | yellow `#E5C07B` | every run of symbols (`= := + - * / % ^ == != < > <= >= : . .. -> ⊆ @ & !`, and any other a program writes), and `and or xor implies not is in holds` |
| type | teal `#4EC9B0` | the seed's types, `i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 void bool string type dyad scope fn union direction language rational_number unknown_name binding square_brackets parsing_tape hashmap regex file`, and those `identities/*.logos` declares, `array number pointer proof hop hops type_mint arithmetic` |
| edge attribute | coral `#FF7B72` | `pub mut static lossy own offset` |
| literal | green `#98C379` | numbers, the text inside `«…»`, `true false left right ?` |
| new word | white `#FFFFFF` | the name left of `:=` (a parameter in `fn (…)` too), and the name a `for` declares, the `i` of `for i in 0..n` |
| read again | blue `#61AFEF` | every other name, a member after `.` or `:`, and `alloc of print lex immediate` |

Inside `«…»`, a `{…}` is code again and gets the same groups; a `#` comment in it ends at its `}`.

Bracket pair colorization is off for Logos (`colorizedBracketPairs` in `language-configuration.json`), since it would paint the brackets by depth over the purple.

```logos
f := fn (a := mut i32 ?) -> i32 ( a + 1 ),   # f and a white, fn and i32 teal, mut coral
print «{f(2).type} ok»                       # print blue, the quote marks and braces purple, ok green
```

## Change a color

Each group is one rule in `package.json`, under `contributes.configurationDefaults`, named `Logos: <group>`. Change its `foreground` and reload.

To change a color for yourself only, copy the whole `textMateRules` list into `editor.tokenColorCustomizations` in your `settings.json` and change it there. Copy all of it: VS Code merges an object setting with its default but replaces an array, so your list replaces the extension's whole list.

**Developer: Inspect Editor Tokens and Scopes** shows the scope of the word under the cursor.

## How the colors are set

`contributes.configurationDefaults` gives the setting `editor.tokenColorCustomizations` a default value. The page is https://code.visualstudio.com/api/references/contribution-points#contributes.configurationDefaults ("Contribute default values for other registered configurations"), read when VS Code 1.148 was current; the page names no version. VSCodium 1.143.17232's own code accepts such a default for this setting, since the setting has no scope that refuses one. Every scope the grammar gives ends in `.logos`, so other languages keep their theme's colors.

A color theme of its own would also work, but it recolors everything else as well, and only while it is the theme picked.

## Weak point

The grammar reads spelling, not the program. A type a program declares, `pt := type ( … )`, looks like any other name where it is read again, and a word the seed declares keeps its group even where a program uses it as a plain name. The exact coloring reads the Logic Graph, as the parser does; ›The Logic Graph contains everything, the compiler and itself included‹ puts highlighting under its "Later, the IDE" line.

## Check the grammar

`editors/vscode-test` tokenizes with `vscode-textmate` and `vscode-oniguruma`, the libraries VS Code itself uses, and names each token's group from the rules in `package.json`.

```sh
cd editors/vscode-test
npm ci --ignore-scripts
node check.mjs                                # the lines in check.mjs's `cases`
node check.mjs ../../identities/power.logos   # every line of a file, each token with its group
```

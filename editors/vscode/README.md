# Logos for VS Code

Colors `.logos` files by the groups below. The extension sets the colors itself, so they are the same whatever color theme is on, and no theme makes a word bold or italic.

## Install

1. In VS Code or VSCodium, open the Command Palette (Ctrl+Shift+P) and run **Developer: Install Extension from Location...**.
2. Choose this folder, `editors/vscode`, in the main checkout, not in a worktree.
3. Add this line to your `settings.json` (**Preferences: Open User Settings (JSON)**):
   ```json
   "[logos]": { "editor.bracketPairColorization.enabled": false },
   ```
4. Run **Developer: Reload Window**.

The command stores the folder's path and uses the extension where it stands, not copied. So an edit here shows after a reload, and the extension is gone when the folder is.

Linking this folder into `~/.vscode/extensions/` (VSCodium: `~/.vscode-oss/extensions/`) is not enough once that folder holds an `extensions.json`: VSCodium 1.143 then knows only the extensions that file lists (`codium --list-extensions` leaves a linked folder out), and the command above is what adds one to it.

## The groups

| Group | Color | What gets it |
|---|---|---|
| comment | gray `#7F848E` | `# …` to the line's end, and `# «…»` to its closing `»` |
| control flow | lavender `#ca99ff` | `if else for while return break defer try catch abort move free import`, and `,` |
| bracket | pale lavender `#dfcdff` | `( ) [ ] { }`, the `{` `}` that open code in a quote included |
| operator | red `#d16e6e` | every run of symbols (`= := + - * / % ^ == != < > <= >= : . .. -> ⊆ @ & !`, and any other a program writes), and `and or xor implies not is in holds` |
| type | blue `#7189db` | the seed's types, `i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 void bool string type dyad scope fn union direction language rational_number unknown_name binding square_brackets parsing_tape hashmap regex file relation`, and those `identities/*.logos` declares, `array number pointer proof hop hops type_mint arithmetic vec error` |
| edge attribute | salmon `#ff918b` | `pub mut static lossy own offset` |
| string | green `#88be52` | a text `«…»`, its `«` `»` and its escapes `\« \» \{ \} \\` included |
| literal | light blue `#88d1e1` | numbers such as `12` and `2.5`, and `true false left right ?` |
| new word | off-white `#f6f5e6` | the name left of `:=` (a parameter in `fn (…)` too), a bracket left of `:=` at the start of a line or after `,` (the `(` of `( := type (`), and the name a `for` declares, the `i` of `for i in 0..n` |
| read again | pale yellow `#e2e9a5` | every other name, a word that starts with a digit (`1e3`, `0x1f`: the seed reads them as names), a member after `.` or `:`, and `alloc of print lex macro` |

Inside `«…»`, a `{…}` is code again and gets the same groups. A `#` comment in it ends at the `}` that closes that code, so `{…}` and `«…»` inside the comment are part of it, as the seed reads them: in `print «{1 # a {2} c}»`, all of `# a {2} c` is gray.

```logos
f := fn (a := mut i32) -> i32 ( a + 1 ),   # f and a off-white, the brackets pale lavender, fn and i32 blue, mut salmon, 1 light blue
print «{f(2).type} ok»                     # print pale yellow, the quote marks and ok green, the braces pale lavender
```

## Brackets

Bracket pair colorization is off for Logos: `colorizedBracketPairs` is empty in `language-configuration.json`, so brackets keep their group's color instead of taking a color per depth. The setting of install step 3 turns off the rest of it, the red the editor draws on a bracket with no partner, such as the `)` of `k := ) 4`. The box around a bracket's partner and **Go to Bracket** keep working.

The extension gives that setting as its default too. VSCodium 1.143 never passes a default that arrives late to an editor it has already made, so on some starts the file shown when the window opens keeps its red until it is closed and opened again. Step 3 makes the setting hold from the start.

A bracket left of `:=` and an escape `\{` `\}` in a quote are no brackets to the editor (`unbalancedBracketScopes` in `package.json`), so they never need a partner.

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
node check.mjs ../../identities/*.logos       # every line of the files, each token with its group
```

// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::dyad;

/// A binding dyad for `identity`, leaked like the dyads below.
/// A name of the program frame holding the tape's handle, as the parser lays a
/// `parsing_tape` place out.
fn tape_name(store: &mut Store, core: &Core, tape: *mut ParsingTape) -> DyadPtr {
    let offset = store.arena_alloc(8);
    // SAFETY: the eight arena bytes were just taken.
    unsafe { std::ptr::write_unaligned(store.arena_at(offset) as *mut u64, tape as usize as u64) };
    let rec = Binding::alloc(
        store,
        core.binding_,
        Binding::new(std::ptr::null_mut(), core.root_scope, std::ptr::null_mut()),
    );
    // SAFETY: `rec` was just built into the store.
    unsafe { Binding::lay_out(rec, core.tape.parsing_tape, core.root_scope, offset) };
    rec
}

fn rec(identity: DyadPtr) -> DyadPtr {
    rec_in(identity, std::ptr::null_mut())
}

/// A leaked binding node: a null type word, then the record.
#[repr(C)]
struct Leaked(DyadPtr, Binding);

fn rec_in(identity: DyadPtr, scope: DyadPtr) -> DyadPtr {
    let rec = Binding::new(identity, scope, std::ptr::null_mut());
    Box::into_raw(Box::new(Leaked(std::ptr::null_mut(), rec))) as DyadPtr
}

/// The fields behind a binding dyad.
fn f(binding: DyadPtr) -> Binding {
    // SAFETY: only `rec`-built dyads reach the trie in these tests.
    unsafe { Binding::read(binding) }
}

/// A distinct node per tag, the same one each time a test asks: a null type word and the tag,
/// leaked, since a binding's read looks at the node its `dyad` word points at.
fn dyad(tag: usize) -> DyadPtr {
    thread_local! {
        static NODES: std::cell::RefCell<std::collections::HashMap<usize, usize>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    NODES.with(|nodes| {
        *nodes
            .borrow_mut()
            .entry(tag)
            .or_insert_with(|| Box::into_raw(Box::new([0usize, tag])) as usize)
    }) as DyadPtr
}

/// A scope node of no type, minted in `store` and opened on `scopes` as a parse opens one.
fn open(scopes: &mut ScopeStack, store: &mut Store) -> DyadPtr {
    // SAFETY: these tests open only minted scopes and the root.
    unsafe { scopes.open_new(store, std::ptr::null_mut()) }
}

fn dyad_cells(tags: &[usize]) -> Vec<Cell> {
    tags.iter().map(|&t| unsafe { Cell::built(dyad(t)) }).collect()
}

#[test]
fn offset_indexing_is_cursor_relative() {
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11, 12, 13]));
    t.set_cursor(2);
    assert_eq!(t.at(0).unwrap().node(), dyad(12));
    assert_eq!(t.at(-1).unwrap().node(), dyad(11));
    assert_eq!(t.at(1).unwrap().node(), dyad(13));
    assert_eq!(t.at(-2).unwrap().node(), dyad(10));
    assert!(t.at(2).is_none());
    assert!(t.at(-3).is_none());
    assert_eq!(t.cursor(), 2);
}

#[test]
fn a_tape_goes_back_to_its_checkpoint() {
    let nodes = |t: &ParsingTape| t.iter().map(|(_, c)| c.node()).collect::<Vec<_>>();
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11, 12, 13]));
    t.set_cursor(1);
    t.checkpoint();
    t.reduce_here(dyad(20));
    t.at_mut(0).unwrap().constructed = false;
    t.insert(0, unsafe { Cell::built(dyad(21)) });
    t.push(unsafe { Cell::built(dyad(22)) });
    t.remove(0);
    assert_eq!(nodes(&t), [dyad(21), dyad(20), dyad(13)]);
    t.back_to_checkpoint();
    assert_eq!(nodes(&t), [dyad(10), dyad(11), dyad(12), dyad(13)]);
    assert!(t.iter().all(|(_, c)| c.constructed));
    assert_eq!((t.cursor(), t.len()), (1, 4));
    assert_eq!(t.last().unwrap().node(), dyad(13));
    // A write after the checkpoint is forgotten is kept.
    t.checkpoint();
    t.forget_checkpoint();
    t.remove(0);
    t.back_to_checkpoint();
    assert_eq!(nodes(&t), [dyad(10), dyad(12), dyad(13)]);
}

#[test]
fn a_tape_keeps_a_cells_answer_until_the_cell_is_written() {
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11]));
    let handles: Vec<usize> = t.iter().map(|(n, _)| n).collect();
    let asked = std::cell::Cell::new(0);
    let ask = |t: &mut ParsingTape, n| {
        t.may_give_type(n, |c| {
            asked.set(asked.get() + 1);
            c.node() == dyad(11)
        })
    };
    assert!(!ask(&mut t, handles[0]));
    assert!(ask(&mut t, handles[1]));
    assert!(ask(&mut t, handles[1]));
    assert_eq!(asked.get(), 2);
    t.set_cursor(1);
    t.at_mut(0).unwrap().set_node(dyad(12));
    assert!(!ask(&mut t, handles[1]));
    assert!(!ask(&mut t, handles[0]));
    assert_eq!(asked.get(), 3);
    assert_eq!(t.handle_after(None), Some(handles[0]));
    assert_eq!(t.handle_after(Some(handles[0])), Some(handles[1]));
    assert_eq!(t.handle_after(Some(handles[1])), None);
}

#[test]
fn insert_left_keeps_cursor_on_same_cell() {
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11, 12]));
    t.set_cursor(1);
    t.insert(0, unsafe { Cell::built(dyad(99)) });
    assert_eq!(t.at(0).unwrap().node(), dyad(11));
    assert_eq!(t.at(-1).unwrap().node(), dyad(99));
    assert_eq!(t.len(), 4);
    assert_eq!(t.cursor(), 2);
}

#[test]
fn insert_right_leaves_cursor() {
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11, 12]));
    t.set_cursor(1);
    t.insert(1, unsafe { Cell::built(dyad(99)) });
    assert_eq!(t.at(0).unwrap().node(), dyad(11));
    assert_eq!(t.at(1).unwrap().node(), dyad(99));
    assert_eq!(t.at(2).unwrap().node(), dyad(12));
}

#[test]
fn remove_left_keeps_cursor_on_same_cell() {
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11, 12]));
    t.set_cursor(2);
    let gone = t.remove(-1);
    assert_eq!(gone.unwrap().node(), dyad(11));
    assert_eq!(t.at(0).unwrap().node(), dyad(12));
    assert_eq!(t.at(-1).unwrap().node(), dyad(10));
    assert_eq!(t.len(), 2);
}

#[test]
fn removing_the_center_moves_it_to_the_next_cell_or_past_the_end() {
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11, 12]));
    t.set_cursor(1);
    t.remove(0);
    assert_eq!(t.at(0).unwrap().node(), dyad(12));
    t.remove(0);
    assert!(t.at(0).is_none(), "past the end");
    assert_eq!(t.at(-1).unwrap().node(), dyad(10), "the tail is still behind the center");
    assert_eq!(t.cursor(), t.len());
    t.insert(1, unsafe { Cell::built(dyad(7)) });
    assert_eq!(t.last().unwrap().node(), dyad(7));
    assert_eq!(t.len(), 2);
}

#[test]
fn unconstructed_and_constructed_cells_coexist() {
    // Told apart by the tape's own flag, never by the dyad.
    let mut t = ParsingTape::new();
    t.insert(0, unsafe { Cell::lexed(dyad(3), "abc", 0, 3) });
    t.insert(1, unsafe { Cell::built(dyad(7)) });
    assert_eq!(t.is_constructed(0), Some(false));
    assert_eq!(t.is_constructed(1), Some(true));
    assert_eq!(t.own_text(), Some("abc"));
    assert_eq!(t.spelling(1), Some(""), "a built cell answers the empty text");
    assert_eq!(t.at(1).unwrap().node(), dyad(7));
    assert_eq!(t.len(), 2);
}

#[test]
fn a_cell_is_rewritable_in_place_until_placed() {
    let mut t = ParsingTape::from_cells(vec![
        unsafe { Cell::lexed(dyad(1), "a b c", 0, 1) },
        unsafe { Cell::lexed(dyad(2), "a b c", 2, 1) },
        unsafe { Cell::lexed(dyad(3), "a b c", 4, 1) },
    ]);
    t.set_cursor(1);
    t.at_mut(1).unwrap().len = 2;
    assert_eq!(t.at(1).unwrap().len, 2);
    t.reduce_here(dyad(9));
    assert_eq!(t.len(), 1);
    let c = *t.at(0).unwrap();
    assert!(c.constructed);
    assert_eq!((c.node(), c.start, c.len), (dyad(9), 0, 6));
    t.recenter(0);
    assert_eq!(t.cursor(), 0);
}

/// Parse one expression and run it on a runtime with the lexer attached.
fn go(
    src: &str,
    store: &mut crate::store::Store,
    trie: &mut crate::regex_trie::RegexTrie,
    types: &Core,
    scopes: ScopeStack,
) -> (i64, ScopeStack) {
    let mut p = Parser::new(src, store, trie, types, scopes);
    let node = p.parse_expression().unwrap_or_else(|e| panic!("{src}: {e:?}"));
    let scopes = p.into_scopes();
    let mut rt = crate::run::Runtime::new(types, store);
    // SAFETY: `node` was just parsed into the store.
    let v = rt.hosting(&scopes, trie, None, |rt| unsafe { rt.run(node) });
    (v.unwrap_or_else(|e| panic!("{src}: {e:?}")), scopes)
}

/// An `import` of a file whose text is one the seed carries gives the section the start read it
/// into, and reads nothing again (›Importing is dropping the text there, wrapped in its own
/// scope‹ [[R306]]).
#[test]
fn an_import_of_each_carried_file_gives_the_section_the_start_read_it_into() {
    let mut store = crate::store::Store::new();
    let mut trie = crate::regex_trie::RegexTrie::new();
    let core = crate::identities::Core::build(&mut store, &mut trie)
        .expect("the start reads every carried file");
    for (path, text) in crate::identities::carried::files() {
        let (section, _) = crate::identities::carried::section_of(&core, text)
            .unwrap_or_else(|| panic!("{path}: the start never read it"));
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        // SAFETY: the root scope is a scope node from the store.
        unsafe { scopes.open_new(&mut store, core.scope) };
        let source = format!("import file «./{path}»");
        let mut p = Parser::new(&source, &mut store, &mut trie, &core, scopes);
        p.read_lines(LinesEnd::TextEnd).unwrap_or_else(|e| panic!("{path}: {e:?}"));
        p.finish().unwrap_or_else(|e| panic!("{path}: {e:?}"));
        assert!(p.take_imports().names_of(section).is_some(), "{path}: another section");
    }
}

#[test]
fn a_scope_carries_its_enclosing_scope() {
    let mut store = crate::store::Store::new();
    let mut trie = crate::regex_trie::RegexTrie::new();
    let core = crate::identities::Core::build(&mut store, &mut trie)
        .expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let mut p = Parser::new("(a := 1, b := 2, (c := 3, 4))", &mut store, &mut trie, types, scopes);
    let outer = p.parse_expression().unwrap();
    // SAFETY: the nodes were just parsed into the store.
    unsafe {
        use crate::identities::scope::{exprs_of, parent_of};
        assert_eq!(dyad::ty(outer), types.scope);
        let inner = exprs_of(outer).expect("a sequence")[2];
        assert_eq!(dyad::ty(inner), types.scope);
        assert_eq!(parent_of(inner), outer);
        assert_eq!(parent_of(outer), core.root_scope);
        assert!(parent_of(core.root_scope).is_null(), "the arche encloses nothing");
    }
}

#[test]
fn a_scope_built_again_holding_other_lines_keeps_its_enclosing_scope() {
    let mut store = crate::store::Store::new();
    let mut trie = crate::regex_trie::RegexTrie::new();
    let core = crate::identities::Core::build(&mut store, &mut trie)
        .expect("the start reads every carried file");
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let mut p = Parser::new("(a := 1, (c := 3, 4))", &mut store, &mut trie, &core, scopes);
    let outer = p.parse_expression().unwrap();
    // SAFETY: the nodes were just parsed into the store.
    unsafe {
        use crate::identities::scope::{depth_of, exprs_of, fence_of, holding, parent_of};
        let inner = exprs_of(outer).expect("a sequence")[1];
        let lines = [exprs_of(inner).expect("a sequence")[1]];
        let held = holding(&mut store, &core, inner, &lines);
        assert_eq!(dyad::ty(held), core.scope);
        assert_eq!(exprs_of(held), Some(&lines[..]));
        assert_eq!(parent_of(held), outer);
        assert_eq!((depth_of(held), fence_of(held)), (depth_of(inner), fence_of(inner)));
    }
}

#[test]
fn a_bracket_is_held_until_a_word_takes_it() {
    let mut store = crate::store::Store::new();
    let mut trie = crate::regex_trie::RegexTrie::new();
    let core = crate::identities::Core::build(&mut store, &mut trie)
        .expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src = "i32 1 + (i32 2) * (i32 3)";
    let mut p = Parser::new(src, &mut store, &mut trie, types, scopes);
    let mut tape = ParsingTape::new();
    p.lex_segment(&mut tape).unwrap();
    let held: Vec<(usize, usize)> =
        tape.cells().iter().filter_map(|c| c.held.map(|end| (c.start, end))).collect();
    assert_eq!(held, [(8, 15), (18, 25)], "each bracket is paired, its closer past it");
    assert!(tape.cells().iter().all(|c| c.held.is_none() || !c.constructed));
    p.construct_segment(&mut tape).unwrap();
    assert!(tape.cells().iter().all(|c| c.held.is_none()), "the words took both");
    let scopes = p.into_scopes();
    let (v, _) = go("i32 1 + (i32 2) * (i32 3)", &mut store, &mut trie, types, scopes);
    assert_eq!(v, 7);
}

#[test]
fn here_is_where_the_line_is_written() {
    let mut store = crate::store::Store::new();
    let mut trie = crate::regex_trie::RegexTrie::new();
    let core = crate::identities::Core::build(&mut store, &mut trie)
        .expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (root, scopes) = go("here.scope", &mut store, &mut trie, types, scopes);
    assert_eq!(root as usize, core.root_scope as usize);
    let (above, scopes) = go("here.scope.back", &mut store, &mut trie, types, scopes);
    assert_eq!(above, 0, "the arche has no enclosing scope");
    // Past the arche is the checked error, never a dereference.
    let mut p = Parser::new("here.scope.back.back", &mut store, &mut trie, types, scopes);
    let node = p.parse_expression().unwrap();
    let scopes = p.into_scopes();
    let mut rt = crate::run::Runtime::new(types, &mut store);
    // SAFETY: `node` was just parsed into the store.
    let err = rt.hosting(&scopes, &trie, None, |rt| unsafe { rt.run(node) }).unwrap_err();
    assert_eq!(err, crate::run::RunError::NullPointer);
    // `caller.scope` outside a constructor is the checked error.
    let mut p = Parser::new("caller.scope", &mut store, &mut trie, types, scopes);
    let node = p.parse_expression().unwrap();
    let scopes = p.into_scopes();
    let mut rt = crate::run::Runtime::new(types, &mut store);
    // SAFETY: `node` was just parsed into the store.
    let err = rt.hosting(&scopes, &trie, None, |rt| unsafe { rt.run(node) }).unwrap_err();
    assert_eq!(err, crate::run::RunError::NoCaller);
}

#[test]
fn lex_hands_back_the_tape_unconstructed() {
    use crate::identities::Core;
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let plus = lex_fragment(&scopes, &trie, &mut store, types, "+").unwrap();
    assert_eq!(plus.len(), 1);
    let cell = *plus.at(0).unwrap();
    assert!(!cell.constructed);
    let written = types
        .written
        .get()
        .into_iter()
        .find(|w| w.native == types.plus)
        .expect("the seed writes `+`");
    assert_eq!(cell.identity(types), written.written, "the cell points at `+`'s binding");
    assert!(!cell.binding(types).is_null());
    assert_eq!(plus.spelling(0), Some("+"));

    let group = lex_fragment(&scopes, &trie, &mut store, types, "(a, b)").unwrap();
    let cells = group.cells();
    assert_eq!(cells.len(), 5, "a group is its tokens, the bracket not woken");
    assert!(cells.iter().all(|c| !c.constructed));
    assert_eq!(cells[0].identity(types), types.open_);
    assert_eq!(cells[2].identity(types), types.sep_);
    assert_eq!(cells[4].identity(types), types.close_);
    assert!(
        cells[1].is_fresh(types) && cells[3].is_fresh(types),
        "names nothing declared are fresh"
    );
    // SAFETY: a fresh cell's dyad is the `unknown_name` node the lexer built, its value a text.
    unsafe {
        assert_eq!(dyad::ty(cells[1].node()), types.unknown_name, "a fresh spelling is a node");
        assert_eq!(crate::identities::string::text(cells[1].node()), b"a", "holding its spelling");
    }
    assert!(cells[1].binding(types).is_null(), "a fresh spelling names no binding");
    assert_eq!(cells[1].spelling(), "a");
    assert_eq!(cells[3].spelling(), "b");
    assert_eq!(group.cursor(), 0, "the fragment is centered on its first cell");

    let five = lex_fragment(&scopes, &trie, &mut store, types, " 5 ").unwrap();
    assert_eq!(five.len(), 1);
    let number = scopes.resolve(&trie, "5").unwrap().identity;
    assert_ne!(number, types.rational, "a plain number is an identity of its own");
    assert_eq!(five.at(0).unwrap().identity(types), number);
    assert_eq!(five.spelling(0), Some("5"), "`lex «5»` carries «5»");

    let none = lex_fragment(&scopes, &trie, &mut store, types, "  ").unwrap();
    assert!(none.is_empty());
    assert!(
        lex_fragment(&scopes, &trie, &mut store, types, "«").is_err(),
        "nothing spells a lone quote mark"
    );
}

#[test]
fn a_handle_outlives_the_center_and_counts_edits() {
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11, 12]));
    t.set_cursor(1);
    let own = t.mark();
    let edits = t.edits();
    t.recenter(1);
    assert_eq!(t.cell_at_mark(own).map(|c| c.node()), Some(dyad(11)));
    assert_eq!(t.edits(), edits, "moving the center is not an edit");
    t.restore(own);
    assert_eq!(t.at(0).unwrap().node(), dyad(11));
    t.set_dyad(0, dyad(7), true);
    assert!(t.cell_at_mark(own).unwrap().constructed, "a write keeps the flag");
    assert!(t.cell_at_mark(own).unwrap().type_value, "a write says what the cell holds");
    assert_eq!(t.cell_at_mark(own).unwrap().node(), dyad(7));
    assert_eq!(t.edits(), edits + 1, "a write is an edit");
    t.set_constructed(0, false);
    assert!(!t.cell_at_mark(own).unwrap().constructed, "the flag is its own write");
    assert_eq!(t.edits(), edits + 2, "a flag write is an edit");
    t.insert(1, unsafe { Cell::built(dyad(8)) });
    assert_eq!(t.edits(), edits + 3, "a splice is an edit");
    t.remove(0);
    assert!(t.cell_at_mark(own).is_none(), "a removed cell is gone by its handle");
    assert_eq!(t.edits(), edits + 4);
}

#[test]
fn a_fragment_splices_in_order_with_its_spellings() {
    let frag = vec![unsafe { Cell::lexed(dyad(1), "x y", 0, 1) }, unsafe {
        Cell::lexed(dyad(2), "x y", 2, 1)
    }];
    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11]));
    t.splice(1, frag.clone());
    let ids: Vec<_> = t.cells().iter().map(|c| c.node()).collect();
    assert_eq!(ids, vec![dyad(10), dyad(1), dyad(2), dyad(11)]);
    assert_eq!(t.spelling(1), Some("x"));
    assert_eq!(t.spelling(2), Some("y"));
    assert_eq!(t.cursor(), 0, "the center keeps pointing at the same cell");

    let mut t = ParsingTape::from_cells(dyad_cells(&[10]));
    t.splice(0, frag.clone());
    let ids: Vec<_> = t.cells().iter().map(|c| c.node()).collect();
    assert_eq!(ids, vec![dyad(1), dyad(2), dyad(10)]);

    let mut empty = ParsingTape::new();
    empty.splice(3, frag.clone());
    assert_eq!(empty.len(), 2);
    assert_eq!(empty.cursor(), 0, "on an empty tape the first cell becomes the center");

    let mut t = ParsingTape::from_cells(dyad_cells(&[10, 11]));
    let own = t.cells();
    t.splice(2, own);
    let ids: Vec<_> = t.cells().iter().map(|c| c.node()).collect();
    assert_eq!(ids, vec![dyad(10), dyad(11), dyad(10), dyad(11)]);
}

#[test]
fn a_logos_constructor_runs_when_its_identity_appears() {
    // A postfix `squared` whose constructor is written in Logos, one above `*`'s parse_rank.
    use crate::identities::Core;
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let (_, s) = go("sq := fn (a := i32) -> i32 ( a * a )", &mut store, &mut trie, types, scopes);
    let (_, s) = go(
        "squared := type ( \
            a := i32, output_type := type, run := static pub fn () -> output_type ( sq(a) ), \
            parse_rank := static pub (*.parse_rank + 1), \
            parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = squared, tape[0].a = tape[-1], tape[0].output_type = i32, \
                      tape.is_constructed[0] = true, tape.remove(-1) ) )",
        &mut store,
        &mut trie,
        types,
        s,
    );

    let (_, s) = go("x := i32 5", &mut store, &mut trie, types, s);
    let (v, s) = go("x squared", &mut store, &mut trie, types, s);
    assert_eq!(v, 25);
    let (v, s) = go("x squared + 1", &mut store, &mut trie, types, s);
    assert_eq!(v, 26, "squared binds tighter than +");
    let (v, s) = go("2 * x squared", &mut store, &mut trie, types, s);
    assert_eq!(v, 50, "and tighter than *");
    let (_, s) = go("f := fn (y := i32) -> i32 ( y squared + 1 )", &mut store, &mut trie, types, s);
    let (v, _s) = go("f(3)", &mut store, &mut trie, types, s);
    assert_eq!(v, 10, "the node a constructor built calls like any other");
}

#[test]
fn every_record_type_runs_the_constructor_its_own_slot_holds() {
    // `type` fills the slot of a body that fills no `parse` with its derived constructor, and the
    // driver reads the slot alone (›No climbing: a type without a parse leaves its values inert‹
    // [[R214]]).
    use crate::identities::{meta, Core};
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let (_, s) =
        go("pt := type ( a := pub i32, b := pub i32 )", &mut store, &mut trie, types, scopes);
    let (_, s) = go("sq := fn (a := i32) -> i32 ( a * a )", &mut store, &mut trie, types, s);
    let (_, s) = go(
        "squared := type ( \
            a := i32, output_type := type, run := static pub fn () -> output_type ( sq(a) ), \
            parse_rank := static pub (*.parse_rank + 1), \
            parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = squared, tape[0].a = tape[-1], tape[0].output_type = i32, \
                      tape.is_constructed[0] = true, tape.remove(-1) ) )",
        &mut store,
        &mut trie,
        types,
        s,
    );
    let pt = s.resolve(&trie, "pt").unwrap().identity;
    let squared = s.resolve(&trie, "squared").unwrap().identity;
    // SAFETY: each is a record type the build or the lines above laid out.
    unsafe {
        for record in [pt, core.tape.parsing_tape, core.binding_] {
            assert_eq!(meta::constructor_of(record), core.derived_parse);
            assert!(meta::written_parse_of(record).is_null());
        }
        let written = meta::written_parse_of(squared);
        assert!(!written.is_null(), "a body that fills `parse` keeps its own");
        assert_eq!(written, meta::constructor_of(squared));
    }

    let (v, s) = go("pt (3, 4).b", &mut store, &mut trie, types, s);
    assert_eq!(v, 4, "the derived constructor fills the fields in order");
    let (_, s) = go("p := pt (3, 4)", &mut store, &mut trie, types, s);
    let (v, _s) = go("p.a", &mut store, &mut trie, types, s);
    assert_eq!(v, 3);
}

#[test]
fn a_function_is_called_by_the_constructor_its_signature_holds() {
    // The record of a function's parameters carries the call defaults (›`fn` is not a primitive:
    // `fn (…) -> T` is a function's type, and its body the value‹ [[R199]]).
    use crate::identities::{meta, Core};
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let f = {
        let mut own = ScopeStack::new();
        own.push(core.root_scope);
        let source = "fn (x := i32) -> i32 ( x + 1 )";
        let mut p = Parser::new(source, &mut store, &mut trie, types, own);
        p.parse_expression().unwrap()
    };
    // SAFETY: `f` is the `fn` node just parsed, its value `FN_SLOTS` words.
    unsafe {
        assert_eq!(crate::identities::mint::origin(dyad::ty(f)), core.fn_type);
        let input = *(dyad::value(f) as *const DyadPtr).add(FN_INPUT);
        assert_eq!(meta::constructor_of(input), core.call_parse);
        assert_eq!(meta::parse_rank_of(input), meta::prec::APPLY);
    }

    let (_, s) = go("f := fn (x := i32) -> i32 ( x + 1 )", &mut store, &mut trie, types, scopes);
    let (v, s) = go("2 * f (3) + 1", &mut store, &mut trie, types, s);
    assert_eq!(v, 9, "a call ranks at application, above `*`");
    let (v, _s) = go("f (f (1))", &mut store, &mut trie, types, s);
    assert_eq!(v, 3);
}

#[test]
fn a_constructor_writes_a_cell_from_logos() {
    // The write and the flag are two lines: `t[0] = g` repoints, `t.is_constructed[0] = true` marks.
    use crate::identities::Core;
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let tape = {
        let mut tape = ParsingTape::new();
        let mut p = Parser::new("a + b", &mut store, &mut trie, types, scopes);
        p.lex_segment(&mut tape).unwrap();
        scopes = p.into_scopes();
        tape.set_cursor(1);
        Box::into_raw(Box::new(tape))
    };
    // SAFETY: `tape` is a live box the natives write through.
    unsafe {
        let plus = (*tape).at(0).unwrap().node();
        let rec = tape_name(&mut store, &core, tape);
        scopes.declare(&mut trie, "t", rec).unwrap();

        let (v, s) = go("t[0]:type", &mut store, &mut trie, types, scopes);
        assert_eq!(v as DyadPtr, core.type_, "an identity's type is the root");

        let (_, s) =
            go("g := fn (p := i32, q := i32) -> i32 ( p + q )", &mut store, &mut trie, types, s);
        let (_, s) = go("t[0] = g", &mut store, &mut trie, types, s);
        let c = *(*tape).at(0).unwrap();
        assert!(!c.constructed, "a write never sets the flag");
        assert_ne!(c.node(), plus, "the pointer is replaced");
        assert_eq!(
            types.through(c.node()),
            types.through(s.resolve(&trie, "g").unwrap().binding),
            "the cell now names g"
        );
        let (v, s) = go("t.is_constructed[0]", &mut store, &mut trie, types, s);
        assert_eq!(v, 0);
        let (_, s) = go("t.is_constructed[0] = true", &mut store, &mut trie, types, s);
        assert!((*tape).at(0).unwrap().constructed, "the flag is the constructor's line");
        let (v, s) = go("t.is_constructed[0]", &mut store, &mut trie, types, s);
        assert_eq!(v, 1);

        let (_, s) = go("t.remove(1)", &mut store, &mut trie, types, s);
        let (_, _s) = go("t.remove(-1)", &mut store, &mut trie, types, s);
        assert_eq!((*tape).len(), 1);

        drop(Box::from_raw(tape));
    }
}

#[test]
fn the_tape_affordances_are_reachable_from_logos() {
    use crate::identities::Core;
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    let types = &core;
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let tape = {
        let mut tape = ParsingTape::new();
        let mut p = Parser::new("a + b", &mut store, &mut trie, types, scopes);
        p.lex_segment(&mut tape).unwrap();
        scopes = p.into_scopes();
        tape.set_cursor(0);
        Box::into_raw(Box::new(tape))
    };
    // SAFETY: `tape` is a live box; the natives and the checks below read through the same handle.
    unsafe {
        assert_eq!((*tape).len(), 3);
        let plus = (*tape).at(1).unwrap().node();
        assert!(!(*tape).at(1).unwrap().constructed, "a lexed cell is unconstructed");

        let rec = tape_name(&mut store, &core, tape);
        scopes.declare(&mut trie, "t", rec).unwrap();

        let (v, s) = go("t.is_constructed[1]", &mut store, &mut trie, types, scopes);
        assert_eq!(v, 0);
        let (v, s) = go("t.spelling[1]", &mut store, &mut trie, types, s);
        assert_eq!(crate::identities::string::text(v as DyadPtr), b"+");
        let (v, s) = go("t.spelling[0]", &mut store, &mut trie, types, s);
        assert_eq!(crate::identities::string::text(v as DyadPtr), b"a");
        let (v, s) = go("t[1].:name", &mut store, &mut trie, types, s);
        assert_eq!(crate::identities::string::text(v as DyadPtr), b"+");
        let (_, s) = go("t.remove(1)", &mut store, &mut trie, types, s);
        assert_eq!((*tape).len(), 2);
        assert_ne!((*tape).at(1).unwrap().node(), plus, "remove takes the cell");

        let (a_rec, b_rec) = ((*tape).at(0).unwrap().node(), (*tape).at(1).unwrap().node());
        let (_, s) = go("i := i64 1", &mut store, &mut trie, types, s);
        let (v, s) = go("t[i]", &mut store, &mut trie, types, s);
        assert_eq!(v as DyadPtr, b_rec, "an index may be a name");
        let (_, s) = go("t.recenter(1)", &mut store, &mut trie, types, s);
        let (v, s) = go("t[-1]", &mut store, &mut trie, types, s);
        assert_eq!(v as DyadPtr, a_rec, "a negative index reads the left context");
        let (v, s) = go("t[i - 2]", &mut store, &mut trie, types, s);
        assert_eq!(v as DyadPtr, a_rec, "an index may be an expression");
        let (v, s) = go("t[if true (-1) else (0)]", &mut store, &mut trie, types, s);
        assert_eq!(v as DyadPtr, a_rec, "each plain number an `if` hands on lands as the index");
        // A plain number lands in `i64` where it is written, so one with no `i64` is refused there.
        let mut s = s;
        for src in ["t[1/2]", "t.spelling[1/2]", "t[if true (1/2) else (0)]"] {
            let mut p = Parser::new(src, &mut store, &mut trie, types, s);
            assert_eq!(p.parse_expression().unwrap_err(), ParseError::UncomputableLiteral, "{src}");
            s = p.into_scopes();
        }
        let (_, s) = go("t.recenter(-1)", &mut store, &mut trie, types, s);

        let (_, s) = go("t[0] = i32 7", &mut store, &mut trie, types, s);
        let c0 = *(*tape).at(0).unwrap();
        assert!(!c0.constructed, "a write replaces the pointer and nothing more");
        assert_eq!(dyad::ty(c0.node()), core.i32_);
        let (v, s) = go("t[0]", &mut store, &mut trie, types, s);
        assert_eq!(v as DyadPtr, c0.node(), "the element read yields the cell");
        let (_, s) = go("t.is_constructed[0] = true", &mut store, &mut trie, types, s);
        let (v, s) = go("t.is_constructed[0]", &mut store, &mut trie, types, s);
        assert_eq!(v, 1, "the flag is the constructor's own write");
        let (v, s) = go("t.spelling[0]", &mut store, &mut trie, types, s);
        assert_eq!(
            crate::identities::string::text(v as DyadPtr),
            b"a",
            "the text stays after the cell is constructed"
        );

        let (_, s) = go("t.insert(0, lex «9»)", &mut store, &mut trie, types, s);
        assert_eq!((*tape).len(), 3);
        assert_eq!((*tape).at(0).unwrap().node(), c0.node(), "the center stays on its cell");
        let (_, s) = go("t.recenter(-1)", &mut store, &mut trie, types, s);
        let (v, s) = go("t.is_constructed[0]", &mut store, &mut trie, types, s);
        assert_eq!(v, 0, "a spliced cell is unconstructed");
        let (v, s) = go("t[0]", &mut store, &mut trie, types, s);
        assert_eq!(dyad::ty(v as DyadPtr), core.binding_, "the spliced cell is a binding");
        let number = s.resolve(&trie, "9").unwrap().identity;
        assert_eq!(types.through(v as DyadPtr), number, "the number pattern's");
        let (v, s) = go("t.spelling[0]", &mut store, &mut trie, types, s);
        assert_eq!(
            crate::identities::string::text(v as DyadPtr),
            b"9",
            "a spliced cell keeps the text it was lexed from"
        );
        let (_, s) = go("t[0] = i32 9", &mut store, &mut trie, types, s);
        let (v, s) = go("t[0]", &mut store, &mut trie, types, s);
        assert_eq!(dyad::ty(v as DyadPtr), core.i32_, "the written cell, now the center");
        assert_ne!(v as DyadPtr, c0.node());
        let (v, s) = go("t.spelling[0]", &mut store, &mut trie, types, s);
        assert_eq!(crate::identities::string::text(v as DyadPtr), b"9");
        let mut p = Parser::new("t.insert(0, i32 9)", &mut store, &mut trie, types, s);
        assert_eq!(p.parse_expression().unwrap_err(), ParseError::InsertTakesTape);
        let s = p.into_scopes();

        // A use of a name handed in is its binding; the flag is untouched.
        let (_, s) = go("t[0] = t", &mut store, &mut trie, types, s);
        assert!(!(*tape).at(0).unwrap().constructed);
        assert_eq!((*tape).at(0).unwrap().node(), rec);

        // Through a function taking the tape as a pointer parameter.
        let (_, s) = go(
            "g := fn (p := @parsing_tape) -> void ( p@.remove(0) )",
            &mut store,
            &mut trie,
            types,
            s,
        );
        let (_, _s) = go("g(&t)", &mut store, &mut trie, types, s);
        assert_eq!((*tape).len(), 2);

        drop(Box::from_raw(tape));
    }
}

#[test]
fn resolves_a_name_declared_in_an_open_scope() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    let id = dyad(1);
    unsafe { scopes.declare(&mut trie, "a", rec(id)) }.unwrap();
    assert_eq!(scopes.resolve(&trie, "a").unwrap().identity, id);
}

#[test]
fn same_name_in_sibling_scopes_resolves_the_open_one() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();

    let outer = open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "x", rec(dyad(1))) }.unwrap();
    scopes.pop();

    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "x", rec(dyad(2))) }.unwrap();
    assert_eq!(scopes.resolve(&trie, "x").unwrap().identity, dyad(2));

    scopes.pop();
    scopes.push(outer);
    assert_eq!(scopes.resolve(&trie, "x").unwrap().identity, dyad(1));
}

#[test]
fn out_of_scope_is_distinct_from_unknown() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    // Another text, in its own section beside this one's.
    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "z", rec(dyad(2))) }.unwrap();
    scopes.pop();
    open(&mut scopes, &mut store);
    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "y", rec(dyad(1))) }.unwrap();
    scopes.pop();

    assert_eq!(scopes.resolve(&trie, "y"), Err(ResolveError::OutOfScope("y".into())));
    assert_eq!(scopes.resolve(&trie, "nope"), Err(ResolveError::Unknown("nope".into())));
    assert_eq!(scopes.resolve(&trie, "z"), Err(ResolveError::Unknown("z".into())));
}

#[test]
fn a_spelling_is_declared_again_only_in_another_scope() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();

    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "a", rec(dyad(1))) }.unwrap();
    assert_eq!(
        unsafe { scopes.declare(&mut trie, "a", rec(dyad(2))) },
        Err(ResolveError::Redeclared("a".into()))
    );
    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "a", rec(dyad(3))) }.unwrap();
    assert_eq!(scopes.resolve(&trie, "a").unwrap().identity, dyad(3));
    assert_eq!(scopes.resolve_written(&trie, ".a").unwrap().identity, dyad(1));
    assert_eq!(scopes.resolve_written(&trie, ".a").unwrap().matched, 2);
    scopes.pop();
    assert_eq!(scopes.resolve(&trie, "a").unwrap().identity, dyad(1));
    assert_eq!(scopes.resolve_written(&trie, ".a"), Err(ResolveError::NothingOutward("a".into())));
}

#[test]
fn a_spelling_is_redeclared_only_by_one_that_matches_it_whole() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "@", rec(dyad(1))) }.unwrap();
    unsafe { scopes.declare(&mut trie, "@!", rec(dyad(2))) }.unwrap();
    assert_eq!(scopes.resolve(&trie, "@!").unwrap().identity, dyad(2));
    assert_eq!(
        unsafe { scopes.declare(&mut trie, "@!", rec(dyad(3))) },
        Err(ResolveError::Redeclared("@!".into()))
    );
}

#[test]
fn rollback_undoes_journalled_declarations() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, "keep", rec(dyad(1))) }.unwrap();
    scopes.commit();
    unsafe { scopes.declare(&mut trie, "gone", rec(dyad(2))) }.unwrap();

    scopes.rollback(&mut trie, &[]);
    assert_eq!(scopes.resolve(&trie, "keep").unwrap().identity, dyad(1));
    assert_eq!(scopes.resolve(&trie, "gone"), Err(ResolveError::Unknown("gone".into())));
    unsafe { scopes.declare(&mut trie, "gone", rec(dyad(3))) }.unwrap();
    assert_eq!(scopes.resolve(&trie, "gone").unwrap().identity, dyad(3));
}

#[test]
fn rebind_points_a_spelling_at_the_original_identity() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    let alias = rec(dyad(1));
    unsafe { scopes.declare(&mut trie, "alias", alias) }.unwrap();
    unsafe { scopes.rebind(alias, dyad(2)) };
    assert_eq!(scopes.resolve(&trie, "alias").unwrap().identity, dyad(2));
    // The declare's journal entry still covers the rebound binding.
    scopes.rollback(&mut trie, &[]);
    assert_eq!(scopes.resolve(&trie, "alias"), Err(ResolveError::Unknown("alias".into())));
}

#[test]
fn truncate_restores_a_known_depth() {
    let mut store = Store::new();
    let mut scopes = ScopeStack::new();
    let outer = open(&mut scopes, &mut store);
    let middle = open(&mut scopes, &mut store);
    open(&mut scopes, &mut store);
    scopes.truncate(1);
    assert_eq!(scopes.depth(), 1);
    assert_eq!(scopes.current(), Some(outer));
    assert!(!unsafe { scopes.is_open(middle) });
}

#[test]
fn a_dead_name_resolves_as_dead_and_may_be_redeclared() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    let scope = open(&mut scopes, &mut store);
    let a1 = rec(dyad(1));
    unsafe { scopes.declare(&mut trie, "a", a1) }.unwrap();
    unsafe { scopes.mark_dead(a1, dyad(50)) };

    assert_eq!(scopes.resolve(&trie, "a"), Err(ResolveError::Dead("a".into())));
    unsafe { scopes.declare(&mut trie, "a", rec(dyad(2))) }.unwrap();
    assert_eq!(scopes.resolve(&trie, "a").unwrap().identity, dyad(2));
    // The dead entry is still indexed: its range is what reflection reads.
    let m = trie.get("a").unwrap();
    assert_eq!(m.bindings.in_scope(scope).len(), 2);
    assert!(m.bindings.all().into_iter().any(|c| f(c).dyad == dyad(1) && f(c).end == dyad(50)));
}

#[test]
fn rollback_restores_a_dead_mark() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    let a1 = rec(dyad(1));
    unsafe { scopes.declare(&mut trie, "a", a1) }.unwrap();
    scopes.commit();

    unsafe { scopes.mark_dead(a1, dyad(50)) };
    unsafe { scopes.declare(&mut trie, "a", rec(dyad(2))) }.unwrap();
    scopes.rollback(&mut trie, &[]);

    assert_eq!(scopes.resolve(&trie, "a").unwrap().identity, dyad(1));
    assert_eq!(trie.get("a").unwrap().bindings.all().len(), 1);
}

#[test]
fn rollback_keeps_the_dead_mark_of_a_name_the_line_s_run_freed() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    let a1 = rec(dyad(1));
    unsafe { scopes.declare(&mut trie, "a", a1) }.unwrap();
    scopes.commit();

    unsafe { scopes.mark_dead(a1, dyad(50)) };
    scopes.rollback(&mut trie, &[a1]);

    assert_eq!(scopes.resolve(&trie, "a"), Err(ResolveError::Dead("a".into())));
}

#[test]
fn two_spellings_of_equal_rank_matching_the_same_length_are_a_tie() {
    // Two patterns entered as the core enters its own (raw keys).
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    let sc = open(&mut scopes, &mut store);
    trie.insert("a[0-9]", sc, rec_in(dyad(1), sc)).unwrap();
    trie.insert("[a-z]1", sc, rec_in(dyad(2), sc)).unwrap();
    assert_eq!(scopes.resolve(&trie, "a1"), Err(ResolveError::Tied));
    assert_eq!(scopes.resolve(&trie, "a2").unwrap().identity, dyad(1));
    assert_eq!(scopes.resolve(&trie, "b1").unwrap().identity, dyad(2));
    // A longer match at equal rank wins, as `:=` wins over `:`.
    trie.insert("a1x", sc, rec_in(dyad(3), sc)).unwrap();
    assert_eq!(scopes.resolve(&trie, "a1x").unwrap().identity, dyad(3));
}

#[test]
fn settle_patches_start_and_end_to_the_body_item() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    let scope = open(&mut scopes, &mut store);
    let a1 = rec(dyad(1));
    unsafe { scopes.declare(&mut trie, "a", a1) }.unwrap();
    let a = |trie: &RegexTrie| f(trie.get("a").unwrap().bindings.all()[0]);
    assert!(a(&trie).start.is_null());

    unsafe { scopes.settle_item(scope, dyad(10)) };
    assert_eq!(a(&trie).start, dyad(10));
    assert!(a(&trie).end.is_null());

    unsafe { scopes.mark_dead(a1, dyad(50)) };
    assert_eq!(a(&trie).end, dyad(50), "provisional: the move/free node");
    unsafe { scopes.settle_item(scope, dyad(11)) };
    assert_eq!(a(&trie).end, dyad(11), "settled: the body item");
    assert_eq!(a(&trie).start, dyad(10), "start untouched by the end's settle");

    // A rebind keeps the range, and the pending endpoint holds the binding.
    let b_rec = rec(dyad(3));
    unsafe { scopes.declare(&mut trie, "b", b_rec) }.unwrap();
    unsafe { scopes.rebind(b_rec, dyad(4)) };
    unsafe { scopes.settle_item(scope, dyad(12)) };
    let b = f(trie.get("b").unwrap().bindings.all()[0]);
    assert_eq!((b.dyad, b.start), (dyad(4), dyad(12)));
}

#[test]
fn a_fence_between_a_name_and_the_current_scope_is_detected() {
    let mut store = Store::new();
    let mut scopes = ScopeStack::new();
    let outer = open(&mut scopes, &mut store);
    let body = scopes.open_fenced(&mut store, std::ptr::null_mut());
    let inner = open(&mut scopes, &mut store);
    // SAFETY: every scope on the stack was minted above.
    let crosses = |scopes: &ScopeStack, s| unsafe { scopes.crosses_fence(s) };
    let fenced = |scopes: &ScopeStack| unsafe { scopes.in_fence() };
    assert!(crosses(&scopes, outer));
    assert!(!crosses(&scopes, body));
    assert!(!crosses(&scopes, inner));
    assert!(fenced(&scopes));
    scopes.pop();
    scopes.pop();
    assert!(!crosses(&scopes, outer));
    assert!(!fenced(&scopes));
}

#[test]
fn truncating_past_a_body_ends_its_fence() {
    // Or every later top-level `move`/`free` is refused for the rest of the session.
    let mut store = Store::new();
    let mut scopes = ScopeStack::new();
    let outer = open(&mut scopes, &mut store);
    scopes.open_fenced(&mut store, std::ptr::null_mut());
    // SAFETY: every scope on the stack was minted above.
    assert!(unsafe { scopes.crosses_fence(outer) });
    scopes.truncate(1);
    // SAFETY: as above.
    assert!(!unsafe { scopes.crosses_fence(outer) }, "the closed body's fence is gone");
}

#[test]
fn two_live_bindings_resolve_to_the_innermost_scope() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    let a = open(&mut scopes, &mut store);
    let b = open(&mut scopes, &mut store);
    trie.insert("z", a, rec_in(dyad(1), a)).unwrap();
    trie.insert("z", b, rec_in(dyad(2), b)).unwrap();
    assert_eq!(scopes.resolve(&trie, "z").map(|r| r.identity), Ok(dyad(2)));
    scopes.pop();
    assert_eq!(scopes.resolve(&trie, "z").map(|r| r.identity), Ok(dyad(1)));
}

/// Whether declaring `name` for `binding` in the innermost scope logs a change of where text is
/// cut, with `bracket` saying which identities open or close a bracket.
fn logs(
    scopes: &mut ScopeStack,
    trie: &mut RegexTrie,
    name: &str,
    binding: DyadPtr,
    bracket: &dyn Fn(DyadPtr) -> bool,
) -> bool {
    let scope = scopes.current().unwrap();
    let before = crate::regex_trie::cut_changes().unwrap();
    // SAFETY: `binding` is a `rec`-built dyad, `scope` a scope these tests opened.
    unsafe { scopes.declare_in_with_brackets(trie, name, binding, scope, &[], bracket) }.unwrap();
    crate::regex_trie::cut_changes().unwrap() != before
}

/// As [`dyad`], with a null head word, so that a read of the identity's kind finds none.
fn id(tag: usize) -> DyadPtr {
    thread_local! {
        static NODES: std::cell::RefCell<std::collections::HashMap<usize, usize>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    NODES.with(|nodes| {
        *nodes
            .borrow_mut()
            .entry(tag)
            .or_insert_with(|| Box::into_raw(Box::new([0usize, 0, tag])) as usize)
    }) as DyadPtr
}

/// A nest of two scopes whose outer one declares `name` for `id(1)`.
fn shadowing(name: &str) -> (Store, RegexTrie, ScopeStack) {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    unsafe { scopes.declare(&mut trie, name, rec(id(1))) }.unwrap();
    open(&mut scopes, &mut store);
    (store, trie, scopes)
}

const NO_BRACKET: &dyn Fn(DyadPtr) -> bool = &|_| false;

#[test]
fn a_spelling_declared_again_as_it_cuts_is_not_logged() {
    for name in ["%", "+k"] {
        let (_store, mut trie, mut scopes) = shadowing(name);
        assert!(!logs(&mut scopes, &mut trie, name, rec(id(2)), NO_BRACKET), "{name}");
        assert_eq!(scopes.resolve(&trie, name).map(|r| r.identity), Ok(id(2)), "{name}");
        scopes.pop();
        assert_eq!(scopes.resolve(&trie, name).map(|r| r.identity), Ok(id(1)), "{name}");
    }
    let (_store, mut trie, mut scopes) = shadowing("%");
    let before = crate::regex_trie::cut_changes().unwrap();
    unsafe { scopes.declare(&mut trie, "%", rec(id(2))) }.unwrap();
    assert_ne!(crate::regex_trie::cut_changes().unwrap(), before, "no bracket test: logged");
}

#[test]
fn a_spelling_a_dotted_read_may_reach_is_logged() {
    let (_store, mut trie, mut scopes) = shadowing("q%");
    assert!(logs(&mut scopes, &mut trie, "q%", rec(id(2)), NO_BRACKET));
    let (_store, mut trie, mut scopes) = shadowing("_%");
    assert!(logs(&mut scopes, &mut trie, "_%", rec(id(2)), NO_BRACKET));
    let (_store, mut trie, mut scopes) = shadowing("%");
    let pattern = rec(id(2));
    unsafe { Binding::set_pattern(pattern, true) };
    assert!(logs(&mut scopes, &mut trie, "%", pattern, NO_BRACKET));
}

#[test]
fn a_spelling_its_own_scope_declared_before_is_logged() {
    let (_store, mut trie, mut scopes) = shadowing("%");
    let dead = rec(id(2));
    unsafe { scopes.declare(&mut trie, "%", dead) }.unwrap();
    unsafe { scopes.mark_dead(dead, dyad(50)) };
    assert!(logs(&mut scopes, &mut trie, "%", rec(id(3)), NO_BRACKET));
    assert_eq!(scopes.resolve(&trie, "%").map(|r| r.identity), Ok(id(3)));
}

#[test]
fn a_spelling_shadowing_no_one_live_binding_is_logged() {
    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    assert!(logs(&mut scopes, &mut trie, "%", rec(id(1)), NO_BRACKET), "nothing to shadow");

    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    let outer = open(&mut scopes, &mut store);
    trie.insert("%", outer, rec_in(id(1), outer)).unwrap();
    trie.insert("%", outer, rec_in(id(3), outer)).unwrap();
    open(&mut scopes, &mut store);
    assert!(logs(&mut scopes, &mut trie, "%", rec(id(2)), NO_BRACKET), "two twins");

    let (mut store, mut trie) = (Store::new(), RegexTrie::new());
    let mut scopes = ScopeStack::new();
    open(&mut scopes, &mut store);
    let gone = rec(id(1));
    unsafe { scopes.declare(&mut trie, "%", gone) }.unwrap();
    unsafe { scopes.mark_dead(gone, dyad(50)) };
    open(&mut scopes, &mut store);
    assert!(logs(&mut scopes, &mut trie, "%", rec(id(2)), NO_BRACKET), "only a dead one");
}

#[test]
fn a_spelling_of_another_rank_is_logged() {
    let (_store, mut trie, mut scopes) = shadowing("%");
    let ranked = rec(id(2));
    unsafe { Binding::set_lex_rank(ranked, 1.0) };
    assert!(logs(&mut scopes, &mut trie, "%", ranked, NO_BRACKET));
}

#[test]
fn a_spelling_that_shadows_or_is_a_bracket_is_logged() {
    let (_store, mut trie, mut scopes) = shadowing("%");
    assert!(logs(&mut scopes, &mut trie, "%", rec(id(2)), &|x| x == id(1)), "shadowed");
    let (_store, mut trie, mut scopes) = shadowing("%");
    assert!(logs(&mut scopes, &mut trie, "%", rec(id(2)), &|x| x == id(2)), "shadowing");
}

/// Each program read whole on a core of its own, as the command line reads one: the bits its
/// last line gives, or the message it is refused with.
fn programs_give(programs: &[&'static str]) -> Vec<Result<i64, String>> {
    let programs = programs.to_vec();
    crate::stack::on_work_stack(std::thread::Builder::new(), move || {
        programs
            .into_iter()
            .map(|src| {
                let mut store = Store::new();
                let mut trie = RegexTrie::new();
                let core =
                    Core::build(&mut store, &mut trie).expect("the start reads every carried file");
                let mut scopes = ScopeStack::new();
                scopes.push(core.root_scope);
                // SAFETY: the open scope is the root, a scope node from the store.
                unsafe { scopes.open_new(&mut store, core.scope) };
                let mut p =
                    Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
                let given = p.read_lines(LinesEnd::TextEnd).and_then(|_| p.finish());
                let given = given.and_then(|given| p.end_tail().map(|()| given));
                match given {
                    Ok(Some((_, bits))) => Ok(bits),
                    Ok(None) => Err(format!("{src}: no value")),
                    Err(e) => Err(crate::report::parse_message(&e)),
                }
            })
            .collect()
    })
    .expect("the work thread must not panic")
}

/// `:=` reads a type held as a value as `type` reads its operand, whoever built the cell: a
/// parse written in Logos whose `dyad type tape[1]` hands another parse a tape cell gives that
/// parse a type checked when it runs, as the seed's `type tape[1]` does (›A tape read checked
/// against a number type reads as that number‹ [[R229]]), and a value that is no type is refused
/// where it is declared.
#[test]
fn a_type_a_logos_parse_holds_as_a_value_is_checked_where_it_is_declared() {
    const HOLDS: &str = "a := type ( parse_rank := static pub fn.parse_rank, \
        parse := static pub fn (tape := parsing_tape) -> void! ( \
        tape[0] = dyad type tape[1], tape.remove(1), tape.is_constructed[0] = true ) ), \
        r := type ( parse_rank := static pub fn.parse_rank, \
        parse := static pub fn (tape := parsing_tape) -> void! ( \
        u := a tape[1], tape[0] = dyad (u == i32), tape.remove(1), tape.is_constructed[0] = true ) )";
    const WRITES: &str = "r := type ( parse_rank := static pub fn.parse_rank, \
        parse := static pub fn (tape := parsing_tape) -> void! ( \
        tape[0] = dyad type tape[1], tape.remove(1), tape.is_constructed[0] = true ) )";
    let programs = [
        format!("{HOLDS}, b := r i32, b == true"),
        format!("{HOLDS}, b := r u8, b == true"),
        format!("{HOLDS}, r 5"),
        format!("{WRITES}, t := r i32, x := t 7, x"),
        format!("{WRITES}, t := r 5, 1"),
        format!("{WRITES}, t := r logos file «tests/fixtures/lib_pub.logos», t.double(4)"),
        format!("{WRITES}, t := r file «tests/fixtures/lib_pub.logos», x := mut t, 1"),
    ];
    let programs: Vec<&'static str> = programs.into_iter().map(|p| &*p.leak()).collect();
    let gives = programs_give(&programs);
    assert_eq!(gives[..2], [Ok(1), Ok(0)], "{gives:?}");
    assert_eq!(gives[3], Ok(7), "{gives:?}");
    let checked = gives[2].as_ref().unwrap_err();
    assert!(checked.contains("this is read as `type`, but it holds no literal"), "{checked}");
    for refused in &gives[4..] {
        let refused = refused.as_ref().unwrap_err();
        assert!(
            refused.contains("the declared or assigned type must be a type value"),
            "{refused}"
        );
    }
}

/// What [`same_whenever_run`] keeps of a function is final: a no stands only while what
/// it names does, and no function that calls back one still being asked is kept as a yes.
#[test]
fn a_function_is_kept_as_the_same_whenever_run_only_once_that_is_final() {
    use crate::identities::{array, declare, scope, Core};
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let mut p = Parser::new(
        "( n := mut i32 0, g := fn () -> i32 ( 1 ), f := fn () -> i32 ( g() ), \
         a := fn () -> i32 ( 1 ), b := fn () -> i32 ( 1 ), \
         c := fn () -> i32 ( 1 ), d := fn () -> i32 ( 1 ), 1 )",
        &mut store,
        &mut trie,
        &core,
        scopes,
    );
    let root = p.parse_expression().expect("the program parses");
    // SAFETY: `root` is the scope just parsed, whose members are the names declared in it; each
    // but `n` holds a function of `FN_SLOTS` words.
    unsafe {
        let lines = scope::exprs_of(root).expect("a sequence");
        let name = |spelling: &str| {
            let mut names = lines.iter().take(7).map(|&line| declare::binding_of(line));
            names.find(|&name| Binding::spelling(name) == spelling).expect("a declared name")
        };
        let function = |spelling: &str| core.through(name(spelling));
        let slot =
            |spelling: &str, at: usize| (dyad::value(function(spelling)) as *mut DyadPtr).add(at);

        // `g`'s body is still being read when `f`, which calls it, is asked.
        let body = std::ptr::replace(slot("g", FN_BODY), std::ptr::null_mut());
        assert!(!same_whenever_run(p.rt.store, &core, function("f")));
        *slot("g", FN_BODY) = body;
        assert!(same_whenever_run(p.rt.store, &core, function("f")));
        let reads = || SAME_RUN_READS.with(|reads| reads.get());
        let before = reads();
        assert!(
            same_whenever_run(p.rt.store, &core, function("f"))
                && same_whenever_run(p.rt.store, &core, function("g"))
        );
        assert_eq!(reads(), before, "a kept answer is not asked again");

        // `a` calls `b`, which calls `a` back, and reads `n` only after it.
        let mut reads_names = |of: &str, read: &[&str]| {
            let read: Vec<DyadPtr> = read.iter().map(|spelling| name(spelling)).collect();
            *slot(of, FN_OUTER) = array::build(p.rt.store, core.array_, &read);
        };
        reads_names("a", &["b", "n"]);
        reads_names("b", &["a"]);
        reads_names("c", &["d"]);
        reads_names("d", &["c"]);
        for (asked, same) in [("a", false), ("b", false), ("c", true), ("d", true)] {
            assert_eq!(same_whenever_run(p.rt.store, &core, function(asked)), same, "{asked}");
        }
    }
}

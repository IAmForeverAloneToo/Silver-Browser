# Selecting and writing in a page

Goal: a page's text is selected, copied and written as in the reference
browser (G59). Built in steps, each of use alone: selecting and copying
(2026-12-27, below), typing, undo and commands, the clipboard, input
methods.

## The selection

- **One, the document's** (`dom`'s `live` module): a live range and which
  of its ends is the anchor. Presses, keys and scripts change the same one,
  and it works with scripts off. A range a script holds is not moved by the
  user's selecting.
- **Places** (`crates/engine/src/caret.rs`): the document's text as laid
  out, taken apart into characters with their boxes, by block and by line;
  an image, a control or a `<br>` is one of them. Every question is asked
  of these: the place nearest a point, the word or paragraph at one, the
  next one by character, word, line, paragraph or document, and what a
  boundary point is called at the start or the end of a block.
- **The mouse** (`selecting.rs`). A press puts the selection where it is; a
  drag takes it along, by words after two presses and by paragraphs after
  three; Shift and a press extend it. A press on what is selected, its ends
  with it, clears it when it is let go, and leaves it when the pointer went
  3 pixels first: that is a drag of it. One on a link, an image, a control
  or something draggable leaves it as it is. Held past an edge, what scrolls there
  scrolls every 50 ms, by how far past it the pointer is, and the selection
  goes on until it rests.
- **The keys.** Ctrl+A takes all; with Shift, the arrows, Home and End move
  the focus of a selection that is not empty, by words and paragraphs with
  Ctrl. On macOS, Option and Command.
- **Events.** `selectstart` once a press, before anything is selected; a
  page that cancels it is asked again at each move. `selectionchange` in a
  task of its own, one however many changes were made.
- **`user-select`** is inherited, as the reference browser has it and the
  standard does not. `none` is left out of what is selected and copied, and
  nothing begins there; an `auto` inside it is taken by a selection from
  elsewhere, though none begins in it. `all` is taken whole. What can be
  edited is always let in.
- **Drawn** as `::selection` says, `background` or `background-color`,
  `color` and the rest of what a highlight takes; else in the reference
  browser's blue.
- **Copied**, the text is `Selection.toString()`'s: as rendered, a line for
  each block, one empty line after a paragraph, cells apart by tabs.

## Escape

A prompt, a menu or a box of the browser's own that is open takes Escape
first, and the page does not hear it. Otherwise the page does, and a load
under way is stopped only by one the page left alone: the renderer says so
(`EscapeLeft`), of the view the key was pressed in. The Stop button does
not ask.

## Not here yet

- A caret, and typing: the next step.
- Dragging what is selected, or a link or an image, to another place.
- What is selected inside a text control as `getSelection()` tells it in
  the reference browser.
- A press beside an image or a control at the end of a line comes to the
  end of the text before it, not after it.
- Text of several directions on a line: the arrows move in the order the
  text is written.

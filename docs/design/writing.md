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

## Typing

- **Where** (`typing.rs`): in the editing host the selection's anchor is
  in, while it or something in it has the focus. A press puts the caret
  there; `focus()` puts it at the host's start. A selection that began
  outside the host, or in a piece of it that may not be edited, edits
  nothing. One that ends outside is taken to the host's edge, and one
  that ends in such a piece to just before it, so that an edit changes
  nothing outside its host.
- **A press in the host** puts the caret in it, on the line nearest the
  point in the block pressed (`Places::bare_at`): an empty line, an image
  alone on its line and an empty block with a height count as lines, so
  that an empty box never gives the caret to the text beside it. Two or
  three presses on a line without text select no word. A drag that began
  outside the host reads the page's places, as elsewhere.
- **An edit** is asked for first: `beforeinput`, with its `inputType`, its
  data and its target ranges, which may refuse it. Then the document is
  changed, the caret put after it, and `input` fired; `selectionchange`
  comes in its task. A page that changes the document while it is asked is
  followed: the edit is made where the selection is by then, or not at all.
- **The document** (`editable.rs`) is changed by plain operations, so that
  a mutation observer sees each and an editor that reads them back finds
  what it finds in the reference browser: paragraphs broken like the one
  they were in, a list left by Enter in an empty item, `<br>` to hold an
  empty line open, white space written so that all of it is seen, and the
  formatting around deleted text taken up by what is typed next. That
  formatting is kept as tags and attributes, not as nodes: what an edit
  takes out is handed to the sweep and freed.
- **What only its style shows** (an icon: an empty element with a box of a
  size) stays when the last letter beside it is deleted; so does any
  element before the caret.
- **`plaintext-only`** takes no element: a new line is a character.
- **What may not be edited** inside the host is passed, and deleted, as one.
- **`Selection.modify`** moves by the same places as the keys.

## The clipboard, and what a page gets of it

Copy, cut and paste fire their events (Clipboard API and events section
5); plain text alone goes in and out.

- **When the system's clipboard is read.** In the browser process, once
  for each Ctrl+V of the person's with the page focused, or for one in the
  browser's own fields. No message of a renderer asks for it.
- **What the page gets.** The `paste` event with that text, as
  `text/plain`, whether or not anything there takes text; the page can
  read it while the event is dispatched and not after. The `beforeinput`
  and `input` of the edit carry it on the same terms.
- **A refused key.** The page hears the `keydown` first. One it cancels
  has no `paste` event and changes nothing. The text is by then with the
  renderer all the same: the browser does not wait for the page's answer.
- **A renderer taken over** gets the text of each paste made in it, no
  earlier one and none made elsewhere. On the clipboard it can put one
  text for each copy or cut the person makes in it, any text it likes, as
  a page may by cancelling the event. An answer later than 5 seconds is
  dropped, as it would replace what was copied elsewhere since; a cut
  answered so late takes nothing out.
- **What a page can write** is the `text/plain` of a `copy` or `cut` it
  cancels. Other kinds are dropped, and an empty text leaves the clipboard
  as it was. A cut it cancels takes nothing out.
- **No way in for a script.** `navigator.clipboard`, with its `read` and
  `readText`, does not exist, and nor does `document.execCommand`; when
  it comes, its `paste` gives nothing. A `ClipboardEvent` a script makes
  carries what the script put in it.
- **Frames.** The key, the event and the text go to the frame that has the
  focus. The page around it, and another frame, hear nothing of them, of
  the same site or of another; one of another site is in a renderer of
  its own, which alone is sent the text.
- **The focus of a frame.** Where it goes elsewhere in the page, by a press
  or a script, nothing in the frame's document stays focused: its element
  hears `blur` and `focusout`, then its window `blur`, and `activeElement`
  there is the body, which editors ask before they take the focus back. A
  window that loses the system's focus keeps its element.

## Escape

A prompt, a menu or a box of the browser's own that is open takes Escape
first, and the page does not hear it. Otherwise the page does, and a load
under way is stopped only by one the page left alone: the renderer says so
(`EscapeLeft`), of the view the key was pressed in. The Stop button does
not ask.

## Not here yet

- Undo and redo, the formatting keys and `document.execCommand`: Ctrl+B
  and Ctrl+Z are the page's to hear, and nothing more.
- The events of an input method's composition: its text goes in at once.
- Rich text in or out of the clipboard.
- Dragging what is selected, or a link or an image, to another place.
- What is selected inside a text control as `getSelection()` tells it in
  the reference browser.
- A press beside an image or a control at the end of a line comes to the
  end of the text before it, not after it.
- Text of several directions on a line: the arrows move in the order the
  text is written.

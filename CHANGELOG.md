# Changelog

## Unreleased

- VoiceOver speaks again what the app says: a typed character, a move in a field, a mode change, a message. Since accesskit_macos 0.27 its one live region was silent. A row is still said once, when you move to it.
- VoiceOver says the row sicompass opens on. It said it only after the first move.
- There can be 128 tabs. One more closes the one used longest ago, and the header and the screen reader say which. A tab in which a program runs is passed over, unless one runs in every other tab. Goto mode closes it at Enter, so Escape there loses nothing. An embedder that restores more calls `handlers::close_oldest_tabs`.
- A tab keeps its last 128 steps to undo. It was 1024.
- Escape out of an edit takes what was typed out of the undo history, also when the history is full and when something was undone just before. It stayed there. Escape without having typed keeps what can be redone.
- In a full history, a new row that its program saves itself is one step to undo. The app added a step of its own, whose undo took the file away.
- A file job that runs or waits keeps its step in a full history. A paste that waited for a cut did nothing once its step had been dropped.
- A program's row in the list may be empty until the user goes into it, so an app can start a program only then. A tab restored inside such a program, or opened with Ctrl+T, fetches its rows first, and Ctrl+F on the list of programs fetches those of every program that has none yet.
- Insert scroll mode: a field taller than the window can be edited. The text scrolls along with the caret, and the wheel scrolls it without moving the caret. `i` and `a` open it by themselves on such a field, and the header, the screen reader and the modes manual name it. The caret went off the bottom of the window.
- Ctrl+F in such a field scrolls to the match.
- Home, End, Shift+Home and Shift+End in a field go to the start and end of the line on screen. In a text that wraps they went to the start and end of the whole paragraph. Ctrl+Home and Ctrl+End are the whole text, as before.
- The text before and after a field wraps while you edit, and the lines break where they do outside insert mode. A label wider than the window pushed the field off the right side, and a nearly full line broke the field's first word in two.
- The line you type on says `search:` in every search. It was `switch tab:` in the tab switcher and `ext search:` in Ctrl+F.
- The timeline (`z`) has nothing on the line under the header. It named the parent of the list it was opened over.
- A word that no tab has shows an empty list in the tab switcher, and Enter then only closes it. It showed every tab, and Enter opened a new one.
- What was typed in the tab switcher and in paste mode stays when a program has news in the background, and the cursor stays on its row there and in the timeline.
- `m` in general mode shows or hides the meta of every list: the row a program marks with `<meta>` (plugin protocol 1.11) for what belongs to the whole list, such as its hash, its sync or a page size. It is hidden at first, and the choice is remembered through `HostHooks::read_meta_shown` and `write_meta_shown`. Pressed inside the meta it goes back to the top of the list, and where a list has none it says so.
- Meta mode, the list of keys, moved from `m` to Ctrl+M.
- Ctrl+Shift+M opens the modes manual, one line for each mode, on the mode you were in. It works while you type too. An embedder names the modes it has in `AppRenderer::modes_manual`.
- A list that holds only its meta shows the `i` row, like an empty list.
- Trash mode, for a program that shows the system trash (the file browser, with plugin protocol 1.10). `r` reverts the row the cursor is on, or all checked rows, Delete asks before it deletes for good, and Escape goes back to the folder and the row it was opened from. Keys that would change a file say why they do nothing there.
- What a program says about work it did in the background, together with a refresh of its list, stays in the header. The refresh cleared it at once.
- The question before a tab closes counts its own rows in the header, `list: 1/2`.
- `v` in general mode opens visual mode, in a program that offers it: every row of the list gets a checkbox, and one action (edit, delete, cut, copy, paste) works on all checked rows, as one undo step. Enter checks a row, Shift+Up and Shift+Down check as you move, Ctrl+A checks all the rows shown, in the search too.
- Files are copied, cut, deleted and restored in the background, with the progress in the header. Ctrl+Z on a running job stops it and puts everything back.
- `g` in general mode opens goto mode: a new tab on the list of programs, to search and walk through with Right and Left. Enter puts the tab inside the row you are on, or on it when it has nothing inside, and Escape closes the tab again. The tab it was opened from, with a session running in it, stays as it is.
- Two tabs that are both in the settings each keep their own place there.
- Ctrl+Shift+V opens paste mode, which lists the last 32 things cut or copied, in general mode and in insert mode. Typing narrows them down, Enter pastes one the way Ctrl+V does, and Delete or Ctrl+D takes one out. Every row holds the whole text. Passwords never go in. An embedder that gives a folder (`HostHooks::buffers_dir`) has them back at the next start.
- Two files of the same name can be cut one after the other. The second one took the place of the first.
- Ctrl+Z in a field no longer crashes when the edit is the first thing done in the tab.
- A tab key pressed in the list Ctrl+: opens over a chat message no longer sends the message.
- A copied line that starts with `>` is not said as "current" in a list of buttons.
- Ctrl+F lists what it finds under the folder it is in: a folder, everything in it, then the next folder. What it found deeper down came after all the rows that were already loaded, so in the file browser the contents of Documents were far below Documents.
- Left inside Ctrl+F lands on the folder it came out of, also when the search had put rows above it.
- The keys are as fast in a list of 100,000 rows as in a short one. Up, Down, Page Up, Page Down, Home and End no longer build the whole list again, only the rows near the screen are measured and drawn, and what runs every frame no longer goes through the whole tree.
- Scroll mode and its search are as fast in a long list as in a short one. Where each row is and what the search found are kept from frame to frame, and only the rows on screen are drawn.
- Scroll mode opens at once. It loaded the folders below first, for up to half a second. Now they come in while the page is being read, and what is on screen stays where it is.
- Simple search (`f`) no longer builds the list again when it opens, at every letter and when it closes. A long list is searched by several cores.
- The field you type in has a border round it, like the cursor's row in general mode, in the blue of a link. It was a filled block in the selection colour.
- Inputs, links and buttons are one blue: the text of a link, the background of a button, the border round the field you type in, and the link, button or picture element mode is on. It is the lighter blue links had in 0.2.13. The text on a button is black in the dark scheme and white in the light one.
- The mark at the start of a row is said, and shown in braille, by its letters. The arrow right is `ra` in front of them (`ra l` where it was `arrow right l`), and the dash is left out (`i` where it was `dash i`, and only the text where it was `dash`). An empty row says "blank".
- The arrow before the name of the parent is said, and shown in braille, as `la` where it was `arrow left`.
- Keys that said nothing in insert mode now speak. Up and Down say the line the caret lands on. Shift+Up, Shift+Down, Shift+Home and Shift+End say what they passed over. Delete says the character it took, and Backspace and Delete on a selection say what went. A password field says a `*` for each character.
- On a Linux desktop that lets Orca hear the keyboard, the field you type in is a real text field to Orca, with its text, lines, cursor and selection. Orca's echo by character, word and sentence works, where only echo by key did. Orca says the moves and deletes in the field too, by its own rules, and the app no longer says them there. A hidden password is never handed over.
- The field you type in is a real text field to NVDA as well, while NVDA runs. Another screen reader on Windows gets what it got before.
- A key typed in insert mode is always heard, whatever the screen reader's echo is set to. The app asks Orca which keys it says, reads it from NVDA's configuration, and says the ones they leave out. With VoiceOver it says every character, and the character, word or line a move goes to or over. In Orca the key is spoken only, and braille keeps showing the field. The two searches that are typed over a text (in scroll mode and in a field) do the same, where Orca with key echo off left them silent.
- With NVDA's "speak typed characters" off (NVDA+2), the app says no typed key either, a password's `*` included. It said every key that NVDA left out. A paste is still said.
- Opening a field says what is in the input, and no longer the rest of its row.

## 0.2.13

Needs sicompass-sdk 0.9.21 (plugin protocol 1.8).

- Enter on a Ctrl+F result reaches the file on Windows. The file browser gives a Windows path there (`C:\Users\...`), and the renderer split a result only at `/`, so it went nowhere. A drive or network path now splits at `\` as well, and a file at the top of a drive keeps its drive.
- The tests compile on Windows.

## 0.2.12

Needs sicompass-sdk 0.9.21 (plugin protocol 1.8).

- The "update available" banner no longer stops Enter, the colon commands and the refresh. It was kept as an error, which every key reads as a program refusing, so Enter stayed in insert mode and a file browser command such as show/hide properties changed nothing until the next refresh, on a computer with an update waiting. The banner has a slot of its own, `notice_message`, shown in the header while there is no error and spoken once.
- A colon command ignores an error left over from an earlier key. A command a program refuses, and an application that cannot open a file, now say why in the header instead of closing in silence.
- Ctrl+R refreshes like F5, in every mode F5 works in. On a Mac keyboard F5 is a system key that never reaches the window.

## 0.2.11

Needs sicompass-sdk 0.9.20 (plugin protocol 1.8).

- Tab in insert mode puts in four spaces, in every field. With several lines selected it indents each of them. Shift+Tab takes up to four spaces, or one tab character, off the line or the selected lines, and Backspace in the spaces that start a line goes back to the previous multiple of four. A password field takes no Tab. Tab used to open a search of the list here, a leftover from before search moved to f.
- Ctrl+: in insert mode opens one list to search from the field you are typing in. It lists what the program completes a line with (Claude's skills and earlier prompts, the terminal's programs and earlier commands), the program's commands where `:` has a palette of them, and the other lines of the list. Enter puts a word in place of the word at the caret, a line in place of the text, a list line in at the caret, or saves the field and runs a command. Escape gives the field back as it was. `completions()` is asked of every provider for it, not only one with a prompt.
- The beginner's manual has two more lines, for Tab and for Ctrl+: in insert mode.
- Ctrl+: in insert mode lists first what the program can do with the text you highlighted (`field_actions`), such as the word processor's bold. Enter changes the field and you keep typing.
- In a list of formatted rows, insert mode shows the text only, never the tags. The program merges what you typed into its own markup.
- A plugin's canvas can draw text in the computer's own fonts, bold, italic and underlined (`CanvasOp::StyledText`).
- `i` slants its text in a list, and CSS `font-style` works. A span's background and colour show inside an input.
- The rows Ctrl+: lists keep their first word, which used to be taken for the row's marks.
- Enter picks a radio choice and ticks a checkbox in an editor again. Since 0.2.10 Enter did nothing anywhere in an editor.

## 0.2.10

- The text editor's line numbers setting numbers the text editor's lines only. Another editor's lines, such as the spreadsheet's cells, have no number in their list prefix.

## 0.2.9

Needs sicompass-sdk 0.9.19.

- A dashboard can have thin lines. A plugin names them (`dashboard_rules`, protocol 1.7) and the window draws them 1 px thick along the cell edges, over the cell fills and under the text, for a table's borders.
- Enter does nothing in the general mode of an editor, such as the text editor and the spreadsheet. It used to add a line, which people took for a slip of the key. Ctrl+A adds one.

## 0.2.8

- The window draws only when something changed: a key, the mouse, a program's news, something moving, the caret blinking, and at least once a second. In between it sleeps until input comes, so an idle window uses next to no processor time. While anything happens it keeps 60 frames a second, and a dashboard or a game draws every frame as before.

## 0.2.7

Needs sicompass-sdk 0.9.18.

- CSS motion in styled lists: `@keyframes`, `animation` and `transition`, with
  `opacity` and `transform` (translate, scale and rotate). Only paint changes, so
  the layout and what a screen reader reads stay put. Moving parts are drawn in
  layers clipped to the list.
- A reduce motion setting (`reduceMotion`), shared like the other accessibility
  settings. It holds every animation still.
- Canvas dashboards, for games from plugins. An interactive provider that answers
  `canvas_spec` is drawn as a canvas instead of a grid of cells: sprites (turned,
  tinted, mirrored), rounded rectangles, lines and text, letterboxed or filling the
  window. Keys reach it going down (with the repeat flag) and coming up, the mouse
  in the canvas's own units, and a window that loses focus lets go of every key.
  Ctrl+C twice leaves, and a slow frame keeps the last one on screen.
- Sound for a canvas: clips mixed in software on one stream, 16 voices with gain
  and pan, so a game can be played by ear. It stays silent where there is no audio
  device.
- A screen reader finds the canvas's description, and what the game says is
  announced.

## 0.2.6

- The window controls (minimize, maximize and close) are as tall as the header line
  and grow and shrink with the font scale. They used to be a fixed size, so at a
  small scale they hung below the header, most visibly at the top left on macOS.

## 0.2.5

Needs sicompass-sdk 0.9.17.

- The mouse, a touchpad and a touch screen work everywhere. A click uses a line at
  once, as Enter or Right would: it ticks a checkbox, presses a button, follows a
  link, opens a folder, or starts editing a field with the caret where you clicked.
  A click on one of several links or buttons on a line uses that one.
- A click on the line above the list goes back. A right click, or a click beside
  the list, is Escape.
- A swipe with the right mouse button held goes back (left) or inside (right). So do
  the mouse's side buttons, two fingers sideways on a touchpad (once a swipe), and a
  finger on a touch screen.
- The wheel moves the selection a line a notch. In scroll mode it scrolls the page.
- In a text field a drag selects, Shift and a click grows the selection, and a
  double click keeps what you typed. A click on another line keeps it and goes on
  from there, and a click beside the list throws it away.
- On a touch screen a tap is a click, a finger dragged up or down moves through the
  list, and in a field a long press selects a word and a double tap keeps the text.
- A program in the interactive dashboard, such as the terminal, gets the left
  button, the middle one and the wheel. A click on the line at the top leaves it.
- The cursor is a hand over what a click uses and a text beam over a field.
- A screen reader's or voice control's activate does what a click does, and the
  selected line reports where it is drawn, so a screen magnifier follows the
  selection and the caret.
- The window's drag strip ends at the header line, so it never takes a click meant
  for the line below it.
- The beginner's manual has a line about the mouse, in all four languages.

## 0.2.4

Needs sicompass-sdk 0.9.16.

- Ctrl+Left and Ctrl+Right move by word in every text: fields, searches, the colon
  prompts. Ctrl+Backspace and Ctrl+Delete delete a word, Ctrl+Shift+Left and
  Ctrl+Shift+Right select by word, and each says the word. A password field jumps to
  its ends, so no word is given away.
- Ctrl+Home and Ctrl+End are the start and end of the whole text in a field, with
  Shift to select. In a search or a colon prompt they take the list's first and last
  item, as before.
- Home and End in element mode go to the start and end of the line the selected
  target is on, in any grid, and Ctrl+Home and Ctrl+End to the first and last
  target. In the big picture view they go to the first and last picture.
- Meta, the timeline and the tab switcher have Home and End, and general mode has
  Ctrl+Home and Ctrl+End.
- Typing in meta mode filters its hints, like the tab switcher's tabs.
- The text vertex buffers start at 2 MiB and grow when a frame needs more, so host
  memory mapped for the GPU drops from 87 MB to 27 MB at 1080p. A blank texel row
  under each glyph removes the dash that was drawn on the list prefix's right arrow
  at font scale 1.25.
- The search inside a field moved the cursor through the element's text instead of
  the query with Left and Right, and Backspace in simple search deleted one character
  of a selection. Both are fixed.

## 0.2.3

Needs sicompass-sdk 0.9.15.

- The second colon writes a line for a session's prompt. A provider that lists
  `compose` (the terminal and Claude do) gets second command mode: the programs
  or skills first, then what was run or sent before, Tab completes at the caret,
  and Enter puts the line in the prompt and edits it there. It replaces Ctrl+:
  and the history under the terminal's input. Every colon layer counts its
  colons: the shell, Claude's session list and a session are all first command
  mode, and "session mode" is gone.
- Ctrl+F reaches below what the user opened: a provider's own walk runs on its
  thread and its rows join the list as they arrive.
- PgUp and PgDn move one screen in every mode with the cursor at the same height,
  and they and Home and End speak.
- A row with several links, buttons, pictures or videos starts with an arrow right,
  and Right on it enters element mode.
- The cursor's row and its target are marked with CSS outline, and scroll mode
  indents each level under its parent's text.
- The beginner's manual says Tab opens it again, is announced as its own mode, and
  stays put while a provider refreshes. The `t` list keeps its order across a
  restart.

## 0.2.2

Needs sicompass-sdk 0.9.13.

- Pictures, grids and video in a row. `boxes.rs` lays out CSS grid and flex with
  taffy, a row can hold several pictures or a video, and `video.rs` plays a
  `<video>` in the window through a decoder the embedder registers. Enter pauses
  and resumes it. One layout pass serves every list (`layout.rs`), real CSS
  styles them (`style.rs`: selectors, cascade, `user.css`), and every background
  is rounded by default.
- In element mode (`i` or `a`) moves between a row's pictures, links and buttons.
  Enter activates and says which one it used, and Enter or `d` on a picture opens
  a big view.
- Links are a dash `l`, followed with Enter, and Right does nothing on one. The
  page that opens shows the followed link on its parent line. Links and buttons
  stand out in every row, and the cursor's row is a rounded border.
- List prefixes are Bootstrap icons: an arrow right and a dash followed by their
  letters, and a back arrow on the parent line. A row holding a video says `v`.
- Checkboxes and radio choices change with Enter whatever they hold, and `i` or
  `a` reach a link or button in them. Their prefix says what they hold (`-cl`,
  `-rcb`), they keep it when selected, and they draw their box in a row of boxes.
- Line numbers for a file (`AppRenderer::line_numbers`: none, absolute, relative)
  in a right-aligned column at the end of the list prefix.
- F is the search and Tab opens the beginner's manual, in four languages.
- Scroll mode shows only content, with deeper levels indented.
- Speech, confirmed with Orca: moves between similar rows are spoken, a typed key
  is said once, a search key is said in front of its row, and a paste is said.
- Fixed: Ctrl+F results no longer run over the last letter of the prefix, and tabs
  restore by folder name instead of saved row numbers.
- Intel macs are not built any more.

## 0.2.1

Needs sicompass-sdk 0.9.6 (plugin protocol 1.2).

- Scroll mode fetches the levels the user has not opened, breadth first and
  capped (4 levels, 5000 rows, 500 ms). It skips links, meta, session views and
  providers that opt out (`Provider::allows_scroll_prefetch`). S works in an
  editor too.
- An edit the provider refuses with a reason stays open and shows the reason in
  the header, instead of showing as saved. That covers a refused create, delete,
  rename, paste or save. Keys that open a row (Ctrl+A, Ctrl+I, i, a) ask the
  provider first (`cannot_add_here`).
- A button that opens a session lands on its prompt row, and a session with no
  name takes its name from its first prompt.
- Launcher mode (`launcher_window`): Escape in General dismisses the window, and
  there are no tabs, undo, redo or timeline keys. `DELTA_MS` is public, so an
  embedder can use the same double-tap window.
- One machine-wide accessibility object, shared with the greeter, and a screen
  reader the greeter can start. Checkboxes and radios work in launcher mode.
- Screen readers: Orca is ready when it reports READY=1, it starts in its own
  session, a newly started Orca is handed the focused row, a late screen reader
  hears cursor moves, and its quitting is reported.
- Password rows have the password role only while a password is typed, and the
  embedder can reveal the password being typed (`password_revealed`). The window
  is named after the app.
- Provider errors stay on screen.

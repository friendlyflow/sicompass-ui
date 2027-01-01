# Keyboard-hint labels — English (source/fallback). Each entry preserves the
# chord prefix from the source SHORTCUTS table; non-English locales also
# keep the chord literal (keys names don't translate) and only swap the verb.

hint-esc-back = Esc    Back
hint-esc-close = Esc    Close
hint-esc-folders = Esc    Folders

hint-up-previous = Up     Previous
hint-up-prev-match = Up     Prev match

hint-down-next = Down   Next
hint-down-next-match = Down   Next match

hint-right-open = Right  Open
hint-right-navigate = Right  Navigate
hint-right-cursor-right = Right  Cursor right

hint-left-back = Left   Back
hint-left-navigate = Left   Navigate
hint-left-cursor-left = Left   Cursor left

hint-pgup-page-up = PgUp   Page up
hint-pgdn-page-dn = PgDn   Page dn

hint-home-first = Home   First
hint-end-last = End    Last

hint-shift-up-select-up = Shift+Up Select up
hint-shift-down-select-dn = Shift+Down Select dn
hint-shift-left-select-left = Shift+Left Select left
hint-shift-right-select-right = Shift+Right Select right
hint-shift-home-sel-start = Shift+Home Sel. start
hint-shift-end-sel-end = Shift+End  Sel. end

hint-ctrl-home-first-item = Ctrl+Home First item
hint-ctrl-end-last-item = Ctrl+End  Last item
hint-ctrl-home-text-start = Ctrl+Home Text start
hint-ctrl-end-text-end = Ctrl+End  Text end
hint-home-row-start = Home   Row start
hint-end-row-end = End    Row end
hint-ctrl-left-word-left = Ctrl+Left Word left
hint-ctrl-right-word-right = Ctrl+Right Word right
hint-ctrl-bspc-delete-word = Ctrl+Bspc Delete word
hint-ctrl-del-delete-word-fwd = Ctrl+Del Delete word fwd

hint-enter-activate = Enter  Activate
hint-enter-toggle = Enter  Toggle
hint-enter-confirm = Enter  Confirm
hint-enter-execute = Enter  Execute
hint-enter-open = Enter  Open
hint-enter-follow-link = Enter  Follow link
hint-enter-go-to-element = Enter  Go to element
hint-enter-go-there = Enter  Go there
hint-enter-go-to-match = Enter  Go to match

hint-f-search = F      Search
hint-tab-manual = Tab    Manual
hint-tab-indent = Tab    Indent
hint-shift-tab-unindent = Shift+Tab Unindent
hint-ctrl-command = Ctrl+:  Command

hint-bspc-backspace = Bspc   Backspace
hint-del-delete = Del    Delete
hint-del-delete-fwd = Del    Delete fwd
hint-f5-refresh = F5     Refresh
hint-ctrl-r-refresh = Ctrl+R Refresh

hint-m-show-meta = M      Show meta
hint-m-hide-meta = M      Hide meta
hint-ctrl-m-meta-mode = Ctrl+M Meta mode
hint-ctrl-shift-m-modes-manual = Ctrl+Shift+M Modes manual
hint-z-timeline = Z      Timeline
hint-b-bookmark = b      Bookmark
hint-i-edit = I      Edit
hint-i-edit-input = I      Edit input
hint-a-append = A      Append
hint-d-dashboard = D      Dashboard
hint-s-scroll = S      Scroll
hint-command = :      Command
hint-shell = :      Shell
hint-claude = :      Claude
hint-repository = :      Repository

hint-ctrl-a-insert-after = Ctrl+A Insert after
hint-ctrl-a-select-all = Ctrl+A Select all
hint-ctrl-c-copy = Ctrl+C Copy
hint-ctrl-shift-c-copy-url-value = Ctrl+Shift+C Copy URL/value
hint-ctrl-d-delete = Ctrl+D Delete
hint-ctrl-enter-newline = Ctrl+Enter Newline
hint-ctrl-f-extended-search = Ctrl+F Extended search
hint-ctrl-i-insert-before = Ctrl+I Insert before
hint-ctrl-o-open = Ctrl+O Open
hint-ctrl-s-save = Ctrl+S Save
hint-ctrl-shift-a-insert-after = Ctrl+Shift+A Insert after
hint-ctrl-shift-i-insert-before = Ctrl+Shift+I Insert before
hint-ctrl-shift-s-save-as = Ctrl+Shift+S Save as
hint-ctrl-shift-tab-prev-tab = Ctrl+Shift+Tab Prev tab
hint-ctrl-shift-z-redo = Ctrl+Shift+Z Redo
hint-ctrl-t-new-tab = Ctrl+T New tab
hint-ctrl-tab-next-tab = Ctrl+Tab Next tab
hint-t-switch-tab = t      Switch tab
hint-g-goto = g      Goto
hint-v-visual-mode = v      Visual mode
hint-r-revert = r      Revert
hint-enter-switch = Enter  Switch
hint-ctrl-u-install-update = Ctrl+U Install update
hint-ctrl-v-paste = Ctrl+V Paste
hint-ctrl-shift-v-paste-mode = Ctrl+Shift+V Paste mode
hint-enter-paste = Enter  Paste
hint-del-remove-buffer = Del    Remove buffer
hint-ctrl-d-remove-buffer = Ctrl+D Remove buffer
hint-ctrl-shift-t-close-tab = Ctrl+Shift+T Close tab
hint-ctrl-w-where-am-i = Ctrl+W Where am I
hint-del-close-tab = Del    Close tab
hint-ctrl-d-close-tab = Ctrl+D Close tab
hint-ctrl-x-cut = Ctrl+X Cut
hint-ctrl-z-undo = Ctrl+Z Undo

# Coordinate (input-mode) display names — spoken by the screen reader on
# every mode switch and shown in the header status line.
mode-general = general mode
mode-insert = insert mode
mode-insert-scroll = insert scroll mode
mode-normal = normal mode
mode-visual = visual mode
mode-search = search mode
mode-extended-search = extended search mode
mode-command = command mode
mode-first-command = first command mode
mode-second-command = second command mode
mode-controls = controls mode
mode-scroll = scroll mode
mode-scroll-search = scroll search mode
mode-input-search = input search mode
mode-dashboard = dashboard mode
canvas-leave-hint = press Ctrl+C twice to leave
mode-meta = meta mode
mode-timeline = timeline mode
mode-manual = beginner's manual mode
mode-modes-manual = modes manual mode
mode-tab-switcher = tab switcher mode
mode-paste = paste mode
mode-goto = goto mode
mode-trash = trash mode
mode-confirm = confirm mode
mode-confirm-close-tab = confirm close tab mode

# Screen-reader announcements composed at runtime. Parameters:
#   $idx, $total — 1-based position and tab count
#   $label       — translated provider name of the active tab
speak-tab-change = tab { $idx }/{ $total }: { $label }
# Spoken in the newly selected language when the UI language changes, so the
# screen reader switches voice even if the focused control's text is unchanged.
speak-language-change = Language changed
speak-indent = Indent
speak-unindent = Unindent
speak-no-indent = No indent to take off
speak-nothing-to-pick = Nothing to pick from here

# Close-tab confirmation (the question above the buttons, also spoken) and its
# buttons. $name is the tab's breadcrumb. The -unnamed variants are used when
# the tab has no breadcrumb.
confirm-close-tab-prompt = Close tab "{ $name }"? This cannot be undone.
confirm-close-tab-prompt-unnamed = Close this tab? This cannot be undone.
confirm-close-tab-prompt-busy = RUNNING PROGRAM in tab "{ $name }". Closing it kills the program. This cannot be undone.
confirm-close-tab-prompt-busy-unnamed = RUNNING PROGRAM in this tab. Closing it kills the program. This cannot be undone.
confirm-close-tab-close = Close tab
confirm-close-tab-kill = Close tab and kill process
confirm-close-tab-cancel = Cancel
# First row of the t tab switcher, opens a new tab.
tab-switcher-new-tab = new tab
# $count is the most tabs there can be, $name the breadcrumb of the closed one.
tabs-oldest-closed = There can be { $count } tabs, so the oldest was closed: { $name }
# The cut and copy buffers (Ctrl+Shift+V): the one row of an empty list, the mark after
# something that was cut, and what is said when Ctrl+V pastes nothing in this list.
buffers-none = (no buffers)
buffers-cut = (cut)
buffers-ready = Ready to paste with Ctrl+V

# Visual mode (v): checkboxes on the rows of a list, and one action for the checked ones.
visual-count = { $count } checked
visual-checked = checked
visual-unchecked = unchecked
visual-nothing-checked = Nothing is checked
visual-rows = { $count } rows: { $names }
visual-failed = { $failed } of { $total } failed. { $first }
visual-failed-why-unknown = { $name }: it was refused
visual-same-name = Two rows would be called { $name }
visual-empty-name = A name cannot be empty
visual-delete = delete { $what }
visual-cut = cut { $what }
visual-paste = paste { $what }
visual-edit = edit { $what }
job-copying = copying { $done } of { $total }
job-cutting = cutting { $done } of { $total }
job-deleting = deleting { $done } of { $total }
job-restoring = putting back { $done } of { $total }
job-finished = finished
cut-no-folder = Cut: there is no place to keep the files
file-failed-delete = could not delete { $name }: { $err }
file-failed-cut = could not cut { $name }: { $err }
file-failed-paste = could not paste { $name }: { $err }
file-failed-restore = could not put back { $name }: { $err }
file-refused-permission = permission denied
file-refused-missing = it is not there
file-refused-exists = there is one with that name already
file-refused-into-itself = a folder cannot be copied into itself
file-refused-no-space = the disk is full

# Trash mode: the question before a file is deleted for good, and what is refused.
confirm-no = no
confirm-yes = yes
trash-ask-delete-one = Delete { $name } for good? This cannot be undone.
trash-ask-delete-many = Delete { $count } files for good? This cannot be undone.
trash-ask-empty = Empty the trash? That deletes { $what } for good. This cannot be undone.
trash-is-empty = the trash is empty
trash-refused = a file in the trash can be looked at, copied, reverted or deleted, not changed
trash-delete-inside = delete the whole folder from the trash list
trash-no-file = { $name } is not in the trash any more
hint-c-controls = c      Controls
hint-compose = :      Compose
hint-tab-complete = Tab    Complete
hint-enter-fill-input = Enter  Fill input
speech-blank-line = blank
escape-command-mode-first = press Escape to leave { $mode } first
placeholder-needs-name = type a name first, a name ending in a colon can hold others

# In element mode
mode-in-element = in element mode
hint-right-in-element = Right  In element
hint-enter-use-first = Enter  Use first
hint-esc-leave-element = Esc    Leave element
hint-right-next-target = Right  Next target
hint-left-previous-target = Left   Previous target
hint-up-line-above = Up     Line above
hint-down-line-below = Down   Line below
hint-d-view-image = D      View image
hint-enter-view-image = Enter  View image
hint-right-next-image = Right  Next image
hint-left-previous-image = Left   Previous image
hint-home-first-image = Home   First image
hint-end-last-image = End    Last image
target-link = link
target-image = image
target-button = button
target-position = { $kind } { $n } of { $total }, { $name }
target-followed = followed link, { $name }
target-pressed = pressed button, { $name }
targets-links = { $count ->
    [one] 1 link
   *[other] { $count } links
}
targets-images = { $count ->
    [one] 1 image
   *[other] { $count } images
}
targets-buttons = { $count ->
    [one] 1 button
   *[other] { $count } buttons
}
target-video = video
targets-videos = { $count ->
    [one] 1 video
   *[other] { $count } videos
}

hint-enter-pause = Enter  Pause
video-playing = playing
video-paused = paused
video-unavailable = This version of Sicompass cannot play video
video-keeps-screen-on = Playing a video

search-no-matches = no matches
search-no-matches-yet = no matches yet, still searching
search-searching = searching
search-stopped-at-limit = stopped at the limit
search-finished = search finished, { $count ->
    [one] 1 item
   *[other] { $count } items
}
search-finished-at-limit = search stopped at the limit, { $count ->
    [one] 1 item
   *[other] { $count } items
}

# The beginner's manual (Tab): one line each, read in order.
manual-01 = Beginner's manual. Press the Down arrow key now to hear the next line, and the Up arrow key to go back one line. Escape leaves the manual, and Tab opens it again.
manual-02 = Everything in Sicompass is a list, and you are in one now. Each line is one element, and your screen reader reads the line you are on. Read this manual from top to bottom.
manual-03 = Home jumps to the first line of a list and End to the last. PgDn and PgUp move a page at a time.
manual-04 = Right goes into a line that starts with a right arrow, said as ra. Left goes back out. The line above the list names the place you are in, and when you arrive there you hear la, for left arrow, and that name.
manual-05 = Press Home twice to reach the very top, where all your programs are listed. Open one, such as the file browser, notes or the store, with Right.
manual-06 = Every line starts with a mark. A right arrow, said as ra, means there is more inside. A dash means there is nothing inside, and is not said. The letters after it say what kind of element it is, and the next lines go through them.
manual-07 = A dash with no letter is plain text, and only the text is said. You can read it and that is all.
manual-08 = i is an input, a line of text you can change. Press i to start typing, or a to type at the end. Enter keeps what you typed, and Escape throws it away.
manual-09 = c is a checkbox. Press Enter to tick it or untick it. A letter after the c says what it holds, such as l for a link and b for a button. Press Right to reach it.
manual-10 = R is a group of choices, and r is one choice in it. Press Right to go into the group, move to a choice and press Enter. Only one can be picked. A letter after the r says what a choice holds, the same way. Press Right to reach it.
manual-11 = b is a button. Press Enter to run it. Sicompass tells you which button it was.
manual-12 = l is a link. Press Enter to follow it, and Left to come back. Right does nothing on a link. The line above the new list shows which link you followed.
manual-13 = A line can hold several links, buttons, pictures or videos, and then it starts with a right arrow. Enter uses the first of them. Press Right to move between them with the four arrows, Enter to use the one you are on, and Escape to leave.
manual-14 = p is a picture. Press Enter to see it big, and Escape to come back. v is a video. Press Enter to play it, and Enter again to pause it.
manual-15 = Now the modes. A mode is what the keys do at the moment, and the header at the top says which one you are in. Most of the time you are in general mode, where you move around and press Enter.
manual-16 = Insert mode: you enter it with i or a on an input. You type, Enter keeps the text, and Escape goes back to general mode. Ctrl+Left and Ctrl+Right move a word at a time, and Ctrl+Backspace deletes a word.
manual-17 = Home and End in insert mode go to the start and end of the line you see, and Ctrl+Home and Ctrl+End to the start and end of the whole text. A text taller than the window scrolls along as you move, and the header then says insert scroll mode.
manual-18 = Tab in insert mode puts in four spaces, and Shift+Tab or Backspace takes them out again. With several lines selected, Tab and Shift+Tab move them all. Sicompass says indent or unindent.
manual-19 = Search mode: press f in general mode and type to narrow the list down. Enter goes to the match and Escape cancels. Ctrl+F searches everything below you, and tells you when a long search is done.
manual-20 = Command mode: press the colon key for the commands of the line you are on, such as open with. In the terminal and Claude it starts a session, and a second colon lets you write a line. Tab completes it, and Enter puts it in the input.
manual-21 = Ctrl+colon in insert mode opens a list to search while you type: what the program can do with the text you selected, such as make it bold, what it can complete, its commands and the other lines around you. Enter puts what you pick in the input, or runs the command, and Escape goes back to your text.
manual-22 = Scroll mode: press s to read a long list as one page. PgUp, PgDn, Home and End move through it, and Escape leaves.
manual-23 = Element mode: press Right on a line with several links, buttons, pictures or videos. The arrows move between them, Home and End go to the start and end of a row, and Ctrl+Home and Ctrl+End to the first and last. On a line with an arrow right, Right on the last one goes inside it.
manual-24 = Meta mode: press Ctrl+M to see every key that works on the line you are on, and type to narrow them down. Timeline mode: press z to see what you did. Ctrl+Z undoes and Ctrl+Shift+Z redoes.
manual-25 = m in general mode shows or hides the meta of a list. A list in notes, project management, a spreadsheet, a document or an ff file has one at its top, with what belongs to the whole list, such as its settings and its sync. Sicompass says meta shown or meta hidden. Press m inside the meta to go back to the top of the list.
manual-26 = Modes manual mode: press Ctrl+Shift+M to read what every mode is for, a line to a mode, also while you are typing. You start on the mode you are in, and Escape goes back to what you were doing.
manual-27 = Beginner's manual mode is this list. Escape always takes you back to general mode, and Tab opens the manual again.
manual-28 = Tab switcher mode keeps several places open at once. Press t to open the switcher and pick one with Enter, or press Ctrl+T to open a new place.
manual-29 = Goto mode: press g in general mode to go anywhere without losing your place. It opens a new tab on the list of your programs. Type to narrow it down, go in with Right and out with Left, and press Enter where you want to be. Escape closes the new tab again.
manual-30 = Ctrl+C copies the line you are on, Ctrl+Shift+C copies a link or a value, and Ctrl+V pastes. Ctrl+Shift+V lists the last 32 things you cut or copied, also while you are typing, and Enter pastes the one you pick. Ctrl+W tells you where you are.
manual-31 = Visual mode: press v in general mode to do one thing to many rows, in the file browser and the text editor. Every row gets a checkbox, and the row you are on is checked. Enter checks a row, Shift with Up or Down checks as you move, Ctrl+A checks all, and f searches. Then i or a edits all checked rows at once, and Delete, Ctrl+X and Ctrl+C work on all of them. Escape stops.
manual-32 = Mouse: a click uses a line at once, as Enter or Right would. A click on the line above the list goes back, and a right click or a click beside the list is Escape. A touch screen works the same way, and the tutorial explains both.
manual-33 = A screen reader reads every line you land on. If you are lost, press Escape, or press Home twice to start again from the top.
manual-34 = Next, open the tutorial from the list of programs. It lets you try every element in this manual. The settings program changes the font size and the colours.

# The modes manual (Ctrl+Shift+M): what each mode is for, a line to a mode.
modes-manual-general = General mode: where you are most of the time. You move through lists with the arrows, and Enter uses the line you are on. Escape always leads back here in the end.
modes-manual-insert = Insert mode: you type in a line. Press i on an input to start typing, or a to type at its end. Enter keeps the text and Escape throws it away.
modes-manual-insert-scroll = Insert scroll mode: you type in a text taller than the window. i and a open it by themselves on a long input. Up, Down, PgUp and PgDn move through the text and it scrolls along. Enter keeps the text and Escape throws it away.
modes-manual-search = Search mode: press f and type to narrow down the list you are in. Enter goes to the match and Escape cancels.
modes-manual-extended-search = Extended search mode: press Ctrl+F and type to search everything below you, not only this list. Each match says where it is. Enter goes there and Escape cancels.
modes-manual-input-search = Input search mode: press Ctrl+F in insert mode to search inside the text you are typing. Escape goes back to typing where you were.
modes-manual-scroll = Scroll mode: press s to read the list and everything in it as one page. Up, Down, PgUp and PgDn move the page, Enter goes to a line and Escape leaves.
modes-manual-scroll-search = Scroll search mode: press Ctrl+F in scroll mode to find a word on the page. Up and Down go from match to match, and Enter goes to the line.
modes-manual-in-element = In element mode: press Right on a line that holds several links, buttons, pictures or videos. The arrows move between them, Enter uses one and Escape leaves.
modes-manual-visual = Visual mode: press v in the file browser or the text editor to do one thing to many rows at once. Enter checks a row, and the next action works on all checked rows. Escape stops.
modes-manual-command = Command mode: press the colon key for what can be done with the line you are on, such as open with. Type to narrow the commands down. Enter runs one and Escape cancels.
modes-manual-first-command = First command mode: press the colon key once in the terminal, Claude or the Git client. You are then inside a session or a repository, and only Escape leaves it.
modes-manual-second-command = Second command mode: press the colon key again inside a session to write a line for it. Tab completes the line and Enter puts it in the input. In a repository it lists the commands.
modes-manual-goto = Goto mode: press g to go anywhere in a new tab, without losing your place. Type to narrow down, go in with Right, and press Enter where you want to be. Escape closes the tab again.
modes-manual-tab-switcher = Tab switcher mode: press t to see your open tabs, the one you used last first. There can be 128 of them, and one more closes the one you used longest ago, or the next one when a program runs in it. Type to narrow them down. Enter goes to a tab and Escape stays where you were.
modes-manual-paste = Paste mode: press Ctrl+Shift+V for the last 32 things you cut or copied, also while you are typing. Enter pastes the one you pick and Escape pastes nothing.
modes-manual-trash = Trash mode: run the colon command trash mode in the file browser to see what you deleted. Press r to put a file back. Delete removes it for good, after a question. Escape leaves.
modes-manual-timeline = Timeline mode: press z to read the last 128 things you did in this tab, in order. You cannot change anything here. Escape leaves, and then Ctrl+Z undoes and Ctrl+Shift+Z redoes.
modes-manual-dashboard = Dashboard mode: press d for the big view of a program that has one, such as a picture, a board or a game. Escape leaves a picture. In the others every key goes to the program, and Ctrl+C twice in a row leaves.
modes-manual-controls = Controls mode: press c to minimize, maximize or close the window. Enter does what you pick and Escape cancels.
modes-manual-confirm = Confirm mode: Sicompass asks before it does something that cannot be undone. Choose no or yes with Up and Down, and press Enter. Escape means no.
modes-manual-confirm-close-tab = Confirm close tab mode: Sicompass asks before it closes a tab, after Ctrl+Shift+T. Enter does what the line you are on says and Escape keeps the tab.
modes-manual-manual = Beginner's manual mode: press Tab to read how Sicompass works, from the top with Down. Escape leaves.
modes-manual-meta = Meta mode: press Ctrl+M to see every key that works on the line you are on. Type to narrow them down, and press Escape to leave. The m key alone shows or hides the meta of a list.
modes-manual-modes-manual = Modes manual mode: this list, which Ctrl+Shift+M opens. Escape goes back to what you were doing.

# What m says, which shows and hides the meta of a list.
meta-shown = meta shown
meta-hidden = meta hidden
meta-none = no meta here

# Native UI in PythRust

Use `import ui` in a .pyr file. The compiler ships [the library](../stdlib/ui.pyr)
and the [workbench](../apps/workbench.pyr) as PythRust source. The interpreter
and native build use the same controls and layout code.

## Getting started

From a checkout on Windows with MSVC and Rust installed, run

```powershell
cargo build --locked --workspace
.\target\debug\pythrust.exe workbench examples/native-ui/counter.pyr
```

On Linux use `./target/debug/pythrust`. You need a graphical session, a C
toolchain and the window system dependencies for minifb. The Linux smoke
checks used Fedora under WSL with X11. Use DejaVu Sans, Liberation Sans or
Fedora Noto Sans for UI text. Install DejaVu Sans Mono or Source Code Pro
for code, and Noto CJK or Droid Sans Fallback for Japanese. Windows uses
Segoe UI, Consolas and MS Gothic where available.

With the built compiler on PATH, try these from the repository root.

```sh
pythrust run examples/native-ui/controls.pyr
pythrust run examples/native-ui/workspace.pyr
pythrust run examples/native-ui/counter.pyr
pythrust check apps/logsum/desktop.pyr
pythrust run apps/logsum/desktop.pyr
pythrust build apps/logsum/desktop.pyr
```

The last command writes `apps/logsum/desktop.exe` on Windows or
`apps/logsum/desktop` on Linux. Pass a CSV path after the executable or
after the source path on a run command to replace the demo data.
The default fixture path assumes the repository root as working directory.

## Write a window

This example is a complete standalone program. A button has a display
caption and a unique message. Only activation sends a message. A focus
change or a canceled press returns an empty string.

```python
import ui

window = ui.Window("Choice", 300, 92)
actions = ui.Actions(20, 24, 120, [
    ui.Button("One", "one"),
    ui.Button("Two", "two"),
])
selected = "one"
window.show()
while True:
    ui.background(window.width, window.height)
    actions.draw(selected)
    event = window.event(-1)
    if event == "close" or event == "Escape":
        break
    message = actions.update(event)
    if message != "":
        selected = message
window.close()
```

Create persistent controls once, redraw from their current state, then
dispatch the next input. `window.event(-1)` presents the frame and waits.
Use a nonnegative millisecond timeout to receive a `tick` when idle.
A resize updates the window's width and height. The application decides how
to reflow its content. The lower-level `open_window`, `next_event`, `wait`
and `close` functions also work.

### Controls

| API | Behavior |
| --- | --- |
| `Actions(x, y, width, items)` | An equal-width row of named buttons. The underlying `Buttons` row also works directly with captions and returns an index or -1. Set `primary` and `disabled` on the row to style a primary action or disable an index. |
| `TextBox(text, multiline)` | Use `place(x, y, w, h)`, `draw()` and `update(event)`. Selection, clipboard, bounded undo/redo, arrow keys, Home, End, mouse drag and scrolling are handled in PythRust. Set `source` for code line colors. |
| `Choice(options, selected)` | A drop-down with an active index. Enter opens or confirms, arrows move, Escape cancels. Draw it last and route input exclusively to it when expanded. |
| `CheckBox(label, checked)` | Toggles with a click, Enter or Space. |
| `Slider(maximum, value)` | Drag or use arrows, Home and End. Values are integers from zero through the maximum. |
| `Table(x, y, widths, visible)` | Draw headers and rows of strings. Pass each event and row count to `update` for scrolling, paging and bounds checks. |
| `LogView(message)` | Wraps text to the viewport. Supports scrolling and Ctrl+C for the entire log. |
| `Stack(x, y, w, h, gap, vertical)` | `take(extent)` allocates the next rectangle and updates the remaining area. |
| `theme`, `panel`, `caption`, `label`, `heading`, `code`, `progress` | Set common palette fields with RGB integers and draw in client pixels. |

The application routes keyboard focus between controls. Set `focused` on the
active control, send pointer events to the relevant controls, and pass
`blur` through to cancel pending clicks. Pointer messages take the form
`down x y`, `drag x y` and `up x y`. Committed input arrives as `text:…`.
Named keys include `BackTab`, `Ctrl+S`, `Shift+Left`, `WheelUp` and
`WheelDown`. See [the controls example](../examples/native-ui/controls.pyr)
for a complete focus loop and live theme changes.

## Building a workspace with reusable components

The [standalone workspace](../examples/native-ui/workspace.pyr) uses only
`import ui`. Its Explorer, Inbox, Board and Portfolio tabs share the same
navigation widgets. Each document has its own draft, selection, scroll
position and undo history. Everything in this example is in memory and
closes without saving. The sample does not contact a service or start a
shell. Workbench uses the same editor and pane controls with real file
operations and a terminal host.

| Component | Contract |
| --- | --- |
| `Editor(title, text)` | Call `place(x, y, w, h)`, `draw()` and `update(event)`. Set `buffer.focused` to route keys. Read `buffer.text` to save and call `mark_saved()` only after success. `dirty()` compares text against that baseline, including undo and redo. Turn off `numbered` and `buffer.source` for prose. |
| `Tabs(labels, item_width)` | Call `place(x, y, width)` and `draw(status)`. `update(event)` returns an activated index or -1. Focused tabs accept Left, Right, Home, End, Enter and Space. |
| `FocusRing(count)` | `next_target(1)` and `next_target(-1)` return the next index without moving focus. Set `hidden` to skip one inactive control. Call `select(index)` after handling blur on the old target. |
| `Split(ratio)` | Set the initial ratio in thousandths. Call `place(x, y, w, h, vertical, minimum)` and use `pane(0)` and `pane(1)` for child rectangles. Handle divider events with `update` before routing them to children. |
| `PaneTree(spec, active)` | Nested splits over numbered pane keys. For example, `"0 1 2 cols:500 rows:400"` puts pane 0 above panes 1 and 2. Each operation combines the two preceding subtrees. The first gets the indicated thousandths of the usable span. |
| `FloatingPane()` | Call `place(x, y, w, h)` with the host area. Route pointer events to `update`, paint the frame with `draw(title, focused)`, then draw the child inside `content()`. The title bar moves the panel, the lower right grip resizes it and Dock returns a `dock` event. |
| `PanePair(stacked)` | Place two children with `place(x, y, width, height)` and `pane(index)`. Route `update(event)` before child events. It returns `focus`, `layout` or an empty string. Check `visible(index)` before drawing children, then call `draw()` for the divider and focus indicator. |
| `ItemView(items)` | Supply `Item(key, title, detail, depth)` in display order. Use unique nonempty keys. Depth zero makes a list. Indent children one level under their parent for a tree. Left and Right navigate branches. A click or Enter toggles branches or returns a leaf key. |
| `TerminalView()` | `receive(frame)` accepts a tab-separated state, block ID, cursor column, cursor row and text rows. An optional header suffix carries scroll offset, search counts and numeric style runs. Route pointer events and Ctrl+C through `update` before forwarding keys. `draw(x, y, w, h, focused)` paints the screen. The host owns input, connections and permissions. |
| `CommandPalette(commands)` | Supply flat `Item(action, title, shortcut, 0)` values. Call `show()`, then `update(event)` for the chosen key and `draw(width, height)` last. `bind(action, shortcut)` changes a binding for this instance. |
| `FindReplace()` | Call `show(textbox)`, `update(textbox, event)` and `draw(width, height)`. Replacements use the editor’s normal undo history. |
| `MarkdownView()` | Call `draw(x, y, width, height, source)` for a cached, scrollable block preview. Pass navigation and copy events to `update`. No links, images, embedded HTML or code are executed. |
| `glass(x, y, w, h, tint, opacity, radius)` | Blur the existing pixels inside the panel, then tint them. Opacity runs from 0 to 255 and radius from 0 to 32. Set `ui.theme.transparency = False` for solid panels. |
| `RecordView()` | Call `replace(items, bodies)` with depth-zero items and one detail string per item. Pass input to `update(event)` and call `draw(x, y, w, h)`. The component filters titles, subtitles and details, retains a selected key on refresh and provides a draggable divider. |

For a changing inbox, keep the view instance and call `refresh(new_items)`.
It retains the selected key when visible and falls back to the first
visible row. `current()` reports the selection. An empty string means no
selection or no activation. Keep the underlying record IDs in your model.

```python
import ui

inbox = ui.ItemView([ui.Item("r1", "Review shortcuts", "Waiting", 0)])
inbox.focused = True
inbox.refresh([ui.Item("r2", "New issue", "Open", 0),
               ui.Item("r1", "Review shortcuts", "Waiting", 0)])
print(inbox.update("Enter"))  # r1
```

Use explicit record annotations such as `tabs: ui.Tabs` when multiple
controls have fields with the same name. Theme fields `chrome`,
`chrome_text` and `signal` set the tab bar and active indicator colors.

## Workbench

`pythrust workbench [file.pyr|file.md]` opens the source in an editor beside the
command output. With no argument it opens `untitled.pyr` in the current
directory. Use the File field and Open to load another file or start a new
one at a path that does not exist. Save before checking, running or building.
Opening a file never executes it. Run invokes the interpreter and can open
another native UI. Build uses the same compiler and output path as the CLI.
Run and build only trusted projects.

Opening a local Markdown file replaces Output with a live preview. It supports
headings through level three, quotes, bullets, rules and fenced code. The
preview is a subset of Markdown. The compiler host refuses to execute .md
documents. Try `pythrust workbench artifacts/native-ui/preview-example.md`.

| Keys | Action |
| --- | --- |
| Ctrl+O, Enter | Select the file path, then open it |
| Ctrl+S | Save the current document |
| F2 | Search commands by words or shortcut. Use arrows and Enter to choose, Escape to cancel. |
| Ctrl+F | Find in the editor. Up and Down wrap around. Tab to the replacement field and press Enter to replace a match and advance. |
| F3 | Search a connected terminal. Enter advances, Up goes back and Escape returns to live output. |
| F4 | Search attached terminals by number, state or block ID |
| F9, F10, F11 | New, previous and next terminal |
| Ctrl+Tab, Shift+Tab | Move focus forward or back. Tab in source inserts four spaces. |
| Ctrl+A, C, X, V, Z, Y | Select all, copy, cut, paste, undo and redo |
| F6, F5, F7 | Check, run and build |
| F8 | Stop Check, Run or Build, including child processes |
| Ctrl+Q | Close, prompting if edits are unsaved |
| Ctrl+D, Escape | Discard or cancel at an unsaved-edits prompt |

Separate run arguments with `|`. Spaces within each argument are preserved.
The workbench launches the current compiler directly, without shell expansion.
Commands inherit its working directory. Standard input is closed. Output is
shown after completion, capped at 64 KiB per stream. The file must be a
regular UTF-8 .pyr or .md file up to 1 MiB. Save checks for external edits, writes
a temporary file beside the source, and preserves CRLF in Windows documents.
The editor handles one document at a time. Closing Workbench stops the
active command before asking about unsaved text. Repeated close requests
keep the prompt open. Only Ctrl+D discards the draft. Ctrl+S saves it and
keeps the editor open. Commands use a Windows job object or a Unix process
group. Processes that deliberately leave that group are outside its scope.
Saving checks for a conflicting file lock before replacement. Linux file
locks are advisory, so another writer can still ignore them.

For a high-density display, set `PYTHRUST_UI_SCALE=2` before launch to
double the native window and scale pointer input with the framebuffer.
The default is 1. Scaling is fixed at launch and uses pixel scaling.

### Read-only services

Select **Mill Board**, **Inbox**, **Waiting on you** or **Portfolio** in
Workbench. Each tab reads on entry and on F5. Ctrl+PageUp and Ctrl+PageDown
switch tabs. Escape returns to the editor without discarding its draft.
Ctrl+F filters records. Tab cycles through filter, list and detail. Use
the arrow keys to select a row. Ctrl+Left and Ctrl+Right switch Portfolio
queries. Workbench requests data only after a service tab is opened.

The bundled Workbench reads configuration from its process environment.
The standalone workspace example still uses only in-memory sample data.

| Setting | Purpose |
| --- | --- |
| `PYTHRUST_BOARD_CLIENT` | Absolute path to the trusted `rusty_mill_board` executable. |
| `PYTHRUST_BOARD_URL` | Board origin accepted by that client. Its existing `MILL_BOARD_CLIENT_TOKEN` is inherited only by the board client among Workbench's child commands. |
| `PYTHRUST_BOARD_PROJECT` | Optional project filter for the board, such as `wheelhouse`. Waiting on you reads decisions and open cards tagged `needs-nano` or `needs-hands-on` across projects. |
| `PYTHRUST_PORTFOLIO_CLI` | Absolute path to the trusted `portfolio-cli` executable. |
| `PYTHRUST_PORTFOLIO_DB`, `PYTHRUST_REGISTRY_ID`, `PYTHRUST_PORTFOLIO_POLICY` | Existing Portfolio database path, registry identifier and read policy path. |
| `PYTHRUST_SYNC_CONFIG`, `PYTHRUST_DERIVED` | Additional paths for Activity. |

Use an executable ending in `.exe` on Windows. Keep credentials out of
source files and command arguments. The host invokes fixed read operations
without a shell. The refresh deadline is 30 seconds and each response is
limited to 8 MiB. Board reads follow up to 50 pages. Portfolio shows its
first page, marking truncated or partial responses. Unverified candidates
and advisory findings are labeled. A failed refresh marks previous records
as stale. No card is moved, no decision submitted and no policy modified.

**Snapshot mode** is explicit. Set `PYTHRUST_FEED_DIR` to a directory of
JSON replies to disable all service commands. Filenames are `board.json`
(complete board_list response), `inbox.json` (inbox_list), `choose.json`
and `hands.json` (complete tagged board_list replies), `projects.json`,
`repositories.json`, `duplicates.json`, `consolidation.json` and
`activity.json` (corresponding Portfolio replies). Only files for the
selected tab are required. Waiting on you needs all three inbox and tag
files. F5 rereads the files. Clear the variable to use the live clients.

### Two-pane mux prototype

The editor and terminal share a draggable `ui.Split`. It stacks vertically
below 970 logical pixels. `ui.TerminalView` draws the current screen and
cursor. The optional `pythrust-mux` executable handles the local socket,
input lease, terminal parser and restored screen using rusty_mill's own
client and terminal core. Only the bundled Workbench can invoke it.
Ordinary UI applications and compiler builds have no rusty_mill dependency.

Keep `PythRust` and `rusty_mill` in sibling directories. With Rust 1.98.1+
and the rusty_mill release server already built, run from PythRust in PowerShell.

```powershell
cargo build --locked --workspace
cargo build --locked --manifest-path tools/mux-bridge/Cargo.toml --target-dir target
.\tools\mux-bridge\workbench.ps1 examples/native-ui/counter.pyr
```

The launcher adds the sibling release directory to PATH for this run.
On Linux, put `rusty-mux-server` on PATH and launch
`./target/debug/pythrust workbench examples/native-ui/counter.pyr` after
the same two builds. Opening a file alone starts no terminal.

* Click **Terminal** or press F1. With no socket configured the client uses
  rusty_mux's default local socket and starts its server if necessary.
  Set `RUSTY_MUX_SOCKET` to use an already running server at a specific path.
  A new shell starts in the Workbench working directory when supported.
* Wait for **Live** before typing. Ctrl+Tab switches between source and
  terminal. Leaving the pane releases its input lease. A lease held by a
  different client is respected. F1 toggles Output and Terminal or retries
  a lost connection. Ctrl+Q closes Workbench and F8 stops a compiler command.
* Closing Workbench detaches. Use `exit` to finish the shell. To reopen a
  persistent shell, set `PYTHRUST_MUX_BLOCK` to the block UUID in the footer
  before launching Workbench against the same server.

Workbench supports up to eight mux clients, including nested tiles beside
the editor. With a terminal connected, press F2 and choose **Split terminal
below** or **Split terminal to the right**. Each creates a shell in the
same mux window. Repeat to split the focused tile. Click a pane or press
F12 to cycle through panes in visual order. Drag any divider to resize the local view, or choose **Zoom or restore terminal pane**
from F2. A narrow view temporarily shows only the active pane. Each shell
receives its current size when it acquires the input lease.

F2 → **Float or dock locally** lifts the focused tile over the others.
Drag its title bar to move it or the lower right grip to resize it. **Dock**
returns it to its original position. Only one local overlay is shown at a
time. Changing the tree docks it automatically.

For a layout visible to other mux clients, use F2 → **Share floating pane
with mux clients**. Shared panes have a **Shared** title. Drag a title bar
or resize grip to preview a change. Workbench sends the new rectangle on
release. Use F2 → **Raise shared floating pane** or **Lower shared floating
pane** to change stacking order. Dock returns the focused pane to the tiled
area beside its first tile. You can float every pane over the dotted
background. Docking a pane then creates the first tile. Closing the last
tile preserves the positions and stacking order of the remaining panes.

Restoring a window or sharing a pane turns on layout following. Workbench
checks the selected window approximately every 1.25 seconds while visible.
F2 → **Toggle following server layout** pauses or resumes updates. A new
block requires an explicit F4 restore before Workbench attaches it. Changes
with an unconfirmed result are never retried automatically.

The reusable `PaneTree` accepts layers in back-to-front order after the
optional tiled tree. For instance, `0 1 float:10,15,65,50` draws pane 1 over pane 0.
Omit the leading `0` to display pane 1 alone at the same position and size.
The four whole percentages are left, top, width and height. A `commit`
event supplies the proposed operation through `requested`. The application
owns effects and confirmation.

Switching sessions leaves the split on the server. F4 → **Restore server layout**
reads the window's tiles, floating layers and proportions and reuses existing clients.
Workbench checks all block IDs and the eight-client limit before attaching.
Local zoom, floating and divider adjustments do not change other clients' layouts.
F4 lists this window’s connections. When connected, it also requests the
server directory and makes other live blocks searchable by session, window,
title or UUID. Choosing a block attaches through the same mux lease protocol.
F2 → Detach releases the current client
and leaves its shell on the server. Keep its block ID to reconnect later.
The wheel and Shift+PageUp/PageDown browse history. On the alternate screen,
applications that enable alternate scrolling (DEC mode 1007) without mouse
tracking receive three cursor steps per wheel event. Only the client holding
the input lease can send those steps. Ctrl or Shift with arrows, Home and End
send modified navigation keys. Drag to select text.

When a terminal app requests mouse tracking, the status bar shows **Mouse
capture**. Clicks, drags, wheel events and hover motion follow DEC modes
1000, 1002 and 1003. Hold Shift while dragging for local selection or use
Shift with the wheel for history. View-only clients and scrolled-back views
keep local selection. The bridge supports legacy, UTF-8, SGR, urxvt and
SGR pixel coordinates. Workbench tracks one button at a time. Middle and
right clicks go only to the focused terminal.

For custom PythRust hosts, enable `Window.track_pointer` for wheel positions
and Shift-click selection, and `Window.track_motion` for hover events.
Call `TerminalView.pointer(event)` before local selection handling. Forward
nonempty requests only to the corresponding terminal. Send `blur` through
the same method before releasing focus to end an active drag.
Ctrl+C copies a selection or sends the usual interrupt when nothing is selected.

The viewport supports up to 400 columns by 160 rows, ANSI foreground and
background colors, reverse video, hidden text, bold, strike and underline.
The bridge filters control characters and refuses clipboard reads. Remaining
gaps include inline images, extended keyboard protocols, IME testing,
accessible platform controls, GPU blur,
service writes and DocStore integration.

For an isolated live check, run `python artifacts/native-ui/verify_mux.py
SOCKET CLIENT` against a disposable local test server. CLIENT is the built
`pythrust-mux` path. This creates shells, verifies both split directions
and sibling identities, checks stacking and docking from a second client,
echoes markers, releases focus, reattaches to the
original block, resizes and exits.

## Logsum

[Logsum desktop](../apps/logsum/desktop.pyr) uses the existing
[CLI summarizer](../apps/logsum/logsum.pyr). Choose Service or Status for
grouping. The default measure is ms. Check Measure status codes to aggregate
integer status values instead. Changing grouping, changing the measure or
reloading reads the file. Filtering is local and preserves the original
results. Ctrl+F focuses the filter. Escape clears it before closing the
window. Invalid data, empty results and file errors have distinct states.

## Build and distribution

* The driver resolves a local module, explicit Rust binding or Python stub
  named ui before it falls back to the bundled source. The platform import
  `_pythrust_surface` is private while using the bundled library.
* An installed compiler can check and interpret the built-in UI without
  calling Cargo. Only statically known UI operations are enabled.
  User-supplied Rust bindings still require native build.
* A standalone UI build uses the [embedded lock](../apps/pythrust.lock)
  and extracts the [surface crate](../crates/pythrust-surface) alongside
  the runtime. Cargo, a linker and the dependencies in cache or accessible
  from crates.io are required at build time. Programs without UI do not
  link the window backend into their generated executables.
* For a project that calls its own Rust bindings and uses UI, run
  `pythrust lock --ui` and verify with `pythrust lock --ui --check`.
  No local copy of the surface crate is needed. The apps manifest maintains
  the compiler's seed lock through its explicit surface path.
* Rebuild the compiler after changing the library, workbench or platform
  sources. Rust provides window events, clipboard, timed waits, software
  text and pixel rendering. The workbench alone gets the document and
  compiler process host. PythRust owns the interface and application state.

### Verification and limits

Run `pythrust run apps/ui_test.pyr`, then `pythrust build apps/ui_test.pyr`
and execute the result from the repository root. These tests need no
display. The compiler integrations are in
`cargo test --locked --test interop ui_`. Use the two programs under
`examples/native-ui` to test the graphical host.

Run `cargo test --lib interp::studio` and `cargo test --bin pythrust workbench_protects`
for file, cancellation and draft tests. Run
`cargo test --manifest-path crates/pythrust-surface/Cargo.toml` for input
and scaling checks. With other Workbench windows closed, run
`python artifacts/native-ui/verify_close.py target/debug/pythrust`
(append `.exe` on Windows) to send two OS close requests, then save and
verify a temporary draft. Run `verify_scale.py` in the same folder with
the same argument to check a real resize at 2×. Linux uses X11 and xdotool.

The current surface supports one window per UI thread. Widgets are custom
drawn. There is no platform accessibility tree, full text shaping or
multi-document editor. Text positions count Unicode code points, not
grapheme clusters. UI tests on Linux under WSL do not establish support for
every compositor or screen scale.

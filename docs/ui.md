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
pythrust check apps/logsum_desktop.pyr
pythrust run apps/logsum_desktop.pyr
pythrust build apps/logsum_desktop.pyr
```

The last command writes `apps/logsum_desktop.exe` on Windows or
`apps/logsum_desktop` on Linux. Pass a CSV path after the executable or
after the source path on a run command to replace the demo data.
The default fixture path assumes the repository root as working directory.

## Design a native layout

Run `pythrust workbench --design` to start a layout in a new numbered
file in the current folder. Nothing is written until you save. To try a
linked prototype, run `pythrust workbench --design examples/native-ui/setup.pyr`.
Press F9 and choose **Next step** to test navigation. **Go back** returns
to the first screen. All values are local. The single-screen
[weekly digest](../examples/native-ui/digest.pyr) is also available.

The **Design** tab also works with an empty .pyr file in Workbench. Use a
window of at least 936 by 672. The starter shows a subscription form.
Clear empties the current artboard and can be undone.

1. Search the widget list and click or drag a control onto the 480 by 400
   artboard. Layers are listed front to back. Click a layer to select it
   even when it is covered. Use the wheel to scroll longer lists.
2. Drag to move, or nudge with the arrows. With Snap enabled a single layer
   follows nearby edges and centers, with red guides and an 8 px grid
   elsewhere. Turn Snap off for individual pixels. The lower-right handle adjusts width. Panels
   and rules also resize vertically. Align centers a layer within its parent.
   Click X, Y, W or H for exact pixels. Enter applies, Tab advances and
   Escape cancels. Fixed-height controls keep their native height.
3. Edit text or the initial value in Properties. Back and Front change the
   stacking order. Ctrl+D duplicates. Delete removes a layer. Undo and redo
   use Ctrl+Z and Ctrl+Y. Each completed drag is one edit.
4. Preview (F9) runs the controls locally. Tab moves between controls.
   Returning to Design resets the preview values. Code opens the generated
   source in the editor. Ctrl+S saves through the normal conflict checks.
5. Run the saved program with `pythrust run layout-1.pyr` or build it with
   `pythrust build layout-1.pyr`. Use the filename shown in the toolbar.

### Artboards and links

Open `pythrust workbench --design examples/native-ui/tour.pyr` for a
ten-screen example. Choose **Boards** or Ctrl+B to search by name or
number. Up and Down move one result, Page Up and Page Down skip eight.
Enter opens the highlighted board. Choose **Rename** or Ctrl+R to edit
its name. An empty name restores automatic numbering. **Up** and **Dn**
or Ctrl+Up and Ctrl+Down move a screen in the prototype sequence. Links
follow their destinations through reordering. Moving a screen in this
list keeps its manually placed canvas coordinates.

Use **+ New** or **Clone** to add a screen. The five numbered shortcuts
follow the current screen. Ctrl+Left or Ctrl+Right switch screens. **Artboard** in Properties lets
you edit the width (240–1600) and height (160–1000). Move layers inside
the new bounds before shrinking. The canvas fits large boards to the window.
Use **−** and **+** below the board to change magnification and click the
percentage to fit again. The maximum is 100%. Coordinates, saved dimensions
and the size of the standalone application stay in native pixels.

Select a button and press Ctrl+K to search for a destination or remove
its link. The **Link** control cycles through up to five screens and opens
the picker for larger designs. F9 runs the prototype. Inputs keep their
values as you navigate until you exit Preview. The standalone app opens
on the first screen. Named screens and narrow windows use previous and
next arrows when showing the current title. Ctrl+Left and Ctrl+Right
also work in standalone prototypes. Deleting a screen clears links to
it and adjusts the remaining destinations. Undo restores both the screen
and its links.

### Multi-artboard canvas

Open `pythrust workbench --design examples/native-ui/setup.pyr` and
choose **Canvas** (F4). Both screens are live drawings of the document.
The canvas is for editing. F4, Enter or Escape returns to the selected
board's inspector, where F9 runs the interactive prototype.

- Drag a board's title or blank interior to move it. Drag a widget to
  reposition it within its parent. Drag onto another board to move the
  complete layer tree to its root. The destination outline turns red
  when there is insufficient room. Links, pinning and relative positions
  stay intact. Escape during a drag cancels it.
- Drag the background to pan. The Hand tool and middle mouse button
  pan even over a board. Arrow keys move the viewport.
- Wheel over a point to zoom around it. The toolbar and Ctrl+- or Ctrl+=
  zoom around the center. Ctrl+1 shows native pixels. Ctrl+0 fits all.
  Tab and Shift+Tab focus the next or previous board.
- **Arrange** places boards in rows of up to three. **+ New** adds a
  blank board. Ctrl+Z and Ctrl+Y undo and redo document changes.
  Ctrl+S saves through Workbench.

Panning, zooming and focusing are local view changes. Moving and arranging
boards saves their origins as canvas comments in generated source. Those
coordinates do not change the size of a running application. The reusable
`ui.CanvasView` draws a `ui.Storyboard` and provides fit, zoom, hit testing
and placement. Zoom ranges from 1% to 400%. Board origins are limited to
ten million pixels in either direction. Very distant boards can be farther
apart than the minimum zoom can show together. Tab still reaches each one.

### Responsive sizing

Select one layer and open **Resize pins** (F11). Choose **Left** or **Right**
to keep that margin, or **Stretch width** to keep both margins. Choose
**Top** or **Bottom** for vertical placement. Panels and rules can also
stretch vertically. Arrow keys cycle the two axes while the inspector is
open. F11 or Escape closes it. Changes participate in undo and redo.

Pins are relative to the immediate parent. For example, open
`examples/native-ui/setup.pyr`, select **Artboard** and increase the width.
The outer panel stretches, the input grows with its nested panel and the
Next step button stays at the right. A change that would clip a child or
shrink a layer below its minimum is rejected. Pins preserve margins but
do not prevent siblings from overlapping.

Generated programs with pins use `Artboard.fit_window` on resize. An axis
that cannot fit keeps its last valid size. The visible area can clip at
small window sizes. Designer zoom only changes magnification.

### Layer names, search and protection

In Design, **Find** or Ctrl+F searches all artboards by layer name,
widget type, text or numeric ID. The current artboard comes first and
each result shows its artboard number. Up and Down move through results.
Enter switches to the matching board and expands the parent panels.
Escape cancels. Use the minus or plus beside a panel to fold or expand
its children without changing the document. Use **Name** or Ctrl+R to give a
selected layer a private name up to 64 characters. Clear the name to use
its widget text again. Names never change button messages or visible text.

### Select an overlapping layer

Open [stacks.pyr](../examples/native-ui/stacks.pyr) in Designer and
right-click **Save preferences**. The inspector lists the button,
**Actions** and **Notifications** from front to back. Ctrl+J opens the
same list at the center of the selected layer. The square marks the point
being inspected. Press Up or Down or use the wheel to outline each
candidate without moving it. Home and End jump to the first and last.
Click a row or press Enter to select and reveal it in Layers. Escape
keeps the previous selection. Hidden and locked branches are skipped.

For a custom picker, `board.layers_at(x, y, True)` returns every editable
layer index under a point in drawing coordinates, frontmost first.
Pass False to include locked layers, as in Preview. The call leaves the
selection, stacking order and document unchanged.

### Select and rename a range

Open [collection.pyr](../examples/native-ui/collection.pyr) in Designer.
Click **Night sky** in Layers, then Shift-click **Sunrise**. Shift+Up or
Shift+Down moves the end of the range. Shift+Home and Shift+End extend
to the first or last editable row. Ctrl-click a row to add or remove
one layer. Folded descendants and locked or hidden layers are skipped.
When a range includes both a panel and its contents, the panel is
selected once.

Click **Name** or press Ctrl+R. Enter `Print ## / {name}` to preview
**Print 01 / Night sky** through **Print 06 / Sunrise**. Scroll or use
Up and Down to review more than five names. Numbering follows the
layer list from top to bottom. Use `#` for unpadded numbers, `##` for
two digits, `{type}` for the widget type and `{name}` for the current
display name. Clear the pattern to reset all selected names. Enter
applies the batch, Escape cancels and Ctrl+Z undoes it in one step.
A name over 64 characters prevents the entire batch from applying.

The eye and padlock on each row toggle visibility and editing protection.
Ctrl+H hides a selected layer and Ctrl+L locks it. Use the row controls
to reveal or unlock it. A panel passes its state down to its children.
Tab and Shift+Tab skip protected and hidden layers while designing.
Locks prevent direct selection and edits. Parent transforms, shared content
updates and automatic layout can still affect a locked child. Hidden
layers keep their space in stacks and cannot receive preview input.
Locked widgets remain interactive in previews and generated programs.
All three settings participate in undo, native save and HTML exchange.

### Automatic layout

Open `pythrust workbench --design examples/native-ui/stacks.pyr`.
Press F12 on a child to inspect its parent panel. Select **Stack** on
a panel to choose Free, Row, Column, Wrap or Grid. Left and Right cycle layouts,
Up and Down adjust the gap, and Escape closes the inspector.

For every stack, **Hug height** (End in the Stack inspector) makes
the panel follow its contents. A column adds its children's heights,
gaps and padding. A row uses its tallest child and vertical padding.
Nested panels measure their children at the final width, including
auto-height text. Hug height takes precedence over vertical stretch.
Switching to Free retains the current height and turns off hugging.
In code set `panel.hug_height = True` on a row or column before reflow.

Drag rows in Layers to change the sequence. The first painted child
appears first in the stack, at the bottom of the front-to-back layer
list. Stack positioning takes precedence over child pins. Padding and
gap are in pixels. Start, Center, End and Stretch control alignment across
the stack. In a row only panels and rules stretch vertically. Free keeps
the latest positions. If the children cannot fit, the edit is rejected.

Try `pythrust workbench --design examples/native-ui/collection.pyr`.
Press F12 to select the parent grid. Run the same file with
`pythrust run examples/native-ui/collection.pyr` and resize the window.
The print sizes are sample buttons that print their labels when pressed.
The checkboxes hold local state.

* **Wrap** preserves child widths. A control that cannot fit on the
  current row starts the next one. Each line uses its tallest child's
  height. Gap separates controls and rows. The partially filled last row
  has its own alignment.
* **Grid** divides each row into equal columns. Auto fits as many 128 px
  tracks as the controls request and the panel can fit, from 1 to 12. Click **Cols** or use Page Up and Page Down to cycle between
  Auto and 1–12 fixed columns. Each must have at least 48 px. The final
  row keeps the grid's column widths.
* Open [spans.pyr](../examples/native-ui/spans.pyr) in Designer. Select
  **View forecast** and press F11. Pick a rectangle or use Left and Right
  for columns and Up and Down for rows. The step buttons reach 12 on
  either axis. Reset restores one cell. Ctrl+Z undoes the edit.
  The grid places children in layer order, skipping occupied cells.
  Narrow windows temporarily reduce column spans to the available
  tracks. Widening restores the requested spans.
* For Row, Column and Wrap the button beside **Hug height** cycles
  main-axis spacing. Page Up and Page Down also switch between Start,
  Center, End, Between, Around and Even. The configured gap is a minimum.
  The four buttons below control cross-axis alignment within each line.

### Fit a caption

Open [captions.pyr](../examples/native-ui/captions.pyr) in Designer.
Change **Find projects** to **Find** and watch the search input use
the extra space. The sample prints button actions locally. Narrow the
artboard to wrap the category checkboxes onto more lines.

Select a heading, label, button or checkbox, press F11 and choose **Hug**.
Home toggles caption sizing while this inspector is open. In a row,
**Fixed** keeps the current width and **Fill** assigns a weight instead.
Grid tracks and stretched columns determine their own child widths.

`board.fit_caption(child, True)` measures the longest explicit line with
the drawing font, including repeated spaces. Buttons add 28 px for padding
and checkboxes reserve 30 px for the mark and gap. The minimum is 48 px.
A right-pinned caption keeps its right edge. A caption that cannot fit
returns False and leaves the layout intact. Pass False to freeze its width.
Call `board.reflow(-1, board.width, board.height)` after programmatic edits.

### Fit a stack to its contents

Open [toolbar.pyr](../examples/native-ui/toolbar.pyr) in Designer. With
**Approve** selected, press F12 to inspect **Decision**. **Hug width**
(Home) follows the buttons, their gap and the panel padding. **Hug height**
(End) works independently. Try shortening **Request edits** to **Edit**
or widening the artboard. The two button groups move onto one line when
they fit. The sample prints button actions locally.

Call `board.fit_width(panel, True)` for a Row, Column or Wrap panel.
A row adds its child widths and gaps. A Fill child contributes its
minimum width. A column uses its widest child. Wrap prefers a single
line and breaks at the space available in its parent. All three add
padding on both sides and respect the 48 px minimum. A right-pinned
panel keeps its right edge. Pass False to freeze the measured width.

Grid tracks and stretched columns assign widths to their direct children.
Switching a fitted stack to Free or Grid freezes its width. If a size
change would overflow the parent, the method returns False without
moving the children.

### Weighted row widths

Open [weighted.pyr](../examples/native-ui/weighted.pyr) in Designer,
select **Save preferences** and press F11. The buttons share the row
in a 1:2 ratio. Resize the artboard to see the smaller button hold at
88 px on narrow screens. Choose **Fixed** to keep the current width,
or **Fill** to participate again. Left and Right change the weight.
Up and Down adjust the minimum in 8 px steps. **Cap at current width**
sets the maximum to the selected child's measured width.

Use `board.row_width(child, 2, 144, 320)` on a direct row child. The
weight ranges from 1 to 12. Weight 0 freezes the current width and
resets its bounds. Minimum and maximum widths are inclusive, 48–1600 px.
Fixed controls, gaps and padding take space first. When a child hits a
bound, the others share the remaining space. Main-axis alignment applies
after all maximums are reached. If the minimums cannot fit, the method
returns False and preserves the previous layout.

### Weighted column heights

Open [agenda.pyr](../examples/native-ui/agenda.pyr) in Designer. Pick
**Afternoon** in Layers, then press F11 to edit its share of the column.
The morning and afternoon panels split the available height 2:1 until
a limit is reached. Shorten the artboard to 352 px and the afternoon
panel holds at 88 px. The morning button stays pinned to its lower edge.

Use `board.column_height(child, 1, 88, 180)` on a Panel or Rule inside
a column. Weights range from 1 to 12 and bounds from 2 to 1000 px. Select
**Fixed** or use weight 0 to keep the current height. Fixed controls,
wrapped text, padding and gaps use space before the weighted children.
A panel with **Hug height** measures its contents, so turn off Hug on
both the column and the child to edit the child's height share. Switching
to Hug preserves the weight for when you switch back. If the requested
size would push nested content outside its panel, the layout stays unchanged.

### Layout API

Use `board.stack(panel, axis, gap, inset, cross)` in PythRust. Axis 0
is free, 1 is a row, 2 is a column, 3 wraps and 4 is a grid. For a grid
use `board.grid(panel, columns, gap, inset, cross)` with 0 for Auto.
Call `board.grid_span(child, 2, 2)` to reserve two columns and two rows
for a direct grid child. Rows grow to accommodate content. A fixed panel
rejects spans that overflow its height. Spans survive source and HTML
round trips.
Set `panel.justify` to 0–5 in the order above before reflowing.
Cross values 0 through 3 follow
the inspector order. A failed request returns False without moving any
children. Call `board.reflow(-1, board.width, board.height)` after direct
changes to a stack's children. See the [parity inventory](designer-parity.md).

### Panel groups

Draw a panel around the desired controls. Select the panel in Layers and
click **Group** or press Ctrl+G. It adopts fully enclosed siblings, including
nested panels. Indentation in Layers shows parentage. Moving, duplicating,
reordering or deleting the panel operates on its descendants as well.
Children stay inside their panel. **Release** ungroups the immediate children
without moving them. Use Ctrl+Z to undo a group operation.

Drag across empty space to select enclosed layers, Shift-click a canvas
widget to toggle it, or press Ctrl+A with the canvas active. Move, nudge,
duplicate and delete a selection together. Selecting a panel includes its
descendants once. Select siblings to align their edges or centers. With
three or more, use **Space X** or **Space Y** to distribute them.

Drag selected rows in Layers to change stacking order. Drop near a row's
edge to insert beside it, in the middle of a panel row to nest, or on the
Layers heading to return to the root. A panel cannot contain itself.

### Shared widgets

Open `pythrust workbench --design examples/native-ui/linked-cards.pyr`.
Change the Weekly briefing heading on screen 1, then press Ctrl+Right.
The wider card on screen 2 has the same new title. Resize either card
independently. Both screens fit the same window in the standalone program.

Select a widget and click **Reuse**. On another artboard open **Shared**
and drag the widget onto the canvas. Edit any instance to update linked
labels, colors and initial control values. Each instance keeps its own
position, dimensions and button destination. Open **Linked** or **Overrides** and click **Detach** to make an instance
independent. Links belong to this document. Reusing a panel inserts its
entire nested tree in one edit, including relative positions and pins.
Each child has its own content link. Detaching the panel detaches the
whole copy. Moving, resizing, adding and removing children are local
edits. New button instances start without navigation destinations.
Insertion requires space for the complete tree.

### Import from another Designer file

Open `pythrust workbench --design examples/native-ui/library.pyr`.
Press Ctrl+P or choose **Shared → Import file**. Type `linked-cards.pyr`
and press Enter to list its shared components. Select **Notification card**
and press Enter again to insert the card and its five children. Move it
into place and drag additional linked copies from **Shared**. Ctrl+Z undoes
the import. Escape backs out of the list or cancels the file prompt.

Paths can be absolute or relative to the current document. The source
must be a saved Designer export with at least one shared component.
Workbench reads it as data and keeps the current editor and save target.
**Import copy** creates an independent local component. Changes in either
file stay there. To reuse the same local link, insert from **Shared**
instead of importing the file again.

The copy uses shared defaults, fresh layer and component IDs, and no
button destinations. Only colors used by the inserted tree are merged.
A conflicting token name gets a numeric suffix. If the tree or its colors
cannot fit, the destination stays unchanged.

In PythRust, restore a saved document into a separate `ui.Storyboard`,
inspect `library.components()` and call
`flow.import_component(library, slot, serial)`. Use the zero-based list
index and a fresh layer key greater than every key in the destination.
On success, advance the key by the number of layers added.

### Compare artboards against a snapshot

Open `pythrust workbench --design examples/native-ui/refresh.pyr`. Choose
**Snapshot** below the artboard or press **Ctrl+M**. Switch to the second
artboard with **Ctrl+Right**, or edit the current board. The left panel
shows the captured board's title and size. Press **Ctrl+M** again to cycle
through split view, difference, hidden and overlay. The preview and canvas
overview always show the live design.

- **Overlay** blends the snapshot over the current design. Use − and +
  to adjust its opacity in ten percentage point steps.
- **Split view** shows the snapshot on the left. The same controls move
  the divider.
- **Difference** marks changed pixels in pink. Stronger channel changes
  appear darker. The count compares the positioned reference with the board
  before zoom, excluding editor controls and selection outlines. It includes
  pixels outside the overlap on either board. The current board bounds
  clip the displayed result, so removed areas can contribute to the count
  without appearing on screen.

**Hide** restores the widget palette. **Replace snapshot** captures the
current board, and **Clear snapshot** frees the reference. Each window
holds one in-memory snapshot. Designer clears it when opening a document.
Capturing alone leaves the design unchanged. Adding a named reference
records the PNG filename and view settings in the design's undo history.

Run `pythrust run examples/native-ui/compare.pyr` to try this outside
Designer. Press **Move** to return the button to its original position
and verify a zero count. After opening a window, call `board.snapshot()`
and then `board.draw_comparison(x, y, zoom, mode, amount)` on each frame.
Modes 1, 2 and 3 select overlay, split and difference. Amount is a percentage.
The method returns the changed pixel count, or −1 without a reference.
Call `board.clear_snapshot()` to release it. Draw interactive controls in
logical board coordinates when using this offscreen pass.

### Keep named comparisons with a design

Open `pythrust workbench --design examples/native-ui/references.pyr`.
Switch to artboard 2 with **Ctrl+Right**, press **Ctrl+8** and choose
**Split review**. Enter loads the linked PNG, restores its 99% scale and
one-pixel offset, and shows it beside the live board. Choose **Pixel
changes** to compare an embedded copy at its original size. You can also
reach **References** through the PNG dialog.

1. Capture with **Ctrl+M** or open a PNG with **Ctrl+N**. Adjust the
   comparison and position, then press **Ctrl+8**.
2. Name the view. Press **Ctrl+E** to switch between a linked file and
   an embedded copy. Choose **Add view** (Ctrl+Enter). In linked mode,
   Designer saves a new capture beside the design using the view name.
   If that name exists, choose another. Multiple views can link to one PNG.
   Embedded mode stores the current pixels in the design itself.
3. Save the design with **Ctrl+S**. Keep linked PNGs beside it when moving
   the design. Reopening a document reads the list without loading images.
   Select an entry with the arrows and press Enter to read its current PNG.
4. To replace an entry, select it while a comparison is active and choose
   **Update selected** (Ctrl+U). This uses the current image, name,
   placement, storage choice, mode and opacity or split percentage. **Remove**
   requires confirmation and leaves the file on disk. Undo and redo
   restore list changes without creating or deleting files.

Each design supports up to 32 uniquely named views. The reusable
`ui.Storyboard` stores them as `ui.SavedReference` entries. Use
`flow.set_reference(-1, entry)` to append, a zero-based index to replace,
or `flow.remove_reference(index)` to unlink. The generated program stores
the records as comments. Running the prototype does not require the PNGs.

Use embedded mode for a portable review or a fixed baseline. The copy
reflects the comparison pixels, including any transparency flattened onto
white. It does not follow changes to an external PNG. The full design
must fit within 1 MiB, including the Base64 PNG data for each embedded
view. If a copy is too large, keep the reference linked.

In an open window, call `entry.embed()` to copy the active snapshot into
a saved reference and `entry.open_embedded()` to restore it. The latter
returns the dimensions as text. In `examples/native-ui/compare.pyr`,
Ctrl+E restores the initial card after loading a different reference.

### Align a reference

Capture a snapshot with **Ctrl+M** or open a PNG reference. Choose
**Position** in the left panel or press **Ctrl+Space**. Drag on the board
to move the reference without moving layers. Arrow keys nudge it by one
logical pixel. Page Up and Page Down adjust the scale by one percentage
point, from 1% to 400%. Hold Shift for steps of ten.

**Center** (End) keeps the scale and centers the reference. **Fit**
(Ctrl+F) scales it proportionally to fit the current board and centers it.
**Reset** (Home) returns to 100% at the top left. Enter applies the changes
and Escape restores the previous placement. The placement follows the
reference between boards until you capture or open a new one.

Comparison exports use the applied position and scale. Saving the reference
writes the original pixels. Scaled comparisons sample the nearest source
pixel. Parts of the reference outside the current board still count as
differences.

In `examples/native-ui/compare.pyr`, drag to reposition the snapshot and
use Page Up, Page Down or Home to change the scale or reset it.
`ui.ReferencePlacement()` holds the logical offsets and scale. Pass it as
the last argument to `board.draw_aligned(x, y, zoom, mode, amount, placement)`
and `board.export_aligned(path, mode, amount, placement)`. Route drag events
to `placement.update(event, x, y, board.width, board.height, zoom)` using
the same origin and display zoom as the drawing pass.

### Place an image on the artboard

Choose **Image** in Widgets, press **Ctrl+9** or select **Image** in the PNG dialog.
Enter a PNG or SVG filename beside the design and press Enter. The image starts
centered, scaled down if needed to leave a 16-pixel margin. Drag to move
it and resize with the corner handle. In Properties, choose **Fit** to
show the whole image, **Cover** to crop from the center, or **Fill** to
stretch to the layer bounds. Transparent pixels reveal the layers below.

Select an image and choose **Crop** or press **Ctrl+7**. Drag a corner
to resize the crop, drag inside to move it, or draw a new rectangle from
outside the selection. Arrow keys move by one source pixel. Shift+arrows
adjust width and height. The 1, 2 and 3 keys start centered crops at
1:1, 4:5 and 16:9. Choose **Apply crop** or press Enter to commit one
undoable change. Escape discards the draft. Reset (Home) followed by Enter
restores the original. Fit, Cover and Fill apply to the cropped region.

Save with **Ctrl+S**. The design contains the image, so you can move it
without the original file. Use a static PNG up to 16 MiB or a UTF-8 SVG
up to 256 KiB. Both have a maximum intrinsic size of 1600 × 1000.
The whole design, including the re-encoded Base64 data, must fit in 1 MiB.
The F10 HTML exchange accepts embedded PNG data URLs within its fragment
limit and does not load external images. The layer label supplies alt text.

Try **Ctrl+9** with `inlet.svg` in the `examples/native-ui` folder, or open
`vectors.pyr` for the finished example. Designer embeds the SVG source
and rasterizes it at the layer size, including after a crop. The static
subset supports paths, basic shapes, groups, gradients and clip paths.
Outline text and expand symbol instances before importing. Scripts,
external images, filters, live text and style elements are unsupported.
An SVG stays one image layer. Select it and click **Shapes** or press
**Ctrl+6** to edit the full artwork, including areas outside a crop.
Click a shape or use Page Up and Page Down to cycle through the source
order. Use the keyboard to reach obscured shapes. Drag to move a shape
or use arrow keys when the value field has no focus.

Choose Fill or Stroke to use a swatch, enter a six-digit hex color with
a leading #, or choose None. Width is the stroke width. Opacity runs
from 0 to 1. For a path, the Path field accepts SVG path commands.
An empty field means the property has no explicit attribute on this
shape. Tab moves between properties and previews the current edit.
Reset restores the original artwork for this session. Enter applies
all changes as one undo step. Escape discards the draft. Save with
Ctrl+S. The imported file stays untouched.

To start without a file, click **Rect**, **Oval** or **Tri** below Snap in
Widgets, or drag the button onto the board. Escape cancels a drag.
Ctrl+2, Ctrl+3 and Ctrl+4 insert a rectangle, ellipse and triangle respectively.
Resize the layer by its corner to stretch the shape. Ctrl+6 opens paint
and path editing, then Ctrl+5 shows the anchors.

```python
board = ui.Artboard()
board.place_shape(1, "Ellipse")
board.place_path(2, "M80 0L160 80L80 160L0 80Z", "Diamond")
```

Each call adds a centered, embedded SVG layer. Use a unique layer key.
The presets are `Rectangle`, `Ellipse` and `Triangle`. Custom paths use
160 × 160 coordinates. The default fill is teal. Set the layer's position
to arrange multiple shapes, which initially overlap.

For example, open `examples/native-ui/vectors.pyr`, select the landscape
and press Ctrl+6. Page Down selects the sun. Choose a new fill and
press Enter. In PythRust, create `editor = ui.VectorEditor()`, call
`editor.start(layer, x, y, width, height)`, then `editor.select(1)`,
`editor.change("fill", "#FFF482")` and `editor.apply(layer)`.
`editor.pick(x, y)` selects by pointer position. `editor.draw()` paints
the draft with selection bounds. Inline CSS declarations take precedence
and must be converted to attributes before editing the affected property.

### Edit SVG anchors and Bézier handles

In `vectors.pyr`, select the landscape, press **Ctrl+6**, then press
**Page Up** four times to select the foreground shoreline. Choose
**Points** or press **Ctrl+5**. Hollow blue squares mark anchors and
solid orange squares mark control handles. The selected point has an
outer border. Drag a point, or press Tab and Shift+Tab to cycle through
the points. Arrow keys move one artwork pixel and Shift+arrows move ten.
Moving an anchor carries its attached handles. Moving a handle alone
changes the curve without moving its endpoints.

Click the selected path to insert a new anchor at the nearest point on
the curve. Keep the button down and drag to reshape it immediately.
Existing anchors and handles take priority within eight preview pixels.
Clicks farther than six preview pixels from the path leave it unchanged.
For a standalone example, run `examples/native-ui/curves.pyr`. The
example starts with an extra anchor on the first curve. Delete removes
it and Home restores the original path. Changes stay in memory.

Choose **Split segment** or press **Insert** to add an anchor halfway
along the segment after the selected anchor. Selecting a handle splits
its own curve. At the end of an open path, Insert splits the last
segment. At the end of a closed path it splits the closing edge.
The new anchor stays selected. Splitting preserves the shape of a line,
quadratic or cubic curve.

Choose **Remove anchor** or press **Delete** on a blue anchor. Removing
an unchanged midpoint restores the original segment. Removing another
interior anchor joins its neighbors and can change the shape. An open
subpath keeps at least two anchors and a closed one keeps at least three.

**Done** returns to the path commands. **Apply** commits the entire
shape draft in one step. Escape cancels all changes since opening Shapes.
On the first point edit, relative and shorthand commands expand into
absolute commands and elliptical arcs become cubic approximations.
Paths with more than 1,024 points and handles use the Path field instead.

In PythRust, call `editor.edit_points(0)` on a selected path, then
`editor.pick_point(x, y)` and `editor.move_point(dx, dy)`. The picker
and `editor.insert_at(x, y)` use window coordinates. Insertion returns
False on a miss and selects the new point on success. Movement uses
artwork pixels. Use
`editor.split_segment()` and `editor.remove_anchor()` on the selection. Call
`editor.apply(layer)` to update the embedded design.

F10 exports a PNG preview with the SVG source in `data-original` so
Designer can restore the vector when importing the fragment.

Use `board.place_png(key, path, label)` or `board.place_svg(key, path, label)`
to add an image from PythRust.
Use `layer.crop_image("24,24,432,240")` for a rectangle specified as
left, top, width and height in original pixels. An empty string clears
the crop. `ui.ImageCrop` manages a draft with `start(layer, x, y, w, h)`,
`update(event)`, `aspect(horizontal, vertical)` and `region()`.
See `examples/native-ui/images.pyr` for a runnable cropped design.

### Save a reference or export a PNG

Choose **PNG** below the artboard or press **Ctrl+N** in Designer. Tab
and Shift+Tab switch actions. Edit the suggested filename and press Enter.
Escape closes the dialog. Use a filename in the design folder, with letters
A–Z, digits, spaces, periods, underscores or hyphens. Exports create a new
file and leave existing files untouched.

| Action | Result |
|---|---|
| Artboard | The current board at its logical size, without selection outlines or editor controls |
| Save ref | The original snapshot, even after you have changed the design |
| Open ref | A PNG loaded into the comparison panel at 50% opacity |
| Image | An editable PNG or static SVG layer on the current board |
| Comparison | The active overlay, split or difference view at the current board size |

For example, capture a reference with **Ctrl+M**, choose **Save ref** and
save `reference.png`. Reopen the design and choose **Open ref** to use that
file again. A successful load replaces the in-memory reference. An invalid
file leaves it intact. Use a static PNG up to 1600 × 1000 and 16 MiB.
For comparison references, transparent pixels are composited over white.

The reusable artboard API offers `board.save_snapshot(path)`,
`board.load_snapshot(path)` and `board.export_png(path, mode, amount)`.
The first two return the reference dimensions as text. Use export mode 0
for the unmodified board, or the comparison modes described above. These
operations require an open window and raise `OSError` on failure.
In `examples/native-ui/compare.pyr`, Ctrl+S creates `comparison.png` in
the working directory and Ctrl+O loads it as the reference.

### Monitor linked libraries

Open `pythrust workbench --design examples/native-ui/refresh.pyr`.
Press Ctrl+W or click **Libraries** at the bottom right. Use Up and Down
to select a file, then Enter to inspect its changes. You don't need to
select a specific component. The list includes references on every
artboard and updates as you link, detach, undo or redo.

While Designer is active, Workbench checks file size and modification
time about every two seconds. It reads the file contents when you
request a review and checks them again before applying. A source edit
during review invalidates the preview. Open the review again to see the
latest version. No file is saved or executed by the monitor.

| Status | Meaning |
|---|---|
| Watching | No file change detected since opening or accepting a review |
| Newer | The library had a later modification time than the design when monitoring started |
| Changed | Size or modification time changed, or a missing file returned |
| Missing | The linked filename could not be found |
| Unavailable | The source is inaccessible, too large or not a regular file |

The badge counts files needing attention, including missing files.
Watching does not guarantee matching content. A same-size edit with
a preserved timestamp can go undetected. You can review any file on
demand. Standalone programs never poll their linked files.

### Review library updates

Open `pythrust workbench --design examples/native-ui/refresh.pyr`. Press
Tab to select the card, then Ctrl+Enter to compare it with
`linked-cards.pyr`. The review lists changes to three layers. Enter
applies them together. The heading stays **Maya's digest** because it
has a local text override. Escape cancels and Ctrl+Z undoes an update.

To link a component yourself, use Ctrl+P and enter a filename in the
current document's folder. After choosing a component, click **Link to
file** or press Ctrl+Enter. Use a simple filename of at most 120 ASCII
letters, numbers, spaces, dots, underscores or hyphens including `.pyr`.
Save the destination to keep its references. Move both files together
if you relocate them. Standalone programs use the saved values and do
not need the library file at runtime.

Select any linked layer and press Ctrl+Enter or open Ctrl+U and click
**Refresh**. The review covers every linked instance from that filename
on every artboard. Matching uses
the source component number, widget kind and variant. Refresh replaces
shared text, typography, colors and initial values, including local edits
to shared fields. Set an override before refreshing to keep an edit.
Button destinations stay local. When a source layer disappears, Designer
opens the structure review so you can resolve it before applying. Palette
overflow or layout failure cancels the entire update.
Detach removes the reference along with the local component link.

For programmatic use, `flow.import_linked(library, slot, serial, filename)`
creates the references. Pass the updated storyboard to
`result, changes = flow.preview_refresh(library, filename)`. A failed
preview returns an empty result. Inspect the changes before accepting
the generated document with `flow.restore(result)`.

### Bring in new library layers

Open `pythrust workbench --design examples/native-ui/library-tree.pyr`.
Press Tab to select the notification card, then Ctrl+Enter to review
its library. Press Space or click **Properties only** to include structure.
The review now lists the missing schedule panel, checkbox and label
alongside two property changes. Enter applies all five changes. The
heading stays **Maya's digest**. Ctrl+Z undoes the full update.

**Properties + structure** uses the first matching source panel for each
variant and follows the order of its shared children. Shared descendants
are matched within each parent. New layers use fresh local IDs, keep their
source links and adapt to the destination panel's resize pins. A new
button starts without a destination. Existing overrides, destinations
and unmatched local layers remain in the document. A locked target panel
or insufficient space prevents the structure update. By default, missing
layers stay in the destination as local components.

Use `flow.preview_library(library, filename, True)` to request the same
review in code. Passing `False` selects the properties-only behavior of
`flow.preview_refresh`. After restoring a preview, refresh any layer
references and allocate future keys above the new document maximum.

### Resolve moved and removed layers

Open `pythrust workbench --design examples/native-ui/reconcile.pyr`.
Press Tab and Ctrl+Enter. The preview moves the Monday checkbox into
**Schedule** and keeps **Legacy reminders** as a local label. Press
Delete or click **Keep missing layers** to preview removal instead.
Enter applies the reviewed changes together. Escape leaves the document
untouched. Ctrl+Z reverses the whole update.

Within one linked panel, a uniquely matched layer can change parents
without losing its key, overrides or navigation. Designer positions it
relative to the new parent and moves its local descendants with it.
Ambiguous moves and moves involving a locked layer or parent stop the
structure preview. Resolve those matches in the source before retrying.

Removing missing layers only affects unmatched linked children. An
override, locked layer, local child or button destination protects the
branch. Removed library roots always stay local. A **Keep local** row
means the layer will stop receiving file updates while keeping its
current appearance and local component identity. Review applies to
every artboard referencing the selected file.

Use `flow.preview_reconcile(library, filename, True, True)` for the
removal preview. Set the last argument to `False` to keep missing layers.

### Instance overrides

Open `pythrust workbench --design examples/native-ui/overrides.pyr`.
The first heading says **Monday digest**. Change its color and press
Ctrl+Right. The second heading keeps **Weekly briefing** and picks up the
new color. Ctrl+Left returns to the first artboard.

Select one linked widget and press Ctrl+U or click **Linked** (shown as
**Overrides** when any property is local).
Use Up and Down to choose a property and Space to switch between Local
and Shared. Enter applies the draft and Escape cancels it. Keep at least
one shared copy of each property. Switching back to Shared restores the
latest shared value. Home followed by Enter resets all properties on
this widget. Ctrl+Z undoes the change. **Detach** takes effect immediately.

In a storyboard, call `flow.set_overrides(layer, 5)` on the current artboard
to keep text and typography local. Add the supported flags for text (1),
color (2), typography (4) and initial checkbox, slider or progress value (8).
Check the Boolean result before editing. Call `flow.propagate(layer)` after
edits to update properties shared by both instances. The saved PythRust
document retains overrides. New instances from Shared start with shared values.

### Component variants

Open `pythrust workbench --design examples/native-ui/variants.pyr`.
With **Deliver on Monday** selected, press Ctrl+U, then Right, or click
**Variant** in the overrides panel. Choose **Priority** with Down and
press Enter. The button takes the Priority color and keeps its local
caption. Ctrl+Z reverses the switch. Resetting the text override while
Priority is active restores **Priority delivery**.

To create a variant, select a fully shared widget, duplicate it with Ctrl+D,
open the variant picker, type a new name of up to 24 characters and press
Enter. Edit the duplicate. Linked edits now affect just that named variant.
The Shared palette lists each top-level variant separately and searches
variant names. To switch an existing widget, use the arrow keys or click a
row, then click **Switch**. Escape returns to the overrides panel.

`flow.variants(layer)` lists names for that linked widget. On the active
artboard, `flow.switch_variant(layer, "Priority")` returns whether the
change succeeded. Switching keeps local overrides, position and navigation.
It fails if the new content cannot fit or the move would leave a property
without a shared value. Each variant lives on its instances in this document.
Moving the only copy to a new name renames it. Removing the last instance
removes the variant.

### Nested panel variants

Open `pythrust workbench --design examples/native-ui/delivery.pyr`.
Press Tab to select the first card, then press Ctrl+U, Right, Down
and Enter to switch to **Express**. The label, panel colors,
nested checkbox and tracking button change together. **Maya's order**
stays local and the tracking button still opens screen 2. Ctrl+Z undoes
the entire switch. The other artboards show both shared versions.

To create another panel variant, duplicate a fully shared panel and
enter a new name in the variant picker. Choose a name unused by the
linked descendants. The new variant groups those layers under that name
so edits to the copy can propagate independently.

When switching to an existing panel variant, `flow.switch_variant` reads
the first matching panel in document order. It matches children by
component and widget kind under each matching parent, pairing repeated
copies in paint order. Each match adopts its counterpart's variant and
shared properties. Unmatched layers, detached subtrees and local overrides
stay in place. The layout is checked as a whole before any changes apply.
Adding and removing layers stays local until you sync the structure.

### Sync panel structure

Open `pythrust workbench --design examples/native-ui/structure.pyr`.
Press Tab to select the Desktop panel, Ctrl+U to open its properties and
Left to preview **Sync structure**. The preview should show one copy and
three new layers. Enter adds the checklist panel, label and checkbox to
Mobile. Its local heading remains **Mobile**. Ctrl+Z undoes the sync,
including new links on Desktop. Ctrl+Y reapplies it.

The selected panel supplies child order and missing layers to every other
copy of its variant in this document. Children match by component and kind
within each parent, in paint order. New children use the source offsets
and resize pins. New buttons have no destination. Existing matches retain
their geometry, properties and destinations, subject to container layout.

The default keeps unmatched children after the matched layers. Press Space
in the preview to include removal of unmatched linked branches. Unlinked
layers, overrides, locked layers and buttons with destinations protect
their unmatched branches. Check the removal count before applying.
Escape returns to the properties panel. A locked target panel, insufficient
space or the 64-layer artboard limit prevents the entire sync.

For a programmatic preview, call
`source, next_key, copies, removed = flow.preview_structure(key, serial, prune)`.
Pass the selected panel key on the active artboard and a serial greater
than every layer key in the document. The addition count is
`next_key - serial`. An empty source indicates a failed check. The preview
leaves the current document unchanged. To accept it, use
`flow.restore(source)`, reselect the original artboard and refresh layer
references. Keep the previous source for undo.

### Typography

Open `pythrust workbench --design examples/native-ui/typography.pyr`.
Select a label or heading and click **Type** in the inspector, or press
Ctrl+I. Type a size from 8 to 64 pixels. Up and Down adjust the size,
Left and Right switch alignment. Ctrl+M toggles monospace, Ctrl+B bold
and Ctrl+I italic while the editor is open. Home restores the original
settings. Enter applies the style to all selected text layers and
their linked copies. Escape cancels the draft. Designer checks that
the new line heights fit every affected artboard before accepting them.

Click **Edit** beside a text layer or press Enter or Ctrl+E to edit up to 1024
characters. Enter inserts a hard break. Ctrl+Enter applies the draft as
one undoable change and grows the box if it needs more lines. Escape
discards it. The preview shows the first lines at the layer's width,
capped at the preview width. The line count measures the actual layer.

In **Type**, choose how each layer gets its height.

* **Auto height** (Ctrl+H inside Type) measures the text again when
  content, style or width changes. A stretched column uses its inner
  width first, then moves the following layers to maintain the gap.
  Bottom-pinned text keeps its bottom edge. Auto height controls H.
* **Fit text** (End) measures the selection once at its current width.
* Page Up and Page Down set a fixed number of visible lines from 1 to
  32. Resizing with the handle or H field snaps to whole lines. A fixed
  box clips extra lines until you enlarge it or fit it again.

Ctrl+Up and Ctrl+Down adjust the extra pixels between baselines.
Linked copies keep their own sizing mode and share the text and style.
A resize that cannot fit the content inside its parent keeps the last
valid arrangement. Free-positioned siblings retain their coordinates.

Run `pythrust run examples/native-ui/adaptive.pyr` and narrow the window.
The divider, button and panel bottom follow the paragraph. To try the same behavior
in Designer, select the paragraph, press Ctrl+I and toggle **Auto height**.
In your own program set `layer.auto_height = True` on a heading or label,
then call `board.reflow(-1, board.width, board.height)` after changing
content or constraints. The call returns false without moving the layers
if the resulting arrangement is too large.

For custom drawing use
`ui.styled_text(x, y, width, size, color, text, face, align)`.
For a retained text layer, `layer.typography(size, face, align)` sets its
style and line height. Add 1 for monospace, 2 for bold and 4 for italic.
Alignment is 0 for left, 1 for center or 2 for right. The native renderer
uses installed faces and falls back to available glyphs. Use
`layer.paragraph(lines, extra)` to reserve lines with 0–32 extra pixels
per line. `ui.wrap_text(text, width, size, face)` returns the measured
lines, respecting explicit breaks and splitting oversized words.
Single-line text clips at the right edge. HTML exchange carries CSS
line height, wrapping and explicit breaks. User-selected font files
and rich text spans remain open.

### Color tokens and themes

Open the themed sample with `pythrust workbench --design examples/native-ui/colors.pyr`.
Select **Save preferences** and open **Colors** (Ctrl+T or F3). The Orchid
token supplies the button color, the section label and the fill around
the action buttons. Switch between Light and Dark to preview the pair.
Each token has separate six-digit RGB values for ink and panel fill in
each theme. The preview uses the last valid entry while you type.

* **New token** (Ctrl+N) adds a named pair. Tab moves between fields.
  Scroll the list to reach additional tokens. A document holds up to 32.
* **Apply** (Enter) updates the theme and all uses across the document.
  **Apply + bind** (Ctrl+Enter) also assigns the chosen token to the
  selection, including linked instances. Escape discards the draft.
  Ctrl+Z after applying restores the previous theme and bindings together.
* **Remove token** (Ctrl+D) is available for custom tokens. Pick a
  replacement from the list or use Up and Down, then choose **Replace**
  (Enter). Apply to update references across all artboards. The four
  built-in slots can be edited and renamed but remain available.
* For controls with an accent, slot zero keeps the default Accent.
  Other slots supply that control's accent. Panel layers use the fill.
  Buttons use the ink as a background and choose a contrasting label.

In PythRust, `board.tokens` is a shared `ui.ColorTokens` object. Call
`board.tokens.define(4, "Orchid", "7944A4", "F1E3FC", "DDB4FF", "41245D")`
to append slot 4 to the four built-ins. Set `board.tokens.dark = True`
to activate its dark pair. Layer rows reference a slot by number, so
renaming a token preserves every binding. Unmodified light palettes
need no additional source lines.

### HTML exchange

Press F10 or click **HTML**. Ctrl+C copies the selected markup for the
current board. Paste or edit a fragment and press F6 to import it as a new
artboard. Escape cancels. A failed import leaves the original intact.
Ctrl+Z undoes a successful import.

The parser accepts up to 65,536 characters. Try this fragment

```html
<section style="width: 400px; height: 200px; padding: 20px; gap: 12px">
  <h2>Release notes</h2>
  <button>Read more</button>
</section>
```

Use simple containers, headings, labels, paragraphs, buttons, text inputs,
checkboxes, range controls, progress bars, horizontal rules and embedded
PNG images. For images use an `img` tag with a `data:image/png;base64,`
source and `object-fit` set to `contain`, `cover` or `fill`. Cropped images
export the visible region in `src` and keep the original in `data-original`
with a `data-crop` rectangle. Both count toward the fragment limit.
**The original pixels remain accessible to recipients.** Quote
attributes. Use whole pixels for sizes, offsets, padding and gaps. The
importer handles simple vertical stacks, explicit positions and three-
or six-digit hex colors. HTML exported by Designer preserves color pairs.
On import, a conflicting token gets a new name and slot while the receiving
document keeps its theme. The importer does not run scripts, load resources or implement
browser layout, cascading stylesheets or responsive rules. The data-pins attribute preserves native constraints on reimport. HTML copies
are independent of the Shared library. Keep the .pyr file for linked edits.

### Source format

Both preview and exported code use `ui.Artboard` and `ui.Layer`. The source
itself stores the design. Each `board.add` row carries a numeric ID, kind,
x, y, width, height, palette index, value, escaped label, optional parent ID
and optional shared widget ID. A final resize field stores horizontal mode
(0 left, 1 right, 2 stretch) plus three times vertical mode (0 top, 1 bottom,
2 stretch). Existing rows without pins keep their original behavior.
Image rows append an optional `|~cX,Y,W,H` crop followed by `|~i` and the
original Base64 PNG data or `svg:` and Base64 SVG data. Their value selects
Fit (0), Cover (1) or Fill (2).
A multi-screen file uses `ui.Storyboard` and stores the one-based destination
in the button value. Zero means no link. The reader
checks the complete generated source before visual editing. Custom programs
and files with extra logic stay intact. Keep an editable layout copy before
adding application logic. Never run untrusted source to import a design.

The [clipping-paper editor](https://github.com/Rusty-Mill/clipping-paper/tree/main/ui)
informed the interaction model. Designs are limited by the Workbench
file size (1 MiB), 64 layers per artboard and a 64-edit undo history.
There is no fixed eight-screen limit.
It does not read agentcanvas JSON. The server, agent editing, browser
capture and collaborative history remain separate.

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
| `TextBox(text, multiline)` | Use `place(x, y, w, h)`, `draw()` and `update(event)`. Selection, clipboard, bounded undo/redo, arrow keys, Home, End, mouse drag and scrolling are handled in PythRust. Set `source` for code line colors. Enable `soft_wrap` on a multiline box to wrap long lines at the available columns while preserving the original buffer, selections and offsets. |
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
documents. Try `pythrust workbench ci/ui/preview-example.md`.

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
client and terminal core. Its source is `rusty_mux_pythrust` in rusty_mill
(D502). Only the bundled Workbench can invoke it.
Ordinary UI applications and compiler builds have no rusty_mill dependency.

Keep `PythRust` and `rusty_mill` in sibling directories. With Rust 1.98.1+
and the rusty_mill release server already built, run from PythRust in PowerShell.

```powershell
cargo build --locked --workspace
cargo build --locked --manifest-path ../rusty_mill/Cargo.toml -p rusty_mux_pythrust --target-dir target
.\tools\workbench.ps1 examples/native-ui/counter.pyr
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
and Shift-click selection. Tracked Ctrl-clicks end in ` ctrl`. Use
`Window.track_motion` for hover events.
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

For an isolated live check, run `python ci/ui/verify_mux.py
SOCKET CLIENT` against a disposable local test server. CLIENT is the built
`pythrust-mux` path. This creates shells, verifies both split directions
and sibling identities, checks stacking and docking from a second client,
echoes markers, releases focus, reattaches to the
original block, resizes and exits.

## Logsum

[Logsum desktop](../apps/logsum_desktop.pyr) uses the existing
[CLI summarizer](../apps/logsum/logsum.pyr). Choose Service or Status for
grouping. The default measure is ms. Check Measure status codes to aggregate
integer status values instead. Changing grouping, changing the measure or
reloading reads the file. Filtering is local and preserves the original
results. Ctrl+F focuses the filter. Escape clears it before closing the
window. Invalid data, empty results and file errors have distinct states.

## Build and distribution

The native UI is a default Cargo feature of the compiler. To leave out its
window, font, clipboard and image libraries, build with
`cargo build --locked -p pythrust-compiler -p pythrust-rt --no-default-features`. That
compiler still checks and builds programs that import `ui`; it cannot `run`
them or open Workbench.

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

Run `cargo test --lib interp::ui::studio` and `cargo test --bin pythrust workbench_protects`
for file, cancellation and draft tests. Run
`cargo test --manifest-path crates/pythrust-surface/Cargo.toml` for input
and scaling checks. With other Workbench windows closed, run
`python ci/ui/verify_close.py target/debug/pythrust`
(append `.exe` on Windows) to send two OS close requests, then save and
verify a temporary draft. Run `verify_scale.py` in the same folder with
the same argument to check a real resize at 2×. Linux uses X11 and xdotool.

The current surface supports one window per UI thread. Widgets are custom
drawn. There is no platform accessibility tree, full text shaping or
multi-document editor. Text positions count Unicode code points, not
grapheme clusters. UI tests on Linux under WSL do not establish support for
every compositor or screen scale.

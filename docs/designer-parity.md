# Native Designer parity

See the [prioritized gap register](designer-gaps.md) for effort estimates,
remaining workflows, protocol coverage and verification criteria.

Track behavior against [Paper](https://paper.design/), its
[components](https://paper.design/blog/components), and the
[clipping-paper feature inventory](https://github.com/Rusty-Mill/clipping-paper#status).
The reference README blob reviewed was `58e70c455acba6f24f8d2d6906b20b9f040d7a11`.
This is a working inventory. A passing sample covers that workflow only.

| Workflow | Current evidence | Remaining checks and features |
|---|---|---|
| Canvas | Multi-artboard view, pan, pointer zoom up to 400%, board positioning, arrangement, layer transfer, named boards with search and reorder, link picker and ten-screen tour | Page folders, multi-board selection, larger documents |
| Selection and layer tree | Marquee, multi-drag, grouping, snapping, ordering, inherited visibility and locks, independent names, folding, cross-artboard search and keyboard traversal. collection.pyr demonstrates range selection, per-row toggles and batch naming with preview and undo. stacks.pyr covers point selection, keyboard inspection and revealing folded descendants | Compare selection behavior in complex reference documents and verify cross-platform input |
| Layout | Nested resize pins, row and column stacks, gap, padding, cross alignment, auto-height text and nested height-fitting rows and columns in adaptive.pyr and UI tests. collection.pyr covers wrapping rows, automatic and fixed grid tracks in the inspector, and main-axis spacing. spans.pyr exercises responsive row and column spans, the F11 picker and nested panels. weighted.pyr uses bounded proportional widths inside a nested row. agenda.pyr splits a column between height-limited panels with pinned content. captions.pyr measures controls with the drawing font in wrapping and weighted rows. toolbar.pyr nests content-sized button rows in a wrapping panel. UI tests cover right-pinned columns and Fill minima | Bounds for free and grid layouts, intrinsic grid sizing and content-aware minimum sizes |
| Components | linked-cards.pyr shares content across nested trees, overrides.pyr keeps text, color, typography or initial values local with Ctrl+U and reset. variants.pyr switches linked widget properties while preserving local values. delivery.pyr switches matching descendants of a panel in one undoable edit, including a nested control, local title and button navigation. structure.pyr previews and applies child additions, ordering and optional removal to same-variant panels. library.pyr imports shared trees from saved Designer files with local IDs, undo and palette merging. refresh.pyr reviews and applies shared properties across artboards from a linked sibling file. library-tree.pyr adds nested linked children and follows library order in an optional structure review. reconcile.pyr moves a linked checkbox between parents and previews local retention or removal of obsolete children. Ctrl+W lists linked files with automatic size and timestamp checks. A second content check prevents applying a stale review | Automatic structural propagation, independent selection of canonical variant sources, persistent definitions independent of instances, timestamp-preserving change detection and resolving ambiguous moves across repeated components |
| Appearance | colors.pyr uses shared named ink and fill tokens, light and dark modes, multi-layer binding, document-wide token replacement and removal, heading and label size, alignment, mono, bold and italic with CSS exchange. typography.pyr demonstrates measured wrapping, multiline editing, line spacing and fit to text | Named text styles, font selection, rich text spans, gradients, borders, effects |
| Media | Native control drawing and editable embedded PNG and static SVG layers with Fit, Cover, Fill, alpha, non-destructive rectangular crops, ratio presets and board export. vectors.pyr embeds a scalable illustration with paths and gradients. Ctrl+6 selects individual shapes, changes paint, opacity and stroke width, moves shapes and edits path commands. Ctrl+5 supports dragging and nudging anchors and quadratic and cubic Bézier handles, midpoint insertion and anchor deletion. curves.pyr demonstrates inserting and dragging an anchor on a Bézier curve. Widgets creates editable rectangles, ellipses and triangles. Artboard.place_path accepts custom path commands | Freehand and pen drawing, live SVG text, symbol instances, filters and higher-quality bitmap resampling |
| Interchange | F10 inert fragment exchange for ten widget types including PNG images and SVGs with PNG previews, palette metadata and static hex color import | Web layout fidelity, JSX, clipboard interoperability, agentcanvas document import |
| Capture and comparison | Ctrl+M captures a window-local artboard reference. Overlay, split and pixel differences work across boards at logical resolution. Ctrl+N opens static PNG references and exports artboards, saved snapshots and comparison views. Ctrl+Space positions and scales the reference with pointer, keyboard, center and fit controls. compare.pyr demonstrates aligned drawing and PNG export. references.pyr includes three named views. Ctrl+8 stores linked or embedded PNGs and comparison settings with undo, removal and explicit reopening. The portable view retains its pixels when the design moves without adjacent images | Browser page capture, larger references, shared storage across embedded views, additional image formats |
| Agent tools | Local programmatic PythRust layout API | MCP tool contracts, resources, change events, editor requests, parity fixtures |
| History and collaboration | Session undo and redo, explicit file saves | Per-actor edit history, recovery, comments, presence, shared editing |

## Verification

Run `apps/ui_test.pyr` through the interpreter and its native build. Run
Workbench and UI interop tests, check examples, and render affected
workflows with `artifacts/native-ui/verify_preview.ps1`. Include rejected
edits, undo, save and reopen, and verify that operations affect only the
intended layers. Compare each remaining workflow against its reference
before closing it. Keep external services and private user documents out
of local smoke tests.

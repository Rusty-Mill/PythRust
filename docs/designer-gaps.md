# Designer parity gap register

**30 December 2026 · 68 open work packages · 28 missing, 35 partial, 5 verification-only.** This covers native PythRust Designer and the reusable UI library against both clipping-paper and Paper. The baseline is the working tree at `bb073f6`, including local changes through editable shape creation. This is a source review, not a new product test run.

**Allow roughly 200–450 engineer-weeks for planning.** At 46 delivery weeks per year, that represents about 4–10 full-time engineer-years of effort. The range is a first sizing pass, not a delivery commitment. The hardest unknowns are CSS and font fidelity, real-time editing, shader coverage, and compatibility with external products. There is no defensible percentage complete without a measured baseline.

## Where to start

1. Run H04 first. Pin fixtures and record today's results for a nested responsive card, rich text, a component instance, an SVG and a two-page document.
2. Implement A01–A04 behind the existing file reader. Prove a legacy design survives opening, one edit, undo, save, simulated interruption and reopening.
3. Use the same card to work through C01, F01 and G01–G02. Have an agent add it, a human edit it and both clients read back identical geometry and content. Re-estimate after this slice.
4. Continue the remaining P1 items alongside P2 editor work. Plan P3 dependencies early, especially service access and collaboration. All three priorities are in scope.

| Delivery area | Open | Missing | Partial | Verify | Engineer-weeks |
|---|---:|---:|---:|---:|---:|
| A · Document model and reliability | 9 | 4 | 5 | 0 | 23–48 |
| B · Canvas and direct manipulation | 8 | 2 | 5 | 1 | 12–30 |
| C · Layout and visual rendering | 9 | 4 | 5 | 0 | 29–68 |
| D · Text, themes and components | 10 | 1 | 9 | 0 | 29–64 |
| E · Vectors, imagery and generation | 6 | 1 | 5 | 0 | 14–30 |
| F · Capture, exchange and delivery | 10 | 6 | 4 | 0 | 39–90 |
| G · Agent access and compatibility | 9 | 7 | 2 | 0 | 28–61 |
| H · Collaboration and operational quality | 7 | 3 | 0 | 4 | 25–59 |
| Total | 68 | 28 | 35 | 5 | 199–450 |

| Priority across the same work | Open | Missing | Partial | Verify | Engineer-weeks |
|---|---:|---:|---:|---:|---:|
| P1 · Shared foundations | 15 | 4 | 10 | 1 | 47–104 |
| P2 · Editor and integration | 41 | 13 | 25 | 3 | 100–217 |
| P3 · Extended workflows and services | 12 | 11 | 0 | 1 | 52–129 |

**Reading the list.** Missing means no equivalent workflow was found in the reviewed product. Partial means a related workflow exists and the row describes remaining behavior. Verify means coverage is insufficient to determine the shortfall. Each item is counted once, even if both targets require it. The reference column points to the primary evidence, with the key below. Priorities and estimates are engineering judgments.

Each size includes implementation, local tests and review of that change. M = 1–3 engineer-weeks, L = 3–6, XL = 6–16. Totals sum the bands without a staffing multiplier. Verification rows cover cross-product checks, excluding fixes they may uncover. Costs for hosted services, accounts, licensing, ongoing operations and future reference releases are excluded.

## Reference key

- **C** · [clipping-paper status and editor](https://github.com/Rusty-Mill/clipping-paper#status)
- **R** · [recorded parity harness](https://github.com/Rusty-Mill/clipping-paper/tree/main/parity)
- **B** · [Paper build log](https://paper.design/build-log)
- **D** · [components](https://paper.design/docs/components)
- **T** · [tokens](https://paper.design/docs/tokens)
- **V** · [vector editing](https://paper.design/docs/svg)
- **H** · [paste](https://paper.design/docs/paste)
- **S** · [Snapshot](https://paper.design/snapshot)
- **M** · [MCP](https://paper.design/docs/mcp)

The [current capability inventory](designer-parity.md) and [UI guide](ui.md) describe what already works. Examples live in [examples/native-ui](../examples/native-ui/). The clipping-paper README blob reviewed was `58e70c455acba6f24f8d2d6906b20b9f040d7a11`. Its status table, implementation modules and parity notes provide a more current baseline than its introductory summary.

## A · Document model and reliability

Designer saves native source and keeps up to 64 session history entries. The source reader caps length at 1,048,576 characters, with up to 64 layers per board. See [history and inserts](../apps/designer.pyr) and [Artboard.restore](../stdlib/ui.pyr).

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| A01 | P1 | Partial | L | C | Map native widgets, nested HTML nodes, rich text runs, SVG children, style values and metadata to a versioned document. Preserve existing Designer files on migration. |
| A02 | P1 | Missing | L | C | Import and export agentcanvas JSON with stable document, node and placement IDs, ordered siblings, deletion markers and invalid-tree diagnostics. |
| A03 | P1 | Partial | L | C | Route UI and agent edits through one validated transaction model. Replay, invert and reject conflicting operations without partial writes. |
| A04 | P1 | Partial | M | C | Autosave atomically, recover interrupted writes and restore matching history after restart. Exercise stale, corrupt and oversized history. |
| A05 | P1 | Missing | L | C | Undo or redo one actor’s work without reverting another’s unrelated edits. Report conflicts and retain attribution. |
| A06 | P1 | Partial | L | C | Separate files, pages and artboards. Add page tabs, rename, reorder, copy, delete and per-page viewport and selection state. |
| A07 | P1 | Partial | L | C | Lift small-document limits with lazy rendering, viewport culling, shared assets and incremental updates. Benchmark hundreds of boards and large pasted trees. |
| A08 | P2 | Missing | L | C | Manage multiple open designs, active and background file targeting, stable folder IDs, creation, duplication, moves, archiving and restoration with history intact. |
| A09 | P3 | Missing | M | B | Add a searchable file dashboard, thumbnails, page icons and dividers. Retain tab state and background editing. |

## B · Canvas and direct manipulation

The [selection and canvas code](../stdlib/ui.pyr) already supports range selection, marquee, batch moves, alignment, board navigation and zoom. Compare the collection, stacks and tour examples.

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| B01 | P2 | Partial | M | C | Select multiple boards by title, marquee, modifier and select-all. Move, duplicate, delete, align and distribute the group as one edit. |
| B02 | P2 | Partial | M | C | Add eight resize handles, live size and parent indicators, aspect constraints and proportional group bounds resizing. |
| B03 | P2 | Missing | L | C | Scale nested content including typography and spacing while preserving relative units, URLs and token bindings. |
| B04 | P2 | Missing | L | C | Rotate layers with a pivot, angle readout and constrained increments. Match hit testing, snapping, clipping and export. |
| B05 | P2 | Partial | M | C | Draw nested frames or boards by dragging. Place text with a click and edit in context with predictable focus and cancellation. |
| B06 | P2 | Partial | M | C | Complete in-flow drag insertion, cross-parent placement, duplicate offsets, resize snapping, sibling guides and consistent modifier behavior. |
| B07 | P2 | Partial | M | B | Manipulate padding and gap on canvas. Show measured distances and keep the inspector synchronized. |
| B08 | P2 | Verify | M | C | Compare overlapping, locked, folded and multi-selected descendants, deep reparenting, undo, keyboard traversal, pinch and pan on supported platforms. |

## C · Layout and visual rendering

[Artboard layout](../stdlib/ui.pyr) has stacks, wrapping, tracks, spans, pins, proportional sizing and measured controls. The adaptive, spans, weighted and toolbar examples cover these paths.

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| C01 | P1 | Partial | XL | C | Extend the native layout model to match measured CSS flex, block, absolute and inline flows, relative lengths, box sizing, alignment, wrapping and overflow. |
| C02 | P2 | Partial | L | C | Handle intrinsic grid tracks, min/max sizing in free and grid layouts, content minima and responsive nesting. Compare geometry across viewport widths. |
| C03 | P2 | Partial | M | C | Expose typed, mixed-value inspector controls for dimensions, modes, independent sides and corners, clipping and multi-edit. |
| C04 | P2 | Missing | L | C | Add independent borders, corner radii, multiple ordered fills, background images, alpha, blend modes and clipping across native and exported output. |
| C05 | P2 | Partial | L | B | Author linear, radial and other supported gradients with draggable stops, transforms, sampling and reorderable fills. Preserve imported gradients. |
| C06 | P2 | Missing | M | C | Edit mesh gradient color points, drag them and reproduce the result in export. |
| C07 | P2 | Missing | L | B | Add layered inset and outer shadows, blur, filters and backdrop effects with ordering and compositing tests. |
| C08 | P2 | Partial | L | C | Offer OKLCH and wide-gamut editing, gamut warnings, eyedropper, selection-wide color replacement and consistent sRGB/P3 conversion. |
| C09 | P3 | Missing | XL | B | Implement editable live shader fills, parameter and color controls, animation, reduced motion and deterministic still frames. Inventory each shipped effect separately. |

## D · Text, themes and components

[Designer](../apps/designer.pyr) has multiline editing, light/dark color pairs, linked trees, variant switching, local overrides and reviewed library updates. See typography, colors, delivery and reconcile.

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| D01 | P1 | Partial | L | B | Edit rich text runs and selections, line breaks and pasted inline formatting. Preserve spans through edits, save and agent updates. |
| D02 | P2 | Partial | L | B | Discover and preview local and web fonts with family, fallback, weight, variable axes, optical size and OpenType controls. |
| D03 | P2 | Partial | L | B | Match shaping, baselines, wrapping, casing, tracking, truncation, alignment and text metrics at each export scale. |
| D04 | P1 | Partial | L | T | Extend colors to radius, spacing, container, breakpoint, font family, weight, size, line height and letter spacing. Reconcile the separate clipping-paper token schema. |
| D05 | P2 | Partial | M | C | Add arbitrary named modes, per-mode overrides, token search, detach, bulk changes and references that survive rename and deletion. |
| D06 | P2 | Partial | M | T | Copy themes across files and round-trip CSS variables and agent token updates with collision and invalid-value handling. |
| D07 | P1 | Partial | L | D | Give each component a durable main definition, independent of placed instances. Support main navigation, instance creation, detach and canonical variants. |
| D08 | P2 | Partial | L | D | Expose typed props and editable slots, including empty placeholders, nested content, reset and per-instance overrides. |
| D09 | P2 | Partial | L | D | Push overrides to the main definition and propagate structural changes without losing local content. Resolve repeated children, reparenting and stale library updates. |
| D10 | P3 | Missing | XL | D | Map code components, props and slots into designs and push reviewed changes back through agents with reproducible project fixtures. |

## E · Vectors, imagery and generation

[VectorEditor](../stdlib/ui.pyr) and [surface SVG](../crates/pythrust-surface/src/svg.rs) support primitives, editable paths, point insertion and deletion, crops and embedded SVGs. The curves, images and compare examples cover different parts of this workflow.

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| E01 | P2 | Partial | L | V | Draw open and closed paths with a pen, mirrored drag handles, angle constraints, backtracking and pixel snapping inside existing SVGs or on blank canvas. |
| E02 | P2 | Partial | M | C | Add nearest-path entry, linked or broken handles, corner conversion, segment dragging, subpath deletion and preservation of unaffected arc commands. |
| E03 | P2 | Partial | L | C | Expose individual SVG children as addressable layers with geometry, transforms, paint, selection colors and consistent export. Test unsupported SVG features explicitly. |
| E04 | P2 | Partial | L | B | Import and paste JPEG, GIF, WebP, HEIC and HEIF alongside PNG and SVG. Match orientation, alpha, resampling and image fill behavior. |
| E05 | P2 | Partial | M | C | Support clipboard and file references as locked boards, automatic sizing and shared pixels. Exclude references from export and match the 40/255 threshold, five worst grid regions and comparison triptych. |
| E06 | P3 | Missing | L | B | Add raster and SVG generation, source image inputs, progress, cancellation, retries and editable placement. Verify vectorization separately from SVG import. |

## F · Capture, exchange and delivery

[HTML exchange](../apps/layout_html.pyr) handles a restricted widget fragment. PNG output and reference comparisons already work. A bitmap snapshot does not retain an editable page tree.

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| F01 | P1 | Partial | XL | C | Import nested HTML with inline CSS, attributed elements, mixed text, SVG and images. Report dropped content, reject active content and preserve safe attributes. |
| F02 | P2 | Partial | L | C | Export editable round-trip HTML and JSX with IDs, names, styles, tokens, hidden-layer rules and tested attribute escaping. |
| F03 | P2 | Missing | L | B | Copy selection as React CSS, Tailwind or PNG from context and export menus. Verify output in a consuming project. |
| F04 | P2 | Partial | L | H | Route system clipboard HTML, SVG, text, raster and internal layer formats into selected frames or new boards with correct ordering and undo. |
| F05 | P3 | Missing | L | H | Paste Figma selections with nested editable layers, assets and clear degradation for unsupported content. |
| F06 | P2 | Missing | XL | S | Capture live pages and selected subtrees with computed styles, fonts, pseudo-elements, image assets and local development images. Import them as editable layers. |
| F07 | P2 | Partial | L | C | Export selected layers, boards and batches at scale or target dimensions with transparent PNG, JPEG, WebP, SVG and collision-safe naming. |
| F08 | P2 | Missing | L | C | Export individual and combined PDFs with expected page sizes, ordering, text, effects and image fidelity. |
| F09 | P3 | Missing | L | B | Add AVIF and reusable per-layer export settings. Verify supported formats, quality and persistence against Paper. |
| F10 | P3 | Missing | XL | B | Export animated frames and shaders to video with duration, resolution, frame rate, progress and cancellation. Compare supported codecs and timing. |

## G · Agent access and compatibility

The [local UI API](../stdlib/ui.pyr) provides direct calls. No compatible Designer endpoint was identified for either reference contract. The integration estimates here assume domain operations funded in the other sections.

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| G01 | P1 | Missing | L | C | Expose a local design service over stdio and loopback HTTP with session identity, file targeting, resource subscriptions, change events and reconnection. |
| G02 | P1 | Missing | L | C | Implement the native agentcanvas tool adapter for reads, writes, files, history, requests, comments, references and presence. Reuse the product operations above. |
| G03 | P2 | Missing | L | C | Implement the separate Paper-compatible adapter with input schemas, guide discovery, response envelopes, content hashes, errors, bounds and tool-specific defaults. |
| G04 | P2 | Partial | L | C | Return measured trees, computed styles, selection, font metadata, fill images and style or text search including resolved tokens and result limits. |
| G05 | P2 | Partial | L | C | Produce agent screenshots with matching crop, scale, format, font rendering and comparison metrics. Validate on the recorded reference screens. |
| G06 | P2 | Missing | M | C | Show agent selections, activity and working indicators, track completion, recover from stale sessions and reduce motion on request. |
| G07 | P2 | Missing | L | C | Implement persistent Generate requests with claim, placeholder, retry, cancellation, completion and restart behavior for design and SVG requests. |
| G08 | P3 | Missing | L | M | Connect agents in the editor, show connection status and configure local integrations. Test content and token round trips with supported clients. |
| G09 | P3 | Missing | XL | M | Support authorized remote and browser agent sessions, access revocation and background file work while the desktop is closed. |

## H · Collaboration and operational quality

[Workbench](../apps/workbench.pyr) provides local editing. [UI tests](../apps/ui_test.pyr), [Workbench tests](../crates/pythrust-compiler/src/ui.rs) and the [Windows preview harness](../artifacts/native-ui/verify_preview.ps1) provide regression evidence for individual workflows.

| ID | Priority | State | Size | Ref | Remaining behavior and acceptance check |
|---|---|---|---|---|---|
| H01 | P2 | Missing | L | C | Persist attributed comment threads with anchors, replies, resolution, reopening, deletion, search, filters, sorting and agent access. |
| H02 | P3 | Missing | XL | B | Provide team workspaces, invitations, admin, editor, viewer and external view-only roles with enforced file sharing and revocation. |
| H03 | P3 | Missing | XL | B | Synchronize concurrent human edits, cursors and selections with reconnect, conflict handling, durable storage and isolation between teams. |
| H04 | P1 | Verify | M | R | Build a repeatable comparison runner using reference documents, normalized tool replies, state transitions and pixel differences. Establish the baseline before development. |
| H05 | P2 | Verify | L | R | Replay both tool surfaces, invalid inputs and screenshots against pinned captures. Record all deviations including untested workflows. |
| H06 | P2 | Verify | L | C | Exercise real clipboard, fonts, keyboard, pointer, high DPI, accessibility and large-file performance across supported native platforms and both execution modes. |
| H07 | P3 | Verify | L | B | Validate end-to-end shared editing, agent workflows, exports and recovery against the current authorized Paper product. Recheck release changes and resolve unknowns. |

## Protocol coverage appendix

These are acceptance cases for G01–G09 and H05, already counted above. The two contracts contain **41 operations each**. Shared names can have different arguments and responses. Exercise each with valid input, invalid input, correct file targeting, documented output and any resulting state, undo behavior and events.

### Native agentcanvas tools

From the [server tool modules](https://github.com/Rusty-Mill/clipping-paper/tree/main/crates/server/src/tools).

- **comments** · `get_comments`, `add_comment`, `set_comment_status`, `delete_comment`
- **export** · `get_html`, `get_jsx`
- **files** · `list_files`, `open_file`, `create_file`
- **history** · `undo`, `redo`
- **pages** · `create_page`, `update_page`, `delete_page`
- **presence** · `set_selection`, `set_working`
- **read** · `get_overview`, `get_tree`, `get_node`, `find_nodes`, `get_tokens`
- **reference** · `place_reference`, `compare_to_reference`
- **requests** · `request_generation`, `get_requests`, `start_request`, `finish_request`, `cancel_request`
- **screenshot** · `get_screenshot`
- **write** · `create_nodes`, `write_html`, `update_styles`, `set_text`, `set_svg`, `update_node`, `move_nodes`, `duplicate_nodes`, `delete_nodes`, `set_tokens`, `delete_tokens`, `set_modes`

### Paper-compatible tools in clipping-paper

From [tools.json](https://github.com/Rusty-Mill/clipping-paper/blob/main/crates/server/src/paper/tools.json), blob `bf235a4d959e9b0cf3e8801d239e45693bfda93c`. Recheck the live Paper listing before sign-off. This snapshot cannot establish that the current service has exactly the same operations.

- **Files** · `open_file`, `list_resources`, `create_file`, `create_folder`, `rename_resource`, `archive_resources`, `unarchive_resources`, `move_resources`
- **Pages** · `create_page`, `update_pages`, `arrange_pages`
- **Inspection** · `get_basic_info`, `get_selection`, `get_node_info`, `get_children`, `get_screenshot`, `get_jsx`, `get_tree_summary`, `get_computed_styles`, `get_fill_image`, `find_nodes`
- **Comments** · `list_comment_threads`, `get_comment_thread`, `list_comment_thread_authors`, `set_comment_thread_status`
- **Fonts, guides and exports** · `get_font_family_info`, `get_guide`, `export`, `export_combined_pdf`
- **Edits and activity** · `write_html`, `create_artboard`, `delete_nodes`, `set_text_content`, `rename_nodes`, `update_styles`, `duplicate_nodes`, `move_nodes`, `finish_working_on_nodes`
- **Tokens** · `get_tokens`, `create_tokens`, `set_tokens`

## Uncertainty and closure

- Paper's public docs and build log establish shipped workflows. Authenticated screens, private service behavior and every shader preset have not been exhaustively inspected. Reconcile these in H07. The separate [components announcement](https://paper.design/blog/components) and the [MCP guide](https://paper.design/docs/mcp) extend beyond the captured protocol.
- The two targets differ. Named modes are supported in clipping-paper even though Paper’s token docs describe them as planned. Figma paste, remote agents and video export are Paper requirements even where clipping-paper lacks them. Do not count a shared requirement twice.
- Keep roadmap-only boolean operations, vector networks, mirroring, shape builder and grouped theme classes separate from shipped requirements. A standalone freehand brush, extra SVG effects and named style bundles need direct reference evidence before adding independent estimates.
- Close a row only after matching a concrete reference fixture or documented behavior, recording the example and test, and checking a failure case. For UI changes verify interpreted and compiled behavior, rendered output, undo, save and reopen where applicable. Use disposable files and authorized test workspaces. Update both tables as rows close.

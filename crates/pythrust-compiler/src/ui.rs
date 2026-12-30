//! A bundled PythRust source module. Read no files and run no Cargo during check.
use crate::modules::{Graph, Local};
use crate::sources::{lex_at, Sources};
use pythrust_compiler::ast::Binding;
use pythrust_compiler::interop::runtime::File;
use pythrust_compiler::parser;

pub(crate) const SURFACE: &str = "_pythrust_surface";

/// Resolve only an otherwise unbound ui import. Existing local modules,
/// explicit bindings and Python stubs keep their usual precedence.
pub(crate) fn include(
    graph: &mut Graph,
    import: &pythrust_compiler::ast::Ident,
    sources: &mut Sources,
    bindings: &mut Vec<Binding>,
) -> Result<(), String> {
    if graph.foreign.iter().any(|i| i.name == SURFACE)
        || graph
            .locals
            .iter()
            .chain(&graph.python)
            .any(|l| l.name == SURFACE)
    {
        return Err(format!(
            "pythrust: `{SURFACE}` is private to the bundled ui module\n"
        ));
    }
    let text = include_str!("../../../stdlib/ui.pyr");
    let base = sources.add_module("<stdlib/ui.pyr>", text, "ui");
    let tokens = lex_at(text, base).map_err(|d| sources.render(&d))?;
    // Going in first moves every local module the hoists name along.
    for hoist in &mut graph.hoists {
        hoist.0 += 1;
    }
    graph.locals.insert(
        0,
        Local {
            name: import.name.clone(),
            tokens,
            import: import.clone(),
        },
    );
    let stub = include_str!("../../pythrust-surface/surface.pyr");
    let base = sources.add("<stdlib/surface.pyr>", stub);
    let tokens = lex_at(stub, base).map_err(|d| sources.render(&d))?;
    bindings.push(parser::parse_stub(&tokens, SURFACE).map_err(|d| sources.render(&d))?);
    Ok(())
}

/// Use the runtime's content-addressed extraction and locking for the
/// platform crate too. An override must not supply files in this subtree.
pub(crate) fn add_surface(files: &mut Vec<File>) -> Result<(), String> {
    if files.iter().any(|f| {
        f.path
            .split('/')
            .next()
            .is_some_and(|p| p.eq_ignore_ascii_case("ui-surface"))
    }) {
        return Err("pythrust: runtime override contains reserved ui-surface directory\n".into());
    }
    for (path, text) in [
        (
            "ui-surface/Cargo.toml",
            include_bytes!("../../pythrust-surface/Cargo.toml").as_slice(),
        ),
        (
            "ui-surface/src/lib.rs",
            include_bytes!("../../pythrust-surface/src/lib.rs").as_slice(),
        ),
    ] {
        files.push(File {
            path: path.to_owned(),
            text: text.to_vec(),
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(())
}

/// This graph is closed over bundled source. The edited file and its
/// directory are never considered when loading the workbench's modules.
pub(crate) fn workbench(args: &[String]) -> Result<std::process::ExitCode, String> {
    run_workbench(args, include_str!("../../../apps/workbench.pyr"))
}

fn run_workbench(args: &[String], main: &str) -> Result<std::process::ExitCode, String> {
    use pythrust_compiler::{ast::Ident, interp, Span};
    let design = args.first().is_some_and(|arg| arg == "--design");
    if args.len() > 1 + usize::from(design) {
        return Err("usage: pythrust workbench [--design] [file.pyr|file.md]".into());
    }
    let mut sources = Sources::new("<workbench.pyr>", main);
    let mut graph = Graph {
        main: lex_at(main, 0).map_err(|d| sources.render(&d))?,
        locals: vec![],
        python: vec![],
        foreign: vec![],
        packages: vec![],
        hoists: vec![],
    };
    let mut rust = Vec::new();
    let import = Ident {
        name: "ui".into(),
        span: Span { start: 0, end: 0 },
    };
    let html = include_str!("../../../apps/layout_html.pyr");
    let base = sources.add_module("<layout_html.pyr>", html, "layout_html");
    graph.locals.push(Local {
        name: "layout_html".into(),
        tokens: lex_at(html, base).map_err(|d| sources.render(&d))?,
        import: Ident {
            name: "layout_html".into(),
            span: import.span,
        },
    });
    let designer = include_str!("../../../apps/designer.pyr");
    let base = sources.add_module("<designer.pyr>", designer, "designer");
    graph.locals.push(Local {
        name: "designer".into(),
        tokens: lex_at(designer, base).map_err(|d| sources.render(&d))?,
        import: Ident {
            name: "designer".into(),
            span: import.span,
        },
    });
    include(&mut graph, &import, &mut sources, &mut rust)?;
    let stub = "temper def request(action: str, value: str) -> str raises OSError: ...\n";
    let base = sources.add("<studio.pyr>", stub);
    let tokens = lex_at(stub, base).map_err(|d| sources.render(&d))?;
    rust.push(parser::parse_stub(&tokens, "_studio").map_err(|d| sources.render(&d))?);
    let (module, types) = crate::front(&graph, &rust).map_err(|d| sources.render(&d))?;
    let mut argv = vec!["workbench".to_owned()];
    argv.extend_from_slice(args);
    Ok(crate::run(
        &sources,
        &module,
        &types,
        &argv,
        interp::Host::Workbench,
    ))
}

#[test]
fn workbench_routes_mouse_and_shift_selection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("example.pyr");
    std::fs::write(&path, "").unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let source = source.replace(
        r#"_studio.request("mux.send", event)"#,
        "self.status = event",
    );
    let script = format!(
        r#"{source}
def regression():
    app = Workbench(sys.argv[1])
    app.show_term = True
    app.connected = True
    app.out_x = 600
    app.out_y = 200
    app.out_w = 400
    app.out_h = 300
    app.terminal.origin_x = 612
    app.terminal.origin_y = 210
    app.terminal.columns = 20
    app.terminal.lines = 10
    app.terminal.receive("Live|0|0|0|1003\tblock\t0\t0\tabcd")
    app.focus_on(3)
    app.update("down 613 211")
    if app.status != "mouse down 1 1":
        raise ValueError("press")
    app.update("tick")
    app.update("drag 630 215")
    if app.status != "mouse drag 18 5":
        raise ValueError("drag")
    app.update("up 630 215")
    if app.status != "mouse up 18 5":
        raise ValueError("release")
    app.update("WheelDown 630 215")
    if app.status != "mouse WheelDown 18 5":
        raise ValueError("wheel")
    app.update("down 612 210 local")
    app.update("drag 639 210")
    app.update("up 639 210")
    if app.terminal.selected_text() != "abc":
        raise ValueError("local selection")
    app.update("F2")
    if app.tracking():
        raise ValueError("palette must suspend mouse tracking")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
}

#[test]
fn workbench_protects_edits_until_explicit_discard() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("example.pyr");
    std::fs::write(&path, "original").unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    app = Workbench(sys.argv[1])
    app.editor.update("text:X")
    app.update("F2")
    app.update("text:open file")
    app.update("Enter")
    if app.palette.opened or app.order.current != 0 or app.path.text != sys.argv[1]:
        raise ValueError("palette leaked input or failed to focus path")
    app.update("F4")
    if not app.picker.opened or app.connected:
        raise ValueError("terminal picker started a shell")
    app.update("text:fixture")
    app.add_blocks("a\tSession / Window / Fixture")
    if app.picker.results.current() != "mux.joina":
        raise ValueError("filtered session listing did not refresh")
    app.update("Escape")
    app.update("F2")
    app.update("text:check")
    app.update("Enter")
    if app.status != "Save first" or app.running != "":
        raise ValueError("command palette skipped unsaved guard")
    app.services.accept("Snapshot\nkey\tExample\tReady\tDetail")
    app.services.pages.selected = 1
    app.update("Ctrl+F")
    app.update("text:q")
    app.update("Escape")
    if app.services.pages.selected != 0 or app.editor.buffer.text != "Xoriginal":
        raise ValueError("service navigation changed the source draft")
    for key in ["F5", "F6", "F7"]:
        app.update(key)
        if app.running != "" or app.status != "Save first":
            raise ValueError("unsaved command started")
    app.command("quit")
    app.command("quit")
    if app.finished or app.pending != "quit":
        raise ValueError("second close discarded changes")
    app.update("Escape")
    if not app.dirty() or app.pending != "":
        raise ValueError("cancel lost changes")
    app.command("open")
    app.command("open")
    if not app.dirty():
        raise ValueError("second open discarded changes")
    app.update("Ctrl+S")
    if app.dirty() or app.finished:
        raise ValueError("save failed")
    app.editor.update("text:Y")
    app.command("quit")
    app.update("Ctrl+D")
    if not app.finished:
        raise ValueError("explicit discard failed")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "Xoriginal");
}

#[test]
fn workbench_design_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layout.pyr");
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    app = Workbench(sys.argv[1])
    app.dispatch("5")
    if not app.design.enabled or len(app.design.board.layers) != 7:
        raise ValueError("starter")
    app.design.board.left = 240
    app.design.board.top = 180
    app.update("down 300 500")
    app.update("drag 348 516")
    app.update("up 348 516")
    if not app.dirty() or len(app.design.history) != 1:
        raise ValueError("one gesture should be one edit")
    button: ui.Layer = app.design.board.layers[6]
    if button.x != 96 or button.y != 320:
        raise ValueError("drag")
    app.update("F11")
    app.update("Right")
    app.update("Down")
    if button.pins != 4 or button.x != 96:
        raise ValueError("keyboard pins")
    app.update("F11")
    app.update("Ctrl+Z")
    app.update("Ctrl+Z")
    app.update("down 904 124")
    app.update("down 930 282")
    pinned: ui.Layer = app.design.board.layers[6]
    if pinned.pins != 2:
        raise ValueError("resize inspector")
    app.update("Ctrl+Z")
    app.update("Ctrl+D")
    app.update("Ctrl+Z")
    if len(app.design.board.layers) != 7:
        raise ValueError("undo copy")
    app.update("Ctrl+Y")
    if len(app.design.board.layers) != 8:
        raise ValueError("redo copy")
    app.update("Delete")
    app.update("down 128 608")
    if len(app.design.board.layers) != 0:
        raise ValueError("clear board")
    app.update("Ctrl+Z")
    app.update("Ctrl+S")
    if app.dirty() or not app.exists:
        raise ValueError("save")
    app.load()
    app.enter_design()
    if not app.design.enabled or len(app.design.board.layers) != 7:
        raise ValueError("restore layout")
    app.update("down 930 238")
    app.update("text:103")
    app.update("Enter")
    precise: ui.Layer = app.design.board.layers[6]
    if precise.x != 103:
        raise ValueError("pixel inspector ignored typed value")
    app.update("down 930 238")
    app.update("text:0")
    app.update("Escape")
    if precise.x != 103 or app.services.pages.selected != 5:
        raise ValueError("cancelled field changed layout")
    app.update("Ctrl+Z")
    app.update("down 580 152")
    if len(app.design.flow.pages) != 2 or app.design.flow.index != 1:
        raise ValueError("new screen")
    app.update("down 935 240")
    app.update("text:320")
    app.update("Tab")
    app.update("text:240")
    app.update("Enter")
    if app.design.board.width != 320 or app.design.board.height != 240:
        raise ValueError("size inspector")
    app.update("Ctrl+Left")
    app.update("down 1004 428")
    app.update("down 1004 428")
    app.update("F9")
    app.update("Tab")
    app.update("Tab")
    app.update("Tab")
    app.update("Enter")
    if app.design.flow.index != 1:
        raise ValueError("preview button did not follow link")
    app.update("F9")
    if app.design.flow.index != 0 or app.design.selected != 6:
        raise ValueError("preview lost design selection")
    app.update("Ctrl+Right")
    app.update("down 744 150")
    if len(app.design.flow.pages) != 1:
        raise ValueError("remove page")
    app.update("Ctrl+Z")
    if app.design.flow.index != 1 or len(app.design.flow.pages) != 2:
        raise ValueError("undo page deletion")
    app.update("Ctrl+S")
    app.load()
    app.enter_design()
    if not app.design.enabled or len(app.design.flow.pages) != 2:
        raise ValueError("multi-page save")
    app.update("Ctrl+Right")
    if app.design.board.width != 320:
        raise ValueError("page size lost")
    app.update("F10")
    app.update("text:<script>bad</script>")
    app.update("F6")
    if not app.design.markup_open or app.dirty() or len(app.design.flow.pages) != 2:
        raise ValueError("bad markup committed")
    app.update("Ctrl+A")
    app.update("text:<button>One</button><button>Two</button><button data-id='9999999'>Three</button>")
    app.update("F6")
    if app.design.markup_open or len(app.design.flow.pages) != 3 or not app.dirty():
        raise ValueError("HTML import did not create an artboard")
    if app.design.serial >= 10000000:
        raise ValueError("fragment consumed the document ID space")
    app.design.zoom = 50
    app.design.offset_x = 300
    app.design.offset_y = 200
    app.update("down 316 214")
    app.update("up 316 214")
    app.update("down 316 238 local")
    if len(app.design.selection.indices) != 2:
        raise ValueError("shift-click failed")
    app.update("down 316 238")
    app.update("drag 320 246")
    app.update("up 320 246")
    first: ui.Layer = app.design.board.layers[0]
    second: ui.Layer = app.design.board.layers[1]
    if first.x != 24 or second.y != 80:
        raise ValueError("group drag")
    app.update("Ctrl+Z")
    app.update("Ctrl+Z")
    if app.dirty() or len(app.design.flow.pages) != 2:
        raise ValueError("import undo failed")
    app.update("Escape")
    app.editor.update("text:X")
    draft = app.editor.buffer.text
    app.enter_design()
    app.update("Ctrl+S")
    if app.design.enabled or draft != app.editor.buffer.text:
        raise ValueError("custom code was replaced")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
    assert!(std::fs::read_to_string(path)
        .unwrap()
        .contains("7|Button|96|320"));
}

#[test]
fn workbench_reconcile_library() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reconcile.pyr");
    let library = dir.path().join("linked-cards.pyr");
    let original = include_str!("../../../examples/native-ui/linked-cards.pyr");
    std::fs::write(&library, original).unwrap();
    std::fs::write(
        &path,
        include_str!("../../../examples/native-ui/reconcile.pyr"),
    )
    .unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    sample = Workbench(sys.argv[1])
    sample.dispatch("5")
    sample.update("Tab")
    before = sample.design.flow.source()
    sample.update("Ctrl+Enter")
    if not sample.design.refresh_tree or sample.design.refresh_prune or len(sample.design.refresh_rows) != 2:
        raise ValueError("resolve missing link")
    sample.update("Delete")
    if not sample.design.refresh_prune or sample.design.flow.source() != before:
        raise ValueError("preview removal")
    sample.update("Escape")
    sample.update("Ctrl+Enter")
    sample.update("down 520 468")
    sample.update("Enter")
    board: ui.Artboard = sample.design.board
    moved: ui.Layer = board.layers[board.lookup(5)]
    if moved.parent != 4 or moved.x != 64 or board.lookup(10) >= 0 or len(board.layers) != 8:
        raise ValueError("move or remove")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before:
        raise ValueError("undo move and removal")
    sample.update("Ctrl+Enter")
    sample.update("Enter")
    board = sample.design.board
    retained: ui.Layer = board.layers[board.lookup(10)]
    if retained.origin_id != 0 or retained.title != "Legacy reminders":
        raise ValueError("missing layer should be local")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
    assert_eq!(std::fs::read_to_string(library).unwrap(), original);
}

#[test]
fn workbench_library_structure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library-tree.pyr");
    let library = dir.path().join("linked-cards.pyr");
    let original = include_str!("../../../examples/native-ui/linked-cards.pyr");
    std::fs::write(&library, original).unwrap();
    std::fs::write(
        &path,
        include_str!("../../../examples/native-ui/library-tree.pyr"),
    )
    .unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    sample = Workbench(sys.argv[1])
    sample.dispatch("5")
    if sample.design.watch_request != "linked-cards.pyr" or len(sample.design.watch_states) != 1:
        raise ValueError("automatic library detection")
    sample.design.choose(-1)
    before = sample.design.flow.source()
    sample.update("Ctrl+N")
    sample.update("BackTab")
    sample.update("Enter")
    if sample.design.layer_mode != "PNG" or sample.design.png_error == "":
        raise ValueError("export without active comparison")
    sample.update("Tab")
    sample.update("text:../outside.png")
    sample.update("Enter")
    if sample.design.png_error == "" or sample.design.flow.source() != before:
        raise ValueError("unsafe PNG path")
    sample.update("Escape")
    sample.update("Ctrl+M")
    sample.update("down 156 405")
    if sample.design.compare_mode != 1 or sample.design.compare_amount != 60:
        raise ValueError("snapshot controls")
    sample.update("Ctrl+M")
    sample.update("Ctrl+M")
    if sample.design.compare_mode != 3 or sample.design.flow.source() != before:
        raise ValueError("comparison changed document")
    sample.update("down 90 545")
    if sample.design.compare_mode != 0 or sample.design.reference_name != "":
        raise ValueError("clear snapshot")
    sample.update("Ctrl+W")
    if sample.design.layer_mode != "Libraries":
        raise ValueError("library status shortcut")
    sample.update("Enter")
    if sample.design.layer_mode != "Refresh" or len(sample.design.refresh_rows) != 2:
        raise ValueError("property review")
    sample.update("Space")
    if len(sample.design.refresh_rows) != 5 or sample.design.flow.source() != before:
        raise ValueError("structure preview")
    sample.update("Escape")
    sample.update("Tab")
    sample.update("Ctrl+Enter")
    sample.update("down 620 230")
    sample.update("Enter")
    after = sample.design.flow.source()
    title: ui.Layer = sample.design.board.layers[2]
    check: ui.Layer = sample.design.board.layers[4]
    if title.title != "Maya's digest" or check.origin_id != 5 or not check.check.checked or sample.design.serial != 13:
        raise ValueError("apply nested additions")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before:
        raise ValueError("undo linked additions")
    sample.update("Ctrl+Y")
    if sample.design.flow.source() != after:
        raise ValueError("redo linked additions")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
    assert_eq!(std::fs::read_to_string(library).unwrap(), original);
}

#[test]
fn workbench_import_library() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.pyr");
    let library = dir.path().join("cards.pyr");
    let original = include_str!("../../../examples/native-ui/linked-cards.pyr");
    std::fs::write(&library, original).unwrap();
    std::fs::write(
        &path,
        include_str!("../../../examples/native-ui/library.pyr"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("custom.pyr"),
        "# PythRust Designer 1\nprint(42)",
    )
    .unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    sample = Workbench(sys.argv[1])
    sample.dispatch("5")
    before = sample.design.flow.source()
    sample.update("Ctrl+P")
    sample.update("text:custom.pyr")
    sample.update("Enter")
    if sample.design.layer_mode != "Library file" or sample.design.flow.source() != before:
        raise ValueError("reject custom code")
    sample.update("Ctrl+A")
    sample.update("text:cards.pyr")
    sample.update("Enter")
    if sample.design.layer_mode != "Library items" or len(sample.design.external_items) != 1:
        raise ValueError("browse shared components")
    sample.update("Ctrl+Enter")
    linked: ui.Layer = sample.design.board.layers[2]
    if linked.origin_file != "cards.pyr":
        raise ValueError("link to library")
    heading: ui.Layer = sample.design.board.layers[4]
    heading.title = "Old heading"
    stale = sample.design.flow.source()
    sample.update("Ctrl+Enter")
    if sample.design.layer_mode != "Refresh" or len(sample.design.refresh_rows) != 1 or sample.design.flow.source() != stale:
        raise ValueError("library review")
    sample.update("Escape")
    sample.update("Ctrl+U")
    sample.update("down 1020 160")
    sample.update("Enter")
    refreshed: ui.Layer = sample.design.board.layers[4]
    if refreshed.title != "Weekly briefing":
        raise ValueError("apply library refresh")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != stale:
        raise ValueError("undo library refresh")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+P")
    sample.update("Enter")
    sample.update("Enter")
    after = sample.design.flow.source()
    if sample.design.selected != 2 or len(sample.design.board.layers) != 8 or not sample.design.library:
        raise ValueError("insert imported tree")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before:
        raise ValueError("undo import")
    sample.update("Ctrl+Y")
    if sample.design.flow.source() != after:
        raise ValueError("redo import")
    sample.update("Ctrl+S")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
    assert_eq!(std::fs::read_to_string(library).unwrap(), original);
    assert!(std::fs::read_to_string(path)
        .unwrap()
        .contains("Weekly briefing"));
}

#[test]
fn workbench_sync_structure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("structure.pyr");
    std::fs::write(
        &path,
        include_str!("../../../examples/native-ui/structure.pyr"),
    )
    .unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    sample = Workbench(sys.argv[1])
    sample.dispatch("5")
    sample.update("Tab")
    before = sample.design.flow.source()
    sample.update("Ctrl+U")
    sample.update("Left")
    if sample.design.sync_targets != 1 or sample.design.sync_next != 17 or sample.design.flow.source() != before:
        raise ValueError("preview panel structure")
    sample.update("Escape")
    sample.update("down 1020 286")
    sample.update("Space")
    sample.update("Enter")
    after = sample.design.flow.source()
    heading: ui.Layer = sample.design.board.layers[8]
    if after == before or heading.title != "Mobile" or sample.design.board.lookup(16) < 0:
        raise ValueError("apply structure")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before or sample.design.selected != 0:
        raise ValueError("undo structure")
    sample.update("Ctrl+Y")
    if sample.design.flow.source() != after:
        raise ValueError("redo structure")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
}

#[test]
fn workbench_card_variants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delivery.pyr");
    std::fs::write(
        &path,
        include_str!("../../../examples/native-ui/delivery.pyr"),
    )
    .unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    sample = Workbench(sys.argv[1])
    sample.dispatch("5")
    sample.design.choose(0)
    before = sample.design.flow.source()
    sample.update("Ctrl+U")
    sample.update("Right")
    sample.update("Down")
    sample.update("Enter")
    label: ui.Layer = sample.design.board.layers[1]
    title: ui.Layer = sample.design.board.layers[2]
    check: ui.Layer = sample.design.board.layers[4]
    action: ui.Layer = sample.design.board.layers[5]
    if label.title != "EXPRESS" or title.title != "Maya's order" or not check.check.checked or action.value != 2 or action.title != "Track express delivery":
        raise ValueError("panel variant properties")
    after = sample.design.flow.source()
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before or sample.design.selected != 0:
        raise ValueError("undo panel variant")
    sample.update("Ctrl+Y")
    if sample.design.flow.source() != after:
        raise ValueError("redo panel variant")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
}

#[test]
fn workbench_stack_inspector() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stack.pyr");
    std::fs::write(
        &path,
        include_str!("../../../examples/native-ui/stacks.pyr"),
    )
    .unwrap();
    let (source, _) = include_str!("../../../apps/workbench.pyr")
        .rsplit_once("\nmain()")
        .unwrap();
    let script = format!(
        r#"{source}
def regression():
    sample = Workbench(sys.argv[1])
    sample.dispatch("5")
    sample.update("down 1020 164")
    sample.design.page_edit(1)
    sample.design.choose(8)
    sample.update("Ctrl+U")
    if sample.design.layer_mode != "Overrides":
        raise ValueError("open instance properties")
    sample.update("Space")
    sample.update("Escape")
    instance: ui.Layer = sample.design.board.layers[8]
    if instance.overrides != 0 or sample.design.layer_mode != "":
        raise ValueError("cancel overrides")
    sample.update("Ctrl+U")
    sample.update("Right")
    sample.update("text:Primary")
    sample.update("Enter")
    if instance.variant != "Primary":
        raise ValueError("create variant")
    sample.update("Ctrl+U")
    sample.update("Right")
    sample.update("Down")
    sample.update("Enter")
    if instance.variant != "Default":
        raise ValueError("switch variant")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.design.choose(8)
    instance = sample.design.board.layers[8]
    sample.update("down 1020 164")
    sample.update("down 1020 202")
    sample.update("Enter")
    if instance.overrides != 1:
        raise ValueError("apply overrides")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.design.choose(8)
    if sample.dirty():
        raise ValueError("undo overrides")
    sample.update("Ctrl+J")
    if sample.design.layer_mode != "Pick layer" or len(sample.design.overlap) != 3:
        raise ValueError("keyboard layer picker")
    sample.update("Down")
    sample.update("Escape")
    if sample.design.selected != 8 or sample.design.layer_mode != "":
        raise ValueError("cancel layer picker")
    sample.design.zoom = 50
    sample.design.offset_x = 200
    sample.design.offset_y = 150
    sample.update("right:down 350 300")
    if sample.design.layer_mode != "Pick layer" or sample.design.pick_x != 300 or sample.design.pick_y != 300:
        raise ValueError("zoomed overlap hit")
    sample.update("down 950 222")
    if sample.design.selected != 6 or sample.dirty():
        raise ValueError("select underlying panel")
    sample.design.fold_row(6)
    sample.update("right:down 350 300")
    sample.update("Home")
    sample.update("Enter")
    if sample.design.selected != 8 or len(sample.design.folded) != 0 or sample.dirty():
        raise ValueError("reveal nested layer")
    sample.design.zoom = 100
    sample.design.offset_x = 0
    sample.design.offset_y = 0
    sample.update("F12")
    if not sample.design.stacking or sample.design.selected != 6:
        raise ValueError("stack parent selection")
    sample.update("End")
    group: ui.Layer = sample.design.board.layers[6]
    if not group.hug_height or group.height != 68:
        raise ValueError("hug stack height")
    sample.update("Ctrl+Z")
    if sample.dirty():
        raise ValueError("undo hug stack")
    sample.update("F12")
    sample.update("Down")
    save_button: ui.Layer = sample.design.board.layers[8]
    if save_button.x != 222 or not sample.dirty():
        raise ValueError("stack gap")
    sample.update("down 910 370")
    if save_button.y != 276:
        raise ValueError("stack alignment")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.dirty():
        raise ValueError("stack undo")
    sample.design.choose(8)
    sample.update("down 950 526 local")
    if len(sample.design.selection.indices) != 2:
        raise ValueError("pointer range")
    sample.update("down 950 526 ctrl")
    if len(sample.design.selection.indices) != 1 or sample.design.selected != 8:
        raise ValueError("toggle single row")
    sample.update("down 950 526 local")
    sample.update("Shift+Up")
    if len(sample.design.selection.indices) != 1 or sample.design.selected != 8:
        raise ValueError("contract range")
    sample.update("Shift+Down")
    sample.update("Ctrl+R")
    sample.update("text:Action ##")
    sample.update("Escape")
    if sample.dirty() or len(sample.design.selection.indices) != 2:
        raise ValueError("cancel bulk rename")
    sample.update("Ctrl+R")
    sample.update("text:Action ##")
    sample.update("Enter")
    first_action: ui.Layer = sample.design.board.layers[8]
    second_action: ui.Layer = sample.design.board.layers[7]
    if first_action.name != "Action 01" or second_action.name != "Action 02" or first_action.title != "Save preferences":
        raise ValueError("bulk rename order")
    sample.update("Ctrl+Z")
    if sample.dirty():
        raise ValueError("bulk undo")
    sample.update("Ctrl+F")
    sample.update("text:preferences")
    sample.update("Enter")
    if sample.design.selected != 8:
        raise ValueError("layer finder")
    sample.update("Ctrl+R")
    sample.update("text:Primary action")
    sample.update("Enter")
    named: ui.Layer = sample.design.board.layers[8]
    if named.name != "Primary action" or named.title != "Save preferences":
        raise ValueError("layer rename changed content")
    sample.update("Ctrl+L")
    if not named.locked or sample.design.selected != -1:
        raise ValueError("layer lock")
    sample.update("down 1070 498")
    if named.locked or sample.design.selected != 8:
        raise ValueError("row unlock")
    sample.update("Ctrl+H")
    if not named.hidden or sample.design.selected != -1:
        raise ValueError("layer hide")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.dirty():
        raise ValueError("layer history")
    sample.design.fold_row(6)
    if len(sample.design.layer_rows()) != 7 or sample.dirty():
        raise ValueError("fold altered document")
    sample.update("Ctrl+F")
    sample.update("text:Cancel")
    sample.update("Enter")
    if sample.design.selected != 7 or len(sample.design.layer_rows()) != 9:
        raise ValueError("finder did not expand panel")
    sample.design.page_edit(0)
    sample.update("Ctrl+F")
    sample.update("text:briefing")
    sample.update("Enter")
    if sample.design.flow.index != 0 or sample.design.selected != 2:
        raise ValueError("cross-artboard search")
    original = sample.design.flow.source()
    sample.update("F4")
    if not sample.design.canvas_open:
        raise ValueError("canvas did not open")
    view: ui.CanvasView = sample.design.canvas
    left, top, width, height = view.bounds(sample.design.flow, 1)
    sample.update("down " + str(left + 8) + " " + str(top - 8))
    sample.update("drag " + str(left + 38) + " " + str(top + 12))
    sample.update("up " + str(left + 38) + " " + str(top + 12))
    if sample.design.flow.index != 1 or not sample.design.board.placed or sample.design.board.world_y <= 0:
        raise ValueError("canvas board drag")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != original:
        raise ValueError("canvas undo")
    ax, ay, aw, ah = view.bounds(sample.design.flow, 0)
    bx, by, bw, bh = view.bounds(sample.design.flow, 1)
    sample.update("down " + str(ax + 30) + " " + str(ay + 30))
    sample.update("drag " + str(bx + 30) + " " + str(by + 30))
    sample.update("up " + str(bx + 30) + " " + str(by + 30))
    if sample.design.flow.index != 1 or len(sample.design.board.layers) != 9:
        raise ValueError("cross-page canvas move")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != original:
        raise ValueError("cross-page move undo")
    previous_zoom = view.zoom
    sample.update("WheelUp 420 320")
    if view.zoom <= previous_zoom:
        raise ValueError("wheel zoom")
    origin = view.x
    sample.update("middle:down 400 300")
    sample.update("middle:drag 432 332")
    sample.update("middle:up 432 332")
    if view.x != origin + 32 or sample.design.flow.source() != original:
        raise ValueError("panning changed the document")
    sample.update("Escape")
    if sample.design.canvas_open or sample.services.pages.selected != 5:
        raise ValueError("canvas close")
    sample.design.switch_page(0)
    sample.update("Ctrl+B")
    sample.update("Ctrl+R")
    sample.update("text:First screen")
    sample.update("Enter")
    if not sample.design.boards_open or sample.design.board.name != "First screen":
        raise ValueError("rename board")
    sample.update("Ctrl+Down")
    if sample.design.flow.index != 1 or sample.design.board.name != "First screen":
        raise ValueError("move board down")
    sample.update("Escape")
    sample.update("Ctrl+Z")
    if sample.design.flow.index != 0 or sample.design.board.name != "First screen":
        raise ValueError("move board undo")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != original:
        raise ValueError("rename undo")
    sample.design.choose(8)
    sample.update("Ctrl+K")
    sample.update("Down")
    sample.update("Enter")
    linked: ui.Layer = sample.design.board.layers[8]
    if linked.value != 2:
        raise ValueError("link picker")
    sample.update("Ctrl+B")
    sample.update("text:Artboard 2")
    sample.update("Enter")
    if sample.design.flow.index != 1 or sample.design.boards_open:
        raise ValueError("jump by name")
    sample.design.switch_page(0)
    sample.design.choose(8)
    before = sample.design.flow.source()
    sample.update("Ctrl+T")
    sample.update("Ctrl+N")
    sample.update("text:Orchid")
    sample.update("Tab")
    sample.update("text:123")
    sample.update("Enter")
    if not sample.design.colors_open or sample.design.token_error == "":
        raise ValueError("invalid color accepted")
    sample.update("Escape")
    if sample.design.flow.source() != before or sample.services.pages.selected != 5:
        raise ValueError("cancel colors")
    sample.update("F3")
    sample.update("Ctrl+N")
    sample.update("text:Orchid")
    sample.update("Tab")
    sample.update("text:#AB12EF")
    sample.update("down 720 155")
    sample.update("Ctrl+Enter")
    palette: ui.ColorTokens = sample.design.board.tokens
    if sample.design.colors_open or linked.tone != 4 or not palette.dark or palette.names[4] != "Orchid" or ui.rgb_hex(palette.light_ink[4]) != '#AB12EF':
        raise ValueError("bind new color")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before:
        raise ValueError("color undo")
    sample.update("Ctrl+Y")
    sample.design.choose(8)
    colored = sample.design.flow.source()
    sample.update("Ctrl+T")
    sample.update("Ctrl+D")
    sample.update("Down")
    sample.update("Enter")
    if sample.design.flow.source() != colored or len(sample.design.palette.names) != 4:
        raise ValueError("premature color removal")
    sample.update("Enter")
    rebound: ui.Layer = sample.design.board.layers[8]
    if rebound.tone != 2 or len(sample.design.board.tokens.names) != 4:
        raise ValueError("color replacement")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != colored:
        raise ValueError("color replacement undo")
    sample.design.choose(2)
    sample.update("Ctrl+I")
    sample.update("text:6")
    sample.update("text:4")
    sample.update("Enter")
    if not sample.design.type_open or sample.design.type_error == "" or sample.design.flow.source() != colored:
        raise ValueError("stack overflow rollback")
    sample.update("Home")
    sample.update("Ctrl+B")
    sample.update("Right")
    sample.update("text:2")
    sample.update("text:4")
    sample.update("Enter")
    heading: ui.Layer = sample.design.board.layers[2]
    if sample.design.type_open or heading.face != 2 or heading.align != 1 or heading.font_size != 24:
        raise ValueError("apply typography")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != colored:
        raise ValueError("undo typography")
    sample.design.choose(3)
    sample.update("Ctrl+I")
    sample.update("PageUp")
    sample.update("Ctrl+Up")
    sample.update("text:8")
    sample.update("Enter")
    body: ui.Layer = sample.design.board.layers[3]
    if sample.design.type_open or body.line_count != 2 or body.height != 34:
        raise ValueError("line count or spacing")
    sample.update("Ctrl+I")
    sample.update("End")
    sample.update("Enter")
    if body.line_count != 1 or body.height != 17:
        raise ValueError("fit text")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != colored:
        raise ValueError("undo paragraph")
    sample.design.choose(3)
    sample.update("Ctrl+E")
    sample.update("Ctrl+A")
    sample.update("text:North")
    sample.update("Enter")
    sample.update("text:South")
    sample.update("Escape")
    if sample.design.copy_open or sample.design.flow.source() != colored:
        raise ValueError("cancel paragraph draft")
    sample.update("Ctrl+I")
    sample.update("text:8")
    sample.update("Enter")
    sample.update("Ctrl+E")
    sample.update("Ctrl+A")
    sample.update("text:North")
    sample.update("Enter")
    sample.update("text:South")
    sample.update("Ctrl+Enter")
    edited: ui.Layer = sample.design.board.layers[3]
    if sample.design.copy_open or edited.title != "North\nSouth" or edited.line_count != 2:
        raise ValueError("apply paragraph draft")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != colored:
        raise ValueError("undo text edit")
    sample.design.choose(3)
    sample.update("Ctrl+I")
    sample.update("Ctrl+H")
    sample.update("Enter")
    adaptive: ui.Layer = sample.design.board.layers[3]
    if not adaptive.auto_height or sample.design.type_open:
        raise ValueError("enable auto height")
    sample.update("Ctrl+I")
    sample.update("PageUp")
    sample.update("Escape")
    if not adaptive.auto_height:
        raise ValueError("cancel auto height draft")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != colored:
        raise ValueError("undo auto height")
    sample.design.board.size("480x500")
    before_grid = sample.design.flow.source()
    sample.design.choose(0)
    sample.update("F12")
    sample.update("down 920 348")
    outer: ui.Layer = sample.design.board.layers[0]
    if not outer.hug_width or outer.pins != 6:
        raise ValueError("fit stack width")
    sample.update("Home")
    if outer.hug_width:
        raise ValueError("freeze stack width")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before_grid:
        raise ValueError("stack width undo")
    sample.design.choose(6)
    sample.update("F11")
    sample.update("Right")
    sample.update("down 1068 280")
    tall: ui.Layer = sample.design.board.layers[6]
    if tall.height_share != 1 or tall.min_height != 10 or tall.height <= 72:
        raise ValueError("column height inspector")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before_grid:
        raise ValueError("column height undo")
    sample.design.choose(7)
    sample.update("F11")
    sample.update("Right")
    sample.update("down 1068 280")
    weighted: ui.Layer = sample.design.board.layers[7]
    if weighted.share != 1 or weighted.min_width != 56:
        raise ValueError("row width inspector")
    sample.update("down 1068 196")
    if not weighted.hug_width or weighted.share != 0 or weighted.width >= 144:
        raise ValueError("caption inspector")
    sample.update("Home")
    if weighted.hug_width:
        raise ValueError("freeze caption")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before_grid:
        raise ValueError("row width undo")
    sample.design.choose(6)
    sample.update("F12")
    sample.update("down 920 202")
    actions: ui.Layer = sample.design.board.layers[6]
    if actions.axis != 3:
        raise ValueError("wrap inspector")
    sample.update("PageUp")
    if actions.justify != 1:
        raise ValueError("wrap alignment inspector")
    sample.update("PageDown")
    sample.update("End")
    sample.update("down 1010 202")
    if actions.axis != 4 or not actions.hug_height:
        raise ValueError("grid inspector")
    sample.design.choose(7)
    sample.update("F11")
    sample.update("Right")
    tile: ui.Layer = sample.design.board.layers[7]
    if tile.column_span != 2 or tile.width != 352:
        raise ValueError("span inspector keyboard")
    sample.update("down 900 310")
    if tile.column_span != 1 or tile.row_span != 2:
        raise ValueError("span picker")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.design.choose(6)
    sample.update("F12")
    actions = sample.design.board.layers[6]
    sample.update("PageUp")
    if actions.grid_columns != 1 or actions.height != 120:
        raise ValueError("fixed grid columns")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    sample.update("Ctrl+Z")
    if sample.design.flow.source() != before_grid:
        raise ValueError("undo grid")

regression()
"#
    );
    assert_eq!(
        run_workbench(&[path.to_string_lossy().into_owned()], &script).unwrap(),
        std::process::ExitCode::SUCCESS
    );
}

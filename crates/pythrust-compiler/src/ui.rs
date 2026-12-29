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
    if args.len() > 1 {
        return Err("usage: pythrust workbench [file.pyr|file.md]".into());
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

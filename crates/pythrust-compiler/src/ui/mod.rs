//! A bundled PythRust source module. Read no files and run no Cargo during check.
#[cfg(feature = "ui")]
mod workbench;
#[cfg(feature = "ui")]
pub(crate) use workbench::workbench;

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
    let text = include_str!("../../../../stdlib/ui.pyr");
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
    let stub = include_str!("../../../pythrust-surface/surface.pyr");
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
            include_bytes!("../../../pythrust-surface/Cargo.toml").as_slice(),
        ),
        (
            "ui-surface/src/svg.rs",
            include_bytes!("../../../pythrust-surface/src/svg.rs").as_slice(),
        ),
        (
            "ui-surface/src/lib.rs",
            include_bytes!("../../../pythrust-surface/src/lib.rs").as_slice(),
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

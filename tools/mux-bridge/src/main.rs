//! Local, single-block client. The parent supplies only a local endpoint and
//! optionally a block UUID. No terminal output is evaluated as a command.
#![forbid(unsafe_code)]
use rusty_mux_client::{
    Conn,
    attach::{self, HANDSHAKE, Requests},
    checkpoint::{HistoryReceiver, Receiver},
};
use rusty_mux_core::{BlockId, Event, Float, FloatRect, Layout, Side, Size};
use rusty_mux_proto::{Entry, Launch, Message};
use rusty_term_core::Grid;
use std::{
    io::{self, BufRead, Write},
    path::Path,
    sync::{atomic::AtomicBool, mpsc},
    thread,
    time::Instant,
};
type Result<T> = std::result::Result<T, String>;
static CANCEL: AtomicBool = AtomicBool::new(false);

fn control<T>(
    socket: &Path,
    run: impl FnOnce(&mut Requests<'_>, rusty_mux_proto::Features) -> Result<T>,
) -> Result<T> {
    let mut conn = Conn::new(attach::connect(socket)?);
    conn.send(&Message::Hello {
        lazy_images: false,
        version: Some(rusty_mux_proto::VERSION.into()),
        features: attach::CONTROL
            .union(rusty_mux_proto::Features::FLOATS)
            .union(rusty_mux_proto::Features::LAUNCH)
            .union(rusty_mux_proto::Features::LAYOUT),
        resume: None,
        takeover: None,
    })
    .map_err(|e| e.to_string())?;
    let mut requests = Requests {
        conn: &mut conn,
        next: 1,
        by: Some(Instant::now() + HANDSHAKE),
        cancel: &CANCEL,
    };
    let features = requests.welcome()?.features;
    run(&mut requests, features)
}

// Postorder keeps the native widget independent of mux and of UUID types.
fn window_layout(layout: Option<&Layout>, floats: &[Float], current: BlockId) -> Option<String> {
    fn encode(node: &Layout, tokens: &mut Vec<String>) {
        match node {
            Layout::Block(id) => tokens.push(id.to_string()),
            Layout::Split {
                axis,
                share,
                first,
                second,
            } => {
                encode(first, tokens);
                encode(second, tokens);
                tokens.push(format!(
                    "{}:{}",
                    axis.name(),
                    u16::from(share.percent()) * 10
                ));
            }
        }
    }
    let blocks = layout.map(Layout::blocks).unwrap_or_default();
    if !(blocks.contains(&current) || floats.iter().any(|f| f.block == current)) {
        return None;
    }
    if blocks.len() + floats.len() > 8 {
        return Some("oversize".into());
    }
    let mut tokens = Vec::new();
    if let Some(tree) = layout {
        encode(tree, &mut tokens);
    }
    for float in floats {
        let r = float.at;
        tokens.push(float.block.to_string());
        tokens.push(format!("float:{},{},{},{}", r.x(), r.y(), r.w(), r.h()));
    }
    Some(tokens.join(" "))
}

fn list(socket: &Path, current: BlockId) -> Result<String> {
    control(socket, |requests, _| {
        let entries = requests
            .call(|req| Message::List { req })?
            .into_iter()
            .filter_map(|message| match message {
                Message::Entry { entry, .. } => Some(entry),
                _ => None,
            })
            .take(2048)
            .collect::<Vec<_>>();
        let layout = entries
            .iter()
            .find_map(|entry| match entry {
                Entry::Window {
                    layout: tree,
                    window,
                    ..
                } => {
                    let floats = entries
                        .iter()
                        .find_map(|item| match item {
                            Entry::Floats { window: w, floats } if w == window => {
                                Some(floats.as_slice())
                            }
                            _ => None,
                        })
                        .unwrap_or_default();
                    window_layout(tree.as_ref(), floats, current)
                }
                _ => None,
            })
            .unwrap_or_default();
        Ok(format!("@layout\t{layout}\n{}", directory(&entries)))
    })
}

fn rect(text: &str) -> Result<FloatRect> {
    let parts = text
        .split(',')
        .map(str::parse::<u8>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| "Invalid coordinates")?;
    let [x, y, w, h] = parts.as_slice() else {
        return Err("Expected four coordinates".into());
    };
    FloatRect::new(*x, *y, *w, *h).map_err(|e| e.to_string())
}

// Only the block already attached by this helper may be moved.
fn arrange(path: &Path, block: BlockId, action: &str) -> Result<()> {
    control(path, |requests, features| {
        if !features.contains(rusty_mux_proto::Features::FLOATS) {
            return Err("Floating panes unsupported".into());
        }
        match action {
            "raise" | "lower" => {
                requests.call(|req| Message::StackFloat {
                    req,
                    block,
                    top: action == "raise",
                })?;
            }
            "dock" => {
                let entries = requests.call(|req| Message::List { req })?;
                let window = entries
                    .iter()
                    .find_map(|m| match m {
                        Message::Entry {
                            entry: Entry::Floats { window, floats },
                            ..
                        } if floats.iter().any(|f| f.block == block) => Some(*window),
                        _ => None,
                    })
                    .ok_or("Pane is not floating")?;
                let beside = entries.iter().find_map(|m| match m {
                    Message::Entry {
                        entry:
                            Entry::Window {
                                window: w,
                                layout: Some(tree),
                                ..
                            },
                        ..
                    } if *w == window => tree.blocks().first().copied(),
                    _ => None,
                });
                requests.call(|req| Message::MoveBlock {
                    req,
                    block,
                    beside,
                    side: Side::Right,
                })?;
            }
            _ => {
                let at = rect(
                    action
                        .strip_prefix("place ")
                        .ok_or("Unknown layout action")?,
                )?;
                requests.call(|req| Message::PlaceFloat { req, block, at })?;
            }
        }
        Ok(())
    })
}

fn create(socket: &Path) -> Result<BlockId> {
    control(socket, |requests, features| {
        if !features.contains(rusty_mux_proto::Features::LAUNCH) {
            return requests.create(
                Size::new(80, 24).unwrap(),
                attach::first_session_name(features),
            );
        }
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned));
        requests.create_with(
            Size::new(80, 24).unwrap(),
            attach::first_session_name(features),
            Launch {
                cwd,
                ..Default::default()
            },
        )
    })
}

fn alternate_scroll(grid: &Grid, event: &str) -> bool {
    matches!(event, "WheelUp" | "WheelDown")
        && grid.in_alt_screen()
        && grid.alt_scroll
        && grid.mouse_modes.base == 0
}

fn mouse_mode(grid: &Grid) -> usize {
    if grid.view_offset == 0 && matches!(grid.mouse_modes.base, 1000 | 1002 | 1003) {
        grid.mouse_modes.base
    } else {
        0
    }
}

// Events are relative to the terminal's text origin in logical pixels.
fn mouse(grid: &Grid, event: &str) -> Option<Vec<u8>> {
    let mode = mouse_mode(grid);
    let mut fields = event.split_whitespace();
    let kind = fields.next()?;
    let (id, action) = match kind.split_once(':') {
        Some(("middle", kind)) => (1u8, kind),
        Some(("right", kind)) => (2, kind),
        Some(_) => return None,
        None => (0, kind),
    };
    let button = match action {
        "down" => id,
        "up" => 3,
        "drag" if mode >= 1002 => 32 + id,
        "move" if mode == 1003 && id == 0 => 35,
        "WheelUp" if id == 0 => 64,
        "WheelDown" if id == 0 => 65,
        _ => return None,
    };
    let x = fields.next()?.parse::<usize>().ok()?;
    let y = fields.next()?.parse::<usize>().ok()?;
    let col = x / 9 + 1;
    let row = y / 20 + 1;
    if mode == 0 || fields.next().is_some() || col > grid.cols || row > grid.rows {
        return None;
    }
    let flags = grid.mouse_modes.extended;
    if flags & 10 != 0 {
        let (a, b) = if flags & 8 != 0 {
            (x + 1, y + 1)
        } else {
            (col, row)
        };
        let (code, end) = if button == 3 {
            (id, 'm')
        } else {
            (button, 'M')
        };
        return Some(format!("\x1b[<{code};{a};{b}{end}").into_bytes());
    }
    if flags & 4 != 0 {
        return Some(format!("\x1b[{};{col};{row}M", button + 32).into_bytes());
    }
    let mut bytes = vec![27, b'[', b'M', button + 32];
    for position in [col, row] {
        if flags & 1 != 0 {
            let ch = char::from_u32(u32::try_from(position + 32).ok()?)?;
            bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            bytes.push(u8::try_from(position + 32).ok()?);
        }
    }
    Some(bytes)
}

fn key(event: &str, grid: Option<&Grid>) -> Option<Vec<u8>> {
    if let Some(pointer) = event.strip_prefix("mouse ") {
        return mouse(grid?, pointer);
    }
    if let Some(text) = event.strip_prefix("text:") {
        return (!text.chars().any(char::is_control)).then(|| text.as_bytes().to_vec());
    }
    if let Some([letter @ b'A'..=b'Z']) = event.strip_prefix("Ctrl+").map(str::as_bytes) {
        return Some(vec![letter - 64]);
    }
    if grid.is_some_and(|g| alternate_scroll(g, event)) {
        let direction = if event == "WheelUp" { "Up" } else { "Down" };
        return Some(key(direction, grid)?.repeat(3));
    }
    let (name, modifier) = match event.split_once('+') {
        Some(("Ctrl", name)) => (name, 5),
        Some(("Shift", name)) => (name, 2),
        Some(_) => return None,
        None => (event, 1),
    };
    let cursor = match name {
        "Left" => 'D',
        "Right" => 'C',
        "Up" => 'A',
        "Down" => 'B',
        "Home" => 'H',
        "End" => 'F',
        _ => '\0',
    };
    if cursor != '\0' {
        let prefix = if modifier != 1 {
            format!("\x1b[1;{modifier}")
        } else if grid.is_some_and(|g| g.app_cursor_keys) {
            "\x1bO".into()
        } else {
            "\x1b[".into()
        };
        return Some(format!("{prefix}{cursor}").into_bytes());
    }
    Some(
        match event {
            "Enter" => "\r",
            "Tab" => "\t",
            "BackTab" => "\x1b[Z",
            "Escape" => "\x1b",
            "Backspace" => "\x7f",
            "Ctrl+Delete" => "\x1b[3;5~",
            "Ctrl+Insert" => "\x1b[2;5~",
            "Ctrl+Space" => "\0",
            "Delete" => "\x1b[3~",
            "PageUp" => "\x1b[5~",
            "PageDown" => "\x1b[6~",
            _ => return None,
        }
        .as_bytes()
        .to_vec(),
    )
}

// Keep text separate from styling. Control characters never enter the wire rows.
fn frame(grid: &Grid, block: BlockId, held: bool) -> String {
    use rusty_term_core::{
        ATTR_BG_DEFAULT, ATTR_BOLD, ATTR_FG_DEFAULT, ATTR_HIDDEN, ATTR_REVERSE, ATTR_STRIKE,
        ATTR_UNDERLINE,
    };
    use std::fmt::Write;
    let view = grid.snapshot_viewport();
    let mut header = if held { "Live" } else { "View only" }.to_owned();
    let mut rows = String::new();
    let mut styles = String::new();
    for (y, (_, cells)) in view.rows.iter().take(160).enumerate() {
        rows.push('\t');
        let mut last = None;
        let mut start = 0;
        for (x, c) in cells.iter().take(400).enumerate() {
            let a = c.flags;
            let mut fg = if a & ATTR_FG_DEFAULT != 0 {
                14478562
            } else {
                c.fg & 0xffffff
            };
            let mut bg = if a & ATTR_BG_DEFAULT != 0 {
                1252390
            } else {
                c.bg & 0xffffff
            };
            if a & ATTR_REVERSE != 0 {
                std::mem::swap(&mut fg, &mut bg);
            }
            if let Some(current) = grid.search_highlight(x, y) {
                fg = 0x151e2a;
                bg = if current { 0xffbe60 } else { 0x8fded0 };
            }
            let flags = u8::from(a & ATTR_UNDERLINE != 0)
                + 2 * u8::from(a & ATTR_STRIKE != 0)
                + 4 * u8::from(a & ATTR_BOLD != 0);
            let style = (fg, bg, flags);
            if last != Some(style) {
                if let Some((f, b, t)) = last
                    && (f, b, t) != (14478562, 1252390, 0)
                {
                    write!(styles, ";{y},{start},{x},{f},{b},{t}").unwrap();
                }
                start = x;
                last = Some(style);
            }
            rows.push(
                if c.ch.is_control()
                    || a & ATTR_HIDDEN != 0
                    || a & rusty_term_core::WIDE_TRAILER != 0
                {
                    ' '
                } else {
                    c.ch
                },
            );
        }
        let end = cells.len().min(400);
        if let Some((f, b, t)) = last
            && (f, b, t) != (14478562, 1252390, 0)
        {
            write!(styles, ";{y},{start},{end},{f},{b},{t}").unwrap();
        }
        rows.truncate(rows.trim_end_matches(' ').len());
    }
    let (index, total) = grid.search_status().unwrap_or_default();
    let mode = if held { mouse_mode(grid) } else { 0 };
    if grid.view_offset > 0 || total > 0 || !styles.is_empty() || mode != 0 {
        write!(header, "|{}|{index}|{total}", grid.view_offset).unwrap();
        if mode != 0 {
            write!(header, "|{mode}").unwrap();
        }
        header.push_str(&styles);
    }
    let cy = if grid.cursor_visible && grid.view_offset == 0 {
        view.cursor.1 as i32
    } else {
        -1
    };
    format!("{header}\t{block}\t{}\t{cy}{rows}", view.cursor.0)
}

fn navigate(grid: &mut Grid, event: &str) -> bool {
    if alternate_scroll(grid, event) {
        return false;
    }
    match event {
        "WheelUp" => {
            grid.scroll_view_up(3);
        }
        "WheelDown" => {
            grid.scroll_view_down(3);
        }
        "Shift+PageUp" => {
            grid.scroll_view_up(grid.rows.saturating_sub(1).max(1));
        }
        "Shift+PageDown" => {
            grid.scroll_view_down(grid.rows.saturating_sub(1).max(1));
        }
        "find-next" => {
            grid.search_jump(true);
        }
        "find-prev" => {
            grid.search_jump(false);
        }
        "find-stop" => {
            grid.clear_search();
            grid.reset_view();
        }
        _ if event.starts_with("find ") => {
            grid.search_with(&event[5..], false);
        }
        _ => return false,
    }
    true
}

// Titles are untrusted terminal output. Keep them out of the control fields.
fn clean_label(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .take(80)
        .collect()
}
fn directory(entries: &[Entry]) -> String {
    use std::collections::HashMap;
    use std::fmt::Write;
    let mut sessions = HashMap::new();
    let mut windows = HashMap::new();
    for item in entries {
        match item {
            Entry::Session { session, name, .. } => {
                sessions.insert(*session, clean_label(name));
            }
            Entry::Window {
                session,
                window,
                name,
                ..
            } => {
                windows.insert(*window, (*session, clean_label(name)));
            }
            _ => {}
        }
    }
    let mut out = String::from("@blocks");
    for item in entries {
        if let Entry::Block {
            block,
            window,
            name,
            title,
            exited: false,
            ..
        } = item
        {
            let Some((session, window)) = windows.get(window) else {
                continue;
            };
            let session = sessions.get(session).map_or("Session", String::as_str);
            let label = clean_label(if name.is_empty() { title } else { name });
            write!(out, "\t{block}\t{session} / {window} / {label}").unwrap();
        }
    }
    out
}

enum Update {
    Server(Box<Message>),
    User(String),
    Directory(String),
    Arranged(bool),
    End,
}

fn run() -> Result<()> {
    let socket = std::env::args_os()
        .nth(1)
        .ok_or("Missing local mux socket")?;
    let default;
    let path = if socket.is_empty() {
        default = rusty_mux_proto::endpoint::default_socket(|name| std::env::var_os(name))
            .ok_or("Set RUSTY_MUX_SOCKET or configure the user runtime directory")?;
        rusty_mux_client::autostart::ensure(&default)?;
        default.as_path()
    } else {
        Path::new(&socket)
    };
    let mut block = match std::env::args().nth(2) {
        Some(id) => BlockId::from_uuid(id.parse().map_err(|_| "Invalid block ID")?),
        None => create(path)?,
    };
    if let Some(direction) = std::env::args().nth(3) {
        let side = match direction.as_str() {
            "right" => Side::Right,
            "down" => Side::Down,
            _ => return Err("Unknown split direction".into()),
        };
        block = control(path, |requests, features| {
            if !features.contains(rusty_mux_proto::Features::LAYOUT) {
                return Err("This mux server does not support splits".into());
            }
            requests
                .create_id(|req| Message::Split {
                    req,
                    block,
                    side,
                    launch: Launch {
                        cwd: if features.contains(rusty_mux_proto::Features::LAUNCH) {
                            std::env::current_dir()
                                .ok()
                                .and_then(|p| p.to_str().map(str::to_owned))
                        } else {
                            None
                        },
                        ..Default::default()
                    },
                })
                .map(BlockId::from_uuid)
        })?;
    }
    println!("Connecting\t{block}\t0\t0");
    let mut pane = attach::reach(path, block, None, Instant::now() + HANDSHAKE, &CANCEL)
        .map_err(|_| "Cannot reach local mux block")?;
    let (tx, rx) = mpsc::sync_channel(128);
    let replies = tx.clone();
    let input = tx.clone();
    thread::spawn(move || {
        for line in io::stdin()
            .lock()
            .lines()
            .map_while(std::result::Result::ok)
        {
            if input.send(Update::User(line)).is_err() {
                return;
            }
        }
        let _ = input.send(Update::End);
    });
    thread::spawn(move || {
        while let Ok(m) = pane.conn.recv() {
            if tx.send(Update::Server(Box::new(m))).is_err() {
                return;
            }
        }
        let _ = tx.send(Update::End);
    });
    let mut serial = 0;
    let mut send = |make: &dyn Fn(u64) -> Message| -> Result<u64> {
        serial += 1;
        pane.writer.send(&make(serial)).map_err(|e| e.to_string())?;
        Ok(serial)
    };
    let attach_id = send(&|req| Message::Attach { req, block })?;
    let mut checkpoint = Some(Receiver::default());
    let mut term: Option<(Grid, rusty_term_core::AnsiParser)> = None;
    let mut history = Some(HistoryReceiver::default());
    let mut listing = false;
    let mut arranging = false;
    let mut held = false;
    let mut wanted = false;
    let mut asking = None;
    let mut size = Size::new(80, 24).unwrap();
    while let Ok(update) = rx.recv() {
        let mut changed = true;
        match update {
            Update::End => break,
            Update::User(line) => match line.as_str() {
                "focus" => {
                    wanted = true;
                    if !held && asking.is_none() {
                        asking = Some(send(&|req| Message::AcquireLease { req, block })?)
                    }
                }
                "blur" => {
                    wanted = false;
                    if held {
                        send(&|req| Message::ReleaseLease { req, block })?;
                        held = false;
                    }
                }
                "detach" => {
                    if held {
                        send(&|req| Message::ReleaseLease { req, block })?;
                    }
                    break;
                }
                _ if line.starts_with("arrange ") => {
                    changed = false;
                    if arranging {
                        println!("@arranged\tbusy");
                    } else {
                        arranging = true;
                        let path = path.to_owned();
                        let replies = replies.clone();
                        thread::spawn(move || {
                            let ok = arrange(&path, block, &line[8..]).is_ok();
                            let _ = replies.send(Update::Arranged(ok));
                        });
                    }
                }
                "list" => {
                    if !listing {
                        listing = true;
                        let path = path.to_owned();
                        let replies = replies.clone();
                        thread::spawn(move || {
                            let result =
                                list(&path, block).unwrap_or_else(|_| "@layout\t\n@blocks".into());
                            let _ = replies.send(Update::Directory(result));
                        });
                    }
                    changed = false;
                }
                _ if line.starts_with("size ") => {
                    let mut dims = line[5..]
                        .split_whitespace()
                        .filter_map(|s| s.parse::<u16>().ok());
                    if let (Some(cols), Some(rows)) = (dims.next(), dims.next()) {
                        size = Size::new(cols.clamp(2, 400), rows.clamp(1, 160)).unwrap();
                        if held {
                            send(&|req| Message::Resize { req, block, size })?;
                        }
                    }
                    changed = false;
                }
                _ if term.as_mut().is_some_and(|(grid, _)| navigate(grid, &line)) => {}
                _ => {
                    if held
                        && wanted
                        && let Some(data) = key(&line, term.as_ref().map(|(grid, _)| grid))
                    {
                        if let Some((grid, _)) = &mut term {
                            grid.reset_view();
                        }
                        send(&|req| Message::Input {
                            req,
                            block,
                            data: data.clone(),
                        })?;
                    }
                    changed = false;
                }
            },
            Update::Arranged(ok) => {
                arranging = false;
                println!("@arranged\t{}", if ok { "ok" } else { "unknown" });
                changed = false;
            }
            Update::Directory(result) => {
                listing = false;
                println!("{result}");
                changed = false;
            }
            Update::Server(m) => match *m {
                Message::Checkpoint {
                    offset,
                    total,
                    data,
                    ..
                } => checkpoint
                    .as_mut()
                    .ok_or("Late checkpoint")?
                    .push(offset, total, &data)?,
                Message::Ready { .. } => {
                    term = Some(checkpoint.take().ok_or("Already ready")?.finish()?)
                }
                Message::History {
                    block: b,
                    offset,
                    total,
                    data,
                } if b == block && checkpoint.is_none() => {
                    changed = false;
                    if let Some(receiver) = history.as_mut() {
                        match receiver.push(offset, total, &data) {
                            Ok(Some(batch)) => {
                                if let Some((grid, _)) = &mut term {
                                    changed = grid.prepend_history(&batch, None).is_ok()
                                        && grid.view_offset > 0;
                                }
                            }
                            Ok(None) => {}
                            Err(_) => history = None,
                        }
                    }
                }
                Message::Output { data, .. } => {
                    if let Some((grid, parser)) = &mut term {
                        parser.advance(grid, &data);
                    }
                }
                Message::Event {
                    event: Event::BlockResized { block: b, size: s },
                    ..
                } if b == block => {
                    if let Some((grid, _)) = &mut term {
                        grid.resize(s.cols().into(), s.rows().into());
                    }
                }
                Message::Event {
                    event: Event::BlockClosed { block: b },
                    ..
                } if b == block => {
                    println!("Closed\t-\t0\t0");
                    return Ok(());
                }
                Message::Event {
                    event: Event::LeaseChanged { block: b, holder },
                    ..
                } if b == block => {
                    if holder != Some(pane.client) {
                        held = false;
                    }
                    if holder.is_none() && wanted && asking.is_none() {
                        asking = Some(send(&|req| Message::AcquireLease { req, block })?);
                    }
                }
                Message::Done { req, .. } if Some(req) == asking => {
                    asking = None;
                    held = wanted;
                    if held {
                        send(&|req| Message::Resize { req, block, size })?;
                    } else {
                        send(&|req| Message::ReleaseLease { req, block })?;
                    }
                }
                Message::Failed { req, reason, .. } if req == attach_id => return Err(reason),
                Message::Failed { req, .. } if Some(req) == asking => {
                    asking = None;
                    held = false;
                }
                Message::ClipboardRead { selection, .. } => {
                    send(&|req| Message::ClipboardReply {
                        req,
                        block,
                        selection,
                        data: None,
                    })?;
                }
                _ => changed = false,
            },
        }
        if changed && let Some((grid, _)) = &term {
            println!("{}", frame(grid, block, held));
        }
        io::stdout().flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        println!("Error\t-\t0\t0\t{}", e.replace(['\t', '\n', '\r'], " "));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mouse_tracking_follows_the_terminal() {
        let mut g = Grid::new(400, 8);
        let mut p = rusty_term_core::AnsiParser::new();
        let block = BlockId::from_uuid(rusty_uuid::Uuid::new_v4());
        assert!(mouse(&g, "down 0 0").is_none());
        p.advance(&mut g, b"\x1b[?1000h");
        assert_eq!(mouse(&g, "down 9 40").unwrap(), b"\x1b[M \"#");
        assert!(mouse(&g, "drag 9 40").is_none());
        assert!(mouse(&g, "down 3000 40").is_none());
        p.advance(&mut g, b"\x1b[?1002h\x1b[?1006h");
        assert!(frame(&g, block, true).starts_with("Live|0|0|0|1002"));
        assert!(!frame(&g, block, false).contains("|1002"));
        assert_eq!(key("mouse drag 9 40", Some(&g)).unwrap(), b"\x1b[<32;2;3M");
        assert_eq!(mouse(&g, "up 9 40").unwrap(), b"\x1b[<0;2;3m");
        assert_eq!(mouse(&g, "right:down 9 40").unwrap(), b"\x1b[<2;2;3M");
        assert_eq!(mouse(&g, "right:up 9 40").unwrap(), b"\x1b[<2;2;3m");
        assert_eq!(mouse(&g, "middle:drag 9 40").unwrap(), b"\x1b[<33;2;3M");
        assert!(mouse(&g, "move 9 40").is_none());
        p.advance(&mut g, b"\x1b[?1003h\x1b[?1016h");
        assert_eq!(mouse(&g, "move 9 40").unwrap(), b"\x1b[<35;10;41M");
        assert_eq!(mouse(&g, "WheelDown 9 40").unwrap(), b"\x1b[<65;10;41M");
        for bad in ["down -1 1", "down 3600 0", "down 0 160", "down 0 0 extra"] {
            assert!(mouse(&g, bad).is_none());
        }
        p.advance(&mut g, b"\x1b[?1016l\x1b[?1006l\x1b[?1015h");
        assert_eq!(mouse(&g, "up 9 40").unwrap(), b"\x1b[35;2;3M");
        p.advance(&mut g, b"\x1b[?1015l\x1b[?1005h");
        assert_eq!(mouse(&g, "down 3000 40").unwrap(), "\x1b[M Ů#".as_bytes());
        g.view_offset = 1;
        assert!(mouse(&g, "down 0 0").is_none());
    }
    #[test]
    fn modified_navigation_and_alternate_scroll() {
        let mut grid = Grid::new(24, 2);
        let mut parser = rusty_term_core::AnsiParser::new();
        assert_eq!(key("Left", Some(&grid)).unwrap(), b"\x1b[D");
        assert_eq!(key("Ctrl+Delete", None).unwrap(), b"\x1b[3;5~");
        assert_eq!(key("Ctrl+Space", None).unwrap(), b"\0");
        assert!(key("text:\x1b", None).is_none());
        parser.advance(&mut grid, b"\x1b[?1007h");
        assert!(navigate(&mut grid, "WheelUp"));
        parser.advance(&mut grid, b"\x1b[?1049h\x1b[?1h\x1b[?1007h");
        assert_eq!(key("Left", Some(&grid)).unwrap(), b"\x1bOD");
        assert_eq!(key("Ctrl+Left", Some(&grid)).unwrap(), b"\x1b[1;5D");
        assert_eq!(key("Shift+End", Some(&grid)).unwrap(), b"\x1b[1;2F");
        assert!(!navigate(&mut grid, "WheelDown"));
        assert_eq!(key("WheelDown", Some(&grid)).unwrap(), b"\x1bOB".repeat(3));
        parser.advance(&mut grid, b"\x1b[?1000h");
        assert!(key("WheelUp", Some(&grid)).is_none());
        parser.advance(&mut grid, b"\x1b[?1000l\x1b[?1007l");
        assert!(navigate(&mut grid, "WheelUp"));
        assert!(key("WheelUp", Some(&grid)).is_none());
    }
    #[test]
    fn titles_cannot_inject_frames() {
        assert_eq!(clean_label("a\tb\nLive\r\x1b"), "abLive");
        assert_eq!(directory(&[]), "@blocks");
    }
    #[test]
    fn viewport_and_find() {
        let mut grid = Grid::new(24, 2);
        let block = BlockId::from_uuid(rusty_uuid::Uuid::new_v4());
        let mut parser = rusty_term_core::AnsiParser::new();
        parser.advance(
            &mut grid,
            b"needle\r\nmiddle\r\n\x1b[4;38;2;255;0;0mred\x1b[0m\x1b[8msecret",
        );
        let line = frame(&grid, block, true);
        assert!(line.contains(";1,0,3,16711680,1252390,1"), "{line}");
        assert!(!line.contains("secret"));
        assert!(navigate(&mut grid, "Shift+PageUp"));
        assert!(frame(&grid, block, false).contains("\t-1\tneedle"));
        assert!(navigate(&mut grid, "find NEEDLE"));
        assert_eq!(grid.search_status(), Some((1, 1)));
        assert!(navigate(&mut grid, "find-stop"));
        assert_eq!(grid.view_offset, 0);
        assert_eq!(grid.search_status(), None);
        assert!(!navigate(&mut grid, "text:find-next"));
    }
}

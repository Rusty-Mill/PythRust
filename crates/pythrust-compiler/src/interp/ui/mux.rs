//! The optional sibling client owns the mux protocol. Only Workbench can
//! request a connection. Coalesce screen updates so a slow draw never queues
//! an unbounded number of frames, and keep pipe writes off the UI thread.
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

#[derive(Default)]
struct View {
    layout: String,
    pending_layout: String,
    arranged: String,
    sync_ready: bool,
    next_sync: Option<std::time::Instant>,
    directory: Vec<(String, String)>,
    refreshed: bool,
    frame: String,
    last: String,
    block: String,
    ended: bool,
}
fn layout_ids<'a>(spec: &'a str, view: &View) -> io::Result<Vec<&'a str>> {
    let invalid = || io::Error::other("Invalid or unavailable mux layout. Refresh with F4.");
    let mut ids = Vec::new();
    let mut depth = 0;
    // After the first float only overlay leaves can follow.
    let mut base = None;
    let mut leaf = false;
    for token in spec.split_whitespace() {
        if let Some((axis, ratio)) = token.split_once(':') {
            if axis == "float" {
                let values = ratio
                    .split(',')
                    .map(str::parse::<u16>)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| invalid())?;
                let [x, y, w, h] = values.as_slice() else {
                    return Err(invalid());
                };
                if !matches!(depth, 1 | 2)
                    || base.is_some_and(|n| depth != n + 1)
                    || !leaf
                    || *w < 10
                    || *h < 10
                    || x.saturating_add(*w) > 100
                    || y.saturating_add(*h) > 100
                {
                    return Err(invalid());
                }
                depth -= 1;
                base = Some(depth);
                leaf = false;
                continue;
            }
            leaf = false;
            if base.is_some()
                || depth < 2
                || !matches!(axis, "rows" | "cols")
                || !matches!(ratio.parse::<usize>(), Ok(1..=999))
            {
                return Err(invalid());
            }
            depth -= 1;
        } else {
            if ids.len() >= 8
                || ids.contains(&token)
                || !view.directory.iter().any(|(id, _)| id == token)
            {
                return Err(invalid());
            }
            leaf = true;
            ids.push(token);
            depth += 1;
        }
    }
    if depth != base.unwrap_or(1) || !ids.contains(&view.block.as_str()) {
        return Err(invalid());
    }
    Ok(ids)
}

struct Client {
    process: Child,
    events: mpsc::SyncSender<String>,
    view: Arc<Mutex<View>>,
}
impl Drop for Client {
    fn drop(&mut self) {
        // Let the helper release its lease before disconnecting. A stalled
        // bridge must not hold up window shutdown indefinitely.
        if self.events.try_send("detach".into()).is_ok() {
            for _ in 0..20 {
                if matches!(self.process.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Client {
    fn connect(previous: &str, initial: bool) -> io::Result<Self> {
        Self::launch(previous, initial, None)
    }
    fn launch(previous: &str, initial: bool, split: Option<&str>) -> io::Result<Self> {
        let socket = std::env::var_os("RUSTY_MUX_SOCKET")
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let path = std::env::current_exe()?
            .with_file_name(format!("pythrust-mux{}", std::env::consts::EXE_SUFFIX));
        let mut cmd = Command::new(&path);
        cmd.env_remove("MILL_BOARD_CLIENT_TOKEN");
        cmd.arg(socket);
        if !previous.is_empty() {
            cmd.arg(previous);
            if let Some(side) = split {
                cmd.arg(side);
            }
        } else if let Some(block) =
            std::env::var_os("PYTHRUST_MUX_BLOCK").filter(|s| initial && !s.is_empty())
        {
            cmd.arg(block);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut process = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| {
                io::Error::other(format!(
                    "Cannot start {} ({e}). Build rusty_mux_pythrust from rusty_mill.",
                    path.display()
                ))
            })?;
        let mut stdin = process.stdin.take().unwrap();
        let stdout = process.stdout.take().unwrap();
        let (events, rx) = mpsc::sync_channel::<String>(256);
        thread::spawn(move || {
            for event in rx {
                if writeln!(stdin, "{event}").is_err() {
                    break;
                }
            }
        });
        let view = Arc::new(Mutex::new(View {
            block: if split.is_some() {
                String::new()
            } else {
                previous.to_string()
            },
            ..Default::default()
        }));
        let latest = view.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let mut v = latest.lock().unwrap();
                if let Some(layout) = line.strip_prefix("@layout\t") {
                    v.pending_layout = layout.to_owned();
                    continue;
                }
                if let Some(status) = line.strip_prefix("@arranged\t") {
                    v.arranged = status.to_owned();
                    v.next_sync = None;
                    v.sync_ready = false;
                    continue;
                }
                if let Some(blocks) = line.strip_prefix("@blocks") {
                    let fields = blocks.split('\t').skip(1).collect::<Vec<_>>();
                    v.directory = fields
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .filter(|row| row[0].len() == 36)
                        .map(|row| (row[0].into(), row[1].into()))
                        .collect();
                    v.layout = std::mem::take(&mut v.pending_layout);
                    v.sync_ready = true;
                    v.refreshed = true;
                    continue;
                }
                if let Some(id) = line.split('\t').nth(1).filter(|id| id.len() == 36) {
                    v.block = id.into();
                }
                v.last.clone_from(&line);
                v.frame = line;
            }
            latest.lock().unwrap().ended = true;
        });
        Ok(Self {
            process,
            events,
            view,
        })
    }
}
#[derive(Default)]
struct Sessions {
    slots: Vec<Option<Client>>,
    active: usize,
    initialized: bool,
}
thread_local! {static SESSIONS:std::cell::RefCell<Sessions>=std::cell::RefCell::new(Sessions::default());}

pub(super) fn request(action: &str, value: &str) -> io::Result<String> {
    SESSIONS.with_borrow_mut(|pool| {
        if action == "mux.close" {
            *pool = Sessions::default();
            return Ok(String::new());
        }
        if pool.slots.is_empty() {
            pool.slots.push(None);
        }
        if action == "mux.number" {
            return Ok(format!("{}/{}", pool.active + 1, pool.slots.len()));
        }
        if action == "mux.split" {
            if !matches!(value, "right" | "down") || pool.slots.len() >= 8 {
                return Err(io::Error::other(
                    "Choose a split direction and keep fewer than eight open terminals",
                ));
            }
            let client = pool.slots[pool.active]
                .as_ref()
                .ok_or_else(|| io::Error::other("Connect a terminal first"))?;
            let id = {
                let view = client.view.lock().unwrap();
                if view.ended || view.block.is_empty() {
                    return Err(io::Error::other("Wait for the terminal to connect"));
                }
                view.block.clone()
            };
            client
                .events
                .try_send("blur".into())
                .map_err(|_| io::Error::other("Terminal busy"))?;
            let next = Client::launch(&id, false, Some(value))?;
            let previous = pool.active;
            pool.active = pool.slots.len();
            pool.slots.push(Some(next));
            return Ok(previous.to_string());
        }
        if action == "mux.collapse" {
            let peer = value
                .parse::<usize>()
                .ok()
                .filter(|&i| i != pool.active && i < pool.slots.len())
                .ok_or_else(|| io::Error::other("Unknown secondary terminal"))?;
            let old = pool.active;
            let ended = |index: usize| {
                pool.slots[index].as_ref().is_none_or(|c| {
                    let view = c.view.lock().unwrap();
                    view.ended || matches!(view.last.split('\t').next(), Some("Closed" | "Error"))
                })
            };
            let remove = if ended(old) {
                old
            } else if ended(peer) {
                peer
            } else {
                return Ok(String::new());
            };
            let keep = if remove == old { peer } else { old };
            pool.slots.remove(remove);
            pool.active = keep - usize::from(keep > remove);
            return Ok(if remove == old { "swap" } else { "keep" }.into());
        }
        if action == "mux.peek" {
            let index = value
                .parse::<usize>()
                .ok()
                .filter(|&i| i != pool.active && i < pool.slots.len())
                .ok_or_else(|| io::Error::other("Unknown secondary terminal"))?;
            if let Some(c) = &pool.slots[index] {
                let mut view = c.view.lock().unwrap();
                if !view.frame.is_empty() {
                    return Ok(std::mem::take(&mut view.frame));
                }
                if view.ended {
                    return Ok(format!("Disconnected\t{}\t0\t0", view.block));
                }
            }
            return Ok(String::new());
        }
        if matches!(action, "mux.sync" | "mux.arranged" | "mux.arrange") {
            let Some(client) = pool.slots[pool.active].as_ref() else {
                return Ok(String::new());
            };
            let mut v = client.view.lock().unwrap();
            if action == "mux.arrange" {
                if value.contains(['\n', '\r']) || value.len() > 48 || v.ended {
                    return Err(io::Error::other("Invalid layout action"));
                }
                client
                    .events
                    .try_send(format!("arrange {value}"))
                    .map_err(|_| io::Error::other("Terminal busy"))?;
                v.sync_ready = false;
                v.arranged.clear();
                return Ok(String::new());
            }
            if action == "mux.arranged" {
                return Ok(std::mem::take(&mut v.arranged));
            }
            let now = std::time::Instant::now();
            if v.next_sync.is_none_or(|next| now >= next) {
                let _ = client.events.try_send("list".into());
                v.next_sync = Some(now + std::time::Duration::from_millis(1250));
            }
            if !v.sync_ready || v.layout == value || v.layout.is_empty() {
                return Ok(String::new());
            }
            v.sync_ready = false;
            let Ok(_) = layout_ids(&v.layout, &v) else {
                return Ok("refresh".into());
            };
            let layout = v.layout.clone();
            drop(v);
            // Passive refresh never attaches another shell.
            let known: std::collections::HashSet<_> = pool
                .slots
                .iter()
                .flatten()
                .filter_map(|c| {
                    let view = c.view.lock().unwrap();
                    (!view.ended).then(|| view.block.clone())
                })
                .collect();
            if layout
                .split_whitespace()
                .filter(|t| !t.contains(':'))
                .any(|id| !known.contains(id))
            {
                return Ok("refresh".into());
            }
            return Ok(layout);
        }
        if matches!(action, "mux.restore" | "mux.follow" | "mux.layout") {
            let Some(client) = pool.slots[pool.active].as_ref() else {
                return Ok(String::new());
            };
            let view = client.view.lock().unwrap();
            if view.layout.is_empty() {
                return Ok(String::new());
            }
            if action == "mux.layout" {
                return Ok(view.layout.clone());
            }
            if value != view.layout {
                return Err(io::Error::other("Layout changed. Refresh with F4."));
            }
            if value == "oversize" {
                return Err(io::Error::other("This window has more than eight panes."));
            }
            let ids = layout_ids(value, &view)?;
            drop(view);
            let mut mapping = std::collections::HashMap::new();
            for (i, slot) in pool.slots.iter().enumerate() {
                if let Some(c) = slot {
                    let v = c.view.lock().unwrap();
                    if !v.ended {
                        mapping.insert(v.block.clone(), i);
                    }
                }
            }
            let missing = ids.iter().filter(|id| !mapping.contains_key(**id)).count();
            if action == "mux.follow" && missing != 0 {
                return Err(io::Error::other(
                    "Layout changed. Review new panes with F4.",
                ));
            }
            if pool.slots.len() + missing > 8 {
                return Err(io::Error::other(
                    "Detach unused terminals to restore this window.",
                ));
            }
            // A failed launch drops all new clients without disturbing the active layout.
            let mut added = Vec::new();
            for id in &ids {
                if !mapping.contains_key(*id) {
                    mapping.insert(id.to_string(), pool.slots.len() + added.len());
                    added.push(Some(Client::connect(id, false)?));
                }
            }
            pool.slots.extend(added);
            for id in ids {
                let i = mapping[id];
                if let Some(c) = &pool.slots[i] {
                    let mut v = c.view.lock().unwrap();
                    v.frame = v.last.clone();
                }
            }
            return Ok(value
                .split_whitespace()
                .map(|token| {
                    mapping
                        .get(token)
                        .map_or_else(|| token.to_string(), usize::to_string)
                })
                .collect::<Vec<_>>()
                .join(" "));
        }
        if action == "mux.directory" || action == "mux.attach" {
            let Some(client) = pool.slots[pool.active].as_ref() else {
                return Ok(String::new());
            };
            let mut view = client.view.lock().unwrap();
            if action == "mux.directory" {
                if !view.refreshed {
                    return Ok(String::new());
                }
                view.refreshed = false;
                let directory = view.directory.clone();
                drop(view);
                let known: std::collections::HashSet<_> = pool
                    .slots
                    .iter()
                    .flatten()
                    .map(|c| c.view.lock().unwrap().block.clone())
                    .collect();
                let rows = directory
                    .iter()
                    .filter(|(id, _)| !known.contains(id))
                    .map(|(id, title)| format!("{id}\t{title}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(format!("\n{rows}"));
            }
            if !view.directory.iter().any(|(id, _)| id == value) {
                return Err(io::Error::other("Refresh the terminal picker"));
            }
            drop(view);
            if pool.slots.len() >= 8 {
                return Err(io::Error::other("Eight terminals open. Detach one first."));
            }
            let next = Client::connect(value, false)?;
            pool.active = pool.slots.len();
            pool.slots.push(Some(next));
            return Ok("selected".into());
        }
        if action == "mux.list" {
            return Ok(pool
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, slot)| {
                    let v = slot.as_ref()?.view.lock().unwrap();
                    let state = if v.ended {
                        "Disconnected"
                    } else {
                        v.last
                            .split(['|', '\t'])
                            .next()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Connecting")
                    };
                    Some(format!("{}\t{}\t{}", i, state, v.block))
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        if matches!(
            action,
            "mux.next" | "mux.prev" | "mux.new" | "mux.detach" | "mux.select"
        ) {
            let dest = if action == "mux.select" {
                value
                    .parse::<usize>()
                    .ok()
                    .filter(|&i| i < pool.slots.len())
                    .ok_or_else(|| io::Error::other("No such terminal"))?
            } else {
                0
            };
            let n = pool.slots.len();
            if action == "mux.new" && n >= 8 && pool.slots[pool.active].is_some() {
                return Err(io::Error::other("Eight terminals open. Detach one first."));
            }
            if let Some(client) = &pool.slots[pool.active] {
                if !client.view.lock().unwrap().ended && action != "mux.detach" {
                    client
                        .events
                        .try_send("blur".into())
                        .map_err(|_| io::Error::other("Terminal busy"))?;
                }
            }
            match action {
                "mux.new" => {
                    pool.initialized = true;
                    if pool.slots[pool.active].is_some() {
                        pool.slots.push(None);
                        pool.active = n;
                    }
                }
                "mux.detach" => {
                    pool.slots.remove(pool.active);
                    pool.active = pool.active.min(pool.slots.len().saturating_sub(1));
                }
                "mux.select" => pool.active = dest,
                "mux.next" => pool.active = (pool.active + 1) % n,
                _ => pool.active = (pool.active + n - 1) % n,
            }
            return Ok(if pool.slots.is_empty() {
                "empty"
            } else {
                "selected"
            }
            .into());
        }
        let slot = &mut pool.slots[pool.active];
        if action == "mux.closed" {
            *slot = None;
            return Ok(String::new());
        }
        if action == "mux.open" {
            if let Some(c) = slot.as_ref() {
                let mut view = c.view.lock().unwrap();
                if !view.ended {
                    view.frame = view.last.clone();
                    return Ok(String::new());
                }
            }
            let id = slot
                .as_ref()
                .map(|c| c.view.lock().unwrap().block.clone())
                .unwrap_or_default();
            *slot = Some(Client::connect(&id, !pool.initialized)?);
            pool.initialized = true;
            return Ok(String::new());
        }
        let Some(client) = slot else {
            return Ok(String::new());
        };
        if action == "mux.poll" {
            let mut v = client.view.lock().unwrap();
            if !v.frame.is_empty() {
                return Ok(std::mem::take(&mut v.frame));
            }
            if v.ended {
                return Ok(format!("Disconnected\t{}\t0\t0", v.block));
            }
        } else if action == "mux.send" && !value.contains(['\r', '\n']) {
            client
                .events
                .try_send(value.to_string())
                .map_err(|_| io::Error::other("Terminal disconnected or busy"))?;
        }
        Ok(String::new())
    })
}

#[cfg(test)]
mod tests {
    use super::request;
    #[test]
    fn restore_validates_tree_before_launching() {
        let view = super::View {
            block: "a".into(),
            directory: ["a", "b", "c"]
                .into_iter()
                .map(|id| (id.to_owned(), String::new()))
                .collect(),
            ..Default::default()
        };
        assert_eq!(
            super::layout_ids("a b c rows:300 cols:600", &view).unwrap(),
            ["a", "b", "c"]
        );
        assert!(super::layout_ids("a b float:10,20,40,50 c float:20,30,60,60", &view).is_ok());
        for valid in [
            "a",
            "a float:5,5,50,40",
            "b float:20,20,40,40 a float:0,0,10,10",
        ] {
            assert!(super::layout_ids(valid, &view).is_ok());
        }
        for invalid in [
            "a float:10,10,40,40 b",
            "a float:10,10,40,40 b c float:0,0,50,50",
            "a b float:50,0,51,20",
            "a b float:0,0,4,50",
            "a b float:0,0,50,50 c cols:500",
            "a b",
            "a a cols:500",
            "b c rows:300",
            "a x cols:400",
            "a b cols:1000",
            "a cols:300 b",
            "a b bad:400",
        ] {
            assert!(super::layout_ids(invalid, &view).is_err());
        }
    }
    #[test]
    fn invalid_pair_requests_leave_the_active_slot_unchanged() {
        request("mux.close", "").unwrap();
        for (action, value) in [
            ("mux.peek", "0"),
            ("mux.collapse", "9"),
            ("mux.split", "bad"),
            ("mux.split", "right"),
        ] {
            assert!(request(action, value).is_err());
        }
        assert_eq!(request("mux.number", "").unwrap(), "1/1");
        assert_eq!(request("mux.restore", "unknown").unwrap(), "");
        request("mux.close", "").unwrap();
    }
    #[test]
    fn switching_and_detaching_slots() {
        let call = |action| request(action, "").unwrap();
        call("mux.close");
        call("mux.new");
        assert_eq!(call("mux.number"), "1/1");
        super::SESSIONS.with_borrow_mut(|pool| {
            pool.slots.resize_with(8, || None);
            pool.active = 7;
        });
        assert_eq!(call("mux.number"), "8/8");
        call("mux.next");
        assert_eq!(call("mux.number"), "1/8");
        assert!(request("mux.select", "8").is_err());
        request("mux.select", "3").unwrap();
        assert_eq!(call("mux.number"), "4/8");
        request("mux.select", "0").unwrap();
        call("mux.prev");
        call("mux.detach");
        assert_eq!(call("mux.number"), "7/7");
        call("mux.close");
        assert_eq!(call("mux.detach"), "empty");
    }
}

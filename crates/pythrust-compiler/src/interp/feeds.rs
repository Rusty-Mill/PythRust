//! Read-only, fixed-operation adapters for the built-in workspace.
//! A configured directory is explicit snapshot mode, never a live fallback.
use process_wrap::std::CommandWrap;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashSet,
    env,
    fs::File,
    io::{self, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};
type Result<T> = std::result::Result<T, String>;
const CAP: u64 = 8 * 1024 * 1024;
const SOURCES: [&str; 8] = [
    "board",
    "inbox",
    "waiting",
    "projects",
    "repositories",
    "duplicates",
    "consolidation",
    "activity",
];

fn setting(key: &str) -> Result<String> {
    env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| format!("Configure {key} to read this service."))
}
fn program(name: &str) -> Result<Command> {
    let path = PathBuf::from(setting(name)?);
    if !path.is_absolute() || !path.is_file() {
        return Err(format!("{name} must name an absolute executable path."));
    }
    #[cfg(windows)]
    if !path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
    {
        return Err(format!("{name} must be an exe."));
    }
    Ok(Command::new(path))
}
fn read_json(input: impl Read) -> Result<Value> {
    let mut bytes = Vec::new();
    input
        .take(CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read service response")?;
    if bytes.len() > CAP as usize {
        return Err("Response exceeds 8 MiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid service JSON".into())
}
struct Feed {
    folder: Option<PathBuf>,
    stop: Arc<AtomicBool>,
    deadline: Instant,
}
impl Feed {
    fn check(&self) -> Result<()> {
        if self.stop.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        if Instant::now() >= self.deadline {
            return Err("Service timed out".into());
        }
        Ok(())
    }
    fn call(&self, mut cmd: Command, allow_partial: bool) -> Result<Value> {
        self.check()?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut wrapped = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrapped.wrap(process_wrap::std::ProcessGroup::leader());
        #[cfg(windows)]
        wrapped
            .wrap(process_wrap::std::CreationFlags(
                windows::Win32::System::Threading::CREATE_NO_WINDOW,
            ))
            .wrap(process_wrap::std::JobObject);
        let mut child = wrapped
            .spawn()
            .map_err(|_| "Could not launch configured client")?;
        let stdout = child.stdout().take().unwrap();
        let reader = thread::spawn(move || read_json(stdout));
        loop {
            if let Err(e) = self.check() {
                let _ = child.kill();
                return Err(e);
            }
            if reader.is_finished() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let reply = reader.join().map_err(|_| "Read failed")?;
                        if !status.success() && !(allow_partial && status.code() == Some(2)) {
                            return Err(format!(
                                "Client {status}. Check permissions and service settings."
                            ));
                        }
                        let mut v = reply?;
                        if !status.success() && v.is_object() {
                            v["partial"] = json!(true)
                        }
                        return Ok(v);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        let _ = child.kill();
                        return Err("Client failed".into());
                    }
                }
            }
            thread::sleep(Duration::from_millis(30));
        }
    }
    fn read(&self, name: &str, args: Value) -> Result<Value> {
        self.check()?;
        if let Some(dir) = &self.folder {
            let file = dir.join(format!("{name}.json"));
            if !file.is_file() {
                return Err(format!("Missing snapshot {name}.json"));
            }
            return read_json(File::open(file).map_err(|_| "Cannot open snapshot")?);
        }
        if matches!(name, "inbox" | "board" | "choose" | "hands") {
            let mut cmd = program("PYTHRUST_BOARD_CLIENT")?;
            cmd.arg("--call");
            if name == "inbox" {
                cmd.arg("inbox_list");
            } else {
                cmd.args(["board_list", "--call-args"])
                    .arg(args.to_string());
            }
            cmd.arg("--board-url").arg(setting("PYTHRUST_BOARD_URL")?);
            return self.call(cmd, false);
        }
        let mut cmd = program("PYTHRUST_PORTFOLIO_CLI")?;
        cmd.env_remove("MILL_BOARD_CLIENT_TOKEN");
        let now = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(|_| "Clock unavailable")?;
        let registry = matches!(name, "projects" | "repositories");
        let query = match name {
            "projects" => json!({"type":"entities","kind":"project"}),
            "repositories" => json!({"type":"entities","kind":"repository"}),
            "duplicates" => json!({"type":"identify_duplicates"}),
            "consolidation" => json!({"type":"recommend_consolidation"}),
            "activity" => json!({"type":"get_activity_candidates","project":null}),
            _ => return Err("Unknown service".into()),
        };
        let contract = if registry {
            "portfolio-registry-query-v1"
        } else {
            "portfolio-agent-query-v2"
        };
        let request = json!({"contract":contract,"query":query,"knowledge":now,"effective":now,
             "stale_before":"1970-01-01T00:00:00Z","limit":100,"cursor":null});
        let mut temp = tempfile::NamedTempFile::new().map_err(|_| "Cannot create query")?;
        write!(temp, "{request}").map_err(|_| "Cannot write query")?;
        cmd.arg(if registry {
            "registry-query"
        } else {
            "agent-query"
        })
        .arg(setting("PYTHRUST_PORTFOLIO_DB")?)
        .arg(setting("PYTHRUST_REGISTRY_ID")?)
        .arg(temp.path())
        .arg(setting("PYTHRUST_PORTFOLIO_POLICY")?);
        if name == "activity" {
            cmd.arg(setting("PYTHRUST_SYNC_CONFIG")?)
                .arg(setting("PYTHRUST_DERIVED")?);
        }
        // Release the Windows temporary file handle while the client reads.
        let _request_path = temp.into_temp_path();
        self.call(cmd, !registry)
    }
    fn cards(&self, name: &str) -> Result<Vec<Value>> {
        let mut args = json!({"limit":100,"view":"summary"});
        if name == "board" {
            if let Ok(project) = setting("PYTHRUST_BOARD_PROJECT") {
                args["project"] = json!(project)
            }
        } else {
            args["tag"] = json!(if name == "choose" {
                "needs-nano"
            } else {
                "needs-hands-on"
            });
            args["project_status"] = json!(["active", "paused", "experiment", "archived"]);
        }
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for _ in 0..50 {
            let page = self.read(name, args.clone())?;
            let rows = page
                .as_array()
                .or_else(|| page["cards"].as_array())
                .ok_or("Invalid card list")?;
            for row in rows {
                if !seen.insert(field(row, "id")?.to_owned()) {
                    return Err("Duplicate card in feed".into());
                }
                if name != "board" {
                    let tag = args["tag"].as_str().unwrap();
                    if field(row, "column")? == "done" || !strings(row, "tags")?.contains(&tag) {
                        continue;
                    }
                }
                result.push(row.clone());
            }
            if page["next_cursor"].is_null() {
                return Ok(result);
            }
            if self.folder.is_some() {
                return Err("Incomplete card snapshot".into());
            }
            args["cursor"] = json!(field(&page, "next_cursor")?);
        }
        Err("Too many pages. Set PYTHRUST_BOARD_PROJECT.".into())
    }
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing or invalid {k}"))
}
fn strings<'a>(v: &'a Value, k: &str) -> Result<Vec<&'a str>> {
    v[k].as_array()
        .ok_or_else(|| format!("Missing {k}"))?
        .iter()
        .map(|x| x.as_str().ok_or_else(|| format!("Invalid {k}")))
        .collect()
}
fn clean(s: &str) -> String {
    s.chars()
        .take(4096)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
struct Rows {
    body: String,
    keys: HashSet<String>,
    partial: bool,
}
impl Rows {
    fn push(&mut self, id: &str, title: &str, subtitle: &str, detail: &str) -> Result<()> {
        let key = clean(id);
        if !self.keys.insert(key.clone()) {
            return Err("Repeated record ID".into());
        }
        self.body.push_str(&format!(
            "\n{key}\t{}\t{}\t{}",
            clean(title),
            clean(subtitle),
            clean(detail)
        ));
        if self.body.len() > CAP as usize {
            return Err("Too many records".into());
        }
        Ok(())
    }
    fn inbox(&mut self, v: &Value) -> Result<()> {
        for row in v.as_array().ok_or("Invalid inbox")? {
            let id = field(row, "id")?;
            let reason = field(row, "reason")?;
            let rev = row["rev"].as_u64().ok_or("Invalid inbox revision")?;
            let title = row["card"]["title"]
                .as_str()
                .or_else(|| row["claim"]["text"].as_str())
                .unwrap_or(id);
            let label = row["label"].as_str().unwrap_or(reason);
            let mut detail = format!("Decision {id}   /   revision {rev}   /   {reason}");
            if let Some(stakes) = row["stakes"].as_str() {
                detail.push_str(&format!("   /   Stakes: {stakes}"))
            }
            if let Some(claim) = row["claim"]["text"].as_str() {
                detail.push_str(&format!("   /   {claim}"))
            }
            if !row["candidates"].is_null() {
                for c in row["candidates"].as_array().ok_or("Invalid candidates")? {
                    detail.push_str(&format!("   /   Option: {}", field(c, "text")?));
                }
            }
            self.push(
                &format!("decision:{id}"),
                title,
                &format!("Decision   /   {label}"),
                &detail,
            )?;
        }
        Ok(())
    }
    fn board(&mut self, group: &str, mut cards: Vec<Value>) -> Result<()> {
        cards.sort_by_key(|v| v["created_ms"].as_u64().unwrap_or_default());
        for v in cards {
            let project = field(&v, "project")?;
            let column = field(&v, "column")?;
            let title = field(&v, "title")?;
            let n = v["number"].as_u64().ok_or("Missing card number")?;
            let tags = strings(&v, "tags")?.join(", ");
            let id = field(&v, "id")?;
            let label = if group == "board" { column } else { group };
            self.push(
                &format!("{group}:{id}"),
                &format!("#{n}  {title}"),
                &format!("{label}   /   {project}"),
                &format!("{project}   /   {column}   /   #{n}   /   Tags: {tags}   /   {id}"),
            )?;
        }
        Ok(())
    }

    fn portfolio(&mut self, name: &str, v: &Value) -> Result<()> {
        let registry = matches!(name, "projects" | "repositories");
        if registry && v["contract"] != "portfolio-registry-query-v1"
            || !registry
                && (v["contract"] != "portfolio-agent-query-v2" || v["schema_version"] != 2)
        {
            return Err("Unexpected Portfolio contract or schema".into());
        }
        self.partial =
            v["partial"] == true || v["truncated"] == true || !v["next_cursor"].is_null();
        for item in v["items"].as_array().ok_or("Missing portfolio items")? {
            if registry {
                let e = &item["entity"];
                let kind = field(e, "kind")?;
                if kind
                    != if name == "projects" {
                        "project"
                    } else {
                        "repository"
                    }
                {
                    return Err("Wrong entity kind".into());
                }
                let id = field(e, "id")?;
                self.push(id, field(e, "label")?, kind, id)?;
            } else if name == "activity" {
                let basis = field(item, "basis")?;
                let kind = field(item, "kind")?;
                if item["advisory"] != true
                    || item["decision_required"] != true
                    || !matches!(basis, "observed" | "inferred")
                    || !matches!(
                        kind,
                        "activity_observation" | "dormancy_candidate" | "link_candidate"
                    )
                {
                    return Err("Unqualified activity response".into());
                }
                let d = &item["detail"];
                let repo = field(d, "repository")?;
                let project = if kind == "link_candidate" {
                    field(d, "project")?
                } else {
                    ""
                };
                let evidence = strings(d, "evidence")?.join(", ");
                let stamp = d["occurred_at"]
                    .as_str()
                    .or_else(|| d["last_work_at"].as_str())
                    .unwrap_or("");
                let note = d["note"]
                    .as_str()
                    .or_else(|| d["description"].as_str())
                    .unwrap_or("");
                self.push(
                    &format!("{kind}:{repo}:{project}:{stamp}:{evidence}"),
                    repo,
                    &format!("{}   /   {basis}", kind.replace('_', " ")),
                    &format!("Advisory only / Decision required / {project} {stamp} / {note} / Evidence: {evidence}"),
                )?;
            } else {
                if item["verified_duplicate"] != false
                    || (name == "consolidation"
                        && (item["decision_required"] != true || item["advisory_only"] != true))
                {
                    return Err("Missing candidate qualifications".into());
                }
                let label = field(item, "label")?;
                let repos = strings(item, "repositories")?.join(", ");
                let mut evidence = Vec::new();
                for p in item["provisions"].as_array().ok_or("Missing provisions")? {
                    evidence.extend(strings(p, "evidence_ids")?);
                }
                let note = item["note"].as_str().unwrap_or("");
                self.push(
                    &format!("{label}:{repos}"),
                    label,
                    "Unverified candidate",
                    &format!(
                        "Advisory only / Decision required / {repos} / Evidence: {} / {note}",
                        evidence.join(", ")
                    ),
                )?;
            }
        }
        Ok(())
    }
}
impl Feed {
    fn load(&self, name: &str) -> Result<String> {
        let mut rows = Rows {
            body: String::new(),
            keys: HashSet::new(),
            partial: false,
        };
        match name {
            "board" => rows.board("board", self.cards("board")?)?,
            "inbox" | "waiting" => {
                rows.inbox(&self.read("inbox", Value::Null)?)?;
                if name == "waiting" {
                    rows.board("Choose", self.cards("choose")?)?;
                    rows.board("Do", self.cards("hands")?)?;
                }
            }
            _ => rows.portfolio(name, &self.read(name, Value::Null)?)?,
        }
        let origin = if self.folder.is_some() {
            "Snapshot"
        } else {
            "Service"
        };
        let warning = if rows.partial {
            "   /   Partial results"
        } else {
            ""
        };
        Ok(format!(
            "{origin}   /   {} records{warning}{}",
            rows.keys.len(),
            rows.body
        ))
    }
}
struct Pending {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<Result<String>>>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
thread_local! {static TASK:RefCell<Option<Pending>>=const{RefCell::new(None)};}
pub(super) fn request(action: &str, value: &str) -> io::Result<String> {
    TASK.with_borrow_mut(|slot| {
        match action {
            "feed.start" if SOURCES.contains(&value) => {
                *slot = None;
                let stop = Arc::new(AtomicBool::new(false));
                let feed = Feed {
                    stop: stop.clone(),
                    folder: env::var_os("PYTHRUST_FEED_DIR")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from),
                    deadline: Instant::now() + Duration::from_secs(30),
                };
                let name = value.to_owned();
                *slot = Some(Pending {
                    stop,
                    handle: Some(thread::spawn(move || feed.load(&name))),
                });
            }
            "feed.cancel" => *slot = None,
            "feed.poll" => {
                if slot
                    .as_ref()
                    .and_then(|t| t.handle.as_ref())
                    .is_some_and(|h| h.is_finished())
                {
                    let handle = slot.take().unwrap().handle.take().unwrap();
                    return handle
                        .join()
                        .map_err(|_| io::Error::other("Service worker failed"))?
                        .map_err(io::Error::other);
                }
            }
            _ => return Err(io::Error::other("Unknown feed operation")),
        }
        Ok(String::new())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn read(name: &str, value: Value) -> Result<String> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(format!("{name}.json")), value.to_string()).unwrap();
        Feed {
            folder: Some(dir.path().into()),
            stop: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_secs(2),
        }
        .load(name)
    }
    #[test]
    fn strict_feeds() {
        assert!(request("feed.start", "card_move").is_err());
        assert!(read("board", json!({"cards":[],"next_cursor":"more"})).is_err());
        assert!(read("inbox", json!([{"id":"x"}])).is_err());
        assert!(read("projects", json!({"contract":"unexpected","items":[]})).is_err());
        assert!(read("duplicates",json!({"contract":"portfolio-agent-query-v2","schema_version":2,"items":[{"label":"unqualified"}]})).is_err());
        let text=read("board",json!({"cards":[{"id":"1","title":"Test\nNew\trow","number":12,"column":"ready","project":"A","tags":[]}]})).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert_eq!(text.lines().nth(1).unwrap().split('\t').count(), 4);
    }
    #[test]
    fn waiting_combines_decisions_and_open_tagged_cards() {
        let dir = tempfile::tempdir().unwrap();
        for (name, v) in [
            ("inbox", json!([{"id":"t","reason":"Question","rev":2}])),
            (
                "choose",
                json!([{"id":"1","number":1,"tags":["needs-nano"],"title":"Pick","column":"ready","project":"A"}]),
            ),
            (
                "hands",
                json!([{"id":"2","tags":["needs-hands-on"],"column":"done"}]),
            ),
        ] {
            std::fs::write(dir.path().join(format!("{name}.json")), v.to_string()).unwrap();
        }
        let text = Feed {
            folder: Some(dir.path().into()),
            stop: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_secs(2),
        }
        .load("waiting")
        .unwrap();
        assert_eq!(text.lines().count(), 3);
        assert!(text.contains("Choose:1"));
    }
}

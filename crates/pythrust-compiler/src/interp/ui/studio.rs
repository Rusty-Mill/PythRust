//! Host services used only by the bundled workbench. No shell, no command
//! strings, and no implicit saving or execution when opening a document.
use process_wrap::std::{ChildWrapper, CommandWrap};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

const MAX_FILE: usize = 1_048_576;
const MAX_LOG: usize = 64 * 1024;

struct Document {
    path: PathBuf,
    original: Option<String>,
}

fn read_source(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(info) if !info.is_file() => {
            return Err(io::Error::other("Choose a regular .pyr or .md file"))
        }
        Ok(info) if info.len() > MAX_FILE as u64 => {
            return Err(io::Error::other("Source exceeds 1 MiB"))
        }
        _ => {}
    }
    Ok(Some(fs::read_to_string(path)?))
}

impl Document {
    fn open(name: &str) -> io::Result<Self> {
        let path = std::path::absolute(name)?;
        if path
            .extension()
            .is_none_or(|ext| ext != "pyr" && ext != "md")
        {
            return Err(io::Error::other("Choose a path ending in .pyr or .md"));
        }
        let original = read_source(&path)?;
        Ok(Self { path, original })
    }

    fn current(&self) -> io::Result<()> {
        if read_source(&self.path)? != self.original {
            return Err(io::Error::other(
                "File changed on disk. Copy your edits before reopening.",
            ));
        }
        Ok(())
    }

    fn save(&mut self, text: &str) -> io::Result<()> {
        self.current()?;
        let crlf = self.original.as_ref().is_some_and(|s| s.contains("\r\n"));
        let content = if crlf {
            text.replace('\n', "\r\n")
        } else {
            text.to_owned()
        };
        if content.len() > MAX_FILE {
            return Err(io::Error::other("Source exceeds 1 MiB"));
        }
        let mut file = tempfile::NamedTempFile::new_in(
            self.path
                .parent()
                .ok_or_else(|| io::Error::other("Missing parent directory"))?,
        )?;
        file.write_all(content.as_bytes())?;
        file.as_file().sync_all()?;
        if self.original.is_some() {
            // Windows enforces locked reads and replacement sharing itself.
            // Holding our own handle there would block the rename.
            #[cfg(unix)]
            let original = fs::File::open(&self.path)?;
            #[cfg(unix)]
            original.try_lock().map_err(|error| match error {
                fs::TryLockError::WouldBlock => io::Error::other("Source file is locked"),
                fs::TryLockError::Error(error) => error,
            })?;
            let permissions = fs::metadata(&self.path)?.permissions();
            if permissions.readonly() {
                return Err(io::Error::other("Source file is read-only"));
            }
            file.as_file().set_permissions(permissions)?;
            self.current()?;
            file.persist(&self.path).map_err(|e| e.error)?;
        } else {
            file.persist_noclobber(&self.path).map_err(|e| e.error)?;
        }
        self.original = Some(content);
        Ok(())
    }
}

fn capture(mut pipe: impl Read + Send + 'static) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut buf = [0; 8192];
        let mut truncated = false;
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(MAX_LOG - bytes.len());
                    bytes.extend_from_slice(&buf[..take]);
                    truncated |= n > take;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let mut text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
        if truncated {
            text.push_str("\n[output truncated]");
        }
        text
    })
}

struct Job {
    action: String,
    child: Box<dyn ChildWrapper>,
    streams: Vec<JoinHandle<String>>,
    finished: bool,
}
impl Job {
    fn spawn(action: &str, command: Command) -> io::Result<Self> {
        let mut command = CommandWrap::from(command);
        #[cfg(unix)]
        command.wrap(process_wrap::std::ProcessGroup::leader());
        #[cfg(windows)]
        command
            .wrap(process_wrap::std::CreationFlags(
                windows::Win32::System::Threading::CREATE_NO_WINDOW,
            ))
            .wrap(process_wrap::std::JobObject);
        let mut child = command.spawn()?;
        let mut streams = Vec::new();
        if let Some(out) = child.stdout().take() {
            streams.push(capture(out));
        }
        if let Some(err) = child.stderr().take() {
            streams.push(capture(err));
        }
        Ok(Self {
            action: action.into(),
            child,
            streams,
            finished: false,
        })
    }

    fn stop(&mut self) -> io::Result<()> {
        if !self.finished {
            // Signal the entire group before reaping its leader, even if
            // a descendant is the only process still holding a pipe.
            if let Err(error) = self.child.start_kill() {
                if self.child.try_wait()?.is_none() {
                    return Err(error);
                }
            } else {
                self.child.inner_mut().wait()?;
            }
            self.finished = true;
        }
        Ok(())
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Revision {
    Ready(SystemTime, u64),
    Missing,
    Unavailable,
}

fn revision(path: &Path) -> Revision {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() && info.len() <= MAX_FILE as u64 => info
            .modified()
            .map(|time| Revision::Ready(time, info.len()))
            .unwrap_or(Revision::Unavailable),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Revision::Missing,
        _ => Revision::Unavailable,
    }
}

#[derive(Default)]
struct LibraryWatch {
    observed: BTreeMap<String, (Revision, &'static str)>,
    checked: Option<Instant>,
    names: String,
    review: Option<(PathBuf, String)>,
}

impl LibraryWatch {
    fn poll(&mut self, path: &Path, names: &str) -> io::Result<String> {
        if self.names == names
            && self
                .checked
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return Ok(String::new());
        }
        let saved = revision(path);
        let mut current = BTreeMap::new();
        let mut rows = Vec::new();
        for name in names.lines() {
            if name.len() > 120
                || !name.ends_with(".pyr")
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._- ".contains(&c))
            {
                return Err(io::Error::other("Invalid library filename"));
            }
            let sibling = path.with_file_name(name);
            let state = if sibling == path {
                Revision::Unavailable
            } else {
                revision(&sibling)
            };
            let status = match (state, self.observed.get(name)) {
                (Revision::Missing, _) => "Missing",
                (Revision::Unavailable, _) => "Unavailable",
                (_, Some((previous, status))) if *previous == state => *status,
                (_, Some(_)) => "Changed",
                (Revision::Ready(time, _), None) if matches!(saved, Revision::Ready(t, _) if time > t) => {
                    "Newer"
                }
                _ => "Watching",
            };
            current.insert(name.to_owned(), (state, status));
            rows.push(status);
        }
        self.checked = Some(Instant::now());
        self.names = names.to_owned();
        self.observed = current;
        Ok(rows.join("\n"))
    }
}

#[derive(Default)]
struct Session {
    libraries: LibraryWatch,
    file: Option<Document>,
    job: Option<Job>,
}

impl Session {
    fn action(&mut self, action: &str, value: &str) -> io::Result<String> {
        if action == "poll" || action == "stop" {
            let Some(job) = &mut self.job else {
                return Ok(String::new());
            };
            if action == "stop" {
                job.stop()?;
                let message = format!("{} stopped", job.action);
                self.job = None;
                return Ok(message);
            }
            if !job.streams.iter().all(|stream| stream.is_finished()) {
                return Ok(String::new());
            }
            let Some(status) = job.child.try_wait()? else {
                return Ok(String::new());
            };
            job.finished = true;
            let mut log = format!("{}  /  {}", job.action, status);
            for stream in job.streams.drain(..) {
                let text = stream.join().unwrap_or_default();
                if !text.is_empty() {
                    log.push('\n');
                    log.push_str(&text);
                }
            }
            self.job = None;
            return Ok(log);
        }
        if self.job.is_some() {
            return Err(io::Error::other("A command is already running"));
        }
        if action == "layout_path" {
            for i in 1..=999 {
                let path = format!("layout-{i}.pyr");
                if !Path::new(&path).try_exists()? {
                    return Ok(path);
                }
            }
            return Err(io::Error::other("Open a new .pyr file from the editor"));
        }
        if action == "open" {
            let doc = Document::open(value)?;
            let text = doc.original.as_deref().unwrap_or("").replace("\r\n", "\n");
            self.libraries = LibraryWatch::default();
            self.file = Some(doc);
            return Ok(text);
        }
        let doc = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("Open a source file first"))?;
        if matches!(action, "png.path" | "image.path") {
            let extension = value.to_ascii_lowercase();
            let accepted = extension.ends_with(".png")
                || (action == "image.path" && extension.ends_with(".svg"));
            if value.len() > 120
                || value.starts_with(['.', ' '])
                || !accepted
                || !value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._- ".contains(&c))
            {
                return Err(io::Error::other(if action == "image.path" {
                    "Use a .png or .svg filename in the document folder"
                } else {
                    "Use a .png filename in the document folder"
                }));
            }
            return doc
                .path
                .with_file_name(value)
                .into_os_string()
                .into_string()
                .map_err(|_| io::Error::other("Invalid document path"));
        }
        if action == "library.poll" {
            return self.libraries.poll(&doc.path, value);
        }
        if matches!(
            action,
            "library.read" | "library.review" | "library.confirm"
        ) {
            let path = doc.path.with_file_name(value);
            if path.extension().is_none_or(|ext| ext != "pyr") || path == doc.path {
                return Err(io::Error::other("Choose another Designer .pyr file"));
            }
            let stamp = revision(&path);
            let source = read_source(&path)?
                .ok_or_else(|| io::Error::other("Designer file not found"))?
                .replace("\r\n", "\n");
            if !source.starts_with("# PythRust Designer ") {
                return Err(io::Error::other("Choose a saved Designer document"));
            }
            if action == "library.review" {
                self.libraries.review = Some((path, source.clone()));
            } else if action == "library.confirm" {
                self.libraries.checked = None;
                if self.libraries.review.take() != Some((path.clone(), source))
                    || revision(&path) != stamp
                {
                    return Err(io::Error::other(
                        "Library changed during review. Review the latest version before applying.",
                    ));
                }
                self.libraries
                    .observed
                    .insert(value.to_owned(), (stamp, "Watching"));
                return Ok(String::new());
            }
            return Ok(source);
        }
        if action == "exists" {
            return Ok(if doc.original.is_some() { "yes" } else { "no" }.into());
        }
        if action == "save" {
            doc.save(value)?;
            return Ok("Saved".into());
        }
        if !matches!(action, "check" | "run" | "build") {
            return Err(io::Error::other("Unknown command"));
        }
        if doc.path.extension().is_none_or(|ext| ext != "pyr") {
            return Err(io::Error::other("Compiler commands require a .pyr file"));
        }
        doc.current()?;
        if doc.original.is_none() {
            return Err(io::Error::other("Save before starting a command"));
        }
        let mut command = Command::new(std::env::current_exe()?);
        command
            .env_remove("MILL_BOARD_CLIENT_TOKEN")
            .arg(action)
            .arg(&doc.path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if action == "run" && !value.is_empty() {
            command.args(value.lines());
        }
        self.job = Some(Job::spawn(action, command)?);
        Ok(format!("{action} in progress..."))
    }
}

thread_local! { static SESSION: RefCell<Session> = RefCell::new(Session::default()); }

pub(super) fn request(action: &str, value: &str) -> io::Result<String> {
    if action.starts_with("feed.") {
        return super::feeds::request(action, value);
    }
    if action.starts_with("mux.") {
        return super::mux::request(action, value);
    }
    SESSION.with_borrow_mut(|session| session.action(action, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workbench_image_files_stay_beside_document() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::default();
        let path = dir.path().join("layout.pyr");
        session.action("open", path.to_str().unwrap()).unwrap();
        for name in [
            "../file.png",
            "x\\file.png",
            ".png",
            "bad.pyr",
            "x:stream.png",
        ] {
            assert!(session.action("png.path", name).is_err());
        }
        assert!(session.action("image.path", "../other.svg").is_err());
        assert!(session.action("png.path", "logo.svg").is_err());
        assert!(session.action("image.path", "logo.SVG").is_ok());
        let output = session.action("png.path", "Board 2.PNG").unwrap();
        assert_eq!(Path::new(&output), dir.path().join("Board 2.PNG"));
        assert!(!Path::new(&output).exists());
    }

    #[test]
    fn workbench_watches_library_revisions_and_rejects_stale_reviews() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layout.pyr");
        let source = dir.path().join("cards.pyr");
        let mut session = Session::default();
        fs::write(&path, "original").unwrap();
        session.action("open", path.to_str().unwrap()).unwrap();
        assert!(session.action("library.poll", "../outside.pyr").is_err());
        assert_eq!(
            session.action("library.poll", "cards.pyr").unwrap(),
            "Missing"
        );
        fs::write(&source, "# PythRust Designer 1\nfirst").unwrap();
        session.libraries.checked = None;
        assert_eq!(
            session.action("library.poll", "cards.pyr").unwrap(),
            "Changed"
        );
        assert_eq!(session.action("library.poll", "cards.pyr").unwrap(), "");
        session.action("library.review", "cards.pyr").unwrap();
        fs::write(&source, "# PythRust Designer 1\nother").unwrap();
        assert!(session.action("library.confirm", "cards.pyr").is_err());
        assert_eq!(
            session.action("library.poll", "cards.pyr").unwrap(),
            "Changed"
        );
        session.action("library.review", "cards.pyr").unwrap();
        session.action("library.confirm", "cards.pyr").unwrap();
        assert_eq!(
            session.action("library.poll", "cards.pyr").unwrap(),
            "Watching"
        );
        fs::write(&source, "# PythRust Designer 1\nlonger").unwrap();
        session.libraries.checked = None;
        assert_eq!(
            session.action("library.poll", "cards.pyr").unwrap(),
            "Changed"
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "original");
    }

    #[test]
    fn markdown_is_editable_but_never_executed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("draft.md");
        let mut session = Session::default();
        session.action("open", file.to_str().unwrap()).unwrap();
        session.action("save", "# Draft").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "# Draft");
        for action in ["check", "run", "build"] {
            assert!(session
                .action(action, "")
                .unwrap_err()
                .to_string()
                .contains(".pyr"));
        }
    }
    #[test]
    fn saves_preserve_newlines_and_reject_conflicting_writes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("example.pyr");
        fs::write(&file, "a\r\n").unwrap();
        let mut doc = Document::open(file.to_str().unwrap()).unwrap();
        doc.save("b\n").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "b\r\n");
        fs::write(&file, "external").unwrap();
        assert!(doc.save("c").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "external");
    }
    #[test]
    fn new_document_never_clobbers_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new.pyr");
        let mut doc = Document::open(file.to_str().unwrap()).unwrap();
        fs::write(&file, "another writer").unwrap();
        assert!(doc.save("draft").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "another writer");
    }
}

#[cfg(test)]
mod resilience {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn invalid_sources_and_oversized_saves_preserve_document() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("good.pyr");
        let bad = dir.path().join("bad.pyr");
        fs::write(&file, "saved").unwrap();
        let mut session = Session::default();
        session.action("open", file.to_str().unwrap()).unwrap();
        for bytes in [vec![0xff], vec![b'x'; MAX_FILE + 1]] {
            fs::write(&bad, bytes).unwrap();
            assert!(session.action("open", bad.to_str().unwrap()).is_err());
            assert_eq!(session.file.as_ref().unwrap().path, file);
        }
        assert!(session
            .action("save", &"é".repeat(MAX_FILE / 2 + 1))
            .is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "saved");
        session
            .action("open", dir.path().join("new.pyr").to_str().unwrap())
            .unwrap();
        for action in ["check", "run", "build"] {
            assert!(session.action(action, "").is_err());
            assert!(session.job.is_none());
        }
    }

    #[test]
    fn failed_replace_keeps_original_and_cleans_up_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.pyr");
        fs::write(&path, "saved").unwrap();
        let mut doc = Document::open(path.to_str().unwrap()).unwrap();
        let original = fs::metadata(&path).unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();
        let result = doc.save("changed");
        fs::set_permissions(&path, original).unwrap();
        assert!(result.is_err());
        {
            let locked = fs::File::open(&path).unwrap();
            locked.lock().unwrap();
            assert!(doc.save("locked").is_err());
            // Closing alone can leave it held: a child another test is
            // spawning shares this `flock` until its `exec`.
            locked.unlock().unwrap();
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _lock = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&path)
                .unwrap();
            assert!(doc.save("locked").is_err());
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "saved");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        doc.save("retry").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "retry");
    }

    #[test]
    fn output_is_drained_after_limit() {
        let bytes = vec![b'a'; MAX_LOG * 32];
        let log = capture(io::Cursor::new(bytes)).join().unwrap();
        assert_eq!(log, "a".repeat(MAX_LOG) + "\n[output truncated]");
    }

    fn helper(role: &str, path: &Path) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "interp::ui::studio::resilience::tree_helper",
            "--nocapture",
        ])
        .env("PYTHRUST_TEST_TREE_ROLE", role)
        .env("PYTHRUST_TEST_TREE_PATH", path);
        cmd
    }

    #[test]
    fn tree_helper() {
        let Ok(role) = std::env::var("PYTHRUST_TEST_TREE_ROLE") else {
            return;
        };
        let path = PathBuf::from(std::env::var_os("PYTHRUST_TEST_TREE_PATH").unwrap());
        if role == "parent" {
            helper("leaf", &path).status().unwrap();
        } else {
            let file = fs::File::create(&path).unwrap();
            file.lock().unwrap();
            fs::write(path.with_extension("ready"), "ready").unwrap();
            thread::sleep(Duration::from_secs(15));
        }
    }

    #[test]
    fn stop_and_drop_release_descendants_for_every_command() {
        for action in ["check", "run", "build", "drop"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("held");
            let mut command = helper("parent", &path);
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let job = Job::spawn(action, command).unwrap();
            let mut session = Session {
                job: Some(job),
                ..Session::default()
            };
            let deadline = Instant::now() + Duration::from_secs(6);
            while !path.with_extension("ready").exists() {
                assert!(Instant::now() < deadline, "{action} failed to start");
                thread::sleep(Duration::from_millis(20));
            }
            let probe = fs::File::open(&path).unwrap();
            assert!(probe.try_lock().is_err());
            if action != "drop" {
                assert_eq!(
                    session.action("stop", "").unwrap(),
                    format!("{action} stopped")
                );
                assert!(session.job.is_none());
            }
            drop(session);
            while probe.try_lock().is_err() {
                assert!(Instant::now() < deadline, "{action} left a descendant");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

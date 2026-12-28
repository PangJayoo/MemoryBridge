//! Warm local IPC for prompt hooks. Scans use a separate WAL connection.
use crate::{
    config::{Agent, Config, private_dir, private_file},
    recall::{Reply, Request},
    store::Store,
    text::token_count,
};
use anyhow::{Context, Result, ensure};
use interprocess::local_socket::{ListenerOptions, Name, Stream, prelude::*};
use notify::{EventKind, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const DEADLINE: Duration = Duration::from_millis(100);
const SYNC_DELAY: Duration = Duration::from_millis(125);
const MAX_FRAME: u64 = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Message {
    Ping,
    Stop,
    Recall { request: Request },
    DshCore { view: crate::core_view::View },
}

fn address(home: &Path) -> Result<Name<'static>> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::GenericFilePath;
        Ok(home
            .canonicalize()?
            .join("mb.sock")
            .to_fs_name::<GenericFilePath>()?)
    }
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        let name = crate::text::fingerprint(&home.canonicalize()?.to_string_lossy());
        Ok(format!("memorybridge-{name}").to_ns_name::<GenericNamespaced>()?)
    }
}
struct Channel {
    stream: Stream,
    end: Instant,
}
impl Channel {
    fn new(stream: Stream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            end: Instant::now() + DEADLINE,
        })
    }
    fn attempt<T>(&mut self, mut op: impl FnMut(&mut Stream) -> io::Result<T>) -> io::Result<T> {
        loop {
            if Instant::now() >= self.end {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match op(&mut self.stream) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_micros(300))
                }
                value => return value,
            }
        }
    }
}
impl Read for Channel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.attempt(|s| s.read(buf))
    }
}
impl Write for Channel {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.attempt(|s| s.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.attempt(|s| s.flush())
    }
}
fn read_line<T: serde::de::DeserializeOwned>(c: &mut Channel) -> Result<T> {
    let mut buf = Vec::new();
    BufReader::new(c.take(MAX_FRAME)).read_until(b'\n', &mut buf)?;
    ensure!(buf.last() == Some(&b'\n'), "invalid frame");
    Ok(serde_json::from_slice(&buf)?)
}
fn send(c: &mut Channel, v: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec(v)?;
    ensure!(bytes.len() < MAX_FRAME as usize, "oversize frame");
    bytes.push(b'\n');
    c.write_all(&bytes)?;
    c.flush()?;
    Ok(())
}

pub fn call(home: &Path, msg: &Message) -> Result<Reply> {
    let mut c = Channel::new(Stream::connect(address(home)?).context("service unavailable")?)?;
    send(&mut c, msg)?;
    read_line(&mut c)
}

// Watch the directories a host may create after startup. A missed creation or
// replacement must not leave the source stale until the full reconciliation.
fn watch_paths(home: &Path, cfg: &Config) -> std::collections::BTreeSet<PathBuf> {
    let mut dirs = std::collections::BTreeSet::from([home.to_path_buf()]);
    for library in cfg.projects.iter().filter_map(|p| p.library.as_ref()) {
        if let Some(path) = &library.dsh_catalog {
            dirs.insert(path.clone());
        }
        for s in &library.profiles {
            if let Some(parent) = s.path.parent() {
                dirs.insert(parent.to_path_buf());
            }
        }
    }
    for s in cfg.projects.iter().flat_map(|p| &p.sources) {
        if crate::native::legacy(s) {
            if let Some(dir) = s.path.parent() {
                dirs.insert(dir.to_path_buf());
            }
            continue;
        }
        dirs.insert(s.path.clone());
        match s.agent {
            Agent::Codex => {
                dirs.insert(s.path.join("extensions"));
                dirs.insert(s.path.join("extensions/ad_hoc"));
                dirs.insert(s.path.join("extensions/ad_hoc/notes"));
                if s.include_rollouts {
                    dirs.insert(s.path.join("rollout_summaries"));
                }
            }
            Agent::Openclaw => {
                dirs.insert(s.path.join("memory"));
            }
            _ => {}
        }
    }
    dirs
}

type Layout = Vec<(PathBuf, Option<(u64, u64)>)>;
fn layout(home: &Path, cfg: &Config) -> Layout {
    watch_paths(home, cfg)
        .into_iter()
        .map(|p| {
            let id = std::fs::symlink_metadata(&p)
                .ok()
                .filter(|m| m.is_dir())
                .map(|m| {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        (m.dev(), m.ino())
                    }
                    #[cfg(not(unix))]
                    {
                        (
                            m.created()
                                .ok()
                                .and_then(|v| v.duration_since(std::time::UNIX_EPOCH).ok())
                                .map_or(0, |d| d.as_nanos() as u64),
                            0,
                        )
                    }
                });
            (p, id)
        })
        .collect()
}

fn start_watcher(
    home: &Path,
    cfg: &Config,
    signal: mpsc::SyncSender<()>,
) -> Result<notify::RecommendedWatcher> {
    let root = home.to_owned();
    let mut watcher = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        let relevant = match ev {
            Err(_) => true,
            Ok(e) => {
                !matches!(e.kind, EventKind::Access(_))
                    && (e.need_rescan()
                        || e.paths.iter().any(|p| {
                            if p.starts_with(&root) {
                                return p == &root.join("config.json");
                            }
                            p.extension().is_some_and(|v| v == "md")
                                || p.file_name().is_some_and(|v| {
                                    v.to_string_lossy().starts_with("memory-core.db")
                                })
                                || p.file_name().is_some_and(|v| v == ".workspace")
                                || p.is_dir()
                        }))
            }
        };
        if relevant {
            let _ = signal.try_send(());
        }
    })?;
    for path in watch_paths(home, cfg) {
        if path.is_dir() && path.canonicalize().ok().as_ref() == Some(&path) {
            watcher.watch(&path, RecursiveMode::NonRecursive)?;
        }
    }
    Ok(watcher)
}

struct Monitor {
    tx: mpsc::SyncSender<()>,
    rx: mpsc::Receiver<()>,
    native: Option<notify::RecommendedWatcher>,
    layout: Layout,
    previous: Vec<Option<String>>,
    next_full: Instant,
}
fn stamps(cfg: &Config) -> Vec<Option<String>> {
    cfg.projects
        .iter()
        .flat_map(|p| p.sources.iter().map(|s| crate::native::stamp(p, s).ok()))
        .collect()
}
impl Monitor {
    fn new(home: &Path, cfg: &Config) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut monitor = Self {
            tx,
            rx,
            native: None,
            layout: vec![],
            previous: stamps(cfg),
            next_full: Instant::now(),
        };
        monitor.arm(home, cfg);
        monitor
    }
    fn arm(&mut self, home: &Path, cfg: &Config) {
        self.layout = layout(home, cfg);
        self.next_full = Instant::now() + Duration::from_secs(cfg.limits.reconcile_secs);
        self.native = if std::env::var_os("MEMORYBRIDGE_WATCH").is_some_and(|m| m == "poll") {
            None
        } else {
            start_watcher(home, cfg, self.tx.clone())
                .map_err(|err| {
                    eprintln!("memorybridge: metadata polling enabled: {err}");
                })
                .ok()
        };
    }
    fn run(mut self, home: PathBuf, mut cfg: Config, mut store: Store) {
        let mut retry = false;
        loop {
            let max_sleep = if retry || self.native.is_none() {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(1)
            };
            let wait = self
                .next_full
                .saturating_duration_since(Instant::now())
                .min(max_sleep);
            let event = self.rx.recv_timeout(wait).is_ok();
            if event {
                thread::sleep(SYNC_DELAY);
                let _ = self.rx.try_recv();
            }
            let full = Instant::now() >= self.next_full;
            let paths_changed = self.native.is_some() && layout(&home, &cfg) != self.layout;
            let idle = self.native.is_some() && !event && !full && !retry && !paths_changed;
            // A new subdirectory can receive its marker after its parent creation
            // event. Reconcile the catalog without parsing unchanged sources.
            if idle && !cfg.projects.iter().any(|p| p.library.is_some()) {
                continue;
            }
            let Ok(new) = Config::load(&home) else {
                if !retry {
                    eprintln!("memorybridge: invalid configuration, automatic recall suspended");
                }
                self.next_full = Instant::now() + Duration::from_secs(1);
                retry = true;
                continue;
            };
            let reconfigure = new.signature() != cfg.signature();
            if idle && !reconfigure {
                continue;
            }
            cfg = new;
            if reconfigure || full || paths_changed {
                self.arm(&home, &cfg);
            }
            if self.native.is_none() {
                let now = stamps(&cfg);
                if !retry
                    && !event
                    && !full
                    && !reconfigure
                    && !paths_changed
                    && now == self.previous
                {
                    continue;
                }
                self.previous = now;
                if !full {
                    thread::sleep(SYNC_DELAY);
                }
            }
            let start = Instant::now();
            match store.sync(&cfg) {
                Ok(s) => {
                    retry = false;
                    if s.changed + s.unavailable > 0 {
                        eprintln!(
                            "memorybridge: sync {} ms, changed={} unavailable={}",
                            start.elapsed().as_millis(),
                            s.changed,
                            s.unavailable
                        );
                    }
                }
                Err(e) => {
                    retry = true;
                    eprintln!("memorybridge: sync failed: {e}");
                }
            }
        }
    }
}
pub fn serve(home: &Path) -> Result<()> {
    private_dir(home)?;
    #[cfg(target_os = "macos")]
    let update_home = home.to_owned();
    let home = home.canonicalize()?;
    let lock = private_file(&home.join("server.lock"))?;
    lock.try_lock().context("service already running")?;
    let cfg = Config::load(&home)?;
    token_count("warm up 中文检索", cfg.limits.token_meter);
    crate::text::query_terms("technical support");
    crate::text::durations("five 300 seconds");
    crate::text::missing_subjects("无缺失");
    crate::text::requested_attribute("服务的版本是什么");
    crate::text::codex_content("release [Task 1]");
    crate::text::presentation_key("release \x60example\x60");
    crate::text::unsafe_text("local note");
    let mut worker = Store::open(&home)?;
    let mut store = Store::open(&home)?;
    store.db.busy_timeout(Duration::from_millis(35))?;
    let monitor = Monitor::new(&home, &cfg);
    let changed = monitor.tx.clone();
    let core = worker.core.clone();
    let start = worker.sync(&cfg)?;
    let options = ListenerOptions::new().name(address(&home)?);
    #[cfg(unix)]
    let options = {
        use std::os::unix::fs::FileTypeExt;
        let path = home.join("mb.sock");
        if let Ok(s) = path.symlink_metadata() {
            ensure!(s.file_type().is_socket(), "refusing to replace non-socket");
        }
        options.try_overwrite(true)
    };
    let listener = options.create_sync()?;
    let owner = home.clone();
    thread::Builder::new()
        .name("reconcile".into())
        .spawn(move || {
            monitor.run(owner, cfg, worker);
        })?;
    eprintln!("memorybridge: ready, {}", serde_json::to_string(&start)?);
    #[cfg(target_os = "macos")]
    crate::desktop::packaged::schedule(update_home);
    for conn in listener.incoming() {
        let mut conn = match conn.and_then(Channel::new) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("memorybridge: accept failed {e}");
                continue;
            }
        };
        let Ok(message) = read_line::<Message>(&mut conn) else {
            continue;
        };
        let reply = match message {
            Message::Ping => Reply::empty("ready"),
            Message::DshCore { view } => {
                match Config::load(&home).and_then(|cfg| core.offer(&cfg, view)) {
                    Ok(()) => {
                        let _ = changed.try_send(());
                        Reply::empty("core_observed")
                    }
                    Err(_) => Reply::empty("unavailable_or_denied"),
                }
            }
            Message::Stop => {
                let _ = send(&mut conn, &Reply::empty("stopping"));
                break;
            }
            Message::Recall { request } => {
                let deadline = conn.end - Duration::from_millis(5);
                match Config::load(&home)
                    .and_then(|cfg| store.recall_before(&cfg, &request, Some(deadline)))
                {
                    Ok(out) => out,
                    Err(e)
                        if Instant::now() >= deadline
                            || matches!(
                                e.downcast_ref::<rusqlite::Error>()
                                    .and_then(rusqlite::Error::sqlite_error_code),
                                Some(
                                    rusqlite::ErrorCode::DatabaseBusy
                                        | rusqlite::ErrorCode::DatabaseLocked
                                )
                            ) =>
                    {
                        Reply::empty("temporarily_busy")
                    }
                    Err(_) => Reply::empty("unavailable_or_denied"),
                }
            }
        };
        let _ = send(&mut conn, &reply);
    }
    Ok(())
}

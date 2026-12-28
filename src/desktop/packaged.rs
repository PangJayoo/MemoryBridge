//! Compatibility and scheduled update checks for the installed macOS app only.
use std::{
    env, fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

const FIRST_CHECK: Duration = Duration::from_secs(90);
const INTERVAL: Duration = Duration::from_secs(30 * 60);

struct Installation {
    user: PathBuf,
    runtime: PathBuf,
    state: PathBuf,
}

impl Installation {
    fn detect() -> Option<Self> {
        let exe = env::current_exe().ok()?.canonicalize().ok()?;
        Self::locate(&exe, PathBuf::from(env::var_os("HOME")?))
    }

    fn locate(exe: &Path, user: PathBuf) -> Option<Self> {
        if !user.is_absolute() || user.canonicalize().ok()? != user {
            return None;
        }
        let runtime = [user.join("Applications"), PathBuf::from("/Applications")]
            .into_iter()
            .map(|base| base.join("MemoryBridge.app/Contents/Resources/runtime"))
            .find(|dir| exe == dir.join("bin/memorybridge"))?;
        let state = user.join("Library/Application Support/MemoryBridge/state");
        if state.canonicalize().ok()? != state
            || !state.is_dir()
            || fs::metadata(&state).ok()?.permissions().mode() & 0o077 != 0
        {
            return None;
        }
        Some(Self {
            user,
            runtime,
            state,
        })
    }

    fn legacy(&self, link: &Path) -> bool {
        link.starts_with(&self.user)
            && link
                .parent()
                .is_some_and(|p| p.canonicalize().is_ok_and(|x| x == p))
            && fs::read_link(link).is_ok_and(|p| p == self.state)
    }

    fn command(&self, action: &str) -> Option<Command> {
        let script = self.runtime.join("scripts/update.py");
        let info = script.symlink_metadata().ok()?;
        if !info.is_file()
            || info.permissions().mode() & 0o022 != 0
            || script.canonicalize().ok()? != script
        {
            return None;
        }
        let support = self.state.parent()?;
        let mut cmd = Command::new("/usr/bin/python3");
        cmd.arg("-IB")
            .arg(script)
            .arg("--support")
            .arg(support)
            .arg(action)
            .env_clear()
            .env("HOME", &self.user)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LANG", "en_US.UTF-8")
            .current_dir(support)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        Some(cmd)
    }
}

/// Existing desktop commands may point to a single direct link to the migrated state.
/// Other paths keep the ordinary state-directory validation.
pub fn legacy_home(path: PathBuf) -> PathBuf {
    if path.is_symlink()
        && let Some(app) = Installation::detect()
        && app.legacy(&path)
    {
        return app.state;
    }
    path
}

/// Keep hooks off the shared state during a switch. If the updating process
/// died together with the service, the next hook can still run local recovery.
pub(super) fn recovering(home: &Path) -> bool {
    let Some(support) = home.parent() else {
        return false;
    };
    let updates = support.join("updates");
    if !updates.join("transaction.json").is_file() {
        return false;
    }
    let Some(app) = Installation::detect().filter(|app| app.state == home) else {
        return false;
    };
    if updates.canonicalize().is_ok_and(|p| p == updates)
        && let Ok(lock) = fs::File::open(updates.join("update.lock"))
        && lock.try_lock().is_ok()
        && let Some(mut cmd) = app.command("status")
    {
        // The child takes the same lock and rechecks the journal. Never wait
        // on the agent's prompt path or pass the current request to Python.
        drop(lock);
        let _ = cmd.spawn();
    }
    true
}

pub(crate) fn schedule(home: PathBuf) {
    let Some(app) = Installation::detect() else {
        return;
    };
    if app.state != home {
        return;
    }
    // Waiting for the child on its own thread reaps it and prevents overlapping ticks.
    let result = thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            thread::sleep(FIRST_CHECK);
            loop {
                if let Some(current) = Installation::detect()
                    && current.state == home
                    && super::binding(&home).is_ok()
                    && let Some(mut cmd) = current.command("tick")
                    && !cmd.status().is_ok_and(|status| status.success())
                {
                    eprintln!("memorybridge: update check unavailable");
                }
                thread::sleep(INTERVAL);
            }
        });
    if result.is_err() {
        eprintln!("memorybridge: update scheduling unavailable");
    }
}

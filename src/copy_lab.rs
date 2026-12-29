//! Direct local transfer for private, quiescent Linux fixtures only.
use crate::{Profile, Selection};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

#[derive(Debug)]
enum Failure {
    Invalid,
    Sqlite(sqlite::Issue),
    Io(io::Error),
    Rsync(ExitStatus),
    Cancelled(Option<ExitStatus>),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug)]
struct Copied {
    revision: u64,
    source: (u64, u64),
    destination: (u64, u64),
    status: ExitStatus,
}

fn root(path: &Path) -> Result<(u64, u64), Failure> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || path.canonicalize()?.as_os_str() != path.as_os_str() {
        return Err(Failure::Invalid);
    }
    Ok((meta.dev(), meta.ino()))
}

// Selectors are literal. Reject rsync pattern syntax instead of widening a rule.
fn literal(path: &Path) -> Result<&str, Failure> {
    let s = path.to_str().ok_or(Failure::Invalid)?;
    if !s.starts_with('/')
        || s.contains(['*', '?', '[', '\\'])
        || s.chars().any(char::is_control)
        || (s != "/" && s[1..].split('/').any(|p| matches!(p, "" | "." | "..")))
    {
        return Err(Failure::Invalid);
    }
    Ok(s)
}

// Inspect only a selector and its parents. Symlinks may be leaves, never ancestors.
fn inspect(source: &Path, path: &Path) -> Result<Option<fs::FileType>, Failure> {
    let mut current = source.to_owned();
    let mut kind = source.symlink_metadata()?.file_type();
    for part in path.strip_prefix("/").map_err(|_| Failure::Invalid)? {
        if !kind.is_dir() {
            return Err(Failure::Invalid);
        }
        current.push(part);
        kind = match current.symlink_metadata() {
            Ok(m) => m.file_type(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
    }
    if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
        return Err(Failure::Invalid);
    }
    Ok(Some(kind))
}

struct Plan {
    filters: Vec<String>,
    databases: Vec<(String, PathBuf)>,
    required: Vec<(PathBuf, fs::FileType)>,
}

fn filters(
    source: &Path,
    profile: &Profile,
    homes: &[&Path],
    databases: &[String],
) -> Result<Plan, Failure> {
    let mut required = Vec::new();
    let rules = profile.effective().map_err(|_| Failure::Invalid)?;
    let mut selected_db = Vec::new();
    let mut reserved = BTreeSet::new();
    for id in databases {
        let rule = rules.get(id).ok_or(Failure::Invalid)?;
        if !rule.required || rule.selection != Selection::Include {
            return Err(Failure::Invalid);
        }
        let name = literal(&rule.path)?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            if !reserved.insert(format!("{name}{suffix}")) {
                return Err(Failure::Invalid);
            }
        }
        selected_db.push((id.clone(), rule.path.clone()));
    }
    let mut by_path = BTreeMap::new();
    let mut parents = BTreeSet::new();
    for home in homes {
        if literal(home)? == "/" {
            return Err(Failure::Invalid);
        }
        by_path.insert(home.to_path_buf(), Selection::Exclude);
    }
    let mut selected = false;
    for (id, rule) in &rules {
        let path = &rule.path;
        literal(path)?;
        if rule.selection == Selection::Include {
            for home in path
                .ancestors()
                .filter(|p| p.ends_with(".codex") || homes.contains(p))
            {
                let relative = path.strip_prefix(home).unwrap();
                let document = relative.components().count() == 1
                    && relative.extension().is_some_and(|e| e == "md");
                if !relative.starts_with("worktrees") && !document {
                    return Err(Failure::Invalid);
                }
                by_path.insert(home.to_owned(), Selection::Exclude);
            }
            let inspected = inspect(source, path);
            let kind = if databases.contains(id) {
                sqlite::inspect_input(id, inspected)?
            } else {
                let Some(kind) = inspected? else {
                    if rule.required {
                        return Err(Failure::Invalid);
                    }
                    continue;
                };
                if reserved.contains(literal(path)?) {
                    return Err(Failure::Invalid);
                }
                kind
            };
            if kind.is_dir()
                && path.extension().is_some_and(|e| e == "md")
                && path
                    .parent()
                    .is_some_and(|p| p.ends_with(".codex") || homes.contains(&p))
            {
                return Err(Failure::Invalid);
            }
            if rule.required {
                required.push((path.clone(), kind));
            }
            selected = true;
            for parent in path.ancestors().skip(1).filter(|p| *p != Path::new("/")) {
                parents.insert(format!("+ {}/", literal(parent)?));
            }
        }
        by_path.insert(path.clone(), rule.selection);
    }
    if !selected {
        return Err(Failure::Invalid);
    }
    // First match wins. Open only needed ancestor directories, then prune
    // implicit runtime homes before any recursive owner inclusion.
    let mut result: Vec<_> = reserved.into_iter().map(|p| format!("- {p}")).collect();
    result.extend(parents);
    result.push("- .codex".into());
    let all = by_path.remove(Path::new("/")) == Some(Selection::Include);
    // Path ordering places descendants after their parents, so reverse it.
    for (path, selection) in by_path.into_iter().rev() {
        let sign = if selection == Selection::Include {
            "+"
        } else {
            "-"
        };
        let name = literal(&path)?;
        result.push(format!("{sign} {name}"));
        result.push(format!("{sign} {name}/***"));
    }
    if !all {
        result.push("- *".into())
    }
    Ok(Plan {
        filters: result,
        databases: selected_db,
        required,
    })
}

fn run(command: &mut Command, cancel: &AtomicBool) -> Result<ExitStatus, Failure> {
    run_until(command, || cancel.load(Ordering::Acquire))
}

fn run_until(
    command: &mut Command,
    mut cancelled: impl FnMut() -> bool,
) -> Result<ExitStatus, Failure> {
    if cancelled() {
        return Err(Failure::Cancelled(None));
    }
    let mut child = command.process_group(0).spawn()?;
    loop {
        if cancelled() {
            // The unreaped child owns a dedicated process group including local rsync peers.
            let signal = Command::new("/usr/bin/kill")
                .args(["-INT", "--", &format!("-{}", child.id())])
                .status();
            let status = child.wait()?;
            if !signal?.success() {
                return Err(Failure::Rsync(status));
            }
            return Err(Failure::Cancelled(Some(status)));
        }
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(status)
            } else {
                Err(Failure::Rsync(status))
            };
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn copy(
    source: &Path,
    destination: &Path,
    profile: &Profile,
    homes: &[&Path],
    cancel: &AtomicBool,
) -> Result<Copied, Failure> {
    transfer(source, destination, profile, homes, &mut Direct(cancel))
}

trait Control {
    fn before_reopen(&self) -> fn(&Path) -> io::Result<()> {
        |_| Ok(())
    }
    fn databases(&self) -> &[String] {
        &[]
    }
    fn cancelled(&mut self) -> bool;
    fn stage(&mut self, _phase: crate::Phase, _target: Option<(u64, u64)>) -> Result<(), Failure> {
        Ok(())
    }
    fn configure(&self, _cmd: &mut Command) {}
    fn sync(&self, dir: &File) -> io::Result<()> {
        dir.sync_all()
    }
}
struct Direct<'a>(&'a AtomicBool);
impl Control for Direct<'_> {
    fn cancelled(&mut self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

fn transfer(
    source: &Path,
    destination: &Path,
    profile: &Profile,
    homes: &[&Path],
    control: &mut impl Control,
) -> Result<Copied, Failure> {
    let identity = root(source)?;
    let parent = destination.parent().ok_or(Failure::Invalid)?;
    let parent_identity = root(parent)?;
    if destination
        .file_name()
        .is_none_or(|name| parent.join(name).as_os_str() != destination.as_os_str())
    {
        return Err(Failure::Invalid);
    }
    if source.starts_with(destination)
        || destination.starts_with(source)
        || destination.try_exists()?
    {
        return Err(Failure::Invalid);
    }
    for ancestor in parent.ancestors() {
        let m = ancestor.metadata()?;
        if (m.dev(), m.ino()) == identity {
            return Err(Failure::Invalid);
        }
    }
    let rules = filters(source, profile, homes, control.databases())?;
    control.stage(crate::Phase::Preparing, None)?;
    if control.cancelled() {
        return Err(Failure::Cancelled(None));
    }
    fs::DirBuilder::new().mode(0o700).create(destination)?;
    let target = root(destination)?;
    control.stage(crate::Phase::Copying, Some(target))?;
    let dir = File::open(destination)?;
    let mut cmd = Command::new("rsync");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").ok_or(Failure::Invalid)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args(["-rltpHAXxS", "--whole-file", "--fsync"]);
    control.configure(&mut cmd);
    for rule in rules.filters {
        cmd.arg("--filter").arg(rule);
    }
    cmd.arg("--").arg(source.join("")).arg(destination.join(""));
    let status = run_until(&mut cmd, || control.cancelled())?;
    for (resource, path) in rules.databases {
        let rel = path.strip_prefix("/").map_err(|_| Failure::Invalid)?;
        let before_reopen = control.before_reopen();
        sqlite::capture(
            &resource,
            &source.join(rel),
            &destination.join(rel),
            || control.cancelled(),
            before_reopen,
        )?;
    }
    control.stage(crate::Phase::Closing, None)?;
    if root(source)? != identity || root(destination)? != target || root(parent)? != parent_identity
    {
        return Err(Failure::Invalid);
    }
    for (path, kind) in rules.required {
        if inspect(destination, &path)? != Some(kind) {
            return Err(Failure::Invalid);
        }
    }
    control.sync(&dir)?;
    control.sync(&File::open(parent)?)?;
    if control.cancelled() {
        return Err(Failure::Cancelled(Some(status)));
    }
    Ok(Copied {
        revision: profile.revision,
        source: identity,
        destination: target,
        status,
    })
}

mod git_restore;
mod media_close;
mod sqlite;
mod supervised;
pub(crate) use supervised::{Manifest, Outcome};
mod tests;
pub(crate) use tests::fixture;

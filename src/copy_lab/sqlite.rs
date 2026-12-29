//! Single-resource snapshot of a cooperating SQLite fixture on a local filesystem.
use super::*;
use rusqlite::{Connection, ErrorCode, OpenFlags, backup::StepResult};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::OpenOptionsExt;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum Stage {
    Snapshot,
    Destination,
    Backup,
    Reopen,
    Sync,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum Reason {
    Compatibility,
    Corrupt,
    Busy,
    Invalid,
    Io,
    Other,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Issue {
    pub(super) resource: String,
    pub(super) stage: Stage,
    pub(super) reason: Reason,
}

fn classify(e: &rusqlite::Error) -> Reason {
    use ErrorCode::*;
    if let rusqlite::Error::SqliteFailure(_, Some(msg)) = e {
        if [
            "unsafe use of ",
            "no such function:",
            "no such collation sequence:",
            "no such module:",
        ]
        .iter()
        .any(|s| msg.contains(s))
        {
            return Reason::Compatibility;
        }
        if msg.contains("malformed database schema") {
            return Reason::Invalid;
        }
    }
    match e.sqlite_error_code() {
        Some(DatabaseCorrupt) => Reason::Corrupt,
        Some(DatabaseBusy | DatabaseLocked) => Reason::Busy,
        Some(NotADatabase) => Reason::Invalid,
        Some(SystemIoFailure | DiskFull | CannotOpen | ReadOnly) => Reason::Io,
        _ => Reason::Other,
    }
}

fn open(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    if db.query_row("PRAGMA trusted_schema", [], |r| r.get::<_, i64>(0))? != 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(db)
}

fn schema(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
}

fn sidecars(path: &Path, source: bool) -> io::Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match fs::symlink_metadata(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(meta) if source && meta.is_file() && meta.nlink() == 1 => {}
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
    }
    Ok(())
}

pub(super) fn capture(
    resource: &str,
    src: &Path,
    dst: &Path,
    mut cancelled: impl FnMut() -> bool,
) -> Result<(), Failure> {
    use Stage::*;
    let fail = |stage, reason| {
        Failure::Sqlite(Issue {
            resource: resource.into(),
            stage,
            reason,
        })
    };
    let sql = |stage| move |e| fail(stage, classify(&e));
    let io = |stage| move |_| fail(stage, Reason::Io);
    if cancelled() {
        return Err(Failure::Cancelled(None));
    }
    for (path, stage) in [(src, Snapshot), (dst, Destination)] {
        root(path.parent().ok_or(Failure::Invalid)?).map_err(|_| fail(stage, Reason::Invalid))?;
    }
    let meta = src.symlink_metadata().map_err(io(Snapshot))?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() == 0 {
        return Err(fail(Snapshot, Reason::Invalid));
    }
    sidecars(src, true).map_err(io(Snapshot))?;
    let from = open(src, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql(Snapshot))?;
    // The first schema read pins the WAL snapshot across all backup steps.
    from.execute_batch("BEGIN").map_err(sql(Snapshot))?;
    let count = schema(&from).map_err(sql(Snapshot))?;
    sidecars(dst, false).map_err(io(Destination))?;
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)
        .map_err(io(Destination))?;
    let mut to = open(dst, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(sql(Destination))?;
    {
        let backup = rusqlite::backup::Backup::new(&from, &mut to).map_err(sql(Backup))?;
        loop {
            if cancelled() {
                return Err(Failure::Cancelled(None));
            }
            match backup.step(64).map_err(sql(Backup))? {
                StepResult::Done => break,
                StepResult::More => continue,
                StepResult::Busy | StepResult::Locked => return Err(fail(Backup, Reason::Busy)),
                _ => return Err(fail(Backup, Reason::Other)),
            }
        }
    }
    from.close().map_err(|(_, e)| sql(Snapshot)(e))?;
    to.close().map_err(|(_, e)| sql(Destination)(e))?;
    // Only this newly closed standalone output can be immutable. Never bypass source WAL.
    sidecars(dst, false).map_err(io(Reopen))?;
    let path = dst.to_str().ok_or_else(|| fail(Reopen, Reason::Invalid))?;
    let uri = format!(
        "file:{}?immutable=1",
        path.replace('%', "%25")
            .replace('?', "%3F")
            .replace('#', "%23")
    );
    let check = open(
        Path::new(&uri),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(sql(Reopen))?;
    if schema(&check).map_err(sql(Reopen))? != count {
        return Err(fail(Reopen, Reason::Invalid));
    }
    check.close().map_err(|(_, e)| sql(Reopen)(e))?;
    file.sync_all().map_err(io(Sync))?;
    File::open(dst.parent().ok_or(Failure::Invalid)?)
        .and_then(|dir| dir.sync_all())
        .map_err(io(Sync))?;
    Ok(())
}

#[test]
fn json_check_diagnostic_and_pinned_wal() {
    super::tests::fixture(|dir, dst| {
        let src = dir.join("db");
        let writer = Connection::open(&src).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        CREATE TABLE t(x TEXT CHECK(json_valid(x)),payload BLOB);
        INSERT INTO t VALUES ('{}',zeroblob(1048576));",
            )
            .unwrap();
        assert!(dir.join("db-wal").metadata().unwrap().len() > 0);
        let writable = open(&src, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let integrity =
            |db: &Connection| db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0));
        let result = integrity(&writable);
        println!("SQLite {} writable check {:?}", rusqlite::version(), result);
        if rusqlite::version_number() == 3_040_001 || result.is_err() {
            let e = result.unwrap_err();
            assert_eq!(e.sqlite_error_code(), Some(ErrorCode::DatabaseCorrupt));
            assert_eq!(classify(&e), Reason::Compatibility);
        }
        let ro = open(&src, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(integrity(&ro).unwrap(), "ok");
        let mut calls = 0;
        capture("r1", &src, dst, || {
            calls += 1;
            if calls == 3 {
                writer
                    .execute_batch("INSERT INTO t VALUES ('[]',NULL)")
                    .unwrap();
            }
            false
        })
        .unwrap();
        assert!(calls >= 3);
        sidecars(dst, false).unwrap();
        let copy = open(dst, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(integrity(&copy).unwrap(), "ok");
        let rows = |db: &Connection| {
            db.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(rows(&copy), 1);
        assert_eq!(rows(&writer), 2);
    });
}

#[test]
fn cancellation_busy_and_occupied_output_are_incomplete() {
    super::tests::fixture(|dir, dst| {
        let src = dir.join("db");
        let db = Connection::open(&src).unwrap();
        db.execute_batch(
            "CREATE TABLE t(x); INSERT INTO t VALUES(zeroblob(1048576));BEGIN EXCLUSIVE",
        )
        .unwrap();
        assert!(matches!(
            capture("r", &src, dst, || false),
            Err(Failure::Sqlite(Issue {
                stage: Stage::Snapshot,
                reason: Reason::Busy,
                ..
            }))
        ));
        assert!(!dst.exists());
        db.execute_batch("ROLLBACK").unwrap();
        let mut calls = 0;
        assert!(matches!(
            capture("r", &src, dst, || {
                calls += 1;
                calls == 3
            }),
            Err(Failure::Cancelled(_))
        ));
        assert!(dst.exists());
        assert!(matches!(
            capture("r", &src, dst, || false),
            Err(Failure::Sqlite(Issue {
                stage: Stage::Destination,
                ..
            }))
        ));
    });
}

#[test]
fn legacy_code_alone_is_not_corruption_evidence() {
    let error =
        |msg: &str| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(11), Some(msg.into()));
    assert_eq!(
        classify(&error(
            "malformed database schema (t) - unsafe use of json_valid()"
        )),
        Reason::Compatibility
    );
    assert_eq!(
        classify(&error("malformed database schema (t)")),
        Reason::Invalid
    );
    assert_eq!(
        classify(&error("database disk image is malformed")),
        Reason::Corrupt
    );
}

#[test]
fn linked_sidecar_and_unselected_resources_fail_closed() {
    use super::tests::profile;
    use std::os::unix::fs::symlink;
    super::tests::fixture(|dir, dst| {
        let src = dir.join("db");
        Connection::open(&src)
            .unwrap()
            .execute_batch("CREATE TABLE t(x)")
            .unwrap();
        let p = profile(&[("/", Selection::Include), ("/db", Selection::Exclude)]);
        assert!(filters(dir, &p, &[], &["/db".into()]).is_err());
        symlink("unrelated", dir.join("db-wal")).unwrap();
        assert!(matches!(
            capture("r", &src, dst, || false),
            Err(Failure::Sqlite(Issue {
                stage: Stage::Snapshot,
                ..
            }))
        ));
        assert!(!dst.exists());
        assert!(!dir.join("unrelated").exists());
    });
}

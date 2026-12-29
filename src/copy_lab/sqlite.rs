//! Single-resource snapshot of a cooperating SQLite fixture on a local filesystem.
use super::*;
use rusqlite::{Connection, ErrorCode, OpenFlags, backup::StepResult};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::OpenOptionsExt;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum Stage {
    Inspect,
    Snapshot,
    Destination,
    Backup,
    Reopen,
    Close,
    Sync,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum Reason {
    Compatibility,
    StructuralSignal,
    Timeout,
    Busy,
    Invalid,
    Io,
    Other,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Issue {
    pub(super) resource: String,
    pub(super) version: String,
    pub(super) primary: Option<i32>,
    pub(super) extended: Option<i32>,
    pub(super) stage: Stage,
    pub(super) reason: Reason,
}

fn failure(resource: &str, stage: Stage, reason: Reason) -> Failure {
    Failure::Sqlite(Issue {
        resource: resource.into(),
        version: rusqlite::version().into(),
        primary: None,
        extended: None,
        stage,
        reason,
    })
}

pub(super) fn inspect_input(
    id: &str,
    kind: Result<Option<fs::FileType>, Failure>,
) -> Result<fs::FileType, Failure> {
    match kind {
        Ok(Some(file)) if file.is_file() => Ok(file),
        Err(Failure::Io(_)) => Err(failure(id, Stage::Inspect, Reason::Io)),
        _ => Err(failure(id, Stage::Inspect, Reason::Invalid)),
    }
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
        if e.sqlite_error_code() == Some(DatabaseCorrupt)
            && msg == "database disk image is malformed"
        {
            return Reason::StructuralSignal;
        }
        if msg.contains("malformed database schema") {
            return Reason::Invalid;
        }
    }
    match e.sqlite_error_code() {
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

#[derive(PartialEq)]
struct SnapshotInfo {
    objects: i64,
    pages: u64,
    page_size: u64,
    user_version: i64,
}

fn snapshot_info(db: &Connection) -> rusqlite::Result<SnapshotInfo> {
    Ok(SnapshotInfo {
        objects: db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?,
        pages: db.query_row("PRAGMA page_count", [], |r| r.get(0))?,
        page_size: db.query_row("PRAGMA page_size", [], |r| r.get(0))?,
        user_version: db.query_row("PRAGMA user_version", [], |r| r.get(0))?,
    })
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
    before_reopen: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), Failure> {
    use Stage::*;
    let started = std::time::Instant::now();
    let fail = |stage, reason| failure(resource, stage, reason);
    let sql = |stage| {
        move |e: rusqlite::Error| {
            let mut outcome = fail(stage, classify(&e));
            if let (Failure::Sqlite(issue), Some(code)) = (&mut outcome, e.sqlite_error()) {
                issue.primary = Some(code.extended_code & 255);
                issue.extended = Some(code.extended_code);
            }
            outcome
        }
    };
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
    let expected = snapshot_info(&from).map_err(sql(Snapshot))?;
    // A WAL snapshot may contain more pages than the on-disk main file.
    let bytes = expected
        .pages
        .checked_mul(expected.page_size)
        .filter(|n| *n > 0)
        .ok_or_else(|| fail(Snapshot, Reason::Invalid))?;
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
            if started.elapsed() >= Duration::from_secs(60) {
                return Err(fail(Backup, Reason::Timeout));
            }
            match backup.step(64).map_err(sql(Backup))? {
                StepResult::Done => break,
                StepResult::More => continue,
                StepResult::Busy | StepResult::Locked => return Err(fail(Backup, Reason::Busy)),
                _ => return Err(fail(Backup, Reason::Other)),
            }
        }
    }
    from.close().map_err(|(_, e)| sql(Close)(e))?;
    to.close().map_err(|(_, e)| sql(Close)(e))?;
    before_reopen(dst).map_err(io(Reopen))?;
    // Only this newly closed standalone output can be immutable. Never bypass source WAL.
    let output = dst.symlink_metadata().map_err(io(Reopen))?;
    let created = file.metadata().map_err(io(Reopen))?;
    if !output.is_file()
        || output.len() != bytes
        || (output.dev(), output.ino()) != (created.dev(), created.ino())
    {
        return Err(fail(Reopen, Reason::Invalid));
    }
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
    if snapshot_info(&check).map_err(sql(Reopen))? != expected {
        return Err(fail(Reopen, Reason::Invalid));
    }
    check.close().map_err(|(_, e)| sql(Close)(e))?;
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
        capture(
            "r1",
            &src,
            dst,
            || {
                calls += 1;
                if calls == 3 {
                    writer
                        .execute_batch("INSERT INTO t VALUES ('[]',NULL)")
                        .unwrap();
                }
                false
            },
            |_| Ok(()),
        )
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
            capture("r", &src, dst, || false, |_| Ok(())),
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
            capture(
                "r",
                &src,
                dst,
                || {
                    calls += 1;
                    calls == 3
                },
                |_| Ok(())
            ),
            Err(Failure::Cancelled(_))
        ));
        assert!(dst.exists());
        assert!(matches!(
            capture("r", &src, dst, || false, |_| Ok(())),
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
        Reason::StructuralSignal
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
            capture("r", &src, dst, || false, |_| Ok(())),
            Err(Failure::Sqlite(Issue {
                stage: Stage::Snapshot,
                ..
            }))
        ));
        assert!(!dst.exists());
        assert!(!dir.join("unrelated").exists());
    });
}

#[test]
fn untrusted_view_never_invokes_fixture_function() {
    super::tests::fixture(|dir, _| {
        let path = dir.join("view");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE VIEW v AS SELECT fixture_only()")
            .unwrap();
        let db = open(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let called = std::sync::Arc::new(AtomicBool::new(false));
        let marker = called.clone();
        db.create_scalar_function(
            "fixture_only",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            move |_| {
                marker.store(true, Ordering::Release);
                Ok(1)
            },
        )
        .unwrap();
        let error = db
            .query_row("SELECT * FROM v", [], |r| r.get::<_, i64>(0))
            .unwrap_err();
        assert_eq!(classify(&error), Reason::Compatibility);
        assert!(!called.load(Ordering::Acquire));
    });
}

#[test]
fn r09_step_failure() {
    super::tests::fixture(|dir, dst| {
        let src = dir.join("db");
        Connection::open(&src)
            .unwrap()
            .execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(zeroblob(1048576))")
            .unwrap();
        let mut n = 0;
        let result = capture(
            "r",
            &src,
            dst,
            || {
                n += 1;
                if n == 2 {
                    fs::create_dir(dst.with_file_name("new-journal")).unwrap();
                }
                false
            },
            |_| panic!("unexpected reopen"),
        );
        eprintln!("step {result:?}");
        assert!(matches!(
            result,
            Err(Failure::Sqlite(Issue {
                stage: Stage::Backup,
                primary: Some(_),
                ..
            }))
        ));
    });
}

#[test]
fn r09_truncated_empty_schema() {
    super::tests::fixture(|dir, dst| {
        let src = dir.join("db");
        Connection::open(&src)
            .unwrap()
            .execute_batch("PRAGMA user_version=42")
            .unwrap();
        assert!(src.metadata().unwrap().len() >= 512);
        let result = capture(
            "r",
            &src,
            dst,
            || false,
            |p| File::options().write(true).open(p)?.set_len(0),
        );
        eprintln!(
            "truncated {result:?}, size {}",
            dst.metadata().unwrap().len()
        );
        assert!(matches!(
            result,
            Err(Failure::Sqlite(Issue {
                stage: Stage::Reopen,
                ..
            }))
        ));
    });
}

#[test]
fn r09_intact_empty_schema() {
    super::tests::fixture(|dir, dst| {
        let src = dir.join("db");
        Connection::open(&src)
            .unwrap()
            .execute_batch("PRAGMA user_version=42")
            .unwrap();
        capture("r", &src, dst, || false, |_| Ok(())).unwrap();
        let check = open(dst, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            check
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
    });
}

#[test]
fn reject_partial_page_and_same_length_version_loss() {
    for truncate in [true, false] {
        super::tests::fixture(|dir, dst| {
            let src = dir.join("db");
            Connection::open(&src)
                .unwrap()
                .execute_batch("PRAGMA page_size=8192; PRAGMA user_version=42")
                .unwrap();
            let result = capture(
                "resource",
                &src,
                dst,
                || false,
                |p| {
                    let f = File::options().write(true).open(p)?;
                    if truncate {
                        f.set_len(f.metadata()?.len() - 1)
                    } else {
                        use std::os::unix::fs::FileExt;
                        f.write_all_at(&[0; 4], 60)
                    }
                },
            );
            assert!(matches!(
                result,
                Err(Failure::Sqlite(Issue {
                    stage: Stage::Reopen,
                    reason: Reason::Invalid,
                    ..
                }))
            ));
        });
    }
}

#[test]
fn json_extract_index_may_block_even_read_only_validation() {
    super::tests::fixture(|dir, dst| {
        let src = dir.join("archive.db");
        let maker = Connection::open(&src).unwrap();
        maker
            .execute_batch(
                r#"CREATE TABLE t(payload TEXT);
            CREATE INDEX by_key ON t(json_extract(payload,'$.k'));
            INSERT INTO t VALUES ('{"k":42}');"#,
            )
            .unwrap();
        maker.close().unwrap();
        let ro = open(&src, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let integrity = ro.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0));
        println!(
            "SQLite {} read-only expression index: {integrity:?}",
            rusqlite::version()
        );
        drop(ro);

        // Pin both known laboratory results while retaining capability-based
        // checks for other linked versions.
        if rusqlite::version_number() == 3_046_001 {
            assert!(matches!(&integrity, Ok(result) if result == "ok"));
        }
        let validated = integrity.is_ok();
        if let Err(error) = integrity {
            assert_eq!(classify(&error), Reason::Compatibility);
            if rusqlite::version_number() == 3_040_001 {
                assert_eq!(error.sqlite_error_code(), Some(ErrorCode::DatabaseCorrupt));
            }
            assert!(matches!(
                capture("expression-index", &src, dst, || false, |_| Ok(())),
                Err(Failure::Sqlite(Issue { resource, stage: Stage::Snapshot, reason: Reason::Compatibility, .. }))
                    if resource == "expression-index"
            ));
            assert!(!dst.exists());
        } else {
            assert_ne!(rusqlite::version_number(), 3_040_001);
            assert_eq!(integrity.unwrap(), "ok");
            capture("expression-index", &src, dst, || false, |_| Ok(())).unwrap();
            let copy = open(dst, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let result: String = copy
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(result, "ok");
            let value: i64 = copy
                .query_row(
                    "SELECT json_extract(payload,'$.k') FROM t INDEXED BY by_key",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(value, 42);
        }

        // The fixture itself owns the only writer. It closed before this check
        // and stays closed during the transfer. Absence of sidecars alone is
        // insufficient evidence for applying this route to operational data.
        sidecars(&src, false).unwrap();
        let output = dst.with_file_name("files");
        super::copy(
            dir,
            &output,
            &super::tests::profile(&[("/archive.db", Selection::Include)]),
            &[],
            &AtomicBool::new(false),
        )
        .unwrap();
        let archive = output.join("archive.db");
        assert_eq!(fs::read(&archive).unwrap(), fs::read(&src).unwrap());
        sidecars(&archive, false).unwrap();
        let restored = open(&archive, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let result = restored.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0));
        if validated {
            assert_eq!(result.unwrap(), "ok");
        } else {
            // Successful transport cannot turn an unavailable validation
            // into a positive semantic result under the same runtime.
            assert_eq!(classify(&result.unwrap_err()), Reason::Compatibility);
        }
    });
}

#[test]
fn active_wal_is_ineligible_for_archived_file_route() {
    super::tests::fixture(|dir, dst| {
        let src = dir.join("live.db");
        let writer = Connection::open(&src).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(v); INSERT INTO t VALUES (42);")
            .unwrap();
        assert!(sidecars(&src, false).is_err());
        capture("wal", &src, dst, || false, |_| Ok(())).unwrap();
        sidecars(dst, false).unwrap();
        let copy = open(dst, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let row: i64 = copy.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(row, 42);
        assert!(dir.join("live.db-wal").exists());
    });
}

#[test]
#[ignore = "manual timing of synthetic families"]
fn compare_archived_sqlite_copy_cost() {
    use super::tests::{fixture, profile};
    use std::time::Instant;

    fixture(|src, dst| {
        const FAMILIES: u32 = 32;
        let dbs = src.join("databases");
        let files = src.join("ordinary");
        fs::create_dir(&dbs).unwrap();
        fs::create_dir(&files).unwrap();
        for n in 0..FAMILIES {
            let path = dbs.join(format!("{n}.db"));
            let db = Connection::open(&path).unwrap();
            db.execute_batch("CREATE TABLE t(v); INSERT INTO t VALUES (randomblob(262144));")
                .unwrap();
            db.close().unwrap();
            fs::copy(&path, files.join(format!("{n}.bin"))).unwrap();
        }
        let bytes: u64 = fs::read_dir(&dbs)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        let cancel = AtomicBool::new(false);
        for method in ["ordinary rsync", "archive rsync", "SQLite backup API"] {
            let start = Instant::now();
            match method {
                "ordinary rsync" | "archive rsync" => {
                    let folder = if method == "ordinary rsync" {
                        "/ordinary"
                    } else {
                        "/databases"
                    };
                    if method == "archive rsync" {
                        for n in 0..FAMILIES {
                            sidecars(&dbs.join(format!("{n}.db")), false).unwrap();
                        }
                    }
                    let target = dst.with_file_name(if method == "ordinary rsync" {
                        "files"
                    } else {
                        "archive"
                    });
                    super::copy(
                        src,
                        &target,
                        &profile(&[(folder, Selection::Include)]),
                        &[],
                        &cancel,
                    )
                    .unwrap();
                }
                _ => {
                    fs::create_dir(dst).unwrap();
                    for n in 0..FAMILIES {
                        let file = format!("{n}.db");
                        capture(
                            &file,
                            &dbs.join(&file),
                            &dst.join(&file),
                            || false,
                            |_| Ok(()),
                        )
                        .unwrap();
                    }
                    File::open(dst.parent().unwrap())
                        .unwrap()
                        .sync_all()
                        .unwrap();
                }
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            println!(
                "SQLite {} | {method} | {FAMILIES} families | {bytes} bytes | {ms:.2} ms | {:.2} ms/family",
                rusqlite::version(),
                ms / f64::from(FAMILIES)
            );
        }
    });
}

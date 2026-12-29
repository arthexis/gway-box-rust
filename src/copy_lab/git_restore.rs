//! Restore acceptance for a known, quiescent synthetic layout. Never run Git on owner input.
use super::tests::{fixture, profile};
use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Output;

const TREE: &str = ".codex/worktrees/topic";
const DOC: &str = ".codex/NOTES.md";

fn invoke(cwd: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CEILING_DIRECTORIES", cwd.parent().unwrap())
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> Vec<u8> {
    let out = invoke(cwd, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn evidence(wt: &Path) -> [Vec<u8>; 6] {
    [
        &["rev-parse", "HEAD"][..],
        &["worktree", "list", "--porcelain"],
        &["ls-files", "--stage", "-z"],
        &["diff", "--cached", "--binary"],
        &["diff", "--binary"],
        &["ls-files", "--others", "--exclude-standard", "-z"],
    ]
    .map(|args| {
        let bytes = git(wt, args);
        assert!(!bytes.is_empty(), "{args:?}");
        bytes
    })
}

#[test]
fn linked_worktree_needs_both_common_metadata_and_alternate_objects() {
    fixture(|src, dst| {
        let pool = src.join("pool");
        let repo = src.join("project");
        let wt = src.join(TREE);
        git(src, &["init", "-b", "main", "pool"]);
        fs::write(pool.join("tracked"), b"base\n").unwrap();
        git(&pool, &["add", "tracked"]);
        git(&pool, &["commit", "-m", "base"]);
        let base = String::from_utf8(git(&pool, &["rev-parse", "HEAD"])).unwrap();
        git(src, &["clone", "--shared", "pool", "project"]);
        git(
            &repo,
            &["worktree", "add", "-b", "topic", wt.to_str().unwrap()],
        );
        assert!(wt.join(".git").is_file());
        assert!(repo.join(".git/objects/info/alternates").is_file());
        fs::write(wt.join("local"), b"local only\n").unwrap();
        symlink("tracked", wt.join("link")).unwrap();
        git(&wt, &["add", "local", "link"]);
        git(&wt, &["commit", "-m", "local only"]);
        assert_ne!(git(&wt, &["rev-parse", "HEAD"]), base.as_bytes());
        fs::write(wt.join("tracked"), b"index\n").unwrap();
        git(&wt, &["add", "tracked"]);
        fs::write(wt.join("tracked"), b"working tree\n").unwrap();
        fs::set_permissions(wt.join("tracked"), fs::Permissions::from_mode(0o751)).unwrap();
        fs::write(wt.join("scratch"), b"\x00unsaved\xff").unwrap();
        fs::write(src.join(DOC), b"owner notes").unwrap();
        fs::write(src.join(".codex/auth.json"), b"synthetic").unwrap();
        fs::write(src.join(".codex/history.sqlite"), b"synthetic").unwrap();
        let expected = evidence(&wt);
        git(&wt, &["fsck", "--full", "--strict", "--no-dangling"]);

        // One ordinary profile-directed transfer per candidate. Do not infer
        // new include rules from Git files inside a selected worktree.
        let missing_common = dst.with_file_name("without-common");
        let missing_pool = dst.with_file_name("without-objects");
        let missing_index = dst.with_file_name("without-index");
        let index = git(&wt, &["rev-parse", "--git-path", "index"]);
        let index = Path::new(std::str::from_utf8(&index).unwrap().trim_end());
        let selector = Path::new("/").join(index.strip_prefix(src).unwrap());
        for candidate in [
            missing_common.as_path(),
            missing_pool.as_path(),
            missing_index.as_path(),
            dst,
        ] {
            let mut rules = vec![
                ("/.codex/worktrees/topic", Selection::Include),
                ("/.codex/NOTES.md", Selection::Include),
            ];
            if candidate != missing_common {
                rules.push(("/project/.git", Selection::Include));
            }
            if candidate != missing_pool {
                rules.push(("/pool/.git/objects", Selection::Include));
            }
            if candidate == missing_index {
                rules.push((selector.to_str().unwrap(), Selection::Exclude));
            }
            let receipt = copy(
                src,
                candidate,
                &profile(&rules),
                &[],
                &AtomicBool::new(false),
            )
            .unwrap();
            assert!(receipt.status.success());
            assert!(!candidate.join(".codex/auth.json").exists());
            assert!(!candidate.join(".codex/history.sqlite").exists());
        }

        // Drop only the synthetic fixture input. Reuse its absolute namespace
        // so Git's original bidirectional pointers need no rewriting.
        fs::remove_dir_all(src).unwrap();
        fs::rename(&missing_common, src).unwrap();
        assert!(!invoke(&wt, &["rev-parse", "HEAD"]).status.success());
        fs::rename(src, &missing_common).unwrap();
        fs::rename(&missing_pool, src).unwrap();
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), expected[0]);
        assert!(
            !invoke(&wt, &["cat-file", "-e", base.trim()])
                .status
                .success()
        );
        assert!(
            !invoke(&wt, &["fsck", "--full", "--strict"])
                .status
                .success()
        );
        fs::rename(src, &missing_pool).unwrap();
        // History can be complete even when the staged version has been lost.
        fs::rename(&missing_index, src).unwrap();
        assert!(!index.try_exists().unwrap());
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), expected[0]);
        git(&wt, &["fsck", "--full", "--strict", "--no-dangling"]);
        assert_eq!(fs::read(wt.join("tracked")).unwrap(), b"working tree\n");
        assert!(!invoke(&wt, &["show", ":tracked"]).status.success());
        assert_ne!(git(&wt, &["ls-files", "--stage", "-z"]), expected[2]);
        fs::rename(src, &missing_index).unwrap();
        fs::rename(dst, src).unwrap();

        git(&wt, &["cat-file", "-e", base.trim()]);
        git(&wt, &["fsck", "--full", "--strict", "--no-dangling"]);
        assert_eq!(evidence(&wt), expected);
        assert_eq!(git(&wt, &["show", ":tracked"]), b"index\n");
        assert_eq!(fs::read(wt.join("local")).unwrap(), b"local only\n");
        assert_eq!(fs::read(wt.join("tracked")).unwrap(), b"working tree\n");
        assert_eq!(fs::read(wt.join("scratch")).unwrap(), b"\x00unsaved\xff");
        assert_eq!(
            fs::read_link(wt.join("link")).unwrap(),
            Path::new("tracked")
        );
        assert_eq!(wt.join("tracked").metadata().unwrap().mode() & 0o777, 0o751);
        assert_eq!(fs::read(src.join(DOC)).unwrap(), b"owner notes");
    });
}

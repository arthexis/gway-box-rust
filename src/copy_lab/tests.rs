use super::*;
use crate::{DeviceId, Override, Rule, Template};
use Selection::{Exclude, Include};
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    sync::atomic::AtomicUsize,
};

pub(super) fn profile(selectors: &[(&str, Selection)]) -> Profile {
    let rules = selectors
        .iter()
        .map(|(name, selection)| {
            (
                name.to_string(),
                Rule {
                    path: name.into(),
                    selection: *selection,
                    required: *selection == Include,
                },
            )
        })
        .collect();
    Profile {
        base: Template {
            version: "1".into(),
            rules,
        },
        device: DeviceId::try_from("fixture".to_owned()).unwrap(),
        revision: 7,
        local: BTreeMap::new(),
        overrides: BTreeMap::new(),
    }
}

pub(crate) fn fixture(test: impl FnOnce(&Path, &Path)) {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "box-copy-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let src = dir.join("source");
    fs::create_dir(&src).unwrap();
    test(&src, &dir.join("new"));
    fs::remove_dir_all(dir).unwrap();
}

fn write(root: &Path, name: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, name).unwrap();
}

#[test]
fn one_pass_respects_nested_decisions_and_codex_boundaries() {
    fixture(|src, dst| {
        let yes = [
            "project/docs/a",
            "project/tmp/keep/file",
            "project/.codex/worktrees/w/code",
            "project/.codex/NOTES.md",
            "project/other-home/worktrees/edited",
            "extra",
        ];
        let no = [
            "elsewhere",
            "project/tmp/skip",
            "project/.codex/auth.json",
            "project/.codex/history.sqlite",
            "project/.codex/worktrees/w/.codex/cache/data",
            "project/other-home/token",
            "project/ignore/file",
        ];
        for name in yes.into_iter().chain(no) {
            write(src, name)
        }
        let mut p = profile(&[
            ("/project", Include),
            ("/project/tmp", Exclude),
            ("/project/tmp/keep", Include),
            ("/project/.codex/worktrees", Include),
            ("/project/.codex/NOTES.md", Include),
            ("/project/other-home/worktrees", Include),
            ("/project/ignore", Exclude),
        ]);
        p.base.rules.get_mut("/project/ignore").unwrap().selection = Include;
        p.overrides.insert(
            "/project/ignore".into(),
            Override {
                selection: Some(Exclude),
                path: None,
            },
        );
        p.local.insert(
            "local".into(),
            Rule {
                path: "/extra".into(),
                selection: Include,
                required: true,
            },
        );
        let receipt = copy(
            src,
            dst,
            &p,
            &[Path::new("/project/other-home")],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(receipt.revision, 7);
        assert_ne!(receipt.source, receipt.destination);
        assert!(receipt.status.success());
        for name in yes {
            assert_eq!(fs::read_to_string(dst.join(name)).unwrap(), name)
        }
        for name in no {
            assert!(!dst.join(name).exists(), "{name}")
        }
    })
}

#[test]
fn metadata_links_sparse_and_differences() {
    fixture(|src, dst| {
        write(src, "payload");
        write(src, "excluded/secret");
        let file = src.join("payload");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        fs::hard_link(&file, src.join("other")).unwrap();
        let xattr = |op: &str, path: &Path| {
            assert!(
                Command::new("python3")
                    .args(["-I", "-c", op])
                    .arg(path)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        xattr(
            "import os,sys; os.setxattr(sys.argv[1], 'user.fixture', b'preserved')",
            &file,
        );
        symlink("excluded/secret", src.join("link")).unwrap();
        symlink("/outside-the-fixture", src.join("absolute")).unwrap();
        File::create(src.join("holes"))
            .unwrap()
            .set_len(2 * 1024 * 1024)
            .unwrap();
        let p = profile(&[("/", Include), ("/excluded", Exclude)]);
        let cancel = AtomicBool::new(false);
        copy(src, dst, &p, &[], &cancel).unwrap();
        let meta = dst.join("payload").metadata().unwrap();
        assert_eq!(meta.mode() & 0o777, 0o640);
        xattr(
            "import os,sys; assert os.getxattr(sys.argv[1], 'user.fixture') == b'preserved'",
            &dst.join("payload"),
        );
        assert_eq!(meta.mtime(), file.metadata().unwrap().mtime());
        assert_eq!(meta.ino(), dst.join("other").metadata().unwrap().ino());
        assert_ne!(meta.ino(), file.metadata().unwrap().ino());
        for link in ["link", "absolute"] {
            assert_eq!(
                fs::read_link(dst.join(link)).unwrap(),
                fs::read_link(src.join(link)).unwrap()
            );
        }
        assert!(!dst.join("excluded").exists());
        let holes = dst.join("holes").metadata().unwrap();
        assert_eq!(holes.len(), 2 * 1024 * 1024);
        assert!(holes.blocks() * 512 < holes.len());
        fs::write(&file, b"changed").unwrap();
        assert!(copy(src, dst, &p, &[], &cancel).is_err());
        assert_eq!(fs::read(dst.join("payload")).unwrap(), b"payload");
        let next = dst.with_file_name("next");
        copy(src, &next, &p, &[], &cancel).unwrap();
        assert_eq!(fs::read(next.join("payload")).unwrap(), b"changed");
    })
}

#[test]
fn reject_overlap_unsafe_selectors_and_symlink_ancestors() {
    fixture(|src, dst| {
        write(src, ".codex/auth.json");
        symlink(src, src.join("alias")).unwrap();
        symlink(src, dst).unwrap();
        let p = profile(&[("/", Include)]);
        let cancel = AtomicBool::new(false);
        for target in [
            src.to_owned(),
            src.join("inside"),
            dst.to_owned(),
            dst.join("alias-child"),
        ] {
            assert!(copy(src, &target, &p, &[], &cancel).is_err());
        }
        let target = dst.with_file_name("invalid");
        for name in [
            "/alias/.codex/auth.json",
            "/alias/file",
            "/.codex/auth.json",
            "/missing",
            "/*",
            "/../bad",
        ] {
            assert!(copy(src, &target, &profile(&[(name, Include)]), &[], &cancel).is_err());
            assert!(!target.exists());
        }
        assert_eq!(
            fs::read_to_string(src.join(".codex/auth.json")).unwrap(),
            ".codex/auth.json"
        );
    })
}

#[test]
fn cancellation_and_rsync_failure_do_not_claim_success() {
    fixture(|src, dst| {
        let p = profile(&[("/", Include)]);
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            copy(src, dst, &p, &[], &cancel),
            Err(Failure::Cancelled(None))
        ));
        assert!(!dst.exists());
        cancel.store(false, Ordering::Release);
        let mut bad = Command::new("rsync");
        bad.arg("--invalid-box-fixture-option")
            .stderr(Stdio::null());
        assert!(matches!(run(&mut bad,&cancel),Err(Failure::Rsync(s)) if !s.success()));
        let mut missing = Command::new(src.join("missing"));
        assert!(
            matches!(run(&mut missing,&cancel),Err(Failure::Io(e)) if e.kind()==io::ErrorKind::NotFound)
        );
        let file = src.join("data");
        fs::write(&file, vec![1; 1024 * 1024]).unwrap();
        let mut slow = Command::new("rsync");
        slow.arg("--bwlimit=64")
            .arg(&file)
            .arg(dst)
            .stderr(Stdio::null());
        thread::scope(|scope| {
            let worker = scope.spawn(|| run(&mut slow, &cancel));
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while !worker.is_finished() && std::time::Instant::now() < until {
                if src.parent().unwrap().read_dir().unwrap().count() > 1 {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Release);
            assert!(
                matches!(worker.join().unwrap(),Err(Failure::Cancelled(Some(s))) if !s.success())
            );
        });
    })
}

#[test]
fn literal_names_stay_anchored_and_filter_metacharacters_fail_closed() {
    fixture(|src, dst| {
        let keep = "--filter=+ docs:2026/nota con espacios";
        let other = "else/--filter=+ docs:2026/nota con espacios";
        for name in [keep, other, "--filter=+ docs:2026/nota con espacios extra"] {
            write(src, name);
        }
        let cancel = AtomicBool::new(false);
        for name in ["/a*b", "/a?b", "/a[b", "/a\\b", "/a\nb"] {
            let p = profile(&[("/", Include), (name, Exclude)]);
            assert!(matches!(
                copy(src, dst, &p, &[], &cancel),
                Err(Failure::Invalid)
            ));
            assert!(!dst.exists());
        }
        let p = profile(&[(&format!("/{keep}"), Include)]);
        copy(src, dst, &p, &[], &cancel).unwrap();
        assert_eq!(fs::read_to_string(dst.join(keep)).unwrap(), keep);
        assert!(!dst.join(other).exists());
        assert!(
            !dst.join("--filter=+ docs:2026/nota con espacios extra")
                .exists()
        );
    });
}

#[test]
fn nested_declared_home_opens_only_selected_leaves_and_keeps_worktree_metadata() {
    fixture(|src, dst| {
        let keep = [
            ".codex/worktrees/w/.git",
            ".codex/worktrees/w/dirty",
            ".codex/worktrees/w/private/KEEP.md",
            ".codex/worktrees/w/private/worktrees/n/edited",
        ];
        let omit = [
            ".codex/history.sqlite",
            ".codex/worktrees/w/private/auth.json",
            ".codex/worktrees/w/private/other.md",
            ".codex/worktrees/w/private/worktrees/other/data",
            ".codex/worktrees/w/private/worktrees/n/.codex/log",
        ];
        for name in keep.into_iter().chain(omit) {
            write(src, name);
        }
        let homes = [Path::new("/.codex/worktrees/w/private")];
        let cancel = AtomicBool::new(false);
        let mut p = profile(&[
            ("/", Include),
            ("/.codex/worktrees/w", Include),
            ("/.codex/worktrees/w/private/KEEP.md", Include),
            ("/.codex/worktrees/w/private/worktrees/n", Include),
        ]);
        p.base
            .rules
            .get_mut("/.codex/worktrees/w/private/KEEP.md")
            .unwrap()
            .required = false;
        copy(src, dst, &p, &homes, &cancel).unwrap();
        for name in keep {
            assert_eq!(fs::read_to_string(dst.join(name)).unwrap(), name);
        }
        for name in omit {
            assert!(!dst.join(name).try_exists().unwrap(), "{name}");
        }
    });
}

#[test]
fn existing_source_aliases_at_the_destination_are_never_reused() {
    fixture(|src, dst| {
        write(src, "payload");
        let file = src.join("payload");
        let alias = dst.with_file_name("hard-link");
        fs::hard_link(&file, &alias).unwrap();
        let dangling = dst.with_file_name("dangling");
        symlink("absent", &dangling).unwrap();
        let p = profile(&[("/", Include)]);
        let cancel = AtomicBool::new(false);
        for occupied in [&alias, &dangling] {
            assert!(copy(src, occupied, &p, &[], &cancel).is_err());
        }
        assert_eq!(fs::read_link(dangling).unwrap(), Path::new("absent"));
        assert_eq!(
            file.metadata().unwrap().ino(),
            alias.metadata().unwrap().ino()
        );
        assert_eq!(fs::read(&file).unwrap(), b"payload");
        copy(src, dst, &p, &[], &cancel).unwrap();
        assert_ne!(
            dst.join("payload").metadata().unwrap().ino(),
            alias.metadata().unwrap().ino()
        );
    });
}

#[test]
#[ignore = "requires Linux POSIX ACL support in TMPDIR"]
fn named_acl_round_trip() {
    fixture(|src, dst| {
        write(src, "script");
        // Linux posix_acl_xattr_header and entries, little-endian. Only
        // the synthetic file receives an ACL. Keep group access distinct
        // from the effective mask so mode bits alone cannot pass.
        let probe = |path: &Path, operation: &str| {
            let out = Command::new("python3")
                .args([
                    "-I",
                    "-c",
                    r#"
import os, struct, sys
path, op = sys.argv[1:]
key = "system.posix_acl_access"
if op == "set":
    undefined = 0xffffffff
    entries = [(1,7,undefined), (2,4,os.getuid()), (4,0,undefined),
               (16,4,undefined), (32,0,undefined)]
    acl = struct.pack("<I",2) + b"".join(struct.pack("<HHI",*e) for e in entries)
    os.setxattr(path,key,acl)
sys.stdout.buffer.write(os.getxattr(path,key))
"#,
                ])
                .arg(path)
                .arg(operation)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        let expected = probe(&src.join("script"), "set");
        assert_eq!(expected.len(), 44);
        copy(
            src,
            dst,
            &profile(&[("/script", Include)]),
            &[],
            &AtomicBool::new(false),
        )
        .unwrap();
        let script = dst.join("script");
        assert_eq!(script.metadata().unwrap().mode() & 0o777, 0o740);
        assert_eq!(probe(&script, "get"), expected);
    });
}

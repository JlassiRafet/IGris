use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use igris_sandbox::paths::Root;

/// `<tmp>/root` with `inside/secret`, and `<tmp>/outside/secret` next to it.
fn setup() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir_all(t.path().join("root/inside")).unwrap();
    fs::create_dir_all(t.path().join("outside")).unwrap();
    fs::write(t.path().join("root/inside/secret"), "inside").unwrap();
    fs::write(t.path().join("outside/secret"), "OUTSIDE").unwrap();
    t
}

/// Runs `f` with the platform root and with the descriptor walk, so Linux covers both.
fn both(t: &tempfile::TempDir, f: impl Fn(&Root)) {
    let root = t.path().join("root");
    f(&Root::open(&root).unwrap());
    f(&Root::open_walk_only(&root).unwrap());
}

fn content(mut f: fs::File) -> String {
    let mut s = String::new();
    f.read_to_string(&mut s).unwrap();
    s
}

#[test]
fn reads_inside_by_relative_or_absolute_path() {
    let t = setup();
    let abs = t.path().join("root/inside/secret");
    both(&t, |r| {
        assert_eq!(
            content(r.read(Path::new("inside/secret")).unwrap()),
            "inside"
        );
        assert_eq!(
            content(r.read(Path::new("./inside/secret")).unwrap()),
            "inside"
        );
        assert_eq!(content(r.read(&abs).unwrap()), "inside");
    });
}

#[test]
fn refuses_parent_dir_and_absolute_paths_elsewhere() {
    let t = setup();
    let elsewhere = t.path().join("outside/secret");
    let sneaky = t.path().join("root/../outside/secret");
    both(&t, |r| {
        for p in [
            Path::new("../outside/secret"),
            Path::new("inside/../../outside/secret"),
            &elsewhere,
            &sneaky,
        ] {
            assert!(r.read(p).is_err(), "{} was opened", p.display());
            assert!(
                r.write(p).is_err(),
                "{} was opened for writing",
                p.display()
            );
        }
    });
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "OUTSIDE");
}

#[test]
fn refuses_a_symlink_out_of_the_root() {
    let t = setup();
    symlink(t.path().join("outside"), t.path().join("root/out_dir")).unwrap();
    symlink(
        t.path().join("outside/secret"),
        t.path().join("root/out_file"),
    )
    .unwrap();
    symlink("../outside/secret", t.path().join("root/out_rel")).unwrap();
    both(&t, |r| {
        for p in ["out_dir/secret", "out_file", "out_rel"] {
            assert!(r.read(Path::new(p)).is_err(), "{p} was opened");
            assert!(r.write(Path::new(p)).is_err(), "{p} was opened for writing");
        }
    });
    assert_eq!(
        fs::read_to_string(t.path().join("outside/secret")).unwrap(),
        "OUTSIDE"
    );
}

#[test]
fn a_symlink_swapped_in_during_opens_never_escapes() {
    let t = setup();
    let root = t.path().join("root");
    let (d, parked, outside) = (
        root.join("d"),
        root.join("d_parked"),
        t.path().join("outside"),
    );
    fs::create_dir(&d).unwrap();
    fs::write(d.join("secret"), "inside").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let swapper = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                fs::rename(&d, &parked).unwrap();
                symlink(&outside, &d).unwrap();
                fs::remove_file(&d).unwrap();
                fs::rename(&parked, &d).unwrap();
            }
        })
    };
    for r in [
        Root::open(&root).unwrap(),
        Root::open_walk_only(&root).unwrap(),
    ] {
        let (mut opened, t0) = (0, Instant::now());
        while t0.elapsed() < Duration::from_millis(700) {
            if let Ok(f) = r.read(Path::new("d/secret")) {
                assert_eq!(content(f), "inside", "escaped through the swapped symlink");
                opened += 1;
            }
        }
        assert!(opened > 0, "the race never let a real open through");
    }
    stop.store(true, Ordering::Relaxed);
    swapper.join().unwrap();
}

#[test]
fn writes_and_removes_stay_inside() {
    let t = setup();
    symlink(t.path().join("outside"), t.path().join("root/link_out")).unwrap();
    both(&t, |r| {
        r.create_dir_all(Path::new("wt/a/b")).unwrap();
        r.write(Path::new("wt/a/b/f"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
        symlink(t.path().join("outside"), t.path().join("root/wt/a/escape")).unwrap();
        assert!(r.create_dir_all(Path::new("link_out/made")).is_err());
        r.remove_dir_all(Path::new("wt")).unwrap();
        assert!(!t.path().join("root/wt").exists());
        assert!(
            r.remove_dir_all(Path::new("")).is_err(),
            "removed the root itself"
        );
        assert!(r.remove_dir_all(Path::new("../outside")).is_err());
    });
    // The symlink was removed, its target untouched; nothing was made outside.
    assert_eq!(
        fs::read_to_string(t.path().join("outside/secret")).unwrap(),
        "OUTSIDE"
    );
    assert!(!t.path().join("outside/made").exists());
    let r = Root::open(&t.path().join("root")).unwrap();
    r.remove_file(Path::new("link_out")).unwrap();
    assert!(t.path().join("outside/secret").exists());
}

#[test]
fn open_dir_is_a_root_of_its_own() {
    let t = setup();
    both(&t, |r| {
        let sub = r.open_dir(Path::new("inside")).unwrap();
        assert_eq!(sub.path(), t.path().join("root/inside"));
        assert_eq!(content(sub.read(Path::new("secret")).unwrap()), "inside");
        assert!(sub.read(Path::new("../inside/secret")).is_err());
    });
}

#[test]
fn lists_a_folder_and_makes_links_beneath_the_root_only() {
    let t = setup();
    symlink(t.path().join("outside"), t.path().join("root/out")).unwrap();
    both(&t, |root| {
        let mut names = root.entries(Path::new("inside")).unwrap();
        names.sort();
        assert_eq!(names, ["secret"]);
        // A folder reached through a link out of the root is never listed.
        assert!(root.entries(Path::new("out")).is_err());
        root.symlink(Path::new("/some/target"), Path::new("inside/l"))
            .unwrap();
        assert_eq!(
            fs::read_link(t.path().join("root/inside/l")).unwrap(),
            Path::new("/some/target")
        );
        fs::remove_file(t.path().join("root/inside/l")).unwrap();
        // Nor is a link made through one.
        assert!(root.symlink(Path::new("/x"), Path::new("out/l")).is_err());
        assert!(!t.path().join("outside/l").exists());
        assert!(root.symlink(Path::new("/x"), Path::new("../l")).is_err());
    });
}

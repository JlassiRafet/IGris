#![cfg(windows)] // Herdr's removal fails only where a folder in use cannot be deleted
use igris_core::herdr::Herdr;

/// On Windows Herdr's removal fails while the workspace's shells sit in the folder, after git
/// has removed the checkout: close the workspace and remove the empty folder. A folder that
/// still holds files keeps its workspace open for the user.
#[test]
fn on_windows_an_emptied_worktree_is_closed_and_removed_when_herdr_cannot() {
    let dir = igris_core::testdir::make("remove-wt");
    let log = dir.join("calls.txt");
    let bin = dir.join("herdr.cmd");
    std::fs::write(
        &bin,
        format!(
            "@echo off\r\necho %*>>\"{}\"\r\nif \"%1\"==\"worktree\" (echo {{\"error\":{{\"code\":\"worktree_remove_failed\",\"message\":\"Permission denied\"}}}} 1>&2 & exit /b 1)\r\necho {{}}\r\n",
            log.display()
        ),
    )
    .unwrap();
    let h = Herdr { bin, machine: None };
    let empty = dir.join("wt-empty");
    std::fs::create_dir(&empty).unwrap();
    h.remove_worktree("w9", &empty).unwrap();
    assert!(!empty.exists());

    let full = dir.join("wt-full");
    std::fs::create_dir(&full).unwrap();
    std::fs::write(full.join("left.txt"), "x").unwrap();
    let e = h.remove_worktree("w8", &full).unwrap_err();
    assert_eq!(e.code, "worktree_remove_failed");
    assert!(full.join("left.txt").exists());

    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("workspace close w9"), "{calls}");
    assert!(!calls.contains("workspace close w8"), "{calls}");
}

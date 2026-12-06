//! Run a fixed command on this terminal: leave the app screen, run it, come back.
use super::term;
use std::io;
use std::process::{Command, ExitStatus};

/// `argv` must be a constant from `fix.rs`. The terminal is handed over for the duration and
/// taken back afterwards, also when the command fails to start.
pub fn run_attached(argv: &'static [&'static str], mouse: bool) -> io::Result<ExitStatus> {
    term::suspend()?;
    let status = Command::new(igris_core::platform::program_here(argv[0]))
        .args(&argv[1..])
        .status();
    term::resume(mouse)?;
    status
}

pub fn open_agent(name: &str, mouse: bool) -> io::Result<io::Result<ExitStatus>> {
    attach_with(
        &igris_core::platform::program_here("herdr"),
        name,
        term::suspend,
        || term::resume(mouse),
    )
}

fn attach_with(
    program: &std::path::Path,
    name: &str,
    suspend: impl FnOnce() -> io::Result<()>,
    resume: impl FnOnce() -> io::Result<()>,
) -> io::Result<io::Result<ExitStatus>> {
    suspend()?;
    let status = Command::new(program)
        .args(["agent", "attach", name])
        .status();
    resume()?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_restores_terminal_when_program_is_missing() {
        let events = std::cell::RefCell::new(Vec::new());
        let result = attach_with(
            std::path::Path::new("/a/nonexistent/igris-herdr"),
            "agent",
            || {
                events.borrow_mut().push("suspend");
                Ok(())
            },
            || {
                events.borrow_mut().push("resume");
                Ok(())
            },
        );
        assert!(result.unwrap().is_err());
        assert_eq!(*events.borrow(), ["suspend", "resume"]);
    }

    #[test]
    fn attach_distinguishes_handoff_from_child_errors() {
        let missing = std::path::Path::new("/a/nonexistent/igris-herdr");
        let child = attach_with(missing, "agent", || Ok(()), || Ok(()));
        assert!(child.unwrap().is_err());
        let suspend = attach_with(
            missing,
            "agent",
            || Err(io::Error::other("suspend")),
            || Ok(()),
        );
        assert_eq!(suspend.unwrap_err().to_string(), "suspend");
        let resume = attach_with(
            missing,
            "agent",
            || Ok(()),
            || Err(io::Error::other("resume")),
        );
        assert_eq!(resume.unwrap_err().to_string(), "resume");
    }

    #[cfg(unix)]
    #[test]
    fn attach_passes_one_owned_argument_and_restores_after_failure() {
        use std::os::unix::fs::PermissionsExt;
        let dir = igris_core::testdir::make("attach-argv");
        let script = dir.join("herdr");
        let output = dir.join("args");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 7\n",
                output.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let events = std::cell::RefCell::new(Vec::new());
        let mut result = None;
        for _ in 0..50 {
            let status = attach_with(
                &script,
                "agent name; $(x)",
                || {
                    events.borrow_mut().push("suspend");
                    Ok(())
                },
                || {
                    events.borrow_mut().push("resume");
                    Ok(())
                },
            );
            if status
                .as_ref()
                .unwrap()
                .as_ref()
                .err()
                .and_then(|e| e.raw_os_error())
                == Some(26)
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            result = Some(status.unwrap().unwrap());
            break;
        }
        assert_eq!(result.unwrap().code(), Some(7));
        assert_eq!(
            std::fs::read_to_string(output).unwrap(),
            "agent\nattach\nagent name; $(x)\n"
        );
        let events = events.into_inner();
        assert!(
            events
                .as_chunks::<2>()
                .0
                .iter()
                .all(|pair| *pair == ["suspend", "resume"])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

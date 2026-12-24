//! Every fix the core sends must name something that exists: a real `igris` command, or a
//! screen the TUI has. Scans the core's source, where every `Problem` text is written.

/// The commands `igris` has today (bare `igris` opens the TUI; `mcp-approve` is the MCP
/// server Claude Code runs inside a task's sandbox).
const COMMANDS: [&str; 5] = ["", "version", "doctor", "core", "mcp-approve"];

fn sources() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .map(|p| {
            (
                p.display().to_string(),
                std::fs::read_to_string(&p).unwrap(),
            )
        })
        .collect()
}

#[test]
fn no_hint_names_a_task_list_command_that_does_not_exist() {
    for (file, text) in sources() {
        for (n, line) in text.lines().enumerate() {
            assert!(
                !line.contains("List tasks"),
                "{file}:{}: no command lists tasks; name the Home task list in `igris`: {line}",
                n + 1
            );
        }
    }
}

#[test]
fn every_igris_command_named_in_a_hint_exists() {
    for (file, text) in sources() {
        for (i, _) in text.match_indices("`igris") {
            let rest = &text[i + "`igris".len()..];
            let end = rest.find('`').expect("closing backtick");
            let word = rest[..end].split_whitespace().next().unwrap_or("");
            assert!(
                COMMANDS.contains(&word),
                "{file}: `igris {word}` isn't a command"
            );
        }
    }
}

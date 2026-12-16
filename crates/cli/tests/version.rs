use std::process::Command;

fn igris(arg: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_igris"))
        .arg(arg)
        .output()
        .expect("run igris");
    assert!(out.status.success(), "igris {arg} failed: {out:?}");
    String::from_utf8(out.stdout).expect("utf-8 output")
}

#[test]
fn version_subcommand_and_flag_print_the_same_line() {
    let want = format!("igris {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(igris("version"), want);
    assert_eq!(igris("--version"), want);
}

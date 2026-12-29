#![cfg(feature = "wax")]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn tap(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oil"))
        .env("HOME", home)
        .arg("tap")
        .args(args)
        .output()
        .expect("run oil tap")
}

#[test]
fn add_and_remove_preserve_corrupt_tap_state() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".oil/taps.json");
    fs::create_dir(path.parent().unwrap()).unwrap();
    let original: &[u8] = b"{\"org/tap\": {\"name\": \"org/tap\",\n";
    fs::write(&path, original).unwrap();

    for action in ["add", "remove"] {
        let output = tap(home.path(), &[action, "org/tap"]);
        assert_eq!(fs::read(&path).unwrap(), original, "tap {action}");
        assert_eq!(output.status.code(), Some(1), "tap {action}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("corrupt tap state") && stderr.contains("taps.json"),
            "tap {action}: {stderr}"
        );
    }
}

#[test]
fn add_initializes_missing_tap_state() {
    let home = tempfile::tempdir().unwrap();
    let added = tap(home.path(), &["add", "org/tap"]);
    assert!(added.status.success(), "{added:?}");
    assert!(home.path().join(".oil/taps.json").is_file());

    let list = tap(home.path(), &["list"]);
    assert!(list.status.success(), "{list:?}");
    assert!(String::from_utf8_lossy(&list.stdout).contains("https://github.com/org/tap"));
}

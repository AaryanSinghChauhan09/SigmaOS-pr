// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for sigmaos-pr (binary-level, AAA pattern).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_pr");

fn setup(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sigpr-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.txt"), b"hello world\nfoo bar\n").unwrap();
    fs::write(dir.join("b.txt"), b"x\ty\nline2\nline3\n").unwrap();
    fs::write(dir.join("empty"), b"").unwrap();
    dir
}

fn pr(args: &[&str]) -> (Vec<u8>, Vec<u8>, i32) {
    let out = Command::new(BIN)
        .args(args)
        .output()
        .expect("execute failed");
    (out.stdout, out.stderr, out.status.code().unwrap_or(-1))
}

#[test]
fn default_paginates_with_header() {
    // Arrange
    let dir = setup("hdr");
    let f = dir.join("a.txt");
    let f = f.to_str().unwrap();

    // Act
    let (out, _err, code) = pr(&[f]);

    // Assert
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("Page 1"));
    assert!(text.contains("hello world"));
    assert!(text.contains("foo bar"));
    // 66-line default page
    assert_eq!(text.lines().count(), 66);
}

#[test]
fn omit_header_and_truncate() {
    // Arrange
    let dir = setup("t");
    let f = dir.join("a.txt");
    let f = f.to_str().unwrap();

    // Act
    let (out, _err, code) = pr(&["-t", f]);

    // Assert
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert!(!text.contains("Page"));
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        vec!["hello world", "foo bar"]
    );
}

#[test]
fn short_page_length() {
    // Arrange
    let dir = setup("l");
    let f = dir.join("a.txt");
    let f = f.to_str().unwrap();

    // Act
    let (out, _err, code) = pr(&["-l", "10", "-t", f]);

    // Assert
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert_eq!(text.lines().count(), 2);
}

#[test]
fn two_columns_single_file() {
    // Arrange
    let dir = setup("c2");
    fs::write(dir.join("nums"), b"1\n2\n3\n4\n").unwrap();
    let f = dir.join("nums");
    let f = f.to_str().unwrap();

    // Act
    let (out, _err, code) = pr(&["-2", "-t", f]);

    // Assert
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    // 4 lines balanced 2/2 across columns on shared rows
    assert!(text.contains('1'));
    assert!(text.contains('4'));
}

#[test]
fn parallel_merge() {
    // Arrange
    let dir = setup("m");
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");

    // Act
    let (out, _err, code) = pr(&["-m", "-t", a.to_str().unwrap(), b.to_str().unwrap()]);

    // Assert
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("hello world"));
    assert!(text.contains('x'));
}

#[test]
fn numbering() {
    // Arrange
    let dir = setup("n");
    let f = dir.join("a.txt");
    let f = f.to_str().unwrap();

    // Act
    let (out, _err, code) = pr(&["-n", "-t", f]);

    // Assert
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("    1"));
    assert!(text.contains("    2"));
}

#[test]
fn missing_file_warning_and_exit() {
    // Arrange
    let dir = setup("miss");
    let f = dir.join("a.txt");
    let f = f.to_str().unwrap();
    let missing = dir.join("nope").to_str().unwrap().to_string();

    // Act
    let (out, err, code) = pr(&[&missing, f]);

    // Assert
    assert_eq!(code, 1);
    assert!(String::from_utf8_lossy(&err).contains("nope"));
    assert!(String::from_utf8_lossy(&out).contains("hello world"));
}

#[test]
fn missing_file_ignored_with_r() {
    // Arrange
    let dir = setup("r");
    let missing = dir.join("nope").to_str().unwrap().to_string();

    // Act
    let (_out, err, code) = pr(&["-r", &missing]);

    // Assert — -r suppresses the diagnostic but failed_opens still
    // drives the exit status, matching GNU pr.
    assert_eq!(code, 1);
    assert!(err.is_empty());
}

#[test]
fn invalid_option_fails() {
    // Act
    let (_out, err, code) = pr(&["-Z"]);

    // Assert
    assert_eq!(code, 1);
    let e = String::from_utf8_lossy(&err);
    assert!(e.contains("invalid option"));
}

#[test]
fn help_and_version() {
    // Act
    let (out, _e, code) = pr(&["--help"]);
    assert_eq!(code, 0);
    assert!(String::from_utf8_lossy(&out).contains("Usage:"));

    let (out, _e, code) = pr(&["--version"]);
    assert_eq!(code, 0);
    let v = String::from_utf8_lossy(&out);
    assert!(v.contains("pr (GNU coreutils)"));
}

#[test]
fn stdin_when_no_files() {
    // Act
    let out = Command::new(BIN)
        .args(["-t"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(b"hi\n")?;
            c.wait_with_output()
        })
        .expect("execute failed");

    // Assert
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
}

#[test]
fn page_range_operand() {
    // Arrange
    let dir = setup("pg");
    fs::write(dir.join("nums"), b"1\n2\n3\n4\n5\n").unwrap();
    let f = dir.join("nums");
    let f = f.to_str().unwrap();

    // Act: -l 4 makes each line its own page-ish; +2 skips first page
    let (out, _e, code) = pr(&["-l", "6", "-t", "+2", f]);

    // Assert
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert!(!text.contains("1\n"));
}

#[test]
fn form_feed_kept_with_t() {
    // Arrange
    let dir = setup("ff");
    fs::write(dir.join("ff.txt"), b"a\n\x0Cb\n").unwrap();
    let f = dir.join("ff.txt");
    let f = f.to_str().unwrap();

    // Act
    let (out, _e, code) = pr(&["-t", f]);

    // Assert
    assert_eq!(code, 0);
    assert!(out.contains(&0x0c));
}

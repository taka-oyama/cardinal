//! When and where `print` and `eprint` write. The programs go on forever after it, so what they wrote
//! did not wait for the end.
#![cfg(unix)]

use std::fs::File;
use std::io::{BufRead, Read};
use std::os::fd::FromRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::ptr::null_mut;

fn cardinal(name: &str, body: &str) -> Command {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, format!("use time\nfn main() {{\n{body}\n}}\n")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cardinal"));
    command.arg(path);
    command
}

/// Both ends of a new terminal: what its user sees, and what a program writes to.
fn terminal() -> (File, File) {
    let (mut user, mut program) = (0, 0);
    // SAFETY: it fills in both numbers, which nothing else owns yet. The rest is optional.
    unsafe {
        let made = libc::openpty(&mut user, &mut program, null_mut(), null_mut(), null_mut());
        assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
        (File::from_raw_fd(user), File::from_raw_fd(program))
    }
}

/// Runs the command until it has written as much as `want`, which must be the same.
#[track_caller]
fn writes(command: &mut Command, mut from: impl Read, want: &str) {
    let mut child = command.spawn().unwrap();
    let mut got = vec![0; want.len()];
    let read = from.read_exact(&mut got);
    child.kill().unwrap();
    child.wait().unwrap();
    read.unwrap();
    assert_eq!(String::from_utf8(got).unwrap(), want);
}

#[test]
fn print_shows_at_once_in_a_terminal() {
    let (user, program) = terminal();
    let body = "print(\"one\")\nprint(\"Name: \", newline: false)\nloop {}";
    writes(cardinal("terminal.card", body).stdout(program), user, "one\r\nName: ");
}

#[test]
fn eprint_writes_at_once() {
    let (from, to) = std::io::pipe().unwrap();
    let body = "eprint(\"one\")\neprint(\"two\", newline: false)\nloop {}";
    writes(cardinal("eprint.card", body).stderr(to), from, "one\ntwo");
}

#[test]
fn eprint_keeps_the_order() {
    let (from, to) = std::io::pipe().unwrap();
    let body = "print(\"one\")\neprint(\"two\")\nprint(\"three\")\neprint(\"four\")\nloop {}";
    let mut command = cardinal("order.card", body);
    command.stdout(to.try_clone().unwrap()).stderr(to);
    writes(&mut command, from, "one\ntwo\nthree\nfour\n");
}

#[test]
fn print_shows_before_a_sleep() {
    let (from, to) = std::io::pipe().unwrap();
    let body = "print(\"one\")\ntime.sleep(time.Duration.from_days(1))";
    writes(cardinal("sleep.card", body).stdout(to), from, "one\n");
}

#[test]
fn sleep_notices_that_nobody_reads() {
    let (from, to) = std::io::pipe().unwrap();
    drop(from);
    let body = "print(\"one\")\ntime.sleep(time.Duration.from_days(1))";
    let out = cardinal("nobody.card", body).stdout(to).output().unwrap();
    assert_eq!(out.status.code(), Some(101));
    let errors = String::from_utf8(out.stderr).unwrap();
    assert!(errors.contains("cannot write to standard output"), "{errors}");
}

#[test]
fn a_signal_ends_a_sleep() {
    let (from, to) = std::io::pipe().unwrap();
    let body = "print(\"one\")\ntime.sleep(time.Duration.from_days(1))\nprint(\"two\")";
    let mut child = cardinal("signal.card", body).stdout(to).spawn().unwrap();
    let mut from = std::io::BufReader::new(from);
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    // SAFETY: the process is a child that nothing has waited for, so the number is still its own.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    from.read_to_string(&mut line).unwrap();
    assert_eq!(line, "one\n");
}

#[test]
fn print_waits_for_more_otherwise() {
    let body = "print(\"one\")\neprint(\"two\")\nprint(\"three\")\nloop {}";
    let (mut from, to) = std::io::pipe().unwrap();
    let mut child = cardinal("waits.card", body)
        .stdout(to)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut got = [0; 4];
    from.read_exact(&mut got).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    child.kill().unwrap();
    child.wait().unwrap();
    let mut rest = String::new();
    from.read_to_string(&mut rest).unwrap();
    assert_eq!((&got, rest.as_str()), (b"one\n", ""));
}

#[test]
fn output_that_cannot_be_written() {
    let Ok(full) = File::options().write(true).open("/dev/full") else {
        return;
    };
    let status = cardinal("full.card", "eprint(\"x\")").stderr(full).status().unwrap();
    assert_eq!(status.code(), Some(101));
}

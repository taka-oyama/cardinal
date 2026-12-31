//! Runs programs that use the module `fs`, for what only shows from outside: permissions, links, other tasks
//! that go on, and a program that is stopped while it writes.

#![cfg(unix)]

use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

/// An empty folder with a program in it.
fn folder(name: &str, main: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fs").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let text = format!("use fs\nuse time\nfn main(): result<nothing, fs.Error> {{\n{main}\nok()\n}}\n");
    fs::write(dir.join("main.card"), text).unwrap();
    dir
}

/// Runs the program there, after what the shell does first, and gives its output and its errors.
fn run_after(first: &str, dir: &Path) -> (String, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("{first}\nexec \"$0\" main.card")])
        .arg(env!("CARGO_BIN_EXE_cardinal"))
        .current_dir(dir)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr))
}

#[track_caller]
fn prints(dir: &Path, want: &str) {
    assert_eq!(run_after("", dir), (want.into(), String::new()));
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o7777
}

fn names(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name());
    let mut names: Vec<String> = names.map(|n| n.into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn permissions() {
    let dir = folder(
        "permissions",
        r#"
        try fs.write("key", "new")
        try fs.write("run", "new")
        try fs.write("fresh", "new")
        try fs.copy("run", "copied")
        try fs.copy("run", "key2")
        "#,
    );
    for (name, bits) in [("key", 0o600), ("run", 0o755), ("key2", 0o600)] {
        fs::write(dir.join(name), "old").unwrap();
        fs::set_permissions(dir.join(name), Permissions::from_mode(bits)).unwrap();
    }
    assert_eq!(run_after("umask 027", &dir), Default::default());
    // What is there keeps its own. A new file gets the usual ones, and a copy those of the first file.
    let modes = ["key", "run", "fresh", "copied", "key2"].map(|name| mode(&dir.join(name)));
    assert_eq!(modes, [0o600, 0o755, 0o640, 0o755, 0o600]);
    assert_eq!(fs::read(dir.join("key2")).unwrap(), b"new");
}

#[test]
fn a_file_that_must_not_change() {
    let dir = folder("read_only", r#"print(fs.write("fixed", "new").map_err(|$e| $e.kind))"#);
    let fixed = dir.join("fixed");
    fs::write(&fixed, "old").unwrap();
    fs::set_permissions(&fixed, Permissions::from_mode(0o444)).unwrap();
    if fs::OpenOptions::new().write(true).open(&fixed).is_ok() {
        // This user may do anything.
        return;
    }
    prints(&dir, "err(not_allowed)\n");
    assert_eq!(fs::read(&fixed).unwrap(), b"old");
}

#[test]
fn links() {
    let dir = folder(
        "links",
        r#"
        try fs.write("to_file", "new")
        try fs.write("to_nothing", "made")
        print(try fs.read("to_file"))
        print((fs.exists?("lost"), fs.write("circle", "").map_err(|$e| $e.kind)))
        for $i in try fs.list(".") { if $i.link { print($"{$i.name} {$i.kind}") } }
        print(fs.remove_dir("to_dir", all: true).map_err(|$e| $e.kind))
        print(fs.remove_dir("to_dir/", all: true).map_err(|$e| $e.kind))
        try fs.remove_dir("holder", all: true)
        try fs.remove("to_dir")
        "#,
    );
    fs::create_dir_all(dir.join("dir/sub")).unwrap();
    fs::create_dir(dir.join("holder")).unwrap();
    fs::write(dir.join("dir/file"), "old").unwrap();
    for (to, link) in [
        ("dir/file", "to_file"),
        ("dir/made", "to_nothing"),
        ("nowhere", "lost"),
        ("circle", "circle"),
        ("dir", "to_dir"),
        ("../dir", "holder/to_dir"),
    ] {
        symlink(to, dir.join(link)).unwrap();
    }
    prints(
        &dir,
        "new\n(false, err(other))\ncircle other\nlost other\nto_dir dir\nto_file file\nto_nothing file\n\
         err(not_dir)\nerr(not_dir)\n",
    );
    // The links are still links, and what they lead to has changed. Removing one leaves the folder.
    assert!(dir.join("to_file").is_symlink() && dir.join("to_nothing").is_symlink());
    assert_eq!(names(&dir.join("dir")), ["file", "made", "sub"]);
    assert_eq!(fs::read(dir.join("dir/file")).unwrap(), b"new");
    assert!(!dir.join("to_dir").is_symlink() && !dir.join("holder").exists());
}

#[test]
fn never_half_a_file() {
    let main = r#"
        $r := fs.write("data", (0..<200_000).map(|$_| "new ").to_arr().join(""))
        print(match $r { ok() => "written", err($e) => $"{$e.kind}" })
    "#;
    // The system stops the program at the first bytes past the limit. That leaves only the unfinished file.
    let dir = folder("killed", main);
    fs::write(dir.join("data"), "old").unwrap();
    assert_eq!(run_after("ulimit -c 0; ulimit -f 8", &dir).0, "");
    assert_eq!(fs::read(dir.join("data")).unwrap(), b"old");
    let left = names(&dir);
    assert!(left.len() == 3 && left[0].starts_with(".cardinal-"), "{left:?}");

    // Here it gets an error instead, and cleans up.
    let dir = folder("too_large", main);
    fs::write(dir.join("data"), "old").unwrap();
    let (out, errors) = run_after("trap '' XFSZ; ulimit -f 8", &dir);
    assert_eq!((out.as_str(), errors.as_str()), ("other\n", ""));
    assert_eq!(fs::read(dir.join("data")).unwrap(), b"old");
    assert_eq!(names(&dir), ["data", "main.card"]);
}

/// Reading a pipe takes until somebody writes to it.
#[test]
fn others_go_on() {
    let dir = folder(
        "tasks",
        r#"
        $text := spawn fs.read("pipe")
        $other := spawn { time.sleep(20ms); print("others go on") }
        $other.wait()
        try fs.write("pipe", "from the pipe")
        print($text.wait())
        print((spawn fs.read("pipe")).wait_for(20ms))
        print("the end")
        "#,
    );
    let made = Command::new("mkfifo").arg(dir.join("pipe")).status().unwrap();
    assert!(made.success());
    prints(&dir, "others go on\nok(\"from the pipe\")\nnone\nthe end\n");
}

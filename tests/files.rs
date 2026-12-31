//! Runs programs that use the module `fs`, for what only shows from outside: permissions, links, other tasks
//! that go on, and a program that is stopped while it writes.

#![cfg(unix)]

use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// An empty folder with a program in it.
fn folder(name: &str, main: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fs").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let text = format!("use fs\nuse fs.Path\nuse time\nfn main(): result<nothing, fs.Error> {{\n{main}\nok()\n}}\n");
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
        try fs.write(Path.new("key"), "new")
        try fs.write(Path.new("run"), "new")
        try fs.write(Path.new("fresh"), "new")
        try fs.copy(Path.new("run"), Path.new("copied"))
        try fs.copy(Path.new("run"), Path.new("key2"))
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
fn modes() {
    let dir = folder(
        "modes",
        r#"
        try fs.write(Path.new("key"), "k", mode: 0o600)
        try fs.write(Path.new("key"), "again")
        try fs.write_bin(Path.new("open"), b"o", mode: 0o666, overwrite: false)
        try fs.write(Path.new("there"), "new", mode: 0o640)
        try fs.make_dir(Path.new("a/b/c"), mode: 0o777)
        try fs.make_dir(Path.new("a/b/c"), mode: 0o700)
        try fs.make_dir(Path.new("private"), mode: 0o700)
        try fs.write(Path.new("fresh"), "")
        for $i in try fs.list(Path.new(".")) { print($"{$i.name} {$i.mode.to_binary()} {$i.uid} {$i.gid}") }
        "#,
    );
    fs::write(dir.join("there"), "old").unwrap();
    fs::set_permissions(dir.join("there"), Permissions::from_mode(0o644)).unwrap();
    let (out, errors) = run_after("umask 077", &dir);
    assert_eq!(errors, "");
    let modes = ["key", "open", "there", "a", "a/b", "a/b/c", "private", "fresh"].map(|name| mode(&dir.join(name)));
    assert_eq!(modes, [0o600, 0o666, 0o640, 0o700, 0o700, 0o777, 0o700, 0o600]);

    let mut want = String::new();
    for name in names(&dir) {
        let m = fs::metadata(dir.join(&name)).unwrap();
        want += &format!("{name} {:b} {} {}\n", m.mode() & 0o777, m.uid(), m.gid());
    }
    assert_eq!(out, want);
}

#[test]
fn changed_modes() {
    let dir = folder(
        "changed_modes",
        r#"
        for ($path, $mode) in [("file", 0o640), ("dir", 0o711), ("to_shared", 0o770), ("none", 0)] {
          try fs.chmod(Path.new($path), $mode)
        }
        // Next to another task.
        $other := spawn { fs.chmod(Path.new("run"), 0o700) }
        try fs.chmod(Path.new("run2"), 0o500)
        try $other.wait()
        for $path in ["lost", "file/a", ""] {
          print(fs.chmod(Path.new($path), 0o600).map_err(|$e| $"{$e.kind}: {$e.message}"))
        }
        print(fs.chown(Path.new("lost"), uid: 1).map_err(|$e| $"{$e.kind}: {$e.message}"))
        $own := try fs.info(Path.new("file"))
        try fs.chown(Path.new("file"), uid: $own.uid)
        try fs.chown(Path.new("file"), gid: $own.gid)
        try fs.chown(Path.new("file"), uid: $own.uid, gid: $own.gid)
        "#,
    );
    let all = [
        ("file", 0o4755, 0o640),
        ("run", 0o600, 0o700),
        ("run2", 0o600, 0o500),
        ("none", 0o600, 0),
        ("dir", 0o755, 0o711),
        // It keeps what does not show in `fs.Info`.
        ("shared", 0o3755, 0o3770),
    ];
    for (name, before, _) in all {
        match name {
            "dir" | "shared" => fs::create_dir(dir.join(name)).unwrap(),
            _ => fs::write(dir.join(name), "").unwrap(),
        }
        fs::set_permissions(dir.join(name), Permissions::from_mode(before)).unwrap();
    }
    symlink("shared", dir.join("to_shared")).unwrap();
    symlink("nowhere", dir.join("lost")).unwrap();
    prints(
        &dir,
        "err(\"not_found: cannot change the mode of `lost`: there is no such file or folder\")\n\
         err(\"not_dir: cannot change the mode of `file/a`: a part of the path is not a folder\")\n\
         err(\"not_found: cannot change the mode of ``: there is no such file or folder\")\n\
         err(\"not_found: cannot change the owner of `lost`: there is no such file or folder\")\n",
    );
    for (name, _, after) in all {
        assert_eq!(mode(&dir.join(name)), after, "{name}");
    }
}

/// Only root can give files away.
#[test]
fn other_owners() {
    let dir = folder(
        "other_owners",
        r#"
        $file := Path.new("file")
        try fs.write($file, "")
        match fs.chown($file, uid: 12345) { ok(_) => {}, err($e) => print($"{$e.kind}: {$e.message}") }
        print((try fs.info($file)).uid)
        "#,
    );
    let (out, errors) = run_after("", &dir);
    assert_eq!(errors, "");
    if out != "12345\n" {
        let uid = fs::metadata(&dir).unwrap().uid();
        let why = "permission denied, only root can give it to another user";
        assert_eq!(
            out,
            format!("not_allowed: cannot change the owner of `file`: {why}\n{uid}\n")
        );
    }
}

/// Of many programs that make the same file at once, one succeeds.
#[test]
fn only_one_makes_it() {
    let dir = folder(
        "lock",
        r#"
        try fs.write(Path.new("ready"), "")
        while not fs.exists?(Path.new("go")) { time.sleep(1ms) }
        $id := $"{uuid.v4()}"
        $made := (0..<20).to_arr().map(|$n| match $n % 3 {
          0 => fs.write(Path.new($"lock{$n}"), $id, overwrite: false),
          1 => { try! fs.write(Path.new($id), $id); fs.move(Path.new($id), Path.new($"lock{$n}"), overwrite: false) }
          _ => { try! fs.make_dir(Path.new($"{$id}d/{$id}")); fs.move(Path.new($"{$id}d"), Path.new($"lock{$n}"), overwrite: false) }
        } is ok())
        for ($n, $ok) in $made.enumerate() {
          if $ok { print($"{$n} {fs.read(Path.new($"lock{$n}")) == ok($id) or fs.exists?(Path.new($"lock{$n}/{$id}"))}") }
        }
        "#,
    );
    let start = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cardinal"));
        c.arg("main.card").current_dir(&dir).stdout(Stdio::piped());
        c.spawn().unwrap()
    };
    let programs: Vec<_> = (0..6).map(|_| start()).collect();
    fs::write(dir.join("go"), "").unwrap();
    let mut made: Vec<String> = vec![];
    for p in programs {
        let out = p.wait_with_output().unwrap();
        assert!(out.status.success());
        made.extend(String::from_utf8(out.stdout).unwrap().lines().map(str::to_string));
    }
    made.sort_by_key(|l| l.split(' ').next().unwrap().parse::<u32>().unwrap());
    let want: Vec<String> = (0..20).map(|n| format!("{n} true")).collect();
    assert_eq!(made, want);
}

#[test]
fn a_file_that_must_not_change() {
    let dir = folder(
        "read_only",
        r#"print(fs.write(Path.new("fixed"), "new").map_err(|$e| $e.kind))"#,
    );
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
        try fs.write(Path.new("to_file"), "new")
        try fs.write(Path.new("to_nothing"), "made")
        print(try fs.read(Path.new("to_file")))
        print((fs.exists?(Path.new("lost")), fs.write(Path.new("circle"), "").map_err(|$e| $e.kind)))
        print(fs.write(Path.new("lost"), "", overwrite: false).map_err(|$e| $e.kind))
        try fs.copy(Path.new("dir/file"), Path.new("moving"), overwrite: false)
        try fs.move(Path.new("to_file"), Path.new("to_file2"), overwrite: false)
        try fs.move(Path.new("to_file2"), Path.new("to_file"), overwrite: false)
        print((try fs.glob("**/file")).map(|$i| $i.path))
        print((try fs.glob("*/file")).map(|$i| $i.path))
        print((try fs.glob("to_dir/**")).map(|$i| $i.path))
        for $i in try fs.list(Path.new(".")) { if $i.link { print($"{$i.name} {$i.kind}") } }
        print(fs.remove_dir(Path.new("to_dir"), all: true).map_err(|$e| $e.kind))
        print(fs.remove_dir(Path.new("to_dir/"), all: true).map_err(|$e| $e.kind))
        try fs.remove_dir(Path.new("holder"), all: true)
        try fs.remove(Path.new("to_dir"))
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
        "new\n(false, err(other))\nerr(already_exists)\n[dir/file]\n[dir/file, to_dir/file]\n\
         [to_dir/file, to_dir/made, to_dir/sub]\ncircle other\nlost other\nto_dir dir\nto_file file\nto_nothing file\n\
         err(not_dir)\nerr(not_dir)\n",
    );
    // The links are still links, and what they lead to has changed. Removing one leaves the folder.
    assert!(dir.join("to_file").is_symlink() && dir.join("to_nothing").is_symlink());
    assert_eq!(names(&dir.join("dir")), ["file", "made", "sub"]);
    assert_eq!(fs::read(dir.join("dir/file")).unwrap(), b"new");
    assert!(!dir.join("to_dir").is_symlink() && !dir.join("holder").exists());
}

/// Where links lead, seen from a folder that is behind one itself.
#[test]
fn resolved() {
    let dir = folder(
        "resolved",
        r#"
        $here := try fs.resolve(Path.new("."))
        for $path in ["to_dir/file", "twice/", "to_dir/../file", "to_dir/..", "out"] {
          print(try fs.resolve(Path.new($path)).map(|$p| $p.relative_to($here)))
        }
        for $path in ["lost", "no/file", "file/a", "circle", "", "bad", "/.."] {
          print(match fs.resolve(Path.new($path)) { ok($p) => $"{$p}", err($e) => $"{$e.kind} {$e.path}: {$e.message}" })
        }
        // Only the real places of both tell whether the one is in the other.
        ($out, $around) := (Path.new("dir/out"), Path.new("around/dir"))
        print(($out.within?(Path.new("dir")), (try fs.resolve($out)).within?(try fs.resolve(Path.new("dir")))))
        $file := try fs.resolve($around / "file")
        print(($file.within?($around), $file.within?(try fs.resolve($around))))
        "#,
    );
    fs::create_dir_all(dir.join("dir/sub")).unwrap();
    fs::write(dir.join("dir/file"), "").unwrap();
    fs::write(dir.join("file"), "").unwrap();
    for (to, link) in [
        ("dir/sub", "to_dir"),
        ("to_dir", "twice"),
        ("/", "out"),
        ("/", "dir/out"),
        ("nowhere", "lost"),
        ("circle", "circle"),
        (".", "around"),
    ] {
        symlink(to, dir.join(link)).unwrap();
    }
    fs::write(dir.join("dir/sub/file"), "").unwrap();
    // Not all systems allow such a name.
    let bad = OsStr::from_bytes(b"\xff");
    let why = if fs::write(dir.join(bad), "").is_ok() {
        symlink(bad, dir.join("bad")).unwrap();
        "other bad: cannot resolve `bad`: the name of what it leads to is not valid UTF-8"
    } else {
        "not_found bad: cannot resolve `bad`: there is no such file or folder"
    };
    let (out, errors) = run_after("", &dir);
    assert_eq!(errors, "");
    // The system has its own words for a circle.
    let out: Vec<&str> = out.lines().map(|l| l.split("circle`: ").next().unwrap()).collect();
    assert_eq!(
        out,
        [
            "some(dir/sub/file)",
            "some(dir/sub)",
            "some(dir/file)",
            "some(dir)",
            "none",
            "not_found lost: cannot resolve `lost`: it is a link that leads nowhere",
            "not_found no/file: cannot resolve `no/file`: there is no folder `no`",
            "not_dir file/a: cannot resolve `file/a`: a part of the path is not a folder",
            "other circle: cannot resolve `",
            "not_found : cannot resolve ``: there is no such file or folder",
            why,
            "/",
            "(true, false)",
            "(false, true)",
        ]
    );
}

#[test]
fn never_half_a_file() {
    let main = r#"
        $r := fs.write(Path.new("data"), (0..<200_000).map(|$_| "new ").to_arr().join(""))
        print(match $r { ok() => "written", err($e) => $"{$e.kind}" })
    "#;
    // The system stops the program at the first bytes past the limit. That leaves only the unfinished file.
    let dir = folder("killed", main);
    fs::write(dir.join("data"), "old").unwrap();
    assert_eq!(run_after("ulimit -c 0; ulimit -f 8", &dir).0, "");
    assert_eq!(fs::read(dir.join("data")).unwrap(), b"old");
    let left = names(&dir);
    assert!(left.len() == 3 && left[0].starts_with(".cardinal-"), "{left:?}");

    let dir = folder("killed_new", &main.replace("\"\"))", "\"\"), overwrite: false)"));
    assert_eq!(run_after("ulimit -c 0; ulimit -f 8", &dir).0, "");
    assert!(!dir.join("data").exists());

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
        $text := spawn fs.read(Path.new("pipe"))
        $other := spawn { time.sleep(20ms); print("others go on") }
        $other.wait()
        try fs.write(Path.new("pipe"), "from the pipe")
        print($text.wait())
        print((spawn fs.read(Path.new("pipe"))).wait_for(20ms))
        print("the end")
        "#,
    );
    let made = Command::new("mkfifo").arg(dir.join("pipe")).status().unwrap();
    assert!(made.success());
    prints(&dir, "others go on\nok(\"from the pipe\")\nnone\nthe end\n");
}

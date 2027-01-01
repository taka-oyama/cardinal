//! Runs programs that use the modules `env`, `proc`, `os` and `time`, with arguments, environment variables and exit codes.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn file(name: &str, text: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, text).unwrap();
    path
}

fn cardinal() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cardinal"))
}

/// The output, the errors and whether it succeeded.
fn run(command: &mut Command) -> (String, String, bool) {
    let out = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr), out.status.success())
}

#[track_caller]
fn prints(command: &mut Command, want: &str) {
    assert_eq!(run(command), (want.into(), String::new(), true));
}

#[track_caller]
fn fails(command: &mut Command, want: &str) {
    let (out, errors, ok) = run(command);
    assert!(!ok && errors.contains(want), "{out}{errors}");
}

const ARGS: &str = "use proc\nfn main() { print(proc.args()) }\n";

#[test]
fn arguments() {
    let path = file("args.card", ARGS);
    prints(cardinal().arg(&path), "[]\n");
    prints(cardinal().arg("run").arg(&path), "[]\n");
    // They are not for the interpreter, whatever they look like.
    let args = ["one", "two words", "", "--version", "--", "-h", "é"];
    let want = "[\"one\", \"two words\", \"\", \"--version\", \"--\", \"-h\", \"é\"]\n";
    prints(cardinal().arg(&path).args(args), want);
    prints(cardinal().arg("run").arg(&path).args(args), want);
}

#[test]
fn process_id() {
    let path = file("pid.card", "use proc\nfn main() { print(proc.pid()) }\n");
    let process = cardinal().arg(&path).stdout(Stdio::piped()).spawn().unwrap();
    let id = process.id();
    let out = process.wait_with_output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("{id}\n"));
}

/// A folder with a program and a module that both ask for the path, with a `..` and a link that lead there.
#[test]
fn program_path() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("program_path");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app")).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join("app").join(name), text).unwrap();
    write(
        "part.card",
        "mod part\nuse proc\npub fn asked(): path { proc.path() }\n",
    );
    write(
        "main.card",
        "use part\nuse proc\nfn main() {\n  print(proc.path())\n  print(part.asked() == proc.path())\n}\n\
         test(\"path\") {\n  print(proc.path())\n  assert(proc.args().empty?())\n}\n",
    );
    std::os::unix::fs::symlink("main.card", dir.join("app/link.card")).unwrap();

    let want = |name: &str| format!("{}\ntrue\n", dir.join(name).display());
    let main = want("app/main.card");
    prints(cardinal().arg(dir.join("app/main.card")), &main);
    prints(cardinal().arg("app/main.card").current_dir(&dir), &main);
    prints(cardinal().arg("./main.card").current_dir(dir.join("app")), &main);
    // What is on the disk does not matter, so a link stays one.
    prints(
        cardinal().arg("link.card").current_dir(dir.join("app")),
        &want("app/link.card"),
    );
    let up = want("app/../app/main.card");
    prints(cardinal().arg("../app/main.card").current_dir(dir.join("app")), &up);

    let (out, errors, ok) = run(cardinal().arg("test").current_dir(&dir));
    let path = dir.join("app/main.card");
    assert!(ok && out.contains(&format!("{}\n", path.display())), "{out}{errors}");
}

/// Only a program that asks for its path needs one in UTF-8.
#[test]
fn program_path_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(OsStr::from_bytes(b"path_\xff"));
    // Some file systems have no such names.
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    std::fs::write(dir.join("no.card"), "fn main() { print(1) }\n").unwrap();
    std::fs::write(dir.join("yes.card"), "use proc\nfn main() { print(proc.path()) }\n").unwrap();
    prints(cardinal().arg("no.card").current_dir(&dir), "1\n");
    fails(cardinal().arg("yes.card").current_dir(&dir), "is not valid UTF-8");
}

#[test]
fn start_time() {
    let text = r#"
use proc
use time
fn main() {
  $start := proc.start_time()
  $before := proc.uptime()
  print($start.to_epoch_nanos())
  time.sleep(20ms)
  print(proc.start_time() == $start)
  print(proc.uptime() - $before >= 20ms)
  print(proc.uptime() < 1m)
  print($start + $before <= instant.now() + 1s)
}
"#;
    let path = file("start_time.card", text);
    let now = || std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let before = now();
    let (out, errors, ok) = run(cardinal().arg(&path));
    let after = now();
    assert!(ok, "{errors}");
    let (start, rest) = out.split_once('\n').unwrap();
    let start = start.parse().unwrap();
    assert!((before..=after).contains(&start), "{before} {start} {after}");
    assert_eq!(rest, "true\ntrue\ntrue\ntrue\n");
}

#[test]
fn cores() {
    let path = file("cores.card", "use os\nfn main() { print(os.cores()) }\n");
    // The program has the same limits as this test.
    let want = std::thread::available_parallelism().unwrap();
    prints(cardinal().arg(&path), &format!("{want}\n"));
}

#[cfg(unix)]
#[test]
fn hostname() {
    let path = file("hostname.card", "use os\nfn main() { print(os.hostname()) }\n");
    let (want, _, ok) = run(Command::new("uname").arg("-n"));
    assert!(ok && !want.trim().is_empty());
    prints(cardinal().arg(&path), &want);
}

/// Compares with the command `id`, for the user and the group of this test.
#[cfg(unix)]
#[test]
fn users_and_groups() {
    let id = |what: &str| {
        let (out, errors, ok) = run(Command::new("id").arg(what));
        assert!(ok, "{errors}");
        out.trim().to_string()
    };
    let (user, uid) = (id("-un"), id("-u"));
    let (group, gid) = (id("-gn"), id("-g"));
    let text = format!(
        r#"
use os
fn main() {{
  $user := os.User.by_name("{user}").expect("the user")
  print($"{{$user.name}} {{$user.uid}} {{$user.gid}}")
  print(os.User.by_id({uid}) == some($user))
  $group := os.Group.by_name("{group}").expect("the group")
  print($"{{$group.name}} {{$group.gid}}")
  print(os.Group.by_id({gid}) == some($group))
  // Beside other tasks, and more than there are threads.
  $tasks := (1...200).to_arr().map(|$n| spawn {{ ($n, os.User.by_id({uid})) }})
  print($tasks.map(|$t| $t.wait()).all?(|$r| $r.1 == some($user)))
}}
"#
    );
    let path = file("users.card", &text);
    let want = format!("{user} {uid} {gid}\ntrue\n{group} {gid}\ntrue\ntrue\n");
    prints(cardinal().arg(&path), &want);
}

#[test]
fn incomplete_commands() {
    let path = file("args_check.card", ARGS);
    // `check` takes files, and no arguments for a program.
    fails(cardinal().arg("check").arg(&path).arg("one"), "cannot read one");
    fails(cardinal().arg("check").arg(&path).arg("-x"), "Usage:");
    fails(cardinal().arg("run"), "Usage:");
    fails(cardinal().args(["run", "-x"]), "Usage:");
    fails(cardinal().args(["test", "-x"]), "Usage:");
    fails(cardinal().arg("-x").arg(&path), "Usage:");
}

#[test]
fn no_arguments_in_tests() {
    let path = file(
        "args_test.card",
        "use proc\ntest(\"none\") { assert(proc.args().empty?()) }\n",
    );
    let (out, errors, ok) = run(cardinal().arg("test").arg(path));
    assert!(ok, "{out}{errors}");
}

const VARIABLE: &str = r#"
use env
fn main() {
  print(env.get("CARDINAL_X"))
  print(env.require("CARDINAL_X"))
}
"#;

#[test]
fn variables() {
    let path = file("variable.card", VARIABLE);
    prints(
        cardinal().arg(&path).env("CARDINAL_X", "a = ü"),
        "some(\"a = ü\")\na = ü\n",
    );

    let (out, errors, ok) = run(cardinal().arg(&path).env_remove("CARDINAL_X"));
    assert!(!ok);
    assert_eq!(out, "none\n");
    assert!(
        errors.contains("runtime error: the environment variable `CARDINAL_X` is not set\n"),
        "{errors}"
    );
    // The error points to the call in the program.
    assert!(errors.contains("variable.card:5:9\n"), "{errors}");
}

#[test]
fn empty_variables() {
    let path = file("empty_variable.card", VARIABLE);
    let (out, errors, ok) = run(cardinal().arg(&path).env("CARDINAL_X", ""));
    assert!(!ok);
    assert_eq!(out, "some(\"\")\n");
    assert!(
        errors.contains("runtime error: the environment variable `CARDINAL_X` is empty\n"),
        "{errors}"
    );
    assert!(errors.contains("empty_variable.card:5:9\n"), "{errors}");
    // Only an empty text counts as empty.
    prints(cardinal().arg(&path).env("CARDINAL_X", " "), "some(\" \")\n \n");

    let path = file(
        "allow_empty.card",
        "use env\nfn main() { print([env.require(\"CARDINAL_X\", allow_empty: true)]) }\n",
    );
    prints(cardinal().arg(&path).env("CARDINAL_X", ""), "[\"\"]\n");
    prints(cardinal().arg(&path).env("CARDINAL_X", "a"), "[\"a\"]\n");
    fails(
        cardinal().arg(&path).env_remove("CARDINAL_X"),
        "the environment variable `CARDINAL_X` is not set",
    );
}

#[test]
fn secret_variables() {
    let path = file(
        "secret_variable.card",
        r#"
use env
fn main() {
  $key := env.get_secret("CARDINAL_X")
  print($key)
  print($key.map(|$k| $k.reveal()))
  print(env.require_secret("CARDINAL_X"))
  print(env.require_secret("CARDINAL_X").reveal())
}
"#,
    );
    prints(
        cardinal().arg(&path).env("CARDINAL_X", "a = ü"),
        "some(***)\nsome(\"a = ü\")\n***\na = ü\n",
    );

    let missing = run(cardinal().arg(&path).env_remove("CARDINAL_X"));
    let empty = run(cardinal().arg(&path).env("CARDINAL_X", ""));
    for ((out, errors, ok), want_out, why) in [
        (missing, "none\nnone\n", "not set"),
        (empty, "some(***)\nsome(\"\")\n", "empty"),
    ] {
        assert!(!ok);
        assert_eq!(out, want_out);
        let want = format!("runtime error: the environment variable `CARDINAL_X` is {why}\n");
        assert!(errors.contains(&want), "{errors}");
        // The error points to the call in the program.
        assert!(errors.contains("secret_variable.card:7:9\n"), "{errors}");
    }

    let path = file(
        "allow_empty_secret.card",
        "use env\nfn main() { print([env.require_secret(\"CARDINAL_X\", allow_empty: true).reveal()]) }\n",
    );
    prints(cardinal().arg(&path).env("CARDINAL_X", ""), "[\"\"]\n");
    fails(
        cardinal().arg(&path).env_remove("CARDINAL_X"),
        "the environment variable `CARDINAL_X` is not set",
    );
}

#[test]
fn local_time_zone() {
    let path = file(
        "zone.card",
        r#"
use time.TimeZone
fn main() {
  $zone := TimeZone.local()
  print($"{$zone.name()} {$zone.at(i"2026-07-01T12:00:00Z")}")
}
"#,
    );
    let rule = "local 2026-07-01T08:00:00-04:00\n";
    let tokyo = "Asia/Tokyo 2026-07-01T21:00:00+09:00[Asia/Tokyo]\n";
    for (zone, want) in [
        ("Asia/Tokyo", tokyo),
        (":Asia/Tokyo", tokyo),
        ("/usr/share/zoneinfo/Asia/Tokyo", tokyo),
        ("EST5EDT,M3.2.0,M11.1.0", rule),
        ("", "UTC 2026-07-01T12:00:00Z\n"),
    ] {
        prints(cardinal().arg(&path).env("TZ", zone), want);
    }

    for zone in ["Asia/Tokio", "+09:00", "/no/such/file", " ", "Etc/Unknown"] {
        let (out, errors, ok) = run(cardinal().arg(&path).env("TZ", zone));
        assert!(!ok && out.is_empty(), "{out}");
        let want = format!("runtime error: the environment variable `TZ` is {zone:?}, which is not a time zone\n");
        assert!(errors.contains(&want), "{errors}");
        // The error points to the call in the program.
        assert!(errors.contains("zone.card:4:12\n"), "{errors}");
    }
    // It only matters to programs that ask for it.
    let path = file(
        "no_zone.card",
        "use time.DateTime\nfn main() { print(DateTime.EPOCH) }\n",
    );
    prints(cardinal().arg(path).env("TZ", "Asia/Tokio"), "1970-01-01T00:00:00Z\n");
}

#[test]
fn impossible_names() {
    let path = file(
        "names.card",
        "use env\nfn main() { print([\"\", \"=\", \"A=B\", \"A\\0\"].map(env.get)) }\n",
    );
    prints(cardinal().arg(path), "[none, none, none, none]\n");
}

#[cfg(unix)]
#[test]
fn not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let bad = OsStr::from_bytes(b"secret\xff");

    let (out, errors, ok) = run(cardinal()
        .arg(file("bad_variable.card", VARIABLE))
        .env("CARDINAL_X", bad));
    assert!(!ok && out.is_empty());
    assert!(
        errors.contains("the environment variable `CARDINAL_X` is not valid UTF-8"),
        "{errors}"
    );
    assert!(!errors.contains("secret"), "{errors}");

    let path = file(
        "bad_secret.card",
        "use env\nfn main() { print(env.get_secret(\"CARDINAL_X\")) }\n",
    );
    fails(
        cardinal().arg(path).env("CARDINAL_X", bad),
        "the environment variable `CARDINAL_X` is not valid UTF-8",
    );

    let path = file("bad_args.card", ARGS);
    fails(
        cardinal().arg(path).arg("fine").arg(bad),
        r#"the argument "secret\xFF" is not valid UTF-8"#,
    );
    // It only matters to programs that ask for it.
    let path = file("no_args.card", "fn main() { print(1) }\n");
    prints(cardinal().arg(path).arg(bad), "1\n");
    fails(cardinal().arg(bad), "cannot read secret");
}

//! Runs `cardinal fmt`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// An empty folder for the files of one test.
fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("format").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The output, the errors and whether it succeeded.
fn fmt(dir: &Path, args: &[&str]) -> (String, String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_cardinal"))
        .current_dir(dir)
        .arg("fmt")
        .args(args)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr), out.status.success())
}

/// Checks what becomes of a file, and that formatting it again changes nothing.
#[track_caller]
fn becomes(name: &str, text: &str, want: &str) {
    let dir = folder(name);
    let path = dir.join("a.card");
    std::fs::write(&path, text).unwrap();
    assert_eq!(fmt(&dir, &[]), ("a.card\n".into(), String::new(), true));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), want);
    assert_eq!(fmt(&dir, &["--check"]), (String::new(), String::new(), true));
}

#[test]
fn items() {
    becomes(
        "items",
        "

mod   shop.cart ;
use shop . { a,b as c , }


#[Json.case( .camel ),]
pub   struct Player<T:Ord+Hash>impl Prints,Ord<( int,str )>
{

name:str,ro hp:i32
pub ( ro )  x : map<str,arr<arr<int> >>
over fn weaken!( &@self,$by:int=- 1 ){@self.hp-=10;}
fn or($self,$o:self):self{$self}
}
enum E{a(x:int),b,match(int)}
extend ( int,str ) impl Slug{}
extend<T>arr<T>impl Slug
const X:int=1<<3>>1;
fn g($f:deferred fn(&@int):int,
$c:any Clock,$t:fn(&@(int,str))
):fn(int):int{ |$x|$x }",
        "\
mod shop.cart
use shop.{a, b as c}

#[Json.case(.camel)]
pub struct Player<T: Ord + Hash> impl Prints, Ord<(int, str)> {
  name: str, ro hp: i32
  pub(ro) x: map<str, arr<arr<int>>>
  over fn weaken!(&@self, $by: int = -1) { @self.hp -= 10 }
  fn or($self, $o: self): self { $self }
}
enum E { a(x: int), b, match(int) }
extend (int, str) impl Slug {}
extend<T> arr<T> impl Slug
const X: int = 1 << 3 >> 1
fn g($f: deferred fn(&@int): int,
  $c: any Clock, $t: fn(&@(int, str)),
): fn(int): int { |$x| $x }
",
    );
}

#[test]
fn statements() {
    becomes(
        "statements",
        "fn main()
{
\t$x:=5 ;$y:= -$x- -3 ;
\tif $x==5 and
\tnot $y>3 {
\tprint( $xs[1..<3],$xs[ 0... ] );
\t}
\telse if $x is 1...5|..<0 { 1 }
\telse { 2 }
\t'outer :for ( $i , _ ) in [ 1,..$more ,- 2 ].enumerate( ) { break 'outer }
\t$m:map<str,int> =[ : ]
\t$f:=|$a,&@b| $a|@b
\t$g:=|  |{1}
\t$v := try?  parse<int>( $x )
\t$q := try! (load)()
\tdefer   save( $x )
\tdefer{ @n=1 }
\tdefer  @n-=1
\tdefer{
\tsave( $x )
\t}
\t$p := Player{name:\"x\",hp:1}with{ hp:2 }
\tmatch $x{
\t1=>2,
\t.a|.b if $x>1=>{ 3 }
\t}
\tmatch $x{
\t-1...0=>return
\t/a+/i=>.open,
\t}
\t$x
\t.map(|$y|{
\t$y
\t})
\t.or($b) . and( 1 )
\tfoo(
\t1,|$z|{
\t$z
\t}
\t)
\t$x;
\t.open
}
",
        "\
fn main() {
  $x := 5; $y := -$x - -3
  if $x == 5 and
    not $y > 3 {
    print($xs[1..<3], $xs[0...])
  } else if $x is 1...5 | ..<0 { 1 }
  else { 2 }
  'outer: for ($i, _) in [1, ..$more, -2].enumerate() { break 'outer }
  $m: map<str, int> = [:]
  $f := |$a, &@b| $a | @b
  $g := | | { 1 }
  $v := try? parse<int>($x)
  $q := try! (load)()
  defer save($x)
  defer { @n = 1 }
  defer @n -= 1
  defer {
    save($x)
  }
  $p := Player { name: \"x\", hp: 1 } with { hp: 2 }
  match $x {
    1 => 2,
    .a | .b if $x > 1 => { 3 },
  }
  match $x {
    -1...0 => return
    /a+/i => .open
  }
  $x
    .map(|$y| {
      $y
    })
    .or($b).and(1)
  foo(
    1, |$z| {
      $z
    },
  )
  $x;
  .open
}
",
    );
}

#[test]
fn comments_and_text() {
    let text = "// Top.  \n
fn main() { // one
$long_name:=1 // two


    // Three.
    $x:=[1 , /* four */2 // five
    ]
        /* six
             seven */
        print(\"\"\"
          a  b
            {$x}

          \"\"\",\"{ $x  }\")// eight
        else_(1 /* nine *// 2)

// ten
}
// end";
    let want = "\
// Top.

fn main() { // one
  $long_name := 1 // two

  // Three.
  $x := [1, /* four */ 2, // five
  ]
  /* six
       seven */
  print(\"\"\"
    a  b
      {$x}

    \"\"\", \"{ $x  }\") // eight
  else_(1 /* nine */ / 2)

  // ten
}
// end
";
    // The first two comments are next to each other.
    let want = want.replace("fn main() { // one", "fn main() {       // one");
    becomes("comments", text, &want);
    becomes("comments_crlf", &text.replace('\n', "\r\n"), &want);
}

#[test]
fn files() {
    let dir = folder("files");
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    std::fs::create_dir_all(dir.join("in/.hidden")).unwrap();
    let (messy, neat) = ("fn main(){}", "fn main() {}\n");
    for name in ["b.card", "in/a.card", "in/.hidden/c.card", "in/a.txt"] {
        write(name, messy);
    }
    write("neat.card", neat);
    write("empty.card", "");

    // It only lists them.
    let list = "b.card\nin/a.card\n".to_string();
    assert_eq!(fmt(&dir, &["--check"]), (list, String::new(), false));
    assert_eq!(read("b.card"), messy);

    // Only what it is given, in any order.
    assert_eq!(fmt(&dir, &["in"]), ("in/a.card\n".into(), String::new(), true));
    assert_eq!((read("in/a.card").as_str(), read("b.card").as_str()), (neat, messy));
    assert_eq!(fmt(&dir, &["in", "--check"]), (String::new(), String::new(), true));

    // An error in one file does not stop the others.
    write("a.card", "fn main(){ $x := }");
    let (out, errors, ok) = fmt(&dir, &[".", "nowhere"]);
    assert_eq!((out.as_str(), ok), ("b.card\n", false));
    assert!(
        errors.contains("cannot read nowhere") && errors.contains("--> a.card:1:18\n"),
        "{errors}"
    );
    assert_eq!(read("a.card"), "fn main(){ $x := }");
    assert_eq!(read("in/.hidden/c.card"), messy);
    assert_eq!(read("in/a.txt"), messy);

    let (out, errors, ok) = fmt(&dir, &["--fast"]);
    assert!(!ok && out.is_empty() && errors.starts_with("Usage:"), "{out}{errors}");
}

/// Every program here stays the same program, which `cardinal fmt` checks itself, and has only one form.
#[test]
fn all_programs() {
    let dir = folder("all");
    let mut count = 0;
    let mut folders: Vec<PathBuf> = ["tests", "examples"].map(PathBuf::from).into();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(&folder)).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|x| x == "card") {
                std::fs::copy(&path, dir.join(format!("{count}.card"))).unwrap();
                count += 1;
            }
        }
    }
    assert!(count > 1000);
    let (_, errors, _) = fmt(&dir, &[]);
    assert!(!errors.contains("`cardinal fmt`"), "{errors}");
    let (out, _, _) = fmt(&dir, &["--check"]);
    assert_eq!(out, "");
}

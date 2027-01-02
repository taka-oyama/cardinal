# Cardinal

Cardinal is a statically typed, interpreted language in the style of Rust, for expert programmers. It is meant mainly for web APIs, and also for light games.

```
struct Player {
  name: str
  hp: int

  fn strong?($self): bool { $self.hp > 95 }
}

fn weaken!(&@p: Player) { @p.hp -= 10 }     // `&` passes by reference

fn main() {
  @ana := Player { name: "Ana", hp: 100 }
  $before := @ana                           // this is a copy
  weaken!(&@ana)
  print($"{$before.hp} {@ana.hp}")          //> 100 90
  print(@ana.strong?())                     //> false
}
```

A variable with a `$` never changes, and one with a `@` can. A call only changes what it gets with `&@`, and methods that change something end in `!`. Values are copied, so there is no hidden sharing, no garbage collector and no lifetimes to write.

This is version 0.1, and the language will still change.

## A web API in one file

```
use http
use http.{Request, Route}

struct Task impl Codec { id: int, title: str, done: bool }
struct NewTask impl Codec { title: str }
struct App { tasks: arr<Task> }

#[Route.get("/tasks")]
fn list_tasks($app: App, $limit: int = 20): arr<Task> {
  $app.tasks.take($limit)
}

#[Route.get("/tasks/{id}")]
fn show_task($app: App, $id: int): option<Task> { $app.tasks.find(|$t| $t.id == $id) }

#[Route.post("/tasks")]
fn add_task(&@app: App, $new: NewTask): Task {
  $task := Task { id: @app.tasks.len() + 1, title: $new.title, done: false }
  @app.tasks.push!($task)
  $task
}

fn main() {
  @app := App { tasks: [] }
  http.serve_with(&@app, port: 8080)
}

test("adds a task") {
  @app := App { tasks: [] }
  $made := http.handle_with(&@app, Request.new(.post, "/tasks").with_body(NewTask { title: "Sleep" }))
  assert($made.body == `{"id":1,"title":"Sleep","done":false}`)
  assert(http.handle_with(&@app, Request.new(.get, "/tasks/2")).status == 404)
}
```

The path, the query and the JSON body arrive as typed parameters. That they fit the route is checked before the server starts, and a bad request gets a clear answer without any code of yours:

```text
$ curl localhost:8080/tasks --json '{"title": "Water the plants"}'
{"id":1,"title":"Water the plants","done":false}
$ curl localhost:8080/tasks/one
{"error":"id: expected a number that fits in `int`, found \"one\""}
$ curl localhost:8080/tasks --json '{"name": "?"}'
{"error":"in the body: the field `title` is missing (line 1, column 1)"}
```

## What it is like to use

**Mistakes show up before the program runs.** Types are inferred inside functions and checked everywhere. A `match` has to cover every case, so a new variant points you to all the places that need it:

```
enum Payment { cash, card(str), invoice(str, int) }

fn describe($p: Payment): str {
  match $p {
    .cash => "cash"
    .card($number) => $"card {$number}"
    .invoice(_, $days) if $days > 30 => "a late invoice"
    .invoice($to, _) => $"an invoice to {$to}"
  }
}

fn main() {
  print(describe(.invoice("Ana", 14)))   //> an invoice to Ana
}
```

**Errors are values.** There is no null and there are no exceptions. `try` passes an error on, `try?` turns it into an `option`, and a `result` that nobody looks at is an error:

```
fn port($text: str): result<int, str> {
  $port := try $text.parse<int>()
  if $port < 1024 { return err($"port {$port} is reserved") }
  ok($port)
}

fn main() {
  print(port("8080"))                       //> ok(8080)
  print(port("80"))                         //> err("port 80 is reserved")
  print((try? port("x")).unwrap_or(3000))   //> 3000
}
```

**Integers never overflow in silence.** The type `int` has 64 bits, and an overflow stops the program at the line that caused it. Where you expect one, say what should happen:

```
$most := int.MAX
print(checked($most + 1))     //> none
print(unchecked($most + 1))   //> -9223372036854775808
print($most + 1)              //! the result does not fit in `int`
```

**Generic code says what it needs.** Traits, type parameters and closures work as you know them, and a trait can stand right in a parameter:

```
trait Shape {
  fn area($self): float
  fn describe($self): str { $"area {$self.area()}" }
}

struct Square impl Shape {
  side: float

  fn area($self): float { $self.side * $self.side }
}

fn show($shape: Shape): str { $shape.describe() }

fn sum<T: Num>($xs: arr<T>): T { $xs.fold(0, |$sum, $x| $sum + $x) }

fn main() {
  print(show(Square { side: 2.0 }))           //> area 4.0
  print((sum([1, 2, 3]), sum([0.5, 1.0])))    //> (6, 1.5)
}
```

**Sequences do only the work you ask for.** A function that uses `yield` gives a lazy `seq`, and a range works as one too, even without an end:

```
fn powers($of: int): seq<int> {
  @n := 1
  loop {
    yield @n
    @n *= $of
  }
}

fn main() {
  print(powers(2).filter(|$n| $n > 100).take(3).to_arr())   //> [128, 256, 512]
  print((1...).map(|$n| $n * $n).take(4).to_arr())          //> [1, 4, 9, 16]
}
```

**Tasks wait at the same time.** `spawn` in front of a call starts one, `wait()` gives its result, and a function never leaves one behind. `wait_for(5s)` cancels one that takes too long:

```
use time

fn load($page: int): str {
  time.sleep(50ms)   // stands for something slow
  $"page {$page}"
}

fn main() {
  $tasks := [1, 2, 3].map(|$n| spawn load($n))
  print($tasks.map(|$t| $t.wait()))      //> ["page 1", "page 2", "page 3"]
}
```

## What comes with it

| For | There is |
| --- | --- |
| HTTP | A server with typed routes, which answers other requests while one waits, and `http.handle` to test routes without a network |
| Requests | `http.Client` for other servers, also with HTTPS, with a base URL, timeouts, headers and a proxy. An `http.Session` keeps connections, cookies and answers for several clients. Bodies are JSON, forms, files or a type of your own. `http.Uri` builds URLs and escapes what is put in |
| JSON | `Json.encode($user)` and `Json.decode<User>($text)`, whose errors name the field, line and column. `#[Json.case(.camel)]` and `#[Json.key("id")]` change the names |
| Time | `Date`, `DateTime`, `TimeZone`, `Stopwatch`, `Timer` and `Clock`, with time zones and daylight saving time. `1h + 30m` is a `dur` and `i"2026-12-27T12:00:00Z"` is an `instant`, both built-in types, and `time.sleep(250ms)` waits |
| Settings | `env.get("PORT")` and `env.require("DATABASE_URL")` for environment variables, and `env.require_secret("API_KEY")` for one that `print` must not show |
| Files | `fs.read($path)` and `fs.write($path, $text)`, which never leaves half a file, `fs.read_bin` and `fs.write_bin` for bytes, and `fs.glob("photos/**/*.{png,jpg}")`. `overwrite: false` replaces nothing, and `mode: 0o600` keeps others out. An error has a `kind` such as `.not_found`. A path is a built-in `path`, as in `p"photos" / "cat.png"`, and `$photos.child($name)` refuses names that lead out of the folder. Other tasks run while the disk works |
| Command line | `proc.args()` for the arguments, and exit codes from `fn main(): int`, with names such as `proc.EXIT_USAGE`. `eprint` writes to standard error, and `print("Name: ", newline: false)` stays on the line. `while not proc.stop_requested?(wait: 1s) { .. }` ends on Ctrl+C or `SIGTERM`, with time to clean up, and `proc.next_signal([.usr1])` asks for other signals. `proc.pid()` is the id of the process, `proc.path()` its file, `proc.uptime()` how long it has been running, `os.cores()` the number of cores, `os.hostname()` the name of the computer, and `os.User.by_name("www-data")` finds a user |
| Text | Unicode `str` and `char`, `graphemes()` for letters as a reader sees them, `$"Hi {$name}"`, and text over several lines with `"""`. `$files.sort_by(|$f| $f.natural())` puts `img2` before `img10` |
| Collections | `arr` with slices such as `$xs[1..<3]`, tuples, a `map` that keeps the order of its keys, and ranges, as in `$age.between?(18...64)`. The module `ds` has a `Set`, which keeps its order too, a `Queue`, which is fast at both ends, and a `Heap`, which gives the lowest item first. All of them, and your own types with `impl Iter<Song>`, work in `for` and share `map`, `filter`, `take`, `fold` and more |
| Random numbers | `rand.pick(1...6)`, `rand.sample($names)`, `rand.shuffle($cards)` and `rand.token(32)`, which cannot be guessed, and `rand.Xoshiro.new(seed: 42)` for the same numbers on every run |
| Hashes | `hash.sha256($file)`, `hash.xxh3($url.to_bin())` for cache keys, and `hash.hmac_sha256($body.to_bin(), key: $key)` with `hash.verify_hmac_sha256?` for signatures |
| Secrets | `secret.new($password)` is a text that `print` and JSON show as `***`. Only `reveal()` gives it back |
| Ids | `uuid.v4()`, and `uuid.v7()` for ids that sort by time |
| Checks | `cardinal check` finds errors in all files of a project without running them, and warns about dropped results, as in `@xs.sort()` where `@xs.sort!()` was meant, about variables and imports that nothing uses, and about a `@` that could be a `$`. It also shows where code still uses what is marked as `Deprecated` |
| Looking things up | `cardinal doc src/` shows the types and functions of a project without their code, `cardinal doc str.trim` explains one thing, and `cardinal find Player.heal!` lists the places that use it, by meaning and not by text. [`AGENTS.md`](AGENTS.md) tells an AI how to work with them |
| Tests | `test("name") { .. }` next to the code, `cardinal test` to run them, and an `assert` that shows both sides |
| Larger programs | Modules with `mod`, `use` and `pub`. All names are private unless they say otherwise |
| Calls | Default parameters and named arguments, as in `get("/users", retries: 5)` |
| Reflection | Attributes made of your own structs and enums, and `Type.of($user)` to read them along with fields and names |

[`docs/spec.md`](docs/spec.md) describes the whole language, and [`examples`](examples) holds short programs to start from.

## Try it

You need a recent [Rust toolchain](https://rustup.rs) and a C compiler.

```sh
cargo build --release
target/release/cardinal examples/players.card         # run a program
target/release/cardinal check examples                # only check a file or folder, with warnings
target/release/cardinal test examples                 # run the tests in a file or folder
target/release/cardinal doc examples/players.card     # show what is in it, without the code
target/release/cardinal find Player examples          # show where a name is declared and used
target/release/cardinal fmt examples                  # give files their one style, as `go fmt` does
target/release/cardinal examples/api.card             # start a web API on port 8080
```

The C compiler is for the cryptography that HTTPS needs, for zstd, and for the memory allocator [mimalloc](https://github.com/microsoft/mimalloc), which makes programs with many small values faster and takes about 6 MB more memory. To use the system's allocator instead, build with `cargo build --release --no-default-features`.

## Not there yet

- Going through large files in pieces
- Tasks on several cores, and channels between tasks
- HTTPS for the server, uploads to it, binary answers in the client, and websockets
- Dates in other forms than `2026-12-27`

## How it works

A program is parsed, checked as a whole, compiled to bytecode and run by a virtual machine, all written in Rust.

| File | Job |
| --- | --- |
| `src/lib.rs`, `src/main.rs` | Library entry points and the `cardinal` command |
| `src/front/` | Source spans, lexer, AST, parser (`parser/`), and module loader (`load.rs`) |
| `src/check/` | Type, generic, borrow, and name checking (`body/`), specialization (`versions.rs`), routes (`routes.rs`), and warnings (`unused.rs`) |
| `src/vm/` | IR, optimizer (`scopes.rs`, `inline.rs`), bytecode compiler (`compile/`), VM (`mod.rs`, `places.rs`, `eq.rs`, `tasks.rs`), values, builtins, and hashing |
| `src/http/` | HTTP runtime (`mod.rs`), server, client, cookies, cache, compression, and URI handling |
| `src/stdlib/` | `prelude.card`, standard modules (`ds.card`, `env.card`, `fs.card`, `hash.card`, `http.card`, `math.card`, `os.card`, `proc.card`, `rand.card`, `time.card`), and their Rust backing (`time.rs`, `zone.rs`, `json.rs`, `reflect.rs`, `uuid.rs`, `regex.rs`, `natural.rs`, `path.rs`, `rand.rs`, `digest.rs`, `files.rs`, `glob.rs`, `signals.rs`, `input.rs`, `bell.rs`) |

`cargo test` runs the programs in [`tests`](tests) and [`examples`](examples), the code in this file and in the spec, and the examples in the `///` comments of `src/stdlib`, and compares what they print. Set `CARDINAL_TEST=<substring>` to filter `.card` tests in `tests/programs.rs`.

The functions whose code is in Rust are declared in `src/stdlib` too, as `native fn` with a `///` comment. The type checker takes their types from there, and `src/check/natives.rs` names the code for each. The tests fail if a declaration has no code, code has no declaration, or a public one has no example.

## License

[MIT](LICENSE), except for `src/http/public_suffixes.txt`, the Public Suffix List, which is under the [MPL 2.0](https://mozilla.org/MPL/2.0/).

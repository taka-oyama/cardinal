# Cardinal

Cardinal is a statically typed, interpreted language in the style of Rust, for expert programmers. It is meant mainly for web APIs, and also for light games.

```
struct Player {
  name: str
  hp: i32

  fn strong?($self) -> bool { $self.hp > 95 }
}

fn weaken(&@p: Player) {          // `&` passes by reference
  @p.hp -= 10
}

fn main() {
  @ana := Player { name: "Ana", hp: 100 }   // `@` is mutable
  $before := @ana                           // `$` is immutable, and this is a copy
  weaken(&@ana)
  print($"{$before.hp} {@ana.hp}")          // 100 90
  print(@ana.strong?())                     // false
}
```

This is an early version, and the language will still change.

## Try it

You need a recent [Rust toolchain](https://rustup.rs).

```
cargo build --release
target/release/cardinal examples/players.card
target/release/cardinal check examples/players.card   # only check it
target/release/cardinal test examples                 # run the tests in a file or folder
```

Cardinal uses the memory allocator [mimalloc](https://github.com/microsoft/mimalloc), which makes programs with many small values faster, but takes about 6 MB more memory and a C compiler to build. To use the system's allocator instead, build without it:

```
cargo build --release --no-default-features
```

[`docs/spec.md`](docs/spec.md) describes the whole language.

[`examples`](examples) holds short programs. `cargo test` runs them, together with those in [`tests/programs`](tests/programs) and the code in the spec, and compares their output.

## What works

- Comments, `//` to the end of the line and `/* */`, which can hold others
- `bool`, `i8` to `i128`, `u8` to `u128`, `f32`, `f64`, `char`, `str`, `arr` and an insertion-ordered `map`
- `[1, ..$a]` puts the items of one `arr` into another
- Numbers can end in their type, as in `5u8` or `2.5f32`, and `_` groups digits, as in `1_000_000`
- Numbers in hex and binary, `0xff` and `0b1010`, and `to_hex` and `to_binary` to show one that way
- `'a'` is a `char`, and looping over a `str` gives them
- `$s.len()` counts the `char`s of a `str`, `$s.byte_len()` its bytes, and `$s.graphemes()` gives its letters as a reader sees them
- `uuid`, made with `uuid.v4()`, or with `uuid.v7()` for ids that sort by time, and read with `"..".parse<uuid>()`
- `use time` gives `time.Instant`, a point in time that reads and writes as `2026-12-27T12:00:00Z`, also in JSON,
  `time.Date`, `time.DateTime` in a `time.TimeZone`, `time.Calendar`, `time.Duration`, and `time.Stopwatch` for elapsed time
- `use http` lets a program answer HTTP requests: `#[Route.get("/users/{id}")]` in front of
  `fn show_user(&$app: App, $id: i64) -> option<User>`, and `http.serve_with(&@app, port: 8080)`. The path, what follows
  the `?` and the JSON body become typed parameters, all checked before the program runs. See
  [`examples/api.card`](examples/api.card)
- Strings, literal strings in backticks, and both over several lines with `"""` or three backticks. A `$` in front allows
  code, as in `$"Hi {$name}"`, and `$$` asks for `{{ }}` instead
- Programs in several files: `mod shop` at the top of a file says which module it is in, and `use shop.Cart` brings in a name
  from another module. A module can have several files. `use text.Slug` is also needed to call methods that the trait `Slug`
  adds to a type from outside, so that a reader can see where they come from
- Names, fields and methods are private to their module unless marked `pub`, as in `pub struct Cart { pub name: str, cents: i64 }`
- Structs and enums with their methods and constants inside, generics and type inference inside functions
- Traits, named on the first line of a type as in `struct Card impl Prints, Draws { .. }`, with their methods among the others.
  `extend str impl Slug { .. }` gives a type a trait from outside, and `Draws.show($card)` says whose `show` is meant
- `struct Player impl Sortable<i64>`, with its one method, `pub fn order($self) -> i64`, lets `sort!`, `sort_by!`, `<` and functions
  with `<T: Sortable>` take its values. The type can be any that has an order, as in `Sortable<(i64, str)>`
- `fn sum<T: Int>($xs: arr<T>) -> T` takes every integer type, from `i8` to `u128`, `Float` does the same for `f32` and `f64`,
  and `Number` for all of them
- `fn show($shape: Shape) -> str` takes any type with the trait `Shape`, as a short form of `fn show<T: Shape>($shape: T) -> str`
- `Json.encode($value)` and `Json.decode<Player>($text)`, for types with `impl Codable` on their first line, which goes by the
  fields, or `impl Codable<str>`, with an `encode` and a `decode` of its own
- Attributes such as `#[Json.key("id")]` on structs, enums, fields, variants and functions. They are values of any struct or enum, so
  programs can have their own. `Json.key`, `Json.skip` and `Json.camel_case` and other cases change the keys in JSON
- `Type.of<User>()` and `Type.of($user)` give the name, the fields, the variants and the attributes of a type, and
  `$field.get<i64>($user)` reads a field
- Constants of any type, always named in capitals: `const PORTS: map<str, u16> = ["http": 80]`, also inside a
  struct or enum, as `Player.MAX_HP`
- Tuples: `(1, "a")` has the type `(i64, str)`, `$t.0` is a part, and `($n, $s) := $t` takes one apart, as do `match`,
  `for` and parameters. `(@a, @b) = (@b, @a)` swaps
- `$x is some($n)` to test one pattern, whose variables can be used after `and` and in the block of an `if` or `while`
- `.open` for `Status.open` where the enum is known, as in `$order.status = .open`, `ship($order, .sent("Oslo"))` and
  `match $status { .open => 1, .sent(_) => 2 }`
- `match` that must cover every case, `option` and `result`, and `nothing` for functions that give no value
- `try` to pass an error on, `try?` to turn it into an `option` and `try!` to stop the program
- `and`, `or` and `not` for conditions, and `if` and `match` that give a value
- `for`, `while` and `loop`, with labels such as `'outer:` for `break 'outer`, and `break 5` to give a `loop` a value
- Names such as `rename!` for functions that change a value, and `empty?` for functions that return `bool`
- Closures, `|$x| $x * 2` or `fn($x: i64) -> i64 { .. }`, and `map`, `filter`, `fold` and similar methods
- Closures passed to a call can change the variables around them; `$f: deferred fn(..)` marks one that is kept, which
  gets copies instead
- Lazy sequences: a function that uses `yield` returns a `seq<T>`
- Ranges as in Swift: `0...5` includes the 5 and `0..<5` leaves it out, in `for`, as values and in
  `match`. `0...` goes on without an end, and `match` also takes `..<0`
- `for ($i, $x) in $xs.enumerate()` to loop with the position of each item
- Default parameters, `fn get($path: str, $timeout: i64 = 30, $retries: i64 = 3)`, and named arguments,
  `get("/users", retries: 5)`
- `$` and `@` variables, pass by value, and `&` references that last for one call or loop
- Tests: `test("name") { .. }` at the top level of a file, and `assert($a == $b)`, which shows both sides when it fails.
  `assert(panics?($xs[9]))` checks that code stops with an error, and a second argument is the exact message
- Integer overflow, bad indices and missing keys stop the program with an error at the line that caused it
- `checked($a + $b)` gives an `option` instead, which is `none` if the math in it overflows. `checked { .. }` takes a block
- `unchecked { .. }` or `unchecked($a * 31)`, where integers wrap when they overflow

## What is missing

- Files, and networking other than an HTTP server: no HTTP client, HTTPS or websockets
- Dates in other forms than `2026-12-27`

## How it works

| File | Job |
| --- | --- |
| `src/lexer.rs`, `src/parser.rs` | Turn source text into a syntax tree |
| `src/load.rs` | Finds the files of the modules that a program uses |
| `src/json.rs` | Writes values as JSON and reads them |
| `src/reflect.rs` | Tells programs about their types, for `Type.of` |
| `src/check/` | Checks types, generics and references, and resolves names |
| `src/check/versions.rs` | Makes a version of a generic function for each type, where `Json.decode<T>` or a number that is a `T` needs it |
| `src/compile.rs`, `src/bytecode.rs` | Turn the checked program into bytecode |
| `src/vm.rs`, `src/builtins.rs` | Run the bytecode |
| `src/prelude.card` | `option`, `result` and the methods that take closures, written in Cardinal |
| `src/std/time.card`, `src/time.rs`, `src/zone.rs` | The module `time` |
| `src/check/routes.rs` | Works out what the functions that answer requests take and give |
| `src/std/http.card`, `src/http.rs`, `src/server.rs` | The module `http` |

## License

[MIT](LICENSE)

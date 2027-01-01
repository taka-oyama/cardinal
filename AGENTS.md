# For AI agents

Cardinal is a programming language with a Rust interpreter in `src`. Its programs look a bit like Rust, but they are not, so don't write Rust by habit. [`docs/spec.md`](docs/spec.md) says how everything works. It is long, so search it, and ask the commands below first.

## Look things up before you read files

| You want to | Run |
| --- | --- |
| See what a folder or file declares, without the code | `cardinal doc src/`, `cardinal doc src/player.card` |
| Know one type or function, also a built-in one | `cardinal doc Player.heal!`, `cardinal doc str`, `cardinal doc http.Client.get` |
| Find the definition and all uses, by meaning and not by text | `cardinal find Player.heal!`, `cardinal find heal src/` |
| Check everything, with warnings and uses of deprecated code, without running it | `cardinal check` |
| Run a program, or the tests | `cardinal file.card`, `cardinal test --quiet`, `cardinal test --only "text"` |
| Lay out the files you changed | `cardinal fmt file.card` |

Read only the lines that these point to. Before you change a function, `cardinal find` shows who calls it. After a change, run `cardinal check`, whose errors mostly say what to write instead. Don't guess the name of a built-in method: `cardinal doc arr` lists them, and for a name that does not exist it shows similar ones.

## What is not as in Rust

```
use fs

/// Shown by `cardinal doc`.
struct Card impl Ord<int> { // traits and methods are in the type, there is no `impl` block
  pub ro name: str          // `str`, `int`, `float`, `arr<int>`, `map<str, int>`
  pub(ro) value: int        // `ro` never changes, `pub(ro)` only in this module

  const MAX: int = 13

  pub fn new($name: str, $value: int = 1): self { // `:` in front of the result, not `->`
    self { name: $name, value: $value }
  }

  pub fn raise!(&@self, $by: int) { // `&@self` changes the value, and needs a `!`
    @self.value = (@self.value + $by).min(self.MAX)
  }

  pub fn order($self): int { $self.value } // for `<` and `sort!`
}

enum Move { pass, play(card: Card) }

fn points($move: Move): int {
  match $move {
    .pass => 0 // `.pass`, and `.` in every path, never `::`
    .play($card) => $card.value
  }
}

fn note($path: path): result<str, fs.Error> {
  $text := try fs.read($path) // `try`, `try?` or `try!` in front, no `?` at the end
  ok($text.trim())
}

fn main() {
  @ace := Card.new("Ace", value: 4) // `:=` makes a variable: `@` can change, `$` cannot
  $copy := @ace                     // a copy: no moves, no borrows, no lifetimes
  @ace.raise!(4)
  print($"{@ace.value} {$copy.value}")         //> 8 4
  if not (@ace < $copy) and $copy.value == 4 { // `and`, `or`, `not`
    print(points(.play(@ace)))                 //> 8
  }
  if note(p"no.txt") is err($e) { print($e.kind) } // no `if let`
  //> not_found
  for $i in 0..<2 { print($i) } // `0..<2` leaves out the 2, `0...2` has it
  //> 0
  //> 1
}

test("raise") { // next to the code
  @card := Card.new("Two")
  @card.raise!(1)
  assert(@card.value == 2)
}
```

A panic cannot be caught, so give a `result` for what can go wrong. There is no `Drop`: `defer f($x)` or `defer { .. }` runs at the end of its block, also after a `return`, a `try` or a panic. There are no macros: `print`, `panic` and `assert` are functions.

## Work on the interpreter itself

- `cargo build` makes `target/debug/cardinal`. `cargo test` runs all tests, `cargo test --test programs spec` only the examples in the spec.
- `src/front` reads the source text, `src/check` checks it, `src/vm` runs it, and `src/stdlib` has the built-in modules, mostly in Cardinal.
- A change to the language also goes into `docs/spec.md`, in the same commit. Its code blocks are run: `//>` marks the output and `//!` an error.
- A program in `tests/programs/ok` or `tests/programs/fail` tests one thing, with the same marks.
- The language is not released, so old forms need no support and no errors of their own.

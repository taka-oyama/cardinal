# The Cardinal language

This is the reference for Cardinal 0.1. It describes the language as the interpreter in this repository runs it, not how the interpreter works. The language is still changing, and a change to it should change this file too.

In the examples, `//> text` is a line that the program prints, and `//! text` is part of what it writes to standard error, mostly the error it stops with. `//= exit code 2` is its exit code, where that needs saying. Examples without a `main` function show statements that would stand in one. `cargo test` runs all of them.

1. [Programs](#1-programs)
2. [Lexical structure](#2-lexical-structure)
3. [Types](#3-types)
4. [Variables](#4-variables)
5. [Values and references](#5-values-and-references)
6. [Expressions](#6-expressions)
7. [Control flow](#7-control-flow)
8. [Patterns](#8-patterns)
9. [Functions](#9-functions)
10. [Closures](#10-closures)
11. [Structs and enums](#11-structs-and-enums)
12. [Traits and generics](#12-traits-and-generics)
13. [Errors](#13-errors)
14. [Sequences](#14-sequences)
15. [Tasks](#15-tasks)
16. [Constants](#16-constants)
17. [Modules](#17-modules)
18. [Attributes and reflection](#18-attributes-and-reflection)
19. [JSON](#19-json)
20. [Tests](#20-tests)
21. [Built-in functions and methods](#21-built-in-functions-and-methods)
22. [Grammar](#22-grammar)

## 1. Programs

A program is a file that ends in `.card`, together with the modules it uses. The whole program is checked before any of it runs, so a type error anywhere means that nothing runs.

```
fn main() {
  print("hello")   //> hello
}
```

A file holds, in this order:

1. an optional `mod` line, which says which module the file is in
2. any number of `use` lines
3. items: `fn`, `struct`, `enum`, `trait`, `extend`, `const` and `test`

Items can stand in any order and refer to each other freely.

A program starts at `main`, which takes no parameters. It returns nothing, an `int`, or a `result` with one of them, and that decides the exit code of the program:

| What happens | Exit code |
| --- | --- |
| `main` returns nothing or `ok()` | 0 |
| It returns an `int`, or `ok(..)` with one | That number, which must be from 0 to 255. Any other [stops the program](#errors-that-stop-the-program) |
| It returns `err(..)`, which is written to standard error | 1 |
| [An error stops the program](#errors-that-stop-the-program), and is written to standard error | 101 |
| The program has an error that the check finds, so it does not run | 1 |

The module [`proc`](#proc) has names for these numbers.

| Command | What it does |
| --- | --- |
| `cardinal file.card [arg ..]`, `cardinal run file.card [arg ..]` | Checks and runs a program, which can ask for the [arguments](#proc) |
| `cardinal --stacktrace file.card`, `cardinal run --stacktrace file.card` | The same, and shows a stack trace when an [error stops the program](#errors-that-stop-the-program) (also `CARDINAL_STACKTRACE=1`). Turns function inlining off by default so small helpers stay in the trace; `--no-stacktrace` turns it off |
| `cardinal --inline` / `--no-inline file.card` | Turns function inlining on or off for `run` and `test` (also `CARDINAL_INLINE=1` or `0`) |
| `cardinal check [path ..]` | Only checks files and folders, by default the current folder, and shows [warnings](#warnings) and uses of what is [deprecated](#deprecated-code) |
| `cardinal check --deny-warnings` | The same, and the exit code is 1 if there are warnings |
| `cardinal check --deny-deprecations` | The same, and the exit code is 1 if something deprecated is used |
| `cardinal test [path ..]` | Runs the [tests](#20-tests) in files and folders, by default in the current folder |
| `cardinal test --only "text"` | Runs only the tests with that text in their name |
| `cardinal test --quiet` | Shows only the tests that fail, and the totals |
| `cardinal test --stacktrace` | Shows a stack trace when a test stops with an error (also accepts `--no-stacktrace`, `--inline` and `--no-inline`) |
| `cardinal doc [path ..]` | Shows [files and folders without the code in them](#looking-things-up), by default the current folder |
| `cardinal doc name ..` | Shows what a name stands for, such as `Player.heal!` or `str.trim` |
| `cardinal doc --pub` | Leaves out what is not `pub` |
| `cardinal find name [path ..]` | Shows [where a name is declared and used](#looking-things-up) in files and folders, by default the current folder |
| `cardinal fmt [path ..]` | [Formats](#formatting) files and folders, by default the current folder |
| `cardinal fmt --check` | Changes nothing, and lists the files that would change |
| `cardinal --version`, `cardinal --help` | Shows the version, or these commands |

`cardinal check` goes through folders as [`cardinal test`](#20-tests) does. It checks each file with the modules it uses, and shows what is wrong with a file once, even if several others use it. Its exit code is 1 if there is an error. In a folder, or among several paths, a file needs no `main`. A file that is checked alone needs one, unless it has a `mod` line or tests.

### Warnings

Warnings are about code that has no effect, which is often a mistake. Only `cardinal check` shows them, and only for a program without errors. They leave its exit code at 0, unless it gets `--deny-warnings`.

```
fn main() {
  $xs := [3, 1, 2]
  $xs.sort()        // warning: `sort` gives a copy, which is not used
  $first := $xs[0]  // warning: `$first` is never used
  print($xs)        //> [3, 1, 2]
}
```

There is a warning for:

- a value that is dropped, if working it out does nothing else. That covers literals, operators, and built-in functions and methods such as `map` and `len`. A closure in the call must do nothing else either, so `$xs.map(|$x| save($x))` is fine. So are methods that end in `!`, those that may stop the program, such as `unwrap`, and calls of your own functions. Your own method only counts if the type has another one with the same name and a `!`.
- a variable or a parameter that is never read, also if it is changed. The parameters of a method from a trait and of a function with a [route](#routes) are left out, as they have to be there.
- a variable or a parameter with a `@` that never changes, as a `$` would do. This also goes for a reference, except where a trait asks for it, and in a closure.
- a [`defer`](#defer) that nothing follows in its block, as its code runs at once.
- a name from a `use` that the file does not need. A module that has a route or an `extend`, or uses one that does, is left out if this `use` is the only one for it in the file, as reading it has an effect.

`_ = value` drops a value without a warning. A name that starts with `_`, such as `$_x`, turns off those for a variable or an import, and `_` can stand in the place of a parameter or in a pattern.

### Deprecated code

The attribute `Deprecated` marks what still works but should not be used anymore. Its message says what to use instead, and is one line of text. It can be on everything that [attributes](#18-attributes-and-reflection) can be on.

```
struct Player {
  health: int

  #[Deprecated { message: "use `heal!`" }]
  fn add_health!(&@self, $n: int) { @self.heal!($n) }
  fn heal!(&@self, $n: int) { @self.health += $n }
}

fn main() {
  @ana := Player { health: 50 }
  @ana.add_health!(5)  // deprecated: `add_health!`: use `heal!`
  print(@ana.health)   //> 55
}
```

`cardinal check` shows each use. These are not warnings, as such code is not wrong: they have a count of their own, and `--deny-warnings` does not make them fail, but `--deny-deprecations` does. As with warnings, they only show for a program without errors, and not in `cardinal run` or `cardinal test`. [`cardinal doc`](#looking-things-up) shows the attribute with what it is on.

- Code that is deprecated itself can use other things that are so. That goes for everything inside a deprecated type or trait.
- `use` lines are left out, as the places where the name is used show.
- If a method of a trait is deprecated, so is the version that each type has of it.
- An operator counts as a use of the method behind it, such as `order` for `<`.
- The patterns of one `match` show each name once, where it first stands, even if several arms have it.

### Formatting

`cardinal fmt` gives source text its one style, which has no settings. It never changes what a program does, and it keeps all comments.

```cardinal
struct Player{name:str,hp:int}
fn weaken!(&@p:Player){@p.hp-=10}
```

becomes

```cardinal
struct Player { name: str, hp: int }
fn weaken!(&@p: Player) { @p.hp -= 10 }
```

- The writer breaks the lines, and `cardinal fmt` keeps the breaks, also in long lines. Only the `{` of a block goes up to the line it belongs to, and `else` to a line with only the `}` before it.
- Each block or list indents its lines by two spaces, and so does a line that goes on with the one above, such as `.map(..)`.
- There is one space around operators, after `,` and `:` and inside `{ }`, and none in ranges such as `0..<5`.
- A list whose `)`, `]`, `}` or `>` stands on a line of its own has a `,` after its last item, and other lists have none. Fields, variants and arms on lines of their own can do without any `,`, so the last one follows the one before it.
- A `;` at the end of a line goes away.
- At most one empty line stays in a row, and none right after a `{` or before a `}`.
- Comments at the ends of lines that follow each other are lined up.
- The text in strings and comments stays as it is. Only the lines of a `"""` text move along with the code around it.

It shows the names of the files that it changes. A file with an error in its syntax stays as it is, and the error is shown. The exit code is 1 if there was an error, or if `--check` found a file that would change. In folders, it goes through the same files as [`cardinal test`](#20-tests).

### Looking things up

`cardinal doc` and `cardinal find` answer questions about code without the need to read all of it. Take this file, `player.card`:

```cardinal
/// Someone who plays.
pub struct Player {
  pub name: str
  pub health: int

  /// Gives back health, up to 100.
  pub fn heal!(&@self, $amount: int) {
    @self.health = (@self.health + $amount).min(100)
  }
}

fn main() {
  @ana := Player { name: "Ana", health: 50 }
  @ana.heal!(20)
  print(@ana.health)
}
```

With files and folders, `cardinal doc` shows what they declare, with the number of each line, but not the code of functions. Tests are left out.

```text
$ cardinal doc player.card
player.card
   2  pub struct Player {
   3    pub name: str
   4    pub health: int
   7    pub fn heal!(&@self, $amount: int)
      }
  12  fn main()
```

With a name, it shows that one thing, with its [`///` comment](#comments) and its place. This works for built-in ones too.

```text
$ cardinal doc Player.heal!
player.card:7: Player.heal!
  pub fn heal!(&@self, $amount: int)

  Gives back health, up to 100.

$ cardinal doc str.repeat
built-in: str.repeat
  fn repeat($self, $times: int): str

  The text this many times, one after the other.

  "ab".repeat(3)   //> ababab
  "ab".repeat(0)   //>
```

`cardinal find` shows where a name is declared, and then each place that uses it, as `path:line:column`.

```text
$ cardinal find Player.heal!
player.card:7:10: definition: pub fn heal!(&@self, $amount: int)
player.card:14:8: $ana.heal!(20)
```

- What has a `/` in it or ends in `.card` is a path, and so are `.` and `..`. Anything else is a name, so a folder here is written as `src/`.
- A name is that of a type, a function, a constant, a module, or something in one of them: `Player`, `Player.health`, `Status.open`, `http.Client.get`. The last part is enough. `cardinal find heal` shows the `heal!` of each type on its own.
- `cardinal doc name` looks in the current folder and in what is built in.
- `cardinal find` goes by what a name means and not by its text, so it leaves out the `heal!` of other types, and those in strings and comments. A method of a trait comes with the version of each type, and an operator counts as a use of the method behind it, such as `order` for `<`.
- `cardinal doc` only needs files whose syntax is right. `cardinal find` has to check them as `cardinal check` does. For a file with an error it shows the error and says that its uses are missing.
- The exit code is 1 if nothing was found or if a file had an error. Names that are close to one that does not exist are shown.

In folders, both go through the same files as [`cardinal test`](#20-tests).

## 2. Lexical structure

Source text is UTF-8.

### Comments

`//` starts a comment that goes to the end of the line. `/*` starts one that goes to the matching `*/`, and such comments can hold others.

`///` starts a comment that says what the function, type, field, variant, constant or module below it is for. [`cardinal doc`](#looking-things-up) shows it. It can go over several lines, each with a `///`, and there is no empty line between them and what they are about. Code in it is only text, so it is neither checked nor run.

### Newlines

A newline ends a statement, and so does `;`. It also ends a [field or a variant](#11-structs-and-enums) of a type. A newline does not end a statement:

- inside `(..)` or `[..]`, or between the braces of a struct value or a [`with`](#11-structs-and-enums)
- before a line that starts with `.`, `and`, `or` or `is`
- before a line that starts with `|` in the pattern of a `match` arm
- after an operator that still needs its right side

```
$total := 1 +
  2
$name := "ana"
  .to_upper()
print($"{$name} {$total}")   //> ANA 3
```

A line that starts with `.` is new in two places. One is the next arm of a `match`, as in `.open => 1`. The other is after a statement that starts with `if`, `match`, a loop or a block, which ends with its `}`:

```
enum Status { open, closed }

fn status($n: int): Status {
  if $n > 5 { return .closed }
  .open
}

fn main() { print(status(1)) }   //> open
```

After any other line, write the enum in front of [a variant](#short-variants), as in `Status.open`. To go on from the value of a `match` that starts a statement, put it in parentheses.

A line that starts with any other operator is a new statement. Only `-` can start one, as in `-1` or `-$x`. With a space after it, as in `- $x`, it looks like the rest of a sum, so that is an error. To split a sum, end the line with the operator, or put the sum in parentheses:

```
$a := 10
$b := $a -
  3
$c := ($a
  - 3)
print($"{$b} {$c}")   //> 7 7
```

A `/* */` comment that goes over several lines counts as a newline.

### Names

A name starts with a letter or `_`, followed by letters, digits and `_`. Letters can be from any script. Variables start with `$` or `@`, as in `$name` and `@name`. [Which one](#4-variables) says whether they can change.

The name of a function or method can end in `!` or `?`, which [says something about it](#names-that-end-in--or-).

These words are reserved:

```text
and as break const continue else enum false fn for if impl in is loop
match not or return struct trait true try while yield
```

`mod`, `use`, `pub`, `ro`, `over`, `test`, `extend`, `defer`, `deferred`, `any`, `spawn`, `with` and `native` only mean something in certain places and can be names elsewhere. `native` marks a function whose code is in the interpreter, so programs cannot use it. `and`, `or` and `not` can be names of methods, as in `$a.or($b)`.

Functions cannot take the names of built-in functions, nor `some`, `none`, `ok`, `err`, `nothing` or `self`.

### Numbers

| Form | Examples |
| --- | --- |
| Decimal integer | `42`, `1_000_000` |
| Hex, binary, octal | `0xff`, `0b1010`, `0o17` |
| Decimal number | `1.5`, `1e3`, `2.5e-3` |
| With its type | `5int`, `0xffint`, `5float` |
| [dur](#durations) | `5s`, `250ms`, `0.5h` |

`_` groups digits and has no meaning. A decimal number needs a digit on both sides of the point.

An integer literal is an `int`, and a decimal literal is a `float`. An integer literal is never a decimal number: `$x: float = 1` is an error, and `1.0` or `1float` is right. Only where a type parameter with the trait [`Num`](#num) is asked for, an integer literal takes that type. A literal that does not fit its type is an error.

### Durations

A number that ends in a unit of time is a [`dur`](#dur):

```
use time.sleep

const TIMEOUT: dur = 1m + 30s

fn main() {
  sleep(0.5ms)
  print(TIMEOUT)         //> 1m 30s
  print(-90s)            //> -(1m 30s)
  print(TIMEOUT * 2)     //> 3m
  print(1.5h.to_mins())  //> 90
}
```

| Unit | |
| --- | --- |
| `ns`, `us`, `ms` | Nanoseconds, microseconds and milliseconds |
| `s`, `m`, `h` | Seconds, minutes and hours |

There is no unit for days, as a day on the calendar can have 23 or 25 hours. `24h` is always as long as it says.

A decimal is worked out exactly. What is no whole number of nanoseconds, such as `0.5ns`, is an error. A duration has one unit, so `1h30m` is written as `1h + 30m`. It has no exponent, and cannot be a pattern. For a number that is not written out, there are functions such as `dur.from_secs($n)`.

### Instants

An [`instant`](#instant) is written in quotes with `i` in front, in RFC 3339 / ISO 8601 form with `Z` for UTC or an offset. Seconds may be left out, and a single space may stand in place of `T`:

```
const LAUNCH: instant = i"2026-12-27 12:00Z"

fn main() {
  print(LAUNCH)                                  //> 2026-12-27T12:00:00Z
  print(i"2026-12-27T21:00:00.25+09:00" == LAUNCH + 250ms)   //> true
  print((LAUNCH + 90m) - LAUNCH)                 //> 1h 30m
}
```

It is checked before the program runs, works in constants and patterns, and is shown with `T`, `Z`, and 0, 3, 6 or 9 decimals for subseconds. Without `Z` or an offset, it is an error. For text that is only known when the program runs, there is [`instant.parse`](#instant).

### Characters

A `char` is written in single quotes: `'a'`, `'\n'`, `'字'`. It holds exactly one Unicode scalar value.

### Strings

There are four kinds:

| | One line | Several lines |
| --- | --- | --- |
| With escapes | `"text"` | `"""` |
| Literal, without escapes | `` `text` `` | ` ``` ` |

The escapes, in strings and in `char`s, are `\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\'`, `\{`, `\}` and `\u{1f600}`.

In a string over several lines, the text starts on the line after the opening quotes, and the closing quotes stand on a line of their own. The whitespace in front of the closing quotes is removed from every line. A line that is not empty and has less than that is an error. The last newline is not part of the text.

```
$text := """
    <p>
      hi
    </p>
    """
print($text)
//> <p>
//>   hi
//> </p>
```

A `$` in front of any kind of string lets it hold code in braces. The number of `$` is the number of braces needed around the code, which leaves shorter runs of braces as text. Without a `$`, braces are always text.

```
$name := "Ana"
print("{$name}")                    //> {$name}
print($"{$name} has {1 + 1}")       //> Ana has 2
print($$`{"name": "{{$name}}"}`)    //> {"name": "Ana"}
```

The code is one expression of any type, and is shown as `print` shows it.

### Bytes

A [`bin`](#bin) literal is written with `b` or `h` in front of double quotes:

- `b"hello"`, `b"\x89PNG\r\n\x1a\n"`: ASCII characters and the escapes `\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\'` and `\xNN` (two hex digits for one byte).
- `h"89504e47"`, `h"89 50 4e 47"`, `h"dead_beef"`: hex digits in either case, with optional spaces, tabs or `_` ignored.

Both are checked before the program runs and work in constants and patterns.

### Paths

A [`path`](#paths-1) literal is written with `p` in front of double quotes, with the same escapes as a string:

```
const PHOTOS: path = p"./photos//2026/"

fn main() {
  print(PHOTOS)                     //> photos/2026
  print(PHOTOS / "cat.png")         //> photos/2026/cat.png
}
```

It is canonicalized before the program runs and works in constants and patterns. For text that is only known when the program runs, there is [`path.new`](#paths-1).

## 3. Types

| Type | Values |
| --- | --- |
| `nothing` | Only `nothing`, what a function without a result gives |
| `bool` | `true` and `false` |
| `int` | A whole number of 64 bits with a sign, from -9,223,372,036,854,775,808 to 9,223,372,036,854,775,807 |
| `float` | A decimal number of 64 bits, as in IEEE 754 |
| `char` | One Unicode scalar value |
| `str` | Text |
| `bin` | Raw bytes, as in `b"\x89PNG"` or `h"89504e47"`. See [`bin`](#bin) |
| `uuid` | A UUID. See [`uuid`](#uuid) |
| `secret` | Text that `print` hides, such as a password. See [`secret`](#secret) |
| `regex` | A compiled regular expression, as in `/\d+/i`. See [`regex`](#regex) |
| `path` | A file system path, as in `p"photos/cat.png"`. See [`path`](#paths-1) |
| `dur` | A length of time, as in `5s` |
| `instant` | A point in time, as in `i"2026-12-27T12:00:00Z"`. See [`instant`](#instant) |
| `arr<T>` | A list of items of one type |
| `map<K, V>` | Keys with values, in the order in which the keys were added |
| `(A, B)`, `(A, B, C)`, .. | A tuple of two or more parts |
| `fn(A, B): C` | A function or closure |
| `option<T>` | `some(value)` or `none` |
| `result<T, E>` | `ok(value)` or `err(error)` |
| `seq<T>` | A lazy [sequence](#14-sequences) |
| `range<T>` | A [range](#ranges) of numbers or `char`s, as in `1...5` |
| `task<T>` | A [task](#15-tasks) that works out a `T` |
| `once<T>`, `lazy<T>` | A value that is worked out at most once. See [`once`](#oncet) and [`lazy`](#lazyt) |
| `any Shape` | A value of any type with the trait `Shape`. See [trait objects](#trait-objects-any-trait) |

Programs add their own with [`struct` and `enum`](#11-structs-and-enums). A type can contain itself, as in `enum Tree { leaf, node(Tree, Tree) }`.

Parameters, results, fields and constants always have a written type. Inside functions, types are inferred. When nothing decides a type, as in `$xs := []`, it is an error and needs an annotation: `$xs: arr<int> = []`.

`int` is the type for whole numbers. Lengths, indexes, the bytes of a `bin`, ports and exit codes are all `int`s, also where only a part of its numbers makes sense, and a number outside of that part stops the program. There are no other types for whole numbers, as smaller ones would take the same room in memory and not be faster. What needs more than 64 bits is a `bin`, such as a long [hash](#hash) or the bytes of a [`uuid`](#uuid). Where only some numbers make sense, check the range, as in `if not $age.between?(0...150) { .. }`. `float` is the only type for decimal numbers.

There are no implicit conversions between types, also not between numbers. [`as`](#conversions) converts explicitly. A function can take both number types with [`Num`](#num).

### Equality, order and keys

| Type | `==` | `<` and `sort!` | Key of a `map` |
| --- | --- | --- | --- |
| `int`, `bool`, `char`, `str`, `bin`, `uuid`, `dur`, `instant`, `path` | yes | yes | yes |
| `float` | yes | yes | no |
| `nothing`, `secret` | yes | no | no |
| `regex` | yes | no | yes |
| `arr`, tuples | if the items have it | if the items have it | if the items have it |
| `map` | if the values have it | no | no |
| Structs, enums | if all they hold have it, or with [`Eq`](#operators) | with [`Ord`](#ord) | if all they hold have it, but not with `Eq` |
| `option`, `result` | if what they hold has it | no | if what they hold has it |
| `range` | yes | no | if its numbers can be one |
| Functions, `seq`, `task`, `once`, `lazy`, `any Trait` | no | no | no |

`arr`s and tuples are ordered part by part, and a shorter `arr` comes before a longer one that starts with it. `char` and `str` go by the numbers of their characters. `false` comes before `true`. Two `map`s are equal if they have the same keys and values, in any order.

NaN is not equal to anything, itself included. So a value that holds a NaN somewhere is not equal to its own copy. `sort!` puts NaN last.

```
$a := [0.0 / 0.0]
$copy := $a
print($a == $copy)    //> false
```

Copies share their storage until one of them changes. `==` on two of them takes no time if their type can hold neither a decimal nor a type with an [`==` of its own](#operators). Otherwise it goes through all they hold.

### `str`

A `str` is UTF-8 text. It is measured in three ways:

```
$s := "e\u{301}!"                 // an `e`, a combining accent and a `!`
print($s.len())                   //> 3
print($s.byte_len())              //> 4
print($s.graphemes().count())     //> 2
```

`len` counts `char`s, `byte_len` counts bytes, and `graphemes` gives the letters that a reader sees. `slice` and loops go by `char`s. A `str` cannot be indexed with `[..]`.

### `arr`

`[1, 2, 3]` makes an `arr`. `..` in front of an item puts all items of another `arr` in its place:

```
$more := [2, 3]
print([1, ..$more, 4])   //> [1, 2, 3, 4]
```

`$xs[i]` is an item, counted from 0. The index is an `int`. One that is negative or too large stops the program, and `$xs.get(i)` gives an `option` instead. A range gives a [slice](#slices), `$xs[1...3]`.

### `map`

`["a": 1, "b": 2]` makes a `map` and `[:]` an empty one. If a key is given twice, the last value counts.

```
@ages := ["ana": 30]
@ages["bo"] = 40            // adds a key, or changes its value
@ages["ana"] += 1
print(@ages)                //> ["ana": 31, "bo": 40]
print(@ages.get("cy"))      //> none
```

Reading a missing key with `[..]` stops the program, also in `@m["x"] += 1`. Changing a value keeps the place of its key. A key that is removed and added again goes to the end.

For keys without values, the module [`ds`](#ds) has a `Set`.

### Tuples

`(1, "a")` has the type `(int, str)`. Its parts are `$t.0`, `$t.1` and so on. A tuple has at least two parts: `(1)` is just `1`, and `(1,)` is an error. Tuples have no methods and cannot implement traits.

## 4. Variables

`:=` declares a variable, and so does `=` after a written type.

```
$limit := 10
@count: int = 0
@count += 1
($low, @high) := (1, 9)   // takes a value apart
@high = $limit
print((@count, $low, @high))   //> (1, 1, 10)
```

A variable with a `$` never changes, and one with a `@` can. This is deep: with `$p`, neither `$p.name = ..` nor `$p.tags.push!(..)` is allowed.

The `$` or `@` is a part of how the variable is written everywhere, so `@count` is never read as `$count`. Parameters, patterns, loops and closures work the same way: `some(@n)` and `for @x in $xs` give a copy that can change.

So it is the variable that decides, and not the type of what is in it. Only a field that is [`ro`](#fields-that-others-cannot-change) never changes, wherever it is.

A variable lives until the end of its block. An inner block can declare the same name again, which hides the outer one. In one scope a name can only be declared once, whether with a `$` or a `@`.

The pattern on the left must fit every value of the type. `_` skips a part.

### Assignment

`=` changes a variable with a `@`, or a part of one. `+=`, `-=`, `*=`, `/=`, `%=`, `**=`, `&=`, `|=` and `^=` combine it with an operator. Several places can be assigned at once, which reads all values first:

```
@a := 1
@b := 2
(@a, @b) = (@b, @a)
print((@a, @b))   //> (2, 1)
```

The value on the right is worked out before the indices on the left. An assignment gives `nothing`.

`_ = value` works out a value and drops it.

## 5. Values and references

Assigning, passing, returning and storing all copy the value. A copy never changes when the original does:

```
struct Team { names: arr<str> }

fn main() {
  @a := Team { names: ["Ana"] }
  $b := @a
  @a.names.push!("Bo")
  print(@a.names)   //> ["Ana", "Bo"]
  print($b.names)   //> ["Ana"]
}
```

The interpreter shares the memory of copies until one of them changes, so copying a large value is cheap.

Only three types are different, as their copies stay connected on purpose: [`once`](#oncet), [`lazy`](#lazyt) and [`http.Session`](#sessions).

`&` passes a reference instead. It stands both in the parameter and in the argument:

| Parameter | Takes | The function can |
| --- | --- | --- |
| `$x: T` | a value | read it |
| `@x: T` | a value | change its own copy |
| `&@x: T` | `&@v` | change the caller's variable |

```
fn double!(&@n: int) { @n *= 2 }

fn main() {
  @xs := [1, 2]
  double!(&@xs[1])
  print(@xs)   //> [1, 4]
}
```

Whether a function takes `$x` or `@x` makes no difference to its callers. To only read a large value, take it as `$x`, which does not really copy it.

A reference points to a variable with a `@`, or to a field, part, item or map value of one. It cannot point to a temporary value or a constant.

References last for one call or one loop. They cannot be stored in a variable, a field or an `arr`, and cannot be returned, so there are no lifetimes to write.

Two rules keep them apart:

- A call cannot take two references to the same or overlapping places. `swap(&@p.x, &@p.y)` is fine and `swap(&@a, &@a)` is not. Where this depends on an index, it is checked when the call runs.
- While a `for &@x in &@xs` loop runs, its body cannot use `@xs` other than through `@x`.

For the receiver of a method, the `&` is not written: `@xs.push!(3)` passes `@xs` by reference if the method asks for it, and every method taking `&@self` must end in `!`.

## 6. Expressions

Operands and arguments are worked out from left to right.

### Precedence

From loosest to tightest:

| Operators | Notes |
| --- | --- |
| `or` | Only runs its right side if the left is `false` |
| `and` | Only runs its right side if the left is `true` |
| `not` | Covers a whole comparison: `not $a == $b` is `not ($a == $b)` |
| `==` `!=` `<` `<=` `>` `>=` `is` | Cannot be chained |
| `...` `..<` | Ranges |
| `\|` | |
| `^` | |
| `&` | |
| `<<` `>>` | |
| `+` `-` | |
| `*` `/` `%` | |
| `**` | Groups to the right: `2 ** 3 ** 2` is `512` |
| `-x` | Cannot stand directly on the left of `**`; write `-($a ** $b)` or `(-$a) ** $b` |
| `as` `with` | |
| `try` `try?` `try!` | |
| `f(..)` `.name` `[..]` | |

Binary operators group to the left, except `**` which groups to the right. As `as` and method calls bind tighter than `-`, `-2.pow(2)` is `-4`, and `-1 as char` is an error, as it negates a `char`.

### Arithmetic

`+`, `-`, `*`, `/`, `%` and `**` take two numbers of the same type. `+` also joins two `str`s. Structs and enums can have these [operators](#operators) too.

Integer division drops the fraction, and `%` has the sign of the left side:

```
print((7 / 2, -7 / 2, -7 % 3))   //> (3, -3, -1)
```

Integer math only wraps in an [`unchecked`](#unchecked). A result that does not fit its type stops the program, and so does a division by zero or a negative integer exponent in `**`:

```
$x := int.MAX
print($x + 1)   //! the result does not fit in `int`
```

Decimal math follows IEEE 754, and gives `inf` and `NaN` rather than an error.

`&`, `|`, `^`, `<<` and `>>` take `int`s. `<<` drops the bits that do not fit, and `>>` keeps the sign. A shift by a negative number, or by 64 bits or more, stops the program.

### `checked`

`checked(..)` gives an `option`: `none` if math in it overflows, and otherwise `some` with the value. `checked { .. }` does the same for a block.

```
fn total($prices: arr<int>): option<int> {
  checked {
    @sum := 0
    for $p in $prices { @sum += $p }
    @sum
  }
}

fn main() {
  print(total([1, 2]))         //> some(3)
  print(total([int.MAX, 1]))   //> none
}
```

It covers `+`, `-`, `*`, `/`, `**`, negation, `as`, `abs` and `pow` that are written inside it. `%` never overflows. It does not cover:

- math in functions and closures, even if they are called or written inside it
- other errors, such as a division by zero, a negative integer exponent, or a bad index, which still stop the program

What the code changed before the overflow stays changed. A `checked` without any math that could overflow is an error.

### `unchecked`

`unchecked(..)` and `unchecked { .. }` make integer math wrap instead: bits that do not fit are dropped. They give the value itself, not an `option`.

```
print(unchecked(int.MAX + 1))   //> -9223372036854775808
@hash := 5381
unchecked { for $c in "cardinal language" { @hash = @hash * 33 + $c as int } }
print(@hash)                    //> -5620226210229417945
```

It covers `+`, `-`, `*`, `/`, `**`, negation, `pow` and `abs` of `int`s. Unlike `checked`, it also covers closures written inside it. It does not cover functions that are called. A division by zero, a negative integer exponent, and a decimal number that does not fit in an `as`, still stop the program.

If a `checked` and an `unchecked` are inside each other, the inner one counts. An `unchecked` without any math that could overflow is an error. Neither can be used in a constant.

### Conversions

`value as type` converts between `int` and `float`, and between `int` and `char`. A value that does not fit stops the program.

| From | To | How |
| --- | --- | --- |
| `int` | `float` | Rounds to the nearest |
| `float` | `int` | Drops the fraction, and the rest must fit |
| `char` | `int` | The number of the character |
| `int` | `char` | Must be the number of a character |

```
print((3.99 as int, 'a' as int, 98 as char))   //> (3, 97, 'b')
print(1e19 as int)                             //! 1e19 does not fit in `int`
```

To turn a value into text, put it in a string: `$"{$n}"`. To read text, use [`parse`](#str-1).

### `is`

`value is pattern` tells whether a value fits a [pattern](#8-patterns). It gives a `bool` and works wherever one does.

```
$found := some(5)
if $found is some($n) and $n > 3 { print($n) }   //> 5
print(not $found is none)                        //> true
```

The variables of the pattern can be used after a following `and`, and in the block of the `if` or `while` whose condition it is. In the guard of a `match` arm, they can be used in the rest of the arm. They cannot be used in an `else` or afterwards.

A pattern that fits every value is an error here. To compare with a variable, use `==`.

### Blocks

`{ .. }` runs its statements and gives the value of the last one, if that is an expression, and otherwise `nothing`. Variables declared in it end with it.

A `result` or a `seq` that a statement gives and nothing uses is an error. Handle it, or write `_ = ..`. Other unused values are dropped.

## 7. Control flow

Conditions are `bool`. No other type counts as true or false.

### `if`

```
$score := 72
$grade := if $score >= 90 { "A" } else if $score >= 70 { "B" } else { "C" }
print($grade)   //> B
```

If its value is used, an `if` needs an `else`, and all branches have the same type. There is no `? :`.

### `match`

`match` runs the first arm whose pattern fits. Arms are separated by commas or newlines, and can have a guard after `if`.

```
$n := -3
print(match $n {
  0 => "zero",
  $x if $x % 2 == 0 => "even",
  1... | ...-1 => "odd",
  _ => "never",
})   //> odd
```

The arms must cover every value, which is checked before the program runs. Arms with a guard do not count towards that, nor do [constants](#8-patterns). Ranges that together cover every `int` need no `_`.

### Loops

| Form | Runs |
| --- | --- |
| `loop { .. }` | Until a `break` |
| `while condition { .. }` | As long as the condition holds |
| `for pattern in value { .. }` | Once for each item |

`for` takes an `arr`, a `map`, a `str` (which gives `char`s), a `bin` (which gives `int`s), a [range](#ranges), a `seq` or a type with [`Iter`](#iter):

```
for $x in ["a", "b"] { print($x) }
//> a
//> b
for ($key, $value) in ["one": 1] { print($"{$key} {$value}") }   //> one 1
for ($i, $c) in "hé".to_seq().enumerate() { print($"{$i}{$c}") }
//> 0h
//> 1é
for $i in 0..<2 { print($i) }
//> 0
//> 1
```

This goes through the value as it was when the loop started. With `&` on both sides, the loop goes through the items of an `arr` or a `map` by reference, so the body can change them. For a `map`, only the value can be a reference:

```
@xs := [1, 2]
for &@x in &@xs { @x *= 10 }
print(@xs)   //> [10, 20]
@ages := ["ana": 30]
for ($name, &@age) in &@ages { @age += 1 }
print(@ages)   //> ["ana": 31]
```

`break` ends the innermost loop and `continue` goes on with its next round. A label names a loop around them:

```
'rows: for $a in 1...3 {
  for $b in 1...3 {
    if $b == 2 { continue 'rows }
    if $a == 3 { break 'rows }
    print($"{$a} {$b}")
  }
}
//> 1 1
//> 2 1
```

`break value` gives a `loop` its value. `while` and `for` give `nothing`, as they can end without a `break`.

```
@n := 1
$power := loop {
  @n *= 2
  if @n > 100 { break @n }
}
print($power)   //> 128
```

`return`, `break` and `continue` are expressions that never finish, so they fit wherever a value of any type is expected.

### `defer`

`defer` in front of a call or a block runs it at the end of the block that it stands in, however that ends: normally, with `return`, `break` or `continue`, or with a `try` that fails. So what cleans up stands next to what it cleans up after:

```
use fs

fn build($text: str): result<str, fs.Error> {
  $folder := p"/tmp/cardinal-build"
  try fs.make_dir($folder)
  defer fs.remove_dir($folder, all: true)

  try fs.write($folder / "a.txt", $text)      // if this fails, the folder is removed too
  fs.read($folder / "a.txt")
}

fn main() {
  print(build("hi"))                          //> ok("hi")
  print(fs.exists?(p"/tmp/cardinal-build"))   //> false
}
```

It also runs if an [error stops the program](#errors-that-stop-the-program), such as a `panic`, or if its task is [cancelled](#cancelling-a-task). Only ending the program from outside skips it, as Ctrl+C does in a program that does not [ask for it](#stopping-cleanly).

Several of them run in reverse order, the last one first. One that the block has not reached does not run:

```
fn steps($stop: bool): str {
  defer print("first")
  if $stop { return "stopped" }
  defer {
    print("second, line 1")
    print("second, line 2")
  }
  "done"
}

fn main() {
  print(steps(false))
  //> second, line 1
  //> second, line 2
  //> first
  //> done
  print(steps(true))
  //> first
  //> stopped
}
```

- All of it is worked out when it runs, also the arguments of the call. So it sees what the variables hold by then, and it can change them. The value of the block, or that of the `return`, is worked out before that.
- It belongs to the innermost block. In an `if`, it runs at the end of the `if`, and in a loop at the end of each round.
- `defer f($x)` drops what `f` gives, also a `result`. In a block, a `result` needs `_ = ..` or a `match`, as [everywhere](#blocks). An assignment, such as `defer @open -= 1`, needs no block either.
- `return`, `try`, `yield`, and a `break` or `continue` for a loop around it cannot stand in it, as its block is already ending. A function that uses `yield` cannot use `defer`, as the loop over its `seq` can end before it does.
- If an error stops its code, those that are left still run. The program stops with the first error, and shows the others below it.
- The tasks that the function starts after a `defer` in the same block [end before it runs](#who-waits-for-a-task).

```
fn count(): int {
  @n := 1
  defer print($"n is {@n}")
  defer @n = 10
  @n + 1
}

fn main() {
  print(count())
  //> n is 10
  //> 2
}
```

`defer(..)` calls a function with the name `defer`.

## 8. Patterns

Patterns stand in `match`, after `is`, on the left of `:=`, in `for` and in parameters.

| Pattern | Fits |
| --- | --- |
| `_` | Everything |
| `$x` | Everything, and declares the variable with a copy |
| `5`, `-5`, `'a'`, `"text"`, `true` | That value |
| `b"GIF"`, `h"4749"`, `i"2026-12-27 12:00Z"` | That [`bin`](#bytes) or [`instant`](#instants) |
| `/\d+/`, `/hi/i` | A `str` that matches that [`regex`](#regex) (or a `regex` equal to it) |
| `LIMIT`, `Status.NOT_FOUND` | What equals that [constant](#16-constants) (a `regex` constant also matches a `str`) |
| `1...5`, `1..<5` | A range of `int`s, `char`s or `float`s |
| `5...`, `...5`, `..<5` | A range that is open at one end |
| `(p, q)` | A tuple whose parts fit |
| `.name`, `.name(p, q)` | A variant whose values fit (keywords work after `.`, as in `.struct` or `.fn(..)`) |
| `.name(x: p)` | A variant whose [fields with these names](#fields-with-names) fit |
| `Shape.name(p)` | The same, with the enum written out |
| `some(p)`, `none`, `ok(p)`, `err(p)` | Built-in `option` and `result` variants need no `.` |
| `p \| q` | Either one. These cannot declare variables |

A decimal number alone cannot be a pattern, so use a range or a guard. A duration such as `5s` needs a constant or a guard. The ends of a range are written out here, and cannot be constants. For others, [`between?`](#ranges) checks a number, as in `$x.between?($lo...$hi)`. Structs have no patterns of their own, only constants. The type of the value is known, so the enum in front of a variant can always be left out by writing `.name`:

```
enum Shape { circle(float), rect(float, float), empty }

fn area($s: Shape): float {
  match $s {
    .circle($r) => 3.14 * $r * $r,
    .rect($w, $h) => $w * $h,
    .empty => 0.0,
  }
}

fn main() {
  print(area(Shape.rect(2.0, 5.0)))   //> 10.0
}
```

A constant works as a pattern wherever another value does, also inside `some(..)` or a tuple:

```
use http

const LIMIT: int = 400 + 29

struct Point {
  x: int, y: int

  const ORIGIN: self = self { x: 0, y: 0 }
}

fn describe($status: int): str {
  match $status {
    http.Status.OK | http.Status.CREATED => "fine"
    LIMIT => "too many"
    _ => "other"
  }
}

fn main() {
  print(describe(201))                          //> fine
  print(describe(429))                          //> too many
  print(Point { x: 0, y: 0 } is Point.ORIGIN)   //> true
}
```

- It is written as elsewhere, so one of a type has the type in front. If a variant of the value's enum has the same name, that goes first.
- It must have the type of the value, and nothing is converted.
- It does not count towards covering every value, so a `match` stays right when the constant changes. With `const ON: bool = true`, the arms `ON` and `false` still need one for `true`, or a `_`.
- A constant that is or holds a decimal number cannot be a pattern, nor can one with an [`==` of its own](#operators). A guard compares with those, as in `$x if $x == HALF`.

In `:=`, `for` and parameters the pattern must fit every value of its type.

## 9. Functions

```
fn add($a: int, $b: int): int { $a + $b }

fn greet($name: str) { print($"hi {$name}") }

fn sum(($a, $b): (int, int)): int { $a + $b }   // takes a tuple apart

fn main() {
  greet("Ana")          //> hi Ana
  print(add(1, 2))      //> 3
  print(sum((3, 4)))    //> 7
}
```

The value of the body is the result, and `return` leaves early. The type of the result stands after a `:`, as every type does. Without one, a function returns `nothing`.

The type of a parameter is always written, and a parameter can be [a value or a reference](#5-values-and-references). There are no overloads.

A function is a value too, of a type such as `fn(int, int): int`. Those of the standard modules are too, such as `math.sin`. Other built-in functions, methods, and functions of a type are not, so wrap them in a closure: `|$x| print($x)`. The type of a function that takes references names them without a variable: `fn(&@Player)`, `fn(&@arr<int>): int`.

Calls that are nested too deeply stop the program with a stack overflow error. So does showing, comparing or looking up a value that is nested millions of levels deep, but a linked list whose next node comes last can be compared at any length.

### Defaults and named arguments

A parameter can have a default, which it gets if a call leaves it out:

```
fn get($path: str, $timeout: int = 30, $retries: int = 3): str {
  $"{$path}, {$timeout} s, {$retries} times"
}

fn slice($text: str, $from: int = 0, $to: int = $text.len()): str {
  $text.slice($from, $to)
}

fn main() {
  print(get("/users"))                         //> /users, 30 s, 3 times
  print(get("/users", 10))                     //> /users, 10 s, 3 times
  print(get("/users", retries: 5))             //> /users, 30 s, 5 times
  print(get(retries: 5, path: "/", timeout: 1))   //> /, 1 s, 5 times
  print(slice("cardinal", to: 4))              //> card
}
```

- A default is worked out again for every call that leaves the argument out, so `$items: arr<str> = []` starts empty each time. It can use the parameters before its own, and `$self`. In a function that uses `yield`, it is worked out when the `seq` starts to run.
- The parameters with a default come last. One that takes a reference cannot have a default.
- `return`, `try` and `yield` cannot leave the function from a default.

An argument is named after its parameter, without the `$` or `@`. Any parameter can be named, with a default or without, and a reference is given as in `target: &@list`.

- Arguments without a name come first, in the order of the parameters. Those with a name follow in any order.
- Arguments are worked out in the order in which they are written, and then the defaults in the order of the parameters.
- Functions and methods that the program declares have names for their arguments, and so do those of the standard modules (`ds`, `env`, `fs`, `hash`, `math`, `os`, `proc`, `rand`, [`time`](#time) and [`http`](#http)) and of `dur`, `instant`, `regex`, `once`, `lazy` and `Json.Value`. So do variants whose [fields have names](#fields-with-names), and [`join`](#arrt). `print` and `eprint` have only the name `newline` for their second one, and [`pad_start` and `pad_end`](#str-1) only `fill`. Other built-in functions and functions in a variable have none.

A function in a variable takes all its arguments, as its type does not tell the defaults. The parameters of a closure cannot have defaults.

The defaults of a trait's method are written in the trait, and [every type gets them](#12-traits-and-generics).

### Names that end in `!` or `?`

| Name | Meaning | Checked |
| --- | --- | --- |
| `sort!` | Changes something it is given | It must have a `&@` parameter, and every method taking `&@self` must end in `!` |
| `empty?` | Answers a question | It must return `bool` |

The mark is part of the name and is written in calls as well. For free functions, `!` is optional: a function that takes a `&@` parameter may leave out the `!`. For methods taking `&@self`, `!` is required.

## 10. Closures

A closure is a function without a name. It has a short and a full form:

```
$double := fn($x: int): int { $x * 2 }
$triple := |$x: int| $x * 3
print(($double(2), $triple(2)))                       //> (4, 6)
print([1, 2].map(|$x| $x + 1))                        //> [2, 3]
print([(1, "a")].map(|($n, $s)| $"{$s}{$n}"))         //> ["a1"]
```

The short form infers its types, or takes them after a `:`. `|| ..` has no parameters. With a type for its result, as in `|$x|: int { .. }`, its body must be a block. `return` and `try` leave the closure, not the function around it.

A function in a field needs parentheses to be called: `($route.handler)("x")`.

A closure cannot call itself, as its variable does not exist yet inside it.

### Immediate and deferred

What a closure can do with the variables around it depends on where it goes.

- **Immediate.** Passed straight to a parameter of a type `fn(..)`, it only runs during that call. It uses the variables themselves and can change them.
- **Deferred.** In all other places, and always if it uses `yield`, it may run later. It gets its own copy of the variables when it is made, and cannot change them.

```
fn each($xs: arr<int>, $f: fn(int)) { for $x in $xs { $f($x) } }

fn main() {
  @sum := 0
  each([1, 2, 3], |$x| @sum += $x)
  print(@sum)         //> 6

  $show := || @sum    // a copy
  @sum = 100
  print($show())      //> 6
}
```

A function that receives an immediate closure can only call it or pass it on in the same way. To store or return it, or to use it in a `seq`, the parameter is marked `deferred`:

```
fn twice($f: deferred fn(int): int): fn(int): int { |$x| $f($f($x)) }

fn main() {
  print(twice(|$x| $x * 3)(2))   //> 18
}
```

Only parameters can be marked. Functions in variables, fields, `arr`s and results are always deferred.

In one call, an immediate closure and a reference cannot use the same variable if one of them changes it. This also goes for two such closures, and for a receiver that the method takes by reference. An argument or a receiver that is passed by value is copied before the closure runs, so it can be the same variable.

An argument that comes after the closure cannot change a variable that the closure uses either. What comes before it can, such as the receiver in `@xs.pop!().map(|$x| $x + @xs.len())`:

```
fn beside($f: fn(): int, $n: int): (int, int) { ($f(), $n) }
fn next!(&@i: int): int { @i += 1; @i }

fn main() {
  @i := 1
  print(beside(|| @i, next!(&@i)))   //! a closure in this call uses the same variable as another argument
}
```

## 11. Structs and enums

```
struct Player {
  name: str
  hp: int

  const MAX_HP: int = 100

  fn new($name: str): self { self { name: $name, hp: self.MAX_HP } }
  fn hurt!(&@self, $by: int) { @self.hp -= $by }
  fn dead?($self): bool { $self.hp <= 0 }
}

enum Event { quit, moved(int, int), said(str) }

fn main() {
  @ana := Player.new("Ana")
  @ana.hurt!(30)
  print(@ana)                  //> Player { name: "Ana", hp: 70 }
  print(@ana.dead?())          //> false
  print(Event.moved(1, 2))     //> moved(1, 2)
}
```

To make a copy of a struct with some fields changed, use `with`:

```
struct Config { host: str, port: int }

fn main() {
  $base := Config { host: "localhost", port: 8080 }
  $prod := $base with { port: 443 }
  print(($base.port, $prod.port))   //> (8080, 443)
}
```

`with` can set any field, wherever all fields of the struct are visible.

A struct value names all fields, in any order. In the condition of an `if` or `while`, the value of a `match` and what a `for` goes through, it needs parentheses around it, as the `{` would start the block.

A variant holds any number of values, which can [have names](#fields-with-names). It is made with its enum in front, as in `Event.quit`, or [without it](#short-variants) where the enum is known. Only `some`, `none`, `ok` and `err` need neither the enum nor a `.`.

The end of the line ends a field or a variant. Several on one line have a `,` between them:

```
struct Point { x: float, y: float }

enum Shape {
  circle(Point, float)
  square, triangle
}

fn main() {
  print(Shape.circle(Point { x: 0.0, y: 1.5 }, 2.0))   //> circle(Point { x: 0.0, y: 1.5 }, 2.0)
}
```

A `,` at the end of the line is allowed too. The parts of a value, as in `Point { x: 0.0, y: 1.5 }`, always have a `,` between them.

The methods and [constants](#16-constants) of a type stand inside of it, after all of its fields or variants, and have no `,` after them. In a type, a `trait` or an `extend`:

- `self` is the type, as in `fn copy($self): self`, `self { .. }`, `self.MAX_HP` and the field `replies: arr<self>`
- `$self` is the value, as the first parameter of a method. With `&@self` the method changes it, and with `@self` only its own copy

A function without a `self` parameter is called on the type, `Player.new("Ana")`, and one with it on a value, `$ana.dead?()`.

This is the only place for them. The first line of a type can name [traits](#12-traits-and-generics), and only through a trait can a type [get methods from outside](#extend).

### Fields that others cannot change

In a `@` variable, all fields can change. Two words in front of a field say otherwise:

| Field | Who reads it | Who changes it |
| --- | --- | --- |
| `name: str` | its module | its module |
| `pub name: str` | everyone | everyone |
| `pub(ro) balance: int` | everyone | its module |
| `ro id: int`, `pub ro id: int` | its module, or everyone | nobody |

```
// bank.card
mod bank

pub struct Account {
  pub ro id: int
  pub(ro) balance: int
  pub owner: str

  pub fn new($id: int, $owner: str): self { self { id: $id, balance: 0, owner: $owner } }
  pub fn pay_in!(&@self, $cents: int) { @self.balance += $cents }
}

// main.card
use bank.Account

fn main() {
  @a := Account.new(7, "Ana")
  @a.owner = "Bea"
  @a.pay_in!(500)
  print($"{@a.id} {@a.owner} {@a.balance}")   //> 7 Bea 500

  @a = Account.new(8, "Cleo")   // another value in the same variable
  print(@a.id)                  //> 8
}
```

Both are deep, so with `ro tags: arr<str>`, `@user.tags.push!("x")` is an error too, and so is `&@user.tags`.

- **`ro`** keeps the field as it was made, also in the methods of the type. Only the whole value can be replaced, as with `@user = $other` or `@user = @user with { id: 7 }`.
- **`pub(ro)`** is for what only the type should decide on, such as a balance or a list that stays sorted. Other modules cannot set it in `Account { .. }` or `with` either, so only the module itself makes such a struct. With `with`, they can still set its other fields.

Both can go together: nobody changes a `pub(ro) ro id: int`, and other modules cannot set it in a copy.

```
struct User { ro id: int, name: str }

fn main() {
  @user := User { id: 1, name: "Ana" }
  @user.name = "Bea"
  @user.id = 2         //! cannot change the field `id` of `User`, which is `ro`
}
```

### Fields with names

A variant can name what it holds, and give defaults:

```
enum Block {
  card(title: str, page: int = 1)
  divider
}

fn main() {
  print(Block.card(title: "Intro", page: 3))   //> card(title: "Intro", page: 3)
  print(Block.card("Intro"))                   //> card(title: "Intro", page: 1)
}
```

It names all of its fields or none. Making one follows the rules for [defaults and named arguments](#defaults-and-named-arguments), and a default uses the fields before its own with a `$`, as in `rect(width: float, height: float = $width)`. A [constant](#16-constants) can only leave out a field whose default could be a constant itself.

A pattern goes by position or by name:

```
enum Move { step(x: int, y: int), jump(height: int), stay }

fn describe($m: Move): str {
  match $m {
    .step(x: 0, y: 0) => "nowhere"
    .step(y: 0) => "sideways"
    .step($x, $y) if $x == $y => $"diagonal, {$x}"
    .step($x, $y) => $"by {$x} and {$y}"
    .jump(height: 1...3) => "a small jump"
    .jump => "a jump"
    .stay => "no move"
  }
}

fn main() {
  print(describe(.step(2, 0)))     //> sideways
  print(describe(.step(2, 2)))     //> diagonal, 2
  print(describe(.jump(5)))        //> a jump

  $m := Move.step(3, 4)
  if $m is .step(x: $x) { print($x) }    //> 3
}
```

- By position, as in `.step($x, $y)`, it has a pattern for every field.
- By name, as in `.step(y: 0)`, it has them in any order and can leave fields out. Those can hold anything. Without any fields, `.jump` fits every `jump`.

There is no `$m.x`, as `$m` may be another variant.

### Short variants

Where a value of an enum is expected, `.name` stands for its variant:

```
enum Status { open, sent(str), closed }

struct Order { id: int, status: Status }

fn next($s: Status): Status {
  match $s {
    .open => .sent("Oslo")
    .sent(_) | .closed => .closed
  }
}

fn main() {
  @order := Order { id: 1, status: .open }
  print(next(@order.status))         //> sent("Oslo")
  @order.status = .closed
  print(@order.status == .open)      //> false

  $steps: arr<Status> = [.open, .sent("Rome")]
  print($steps)                      //> [open, sent("Rome")]
}
```

The enum is known from:

- the type that is written for a variable, field, parameter, constant or result
- the variable or field that is assigned to
- the other side of `==` or `!=`
- the items or branches before it, as in `[Status.open, .closed]`

It is also known inside `some(..)`, lists and other values whose type is known. It is not in `$s := .open`, nor for a parameter of type `T` that nothing else decides, so the enum has to be written there:

```
enum Status { open, closed }

fn main() {
  $s := .open   //! the enum of `.open` is not known here
}
```

Only variants can be this short, not constants or functions of the type. `.some(5)` and `.none` work too. The enum itself does not have to be named in the file, so a program can write `order.ship(.fast)` with only `use order`.

### Enums backed by values

An enum can give each of its variants a value, such as the number that a database or another program uses for it. The type of the values stands after the name, and is `str` or `int`:

```
enum Status: int {
  ok = 200
  not_found = 404

  fn failed?($self): bool { $self.value() >= 400 }
}

enum Color: str { red = "r", blue = "b" }

fn main() {
  $status := Status.not_found
  print($status)                         //> not_found
  print($status.value())                 //> 404
  print($status.failed?())               //> true
  print(Status.from(200))                //> some(ok)
  print(Status.from(999))                //> none
  print(Color.from("b") == some(.blue))  //> true
}
```

- `value()` gives the value of a variant. `from(..)` is called on the type and gives an `option` with the variant for a value.
- Every variant has a value of its own, which is a literal or a constant that is one. No two can have the same.
- The variants cannot hold anything, as `card(str)` does in other enums.
- The type can have traits after it, as in `enum Status: int impl Codec`, which makes [JSON](#19-json) use the values.

A variant is never turned into its value, or the other way round, unless the program says so:

```
enum Status: int { ok = 200, not_found = 404 }

fn main() {
  $status := Status.ok
  print($status == 200)   //! expected `Status`, found `int`
}
```

Write `$status == .ok` or `$status.value() == 200` there. Where the value of a variant is text, the error names the variant to write.

## 12. Traits and generics

A trait lists methods. It can give them a body as a default, which a type can [replace](#over). A struct or enum names its traits on its first line, after `impl` and with a `,` between them. Their methods stand among its others:

```
trait Shape {
  fn area($self): float
  fn describe($self): str { $"area {$self.area()}" }
}

struct Square impl Shape {
  side: float

  fn new($side: float): self { self { side: $side } }
  fn area($self): float { $self.side * $self.side }
}

fn largest<T: Shape>($shapes: arr<T>): float {
  $shapes.fold(0.0, |$max, $s| $max.max($s.area()))
}

fn main() {
  $squares := [Square.new(1.0), Square.new(2.0)]
  print(largest($squares))         //> 4.0
  print($squares[0].describe())    //> area 1.0
}
```

A method with the name of one in a trait of the type is for that trait, and must have the same parameters and result. If several traits of the type have a method of this name, it is for all of them. A method that is missing is an error, unless the trait has a body for it. It can be used wherever the trait can. So if the trait is `pub` or a built-in one such as [`Ord`](#ord), the method needs a `pub` too, also in an [`extend`](#extend). For a trait that is not `pub`, a method in the type can still have a `pub` of its own, and one in an `extend` cannot.

A default of a parameter is written in the trait, and the type leaves it out. A call names the arguments as the trait does, or the first of several:

```
trait Shape {
  fn draw($self, $scale: float = 1.0): str
}

struct Square impl Shape {
  side: float

  fn draw($self, $scale: float): str { $"a square of {$self.side * $scale}" }
}

fn main() {
  print(Square { side: 2.0 }.draw())              //> a square of 2.0
  print(Square { side: 2.0 }.draw(scale: 1.5))    //> a square of 3.0
}
```

Every method of a trait takes `self`. A trait has no type parameters, but its methods can have some. By itself it is not a type, but it can stand for one [in a parameter](#traits-as-the-type-of-a-parameter), and [`any Shape`](#trait-objects-any-trait) is a type for values of all types that have it. A type can implement a trait once.

### `over`

A method that replaces the default of a trait is marked `over`, after its `pub` if it has one:

```
trait Shape {
  fn area($self): float
  fn describe($self): str { "a shape" }
}

struct Circle impl Shape {
  radius: float

  fn area($self): float { 3.14 * $self.radius * $self.radius }
  over fn describe($self): str { "a circle" }
}

fn main() {
  print(Circle { radius: 1.0 }.describe())    //> a circle
}
```

Leaving it out is an error, and so is an `over` on a method that replaces nothing. So a wrong name does not go unnoticed:

```
trait Shape {
  fn describe($self): str { "a shape" }
}

struct Circle impl Shape {
  over fn descrbe($self): str { "a circle" }    //! no trait of `Circle` has a method `descrbe` to replace
}

fn main() {}
```

A method without a default in the trait, such as `area`, has no `over`. A method for several traits has one if any of them has a default for it. The same holds in an [`extend`](#extend) and for the traits of built-in modules, such as [`Generator`](#rand).

### `extend`

`extend` gives a type a trait from outside:

```
trait Shape {
  fn area($self): float
}

extend float impl Shape {
  fn area($self): float { $self * $self }
}

fn main() {
  print(2.0.area())    //> 4.0
}
```

It is for types that cannot name the trait themselves: those of other modules and the built-in ones, including `option` and `result`, but not tuples, functions or `nothing`. For a type of the same module, it is for [generic types](#type-parameters) whose trait needs more than the type does, and for [several versions of a method](#several-versions-of-a-method).

An `extend` always names a trait, or several with a `,` between them. It holds their methods and no others, and no fields or variants. The `{}` can be left out if the traits have a body for each method:

```
trait Greets {
  fn hello($self): str { $"hello from {$self}" }
}

extend int impl Greets

fn main() {
  print(7.hello())    //> hello from 7
}
```

It can hold constants too, used as `self.LIMIT` or with the type in front. Only its own module sees them, so they have no `pub`:

```
trait Short {
  fn short($self): str
}

extend str impl Short {
  const LIMIT: int = 5
  fn short($self): str { $self.slice(0, $self.len().min(self.LIMIT)) }
}

fn main() {
  print("Cardinal".short())    //> Cardi
  print(str.LIMIT)             //> 5
}
```

Nothing in a type shows what an `extend` adds. So a file can only call such a method if it names the trait in a `use`, or is in the same module as the trait:

```
// text.card
mod text

pub trait Slug { fn slug($self): str }

extend str impl Slug {
  pub fn slug($self): str { $self.to_lower().replace(" ", "-") }
}

// main.card
use text.Slug

fn main() {
  print("Hello World".slug())    //> hello-world
}
```

Without that `use`, the error says which one to add. No `use` is needed for a trait on the first line of the type, for one that a type parameter has as its bound, or for `Ord`, `Codec`, `Iter` and the traits for [operators](#operators).

### Several versions of a method

If two traits each need their own version of a method, one of them goes in an `extend`. A call then says whose it means, with the trait in front and the value as the first argument:

```
trait Prints { fn show($self): str }
trait Draws { fn show($self): str }

struct Card impl Prints {
  title: str

  fn show($self): str { $self.title }
}

extend Card impl Draws {
  fn show($self): str { $"[ {$self.title} ]" }
}

fn main() {
  $card := Card { title: "Ace" }
  print(Prints.show($card))    //> Ace
  print(Draws.show($card))     //> [ Ace ]
}
```

`$card.show()` is an error where both can be called:

```
trait Prints { fn show($self): str { "printed" } }
trait Draws { fn show($self): str { "drawn" } }

struct Card impl Prints, Draws { title: str }

fn main() {
  print(Card { title: "Ace" }.show())   //! more than one trait gives `Card` a method `show`
}
```

This form works for every method of a trait. A method that takes `&@self` needs the `&` here, as in `Grows.grow!(&@plant)`.

A method of the type itself that is for none of its traits goes first: `$card.show()` calls it, whatever an `extend` adds.

### Type parameters

Functions, structs, enums and `extend`s can have type parameters, with bounds after a `:` that are joined with `+`. The methods of a type can use its parameters:

```
struct Stack<T> {
  items: arr<T>

  fn new(): self { self { items: [] } }
  fn push!(&@self, $x: T) { @self.items.push!($x) }
}

fn index<K: Hash, V>($pairs: arr<(K, V)>): map<K, V> {
  @out: map<K, V> = [:]
  for ($k, $v) in $pairs { @out[$k] = $v }
  @out
}

fn main() {
  @s := Stack.new()
  @s.push!("a")
  print(@s)                             //> Stack { items: ["a"] }
  print(index([(1, "a"), (2, "b")]))    //> [1: "a", 2: "b"]
}
```

Type arguments are inferred, or written in the call: `index<int, str>(..)`.

Generic code is checked once, and can only do what its bounds allow. The bounds of a type, as in `struct Bag<T: Hash>`, hold in all of its methods. What needs more than them is a function of its own, `fn largest<T: Ord>($stack: Stack<T>)`, or an `extend`. Besides traits, these can be bounds:

| Bound | Allows |
| --- | --- |
| `Eq` | `==` and `!=`, and `contains?` |
| `Hash` | Use as the key of a `map`, and `==` |
| `Ord` | `<` and the like, `sort`, `sort!`, and `==` |
| `Codec` | `Json.encode` and `Json.decode` |
| `Iter<T>` | `for`, and the methods of [`Iter`](#iter) for items of type `T` |
| `Add`, `Sub`, `Mul`, `Div`, `Rem`, `Pow`, `Neg` | The [operator](#operators) of this name |
| `Num` | Everything that `int` and `float` can both do, see [below](#num) |

[The table above](#equality-order-and-keys) says which types have `Eq` and `Hash`. `Hash` is not implemented by hand, and `Eq` only to [replace](#operators) the `==` that a type has.

An `extend` has type parameters of its own, right after the word. It covers every version of a generic type, so `extend arr<int> impl Shape` is not possible, but `extend<T: Shape> arr<T> impl Shape` is. In the same way, this makes only those pages `Codec` whose `T` is:

```
struct Page<T> { items: arr<T> }

extend<T: Codec> Page<T> impl Codec

fn main() {
  print(Json.encode(Page { items: [1, 2] }))    //> {"items":[1,2]}
}
```

### Traits as the type of a parameter

A trait can be the type of a parameter, or a part of it as in `arr<Shape>`. This is short for a type parameter without a name:

```
trait Shape { fn area($self): float }

struct Square impl Shape {
  side: float
  fn area($self): float { $self.side * $self.side }
}

struct Circle impl Shape {
  radius: float
  fn area($self): float { 3.0 * $self.radius * $self.radius }
}

fn show($shape: Shape): str { $"area {$shape.area()}" }
fn larger?($a: Shape, $b: Shape): bool { $a.area() > $b.area() }

fn main() {
  $square := Square { side: 2.0 }
  $circle := Circle { radius: 1.0 }
  print(show($square))                //> area 4.0
  print(larger?($square, $circle))    //> true
}
```

So each of them can be another type, as `$a` and `$b` are here. Where two values must have the same type, write `<T: Shape>` and use `T` for both. In one call, an `arr<Shape>` holds items of one type.

This works for every trait, also `Ord`, `Codec`, [`Iter<T>`](#iter) and [`Num`](#num), but not for `Eq` and `Hash`. Several bounds need a type parameter with a name, `<T: Shape + Codec>`. On its own, a trait cannot be the type of a result, a field or a variable, or stand in a function type such as `fn(Shape)` — for that, use `any Shape` below. A function that answers [requests](#http) needs types such as `int`.

### Trait objects (`any Trait`)

Write `any Trait` for a value of any type that implements the trait, chosen at runtime. Unlike a bare trait in a parameter, `any Trait` is a type of its own: it can stand in a struct field, an enum variant, a return type, a variable, a `fn(..)` type, or a collection such as `arr<any Shape>`:

```
trait Shape { fn area($self): float }

struct Square impl Shape {
  side: float
  fn area($self): float { $self.side * $self.side }
}

struct Circle impl Shape {
  radius: float
  fn area($self): float { 3.0 * $self.radius * $self.radius }
}

fn make_shape($round: bool): any Shape {
  if $round { Circle { radius: 1.0 } } else { Square { side: 2.0 } }
}

fn main() {
  $shapes: arr<any Shape> = [Square { side: 2.0 }, Circle { radius: 1.0 }]
  print($shapes.map(|$s| $s.area()))          //> [4.0, 3.0]
  print(make_shape(true).area())              //> 3.0
  $one := Square { side: 3.0 } as any Shape
  print(Type.of($one).name)                   //> Square
}
```

Values of any type implementing `Trait` convert to `any Trait` automatically where `any Trait` is expected, or explicitly with `as any Trait`. `any Trait` also satisfies the `Trait` bound in generic functions. A reference `&@x` does not convert: the variable must already have type `any Trait`, because the callee could replace it with another type.

A trait can be used with `any` if none of its methods use `self` outside the receiver (`$self` or `&@self`), none of its implementations require static specialization (such as `Json.decode<T>` on a type parameter), and it is not a built-in constraint trait (`Ord`, `Codec`, `Eq`, `Hash`, `Iter`, `Num`, or an operator trait). `any Trait` cannot hold a `task`, and does not implement `Eq`, `Hash`, `Ord` or `Codec`.

### `Ord`

`impl Ord<T>` gives a struct or enum an order. Its one method, `order`, returns what to go by, and the lowest comes first. `T` is any type that has an order.

```
struct Player impl Ord<(int, str)> {
  name: str
  score: int

  pub fn order($self): (int, str) { (-$self.score, $self.name) }   // the best score first
}

fn main() {
  @players := [Player { name: "Bo", score: 1 }, Player { name: "Ana", score: 9 }]
  @players.sort!()
  print(@players[0].name)             //> Ana
  print(@players[0] < @players[1])    //> true
}
```

`<`, `<=`, `>`, `>=`, `sort`, `sort_by` and their forms with `!` all go by it. `==` does not: it still compares all fields, or uses [`Eq`](#operators). The type must have `==` as well.

A type has one order. For another one, use `sort_by` or `sort_by!`. As a bound, `Ord` is written without a type. In generic code, `$x.order()` cannot be called, as built-in types have an order but no such method.

### `Iter`

An `arr`, a `map`, a `bin`, a `seq`, a range of `int`s or `char`s, and each type with `impl Iter<T>` can be gone through item by item. Such a type only says how, with a `to_seq` that gives a [`seq<T>`](#14-sequences). Then `for` takes it, and it has all methods below:

```
struct Song { title: str, secs: int }

struct Playlist impl Iter<Song> {
  songs: arr<Song>

  pub fn to_seq($self): seq<Song> { $self.songs.to_seq() }
}

fn main() {
  $list := Playlist { songs: [Song { title: "Intro", secs: 40 }, Song { title: "Sun", secs: 200 }] }
  for $song in $list { print($song.title) }
  //> Intro
  //> Sun
  print($list.filter(|$s| $s.secs > 60).map(|$s| $s.title))   //> ["Sun"]
  print($list.fold(0, |$sum, $s| $sum + $s.secs))             //> 240
}
```

| Method | |
| --- | --- |
| `to_seq(): seq<T>` | The only one that a type must have |
| `map($f)`, `filter($f)` | An `arr` |
| `flat_map($f)` | `$f` gives an `arr` for each item, and all are joined into one |
| `take($n)`, `skip($n)` | An `arr` of the first `$n` items, or of all but these. A negative `$n` stops the program |
| `take_while($f)` | An `arr` of the items before the first that does not fit |
| `first(): option<T>` | |
| `count(): int` | |
| `fold($start, $f)` | `$f` takes the value so far and an item |
| `find($f): option<T>` | The first item that fits |
| `any?($f)`, `all?($f)` | |
| `enumerate(): seq<(int, T)>` | Each item with its position, counted from 0 |

A type can [replace](#over) all but the first, as in `pub over fn count($self): int { $self.songs.len() }`.

The items of a `map` are pairs, `(K, V)`, which a closure takes apart with `|($key, $value)|`:

```
$ages := ["Ana": 31, "Bo": 25]
print($ages.map(|($name, $age)| $"{$name} is {$age}"))   //> ["Ana is 31", "Bo is 25"]
print($ages.first())                                     //> some(("Ana", 31))
print($ages.filter(|($_name, $age)| $age > 30))          //> ["Ana": 31]
```

Some types have methods of their own with these names, which go first. `filter` on a `map` gives a `map`, and on a [`Set`](#sett) a `Set`. A [`seq`](#seqt) and a [range](#ranget) stay lazy, so their `map`, `filter`, `take` and the like give a `seq`. For an `arr`, `to_seq()` makes a chain lazy too, which saves work if only a few of many items are needed: `$xs.to_seq().filter($f).first()` stops at the first that fits.

As the [type of a parameter](#traits-as-the-type-of-a-parameter) or as a bound, the trait names its items. In such a function all methods do what the table says, whatever the value is:

```
fn total<T: Num>($xs: Iter<T>): T { $xs.fold(0, |$a, $b| $a + $b) }

fn keys<K, V>($pairs: Iter<(K, V)>): arr<K> { $pairs.map(|($key, _)| $key) }

fn main() {
  print((total([1.5, 2.0]), total(1...4)))        //> (3.5, 10)
  print((keys(["a": 1]), keys([("b", 2)])))       //> (["a"], ["b"])
}
```

A `str` is not `Iter`, as it can be gone through by `char`s, bytes or letters. `$text.to_seq()` gives the `char`s.

### Operators

A struct or an enum gets an operator from a built-in trait on its first line, and the method that this trait asks for:

| Trait | Operator | Method |
| --- | --- | --- |
| `Add` | `$a + $b` | `pub fn add($self, $other: self): self` |
| `Sub` | `$a - $b` | `pub fn sub($self, $other: self): self` |
| `Mul` | `$a * $b` | `pub fn mul($self, $other: self): self` |
| `Div` | `$a / $b` | `pub fn div($self, $other: self): self` |
| `Rem` | `$a % $b` | `pub fn rem($self, $other: self): self` |
| `Pow` | `$a ** $b` | `pub fn pow($self, $other: self): self` |
| `Neg` | `-$a` | `pub fn neg($self): self` |
| `Eq` | `$a == $b` and `$a != $b` | `pub fn eq($self, $other: self): bool` |

The right side has the type itself, unless the trait names another one:

```
struct Vec2 impl Add, Mul<float> {
  x: float
  y: float

  pub fn add($self, $other: self): self { self { x: $self.x + $other.x, y: $self.y + $other.y } }
  pub fn mul($self, $by: float): self { self { x: $self.x * $by, y: $self.y * $by } }
}

fn main() {
  @pos := Vec2 { x: 1.0, y: 2.0 }
  $speed := Vec2 { x: 4.0, y: 0.0 }
  @pos += $speed * 0.5
  print(@pos)    //> Vec2 { x: 3.0, y: 2.0 }
}
```

The type on the left decides, so `0.5 * $speed` is an error. A type has one version of each operator, and all but `==` give the type itself. What gives something else, such as a dot product, is a method. `+=` and the like come with the operator. `<` and its kind come from [`Ord`](#ord). Other operators cannot be had this way.

As a bound, such a trait is written without a type and allows its operator with a `T` on both sides. `int` and `float` have those from `Add` to `Neg`, `str` and `bin` have `Add`, and `dur` has `Add` and `Sub`:

```
fn sum<T: Add>($start: T, $items: arr<T>): T {
  @out := $start
  for $x in $items { @out += $x }
  @out
}

fn main() {
  print((sum(0, [1, 2]), sum("", ["a", "b"])))    //> (3, "ab")
}
```

Without `Eq`, `==` compares all fields. An `==` of its own counts wherever a value of the type is, as in `$a == $b` for two `arr`s of them, and in `contains?`:

```
struct Email impl Eq {
  text: str
  pub fn eq($self, $other: self): bool { $self.text.to_lower() == $other.text.to_lower() }
}

fn main() {
  $ana := Email { text: "Ana@example.com" }
  $also := Email { text: "ana@example.com" }
  print($ana == $also)                    //> true
  print([$ana, $ana] == [$ana, $also])    //> true
  print([$ana].contains?($also))          //> true
}
```

It is always asked, also for a value and its own copy. A type with `Eq` cannot be a key of a `map`, nor can what holds one, as a `map` tells its keys apart by all they hold. Built-in types keep the `==` they have.

A type or trait of a program can be called `Add`, `Sub`, `Mul`, `Div`, `Rem`, `Pow` or `Neg`. It then hides the built-in trait in its module.

### `Num`

`Num` is a built-in trait that `int` and `float` share. Programs cannot give it to other types.

```
fn sum<T: Num>($xs: arr<T>): T {
  @sum: T = 0
  for $x in $xs { @sum += $x }
  @sum
}

fn main() {
  print((sum([1, 2]), sum([0.5, 1.0])))   //> (3, 1.5)
  print(sum([int.MAX, 1]))                //! the result does not fit in `int`
}
```

A `T: Num` has what `int` and `float` have in common: `+`, `-`, `*`, `/`, `%`, `**`, negation, the [methods](#numbers-1) that all numbers have, `as` in both directions, `parse`, and what `Ord` and `Codec` allow. It has no bit operators, and cannot be an index or the key of a `map`. A range of them can check with `between?`, but not be looped over. Where only whole numbers make sense, take an `int`. If nothing else decides `T`, it is `int`.

A whole number in the code can be a `T: Num` if it fits in an `int`. If `T` is `float`, `2` is then `2.0`. A number with a point cannot, as `T` may be `int`. With `as T` it can, but `1.5 as T` is 1 in an `int`. A `match` on a `T: Num` always needs a `_`, as ranges such as `0...1` and `2...3` leave out 1.5.

Generic code with it runs as fast as code that names the type.

Like other traits, it can be [the type of a parameter](#traits-as-the-type-of-a-parameter):

```
fn half($x: Num): str { $"{$x / 2}" }

fn main() {
  print((half(7), half(7.0)))   //> ("3", "3.5")
}
```

So each `Num` can be another type. Math on two of them is an error, and needs one `T` for both:

```
fn add($a: Num, $b: Num): str { $"{$a + $b}" }   //! expected `Num`, found `Num`

fn main() { print(add(1, 2)) }
```

The method `order` or `encode` of a generic type cannot make a `T`, with a number in the code or with `as T`. It can convert to a type such as `float` first.

## 13. Errors

Cardinal has two kinds.

### Errors as values

A function that can fail returns a `result<T, E>`, or an `option<T>` if there is nothing to say about why. `E` can be any type. A function that only succeeds or fails returns `result<nothing, E>` and ends in `ok()`, which is short for `ok(nothing)`:

```
fn save($name: str): result<nothing, str> {
  if $name.empty?() { return err("a name is missing") }
  ok()
}

fn main() {
  match save("Ana") {
    ok() => print("saved"),   //> saved
    err($e) => print($e),
  }
  print(save("") is ok())     //> false
}
```

Where the `result` holds another type, `ok()` is an error. `some()` and `err()` always are.

| Form | With a value | With `err($e)` or `none` |
| --- | --- | --- |
| `try f()` | Gives it | Returns the `err($e)` or `none` from the function |
| `try? f()` | Gives `some` of it | Gives `none` |
| `try! f()` | Gives it | Stops the program |

```
fn port($text: str): result<int, str> {
  $port := try $text.parse<int>()
  if $port < 1024 { return err($"port {$port} is reserved") }
  ok($port)
}

fn main() {
  print(port("8080"))      //> ok(8080)
  print(port("80"))        //> err("port 80 is reserved")
  print(try? port("x"))    //> none
  match port("80") {
    ok($p) => print($p),
    err($e) => print($"failed: {$e}"),   //> failed: port 80 is reserved
  }
}
```

`try` on a `result` needs a function that returns a `result` with the same error type, and on an `option` one that returns an `option`. There is no automatic conversion between error types, so use `map_err`. `try? f()` only takes a `result`, as an `option` needs none.

### One `try` for a chain

A `try` covers all steps of the chain after it. If a step gives an `err` or `none`, that is what the function returns, and nothing after it runs. Otherwise the next step gets the value inside:

```
struct User {
  name: str
  email: option<str>

  fn rename($self, $name: str): result<self, str> {
    if $name.empty?() { return err("a name is missing") }
    ok(User { name: $name, email: $self.email })
  }
}

fn load($id: int): result<User, str> {
  if $id != 1 { return err($"no user {$id}") }
  ok(User { name: "Ana", email: some("ana@example.com") })
}

fn renamed($id: int, $name: str): result<str, str> {
  ok(try load($id).rename($name).name.to_upper())
}

fn main() {
  print(renamed(1, "Bea"))   //> ok("BEA")
  print(renamed(1, ""))      //> err("a name is missing")
  print(renamed(2, "Bea"))   //> err("no user 2")

  print(try? load(1).email.split("@").get(1))   //> some("example.com")
  print(try? load(2).email.split("@").get(1))   //> none
  print(try! load(1).name)                      //> Ana
}
```

The steps are methods, fields, indexes and calls of a function in a value. The last one can give any value, if there is an `option` or `result` before it. `try?` always gives one `option`, however many steps can fail.

- A method that `option` or `result` has itself, such as `map`, `map_err` or `unwrap_or`, is called on that, and not on the value inside. This includes methods from an `extend`. For the `map` of an `arr` in a `result`, write `(try load_all()).map(..)`.
- In a function that returns a `result`, an `option` in the chain needs an error for `none`, as in `try load(1).email.ok_or("no email").len()`.
- The arguments in a chain are not covered, so they need a `try` of their own.
- Each value inside is a copy, so a method that changes it, such as `push!`, is an error.

Without a `try`, a step that `option` or `result` does not have is an error:

```
fn load(): result<str, str> { ok("Ana") }

fn main() { print(load().len()) }   //! put `try` in front to go on with the `str` inside
```

### Errors that stop the program

A mistake in the program stops it, with all its tasks, a message, the line that caused it and the exit code 101. Examples are integer overflow, a bad index, a missing key, `unwrap` on `none`, a failed `assert`, or a call of `panic("message")`. Before that, the code of each [`defer`](#defer) runs whose block it leaves. A program cannot catch these. Only a [test](#20-tests) can check for them, and an [HTTP server](#many-requests-at-once) answers with a 500 and goes on. Running with `--stacktrace` (or `CARDINAL_STACKTRACE=1`) also shows the call stack that led to the error, with function inlining turned off by default unless `--inline` or `CARDINAL_INLINE=1` is set.

## 14. Sequences

A `seq<T>` gives its items one at a time, and only makes those that are asked for. A function that uses `yield` returns one:

```
fn naturals(): seq<int> {
  @n := 0
  loop {
    yield @n
    @n += 1
  }
}

fn main() {
  $squares := naturals().map(|$n| $n * $n).filter(|$n| $n % 2 == 1)
  print($squares.take(3).to_arr())   //> [1, 9, 25]
}
```

Calling such a function runs none of its code. Each loop over the `seq`, and each method that goes through it, starts the code again from the beginning. A plain `return` ends the `seq`.

As a `seq` can outlive the call, a function that uses `yield` cannot have `&` parameters, and its function parameters must be `deferred`.

### Ranges

| Range | Gives |
| --- | --- |
| `1...5` | 1 to 5 |
| `1..<5` | 1 to 4 |
| `1...` | 1 and on, without an end |

A `range<T>` is a value like any other, so it can be stored, passed on and returned. `T` is `int`, `float` or `char`. If the end is below the start, nothing is in it.

```
const ADULT: range<int> = 18...64

fn main() {
  $age := 30
  print($age.between?(ADULT))         //> true
  print(ADULT.contains?($age))        //> true
  $limit := 20
  print($age.between?(0..<$limit))    //> false
  print(0.5.between?(0.0...1.0))      //> true
  print((ADULT.start, ADULT.end))     //> (18, some(64))
}
```

| Field | |
| --- | --- |
| `start: T` | |
| `end: option<T>` | As it is written, so `1..<5` has `some(5)`. A range without an end has `none` |
| `inclusive: bool` | Whether the end belongs to it: `true` for `...`, `false` for `..<` |

Two ranges are equal if they are written the same, so `1...4 == 1..<5` is `false`.

A range of `int`s or `char`s can be looped over. It becomes a `seq` wherever one is expected, and has all [methods of one](#seqt). Decimals have no next number, so a range of them can only check. A range without an end stops the program with an error when it has to go past `int.MAX` or the last `char`.

```
fn squares($of: seq<int>): arr<int> { $of.map(|$x| $x * $x).to_arr() }

fn main() {
  $r := 1...4
  for $x in $r { if $x > 2 { print($x) } }
  //> 3
  //> 4
  print(squares($r))                           //> [1, 4, 9, 16]
  print($r.filter(|$x| $x % 2 == 0).to_arr())  //> [2, 4]
  print(('a'...'e').to_arr().join(""))         //> abcde
}
```

### Slices

A range of `int`s as an index gives a part of an `arr`, with the items at all positions in the range:

```
$xs := [10, 20, 30, 40]
print($xs[1..<3])    //> [20, 30]
print($xs[2...])     //> [30, 40]
$first := 0...1
print($xs[$first])   //> [10, 20]
print($xs[4...])     //> []
print($xs[2...4])    //! the slice 2...4 is out of range for length 4
```

A position without an item stops the program, as with a single index. An empty range gives an empty `arr`.

The slice is an `arr` of its own. So changing it leaves the first one as it is, and `@xs[0...1] = ..` is an error. A [`bin`](#bin) has slices too, which are `bin`s, and so has a [`Queue`](#queuet), which are `arr`s. A `str` has no index, and so no slices like this. Its method `slice($start, $end)` counts the `char`s from the start.

## 15. Tasks

`spawn` in front of a call starts a task, which runs beside the code that started it. `wait()` waits until the task has ended and gives its result. So a program can wait for several things at the same time:

```
use time
use time.Stopwatch

// Stands for something slow, such as a request to another server.
fn load($name: str): result<str, str> {
  time.sleep(50ms)
  if $name.empty?() { return err("a name is missing") }
  ok($name.to_upper())
}

fn both($a: str, $b: str): result<str, str> {
  $first := spawn load($a)     // a `task<result<str, str>>`
  $second := spawn load($b)
  ok(try $first.wait() + try $second.wait())
}

fn main() {
  $watch := Stopwatch.start()
  print(both("a", "b"))       //> ok("AB")
  print(both("a", ""))        //> err("a name is missing")

  $tasks := ["x", "y", "z"].map(|$name| spawn load($name).unwrap())
  print($tasks.map(|$t| $t.wait()))                      //> ["X", "Y", "Z"]
  print($watch.elapsed() < 300ms)                        //> true
}
```

`wait()` can be called several times, and gives the same result each time. If the result is a `result` and nothing keeps the task, that is an error before the program runs, as with any `result` that is ignored.

### A call or a block

`spawn load($a)` is short for `spawn { load($a) }`. It takes one call of any function or method, with all steps of the chain after it, as `try` does. The arguments and all steps are worked out in the task. A block can hold any code, and its value is the result. `return` and `try` in it leave the task, not the function around it.

```
use time

fn load($name: str): str {
  time.sleep(50ms)
  $name
}

fn main() {
  $long := spawn load("report").to_upper().len()
  $first := spawn {
    for $name in ["", "b", "c"] {
      $text := load($name)
      if not $text.empty?() { return $text }
    }
    "nothing"
  }
  print($long.wait())      //> 6
  print($first.wait())     //> b
}
```

So a `wait()` or `wait_for(5s)` at the end of the chain would be a step in the task, not a wait for it. Keep the task in a variable first:

```
fn load($id: int): int { $id * 10 }

fn main() {
  print(spawn load(1).wait())     //! `int` has no method `wait`
}
```

An operator after the call is not part of the task, so `spawn load(1) + 1` tries to add to the task itself, which is an error. `spawn try load(1)` is one too. Write the `try` where the result is used, as in `try $task.wait()`. `spawn(..)` calls a function with the name `spawn`.

### What a task can use

A task gets its own copy of the variables that it uses, made when it starts, so what one task does never changes the variables of another. It cannot change the variables around it, and it cannot use a parameter that is a reference (`&@x`). Copy what it needs into a variable first.

```
fn main() {
  @count := 1
  $task := spawn { @count * 10 }
  @count = 5
  print($task.wait())          //> 10
}
```

```
fn main() {
  @count := 1
  spawn { @count += 1 }        //! cannot change `@count` here, because a task has its own copy of it
}
```

### Who waits for a task

A function only ends once all tasks that it started have ended, also if it returns early and if nothing called `wait()`. So no task goes on unnoticed. A task that is started in an [immediate closure](#immediate-and-deferred), as in the `map` above, belongs to the function around it. A deferred closure waits for its own tasks, and so does a task for those that it started.

That is why a function, a deferred closure or a task cannot return a `task`, and a struct or an enum cannot hold one. A variable, an `arr`, a `map`, a tuple and an `option` can, and a function can take one as a parameter. A function that uses `yield` cannot start tasks.

```
fn main() {
  spawn print("in the task")
  print("in main")
  //> in main
  //> in the task
}
```

What a [`defer`](#defer) cleans up may be needed by a task. So the tasks that start after it in the same block end first, and then its code runs. Those from before it may still be running by then. If an error stops the function, those that it has started are cancelled in the same order.

```
use time

fn main() {
  defer print("cleaned up")
  spawn {
    time.sleep(5ms)
    print("the task is done")
  }
  print("the end of main")
  //> the end of main
  //> the task is done
  //> cleaned up
}
```

### When tasks take turns

All tasks share one core of the computer, and one runs until it has to wait. This happens in [`time.sleep`](#waiting) and the `wait` of a [`Timer`](#time), in [`proc.stop_requested?`](#stopping-cleanly) and [`proc.next_signal`](#other-signals) with a `wait`, in `wait()` and [those that can cancel](#cancelling-a-task), in `read_line`, in a [request to another server](#requests-to-other-servers), while the disk works for [`fs`](#fs), while another task works out the value of a [`once`](#oncet), at the end of a function that has tasks, and where an [HTTP server](#many-requests-at-once) waits for requests. Between two of these, nothing else runs. A new task starts when the one that made it waits, and those that are ready go on in the order in which they became ready.

So tasks help where a program waits, but do not make a calculation faster. One that takes long holds up all other tasks. `time.sleep(0s)` in a long loop lets the others have a turn.

The functions that the interpreter calls itself, such as `order` of [`Ord`](#ord), `eq` of `Eq`, and `encode` and `decode` of [`Codec`](#codec), are not interrupted. A sleep, a request, a file or `read_line` in them holds up all tasks, and to wait for a task there stops the program.

### Cancelling a task

Two methods wait like `wait()`, but not for as long as it takes. They give an `option`, and `none` means that the task has been cancelled:

- `wait_for(5s)` waits for at most that long.
- `wait_or_stop()` waits until Ctrl+C or a `SIGTERM` asks the program to [stop](#stopping-cleanly).

```
use time

fn load($name: str, $time: dur): str {
  time.sleep($time)     // stands for something slow
  print($"loaded {$name}")
  $name
}

fn main() {
  $quick := spawn load("a", 5ms)
  print($quick.wait_for(10s))       //> loaded a
  //> some("a")
  $slow := spawn load("b", 1h)
  match $slow.wait_for(20ms) {
    some($name) => print($name)
    none => print("took too long")  //> took too long
  }
  $slow.wait()                      //! this task was cancelled, so it has no result
}
```

A task that is cancelled ends at the point where it waits, together with all tasks that it has started. A request that it waits for is given up and its connection closed, and an HTTP server that it runs stops at once, without the last answers. The task needs no code for this.

If a [`defer`](#defer) in it has code to run, that runs before the task ends, and `wait_for` and `wait_or_stop` give their `none` after that. This code can wait too, and nothing cancels it half way:

```
use time

fn work() {
  defer {
    time.sleep(5ms)
    print("cleaned up")
  }
  time.sleep(1h)
}

fn main() {
  $task := spawn work()
  print($task.wait_for(20ms))
  //> cleaned up
  //> none
}
```

- It never ends in the middle of a calculation, since tasks only take turns where they wait. For the same reason, one that calculates for long is only cancelled after that.
- What it has already done stays, such as a request that it has sent or a line that it has printed.
- A task that has ended gives its result, however late it is asked for. `wait_for(0s)` does not wait, so it cancels a task that has not ended.
- To wait again for a task that was cancelled stops the program, also with `wait_for` and in another task.
- `wait_or_stop` counts as a call of `proc.stop_requested?`: from the first one on, only a second signal ends the program by itself. Once the program is asked to stop, it no longer waits, and cancels what has not ended. In a [test](#20-tests), it is the same as `wait`, but gives an `option`.

```text
fn main() {
  $page := spawn Client.new().get("https://example.com")
  match $page.wait_or_stop() {
    some($response) => save($response)
    none => print("cancelled")      // Ctrl+C came first
  }
}
```

### Errors in a task

An [error that stops the program](#errors-that-stop-the-program) does so in a task too, whether or not something waits for it. In an HTTP server, it only stops the request that the task belongs to, along with the other tasks of that request.

```
fn main() {
  $task := spawn { [1, 2][5] }     //! index 5 is out of range for length 2
  print($task.wait())
}
```

## 16. Constants

```
const MAX_SIZE: int = 5 * 2
const PORTS: map<str, int> = ["http": 80, "https": 443]

struct Player {
  hp: int

  const FULL: self = self { hp: MAX_SIZE }
}

fn main() {
  print(PORTS["http"])   //> 80
  print(Player.FULL)     //> Player { hp: 10 }
}
```

The type is always written. Names are in capitals with `_` between words, and any other spelling is an error.

The value can be of any type, and can use operators, `if`, `match` and other constants, also ones further down. It cannot call functions or methods, nor the [operators](#operators) of structs and enums, except for those of a [`dur`](#dur) and an [`instant`](#instant). An error in the value, such as an overflow, stops the program when it starts.

A constant inside a struct or enum belongs to the type and always has it, or `self`, in front. In a generic type it cannot depend on the type parameters.

Constants cannot change. A copy in a variable with a `@` can.

## 17. Modules

The first line of a file can say which module it is in. The module `shop.cart` is in the file `shop/cart.card`, in files directly in the folder `shop/cart`, or in both. Module paths start from the folder of the file that runs. If that file is in a module itself, they start where the path of its module does.

```
// shop/cart.card
mod shop.cart

pub struct Cart {
  pub name: str
  cents: int

  pub fn new($name: str): self { self { name: $name, cents: 0 } }
  pub fn add!(&@self, $cents: int) { @self.cents += $cents }
  pub fn total($self): int { $self.cents }
}

// main.card
use shop.cart
use shop.cart.Cart

fn main() {
  @cart := Cart.new("mine")
  @cart.add!(5)
  print(@cart.total())               //> 5
  print(cart.Cart.new("x").name)     //> x
}
```

A file in one of these places without that `mod` line is left out. A file without a `mod` line is a program of its own.

`use` brings names into one file:

| Form | Brings in |
| --- | --- |
| `use shop.cart` | The module, so that `cart.Cart` works |
| `use shop.cart.Cart` | The name `Cart` |
| `use shop.cart.{Cart, RATE as TAX}` | Several, one under another name |

The modules [`ds`](#ds), [`time`](#time), [`http`](#http), [`env`](#env), [`proc`](#proc), [`os`](#os), [`fs`](#fs), [`math`](#math), [`rand`](#rand) and [`hash`](#hash) come with the interpreter. They need a `use` like any other. If the program has a module of the same name itself, `use` means that one.

There is no `use shop.*`. A path can only go through a module that the file has a `use` for. Files of one module see each other's names without a `use`. Modules can use each other in circles.

### `pub`

Everything is private to its module unless it has `pub` in front. That goes for functions, structs, enums, traits, constants, fields, and the methods and constants of a type.

- All files of a module see its private names. Modules inside it do not.
- Variants are as visible as their enum, and trait methods as their trait. So a type writes `pub fn` for the methods of a `pub` or built-in trait, and leaving out the `pub` is an error.
- A struct with a private field can only be made with `Name { .. }` in its own module, and so can one with a field that is [`pub(ro)`](#fields-that-others-cannot-change).
- An `extend` has no `pub` and holds everywhere. Calling its methods [needs a `use`](#extend).

## 18. Attributes and reflection

An attribute is a value attached to a struct, an enum, a field, a variant, a function, a constant or a trait. Its type is a struct or an enum that is marked with the built-in attribute `Attribute`, which says where it can stand. The value is written like that of a constant. A struct without fields can stand there by its name.

`Type.of($value)` or `Type.of<User>()` reads them, along with names and fields:

```
#[Attribute { on: [.struct, .field] }]
struct Label { text: str }
#[Attribute { on: [.field] }]
struct Secret {}

#[Label { text: "people" }]
struct User {
  #[Label { text: "full name" }] name: str
  #[Secret] password: str
}

fn describe<T>($value: T): arr<str> {
  @out: arr<str> = []
  for $field in Type.of($value).fields {
    if $field.attribute<Secret>() is some(_) { continue }
    $label := $field.attribute<Label>().map(|$l| $l.text).unwrap_or($field.name)
    @out.push!($"{$label}: {$field.get<str>($value).unwrap_or("?")}")
  }
  @out
}

fn main() {
  print(Type.of<User>().attribute<Label>())                      //> some(Label { text: "people" })
  print(describe(User { name: "Ana", password: "x" }))    //> ["full name: Ana"]
}
```

Several attributes go in one `#[A, B]` or in several `#[..]`.

The places in `on` are `.struct`, `.enum`, `.field`, `.variant`, `.fn`, `.const` and `.trait`. Methods count as `.fn`, also in a trait or an `extend`, and the constants of a type as `.const`. Anywhere else, the attribute is an error:

```
#[Attribute { on: [.field, .variant] }]
struct Label { text: str }

#[Label { text: "people" }]  //! `Label` goes on a field or a variant, not on a struct
struct Team { name: str }

struct Note { text: str }
#[Note { text: "slow" }]     //! `Note` is not an attribute
fn load() {}

fn main() {}
```

A type with type parameters cannot be an attribute. The value of an `Attribute` has to be known before the program runs, and names at least one place.

These attributes are built in:

| Attribute | On | Use |
| --- | --- | --- |
| `Attribute { on: arr<Attribute.Place> }` | Structs and enums | Makes the type an attribute |
| `Deprecated { message: str }` | Everything | `cardinal check` shows [where it is used](#deprecated-code) |
| `Json` | Structs, enums, fields and variants | Changes the [names in JSON](#keys) |
| `http.Route` | Functions outside of types and traits | Says which [requests](#routes) it answers |

`Type.of` only covers types, so a program cannot read the attributes of functions, constants and traits yet.

| Type | Fields | Methods |
| --- | --- | --- |
| `Type` | `name: str`, `fields: arr<Type.Field>`, `variants: arr<Type.Variant>` | `attribute<A>()`, `attributes<A>()`, `variant_of($value): option<Type.Variant>`, `args(): arr<Type>`, `kind(): Type.Kind` |
| `Type.Field` | `name: str`, `type_name: str`, `public: bool` | `attribute<A>()`, `attributes<A>()`, `type(): Type`, `get<T>($value): option<T>` |
| `Type.Variant` | `name: str`, `fields: arr<Type.Field>` | `attribute<A>()`, `attributes<A>()` |

- `attribute<A>()` gives the first attribute of the type `A` as an `option`, and `attributes<A>()` gives all as an `arr`. It is an error if `A` is not an attribute.
- `get<T>` gives `none` if the field is not a `T`, or belongs to another variant than the value's.
- `$field.type()` gives the `Type` of the field (lazily, so recursive types work), and `$type.args()` gives the `Type` of each type argument (such as `[T]` for `arr<T>` or `option<T>`, `[K, V]` for `map<K, V>`, or the element types of a tuple).
- `$type.kind()` gives a `Type.Kind`: `.primitive`, `.struct`, `.enum`, `.arr(Type)`, `.map(Type, Type)`, `.tuple(arr<Type>)`, `.fn(params: arr<Type>, returns: Type)`, or `.trait`.
- The fields of a variant are named `"0"`, `"1"` and so on, unless they have [names](#fields-with-names).
- Types other than structs and enums have no fields or variants, only a name (such as `"int"`, `"arr"` or `"tuple"`) and any `args()`.
- Reading a private field of another module with `get` stops the program.
- `Type.of<T>()` does not work if `T` is a type parameter. `Type.of($value)` does, and then shows a field's type as it is declared, such as `arr<T>`. For a value that is no struct or enum, it then only knows the name, so `args()` is empty and `kind()` is `.primitive`, also for an `arr`.

## 19. JSON

`Json.encode($value)` gives a `str`, and `Json.decode<T>($text)` gives a `result<T, str>`. They take types that are `Codec`:

```
struct User impl Codec { id: int, name: str, nick: option<str> }

fn main() {
  print(Json.encode(User { id: 1, name: "Ana", nick: none }))
  //> {"id":1,"name":"Ana","nick":null}
  print(Json.decode<User>(`{"name": "Bo", "id": 2, "more": true}`))
  //> ok(User { id: 2, name: "Bo", nick: none })
  print(Json.decode<User>(`{"id": "x"}`))
  //> err("id: expected a number, found a string (line 1, column 8)")
}
```

| Cardinal | JSON |
| --- | --- |
| Numbers, `bool`, `str` | The same |
| `char`, `uuid`, `dur`, `instant` | A string (`dur` as ISO 8601 `"PT30S"`, `instant` as RFC 3339 `"2026-12-27T12:00:00Z"` with subseconds when present) |
| `bin` | A string in base64 |
| `secret` | Read from a string, but written as `"***"`, see [`secret`](#secret) |
| `none`, `nothing` | `null` |
| `some(x)` | `x` |
| `arr`, tuples, [`Set`, `Queue`](#ds) | An array |
| `map`, structs | An object |
| Variant without values | `"open"` |
| Variant with one value | `{"sent": "Oslo"}` |
| Variant with several | `{"box": [2, 3]}` |
| Variant of an enum [backed by values](#enums-backed-by-values) | Its value, `404` or `"r"` |
| Variant with named fields | `{"card": {"title": "Intro", "page": 3}}` |

- NaN and infinite numbers are written as `null`.
- The keys of a `map` can be text, `char`s, `int`s, `bool`s, `uuid`s, `dur`s, `instant`s, or types that are written as one of these.
- When reading, a missing field is an error unless it is an `option`, which is `none` then. A field of a variant that has a default gets that. Unknown fields are skipped. If a key comes twice, the last one counts.
- A `range` is an object with its three [fields](#ranges): `1..<4` is `{"start":1,"end":4,"inclusive":false}`.
- `result`, `seq`, `task`, `regex`, `once`, `lazy`, `any Trait` and functions cannot be written.

`T` can be a type parameter as well, with the bound `Codec`. If the type is known from how the result is used, it can be left out:

```
struct User impl Codec { name: str }

fn load<T: Codec>($text: str, $other: T): T {
  Json.decode($text).unwrap_or($other)
}

fn main() {
  print(load(`{"name": "Ana"}`, User { name: "nobody" }))    //> User { name: "Ana" }
  print(load("?", 1))                                        //> 1
}
```

- The type has to be known before the program runs. So a generic function that decodes a `T` cannot call itself with ever larger types, such as `arr<T>`.
- The methods `order` and `encode` of a generic type cannot decode a `T`.

### `Codec`

Structs and enums are only `Codec` if they say so. `impl Codec` goes by the fields or variants, which must all be `Codec`, or by the values of an enum that is [backed by them](#enums-backed-by-values). For a type with private fields, `extend User impl Codec` can only be written in the type's own module. A type that goes by its fields cannot have methods called `encode` or `decode`.

`impl Codec<T>` writes the value as a `T` instead, which must be `Codec` itself:

```
struct Celsius impl Codec<str> {
  degrees: float

  pub fn encode($self): str { $"{$self.degrees}C" }
  pub fn decode($text: str): result<self, str> {
    match $text.replace("C", "").parse<float>() {
      ok($d) => ok(self { degrees: $d }),
      err(_) => err($"{$text} is not a temperature"),
    }
  }
}

fn main() {
  print(Json.encode([Celsius { degrees: 20.5 }]))    //> ["20.5C"]
  print(Json.decode<Celsius>(`"warm"`))
  //> err("warm is not a temperature (line 1, column 1)")
}
```

### Keys

The attributes of the built-in enum `Json` change the names in the JSON of a type with `impl Codec`:

| Attribute | On | Effect |
| --- | --- | --- |
| `Json.key("id")` | A field or variant | Uses this name |
| `Json.skip` | A field | Leaves it out. To be decoded, the field must be an `option` |
| `Json.case(Json.Case)` | A struct or enum | Changes all its names, also those of the fields in variants, except those with a `Json.key`. `Json.Case` has `camel`, `pascal`, `snake`, `upper_snake` and `kebab` |

An enum that is backed by values does not write its names, so none of these can be on it.

```
#[Json.case(.camel)]
struct User impl Codec {
  #[Json.key("ID")] id: int
  first_name: str
  #[Json.skip] password: option<str>
}

fn main() {
  print(Json.encode(User { id: 1, first_name: "Ana", password: some("x") }))
  //> {"ID":1,"firstName":"Ana"}
}
```

A case only covers the type it is written on, not the types inside it.

### `Json.Value`

For JSON whose shape is not fixed in advance, `Json.Value` is a built-in enum with seven variants: `null`, `bool(bool)`, `int(int)`, `float(float)`, `str(str)`, `arr(arr<Json.Value>)` and `obj(map<str, Json.Value>)`.

It is `Codec` by default, encoding and decoding directly as raw JSON. Whole numbers that fit in `int` decode into `int`, and decimals or larger numbers into `float`.

| Function or method | Result |
| --- | --- |
| `Json.Value.from($value)` | Turns any `Codec` value into a `Json.Value` |
| `null?()` | `bool` |
| `as_bool()`, `as_int()`, `as_str()`, `as_arr()`, `as_obj()` | `option` of that type |
| `as_float()` | `option<float>` (works for both `float` and `int`) |
| `get($key)`, `at($index)` | `option<Json.Value>` from an `obj` or `arr` |
| `decode<T>()` | `result<T, str>`, decoding into any `Codec` type |

```
struct User impl Codec { id: int, name: str }

fn main() {
  $v := Json.decode<Json.Value>(`{"user": {"id": 42, "name": "Ana"}, "tags": ["a", "b"]}`).unwrap()
  print($v.get("tags").and_then(|$t| $t.at(1)).and_then(|$s| $s.as_str()))    //> some("b")
  print($v.get("user").unwrap().decode<User>())                              //> ok(User { id: 42, name: "Ana" })
  $out: Json.Value = .obj(["ok": .bool(true), "user": Json.Value.from(User { id: 1, name: "Bo" })])
  print(Json.encode($out))                                                   //> {"ok":true,"user":{"id":1,"name":"Bo"}}
}
```

## 20. Tests

A test stands at the top level of a file. `cardinal test` runs it, and a normal run only checks it.

```
fn half($n: int): int {
  assert($n % 2 == 0, $"{$n} is odd")
  $n / 2
}

test("halves a number") {
  assert(half(4) == 2)
  assert(panics?(half(3), "assertion failed: 3 is odd"))
}

fn main() {
  print(half(8))   //> 4
}
```

`assert(condition)` stops the program or test if the condition is `false`. For a comparison, the error shows both sides. A second argument is a message, which is only worked out if it is needed. `assert` works in all code, not only in tests.

`panics?(code)` tells whether the code stops with an error. With a second argument, the error must have exactly that message. What the code changed is undone if it stops. It only works in a `test` block.

- A test ends at its first error, and the others still run. Each starts afresh.
- Names are one line of text, and unique in their file.
- Given a folder, `cardinal test` runs all `.card` files in it and in the folders inside, except hidden folders. A file needs no `main` for this.
- `--only "text"` runs only the tests with that text in their name, upper and lower case being different. Files without such a test are not checked.
- `--quiet` shows only the tests that fail, with what they `print`, and the totals. What `eprint` writes always shows.
- Both options work together, and before or after the paths.
- Its exit code is 1 if a test fails, if a file cannot be checked, or if no test has the text of `--only` in its name.

## 21. Built-in functions and methods

### Functions

| Function | |
| --- | --- |
| `print($x, $newline: bool = true)` | Writes a value of any type to standard output, and then a newline unless `$newline` is `false` |
| `eprint($x, $newline: bool = true)` | The same for standard error, for what is not a result of the program, such as an error or its progress |
| `read_line(): option<str>` | Reads a line from standard input, without its newline. `none` at the end. [Other tasks](#when-tasks-take-turns) run while it waits. If its task is cancelled, the next line is for the next call |
| `panic($message: str)` | Stops the program |
| `assert(condition, message)` | See [tests](#20-tests) |
| `panics?(code, message): bool` | Only in [tests](#20-tests) |
| `checked(..)`, `unchecked(..)` | See [`checked`](#checked) and [`unchecked`](#unchecked) |
| `uuid.v4(): uuid` | A random UUID. See [`uuid`](#uuid), and [`rand`](#rand) for other random values |
| `uuid.v7(): uuid` | A UUID that starts with the time. Each is greater than the last one made by the program |
| `secret.new($text: str): secret` | See [`secret`](#secret) |
| `Json.encode($x)`, `Json.decode<T>($text)` | See [JSON](#19-json) |
| `Type.of($x)`, `Type.of<T>()` | See [reflection](#18-attributes-and-reflection) |

`print` writes a `str` or `char` as it is, and with quotes if it is inside another value. Values look much as they do in source text. The exceptions are variants, which have no enum in front, functions, shown as `fn(..)`, a `task`, shown as `task(..)`, a `seq`, shown as `seq(..)` unless it comes from a range, and a `once`, shown as `once`, or as `once(5)` if it has a value. `eprint` does the same.

```
fn main() {
  print("1, 2", newline: false)
  print(", 3")                    //> 1, 2, 3
  eprint("cannot read the rest")  //! cannot read the rest
}
```

In a terminal, what `print` writes shows at once, also without a newline. If the output goes to a file or another program, it is collected and written in larger parts, which is faster. It is written at the latest when the program ends, calls `read_line` or `eprint`, [sleeps](#time), [waits for a signal](#stopping-cleanly), [sends a request](#requests-to-other-servers), or [waits for one](#http). `eprint` always writes at once.

In the tables below, methods that end in `!` change the value they are called on.

### Numbers

`int` and `float` have the constants `MIN` and `MAX` (as in `int.MAX` and `float.MIN`), and `float` also has `INF` and `NAN`.

| Method | On | |
| --- | --- | --- |
| `min($x)`, `max($x)` | Both | The smaller or larger of the two |
| `clamp($lo, $hi)` | Both | Keeps the number between `$lo` and `$hi`. Stops if `$lo > $hi` or either bound is NaN |
| `between?($range)` | Both | Whether it is in a [range](#ranges), as in `$x.between?(1...5)`. NaN never is |
| `zero?()`, `positive?()`, `negative?()` | Both | Whether it is equal to, greater than, or less than zero (`0` is neither positive nor negative; all three are `false` for NaN) |
| `abs()`, `signum()` | Both | The number without its sign, and its sign as 1, -1 or, for zero, 0. In a `float`, -0.0 stays -0.0 and NaN stays NaN. `int.MIN.abs()` does not fit and stops the program |
| `pow($n)` | Both | `$n` has the type of the number. For an `int` it cannot be negative |
| `sqrt()`, `cbrt()` | `float` | Square root and cube root |
| `floor()`, `ceil()`, `trunc()`, `fract()` | `float` | |
| `round()` | `float` | Halves go away from zero |
| `nan?()`, `inf?()`, `finite?()` | `float` | |
| `exp()`, `exp2()`, `ln()`, `log($base)`, `log2()`, `log10()` | `float` | Exponentials and logarithms |
| `sin()`, `cos()`, `tan()`, `asin()`, `acos()`, `atan()`, `atan2($x)` | `float` | Angles are in radians |
| `sinh()`, `cosh()`, `tanh()` | `float` | Hyperbolic functions |
| `copy_sign($other)` | `float` | The number with the sign of `$other`, as in `3.5.copy_sign(-2.0)`, which is -3.5. The sign of -0.0 counts, so `1.0.copy_sign($x)` tells it from 0.0 |
| `hypot($other)`, `to_radians()`, `to_degrees()` | `float` | |
| `wrapping_add($x)`, `wrapping_sub($x)`, `wrapping_mul($x)` | `int` | Drops the bits that do not fit |
| `checked_add($x)`, `checked_sub($x)`, `checked_mul($x)` | `int` | An `option`, `none` on overflow |
| `to_hex()`, `to_binary()` | `int` | A `str` without a prefix. Negative numbers show their bits |

### `char`

| Method | |
| --- | --- |
| `alphabetic?()`, `alphanumeric?()`, `whitespace?()`, `uppercase?()`, `lowercase?()` | By the rules of Unicode |
| `digit?()` | `0` to `9` only |
| `ascii?()` | Whether it is an ASCII character (`0` to `127`) |
| `between?($range)` | Whether it is in a [range](#ranges) of `char`s |
| `to_upper()`, `to_lower()` | A `char`, unchanged if its other form takes several |

### `str`

Positions and lengths count `char`s and are `int`s.

| Method | |
| --- | --- |
| `len()`, `byte_len()` | |
| `to_bin(): bin` | The text in UTF-8 |
| `empty?()`, `ascii?()` | |
| `graphemes(): seq<str>` | The letters that a reader sees |
| `to_seq(): seq<char>` | |
| `contains?($s)`, `starts_with?($s)`, `ends_with?($s)` | |
| `matches?($re: regex): bool` | Whether the text matches a [`regex`](#regex) |
| `to_upper()`, `to_lower()`, `trim()` | |
| `split($by: str): arr<str>` | With `""`, one `str` for each `char` |
| `replace($old, $new)` | Replaces all of them |
| `slice($start, $end)` | Leaves out the `char` at `$end`. A bad position stops the program |
| `repeat($times): str` | The text this many times. A negative number stops the program |
| `pad_start($len, $fill: char = ' '): str`, `pad_end(..)` | Fills it up in front or behind until it has `$len` `char`s. A text that is long enough stays as it is |
| `natural(): str.NaturalKey` | [What to sort by](#natural-order) so that `img2` comes before `img10` |
| `parse<T>(): result<T, str>` | Reads a number, `bool`, `char`, `uuid`, `dur` or `instant`. The whole text must fit |
| `push!($c: char)` | |

```
print("-".repeat(9))                                 //> ---------
print("7".pad_start(3, '0'))                         //> 007
print("Ann".pad_end(6, '.') + "12".pad_start(3))     //> Ann... 12
```

A text from `repeat`, `pad_start` or `pad_end` that the system has no memory for stops the program.

#### Natural order

A `str` is sorted `char` by `char`, which puts `img10` before `img2`. `natural` gives a key for `sort_by` in which numbers go by their value:

```
$files := ["img10.png", "img2.png", "img02.png", "img1.png"]
print($files.sort_by(|$f| $f.natural()))    //> ["img1.png", "img2.png", "img02.png", "img10.png"]
```

- A number is a run of the digits `0` to `9`, of any length. `-` and `.` are text, so `1.10` comes after `1.9`.
- Zeros in front of a number only count if two texts are the same without them. The one with fewer zeros in its first number that differs comes first.
- All other text is compared as in `sort`, so `B` comes before `a`. `$f.to_lower().natural()` ignores that.

An [`fs.Path`](#paths) has a `natural` of its own, which goes folder by folder.

The key is a `str.NaturalKey`. It has `==` and `<`, and can be a part of a larger key, as in `$photos.sort_by(|$p| ($p.album, $p.name.natural()))`. It is no `str`, has no `Codec`, and `print` shows it as `str.NaturalKey { text: "img2.png" }`.

### `bin`

A `bin` holds raw bytes. It can be indexed with `$b[i]` (giving an `int` from 0 to 255), sliced with `$b[1..<3]`, joined with `+` and `+=`, compared, sorted, used as a key of a `map`, looped over (`for $byte in $b`), and written to JSON as a base64 string. `print` shows it in hex as `bin(89504e47)`, and buffers longer than 32 bytes show the first 8 bytes and total length.

```
fn main() {
  $png := b"\x89PNG"
  print(($png, $png.len(), $png[0], $png.to_hex()))   //> (bin(89504e47), 4, 137, "89504e47")
  print(bin.from_hex("6869").unwrap().to_str())       //> ok("hi")
  print(Json.encode($png))                            //> "iVBORw=="
  print(Json.decode<bin>("\"iVBORw==\""))             //> ok(bin(89504e47))
}
```

| Function or method | |
| --- | --- |
| `bin.new(): bin` | An empty `bin`, like `b""` |
| `bin.from_arr($bytes: arr<int>): bin` | From a list of bytes. A number that is not from 0 to 255 stops the program |
| `bin.from_str($text: str): bin` | The text in UTF-8, like `$text.to_bin()` |
| `bin.from_hex($text: str): result<bin, str>` | Reads hex in either case |
| `bin.from_base64($text: str): result<bin, str>` | Reads standard base64 |
| `len()`, `empty?()` | |
| `get($i): option<int>` | |
| `slice($start, $end): bin` | Leaves out the byte at `$end`. A bad position stops the program |
| `contains?($other: bin)`, `starts_with?($other: bin)`, `ends_with?($other: bin)` | |
| `to_str(): result<str, str>` | Decodes UTF-8 |
| `to_arr(): arr<int>` | |
| `to_hex(): str`, `to_base64(): str` | Lowercase hex or standard base64 |
| All methods of [`Iter`](#iter) | The items are `int` |
| `push!($byte: int)`, `append!($other: bin)`, `clear!()` | |
| `@b[$i] = $byte` | Replaces one byte. As with `push!`, a number that is not from 0 to 255 stops the program. There is no `@b[$i] += 1` and no `&@b[$i]` |

### `uuid`

A `uuid` is a 128-bit identifier as RFC 9562 defines it. It can be compared, sorted, used as a key of a `map`, written to JSON, and taken in a route, query or form.

```
fn main() {
  $id := try! uuid.parse("f81d4fae-7dec-11d0-a765-00a0c91e6bf6")
  print($id.version())                          //> some(1)
  print($id.to_bin().len())                     //> 16
  print(uuid.from_bin($id.to_bin()) == ok($id))   //> true
  print(uuid.NIL.nil?())                        //> true
  print(uuid.v7().version())                    //> some(7)
}
```

| Constant, function or method | |
| --- | --- |
| `uuid.NIL`, `uuid.MAX` | The all-zero (`00000000-0000-0000-0000-000000000000`) and all-ones (`ffffffff-ffff-ffff-ffff-ffffffffffff`) UUIDs |
| `uuid.v4(): uuid` | A random UUID |
| `uuid.v7(): uuid` | A UUID that starts with the time. Each is greater than the last one made by the program |
| `uuid.parse($text: str): result<uuid, str>` | Reads the hyphenated form in either case, as `$text.parse<uuid>()` does |
| `uuid.from_bin($bytes: bin): result<uuid, str>` | Reads 16 bytes in big-endian order |
| `nil?(): bool` | Whether it is `uuid.NIL` |
| `to_bin(): bin` | Its 16 bytes in big-endian order |
| `version(): option<int>` | The RFC 9562 version, or `none` for `uuid.NIL`, `uuid.MAX` and non-RFC variants |
| `timestamp(): option<instant>` | The timestamp of a version 7 UUID, `none` for any other |

### `secret`

A `secret` is a text that must not get into a log, such as a password or a key:

```
struct Login impl Codec {
  name: str
  password: secret
}

fn main() {
  $login := Login { name: "Ana", password: secret.new("hunter2") }
  print($login)                                    //> Login { name: "Ana", password: *** }
  print($"Password: {$login.password}")            //> Password: ***
  print($login.password.reveal())                  //> hunter2
  print($login.password == secret.new("hunter"))   //> false
  print(Json.encode($login))                       //> {"name":"Ana","password":"***"}
}
```

| Function or method | |
| --- | --- |
| `secret.new($text: str): secret` | For one from an environment variable, there is [`env.require_secret`](#env) |
| `reveal(): str` | The text |
| `len(): int` | Number of `char`s |
| `empty?(): bool` | |
| `trim(): secret` | Without leading or trailing whitespace, still as a `secret` |
| `prepend($prefix: str): secret`, `append($suffix: str): secret` | Adds text before or after, still as a `secret` |
| `prepend!($prefix: str)`, `append!($suffix: str)` | The same, changing the variable in place |

- A `secret` is not a `str`, so passing one where a `str` is expected is an error before the program runs. To search a program for `reveal` and `to_hmac_key` shows every place where a text gets out. The second is for keys of [`hash`](#hash), and a file can only call it on a `secret` if it names the trait `hash.HmacKey`.
- `Json.decode` reads one from a string. `Json.encode` writes `"***"`, so a route can return a whole `Login`. This also goes for what a program sends to another server as JSON, so a login there needs `reveal()`.
- `==` takes equally long wherever two secrets differ, so that nobody can guess one letter by letter. Only their lengths may show. A `secret` has no order and cannot be a key of a `map`, or a part of an address or a form.

In memory, a `secret` is a text like any other. So it does not help against somebody who gets to see the memory of the program, as in a crash dump.

What `reveal()` gives is a normal `str`. Use it right where it is needed, as in `with_header("X-Api-Key", $key.reveal())`, so that it does not end up in something that is printed. For headers and proxies that hold a secret, `http.Request` and `http.Client` have `with_secret_header($name, $value: secret)`, `with_added_secret_header($name, $value: secret)` (which keep custom header names redacted when printed or in errors), `with_bearer($token: secret)`, and `Client.with_proxy($proxy: secret)`.

### `regex`

A `regex` is a compiled regular expression with guaranteed linear-time matching (no catastrophic backtracking). Literals are written `/pattern/flags` and checked before the program runs. Inside `/.../`, `\/` is a literal `/`, while `/` inside a character class `[...]` needs no escape. Optional trailing flags are `i` (case-insensitive), `m` (multiline `^`/`$`), `s` (`.` matches `\n`), and `x` (ignore whitespace and `#` comments).

```
fn main() {
  print("id-42" is /\d+/)                           //> true
  $m := /(?<y>\d{4})-(\d{2})/.find("on 2026-12")
  print($m.unwrap().named("y"))                     //> some("2026")
  print($m.unwrap().group(2))                       //> some("12")
  print(/\d+/.replace("a1 b22", "#"))               //> a# b#
  $line := match "GET /users/7" {
    /^GET \/users\/\d+$/ => "user"
    _ => "other"
  }
  print($line)                                      //> user
}
```

| Function or method | |
| --- | --- |
| `regex.new($pattern: str, $ignore_case: bool = false, $multiline: bool = false, $dot_all: bool = false, $ignore_whitespace: bool = false): result<regex, str>` | Compiles a pattern at run time |
| `regex.escape($text: str): str` | Escapes all regular expression metacharacters |
| `pattern(): str` | The pattern text |
| `matches?($text: str): bool` | Whether the pattern matches anywhere in `$text` |
| `full_match?($text: str): bool` | Whether the entire `$text` matches |
| `find($text: str): option<regex.Match>` | The first match |
| `find_all($text: str): arr<regex.Match>` | All non-overlapping matches |
| `split($text: str): arr<str>` | Splits `$text` on every match |
| `replace($text: str, $with: str): str` | Replaces all matches with literal `$with` |
| `replace_first($text: str, $with: str): str` | Replaces the first match with literal `$with` |
| `replace_with($text: str, $f: fn(regex.Match): str): str` | Replaces all matches using `$f` |
| `replace_first_with($text: str, $f: fn(regex.Match): str): str` | Replaces the first match using `$f` |

`regex.Match` has `text: str`, `start: int`, `end: int` (counting `char`s, so `$text.slice($m.start, $m.end) == $m.text`), `group($n: int): option<str>` (`0` is the whole match, `1` and up are capture groups), `groups(): arr<option<str>>` (capture groups `1` and up), and `named($name: str): option<str>`.

`regex` values can be compared with `==` (comparing pattern and flags) and used as `map` keys. A `regex` literal or constant can also stand as a [pattern](#8-patterns) against a `str` in `match` and `is`.

### `arr<T>`

| Method | |
| --- | --- |
| `len()`, `empty?()` | |
| `get($i): option<T>` | |
| `contains?($x)` | |
| `slice($start, $end)` | Leaves out the item at `$end`. A bad position stops the program. [`$xs[1...3]`](#slices) takes a range |
| `join($between: str, $prefix: str = "", $suffix: str = ""): str` | For `str` and `char`. `$prefix` and `$suffix` go once around the whole text |
| All methods of [`Iter`](#iter) | `map`, `filter`, `take`, `first` and more |
| `last(): option<T>` | |
| `push!($x)`, `pop!(): option<T>` | At the end |
| `append!($other: arr<T>)` | Adds all items of `$other` at the end |
| `insert!($i, $x)`, `remove!($i): T` | A bad position stops the program |
| `sort(): arr<T>`, `sort_by($key): arr<T>` | A sorted copy, the lowest first. Equal items keep their order |
| `reverse(): arr<T>` | A copy with the last item first |
| `sort!()`, `sort_by!($key)`, `reverse!()` | The same, changing the `arr` in place |
| `clear!()` | |

```
fn main() {
  $names := ["Ann", "Bo", "Cy"]
  print($names.join(", "))                            //> Ann, Bo, Cy
  print($names.join(", ", prefix: "[", suffix: "]"))  //> [Ann, Bo, Cy]
  print($names.slice(0, 0).join(", ", prefix: "[", suffix: "]"))  //> []
}
```

### `map<K, V>`

| Method | |
| --- | --- |
| `len()`, `empty?()` | |
| `get($key): option<V>` | |
| `contains_key?($key)` | |
| `keys(): arr<K>`, `values(): arr<V>` | |
| All methods of [`Iter`](#iter) | The items are pairs, `(K, V)` |
| `filter($f)` | A `map`. `$f` takes a pair: <code>&#124;($key, $value)&#124; ..</code> |
| `map_values($f)` | A `map`. `$f` takes only the value |
| `remove!($key): option<V>` | |
| `clear!()` | |

### `seq<T>`

| Method | |
| --- | --- |
| `map($f)`, `filter($f)`, `take($n)`, `skip($n)`, `take_while($f)`, `enumerate()` | Another `seq`, still lazy |
| `flat_map($f)` | `$f` gives a `seq` for each item, and all are joined |
| `to_arr()`, `count()`, `fold($start, $f)`, `all?($f)` | Go through all items, or for `all?` until one does not fit |
| `first()`, `find($f)`, `any?($f)` | Stop at the first item that fits |

These go before those of [`Iter`](#iter), which would give an `arr`.

### `range<T>`

| Method | |
| --- | --- |
| `contains?($x)` | Whether it is in the range. NaN never is |
| `to_seq(): seq<T>` | Only for `int`s and `char`s |
| All methods of `seq` | The same |

### `task<T>`

| Method | |
| --- | --- |
| `wait(): T` | Waits until the [task](#15-tasks) has ended, and gives its result |
| `wait_for($longest: dur): option<T>` | The same, but [cancels](#cancelling-a-task) it and gives `none` if it takes longer |
| `wait_or_stop(): option<T>` | The same, but cancels it and gives `none` if the program is asked to [stop](#stopping-cleanly) |

### `option<T>`

| Method | |
| --- | --- |
| `some?()`, `none?()` | |
| `unwrap()`, `expect($message)` | Stops the program on `none` |
| `unwrap_or($x)`, `unwrap_or_else($f)` | |
| `or($other)` | Itself, or the other `option` if it is `none` |
| `map($f)`, `and_then($f)` | `$f` gives a value, or an `option` |
| `ok_or($error): result<T, E>` | |

### `result<T, E>`

| Method | |
| --- | --- |
| `ok?()`, `err?()` | |
| `unwrap()`, `expect($message)` | Stops the program on `err` |
| `unwrap_or($x)`, `unwrap_or_else($f)` | `$f` takes the error |
| `map($f)`, `map_err($f)`, `and_then($f)` | |
| `ok(): option<T>`, `err(): option<E>` | |

### `once<T>`

A cell initialized at most once, even through a plain `$self` (for example in an `http` handler taking `$app`). Copies of the enclosing struct share the same cell. If several [tasks](#15-tasks) call `get_or_init` or `get_or_try_init` while the first is still running, the others wait for it instead of running the initializer again. If the initializer returns `err`, panics or is cancelled, the cell stays empty and a waiting task retries. Reading the same cell from inside its own initializer stops the program.

`once<T>` is restricted at compile time so a cached value always comes from one predictable source:

- It can only appear directly as a private field of a struct (no `pub`, not in parameters, results, locals or nested types).
- `once.new()` can only appear directly as the initializer of that field in a struct literal.
- The field can only be accessed as `$self.<field>.get()`, `.get_or_init(..)` or `.get_or_try_init(..)` inside methods of its struct (including trait implementations).
- Each `once` field can have at most one `get_or_init` or `get_or_try_init` call across the struct, and its initializer can only use `self` (no method parameters or other outer locals).

| Function | |
| --- | --- |
| `once.new(): once<T>` | An empty cell (only directly inside a struct literal field) |

| Method | |
| --- | --- |
| `get(): option<T>` | The cached value, or `none` if it has not been initialized yet |
| `get_or_init($init: fn(): T): T` | Returns the cached value, or runs `$init` once to compute and cache it |
| `get_or_try_init<E>($init: fn(): result<T, E>): result<T, E>` | Like `get_or_init`, caching only `ok` and leaving the cell empty on `err` |

```
struct Config {
  name: str
  banner: once<str>

  pub fn new($name: str): self { self { name: $name, banner: once.new() } }
  pub fn banner($self): str { $self.banner.get_or_init(|| $"hello {$self.name}") }
}

fn main() {
  $cfg := Config.new("cardinal")
  print($cfg.banner())    //> hello cardinal
}
```

### `lazy<T>`

A value computed at most once, on the first `get()`. Unlike `once<T>`, `lazy<T>` is a normal struct that can be stored anywhere, returned from functions and shared across copies and tasks.

| Function | |
| --- | --- |
| `lazy.new($init: deferred fn(): T): lazy<T>` | Stores `$init` without running it |

| Method | |
| --- | --- |
| `get(): T` | Returns the cached value, running the initializer on the first call |
| `loaded?(): bool` | Whether the value has already been computed |

```
$answer := lazy.new(|| 6 * 7)
print($answer.loaded?())    //> false
print($answer.get())        //> 42
print($answer.loaded?())    //> true
```

### `dur`

A length of time, which can be negative. A day in it is always 24 hours. It can be [written out](#durations), as in `250ms`.

| Function | |
| --- | --- |
| `dur.from_days($n)`, `from_hours`, `from_mins`, `from_secs`, `from_millis`, `from_micros`, `from_nanos` | `$n` is an `int` |
| `dur.parse($text: str): result<dur, str>` | Reads an ISO 8601 duration such as `"PT30S"`, `"P1DT2H"` or `"-PT0.25S"` |
| `dur.ZERO` | |

| Method | |
| --- | --- |
| `to_days()`, `to_hours()`, `to_mins()`, `to_secs()`, `to_millis()`, `to_micros()`, `to_nanos(): int` | The whole length in that unit, without decimals |
| `to_secs_float(): float` | |
| `$a + $b`, `$a - $b`, `$a * $n`, `$a / $n` | The same as `$a.add($b)`, `$a.sub($b)`, `$a.mul($n)` and `$a.div($n)` |
| `add($duration)`, `sub($duration)`, `mul($n)`, `div($n): dur` | `$n` is an `int` |

```
fn main() {
  @pause := 100ms
  for $try in 1...3 {
    print($"try {$try}, then wait {@pause}")
    @pause *= 2
  }
  //> try 1, then wait 100ms
  //> try 2, then wait 200ms
  //> try 3, then wait 400ms
}
```

The duration is always on the left of `*` and `/`, so `2 * 5s` and `2 / 5s` are errors. A `-` can stand in front of one that is written out, as in `-5s`. For a variable, write `$d * -1`.

It is shown as in `1d 2h 30m 4.5s`, `250ms` or `-(1h 30m)`. In JSON, routes and queries, it is an ISO 8601 duration string such as `"PT30S"`, `"PT1H30M"` or `"-PT0.25S"` (years, months and weeks are rejected when reading, as their length varies).

### `instant`

A point in time, the same everywhere, in nanoseconds since 1970 UTC. It can be [written out](#instants) as `i"2026-12-27T12:00:00Z"` or `i"2026-12-27 12:00Z"`, compared, sorted, used as a key of a `map`, written to JSON (with subseconds when present), and taken in a route, query or form.

| Constant, function or method | |
| --- | --- |
| `instant.now()` | The time by the clock of the system, which can be set back |
| `instant.parse($text): result<instant, str>` | Reads RFC 3339 / ISO 8601, as in `2026-12-27T12:00:00Z`, `2026-12-27 12:00Z` or `2026-12-27T21:00:00.5+09:00`, with up to 9 decimals |
| `instant.from_epoch_secs($n)`, `from_epoch_millis`, `from_epoch_micros`, `from_epoch_nanos` | The time that long after 1970 began in UTC, or before it if `$n` is negative. `$n` is an `int`, so nanoseconds reach from 1677 to 2262 |
| `instant.EPOCH` | `1970-01-01T00:00:00Z` |
| `instant.MIN`, `instant.MAX` | `-292277022657-01-27T08:29:52Z` and `+292277026596-12-04T15:30:07.999999999Z` |
| `instant.FAR_PAST`, `instant.FAR_FUTURE` | `1000-01-01T00:00:00Z` and `9999-12-31T23:59:59.999999Z` |
| `to_epoch_secs()`, `to_epoch_millis()`, `to_epoch_micros()`, `to_epoch_nanos()` | The other way round. They round down. What does not fit in an `int` stops the program, which for nanoseconds is a time before 1677 or after 2262 |
| `$t + $duration: instant`, `$a - $b: dur` | The same as `$t.add($duration)` and `$a.since($b)`. `@t += $duration` works too. For an earlier `instant`, there is only `$t.sub($duration)` |
| `add($duration)`, `sub($duration): instant` | |
| `checked_add($duration)`, `checked_sub($duration): option<instant>` | |
| `saturating_add($duration)`, `saturating_sub($duration): instant` | `instant.MIN` or `instant.MAX` if it would go beyond |
| `clamp($earliest = instant.MIN, $latest = instant.MAX): instant` | The nearer end if it is outside the two. One end can be left out, as in `$t.clamp(latest: $end)`. If `$earliest` is after `$latest`, it stops the program |
| `since($other): dur` | Negative if `$other` is later |

### `time`

This module comes with the interpreter. `use time` brings it in, or `use time.Date` one of its types. Lengths of time (`dur`) and points in time (`instant`) are built-in types and need no `use`.

| Function | |
| --- | --- |
| `time.sleep($duration: dur)` | Waits for at least that long. See [waiting](#waiting) |

| Type | Is | Shown as |
| --- | --- | --- |
| `Date` | A day, without a time zone | `2026-12-27` |
| `DateTime` | A point in time as the clocks of a time zone show it | `2026-12-27T21:00:00+09:00[Asia/Tokyo]` |
| `TimeZone` | The rules for the clocks in one place | `Asia/Tokyo` |
| `Stopwatch` | Measures elapsed time | |
| `Timer` | Counts down a duration | |
| `Clock` | A trait for telling the current time (`SystemClock`, `FixedClock`, `VirtualClock`, `OffsetClock`) | |
| `Weekday` | An enum, from `monday` to `sunday` | `sunday` |

```
use time.{Date, DateTime, Stopwatch, TimeZone}

struct Order impl Codec { id: int, created_at: instant }

fn main() {
  $t := i"2026-12-27T21:00:00+09:00"
  print($t)                                      //> 2026-12-27T12:00:00Z
  print($t + 90m)                                //> 2026-12-27T13:30:00Z
  print(Json.encode(Order { id: 1, created_at: $t }))
  //> {"id":1,"created_at":"2026-12-27T12:00:00Z"}

  $york := try! TimeZone.new("America/New_York")
  $meeting := try! DateTime.new(2026, 3, 7, hour: 9, minute: 30, zone: $york)
  print($meeting)                                //> 2026-03-07T09:30:00-05:00[America/New_York]
  print($meeting.instant())                      //> 2026-03-07T14:30:00Z
  // The clocks change that night. It is still at 09:30, 23 hours later.
  print($meeting.add_days(1))                    //> 2026-03-08T09:30:00-04:00[America/New_York]
  print($meeting.add_days(1).since($meeting))    //> 23h

  print($york.at($t).hour())                     //> 7
  print(DateTime.now($york).date() > $meeting.date())   //> true

  $born := try! Date.new(1990, 12, 28)
  print($born.weekday())                         //> friday
  print(try! Date.parse("2026-12-27").years_since($born))     //> 35

  $watch := Stopwatch.start()
  print($watch.elapsed() < 1m)                   //> true
}
```

All times are in nanoseconds. The seconds since 1970 fit in an `int`, which is about 292 billion years each way. Leap seconds are not counted.

Math that would go beyond stops the program, as math with integers does. The methods with `checked_` in front give `none` instead, and those with `saturating_` the first or the last time there is:

```
use time.{DateTime, TimeZone}

fn main() {
  $long := dur.from_days(200_000_000_000_000)
  $t := i"2026-12-27T12:00:00Z"
  print($t.checked_add($long))                   //> none
  print($t.saturating_add($long))                //> +292277026596-12-04T15:30:07.999999999Z
  print($t.saturating_add($long) == instant.MAX)   //> true

  $tokyo := try! TimeZone.new("Asia/Tokyo")
  print(DateTime.max($tokyo).instant() == instant.MAX)   //> true

  $end := i"2026-12-31T00:00:00Z"
  print($t.add(dur.from_days(30)).clamp(latest: $end))   //> 2026-12-31T00:00:00Z
}
```

The first and the last `DateTime` are the same points in time in every zone, so an `instant` always has a `DateTime`, and a `DateTime` always has a `Date`.

Few databases and languages can hold the ends of that range. `FAR_PAST` and `FAR_FUTURE` are for them, as in `expires_at: instant.FAR_FUTURE` for what never expires. They are plain points in time, and not limits. `FAR_PAST` is in the year 1000 because of MySQL, whose `DATETIME` [supports no earlier years](https://dev.mysql.com/doc/refman/8.4/en/date-and-time-type-syntax.html). In MySQL, the type of the column matters:

| Column | `FAR_PAST` | `FAR_FUTURE` |
| --- | --- | --- |
| `DATETIME(6)` | Fits | Fits |
| `DATETIME`, `DATETIME(3)` | Fits | Does not fit. MySQL [rounds the decimals](https://dev.mysql.com/doc/refman/8.4/en/fractional-seconds.html) up to the year 10000 and refuses it. Without its strict mode, it stores `0000-00-00 00:00:00` instead. With its mode `TIME_TRUNCATE_FRACTIONAL` it cuts them off, and the value fits |
| `TIMESTAMP` | Does not fit | Does not fit. It ends in 2038 |

Years from 0 to 9999 are written with four digits. Others have a sign and at least six digits, as in `+010000-01-01` and `-000001-12-31`, which is also the form of JavaScript.

What can be wrong gives a `result`: numbers that are no day or no time, names of time zones, and text.

| `Date` | |
| --- | --- |
| `Date.new($year, $month, $day): result<Date, str>` | |
| `Date.parse($text): result<Date, str>` | Reads `2026-12-27` |
| `Date.MIN`, `Date.MAX` | The earliest and latest representable dates |
| `year()`, `month()`, `day(): int`, `weekday(): Weekday` | |
| `days_in_month(): int` | |
| `add_days($n)`, `add_months($n)`, `add_years($n): Date` | `$n` can be negative. A month that is too short gives its last day: one month after January 31 is February 28 or 29, and one year after February 29 is February 28 |
| `checked_add_days($n)`, `checked_add_months($n)`, `checked_add_years($n): option<Date>` | |
| `saturating_add_days($n)`, `saturating_add_months($n)`, `saturating_add_years($n): Date` | `Date.MIN` or `Date.MAX` if it would go beyond |
| `clamp($earliest = Date.MIN, $latest = Date.MAX): Date` | As for an `instant` |
| `days_since($other)`, `months_since($other)`, `years_since($other): int` | How many are complete. Negative if `$other` is later |
| `at($hour = 0, $minute = 0, $second = 0, $nanosecond = 0, $zone = TimeZone.UTC): result<DateTime, str>` | That day at a time |
| `start_of_day($zone = TimeZone.UTC): DateTime` | Midnight, or the first time after it if the clocks of `$zone` skip midnight |

| `DateTime` | |
| --- | --- |
| `DateTime.new($year, $month, $day, $hour = 0, $minute = 0, $second = 0, $nanosecond = 0, $zone = TimeZone.UTC): result<DateTime, str>` | |
| `DateTime.from_instant($instant, $zone = TimeZone.UTC): DateTime` | That `instant` as the clocks of `$zone` show it |
| `DateTime.now($zone = TimeZone.local())` | |
| `DateTime.min($zone = TimeZone.UTC)`, `DateTime.max($zone = TimeZone.UTC)` | `instant.MIN` and `instant.MAX` in that zone |
| `DateTime.EPOCH`, `DateTime.FAR_PAST`, `DateTime.FAR_FUTURE` | Those of `instant`, in UTC |
| `DateTime.from_epoch_secs($n, $zone = TimeZone.UTC)`, `from_epoch_millis`, `from_epoch_micros`, `from_epoch_nanos` | As for an `instant`, in that zone |
| `to_epoch_secs()`, `to_epoch_millis()`, `to_epoch_micros()`, `to_epoch_nanos()` | As for an `instant`. The zone makes no difference |
| `DateTime.parse($text): result<DateTime, str>` | Reads what an `instant` does, and keeps the offset as its zone. The name of a zone can follow in brackets |
| `DateTime.parse_local($text, $zone = TimeZone.UTC): result<DateTime, str>` | Reads a date and a time without a zone, as in `2026-12-27T21:00`. The seconds can be left out |
| `year()`, `month()`, `day()`, `hour()`, `minute()`, `second()`, `nanosecond(): int`, `weekday()`, `date()` | What the clocks and calendars there show |
| `zone(): TimeZone`, `offset(): dur` | The offset is how far the clocks are ahead of UTC at that time |
| `instant(): instant` | |
| `to_zone($zone): DateTime` | The same point in time |
| `add($duration)`, `sub($duration)`, `since($other)`, `checked_add($duration)` and the like | As for an `instant`, by the time that passes |
| `clamp($earliest = DateTime.min(), $latest = DateTime.max()): DateTime` | As for an `instant`. The time zone stays the same |
| `add_days($n)`, `add_months($n)`, `add_years($n): DateTime` | As for a `Date`, at the same time by the clocks there |
| `checked_add_days($n)`, `checked_add_months($n)`, `checked_add_years($n): option<DateTime>` | |
| `saturating_add_days($n)`, `saturating_add_months($n)`, `saturating_add_years($n): DateTime` | The `DateTime.min` or `DateTime.max` of its zone if it would go beyond |

When clocks go forward they skip some times, and when they go back they show some twice. A time that is skipped becomes one that much later, so 02:30 is 03:30. One that is shown twice is the first of the two.

Months differ in length, so adding one month twice can give another day than adding two. Count dates that repeat, such as those of a monthly bill, from the first one, or the 31st becomes the 28th for good:

```
use time.{Date, TimeZone}

fn main() {
  $first := try! Date.new(2026, 1, 31)
  print($first.add_months(1).add_months(1))      //> 2026-03-28
  print($first.add_months(2))                    //> 2026-03-31
  print((1...3).map(|$n| $first.add_months($n)).to_arr())   //> [2026-02-28, 2026-03-31, 2026-04-30]

  $leap := try! Date.new(2028, 2, 29)
  print($leap.add_years(1))                      //> 2029-02-28

  $t := i"2026-01-31T20:00:00Z"
  $tokyo := try! TimeZone.new("Asia/Tokyo")
  print($tokyo.at($t).add_months(1))             //> 2026-03-01T05:00:00+09:00[Asia/Tokyo]
}
```

An `instant` has no days, months or years to add, because these depend on the time zone. `$zone.at($t)` or `DateTime.from_instant($t, $zone)` gives the `DateTime` that has them, and its `instant()` leads back. In the last line it is already February 1 in Tokyo.

A `DateTime` is ordered by its point in time, but `==` compares the zone too. Compare `$a.instant() == $b.instant()` to leave it out.

| `TimeZone` | |
| --- | --- |
| `TimeZone.new($name): result<TimeZone, str>` | A name such as `Asia/Tokyo`, in capitals or not, or an offset such as `+09:00` |
| `TimeZone.UTC` | |
| `TimeZone.local()` | That of the computer, see below |
| `name(): str` | |
| `at($instant): DateTime` | That `instant` in this time zone |
| `offset($instant): dur` | How far its clocks are ahead of UTC then |

The rules come from the time zone data of the system. If it has none, they come from a copy in the interpreter. A program reads the rules of each zone once, when it first needs them, and keeps them until it ends. Data that is updated while it runs counts from its next start.

`TimeZone.local()` takes the first of these that there is:

1. The environment variable `TZ`. It is a name such as `Asia/Tokyo`, the path of a file with time zone data, or a rule such as `EST5EDT,M3.2.0,M11.1.0`. An empty one is UTC. Anything else stops the program, as times in the wrong zone are hard to notice.
2. `/etc/localtime`, which is mostly a link to a file such as `/usr/share/zoneinfo/Asia/Tokyo`. The name of the zone comes from that path.
3. UTC, as in many containers.

A program looks for it once, when it first needs it. From then on it stays the same until the program ends, also if the system gets another one. A rule or a file that does not tell the name of its zone gives one with the name `local`, and a `DateTime` in it is shown with its offset only, as in `2026-12-27T07:00:00-05:00`.

A `Stopwatch` uses a clock that never goes back. It counts in nanoseconds, or in the finest steps that the system has, and nothing is rounded. Starting and reading it adds about 0.1 microseconds of its own. To time something as short as that, measure many runs of it at once.

| `Stopwatch` | |
| --- | --- |
| `Stopwatch.start()` | A new one, which runs |
| `elapsed(): dur` | What it has measured so far |
| `running?()` | |
| `stop!(): dur` | Stops it, and gives what it has measured |
| `resume!()` | Goes on after a `stop!` |
| `restart!(): dur` | Starts from zero again, and gives what it had measured. No time is lost in between, so laps add up |

A `Timer` counts down a `dur` by the same monotonic clock. It never changes; start a new one to change or restart the duration, or wrap it in `option<Timer>` when a trigger can be cleared.

| `Timer` | |
| --- | --- |
| `Timer.start($duration: dur)` | Starts a countdown. Negative durations are clamped to `0s` |
| `duration(): dur` | The duration it was started with |
| `elapsed(): dur` | Time elapsed since `start` |
| `remaining(): dur` | Time left until it expires, or `0s` once expired |
| `expired?(): bool` | `true` once `remaining()` reaches `0s` |
| `wait()` | Sleeps for `remaining()` (same task behavior as `time.sleep`) |
| `wait_or_stop(): bool` | Sleeps for `remaining()`, returning `false` early if Ctrl+C or `SIGTERM` is requested (`true` if the timer finished). Counts as a call of [`proc.stop_requested?`](#stopping-cleanly) |

```
use time.Timer

fn main() {
  $timer := Timer.start(20ms)
  print($timer.duration())                       //> 20ms
  print($timer.remaining() <= 20ms)              //> true
  $timer.wait()
  print($timer.expired?())                       //> true
  print($timer.remaining())                      //> 0s
}
```

`Clock` is a trait for code that should work with a real clock in production and a controlled clock in tests or tools. Store `any Clock` in application state or pass `Clock` as a parameter:

| `Clock` | |
| --- | --- |
| `now(): instant` | The current point in time (required) |
| `zone(): TimeZone` | The clock's time zone (defaults to `TimeZone.UTC`) |
| `now_local(): DateTime` | `now()` in the clock's time zone |

| Implementation | Behavior |
| --- | --- |
| `SystemClock.new($zone = TimeZone.local())` / `SystemClock.UTC` | Delegates to `instant.now()` |
| `FixedClock.new($at: instant, $zone = TimeZone.UTC)` | Always returns `$at` |
| `VirtualClock.new($start: instant, $zone = TimeZone.UTC)` | Starts at `$start`; moves on `advance!($duration)` or `set!($at)` |
| `OffsetClock.new($offset: dur, $zone = TimeZone.UTC)` / `OffsetClock.starting_at($at: instant, $zone = TimeZone.UTC)` | Shifts `instant.now()` by a fixed `offset()`, while time keeps ticking normally |

```
use time.{Clock, FixedClock, TimeZone, VirtualClock}

fn expired?($clock: Clock, $until: instant): bool { $clock.now() >= $until }

fn main() {
  @clock := VirtualClock.new(i"2026-12-27T12:00:00Z")
  $deadline := i"2026-12-27T13:00:00Z"
  print(expired?(@clock, $deadline))             //> false
  @clock.advance!(1h)
  print(expired?(@clock, $deadline))             //> true
  $tokyo := try! TimeZone.new("Asia/Tokyo")
  print(FixedClock.new(i"2026-12-27T20:00:00Z", $tokyo).now_local().date())   //> 2026-12-28
}
```

`Date` and `DateTime` have an order, and can be keys of a `map`. They have no `+` or `-`, but methods for it, as in `$now.add(2h)`. Times are shown with 0, 3, 6 or 9 decimals.

In JSON, `Date`, `DateTime` and `TimeZone` are the text that `print` shows, and `Weekday` is its name.

#### Waiting

`time.sleep` pauses the [task](#15-tasks) that calls it, or the whole program if there are no others. It takes a `dur`, because a plain number would not say which unit it is in.

```
use time
use time.Stopwatch

fn main() {
  $watch := Stopwatch.start()
  time.sleep(20ms)
  print($watch.elapsed() >= 20ms)                //> true

  // Until a point in time. This one has passed, so there is no wait.
  $start := i"2026-12-27T12:00:00Z"
  time.sleep($start - instant.now())
  print("started")                               //> started
}
```

- It never waits for less than the duration, but the system can take a little longer to go on. Setting the clock makes no difference.
- With a duration of zero or a negative one there is no wait, but other tasks that are ready go first.
- What `print` has collected is written before the wait. If it cannot be written, because nobody reads it any more, the program stops there.
- Ctrl+C or a `SIGTERM` ends a program that sleeps, as at any other time. In one that uses [`proc.stop_requested?`](#stopping-cleanly), the sleep goes on, and `proc.stop_requested?(wait: 5s)` is a wait that a signal ends.
- In a function that answers an HTTP request, other requests are answered meanwhile. If it [changes the state](#many-requests-at-once), those that need the state wait too.

### `http`

This module comes with the interpreter. It lets a program answer HTTP requests, and [send them to other servers](#requests-to-other-servers). A function answers those that its `Route` names, and `http.serve` starts to listen:

```
use http
use http.{Error, Request, Response, Route, Status}

struct User impl Codec { id: int, name: str }
struct NewUser impl Codec { name: str }

struct App { users: map<int, User> }

#[Route.get("/users")]
fn list_users($app: App, $search: str = "", $limit: int = 20): arr<User> {
  $app.users.values().filter(|$u| $u.name.contains?($search)).take($limit)
}

#[Route.get("/users/{id}")]
fn show_user($app: App, $id: int): option<User> { $app.users.get($id) }

#[Route.post("/users")]
fn add_user(&@app: App, $request: Request, $new: NewUser): result<Response, Error> {
  if $new.name.empty?() { return err(Error.unprocessable("a user needs a name")) }
  $user := User { id: @app.users.len() + 1, name: $new.name }
  @app.users[$user.id] = $user
  ok(Response.new($request).with_status(Status.CREATED).with_json($user))
}

fn main() {
  @app := App { users: [:] }
  // `http.serve_with(&@app, port: 8080)` would answer clients. `handle_with` answers one request
  // without a network, which is of use in tests.
  $made := http.handle_with(&@app, Request.new(.post, "/users").with_body(NewUser { name: "Ana" }))
  print(($made.status, $made.body))        //> (201, "{\"id\":1,\"name\":\"Ana\"}")
  print(http.handle_with(&@app, Request.new(.get, "/users?search=n&limit=5")).body)
  //> [{"id":1,"name":"Ana"}]
  print(http.handle_with(&@app, Request.new(.get, "/users/2")).status)      //> 404
  print(http.handle_with(&@app, Request.new(.get, "/users/x")).body)
  //> {"error":"id: expected a number that fits in `int`, found \"x\""}
}
```

#### Routes

`Route` has `get`, `query`, `post`, `put`, `patch` and `delete`, each with a path. `{id}` in a path stands for one whole part of it, which cannot be empty. A path without names goes before one with names, so `/users/me` before `/users/{id}`, wherever the functions stand. Two functions cannot have the same route, but one function can have several. The functions can be in any module that the program uses, and need no `pub`.

What a parameter gets depends on its type and its name. All of this is checked before the program runs.

| Parameter | Gets |
| --- | --- |
| `&@app: App` | The state given to `serve_with`, to change it. All routes that take one share the same type |
| `$app: App` | The state, to read it. `App` must be the type that another route takes as `&@app`, or a struct or enum that is not `Codec` |
| `$request: Request` | The whole request |
| A name from the path | That part of the path |
| Another name, of a type that is text | What follows the `?`, as in `?limit=5`. An `option` can be missing, an `arr` takes all values of a name that is given several times, and any other needs a default or is required |
| Another name, of any other `Codec` type | The body, read as JSON. There can only be one, and none for `get`. With a default, the body can be empty |

`query` is for the method `QUERY` of HTTP ([RFC 10008](https://www.rfc-editor.org/rfc/rfc10008)). Like `get`, it reads something and changes nothing, but it can have a body, for searches that are too long or too private for a URL:

```cardinal
use http
use http.{Request, Route}

struct Search impl Codec { words: arr<str>, limit: int }

#[Route.query("/books")]
fn search($search: Search): str { $"{$search.limit} books about {$search.words.join(" and ")}" }

fn main() {
  $search := Search { words: ["sea", "ships"], limit: 5 }
  print(http.handle(Request.new(.query, "/books").with_json($search)).body)   //> "5 books about sea and ships"
}
```

Types that are text are `str`, `char`, `bool`, `uuid`, `dur`, `instant`, numbers, enums whose variants hold nothing and types that are written as one of these, such as `time.Date`.

| Function gives | Client gets |
| --- | --- |
| A `Codec` value | 200 and the value as JSON |
| `nothing` | 204 |
| `none` | 404 |
| A [`Response`](#responses) | That response |
| `err(..)` with an `Error` or a `Response` | That error or response |

These requests never reach a function:

| Request | Client gets |
| --- | --- |
| No route has this path | 404 |
| A route has this path, but for other methods | 405 |
| A parameter is missing or cannot be read | 400 |
| A `QUERY` has no `Content-Type` | 400 |
| The body is expected, but its `Content-Type` is not JSON | 415 |
| The method is not in `Method` | 501 |
| The body is larger than `max_body` | 413 |
| The body is not UTF-8 | 400 |
| The body takes longer than `body_timeout` to arrive, 30 seconds by default | 408 |

An error is sent as `{"error": "message"}`. A `HEAD` request is answered as a `get` without the body.

#### Responses

A route that only gives a value needs no `Response`. One that decides on the status, the headers or the kind of body takes the request and builds its response from it, step by step:

```
use http
use http.{Header, Request, Response, Route, Status}

struct NewUser impl Codec { name: str }
struct User impl Codec { id: int, name: str }

#[Route.post("/users")]
fn add_user($request: Request, $new: NewUser): Response {
  $user := User { id: 7, name: $new.name }
  Response.new($request)
    .with_status(Status.CREATED)
    .with_header(Header.LOCATION, $"/users/{$user.id}")
    .with_json($user)
}

#[Route.get("/me")]
fn me($request: Request): Response { Response.new($request).with_redirect("/users/7") }

fn main() {
  $made := http.handle(Request.new(.post, "/users").with_body(NewUser { name: "Ana" }))
  print(($made.status, $made.header("Location"), $made.body))
  //> (201, some("/users/7"), "{\"id\":7,\"name\":\"Ana\"}")

  $moved := http.handle(Request.new(.get, "/me"))
  print($"{$moved.request.method} {$moved.request.path}: {$moved.status}")    //> get /me: 302
}
```

`Response.new($request)` is the only way to make one. It starts with the status 200, no headers and an empty body, and each step gives a new `Response`:

| Method | Does |
| --- | --- |
| `with_status($status)` | Sets the status |
| `with_header($name, $value)`, `with_added_header($name, $value)` | Replaces a header of the same name, or leaves it and adds another one |
| `with_json($value)` | Sets the body to the value as JSON |
| `with_text($text)`, `with_html($html)` | Sets the body to this text or this page |
| `with_body($value)` | Sets the body to a [`Raw`](#bodies) or any other type with the trait `Body`, such as an image. Other values are sent as JSON |
| `with_redirect($to, $status = 302)` | Sends the client to another address, a `str` or a [`Uri`](#uri) |

Those that set the body also set its `Content-Type`.

#### Functions and types

| Function | Does |
| --- | --- |
| `serve($port: int = 8080, $host: str = "127.0.0.1", $max_body: int = 2_097_152, $keep_alive_timeout: dur = 75s, $body_timeout: dur = 30s, $stop_timeout: dur = 10s, $gzip: bool = false)` | Answers requests until the program is told to stop. The default `$host` only takes requests from the same computer, and `"0.0.0.0"` takes those from others. With port 0, the system picks one. The address is written to standard error. `$max_body` is in bytes. `$keep_alive_timeout` is how long the connection of a client stays open between two requests. The default is longer than the 60 seconds that many load balancers use, as the server should not be the first to close it. With `0s`, each request gets a connection of its own. `$body_timeout` is how long a client can take to send a body, which matters for large ones on slow connections. `$stop_timeout` is how long the last answers can take once the program is [told to stop](#many-requests-at-once). With `0s`, it waits for none. `$gzip` [packs the answers](#packed-answers) |
| `serve_with(&@state, ..)` | The same, for routes that take a state |
| `handle($request: Request): Response` | Answers one request |
| `handle_with(&@state, $request: Request): Response` | The same, with a state |

| Type | Fields | Made with | Methods |
| --- | --- | --- | --- |
| `Method` | An enum backed by `str`, with `get`, `head`, `query`, `post`, `put`, `patch`, `delete`, `options`, `trace` and `connect` | A variant, as in `Request.new(.put, $url)` or `$request.method == .post` | `value(): str`, which is `"GET"` and so on, and what else [such enums](#enums-backed-by-values) have |
| `Request` | `method: Method`, `path: str`, `headers: arr<(str, str)>`, `body: str` | `new($method, $url, $body = "", $headers = [])`, as in `Request.new(.get, "/users")`. `with_body` and `with_json` set the body with its `Content-Type` | `header($name): option<str>`, `query($name): option<str>`, `query_all($name): arr<str>`, `with_header($name, $value)`, `with_added_header($name, $value)`, `with_secret_header($name, $value: secret)`, `with_added_secret_header($name, $value: secret)`, `with_bearer($token: secret)`, `with_body($value)`, which sets the [body](#bodies) and its `Content-Type`, `with_json($value)`, which always takes JSON, and [for requests to other servers](#options) `with_timeout($timeout)`, `with_max_redirects($max)`, `with_any_status()` |
| `Response` | `status: int`, `headers: arr<(str, str)>`, `body: str`, `request: Request`, which it answers | `new($request)` | `header($name): option<str>`, those that [build it](#responses), and `decode<T>(): result<T, Error>`, which reads the body as JSON |
| `Error` | `status: int`, `message: str`, `headers: arr<(str, str)>`, `response: option<Response>` and `request: option<Request>`, both for [other servers](#errors-from-other-servers) | `new($status, $message, $headers = [])`, and `bad_request`, `unauthorized`, `forbidden`, `not_found`, `conflict` and `unprocessable` with `($message)`, which can be left out | `to_response($request): Response`, which is what a route sends |
| `Client` | none | `new(..)`, see [its options](#options) | `send($request)`, `get($url)`, `delete($url)`, and `query`, `post`, `put` and `patch` with `($url, $value)`, all of which give a `result<Response, Error>`, `with_header($name, $value)`, `with_added_header($name, $value)`, `with_secret_header($name, $value: secret)`, `with_added_secret_header($name, $value: secret)`, `with_bearer($token: secret)`, `with_proxy($proxy: secret)`, and `with_env_proxy()`, each returning a `Client` |
| `Session` | none | `new(..)`, see [sessions](#sessions) | `cookies(): arr<Cookie>`, `clear_cookies()`, `close_connections()` |
| `Cookie` | `name: str`, `value: str`, `domain: str`, `path: str` | None, a [session](#cookies) gives them | |

- `header` finds a name in capitals or not. `with_header` replaces a header of the same name.
- `print` shows `***` for a header of a request, a response or an error that may hold a secret, so that it does not get into a log. These are any header set with `with_secret_header`, `with_added_secret_header` or `with_bearer`, as well as ones with `authorization`, `cookie`, `token`, `secret`, `password`, `api-key` or `apikey` in their name. `header` and `headers` give what it really is. The address and the body are shown as they are.
- It does the same for the headers of a `Client`, the password in the address of its proxy, and the `value` of a `Cookie`. For keys and passwords of your own, there is the type [`secret`](#secret).
- The `path` of a request is as it was sent, with `%20` for a space. Parameters and `query` get the text it stands for.
- The body of a request that arrives is UTF-8 text, and the server answers others with a 400. A response, and a request to another server, can [send other bytes](#bodies), and its `body` is `""` then.
- The status of a response is from 200 to 599. The server sets `Content-Length`, `Transfer-Encoding` and `Connection` itself. A function that gives another status or one of these headers has an error, and the client gets a 500.

#### Packed answers

`http.serve(gzip: true)` packs answers with gzip, if the client says in `Accept-Encoding` that it can unpack them, as browsers do. This is off by default, as it takes time, and a server in front, such as nginx, may do it already. Answers under 1 KB, those with the status 206 and those with a `Content-Encoding` of their own are sent as they are. All others get `Vary: Accept-Encoding`, for caches. An `ETag` of an answer that is packed becomes a weak one, with `W/` in front. `handle` and `handle_with` never pack.

#### Names for headers and status codes

`http.Header` has the names of common headers as constants, and `http.Status` the status codes. The editor can complete them, and a typo in one is an error before the program runs. They are a plain `str` and `int`, so any other name or number works in the same places:

```
use http.{Header, Request, Response, Status}

fn main() {
  $request := Request.new(.get, "/users").with_header(Header.AUTHORIZATION, "Bearer x").with_header("X-Shop", "7")
  print($request.header(Header.AUTHORIZATION))     //> some("Bearer x")

  $response := Response.new($request).with_status(Status.TOO_MANY_REQUESTS).with_header(Header.RETRY_AFTER, "30")
  print($response.status == Status.TOO_MANY_REQUESTS)     //> true
  print($response.headers)                                //> [("Retry-After", "30")]
}
```

`Header` has `ACCEPT`, `ACCEPT_ENCODING`, `ACCEPT_LANGUAGE`, `ACCESS_CONTROL_ALLOW_CREDENTIALS`, `ACCESS_CONTROL_ALLOW_HEADERS`, `ACCESS_CONTROL_ALLOW_METHODS`, `ACCESS_CONTROL_ALLOW_ORIGIN`, `ACCESS_CONTROL_EXPOSE_HEADERS`, `ACCESS_CONTROL_MAX_AGE`, `ALLOW`, `AUTHORIZATION`, `CACHE_CONTROL`, `CONTENT_DISPOSITION`, `CONTENT_ENCODING`, `CONTENT_LENGTH`, `CONTENT_TYPE`, `COOKIE`, `ETAG`, `EXPIRES`, `HOST`, `IF_MODIFIED_SINCE`, `IF_NONE_MATCH`, `LAST_MODIFIED`, `LOCATION`, `ORIGIN`, `REFERER`, `RETRY_AFTER`, `SET_COOKIE`, `USER_AGENT`, `VARY`, `WWW_AUTHENTICATE`, `X_FORWARDED_FOR`, `X_FORWARDED_PROTO`, `X_REQUEST_ID`.

`Status` has all codes from 200 to 511 that are in use, called as in the [registry](https://www.iana.org/assignments/http-status-codes): `OK`, `CREATED`, `NO_CONTENT`, `NOT_FOUND`, `UNPROCESSABLE_CONTENT`, `BAD_GATEWAY` and so on. They work as [patterns](#8-patterns) in a `match`, as in `Status.NOT_FOUND => ..`, next to plain numbers and ranges such as `500...599`.

#### `Uri`

An `http.Uri` is an address. It is made from a text or from parts, and every `with_..` gives a new one:

```
use http.Uri

fn main() {
  $api := Uri.parse("https://api.example.com/v1").unwrap()
  $name := "Ana M/2"
  $found := $api.with_segments(["users", $name]).with_query("page", 2).with_query("search", "a & b")
  print($found)    //> https://api.example.com/v1/users/Ana%20M%2F2?page=2&search=a%20%26%20b
  print(($found.host, $found.query("search")))    //> (some("api.example.com"), some("a & b"))

  print(Uri.new(host: "example.com", path: "/about"))                   //> https://example.com/about
  print(Uri.parse("/users?page=2").unwrap().with_query("page", 3))      //> /users?page=3
}
```

**What is put in stays in its part.** A `/`, `?` or `&` in `$name` is escaped, so text from a user cannot change where a request goes, as it could in `$"https://api.example.com/v1/users/{$name}"`.

| Made with | Gives |
| --- | --- |
| `Uri.parse($text): result<Uri, str>` | The address in a text. It starts with a scheme and a host, or with `/` |
| `Uri.new($host, $path = "", $scheme = "https", $port = none)` | One with these parts |

| Field or method | Is |
| --- | --- |
| `scheme`, `host`: `option<str>` | In small letters. Both are `none` in `/users` |
| `port: option<int>` | Only what is written, so `none` for `https://example.com` |
| `path: str` | As it is sent, with `%20` for a space |
| `query($name): option<str>`, `query_all($name): arr<str>` | The first value with this name after the `?`, or all of them, as plain text |
| `fragment: option<str>` | What follows the `#`, as it is sent |
| `address(): str` | The whole address, as `print` shows it |

| Method | Changes |
| --- | --- |
| `with_segments($segments: arr<str>)` | Adds to the path. Each item is one part of it |
| `with_path($path)` | Replaces the path. A `/` divides it, and a `%20` stays |
| `with_query($name, $value)` | Replaces all values with this name |
| `with_added_query($name, $value)` | Adds a value beside them, as in `?tag=a&tag=b` |
| `with_scheme($scheme)`, `with_host($host)`, `with_port($port)`, `with_fragment($fragment)` | Replace that part. With a host, an address without a scheme gets `https` |

- The value in a query can be of any [type that is text](#routes), such as a number, a `uuid` or a `time.Date`.
- `""`, `"."` and `".."` cannot be items of `with_segments`, as many servers read `/users/..` as `/`. They stop the program, as do a scheme or a host that cannot be one. A host with other letters than `a` to `z` has to be written as `xn--..`.
- `parse` refuses an address with a user and a password in it.
- In JSON, a `Uri` is text.

All that takes an address takes a `Uri` or a `str`: a `Client`, also as its `base_url`, `Request` and `with_redirect` of a `Response`. A `Uri` without a host goes behind the `base_url`, as `/users` does. Functions of a program can do the same with the trait `http.Address`, which both types have:

```
use http.{Address, Request, Response, Uri}

fn log($to: Address) { print($"asking {$to.address()}") }

fn main() {
  $user := Uri.parse("/users").unwrap().with_segments(["a/b"]).with_query("full", true)
  log($user)                                                //> asking /users/a%2Fb?full=true
  log("/users/7")                                           //> asking /users/7
  $request := Request.new(.get, $user)
  print(($request.path, $request.query("full")))            //> ("/users/a%2Fb", some("true"))
  print(Response.new($request).with_redirect($user).header("Location"))    //> some("/users/a%2Fb?full=true")
}
```

#### Many requests at once

Each request is answered in a [task](#15-tasks) of its own, so while one function waits, others run. The state is shared like this:

- A function that takes `&@app` has the state to itself until it returns. Nothing else reads or changes it in between, also while the function waits.
- Functions that take `$app`, and so only read it, can run beside each other. The state stays as it is until they have all returned.
- A function that takes no state never waits for it.

Requests get the state in the order in which they came.

**A function that takes `&@app` and waits for something slow holds up all others that need the state.** Do what is slow in a function that takes no state or only reads it:

```
use http
use http.{Request, Route}
use time

struct App { visits: int }

// Stands for a slow service.
fn ask($city: str): str {
  time.sleep(20ms)
  $"sunny in {$city}"
}

// Many of these can run at the same time.
#[Route.get("/weather")]
fn weather($city: arr<str>): arr<str> {
  $tasks := $city.map(|$c| spawn ask($c))
  $tasks.map(|$t| $t.wait())
}

// Only one of these runs at a time, so it should be quick.
#[Route.post("/visits")]
fn visit(&@app: App): int {
  @app.visits += 1
  @app.visits
}

fn main() {
  @app := App { visits: 0 }
  print(http.handle_with(&@app, Request.new(.get, "/weather?city=Oslo&city=Rome")).body)
  //> ["sunny in Oslo","sunny in Rome"]
  print(http.handle_with(&@app, Request.new(.post, "/visits").with_body(nothing)).body)   //> 1
}
```

A function that calculates for long without a wait still holds up all others, as [tasks](#15-tasks) take turns. The server reads requests and sends responses for many clients at once beside this, and slow clients hold up nobody. A client that takes more than 30 seconds to send the head of a request, or takes nothing of its answer for as long, is cut off.

An error that stops a function, such as a bad index, does not stop the server. The same goes for an error in a task that the function started. The client gets a 500 without details, and the error is written to standard error. What the function had changed in the state until then stays changed, and its [`defer`](#defer)s run, which can put the state in order.

`serve` returns after Ctrl+C or a `SIGTERM`, once the requests it has are answered or `stop_timeout` is over, 10 seconds by default. What sends the signal should wait longer than that before it ends the program by force. A function that sleeps then is not woken, and counts as one that is still busy. A second signal ends the program at once, also if `serve` has returned and the program does something else.

If a function is still busy when `serve` should return, the program ends about a second later, with exit code 1. One that calls [`proc.stop_requested?`](#stopping-cleanly) has all the time it needs instead, until a second signal. In such a program, `serve` returns at once if the first signal has come before it is called.

#### Requests to other servers

An `http.Client` sends requests and waits for the answers. The other server can be any, and here it is a task of the same program:

```
use http
use http.{Client, Error, Request, Route}
use time

struct Weather impl Codec { city: str, degrees: int }

#[Route.get("/weather/{city}")]
fn weather($city: str): option<Weather> {
  if $city == "Oslo" { some(Weather { city: $city, degrees: -3 }) } else { none }
}

fn degrees($api: Client, $city: str): result<int, Error> {
  $weather := try $api.get($"/weather/{$city}").decode<Weather>()
  ok($weather.degrees)
}

fn main() {
  $server := spawn http.serve(port: 28372)
  time.sleep(0s)                              // lets the server start

  $api := Client.new(base_url: "http://localhost:28372", timeout: 5s, headers: [("X-Key", "secret")])
  print(degrees($api, "Oslo"))                //> ok(-3)
  $error := degrees($api, "Rome").err().unwrap()
  print($error.message)                       //> Request failed with status code 404
  print($error.response.unwrap().body)        //> {"error":"not found"}

  // A request can have options of its own.
  $request := Request.new(.get, "/weather/Rome").with_timeout(1s).with_any_status()
  print((try! $api.send($request)).status)    //> 404
  $server.wait_for(0s)                        // stops it
}
```

| Method of a client | Sends |
| --- | --- |
| `get($url)`, `delete($url)` | A request without a body |
| `query($url, $value)`, `post($url, $value)`, `put($url, $value)`, `patch($url, $value)` | The value as JSON, or [in another form](#bodies) |
| `send($request: Request)` | Any request, as in `$api.send(Request.new(.get, $url).with_header("Accept", "text/html"))`. For a `query`, start with `Request.new(.query, $url).with_body($value)` |

They all give a `result<Response, Error>`. `$response.decode<T>()` reads the body as JSON, and with [one `try` for the chain](#one-try-for-a-chain) the usual request is a single line, as above. For one request, `Client.new().get($url)` is enough. For more, make a client once and keep it, as it then uses its [connections](#connections) again.

- A URL starts with `http://` or `https://`. Characters that cannot stand in one, such as a space or `é`, are sent as `%20` and the like. A `/`, `?`, `&`, `#` or `%` in a value would mean something else, so build the URL with a [`Uri`](#uri) if a value can hold these, as text from a user can.
- [Other tasks](#when-tasks-take-turns) and requests run while one waits, so `spawn` sends several at the same time. A request ends early if its task is [cancelled](#cancelling-a-task).
- `$response.request` is the request that was answered. After redirects it is the last one, so its `path` tells where they led. It has the whole URL as its `path`, without what follows the `?`, and the headers of the client too, but not what is added while it is sent, such as cookies or `User-Agent`.
- The body of an answer is UTF-8 text of up to 100 MB. That of a request can be [any bytes](#bodies).
- Servers may pack their answers with gzip or zstd, which the client asks for with `Accept-Encoding: zstd, gzip`. `body` is always the text itself, the 100 MB are for that, and `Content-Encoding` and `Content-Length` are not in the headers then. A request can have an `Accept-Encoding` of its own. One with a `Range` gets none.
- With `https`, the certificate of the server is always checked, with the certificates that the system trusts. On Linux they are in the package `ca-certificates`, which small Docker images can lack. The environment variable `SSL_CERT_FILE` can name another file with them.
- [Connections](#connections) are opened, used again and closed on their own.
- `User-Agent` is `cardinal/` and the version, unless the request or the client has one. `Content-Length`, `Transfer-Encoding` and `Connection` are set by the interpreter. A request with one of these, or with a header that cannot be sent, stops the program, and so does the method `connect`.
- It speaks HTTP/1.1, which nearly all servers do.

##### Bodies

The value that `with_body` takes, and `post` and the others of a client, is sent as JSON, unless its type says otherwise. Three types in `http` do:

```
use http.{Form, Multipart, Raw, Request}

struct User impl Codec { name: str }

fn show($r: Request) { print($"{$r.header("Content-Type").unwrap()}: {$r.body}") }

fn main() {
  show(Request.new(.post, "/users").with_body(User { name: "Ana" }))    //> application/json: {"name":"Ana"}

  // Exactly this text, or the bytes in a `bin`.
  show(Request.new(.post, "/import").with_body(Raw.new("a,b", content_type: "text/csv")))    //> text/csv: a,b

  // What a form on a website sends, as many APIs for logins and payments want it.
  $form := Form.new().with_field("grant_type", "password").with_field("name", "Ana & Bo")
  show(Request.new(.post, "/token").with_body($form))
  //> application/x-www-form-urlencoded: grant_type=password&name=Ana%20%26%20Bo

  // A form with files.
  $photo := b"\x89PNG"
  $parts := Multipart.new()
    .with_field("name", "Ana")
    .with_file("photo", $photo, filename: "ana.png", content_type: "image/png")
  $request := Request.new(.post, "/photos").with_body($parts)
  print($request.header("Content-Type").unwrap().split(";")[0])    //> multipart/form-data
}
```

| Type | Made with | Methods |
| --- | --- | --- |
| `Raw` | `new($content, $content_type)`. The content is a `str` or a `bin` | |
| `Form` | `new()` | `with_field($name, $value)` |
| `Multipart` | `new()` | `with_field($name, $value)`, `with_file($name, $content, $filename, $content_type = "application/octet-stream")`. The content is a `str` or a `bin`, `$name` is the name of the field and `$filename` that of the file |

- A `str` is sent as JSON too, so in quotes. Text as it is needs `Raw`.
- `with_field` and `with_file` give a new form, with this at its end. Fields with the same name are all sent. The value of a field can be of any [type that is text](#routes), such as a number or a `uuid`.
- The whole body is in memory. A `bin` takes one byte for each of its bytes.

All three have the trait `http.Body`, and a type of a program can have it too:

```
use http.{Body, Request}

struct Csv impl Body {
  rows: arr<arr<str>>

  pub fn content_type($self): str { "text/csv" }
  pub fn to_bin($self): bin { $self.rows.map(|$r| $r.join(",")).join("\n").to_bin() }
}

fn main() {
  $request := Request.new(.post, "/import").with_body(Csv { rows: [["name", "age"], ["Ana", "31"]] })
  print($request.header("Content-Type"))    //> some("text/csv")
  print($request.body)
  //> name,age
  //> Ana,31
}
```

A type with `Body` is always sent this way, also if it is `Codec`. Only `with_json` sends it as JSON, and so does a value that holds it, such as an `arr`. A `with_header("Content-Type", ..)` after the body replaces its `Content-Type`.

##### Options

`Client.new` makes a client with options for all its requests. All of them can be left out:

| Option | |
| --- | --- |
| `base_url` | A `str` or a `Uri`. Goes in front of a URL that starts with `/`. With `https://a.example/v1`, `/users` means `https://a.example/v1/users` |
| `timeout: dur` | How long a request can take, from the start to the end of the answer, with all redirects. 30 seconds by default |
| `headers: arr<(str, str)>` | Sent with each request |
| `max_redirects: int` | How many redirects it follows, by default 10. With 0, a redirect is an answer like any other |
| `extra_ca: str` | Certificates to trust besides those of the system, as text (PEM), for servers with a certificate authority of your own |
| `proxy: option<str>` | A [proxy](#proxies) |
| `session: Session` | What it shares with other clients: connections, cookies and kept answers. See [sessions](#sessions) |

Options that make no sense, such as a `base_url` that is no URL, stop the program in `Client.new`, so this shows when it starts.

What a request says goes before the options of the client: `with_header`, `with_added_header`, `with_secret_header`, `with_added_secret_header`, `with_bearer`, `with_timeout`, `with_max_redirects`, and `with_any_status`, which only a request has. Each of them gives a new request, so one can be the start of several others. A client also has `with_header`, `with_added_header`, `with_secret_header`, `with_added_secret_header`, `with_bearer`, and `with_proxy`, and is a value like any other that can be in the state of a server or a copy in a task.

A key in the headers is only for the server it was meant for. If a redirect leads to another server, only these are passed on: `User-Agent`, `Accept`, `Accept-Charset`, `Accept-Encoding`, `Accept-Language`, `Content-Type`, `Content-Encoding`, `Content-Language` and `Content-Location`. The same goes for the headers of a client with a `base_url`, if a request has the full URL of another server. Another scheme or port is another server too, except for the usual step from `http` to `https`.

A redirect with the status 303 is followed with a `GET`, and so is a `POST` that gets a 301 or 302. All others are sent again as they were, also a `QUERY`.

##### Sessions

An `http.Session` keeps what requests have in common: open connections, cookies and, if wanted, answers. Clients with the same session share all of it. Here a login gives a cookie, and the requests after it are sent with it:

```
use http
use http.{Client, Request, Response, Route, Session}
use time

#[Route.post("/login")]
fn login($request: Request): Response {
  Response.new($request).with_status(204).with_header("Set-Cookie", "user=ana")
}

#[Route.get("/me")]
fn me($request: Request): Response {
  Response.new($request).with_text($request.header("Cookie").unwrap_or("nobody"))
}

fn main() {
  $server := spawn http.serve(port: 28374)
  time.sleep(0s)

  $session := Session.new()
  $api := Client.new(base_url: "http://localhost:28374", session: $session)
  try! $api.post("/login", "ana")
  print((try! $api.get("/me")).body)               //> user=ana

  // Another client with the same session is logged in too.
  $slow := Client.new(base_url: "http://localhost:28374", timeout: 5m, session: $session)
  print((try! $slow.get("/me")).body)              //> user=ana

  $session.clear_cookies()
  print((try! $api.get("/me")).body)               //> nobody
  $server.wait_for(0s)
}
```

All options of `Session.new` can be left out:

| Option | |
| --- | --- |
| `max_connections: int` | How many [connections](#connections) there can be to one server at the same time. No limit by default |
| `keep_alive_timeout: dur` | How long a [connection](#connections) without a request can be used again. 30 seconds by default, and `0s` turns it off |
| `cache_size: int` | How many bytes the [answers that it keeps](#kept-answers) can take. With 0, the default, it keeps none |

A client does not need a session. Without one, it has connections of its own, but no cookies and no kept answers. A copy of a session is the same session, also in another task, and copies of a client share theirs.

Make a session, or a client without one, once and keep it, such as in the state of a server. One that a route makes for each request opens a new connection each time. If a server logs in elsewhere for its users, each user needs a session of their own, as cookies are for the whole session.

##### Connections

Once an answer has been read, the next request to the same server can use its connection. This goes for all requests of a session whose clients have the same `extra_ca` and proxy. A user or password makes it another proxy.

Nobody has to close a connection. All of a session are closed at once when nothing can use it anymore: when the last variable, field or task that has the session or a client with it is gone. A variable is gone at the end of its block:

```text
{
  $api := Client.new(base_url: "https://api.example")
  $user := try $api.get("/me").decode<User>()
  try $api.post("/seen", $user.id)            // on the same connection
}                                             // it is closed here
```

A request that is still under way in another task keeps the session until it ends.

While the session is in use, a connection without a request for 30 seconds is not used again, and closed within as long again. `keep_alive_timeout` sets another time. It should be shorter than that of the server, which might otherwise close a connection just as a request uses it. If the server does close one in that moment, or has just started again, the request is sent again on another one, but not a `POST` or `PATCH`. The connection of a request that is cancelled or takes too long is closed at once.

`max_connections` is for servers that allow only so many:

```text
$api := Client.new(base_url: "https://api.example", session: Session.new(max_connections: 10))
```

- There are at most that many connections to each server, and each has one request at a time. Others wait their turn, in the order in which they were sent, and other tasks run meanwhile. The wait counts towards the `timeout`.
- All clients with the session count together.

`$session.close_connections()` closes the connections without waiting for the end of the session, such as for a test that needs new ones:

- Requests under way go on as usual. Their connections are closed afterwards, and no later request uses them.
- The session can be used as before, with its cookies and kept answers, and connects again with the next request. With `max_connections`, a connection counts until it is closed.

##### Cookies

A session keeps the cookies that servers set, also those in a redirect or in an answer with an error, and sends each one back where it belongs, as browsers do:

- Only to the host that set it, or with `Domain` also to those below it. `Path`, `Secure`, `Expires` and `Max-Age` count as well. A site cannot set one for a whole ending such as `co.uk` or `github.io`. The [list of these](https://publicsuffix.org) comes with the interpreter.
- `Secure` cookies need `https`, except for `localhost` and addresses such as `127.0.0.1`.
- If a request or its client has a `Cookie` header, its cookies are sent as well, and go before those of the session with the same name.
- They are only in memory. `cookies()` gives those that have not expired, and `clear_cookies()` removes them all.

##### Kept answers

With a `cache_size`, a session keeps answers to `GET` requests for as long as the server allows:

```text
$session := Session.new(cache_size: 50_000_000)    // up to 50 MB
$api := Client.new(base_url: "https://api.example", session: $session)
```

- An answer with `Cache-Control: max-age=60` or `Expires` is used again until then, without a request. It then has the header `Age`, with its age in seconds.
- One with an `ETag` or `Last-Modified` is asked for again after that. If the server says that it has not changed (304), the program gets the kept answer, with the status 200.
- One without any of these, or with `no-store`, is not kept, and neither is a redirect.
- Requests share an answer only if they have the same URL and the same headers, so nobody gets what was meant for another `Authorization` or cookie. Headers that cannot matter, such as `User-Agent`, may differ, unless the answer names them in `Vary`.
- A `POST`, `PUT`, `PATCH` or `DELETE` that succeeds removes the kept answers of its URL.
- A request can ask the server anyway, with `with_header("Cache-Control", "no-cache")`, or keep its answer out with `no-store`.
- When there is no more room, the answers that were not used for the longest time go first.

##### Errors from other servers

| What happened | `status` | `message` | `response` |
| --- | --- | --- | --- |
| The answer has a status that is not from 200 to 299 | 502 | `Request failed with status code 404` | The answer |
| It took too long | 504 | `timeout of 5s exceeded` | `none` |
| There is no connection, or no answer that can be used | 502 | Such as `cannot connect: connection refused` | `none` |
| `decode` cannot read the body | 502 | Such as ``in the answer: the field `id` is missing (line 1, column 1)`` | The answer |

`status` is what a route should answer in turn, so a `try` in one is enough: its client learns that another server has failed, and does not get a 404 or 401 that is not about its own request. The status of the other server is in `$error.response`, which a route never sends. The messages do not name the other server.

`$error.request` is the request, as in [a response](#requests-to-other-servers), also after a timeout. A route never sends it either.

With `with_any_status()`, every answer is an `ok`, whatever its status.

##### Proxies

`Client.new(proxy: some("http://name:password@proxy.example:3128"))`, or `Client.new().with_proxy($proxy)` with a [`secret`](#secret), sends all requests of the client through that proxy, which has to be one for HTTP. Those with `https` go through it unread. In the name and password, characters such as `@` are written `%40`.

Environment variables are only read if the program says so:

```text
$api := Client.new(timeout: 5s).with_env_proxy()
```

| Variable | |
| --- | --- |
| `HTTP_PROXY`, `HTTPS_PROXY` | The proxy for URLs with `http` and with `https` |
| `ALL_PROXY` | The proxy where that one is not set |
| `NO_PROXY` | Servers to reach without a proxy, separated by commas: `example.com`, which includes `api.example.com`, `10.0.0.1`, `10.0.0.0/8`, or `*` for all |

The names can also be in lowercase, which goes first. Where none is set, the client stays as it was. An address that is not one of a proxy for HTTP stops the program. `HTTP_PROXY` in capitals is left out if `REQUEST_METHOD` is set too, since a web server that starts a program for each request lets clients choose its value.

### `ds`

This module comes with the interpreter and has data structures beside `arr` and `map`. They are values like all others, so an assignment makes a copy. They need a `use`:

```
use ds.{Queue, Set}

fn main() {
  @seen: Set<str> = Set.new()
  for $name in ["bo", "ana", "bo"] {
    if @seen.add!($name) { print($"new: {$name}") }
  }
  //> new: bo
  //> new: ana

  @jobs := Queue.from(["wash", "dry"])
  @jobs.push!("fold")
  print(@jobs.pop_first!())   //> some("wash")
  print(@jobs)                //> Queue["dry", "fold"]
}
```

#### `Set<T>`

Each item only once, in the order in which the items were added. An item can be whatever can be the [key of a `map`](#equality-order-and-keys).

| Function | |
| --- | --- |
| `Set.new(): Set<T>` | An empty one |
| `Set.from($items: Iter<T>): Set<T>` | The items of anything that a `for` can go through. Of equal ones, only the first stays |

| Method | |
| --- | --- |
| `len()`, `empty?()` | |
| `contains?($item)` | Takes the same time however many items there are |
| `add!($item): bool` | Adds it at the end and gives `true`, or gives `false` if it is already there |
| `remove!($item): bool` | Whether it was there |
| `clear!()` | |
| `union($other)` | The items of this set, then those that only `$other` has |
| `intersect($other)` | The items that are in both, in the order of this set |
| `minus($other)` | The items that are not in `$other`, in the order of this set |
| `filter($f): Set<T>` | The items for which `$f` gives `true`, in the order of this set |
| `subset?($other)` | Whether `$other` has all items of this set |
| `to_arr(): arr<T>` | |
| All methods of [`Iter`](#iter) | |

An item that is already there keeps its place. One that is removed and added again goes to the end, as with a `map`. For `==`, the order does not matter:

```
use ds.Set

fn main() {
  $a := Set.from([3, 1, 2])
  $b := Set.from([4, 2, 3])
  print($a.union($b))                       //> Set[3, 1, 2, 4]
  print($a.intersect($b))                   //> Set[3, 2]
  print($a.minus($b))                       //> Set[1]
  print($a == Set.from([1, 2, 3]))          //> true

  @set := $a
  @set.remove!(3)
  @set.add!(3)
  print(@set)                               //> Set[1, 2, 3]
  print(@set.filter(|$n| $n > 1))           //> Set[2, 3]
  print(@set.map(|$n| $n * 10))             //> [10, 20, 30]
}
```

A `Set` cannot be a key of a `map` or an item of another `Set`.

#### `Queue<T>`

Items in a row, which is fast at both ends. Taking out the first item of an `arr` with `remove!(0)` has to move all others.

| Function | |
| --- | --- |
| `Queue.new(): Queue<T>` | An empty one |
| `Queue.from($items: Iter<T>): Queue<T>` | The items of anything that a `for` can go through |

| Method | |
| --- | --- |
| `len()`, `empty?()` | |
| `push!($item)` | Adds it at the end, as on an `arr` |
| `pop_first!(): option<T>` | Takes out the first item, which has waited longest if all came with `push!` |
| `push_first!($item)` | Adds it at the start, so that it is the next one |
| `pop!(): option<T>` | Takes out the last item, as on an `arr` |
| `clear!()` | |
| `to_arr(): arr<T>` | |
| All methods of [`Iter`](#iter) | |

`$queue[0]` is the first item. As with an `arr`, an index that is not there stops the program, `@queue[0] = ..` changes an item, and a range gives a [slice](#slices), which is an `arr`:

```
use ds.Queue

fn main() {
  @line := Queue.from(1...4)
  @line.push_first!(0)
  @line[1] = 10
  print(@line)          //> Queue[0, 10, 2, 3, 4]
  print(@line[1...2])   //> [10, 2]
  print(@line[9])       //! index 9 is out of range for length 5
}
```

Two queues are equal if they have equal items in the same order. A `Queue` can be a key if its items can.

#### `Heap<T>`

Gives the lowest item first, whatever order the items were added in, as for a scheduler or the next step of a search. `first` takes no time, and `push!` and `pop!` stay fast with millions of items.

| Function | |
| --- | --- |
| `Heap.new($highest_first: bool = false): Heap<T>` | An empty one. With `highest_first: true`, the highest item comes first in all that follows |
| `Heap.from($items: Iter<T>, $highest_first: bool = false): Heap<T>` | The items of anything that a `for` can go through |

| Method | |
| --- | --- |
| `len()`, `empty?()` | |
| `push!($item)` | |
| `first(): option<T>` | The lowest item, which stays |
| `pop!(): option<T>` | Takes out the lowest item |
| `clear!()` | |
| `to_arr(): arr<T>` | All items, sorted |
| All methods of [`Iter`](#iter) | In the same order |

The items need [an order](#equality-order-and-keys): numbers, text, `instant`s, tuples, or types with [`Ord`](#ord). It is that of `sort!`, so NaN counts as the highest number. Equal items come out in the order in which they were added, also with `highest_first`.

```
use ds.Heap

struct Job impl Ord<int> {
  name: str
  level: int

  pub fn order($self): int { $self.level }
}

fn main() {
  @jobs: Heap<Job> = Heap.new()
  @jobs.push!(Job { name: "write docs", level: 5 })
  @jobs.push!(Job { name: "fix crash", level: 1 })
  @jobs.push!(Job { name: "fix leak", level: 1 })
  while @jobs.pop!() is some($job) { print($job.name) }
  //> fix crash
  //> fix leak
  //> write docs

  // The top 3, without sorting all.
  @top: Heap<int> = Heap.new()
  for $score in [40, 95, 10, 70, 88, 60] {
    @top.push!($score)
    if @top.len() > 3 { @top.pop!() }   // drops the lowest
  }
  print(@top)   //> Heap[70, 88, 95]
}
```

- The `order` of an item is worked out once, when the item is added.
- A loop, `to_arr` and `print` sort a copy first. So `while @heap.pop!() is some($x)` is better for a loop that may stop early.
- An item that is inside cannot be changed. Push the changed one as well, and skip the old one when it comes out.
- A `Heap` has no index, no `==` and no JSON. `to_arr()` gives a list that has them.

In [JSON](#19-json), a `Set` and a `Queue` are arrays. When a `Set` is read, repeated items are merged.

### `env`

This module comes with the interpreter and reads environment variables.

```
use env

fn port(): result<int, str> { env.get("PORT").unwrap_or("8080").parse<int>() }

fn main() {
  print(env.get("DATABASE_URL"))   //> none
  print(port())                    //> ok(8080)
  env.require("DATABASE_URL")      //! the environment variable `DATABASE_URL` is not set
}
```

| Function | |
| --- | --- |
| `env.get($name: str): option<str>` | An environment variable, or `none` if it is not set. One that is set to an empty text is `some("")` |
| `env.require($name: str, $allow_empty: bool = false): str` | The same for one that the program cannot do without. If it is not set, or set to an empty text, the program stops with an error that names it. `env.require("PREFIX", allow_empty: true)` accepts an empty one |
| `env.get_secret($name: str): option<secret>` | As `env.get`, but gives a [`secret`](#secret) |
| `env.require_secret($name: str, $allow_empty: bool = false): secret` | As `env.require`, but gives a [`secret`](#secret) |

Values are always text, and [`parse`](#str-1) turns them into other types. With the default before `parse`, as above, a `PORT` that is not a number is still an error. A program cannot change environment variables, and `.env` files are not read.

Keys and passwords are best read as a `secret`, so that `print` does not show them:

```
use env
use http.{Client, Header}

fn main() {
  print(env.get_secret("OLD_API_KEY"))    //> none
  $key := env.require_secret("API_KEY")   //! the environment variable `API_KEY` is not set
  $api := Client.new(headers: [(Header.AUTHORIZATION, $"Bearer {$key.reveal()}")])
}
```

A variable that is not valid UTF-8 stops the program once it asks for that variable. The error leaves out the value, which may be a secret.

### `proc`

This module comes with the interpreter. It has what a program is started with, its arguments and its file, what it ends with, its exit code, its id, and how long it has been running. It also tells whether somebody has [asked the program to stop](#stopping-cleanly), and which [other signals](#other-signals) it got.

```
use proc

fn main(): int {
  if proc.args().empty?() {
    eprint("usage: hello.card <name>")   //! usage: hello.card <name>
    return proc.EXIT_USAGE               //= exit code 2
  }
  print($"hello {proc.args()[0]}")
  proc.EXIT_OK
}
```

| Function | |
| --- | --- |
| `proc.args(): arr<str>` | The arguments for the program, without the name of its file |
| `proc.pid(): int` | The id of the process, as `ps` shows it and `kill` takes it |
| `proc.path(): path` | The [file that the program was started with](#the-file-and-the-start-of-a-program), as an absolute path |
| `proc.start_time(): instant` | When the program started |
| `proc.uptime(): dur` | How long it has been running since then |
| `proc.stop_requested?($wait: dur = 0s): bool` | Whether Ctrl+C or a `SIGTERM` has asked the program to [stop](#stopping-cleanly) |
| `proc.next_signal($signals: arr<Signal>, $wait: dur = 0s): option<Signal>` | One of these [other signals](#other-signals), if it has arrived |

Everything after the file on the command line is for the program, also what starts with a `-`. So `cardinal app.card --port 80` gives `["--port", "80"]`. In a [test](#20-tests), there are no arguments. An argument that is not valid UTF-8 stops the program when it calls `proc.args()`.

| Constant | Value | For |
| --- | --- | --- |
| `proc.EXIT_OK` | 0 | It went well |
| `proc.EXIT_FAILURE` | 1 | It failed, as with an `err(..)` from `main` |
| `proc.EXIT_USAGE` | 2 | The arguments are wrong |
| `proc.EXIT_PANIC` | 101 | What the interpreter gives if [an error stops the program](#errors-that-stop-the-program), such as a `panic` or an overflow |

They are `int`s, and [`main`](#1-programs) can return any other number from 0 to 255 as well.

#### The file and the start of a program

`proc.path()` finds what is next to the program, from whichever folder it is started:

```
use proc

fn main() {
  $config := proc.path().with_name("config.json")   // such as /srv/app/config.json
  print($config.absolute?())                        //> true
  print($config.name())                             //> config.json

  print(proc.start_time() <= instant.now())         //> true
  print(proc.uptime() > 0s)                         //> true
}
```

- The path is that of the `.card` file, and not of the `cardinal` command. It is the same in all [modules](#17-modules), and does not change while the program runs. In a [test](#20-tests), it is the file that is tested.
- Links are not followed, and a `..` on the command line stays. [`fs.resolve`](#fs) gives the real path. A path that is not valid UTF-8 stops the program when it calls `proc.path()`.
- The program starts with the interpreter, before its code is read and checked. In a test, this is when `cardinal test` started.
- `proc.uptime()` uses a clock that never goes back, as a [`Stopwatch`](#time) does. `instant.now() - proc.start_time()` is wrong once somebody sets the clock of the system, so it is not the way to measure this.

#### Stopping cleanly

Ctrl+C in a terminal, or the signal `SIGTERM` that systems such as Docker send, ends a program in the middle of what it does. One that calls `proc.stop_requested?` can finish its work instead:

```
use proc

fn main() {
  @jobs := ["a", "b", "c"]
  while not @jobs.empty?() and not proc.stop_requested?(wait: 10ms) {
    print($"job {@jobs.pop!().unwrap()}")
  }
  print($"{@jobs.len()} left")   // here is time to save them
  //> job c
  //> job b
  //> job a
  //> 0 left
}
```

- It is `true` from the first signal on, and stays so.
- With `wait`, it waits for a signal, but no longer than that. Meanwhile [other tasks](#when-tasks-take-turns) run, and as before a [sleep](#waiting), what `print` has collected is written. Without it, or with a duration of zero or a negative one, it answers at once, and no other task gets a turn.
- From the first call on, a signal does not end the program by itself. The program goes on until `main` returns, which gives the exit code as usual. Nothing else is cut short, such as `time.sleep` or `read_line`, but [`wait_or_stop`](#cancelling-a-task) can end a task that waits.
- A second signal always ends the program at once, with exit code 1. So one that is stuck can still be stopped.
- A program that never calls it ends at the first signal. If it is an [HTTP server](#many-requests-at-once), it answers the requests it has first.
- In a [test](#20-tests) it is always `false`, and a signal ends the tests.

It also ends what runs beside a server. Here `http.serve` returns after a signal, and `main` then waits for the task:

```text
fn main() {
  spawn {
    while not proc.stop_requested?(wait: 1m) { delete_old_sessions() }
  }
  http.serve()
}
```

A `time.sleep(1m)` in place of the `wait` would hold up the end of the program for up to a minute.

#### Other signals

Other programs can send signals that do not ask to stop, as `kill -USR1 <pid>` does in a shell, with the number that `proc.pid()` gives. What they mean is up to the program that gets them. `proc.next_signal` asks for them at a point that suits the program:

```
use proc

fn main() {
  @done := 0
  for $file in ["a.png", "b.png"] {
    print($"converting {$file}")
    @done += 1
    if proc.next_signal([.usr1]) is some(_) { eprint($"{@done} files done") }
  }
  //> converting a.png
  //> converting b.png
}
```

The enum `proc.Signal` has the signals that it can ask for:

| Variant | Signal | Often used to |
| --- | --- | --- |
| `.hup` | `SIGHUP` | read the settings again. A terminal that is closed sends it too |
| `.usr1` | `SIGUSR1` | whatever the program says |
| `.usr2` | `SIGUSR2` | whatever the program says |

- It gives `some(..)` if one of the signals in the list has arrived since the program last asked for it, and otherwise `none`. If several have, it gives the one that is first in the list, and the next call gives the next one.
- A signal that arrives again before the program has asked for it counts once.
- With `wait`, it waits for one of them, but no longer than that. Meanwhile [other tasks](#when-tasks-take-turns) run, and what `print` has collected is written. Without it, or with a duration of zero or a negative one, it answers at once, and no other task gets a turn.
- From the first call on, the signals in its list do not end the program any more. Until then they do, and so do those that no call has in its list. To be safe from the start, ask once at the top of `main`.
- Ctrl+C and `SIGTERM` are not among them. They end the program as before, unless it calls [`proc.stop_requested?`](#stopping-cleanly). In one that does, and in an [HTTP server](#many-requests-at-once), a request to stop also ends the `wait`, with `none`. After that, no call waits any more, so a loop has to ask `proc.stop_requested?` too.
- If several tasks wait for the same signal, only the one that has waited longest gets it.
- Nothing else is cut short, such as `time.sleep` or `read_line`.
- In a [test](#20-tests) it is always `none`, and a signal ends the tests. Windows does not have these signals, so there it is always `none` too.

Beside a server, a task can wait for them:

```text
fn main() {
  spawn {
    while not proc.stop_requested?() {
      if proc.next_signal([.usr1], wait: 1m) is some(_) { delete_old_files() }
    }
  }
  http.serve()
}
```

Such a task cannot change the state that the routes share as `&@app`, since a [task](#15-tasks) only has copies of the variables around it. So it can do work of its own, but cannot give the routes new settings, for example.

### `os`

This module comes with the interpreter and is about the computer that the program runs on, and its users.

```
use os

fn main() {
  print(os.cores() >= 1)             //> true
  print(not os.hostname().empty?())  //> true
}
```

| Function | |
| --- | --- |
| `os.cores(): int` | How many cores the program can use, at least 1 |
| `os.hostname(): str` | The name of the computer, as the command `hostname` shows it |

About `os.cores()`:

- It counts virtual cores. With 4 real cores that run two threads each, it gives 8.
- Limits count. If a container or `taskset` lets the program use only 2 of them, it gives 2 on Linux. A limit such as 2.5 is rounded down.
- All [tasks](#when-tasks-take-turns) of a program share one core. So the number helps to decide how many copies of a server to start, but not how many tasks.

About `os.hostname()`:

- In a container it is the name of the container. Docker uses the start of the container's id, and Kubernetes the name of the pod, unless told otherwise. So it can tell several copies of a server apart in logs.
- It may have a domain behind it, such as `atlas.local` on a Mac.
- The system is asked at each call, so a new name shows up while the program runs.
- It is a panic if the name is not valid UTF-8.

#### Users and groups

The system knows users and groups by numbers, and so do [`fs.info` and `fs.chown`](#modes-and-owners). These functions find the number for a name, and the name for a number:

```
use fs
use os

fn main() {
  print(os.User.by_name("root").map(|$u| $u.uid))   //> some(0)
  print(os.User.by_id(0).map(|$u| $u.name))         //> some("root")
  print(os.User.by_name("no such user") is none)    //> true

  try! fs.write(p"a.txt", "")
  $info := try! fs.info(p"a.txt")
  if os.User.by_id($info.uid) is some($owner) {
    print($owner.uid == $info.uid)                         //> true
  }
}
```

| Function | |
| --- | --- |
| `os.User.by_name($name: str): option<User>` | Looks for a user by name |
| `os.User.by_id($uid: int): option<User>` | Looks for a user by number |
| `os.Group.by_name($name: str): option<Group>` | Looks for a group by name |
| `os.Group.by_id($gid: int): option<Group>` | Looks for a group by number |

An `os.User` has these fields:

| Field | |
| --- | --- |
| `name: str` | |
| `uid: int` | The user's number |
| `gid: int` | The number of the user's main group |
| `home: path` | The home folder, which need not exist |

An `os.Group` has a `name: str` and a `gid: int`.

This gives a file to the user of a web server:

```text
fn give_to_server($file: path): result<nothing, str> {
  $www := try os.User.by_name("www-data").ok_or("there is no user www-data")
  fs.chown($file, uid: $www.uid, gid: $www.gid).map_err(|$e| $e.message)
}
```

- The system is asked at each call, as the command `id` does it. So users and groups that are not in `/etc/passwd` and `/etc/group` are found too, such as those from LDAP.
- This can take a moment if the system has to ask a server. Other [tasks](#15-tasks) run meanwhile. With `spawn` and [`wait_for`](#cancelling-a-task), a program waits only so long. To show the owners of many files, look up each number once and keep the names in a `map`.
- `none` means that there is no such user or group, which is so for a number too that none can have, such as `-1`. If the system cannot tell, for example because of an error while it reads its list, the program stops, so that this is not mistaken for a missing user.
- It is a panic if the name or the home folder is not valid UTF-8.

### `fs`

This module comes with the interpreter, and reads and writes files:

```
use fs

fn main(): result<nothing, fs.Error> {
  $photos := p"photos"
  $list := $photos / "list.txt"
  try fs.make_dir($photos)
  try fs.write($list, "cat\n")
  try fs.append($list, "dog\n")
  print(try fs.read($list))
  //> cat
  //> dog
  //>
  try fs.write_bin($photos / "dot.gif", h"47494638")

  for $file in try fs.list($photos) {
    print($"{$file.name} {$file.size}")
    //> dot.gif 4
    //> list.txt 8
  }
  ok()
}
```

| Function | |
| --- | --- |
| `fs.read($path: path): result<str, Error>` | The whole text of a file. One that is not UTF-8 is an error |
| `fs.read_bin($path: path): result<bin, Error>` | The whole content of any file |
| `fs.write($path: path, $text: str, $overwrite: bool = true, $mode: int = DEFAULT_MODE): result<nothing, Error>` | Makes a file with this text, or [replaces](#replacing-a-file) the one that is there. The `mode` says [who can use it](#modes-and-owners) |
| `fs.write_bin($path: path, $data: bin, $overwrite: bool = true, $mode: int = DEFAULT_MODE): result<nothing, Error>` | The same with bytes |
| `fs.append($path: path, $text: str): result<nothing, Error>` | Adds text at the end of a file, or makes it |
| `fs.list($path: path): result<arr<Info>, Error>` | What is in a folder, sorted by name, but not what is in the folders in it |
| `fs.glob($pattern: str): result<arr<Info>, Error>` | What fits a [pattern](#patterns), such as `photos/**/*.png` |
| `fs.escape_glob($text: str): str` | A name for a pattern, in which nothing is special |
| `fs.info($path: path): result<Info, Error>` | What the system knows of a file or folder |
| `fs.exists?($path: path): bool` | Whether there is a file or folder. It is `false` too if the program may not look there |
| `fs.resolve($path: path): result<path, Error>` | Where a file or folder [really is](#paths-with-), from `/` on and with all links followed. It is an error if there is nothing |
| `fs.copy($from: path, $to: path, $overwrite: bool = true): result<nothing, Error>` | Copies a file, and [replaces](#replacing-a-file) the one that is there |
| `fs.move($from: path, $to: path, $overwrite: bool = true): result<nothing, Error>` | Gives a file or folder another path. A file that is there is replaced. Only a file can move to another disk |
| `fs.make_dir($path: path, $mode: int = DEFAULT_MODE): result<nothing, Error>` | Makes a folder and those around it that are missing. If it is there already, that is fine, and it stays as it is |
| `fs.chmod($path: path, $mode: int): result<nothing, Error>` | Changes [who can use it](#modes-and-owners) |
| `fs.chown($path: path, $uid: int = SAME_ID, $gid: int = SAME_ID): result<nothing, Error>` | Gives it to [another user or group](#modes-and-owners), by their numbers |
| `fs.remove($path: path): result<nothing, Error>` | Removes a file or a symbolic link |
| `fs.remove_dir($path: path, $all: bool = false): result<nothing, Error>` | Removes an empty folder, or with `all: true` also one with files and folders in it |

All of them take a [`path`](#paths-1), and only the pattern of `glob` is a `str`. Text is read and written as it is, so a file from Windows keeps its `\r\n`.

A file is read and written as a whole, so it has to fit in memory. There is no way yet to go through a larger one in pieces.

While the disk works, other [tasks](#15-tasks) run. A task that is [cancelled](#cancelling-a-task) meanwhile does not take back what it has begun: a file that it writes may or may not be replaced.

#### Paths

A `path` says where a file or folder is, whether there is one or not. It is written with `p".."`, or made from a text with `path.new(..)`. `/` adds a text to it, and `+` another path:

```
fn main() {
  $cat := p"photos" / "2026" / "cat.png"
  print($cat)                          //> photos/2026/cat.png
  print(($cat.name(), $cat.stem()))    //> ("cat.png", "cat")
  print($cat.suffix())                 //> .png
  print($cat.parent())                 //> some(photos/2026)
  print($cat.with_suffix(".jpg"))      //> photos/2026/cat.jpg
  print(p"backup" + $cat)              //> backup/photos/2026/cat.png
  print($cat.absolute?())              //> false
}
```

| Function or method | Gives |
| --- | --- |
| `path.new($text: str): path` | The path in a text |
| `$path / $more`, where `$more: str` | The path with more behind it. A `/` at the start of `$more` changes nothing, so it still goes on from the first |
| `$path + $other`, where `$other: path` | Two paths in one, in the same way, so `p"backup" + p"/etc/hosts"` is `backup/etc/hosts` |
| `child($name: str): result<path, str>` | The same for a [name from someone else](#paths-from-others) |
| `name(): str` | The last part |
| `stem(): str`, `suffix(): str` | The name up to its last `.`, and the rest with that `.`, so both together are always the name. `cat` and `.env` have the suffix `""` |
| `parts(): arr<str>` | All names in it, as in `["photos", "cat.png"]`. A path that starts with `/` has that as its first part |
| `with_name($name: str): path` | The path with another last part, which has to be one name |
| `with_suffix($suffix: str): path` | The path with another suffix, or with none for `""`. The suffix starts with a `.`, and `with_suffix("jpg")` stops the program |
| `normalize(): path` | The path [without each `..`](#paths-with-) that has a name before it |
| `parent(): option<path>` | The folder that it is in, which is `.` for `cat.png`. There is `none` for `/`, `.` and what ends in `..`, as the path does not say |
| `within?($folder: path): bool` | Whether it is [in that folder](#paths-in-a-folder), or that folder itself |
| `relative_to($folder: path): option<path>` | The way there from that folder, or `none` if it is not in it |
| `absolute?(): bool` | Whether it starts with `/`. All others start from the folder in which the program was started, not from the one of its file |
| `to_str(): str` | The path as text, as `print` shows it |
| `to_url(): str` | Its [`file://` URL](#paths-as-urls). The path has to start with `/` |
| `natural(): arr<str.NaturalKey>` | The [natural key](#natural-order) of each of its names, to sort by |

- Each path has one way to be written. `p"./photos//2026/"` is `photos/2026`, so the two are equal, also as keys of a `map`. A `..` stays, as the folder before it can be a link.
- Paths are ordered name by name, so what is in a folder comes right after it: `photos`, `photos/cat.png`, `photos-old`. As text, `photos-old` would be in between.
- `$paths.sort_by(|$p| $p.natural())` keeps to that and puts `day2/img10.png` before `day10/img1.png`. After `fs.glob`, write `$infos.sort_by(|$i| $i.path.natural())`.
- In JSON, a `path` is text, so a type with `Codec` can have one as a field or as the key of a `map`.
- A `~` has no meaning.
- A path without a name, such as `..`, stops the program in `with_name` and `with_suffix`.
- `/` takes only a `str` and `+` only a `path`. To add something to the name itself, write `$path.with_name($path.name() + ".bak")`.
- Constants and patterns can be `path`s, as in `const PHOTOS: path = p"photos" / "2026"`.

A `str` where a path belongs is an error before the program runs:

```
use fs

fn main() { print(fs.exists?("notes.txt")) }    //! expected `path`, found `str`
```

##### Paths in a folder

`within?` and `relative_to` compare the parts of two paths:

```
fn main() {
  $photos := p"photos"
  $cat := $photos / "2026/cat.png"
  print($cat.within?($photos))                     //> true
  print($cat.relative_to($photos))                 //> some(2026/cat.png)
  print($photos.relative_to($photos))              //> some(.)

  print(p"photos2/cat.png".within?($photos))       //> false
  print(($photos / "../key.pem").within?($photos)) //> false
  print(($photos / "a/../cat.png").within?($photos)) //> false
}
```

A `..` after the folder always gives `false` and `none`, also where it might not lead out, as `a` can be a link. If that does not matter, [`normalize`](#paths-with-) the path first, and then use that one. Both go by the text alone and do not look at the disk:

- A symbolic link in the folder can lead somewhere else, and the path is still `within?` the folder. To know where it leads, [`fs.resolve`](#paths-from-others) both first.
- A path that starts with `/` is never in one that does not, and the other way round, even if both lead to the same place.

##### Paths with `..`

`normalize` takes each `..` away, together with the name before it:

```
fn main() {
  print(p"photos/2026/../cat.png".normalize())    //> photos/cat.png
  print(p"photos/..".normalize())                 //> .
  print(p"../../cat.png".normalize())             //> ../../cat.png
  print(p"/../etc".normalize())                   //> /etc
}
```

A `..` with no name before it stays, except behind a `/` at the start, as nothing is above that.

This goes by the text alone and does not look at the disk, so the new path can lead to another file. If `photos/2026` is a link to `/archive/2026`, then `photos/2026/../cat.png` is `/archive/cat.png` for the system, and not `photos/cat.png`. This is why a path keeps its `..` until `normalize` is called.

`fs.resolve` asks the disk instead. It follows all links, and gives the path from `/` on to where the file or folder really is:

```
use fs

fn main(): result<nothing, fs.Error> {
  try fs.make_dir(p"photos/2026")
  try fs.write(p"photos/cat.png", "")

  $here := try fs.resolve(p".")
  $cat := try fs.resolve(p"photos/2026/../cat.png")
  print($cat.absolute?())                                        //> true
  print($cat.relative_to($here))                                 //> some(photos/cat.png)
  print(fs.resolve(p"photos/dog.png").map_err(|$e| $e.kind))     //> err(not_found)
  ok()
}
```

All methods of a `path` only look at the text, and what asks the disk is a function of `fs`.

##### Paths as URLs

`to_url` gives the `file://` URL of a path, for a link or a program that wants one:

```
fn main() {
  print(p"/srv/my app/a#1.txt".to_url())    //> file:///srv/my%20app/a%231.txt
  print(p"/srv/100%/é.png".to_url())        //> file:///srv/100%25/%C3%A9.png
  print(p"my app/a.txt".to_url())           //! the path `my app/a.txt` does not start with `/`
}
```

- Letters from `a` to `z`, digits and `-`, `.`, `_`, `~` and `/` stay, and each byte of all else is written as `%20` and the like. A `%` is always the character itself, so `a%20b` becomes `a%2520b`.
- A URL has no current folder, so a path that does not start with `/` stops the program. Use `(try fs.resolve($path)).to_url()` for a file that is there.
- A `..` stays, but browsers take it away as [`normalize`](#paths-with-) does, without a look at links.

#### Replacing a file

`write`, `write_bin` and `copy` never leave half a file. They write a new one in the same folder, and once it is complete, it takes the place of the old one. If that fails, or the program or the computer stops before the end, the old file is still there as it was. So this holds too:

- Without a `mode`, the new file gets the permissions of the old one, and its owner as far as the system allows it. A file that did not exist gets the usual ones, and with `copy` those of the first file.
- If the path is a symbolic link, the file that it leads to is replaced, and the link stays. Another hard link to the old file keeps the old content.
- The program has to be allowed to write to the file and to make files in its folder.
- A program that is killed while it writes can leave a file such as `.cardinal-9f86d081884c7d65.tmp` in the folder.
- What is no normal file, such as `/dev/stdout`, is not replaced but written to.

`append` changes the file itself, without a copy. If it fails, a part of the text may be there.

With `overwrite: false`, nothing is replaced. If anything has that name already, also a folder or a link that leads nowhere, the error has the kind `already_exists`:

```
use fs

fn main() {
  $report := p"report.txt"
  try! fs.write($report, "first")
  print(fs.write($report, "second", overwrite: false).map_err(|$e| $e.kind))    //> err(already_exists)
  print(try! fs.read($report))                                                  //> first
}
```

To look and to make the file is one step then. If several programs or tasks try at once, exactly one succeeds. An `exists?` before `write` cannot promise that, as another program can make the file between the two. On a disk without hard links, such as one with exFAT, others may see an empty file for a moment before the text is there.

#### Two programs, one file

No function here locks a file. Whoever reads one while `write` replaces it gets all of the old text or all of the new one, and of two that write, the last one wins. With `append`, each text goes to the end, also if several programs add to one file. Short ones, such as lines of a log, stay whole on a local disk. Large ones, and those on a network drive, can end up mixed.

But to read a file, change the text and write it back takes several steps, and what another program writes between them is lost. So let one program do this, and in it one task at a time, or keep such data in a database.

#### What is in a folder

`info` gives an `fs.Info`, and `list` one for each file and folder:

| Field | |
| --- | --- |
| `name: str` | The last part of the path |
| `path: path` | The path as given, and for `list` that of the folder with the name |
| `kind: Kind` | `file`, `dir`, or `other` for the likes of a device |
| `link: bool` | Whether it is a symbolic link. The other fields are about what it leads to |
| `size: int` | In bytes, and 0 for what is not a file |
| `modified: instant` | When its content last changed |
| `mode: int` | [Who can use it](#modes-and-owners) |
| `uid: int`, `gid: int` | The numbers of the user that owns it, and of its group |

An `Info` is ordered by its `path`, as `list` and `glob` give them already. So `sort` puts those of several calls in one order, and `sort_by` goes by something else:

```
use fs

fn main(): result<nothing, fs.Error> {
  try fs.write(p"b.png", "12")
  try fs.write(p"a.jpg", "1234")
  try fs.write(p"c.png", "1")

  $all := [..try fs.glob("*.png"), ..try fs.glob("*.jpg")]
  print($all.sort().map(|$i| $i.path))                    //> [a.jpg, b.png, c.png]
  print($all.sort_by(|$i| $i.size).map(|$i| $i.path))     //> [c.png, b.png, a.jpg]
  ok()
}
```

`file?()` and `dir?()` ask for the `kind`. This goes through all folders in a folder, but not into links, which could lead in circles:

```
use fs

fn size($folder: path): result<int, fs.Error> {
  @sum := 0
  for $i in try fs.list($folder) {
    @sum += if $i.dir?() and not $i.link { try size($i.path) } else { $i.size }
  }
  ok(@sum)
}

fn main() {
  try! fs.make_dir(p"a/b")
  try! fs.write(p"a/one.txt", "1")
  try! fs.write(p"a/b/two.txt", "22")
  print(size(p"a"))    //> ok(3)
}
```

For a link that leads nowhere, `list` gives the kind `other`, `info` an error and `exists?` a `false`. A name that is not valid UTF-8 has a `�` for each wrong part, and its path does not lead to the file.

#### Patterns

`fs.glob` gives an `Info` for each file and folder whose path fits a pattern, in the [order of paths](#paths-1):

```
use fs

fn main() {
  try! fs.make_dir(p"photos/2026/may")
  for $p in ["photos/a.png", "photos/b.txt", "photos/2026/c.jpg", "photos/2026/may/d.png", "photos/.e.png"] {
    try! fs.write(path.new($p), "")
  }
  $paths := |$pattern: str| (try! fs.glob($pattern)).map(|$i| $i.path)
  print($paths("photos/*.png"))              //> [photos/a.png]
  print($paths("photos/**/*.{png,jpg}"))     //> [photos/2026/c.jpg, photos/2026/may/d.png, photos/a.png]
  print($paths("photos/**/"))                //> [photos/2026, photos/2026/may]
  print($paths("photos/.*"))                 //> [photos/.e.png]
  print($paths("photos/*.gif"))              //> []
}
```

| Part | Fits |
| --- | --- |
| `*` | Any part of a name, also none, but no `/` |
| `**` | Any number of folders, also none. It stands alone between two `/`. At the end, it fits all that is in them |
| `?` | One character |
| `[a-z]`, `[abc]`, `[!0-9]` | One character that is in the list, or with `!` one that is not |
| `{png,jpg}` | Either one. There can be other parts in it, but no `/` |
| `/` at the end | Only folders |

All else stands for itself, and large and small letters differ. A `\` is not special either. To mean one of these characters itself, put it in a list, as in `[*]`. `escape_glob` does this for a whole name:

```
use fs

fn main() {
  $user := "[a]*"
  print(fs.escape_glob($user))                                 //> [[]a][*]
  try! fs.write(p"[a]*.txt", "")
  print((try! fs.glob($"{fs.escape_glob($user)}.*")).len())    //> 1
}
```

It keeps a `/` and `..`, so check a name from someone else with [`child`](#paths-from-others) first. Its `to_str()` is what `escape_glob` takes.

- If nothing fits, the `arr` is empty. This is so too if the folder to look in does not exist.
- A name that starts with a `.` is left out, unless the pattern has a `.` there. So `**` does not go into `.git`.
- `**` does not go into links to folders, as they could lead in circles. A `*` before a `/` does.
- A folder that the program may not read is an error, and its `path` is that of the folder.
- A pattern that makes no sense is an error of the kind `bad_pattern`.

#### Modes and owners

`mode` has the permissions as Unix writes them, one digit each for the owner, the group and all others. It is best written in octal, as in `0o640`:

```
use fs

fn main() {
  $main := p"keys/main"
  try! fs.make_dir(p"keys", mode: 0o700)    // only for this user
  try! fs.write($main, "abc", mode: 0o600)
  try! fs.write($main, "def")               // keeps its mode
  $info := try! fs.info($main)
  print($info.mode == 0o600)                //> true
  print($info.mode & 0o077 == 0)            //> true

  try! fs.make_dir(p"shared", mode: 775)    //! the mode 775 is above 0o777, write it in octal as in `0o700`
}
```

- What is made has exactly this mode, also where the system would leave something out (its `umask`). There is no moment in which others can do more.
- With `write` and `write_bin`, it also counts for a file that is there already. With `make_dir`, it is only for the last folder, and only if that is new.
- Without it, which is the same as `mode: fs.DEFAULT_MODE`, the system decides. Mostly this gives `0o644` for a file and `0o755` for a folder.
- A mode goes up to `0o777`, and any other number stops the program. The `mode` in an `Info` leaves out bits beyond that, such as `setuid`. A file that is replaced keeps those.

`fs.chmod` changes the mode of what is there already, and `fs.chown` its user and group. For all that is in a folder, there is `glob`:

```
use fs

fn main(): result<nothing, fs.Error> {
  $site := p"site"
  try fs.make_dir($site / "img", mode: 0o700)
  try fs.write($site / "img/cat.png", "", mode: 0o600)

  for $item in try fs.glob("site/**") {
    if $item.link { continue }
    try fs.chmod($item.path, if $item.dir?() { 0o755 } else { 0o644 })
  }
  print((try fs.info($site / "img")).mode == 0o755)            //> true
  print((try fs.info($site / "img/cat.png")).mode == 0o644)    //> true

  $info := try fs.info($site)
  try fs.chown($site, gid: $info.gid)                          // the `uid` stays as it is
  try fs.chmod($site, $info.mode & 0o770)                      // nothing for all others
  ok()
}
```

- Both follow a symbolic link, so they change what it leads to, which can be outside of the folder. This is why the loop leaves links out.
- `site/**` has all that is in the folder, but not the folder itself, and no [hidden](#patterns) files. Those need another pattern, such as `site/**/.*`.
- Only the owner of a file and root can change its mode, and mostly only root can give it to another user. The owner can give it to a group that they are in. For anyone else, the error has the kind `not_allowed`.
- `fs.chown` takes only numbers. [`os.User.by_name`](#users-and-groups) finds the one for a name, and `by_id` the name of an owner.
- A `uid` or `gid` that is left out, which is the same as `fs.SAME_ID`, stays as it is. A `chown` with neither stops the program.
- With `chmod`, a folder keeps the bits beyond `0o777`, and a file loses them, as with the command of that name.

#### Errors with files

An `fs.Error` has a `message` to show, the `path` that is wrong, and a `kind` to compare:

```
use fs

fn settings($p: path): str {
  match fs.read($p) {
    ok($text) => $text,
    err($e) => if $e.kind is .not_found { "{}" } else { panic($e.message) },
  }
}

fn main() {
  print(settings(p"settings.json"))    //> {}
  try! fs.make_dir(p"settings")
  print(settings(p"settings"))         //! cannot read `settings`: it is a folder
}
```

| `fs.ErrorKind` | |
| --- | --- |
| `not_found` | There is no such file or folder. For a new file, there is no folder for it |
| `already_exists` | There is something with that name, for `overwrite: false`, or a file, for `make_dir` |
| `not_allowed` | The program may not do this, or the disk is read-only |
| `is_dir` | It is a folder, and the function needs a file |
| `not_dir` | It is no folder, and the function needs one |
| `not_empty` | There is something in the folder |
| `not_text` | It is not UTF-8, so only `read_bin` can read it |
| `no_space` | The disk is full |
| `bad_pattern` | The [pattern](#patterns) for `glob` makes no sense |
| `other` | Anything else. The `message` has what the system says |

To ask `exists?` first is not enough, as another program can remove the file right after it. So try it, and look at the error.

#### Paths from others

With `/`, a `..` stays as it is, and that can lead out of the folder. So for a name that comes from someone else, such as from a request, use `child`. It gives an error if the name has a `..` in it or starts with a `/`, and if it is empty:

```
fn main() {
  $photos := p"photos"
  print($photos / "../key.pem")          //> photos/../key.pem
  print($photos.child("cat.png"))        //> ok(photos/cat.png)
  print($photos.child("2026/cat.png"))   //> ok(photos/2026/cat.png)
  match $photos.child("../key.pem") {
    ok($p) => print($p)
    err($msg) => print($msg)             //> `../key.pem` leads out of `photos`
  }
}
```

`child` only looks at the name, not at the disk. So a symbolic link in the folder can still lead out of it, and a name such as `.env` is fine for it.

If someone else can make links in the folder, compare where the two really are. Both have to go through `fs.resolve`, as the folder can be behind a link too:

```
use fs

// Reads a file, or gives `none` if the name or a link leads out of the folder.
fn read_in($folder: path, $name: str): result<option<str>, fs.Error> {
  $child := match $folder.child($name) {
    ok($p) => $p
    err(_) => return ok(none)
  }
  $resolved := try fs.resolve($child)
  if not $resolved.within?(try fs.resolve($folder)) { return ok(none) }
  ok(some(try fs.read($resolved)))
}

fn main(): result<nothing, fs.Error> {
  $notes := p"notes"
  try fs.make_dir($notes)
  try fs.write($notes / "a.txt", "Buy milk")
  print(try read_in($notes, "a.txt"))    //> some("Buy milk")
  print(try read_in($notes, "../key"))   //> none
  ok()
}
```

Then use the path that `fs.resolve` gave, and not the first one. A link that is made between the check and the read can still get around this. A new file has no real place yet, so resolve its folder.

### `math`

This module comes with the interpreter and holds mathematical constants and helpers.

```
use math

fn main() {
  print(math.sin(math.PI / 2.0))         //> 1.0
  print(math.atan2(y: 0.0, x: 1.0))      //> 0.0
  print(math.gcd(48, 18))                //> 6
  print(math.lcm(12, 18))                //> 36
  print(math.lerp(10.0, 20.0, 0.25))     //> 12.5
}
```

| Constant | Value (`float`) |
| --- | --- |
| `math.PI`, `math.TAU`, `math.E` | $\pi$, $2\pi$, $e$ |
| `math.SQRT_2`, `math.LN_2`, `math.LN_10` | $\sqrt{2}$, $\ln 2$, $\ln 10$ |

| Function | |
| --- | --- |
| `math.gcd($a: int, $b: int): int` | Greatest common divisor, always non-negative |
| `math.lcm($a: int, $b: int): int` | Least common multiple, always non-negative |
| `math.lerp($a: float, $b: float, $t: float): float` | Linear interpolation: `$a + ($b - $a) * $t` |
| `math.min($a, $b)`, `math.max($a, $b)`, `math.clamp($x, $lo, $hi)`, `math.pow($base, $exp)` | Generic over `T: Num` |
| `math.sqrt`, `cbrt`, `exp`, `exp2`, `ln`, `log`, `log2`, `log10` | Function forms of the methods of `float` |
| `math.sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `sinh`, `cosh`, `tanh` | Function forms of the methods of `float` |
| `math.hypot`, `floor`, `ceil`, `round`, `trunc`, `fract`, `to_radians`, `to_degrees` | Function forms of the methods of `float` |

### `rand`

This module comes with the interpreter and makes random numbers.

```
use rand

fn main() {
  $die := rand.pick(1...6)
  print($die.between?(1...6))            //> true
  print(rand.pick(0.0..<1.0) < 1.0)      //> true
  print(rand.sample(["Ann"]))            //> some("Ann")
  @cards := [1, 2, 3]
  print(rand.shuffle(@cards).len())      //> 3
  rand.shuffle!(&@cards)
  $card := rand.sample!(&@cards)
  print(($card.some?(), @cards.len()))   //> (true, 2)
  print(rand.token(32).len())            //> 64
}
```

| Function | |
| --- | --- |
| `rand.pick($range: range<T>): T` | Any number or `char` in a [range](#ranges) |
| `rand.sample($items: arr<T>): option<T>` | Any item, or `none` if the list is empty |
| `rand.sample!(&@items: arr<T>): option<T>` | The same, and takes the item out of the list. The others keep their order |
| `rand.shuffle($items: arr<T>): arr<T>` | The same items in a random order, as a new list |
| `rand.shuffle!(&@items: arr<T>)` | Mixes the list itself |
| `rand.token($bytes: int): str` | This many random bytes as hex text, for keys and sessions. 16 or more cannot be guessed by trying. From 1 to 65,536 |

These use the random numbers of the operating system, which nobody can guess, so they are safe for passwords and keys.

All `int`s and `char`s in a range are equally likely, and so are all items and all orders. A decimal is one of evenly spaced steps from the start to the end: 2^53 of them.

`pick` stops the program if nothing is in the range, as in `5..<5`, if it has no end, as in `5...`, or if an end is infinite or NaN:

```
use rand

fn main() {
  $names: arr<str> = []
  print(rand.pick(0..<$names.len()))    //! cannot pick from 0..<0, as nothing is in it
}
```

#### Generators

A generator is a value that makes random numbers. Two come with the module:

| Type | |
| --- | --- |
| `Secure.new()` | Does the same as the functions above, and has `token` too |
| `Xoshiro.new($seed: int)` | Gives the same numbers for the same seed, for tests, games and simulations |

`Generator` is their [trait](#12-traits-and-generics), so a function can take either:

```
use rand.{Generator, Secure, Xoshiro}

fn roll(&@rng: Generator): int { @rng.pick!(1...6) + @rng.pick!(1...6) }

fn main() {
  @rng := Xoshiro.new(seed: 42)
  print(roll(&@rng))                         //> 4
  print(@rng.shuffled!(["a", "b", "c"]))     //> ["b", "c", "a"]
  @secure := Secure.new()
  print(roll(&@secure).between?(2...12))     //> true
}
```

| Method of `Generator` | |
| --- | --- |
| `next!(): int` | Any `int`, so half of them are negative. All of its 64 bits are random. The only one that a type has to write itself. For a number in a range, use `pick!` |
| `pick!`, `sample!`, `draw!`, `shuffled!`, `shuffle!` | Pick from a range, sample without removing, draw (remove) an item, return a shuffled copy, or shuffle in place. A type can replace them with [`over`](#over) |

They change the generator. A copy of a `Xoshiro` gives the same numbers from there on as the original.

`Xoshiro` is xoshiro256\*\*, with a state that SplitMix64 fills from the seed. What it gives for a seed, also through `pick!` and the others, stays the same in all versions of Cardinal and on all systems. It is not for passwords or keys, as anyone who knows the seed or sees enough of its numbers can work out the rest. So it has no `token`.

A program can write its own generator, such as one with fixed numbers for a test:

```
use rand.Generator

struct Fixed impl Generator {
  number: int
  pub fn next!(&@self): int { @self.number }
}

fn main() {
  @rng := Fixed { number: 2 }
  print(@rng.pick!(1...6))               //> 3
  print(@rng.sample!(["a", "b", "c"]))   //> some("c")
}
```

`pick!` counts from the start of the range with the lowest bits of what `next!` gives, as many as the last place in the range needs, and asks for another number if that is past the end. After 256 numbers in a row that do not fit, it stops the program with an error.

### `hash`

This module comes with the interpreter. It makes short values from data of any length, always the same ones for the same data. Which function to use depends on what the value is for:

| Function | Good for | Not for |
| --- | --- | --- |
| `sha256`, `sha512` | Checking files and downloads, or naming content by its hash, also where somebody might tamper with it | Passwords; proving who sent something |
| `hmac_sha256` | Signing data with a key, as for webhooks and cookies, so that only those with the key can make or check a signature | Passwords |
| `xxh3`, `xxh3_128` | Cache keys, ETags, finding duplicates, and spreading work evenly. The fastest for large data next to `crc32` | Data from others where a clash would do harm, as two inputs with the same hash can be made on purpose |
| `crc32` | Finding damage by accident, and formats that ask for it, such as gzip, zip and PNG | Telling many values apart, as it has only 32 bits; anything that somebody might tamper with |

None of them is for storing passwords. All are fast, so whoever gets to see the hashes can try likely passwords until one fits.

```
use hash

fn main() {
  $user := "user-42"
  print(hash.sha256(b"abc"))              //> bin(ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad)
  print(hash.sha256(b"abc").to_hex())     //> ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
  print(hash.crc32(b"\x89PNG"))           //> 1542176421
  print(hash.xxh3($user.to_bin()) & 15)   //> 13
  print(hash.xxh3(b"abc"))                //> 8696274497037089104
  print(hash.xxh3(b"abc", seed: 42))      //> -2863288879874843453
}
```

| Function | |
| --- | --- |
| `hash.sha256($data: bin): bin` | SHA-256, with 32 bytes |
| `hash.sha512($data: bin): bin` | SHA-512, with 64 bytes |
| `hash.crc32($data: bin): int` | CRC-32 as in gzip, zip and PNG, not CRC-32C |
| `hash.xxh3($data: bin, $seed: int = 0): int` | XXH3 with 64 bits, another one for each seed. All bits of the `int` count, so half of its numbers are negative, and stand for the ones above `int.MAX` of other languages. To pick one of 16 groups, write `& 15`, as `% 16` can be negative. A seed works the same way: -1 is the largest one of other languages |
| `hash.xxh3_128($data: bin): bin` | XXH3 with 128 bits, as 16 bytes, for so many values that 64 bits might clash by chance |
| `hash.hmac_sha256($data: bin, $key: HmacKey): bin` | A signature with 32 bytes, as RFC 2104 defines it |
| `hash.verify_hmac_sha256?($data: bin, $signature: bin, $key: HmacKey): bool` | Whether this is the signature of the data with that key |

All of them work on bytes, so a `str` goes in as `$text.to_bin()`, its bytes in UTF-8. The results are the same on every machine and in every version of Cardinal, so they can be stored.

A [`secret`](#secret) is no `bin`, so a password does not get hashed by mistake:

```
use hash

fn main() {
  $password := secret.new("hunter2")
  print(hash.sha256($password))    //! expected `bin`, found `secret`
}
```

A key is anything with the trait `HmacKey`: a `secret`, which is best for a key from the settings, a `bin` or a `str`. The trait has one method, `to_hmac_key($self): bin`, and a type of the program can have it too:

```
use hash
use hash.HmacKey

// A key that only counts for one day.
struct DailyKey impl HmacKey {
  main: secret
  day: str
  pub fn to_hmac_key($self): bin { hash.hmac_sha256($self.day.to_bin(), key: $self.main) }
}

fn main() {
  $key := DailyKey { main: secret.new("k7Qx"), day: "2026-12-31" }
  $signature := hash.hmac_sha256(b"Hello", key: $key)
  $next := $key with { day: "2027-01-01" }
  print(hash.verify_hmac_sha256?(b"Hello", $signature, key: $key))     //> true
  print(hash.verify_hmac_sha256?(b"Hello", $signature, key: $next))    //> false
}
```

`to_hmac_key()` of a `secret` gives its bytes as a normal `bin`, which `print` shows. The functions above call it themselves, so a program rarely needs to.

Check a signature with `verify_hmac_sha256?`, not with `==`. An `==` can stop at the first byte that differs, so the time it takes may tell an attacker how much of a guess was right. `verify_hmac_sha256?` takes equally long wherever the signature is wrong. Signatures often come as hex or base64, which [`bin`](#bin) reads:

```
use hash

// The signature is in hex, as in the header `X-Hub-Signature-256` of GitHub without its `sha256=`.
fn genuine?($body: str, $signature: str, $key: secret): bool {
  match bin.from_hex($signature) {
    ok($bytes) => hash.verify_hmac_sha256?($body.to_bin(), $bytes, key: $key),
    err(_) => false,
  }
}

fn main() {
  $key := secret.new("It's a Secret to Everybody")
  $signature := hash.hmac_sha256(b"Hello, World!", key: $key).to_hex()
  print($signature)    //> 757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17
  print(genuine?("Hello, World!", $signature, $key))     //> true
  print(genuine?("Hello, World?", $signature, $key))     //> false
  print(genuine?("Hello, World!", "not hex", $key))      //> false
}
```

## 22. Grammar

`{ x }` is any number of `x`, `[ x ]` an optional one, and `x % ","` is a list with commas between the items and optionally after the last. `VAR` is `$name` or `@name`, `REF` only `@name`, `NL` a newline or `;`, `LABEL` a name after a `'`, `DURATION` a number with a unit of time, `INSTANT` a [time](#instants) such as `i"2026-12-27 12:00Z"`, `BIN` [bytes](#bytes) such as `b"GIF"`, and `PATH` a [path](#paths) such as `p"photos/cat.png"`. Newlines are otherwise left out here, and follow [the rules above](#newlines).

```ebnf
file        = [ "mod" path NL ] { use NL } { item } ;
use         = "use" [ path "." ] name [ "as" name ]
            | "use" path "." "{" ( name [ "as" name ] ) % "," "}" ;
path        = NAME { "." NAME } ;
name        = NAME [ "!" | "?" ] ;

item        = attributes [ "pub" ] struct | attributes [ "pub" ] enum
            | attributes [ "pub" ] function | attributes [ "pub" ] trait | attributes [ "pub" ] const
            | extend | test ;
attributes  = { "#[" expr % "," "]" } ;
struct      = "struct" NAME [ generics ] [ traits ] "{" { field ( "," | NL ) } { member } "}" ;
field       = attributes [ "pub" [ "(" "ro" ")" ] ] [ "ro" ] NAME ":" type ;
enum        = "enum" NAME [ generics ] [ ":" type ] [ traits ] "{" { variant ( "," | NL ) } { member } "}" ;
variant     = attributes NAME [ "(" ( type % "," | ( NAME ":" type [ "=" expr ] ) % "," ) ")" | "=" expr ] ;
member      = attributes [ "pub" ] ( method | const ) ;
method      = [ "over" ] function ;
traits      = "impl" trait_name { "," trait_name } ;
trait       = "trait" NAME "{" { attributes signature [ block ] } "}" ;
extend      = "extend" [ generics ] type traits ( "{" { attributes ( [ "pub" ] method | const ) } "}" | NL ) ;
trait_name  = path [ "<" type ">" ] ;
const       = "const" NAME ":" type "=" expr NL ;
test        = "test" "(" STRING ")" block ;
function    = signature block ;
signature   = "fn" NAME [ "!" | "?" ] [ generics ] "(" param % "," ")" [ ":" type ] ;
generics    = "<" ( NAME [ ":" trait_name { "+" trait_name } ] ) % "," ">" ;
param       = "$self" | [ "&" ] "@self"
            | ( "&" REF | pattern ) ":" param_type [ "=" expr ] ;
param_type  = [ "deferred" ] type ;

type        = path [ "<" type % "," ">" ]
            | "any" path
            | "(" type "," type % "," ")"
            | "fn" "(" fn_param % "," ")" [ ":" type ] ;
fn_param    = param_type | "&" "@" type ;

block       = "{" { statement NL } "}" ;
statement   = pattern ":=" expr
            | pattern ":" type "=" expr
            | "defer" ( block | assignment )
            | assignment ;
assignment  = expr [ ( "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "**=" | "&=" | "|=" | "^=" ) expr ]
            | "_" "=" expr ;

expr        = and { "or" and } ;
and         = not { "and" not } ;
not         = "not" not | comparison ;
comparison  = range [ ( "==" | "!=" | "<" | "<=" | ">" | ">=" ) range | "is" pattern ] ;
range       = bit_or [ "..." [ bit_or ] | "..<" bit_or ] ;
bit_or      = bit_xor { "|" bit_xor } ;
bit_xor     = bit_and { "^" bit_and } ;
bit_and     = shift { "&" shift } ;
shift       = sum { ( "<<" | ">>" ) sum } ;
sum         = product { ( "+" | "-" ) product } ;
product     = power { ( "*" | "/" | "%" ) power } ;
power       = unary [ "**" power ] ;
unary       = "-" unary | tried { "as" ( NAME | "any" path ) | "with" "{" ( NAME ":" expr ) % "," "}" } ;
tried       = ( "try" | "try?" | "try!" ) tried | postfix ;
postfix     = primary { "." NAME [ "!" | "?" ] [ type_args ] [ arguments ]
                      | "." DIGITS | "[" expr "]" | arguments } ;
type_args   = "<" type % "," ">" ;
arguments   = "(" ( [ NAME ":" ] [ "&" ] expr ) % "," ")" ;

primary     = NUMBER | DURATION | INSTANT | REGEX | CHAR | STRING | BIN | PATH | "true" | "false" | VAR
            | NAME [ "!" | "?" ] [ type_args ] [ arguments ]
            | path "{" ( NAME ":" expr ) % "," "}"
            | "." NAME [ arguments ]
            | "(" expr ")" | "(" expr "," expr % "," ")"
            | "[" ( [ ".." ] expr ) % "," "]"
            | "[" ":" "]" | "[" ( expr ":" expr ) % "," "]"
            | block | ( "checked" | "unchecked" | "spawn" ) block | if | match | loop | closure
            | "spawn" postfix
            | "return" [ expr ] | "yield" expr
            | "break" [ LABEL ] [ expr ] | "continue" [ LABEL ] ;
if          = "if" expr block [ "else" ( if | block ) ] ;
match       = "match" expr "{" { pattern [ "if" expr ] "=>" assignment ( "," | NL ) } "}" ;
loop        = [ LABEL ":" ] ( "loop" block | "while" expr block
                            | "for" loop_pattern "in" [ "&" ] expr block ) ;
loop_pattern = "&" REF | "(" pattern "," "&" REF ")" | pattern ;
closure     = "fn" "(" param % "," ")" [ ":" type ] block
            | "|" short_param % "," "|" ( assignment | ":" type block ) ;
short_param = ( "&" REF | pattern ) [ ":" param_type ] ;

pattern     = simple { "|" simple } ;
simple      = "_" | VAR | "true" | "false" | STRING | BIN | PATH | INSTANT | REGEX | number
            | end ( "..." [ end ] | "..<" end ) | ( "..." | "..<" ) end
            | ( path | "." NAME ) [ "(" ( pattern % "," | ( NAME ":" pattern ) % "," ) ")" ]
            | "(" pattern "," pattern % "," ")" ;
end         = number ;
number      = [ "-" ] NUMBER | CHAR ;
```

The grammar leaves out some rules that the text gives, such as which patterns can stand where, that a [reserved word](#names) can be the name of a variant, and `and`, `or` and `not` that of a method, that what follows `defer` begins on the same line and with no operator or bracket, that the `postfix` after `spawn` begins with a name, a variable or a literal and ends in `arguments`, that a `;` ends no field, variant or arm of a `match`, that the last of them needs nothing after it, and that a struct value needs parentheses in the head of an `if`.

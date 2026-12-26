//! The `cardinal` command.

mod ast;
mod builtins;
mod check;
mod interp;
mod ir;
mod lexer;
mod parser;
mod source;
mod types;
mod uuid;
mod value;

use source::{Diag, Sources, Span};
use std::io::{self, BufWriter, Write};
use std::process::ExitCode;

const USAGE: &str = "Usage:
  cardinal <file.card>         check and run a program
  cardinal run <file.card>     the same
  cardinal check <file.card>   check a program without running it
  cardinal --version           show the version";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (path, run) = match args.as_slice() {
        ["--version" | "-V"] => {
            println!("cardinal {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["check", path] => (path.to_string(), false),
        ["run", path] | [path] if !path.starts_with('-') => (path.to_string(), true),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    // Deeply nested programs recurse in Rust too, so they get a large stack.
    let thread = std::thread::Builder::new()
        .stack_size(interp::STACK_SIZE)
        .spawn(move || execute(&path, run));
    match thread.expect("a thread can be started").join() {
        Ok(true) => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

fn execute(path: &str, run: bool) -> bool {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return false;
        }
    };
    let mut sources = Sources::default();
    let prelude = include_str!("prelude.card");
    let prelude_start = sources.add("<prelude>", prelude);
    let start = sources.add(path, &text);
    let end = start + text.trim_end().len() as u32;

    let report = |diags: Vec<Diag>| {
        for d in diags {
            eprintln!("{}", sources.render("error", &d));
        }
        false
    };
    let mut items = parser::parse(prelude, prelude_start).expect("the prelude parses");
    match parser::parse(&text, start) {
        Ok(i) => items.extend(i),
        Err(d) => return report(vec![d]),
    }
    let prog = match check::check(&items, start, Span { start: end, end }) {
        Ok(p) => p,
        Err(d) => return report(d),
    };
    drop(items);
    if !run {
        return true;
    }

    let mut out = BufWriter::new(io::stdout());
    let result = interp::run(&prog, &mut out);
    let flushed = out.flush();
    match result {
        Err(p) => {
            eprint!("{}", sources.render("runtime error", &Diag::new(p.span, p.msg)));
            false
        }
        Ok(()) => flushed.is_ok(),
    }
}

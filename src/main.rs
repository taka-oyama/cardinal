//! The `cardinal` command.

use std::process::ExitCode;

/// It is faster than the system's allocator for the many small values that programs make.
#[cfg(all(feature = "mimalloc", not(miri)))] // It is C, which Miri cannot run.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    cardinal::cli()
}

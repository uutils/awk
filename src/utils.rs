// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{
    fmt::Display,
    io::{self, Write},
    panic::{UnwindSafe, catch_unwind, set_hook, take_hook},
};

pub type ExitCode = i32;

/// Exit status of a fatal error raised while running the program, and of a
/// panic, as in gawk. Errors before the program runs exit with
/// [`EXIT_FAILURE`] instead.
pub const AWK_FATAL_CODE: ExitCode = 2;
pub const EXIT_FAILURE: ExitCode = 1;
pub const EXIT_SUCCESS: ExitCode = 0;

fn install_abort_hook() {
    let run_hook = take_hook();

    set_hook(Box::new(move |info| {
        run_hook(info);
        // we must exit here to force our exit code
        std::process::exit(AWK_FATAL_CODE);
    }));
}

/// Ensures exit code 2 on panics, which is GNU's behavior.
#[inline(always)] // Hide from stack trace on panics.
pub fn ensure_consistent_panic<E>(
    f: impl UnwindSafe + FnOnce() -> Result<ExitCode, E>,
) -> Result<ExitCode, E> {
    if cfg!(panic = "abort") {
        // Prevents core dumps on panic. We _might_ want to carve an exception.
        install_abort_hook();
        f()
    } else {
        // If unwinding is enabled, we catch it before the Rust entry point
        // does and exit with our custom exit code. The panic msg is printed.
        match catch_unwind(f) {
            Ok(x) => x,
            Err(_) => Ok(AWK_FATAL_CODE),
        }
    }
}

pub fn fail(err: impl Display, code: ExitCode) -> ExitCode {
    let _ = writeln!(io::stderr(), "{err}");
    code
}

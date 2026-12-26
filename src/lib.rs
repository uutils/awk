// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

// static POSIX: bool = false;

mod cli;
mod event;

use std::{
    env::vars_os,
    ffi::{OsStr, OsString},
    fmt::Display,
    fs,
    io::{BufWriter, Write, stdout},
    iter::once,
    mem::{self, take},
};

use bumpalo::Bump;
use clap::CommandFactory;
use interpreter::{AssignError, CodeGen, ExecMode, Interpreter};
use parser::{Diagnostic, FileCache, IncludeError, Parser, StaticInterner};
use uucore::error::{UError, UIoError, UResult, USimpleError};

use crate::{
    cli::{Args, KeyValue},
    event::{AwkRt, SyncDriver},
};

type ExitCode = i32;

/// Exit status of a fatal error raised while running the program, as in gawk.
const AWK_FATAL_CODE: ExitCode = 2;
/// Errors before the program runs use [`EXIT_FAILURE`].
const EXIT_FAILURE: ExitCode = 1;
/// No errors in execution.
const EXIT_SUCCESS: ExitCode = 0;

fn fatal(err: impl Display) -> Box<dyn UError> {
    USimpleError::new(AWK_FATAL_CODE, format!("fatal: {err}"))
}

/// Initializes the C library locale from the process environment so the regex
/// engine sees the user's character encoding.
#[cfg(unix)]
fn init_locale() {
    // SAFETY: called once at startup before any threads are spawned; the empty
    // string asks the C library to use the locale from the environment.
    unsafe {
        libc::setlocale(libc::LC_ALL, c"".as_ptr());
    }
}

/// Initializes the C library locale; Windows defaults to UTF-8 unless the
/// environment asks for the C or POSIX locale.
#[cfg(windows)]
fn init_locale() {
    let env = std::env::var_os("LC_ALL")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("LANG").filter(|v| !v.is_empty()));
    let name = match env.as_deref().and_then(|v| v.to_str()) {
        Some(v) if v.eq_ignore_ascii_case("C") || v.eq_ignore_ascii_case("POSIX") => c"C",
        _ => c".UTF-8",
    };
    // SAFETY: `name` is a valid NUL-terminated string; called once at startup.
    unsafe {
        libc::setlocale(libc::LC_CTYPE, name.as_ptr());
    }
}

#[cfg(not(any(unix, windows)))]
const fn init_locale() {}

pub fn uu_app() -> clap::Command {
    Args::command()
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    init_locale();
    let args = Args::try_parse_args(args)?;
    let rt_arena = Bump::with_capacity(4000); // 4KB minus metadata-ish
    let (mut cg, metadata, diagnostics) = {
        let ast_arena = Bump::with_capacity(4000);
        let mut parser = Parser::new(&ast_arena, args.pretty_print.is_some())
            .with_strictness(args.posix, args.traditional);
        let ast = if args.program.0.is_empty() {
            let code = args.code.as_ref().unwrap();
            parser.parse(FileCache::Cli(0), code.as_encoded_bytes())
        } else {
            match parser.include_many(&args.program.0) {
                Ok(ast) => Ok(ast),
                Err(IncludeError::Invalid(diagnostics)) => Err(diagnostics),
                Err(err) => return Err(fatal(err)),
            }
        };
        let ast = match ast {
            Ok(ast) => ast,
            Err(mut diagnostics) => {
                diagnostics.flush()?;
                // The program did not parse: exit with 1, as errors before
                // the program runs do.
                return Err(EXIT_FAILURE.into());
            }
        };
        ast.diagnostics.flush()?;

        // gawk only prints the program with --pretty-print; it does not run it.
        if let Some(file) = args.pretty_print {
            fs::write(file, format!("{ast}"))?;
            return Ok(());
        }

        let mut cg = CodeGen::new(&rt_arena);
        if let Err((span, err)) = cg.lower_ast(ast) {
            err.add_diagnostic_cached(&mut ast.diagnostics, span);
            ast.diagnostics.flush()?;
            return Err(EXIT_FAILURE.into());
        }
        (cg, take(&mut ast.loc_metadata), take(&mut ast.diagnostics))
    };

    let bc = cg.bytecode();

    // TODO: do away with this and get the actual debugger running.
    // Until then, dump a bytecode table. Span text must come from the cached
    // program source for that file (`-f` / `--source` / CLI), not `args.code`.
    #[cfg(not(target_arch = "wasm32"))]
    if args.debug.is_some() {
        use comfy_table::{ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};
        use parser::AriadneSpan;

        let mut out = BufWriter::new(stdout().lock());
        assert_eq!(bc.code.len(), bc.metadata.len());

        let bytecode = bc.code.iter().zip(bc.metadata.iter()).map(|(&x, &m)| {
            let (snippet, file_col) = match m.and_then(|m| metadata.get(m)) {
                Some((_, AriadneSpan(file, span))) => {
                    let snippet = diagnostics
                        .source_text(file)
                        .and_then(|src| src.get(span.ix()))
                        .unwrap_or_default();
                    let snippet = String::from_utf8_lossy(snippet);
                    let snippet = snippet
                        .split_once('\n')
                        .map_or_else(|| snippet.to_string(), |(s, _)| format!("{s}..."));
                    (snippet, format!("{file:?}"))
                }
                None => (String::new(), String::new()),
            };
            [format!("{x:?}"), x.to_string(), snippet, file_col]
        });

        let mut table = Table::new();
        table
            .load_style(UTF8_FULL_CONDENSED)
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_header(["Bytecode", "Disassembled", "Span", "File"])
            .add_rows(bytecode);
        writeln!(out, "{table}")?;
    }

    // `--posix` / `--traditional` select ExecMode::Posix (RS first-char-only,
    // FS="" whole-record field, stricter regex). Keep this mapping out of RS-only PRs.
    let mode = if args.posix || args.traditional {
        ExecMode::Posix
    } else {
        ExecMode::Uu
    };
    let mut intrp = Interpreter::new(mode, cg, metadata);
    // `-v name=value` and `-F sepstring` (`-v FS=sepstring`), in command-line
    // order, before BEGIN. Escapes such as `\t` are decoded as in a string
    // literal.
    for KeyValue { var, value } in &args.assign {
        let value = StaticInterner::resolve(*value, |s| lexer::unescape(s, args.posix));
        if let Err(err) = intrp.assign_variable(*var, &value) {
            // A function name is an error (exit 1); an array name or an
            // invalid built-in value is fatal (exit 2).
            let (kind, code) = match err {
                AssignError::Function(_) => ("error", EXIT_FAILURE),
                AssignError::Array(_) | AssignError::Invalid(_) => ("fatal", AWK_FATAL_CODE),
            };
            return Err(USimpleError::new(code, format!("{kind}: {err}")));
        }
    }
    if bc.needs_environ {
        intrp.set_environ(vars_os().map(|(k, v)| (k.into_encoded_bytes(), v.into_encoded_bytes())));
    }
    intrp.set_argv(
        once(args.program_name.as_os_str())
            .chain(args.operands.iter().map(OsString::as_os_str))
            .map(OsStr::as_encoded_bytes),
    );

    // Only a broken stdout may kill awk, so other broken pipes must be errors.
    #[cfg(unix)]
    let _ = uucore::signals::disable_pipe_errors();

    let res = if bc.needs_concurrency {
        cfg_select! {
            target_arch = "wasm32" => {
                unimplemented!("Concurrency in wasm is unsupported at the moment!")
            }
            _ => {
                let dispatch = event::ReactiveDispatch::new(
                    intrp.stdin_stream(),
                    intrp.stdout_stream(),
                    intrp.stderr_stream(),
                )
                .map_err(|err| fatal(UIoError::from(err)))?;
                let driver = event::AsyncDriver::new(dispatch);
                let mut rt = AwkRt::new(&mut intrp, bc, &args.read_queue, driver, diagnostics);
                rt.main_event_loop()
            }
        }
    } else {
        let driver = SyncDriver::default();
        AwkRt::new(&mut intrp, bc, &args.read_queue, driver, diagnostics).main_event_loop()
    };

    // Do not pay teardown costs here.
    mem::forget(intrp);

    res
}

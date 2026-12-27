// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

// static POSIX: bool = false;

mod cli;
mod event;
mod utils;

use std::{
    env::args_os,
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    io::{BufWriter, Write, stdout},
    iter::once,
    mem::take,
    path::Path,
};

use bumpalo::Bump;
use interpreter::{AssignError, CodeGen, ExecMode, Interpreter};
use parser::{Diagnostic, FileCache, IncludeError, Parser, StaticInterner};

use crate::{
    cli::{Args, KeyValue},
    event::{AwkRt, SyncDriver},
    utils::{AWK_FATAL_CODE, EXIT_FAILURE, EXIT_SUCCESS, ensure_consistent_panic, exit_err},
};

fn main() {
    if let Err(e) = ensure_consistent_panic(uu_main) {
        exit_err(Some(e), EXIT_FAILURE)
    }
}

fn uu_main() -> Result<(), Box<dyn Error>> {
    let args = match Args::try_parse_args(args_os()) {
        Ok(args) => args,
        Err(msg) => {
            msg.print()?;
            // `--help` and `--version` succeed; a bad command line does not.
            let code = if msg.use_stderr() {
                EXIT_FAILURE
            } else {
                EXIT_SUCCESS
            };
            exit_err(Option::<&str>::None, code)
        }
    };

    let rt_arena = Bump::with_capacity(4000); // 4KB minus metadata-ish
    let (mut cg, metadata, diagnostics) = {
        let ast_arena = Bump::with_capacity(4000);
        let mut parser = Parser::new(&ast_arena, args.pretty_print.is_some());
        let ast = if args.program.0.is_empty() {
            let code = args.code.as_ref().unwrap();
            parser.parse(FileCache::Cli(0), code.as_encoded_bytes())
        } else {
            match parser.include_many(&args.program.0) {
                Ok(ast) => Ok(ast),
                Err(IncludeError::Invalid(diagnostics)) => Err(diagnostics),
                Err(err) => exit_err(Some(format!("awk: fatal: {err}")), AWK_FATAL_CODE),
            }
        };
        let ast = match ast {
            Ok(ast) => ast,
            Err(mut diagnostics) => {
                diagnostics.flush()?;
                // The program did not parse: exit with 1, as errors before
                // the program runs do.
                exit_err(Option::<&str>::None, EXIT_FAILURE)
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
            exit_err(Option::<&str>::None, EXIT_FAILURE)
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
                        .unwrap_or("");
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
            exit_err(Some(format!("awk: {kind}: {err}")), code);
        }
    }
    let name = program_name();
    intrp.set_argv(
        once(name.as_os_str())
            .chain(args.operands.iter().map(OsString::as_os_str))
            .map(OsStr::as_encoded_bytes),
    );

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
                )?;
                let driver = event::AsyncDriver::new(dispatch);
                let mut rt = AwkRt::new(&mut intrp, bc, &args.read_queue, driver, diagnostics);
                rt.main_event_loop()
            }
        }
    } else {
        AwkRt::new(
            &mut intrp,
            bc,
            &args.read_queue,
            SyncDriver::default(),
            diagnostics,
        )
        .main_event_loop()
    };

    if let Err(err) = res {
        exit_err(Some(err), AWK_FATAL_CODE);
    }

    Ok(())
}

/// `ARGV[0]`: the name awk was run as, without its directory, like gawk.
fn program_name() -> OsString {
    args_os()
        .next()
        .as_deref()
        .and_then(|arg| Path::new(arg).file_name())
        .map_or_else(|| "awk".into(), OsStr::to_os_string)
}

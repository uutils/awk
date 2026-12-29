// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#![allow(dead_code)]

use std::{
    convert::Infallible,
    ffi::{OsStr, OsString},
    mem::replace,
    path::{Path, PathBuf},
};

use clap::{
    ArgAction, ArgMatches, CommandFactory, Error, FromArgMatches, Parser, ValueEnum,
    builder::{TypedValueParser, ValueParserFactory},
    error::ErrorKind,
    value_parser,
};
use lexer::{BlobId, StaticInterner, Token};
use memchr::memchr;
use parser::{Identifier, ProgramSource, Variable};

#[derive(Parser, Debug)]
#[clap(version, name = "uutils AWK")]
#[clap(about = ::std::concat!("uutils awk ", ::std::env!("CARGO_PKG_VERSION")))]
pub struct Args {
    /// `ARGV[0]`: the name we were run as (without its path).
    #[arg(skip)]
    pub program_name: OsString,
    /// The program text unless -f or --source gives it, then the inputs and assignments,
    /// kept as typed for `ARGV`. Options end at the first of them, as in gawk.
    #[arg(required_unless_present_any = ["file", "source"], trailing_var_arg = true)]
    pub operands: Vec<OsString>,
    #[arg(skip)]
    pub code: Option<OsString>,
    #[command(flatten)]
    pub program: ProgramSources,
    #[arg(skip)]
    pub read_queue: Vec<ArgQueueItem>,
    #[arg(short = 'F', long)]
    pub field_separator: Option<OsString>,
    #[arg(short = 'v', long)]
    pub assign: Vec<KeyValue>,
    #[arg(short = 'b', long)]
    pub characters_as_bytes: bool,
    #[arg(short = 'c', long)]
    pub traditional: bool,
    #[arg(short = 'C', long)]
    pub copyright: bool,
    #[arg(
        short = 'd',
        long,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "./awkvars.out",
        help = "[default value, if empty: `./awkvars.out`]"
    )]
    pub dump_variables: Option<PathBuf>,
    #[arg(short = 'D', long, num_args = 0..=1, require_equals = true, default_missing_value = "", value_parser = parse_debug_mode)]
    pub debug: Option<DebugMode>,
    #[arg(short = 'E', long)]
    pub exec: Option<PathBuf>,
    #[arg(short = 'g', long)]
    pub gen_pot: bool,
    #[arg(short = 'i', long)]
    pub include: Vec<PathBuf>,
    #[arg(short = 'I', long)]
    pub trace: bool,
    #[arg(short = 'l', long)]
    pub load: Vec<OsString>,
    #[arg(short = 'L', long, num_args = 0..=1, require_equals = true, default_missing_value = "basic", value_enum)]
    pub lint: Vec<LintMode>,
    #[arg(short = 'M', long)]
    pub bignum: bool,
    #[arg(short = 'n', long)]
    pub non_decimal_data: bool,
    #[arg(short = 'N', long)]
    pub use_lc_numeric: bool,
    #[arg(short = 'o',
         long,
         num_args = 0..=1,
         require_equals = true,
         default_missing_value = "./awkprof.out",
         help = "[default value, if empty: `./awkprof.out`]"
     )]
    pub pretty_print: Option<PathBuf>,
    #[arg(short = 'O', long, default_value_t = true, action = ArgAction::SetTrue, overrides_with = "no_optimize")]
    pub optimize: bool,
    #[arg(short = 's', long = "no-optimize", action = ArgAction::SetTrue, overrides_with = "optimize")]
    pub no_optimize: bool,
    #[arg(short = 'p',
        long,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "./awkprof.out",
        help = "[default value, if empty: `./awkprof.out`]"
    )]
    pub profile: Option<PathBuf>,
    #[arg(short = 'P', long)]
    pub posix: bool,
    #[arg(short = 'r', long, default_value_t = true, action = ArgAction::SetTrue)]
    pub re_interval: bool,
    #[arg(short = 'S', long)]
    pub sandbox: bool,
    #[arg(short = 't', long)]
    pub lint_old: bool,
    #[arg(short = 'k', long, conflicts_with = "posix")]
    pub csv: bool,
}

impl Args {
    /// Parses the command line like `try_parse_from`, then settles the operands:
    /// without -f or --source the first one is the program text, and no inputs means stdin.
    /// `-F sepstring` becomes the assignment `FS=sepstring` among the `-v` ones,
    /// in command-line order, so the later of `-F` and `-v FS=` wins.
    pub fn try_parse_args<I, T>(itr: I) -> Result<Self, Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let mut raw = itr.into_iter().map(Into::into).peekable();
        let program_name = raw
            .peek()
            .and_then(|arg| Path::new(arg).file_name())
            .map_or_else(|| "awk".into(), OsStr::to_os_string);
        let mut cmd = Self::command();
        cmd.build();
        let matches = cmd.try_get_matches_from_mut(split_attached_equals(&cmd, raw))?;
        let mut args = Self::from_arg_matches(&matches)?;
        args.program_name = program_name;
        if let Some(fs) = args.field_separator.take()
            && let Some(fs_index) = matches.index_of("field_separator")
        {
            let earlier = matches
                .indices_of("assign")
                .into_iter()
                .flatten()
                .take_while(|&index| index < fs_index)
                .count();
            args.assign.insert(earlier, KeyValue::field_separator(&fs));
        }
        if args.program.0.is_empty() && !args.operands.is_empty() {
            args.code = Some(args.operands.remove(0));
        }
        args.read_queue = args
            .operands
            .iter()
            .map(|operand| ArgQueueItem::from_operand(operand))
            .collect();
        if args.read_queue.is_empty() {
            args.read_queue.push(ArgQueueItem::Stdio);
        }
        Ok(args)
    }
}

/// Moves an attached short option value that starts with `=` into an
/// argument of its own: `-F=` becomes `-F` `=`, and `-cF==` becomes `-cF`
/// `==`. clap drops one leading `=` from an attached value, so `-F=` would
/// give an empty FS, but awk keeps it. A separate value is read verbatim.
///
/// Only the arguments clap parses as options are rewritten. An option's value
/// in the next argument, as in `-v x=1`, is left alone, and so is
/// everything from `--` or the first operand on: in `awk '{}' -F=`, `-F=` is
/// an input file.
fn split_attached_equals(
    cmd: &clap::Command,
    argv: impl IntoIterator<Item = OsString>,
) -> Vec<OsString> {
    let mut argv = argv.into_iter();
    let mut out: Vec<OsString> = argv.next().into_iter().collect();
    // Whether the previous option waits for its value in the next argument.
    let mut value_next = false;
    while let Some(arg) = argv.next() {
        let bytes = arg.as_encoded_bytes();
        // Like clap, an option takes the next argument as its value unless
        // that argument looks like an option itself.
        if replace(&mut value_next, false) && (bytes == b"-" || !bytes.starts_with(b"-")) {
            out.push(arg);
            continue;
        }
        if bytes == b"-" || bytes == b"--" || !bytes.starts_with(b"-") {
            out.push(arg);
            out.extend(argv);
            break;
        }
        if let Some(long) = bytes.strip_prefix(b"--") {
            value_next = !long.contains(&b'=')
                && cmd.get_arguments().any(|opt| {
                    opt.get_long().is_some_and(|name| name.as_bytes() == long)
                        && opt.get_action().takes_values()
                        && !opt.is_require_equals_set()
                });
            out.push(arg);
            continue;
        }
        let (fix, next) = split_short_cluster(cmd, bytes);
        value_next = next;
        match fix {
            Some(ClusterFix::Equals(at)) => {
                let mut fixed = bytes.to_vec();
                fixed.insert(at, b'=');
                // SAFETY: only an ASCII byte was inserted between two characters.
                out.push(unsafe { OsString::from_encoded_bytes_unchecked(fixed) });
            }
            Some(ClusterFix::Split(at)) => {
                let (flags, value) = bytes.split_at(at);
                // SAFETY: both halves of an encoded string split just before an
                // ASCII `=` are valid encoded strings.
                let (flags, value) = unsafe {
                    (
                        OsStr::from_encoded_bytes_unchecked(flags).to_owned(),
                        OsStr::from_encoded_bytes_unchecked(value).to_owned(),
                    )
                };
                out.extend([flags, value]);
            }
            None => out.push(arg),
        }
    }
    out
}

/// How to rewrite a short option cluster for clap.
enum ClusterFix {
    /// Move the attached value that starts at this index into its own argument.
    Split(usize),
    /// Insert the `=` clap needs before this index: `-Lfatal` is `-L=fatal`.
    Equals(usize),
}

/// Reads a cluster of short options such as `-cF=` or `-bLfatal`. Returns how
/// to rewrite it, and whether it ends with an option that takes its value from
/// the next argument. An option with an optional value only takes an attached
/// one, as gawk does, and clap wants that after an `=`.
fn split_short_cluster(cmd: &clap::Command, cluster: &[u8]) -> (Option<ClusterFix>, bool) {
    for (at, &flag) in cluster.iter().enumerate().skip(1) {
        let Some(opt) = cmd
            .get_arguments()
            .find(|opt| opt.get_short() == Some(char::from(flag)))
        else {
            // Not an option clap knows, which it rejects.
            return (None, false);
        };
        if !opt.get_action().takes_values() {
            continue;
        }
        let fix = match cluster.get(at + 1) {
            None => return (None, !opt.is_require_equals_set()),
            Some(b'=') if opt.is_require_equals_set() => None,
            Some(b'=') => Some(ClusterFix::Split(at + 1)),
            Some(_) if opt.is_require_equals_set() => Some(ClusterFix::Equals(at + 1)),
            Some(_) => None,
        };
        return (fix, false);
    }
    (None, false)
}

/// The `-f` files and `--source` texts in command-line order, as gawk reads them.
/// clap keeps each option in its own list, so the order comes from their indices.
#[derive(Clone, Debug, Default)]
pub struct ProgramSources(pub Vec<ProgramSource>);

impl FromArgMatches for ProgramSources {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, Error> {
        let files = matches.indices_of("file").into_iter().flatten().zip(
            matches
                .get_many::<PathBuf>("file")
                .into_iter()
                .flatten()
                .map(|path| ProgramSource::File(path.clone())),
        );
        let texts = matches.indices_of("source").into_iter().flatten().zip(
            matches
                .get_many::<OsString>("source")
                .into_iter()
                .flatten()
                .map(|text| ProgramSource::Text(text.clone())),
        );
        let mut sources: Vec<_> = files.chain(texts).collect();
        sources.sort_by_key(|&(index, _)| index);
        Ok(Self(
            sources.into_iter().map(|(_, source)| source).collect(),
        ))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl clap::Args for ProgramSources {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        cmd.arg(
            clap::Arg::new("file")
                .short('f')
                .long("file")
                .value_name("FILE")
                .action(ArgAction::Append)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            clap::Arg::new("source")
                .short('e')
                .long("source")
                .value_name("SOURCE")
                .action(ArgAction::Append)
                .value_parser(value_parser!(OsString)),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        Self::augment_args(cmd)
    }
}

#[derive(Clone, Debug)]
pub enum ArgQueueItem {
    File(PathBuf),
    Assignment(KeyValue),
    Stdio,
}

impl ArgQueueItem {
    pub fn from_operand(value: &OsStr) -> Self {
        if value == OsStr::new("-") {
            Self::Stdio
        } else if let Ok(key_val) = KeyValue::parse_from(value) {
            Self::Assignment(key_val)
        } else {
            Self::File(PathBuf::from(value))
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum LintMode {
    Basic,
    Fatal,
    Invalid,
    #[value(name = "no-ext")]
    NoExt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebugMode {
    Interactive,
    File(PathBuf),
}

#[allow(clippy::unnecessary_wraps)]
fn parse_debug_mode(s: &str) -> Result<DebugMode, Infallible> {
    if s.is_empty() {
        Ok(DebugMode::Interactive)
    } else {
        Ok(DebugMode::File(s.into()))
    }
}

/// A `name=value` assignment from `-v` or an operand. `value` is the raw
/// text; escape sequences in it are decoded when it is assigned.
#[derive(Clone, Debug)]
pub struct KeyValue {
    pub var: Variable,
    pub value: BlobId,
}

impl KeyValue {
    fn parse_from(value: &OsStr) -> Result<Self, Error> {
        // TODO: move to ariadne.
        let err = |msg| Err(Error::raw(ErrorKind::InvalidValue, msg));
        let bytes = value.as_encoded_bytes();
        let Some(del) = memchr(b'=', bytes) else {
            return err("Expected `key=value`");
        };
        let (key, value) = bytes.split_at(del);

        // SAFETY: `=` is a valid char boundary; encoded bytes are also valid.
        let value = StaticInterner::intern(&value[1..]);
        let mut lex = Token::lex(key, false, false);
        let var = match lex.next() {
            Some(Ok(Token::Identifier(literal))) => match lex.next() {
                None => {
                    Variable::User(Identifier { namespace: StaticInterner::awk_ident(), literal })
                }
                Some(Ok(Token::PathSpec))
                    if let Some(Ok(Token::Identifier(ident))) = lex.next() =>
                {
                    Variable::User(Identifier { namespace: literal, literal: ident })
                }
                _ => return err("Invalid identifier"),
            },
            // Built-in variables such as `FS` are tokens of their own.
            Some(Ok(token)) if let Some(var) = Variable::built_in(&token) => var,
            _ => return err("Invalid identifier"),
        };

        let None = lex.next() else {
            return err("Expected `key=value`");
        };
        Ok(Self { var, value })
    }

    /// The assignment `-F sepstring` stands for: `FS=sepstring`.
    fn field_separator(value: &OsStr) -> Self {
        Self {
            var: Variable::Fs,
            value: StaticInterner::intern(value.as_encoded_bytes()),
        }
    }
}

impl TypedValueParser for KeyValueFactory {
    type Value = KeyValue;

    fn parse_ref(
        &self,
        _cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, Error> {
        KeyValue::parse_from(value)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyValueFactory;

impl ValueParserFactory for KeyValue {
    type Parser = KeyValueFactory;

    fn value_parser() -> Self::Parser {
        KeyValueFactory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The raw `-F` value, which is the last `FS` assignment (`-F` is one).
    fn field_separator(argv: &[&str]) -> Option<OsString> {
        let parsed = Args::try_parse_args(argv).unwrap();
        parsed
            .assign
            .iter()
            .rev()
            .find(|kv| matches!(kv.var, Variable::Fs))
            .map(|kv| {
                let bytes = StaticInterner::resolve(kv.value, <[u8]>::to_vec);
                OsString::from(String::from_utf8(bytes).expect("test values are UTF-8"))
            })
    }

    #[test]
    fn attached_field_separator_keeps_leading_equals() {
        // Expected values are what gawk and onetrue use for each `-F` spelling.
        for (argv, expected) in [
            (&["awk", "-F=", "{}"][..], "="),
            (&["awk", "-F==", "{}"], "=="),
            (&["awk", "-F=:", "{}"], "=:"),
            (&["awk", "-c", "-F=", "{}"], "="),
            (&["awk", "-cF=", "{}"], "="),
            (&["awk", "-cb", "-F=", "{}"], "="),
            (&["awk", "-cbF==", "{}"], "=="),
            (&["awk", "-vx=1", "-F=", "{}"], "="),
            (&["awk", "-v", "x=1", "-F=", "{}"], "="),
            (&["awk", "-f", "prog.awk", "-F="], "="),
            (&["awk", "-F,", "{}"], ","),
            (&["awk", "-F:", "{}"], ":"),
        ] {
            assert_eq!(
                field_separator(argv).as_deref(),
                Some(OsStr::new(expected)),
                "{argv:?}"
            );
        }
    }

    #[test]
    fn attached_field_separator_after_an_optional_value() {
        // -d, -L and the like take a value only if it is attached, so `-F=` is still -F.
        for argv in [
            &["awk", "-d", "-F=", "{}"][..],
            &["awk", "-dvars.out", "-F=", "{}"],
            &["awk", "-Lfatal", "-F=", "{}"],
            &["awk", "--lint", "-F=", "{}"],
            &["awk", "--lint=fatal", "-F=", "{}"],
        ] {
            assert_eq!(
                field_separator(argv).as_deref(),
                Some(OsStr::new("=")),
                "{argv:?}"
            );
        }
        // A separate value is not the option's: `vars.out` is the program text
        // and `-F=` after it is an input.
        let args = Args::try_parse_args(["awk", "-d", "vars.out", "-F=", "{}"]).unwrap();
        assert_eq!(args.code.as_deref(), Some(OsStr::new("vars.out")));
        assert!(args.assign.iter().all(|kv| !matches!(kv.var, Variable::Fs)));
        assert!(matches!(
            &args.read_queue[..],
            [ArgQueueItem::File(a), ArgQueueItem::File(b)]
                if a == Path::new("-F=") && b == Path::new("{}")
        ));
    }

    #[test]
    fn optional_value_after_a_separate_one_is_attached() {
        for argv in [
            &["awk", "--source", "{}", "-Lfatal"][..],
            &["awk", "--assign", "x=1", "-Lfatal", "{}"],
            &["awk", "-bLfatal", "{}"],
            &["awk", "-v", "x=1", "-Lfatal", "{}"],
        ] {
            let args = Args::try_parse_args(argv).unwrap();
            assert_eq!(args.lint, [LintMode::Fatal], "{argv:?}");
        }
    }

    #[test]
    fn optional_value_options_do_not_take_the_next_argument() {
        // The program text follows `--lint`, so what comes after it is an input.
        let args = Args::try_parse_args(["awk", "--lint", "{}", "-F="]).unwrap();
        assert!(args.assign.iter().all(|kv| !matches!(kv.var, Variable::Fs)));
        assert!(matches!(
            &args.read_queue[..],
            [ArgQueueItem::File(path)] if path == Path::new("-F=")
        ));
        // An attached value after `=` is kept whole.
        let args = Args::try_parse_args(["awk", "-L=fatal", "{}"]).unwrap();
        assert_eq!(args.lint, [LintMode::Fatal]);
    }

    #[test]
    fn attached_value_of_other_options_keeps_leading_equals() {
        // clap dropped the `=` of any attached value, so `-f=p` read `p`.
        let args = Args::try_parse_args(["awk", "-f=p"]).unwrap();
        assert!(
            matches!(&args.program.0[..], [ProgramSource::File(path)] if path == Path::new("=p")),
            "{:?}",
            args.program
        );
        // `=x=1` is not an assignment, where clap made `-v=x=1` mean `x=1`.
        assert!(Args::try_parse_args(["awk", "-v=x=1", "{}"]).is_err());
    }

    #[test]
    fn separate_field_separator_is_unchanged() {
        assert_eq!(
            field_separator(&["awk", "-F", "=", "{}"]).as_deref(),
            Some(OsStr::new("=")),
        );
        assert_eq!(
            field_separator(&["awk", "-F", "==", "{}"]).as_deref(),
            Some(OsStr::new("==")),
        );
        assert_eq!(
            field_separator(&["awk", "-F", "", "{}"]).as_deref(),
            Some(OsStr::new("")),
        );
    }

    #[test]
    fn program_name_is_the_first_argument_without_its_path() {
        let args = Args::try_parse_args(["/usr/bin/gawk", "{}"]).unwrap();
        assert_eq!(args.program_name, "gawk");
    }

    #[test]
    fn single_t_is_not_tab() {
        // gawk and this crate take `-Ft` as the literal `t`; onetrue takes it as a tab.
        assert_eq!(
            field_separator(&["awk", "-Ft", "{}"]).as_deref(),
            Some(OsStr::new("t")),
        );
    }

    #[test]
    fn operands_after_the_program_are_not_options() {
        let args = Args::try_parse_args(["awk", "{}", "-F=", "-F:"]).unwrap();
        assert!(args.assign.iter().all(|kv| !matches!(kv.var, Variable::Fs)));
        let files: Vec<&Path> = args
            .read_queue
            .iter()
            .filter_map(|item| match item {
                ArgQueueItem::File(path) => Some(path.as_path()),
                _ => None,
            })
            .collect();
        assert_eq!(files, [Path::new("-F="), Path::new("-F:")]);
    }

    #[test]
    fn arguments_after_double_dash_are_not_options() {
        assert_eq!(
            field_separator(&["awk", "-F,", "--", "-F="]).as_deref(),
            Some(OsStr::new(",")),
        );
        let args = Args::try_parse_args(["awk", "-F,", "--", "-F="]).unwrap();
        assert_eq!(args.code.as_deref(), Some(OsStr::new("-F=")));
    }
}

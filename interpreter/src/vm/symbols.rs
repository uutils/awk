// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! TODO: `SYMTAB`, `FUNCTAB`, `PROCINFO` magic, auto-set variables.

use std::{iter::once, mem::take};

use ahash::RandomState;
use bumpalo::Bump;
use indexmap_allocator_api::IndexMap;
use itertools::Itertools;
use memchr::{memchr_iter, memchr2_iter, memchr3_iter};
use minrx::RegexError;
use parser::{Identifier, Span, SpanExt, StaticInterner};
use smallvec::SmallVec;

use crate::{
    ExecMode, exactly_one_char,
    ir::{BuiltInVar, UserNonLocal},
    vm::{
        Function, regex,
        types::{ArrayMap, Value},
    },
};

#[derive(Debug)]
pub(super) struct RawSymbolTable<'a, T>(IndexMap<Identifier, T, RandomState, &'a Bump>);

#[derive(Debug)]
#[allow(dead_code)]
pub struct SymbolTable<'a> {
    pub(super) user: RawSymbolTable<'a, Value<'a>>,
    pub(super) functions: RawSymbolTable<'a, Option<Function>>,
    // Built-in variables as dedicated fields. `ENVIRON`, `PROCINFO`, `SYMTAB`, and
    // `FUNCTAB` are intentionally omitted — they will be separate instructions.
    /// Number of elements in `ARGV`. Set from the CLI at startup; the program may
    /// change it to add/drop input files.
    pub(super) argc: Value<'a>,
    /// GNU extension: index in `ARGV` of the current input file. Updated when the
    /// interpreter opens the next file.
    pub(super) argind: Value<'a>,
    /// Command-line arguments (`ARGV[0]` … `ARGV[ARGC-1]`). Filled at startup;
    /// rewriting elements changes which files are read.
    pub(super) argv: Value<'a>,
    /// GNU extension: binary I/O mode on non-POSIX platforms. Examined when
    /// opening files or pipes.
    pub(super) binmode: Value<'a>,
    /// `sprintf` format for number→string conversion outside `print`. Default
    /// `"%.6g"`. Read on numeric-to-string coercion.
    pub(super) convfmt: Value<'a>,
    /// GNU extension: set to a descriptive string when redirected `getline`, a
    /// read, or `close` fails.
    pub(super) errno: Value<'a>,
    /// GNU extension: whitespace-separated fixed field widths. When assigned,
    /// overrides `FS` for input field splitting.
    pub(super) fieldwidths: Value<'a>,
    /// Current input file name (`"-"` for stdin). Updated on each file switch;
    /// empty in `BEGIN` until input starts.
    pub(super) filename: Value<'a>,
    /// Record number within the current file. Incremented per record; reset when
    /// a new file is opened.
    pub(super) fnr: Value<'a>,
    /// GNU extension: regexp describing field contents. When assigned, overrides
    /// `FS` for input field splitting.
    pub(super) fpat: Value<'a>,
    /// Input field separator. Default `" "`. Examined when splitting `$0`.
    pub(super) fs: Value<'a>,
    /// GNU extension: non-zero enables case-insensitive string/regexp ops.
    pub(super) ignorecase: Value<'a>,
    /// GNU extension: dynamic control of `--lint` from AWK code.
    pub(super) lint: Value<'a>,
    /// Total records read so far. Incremented on each record read.
    pub(super) nr: Value<'a>,
    /// `sprintf` format for numbers in `print`. Default `"%.6g"`.
    pub(super) ofmt: Value<'a>,
    /// Output field separator. Default `" "`. Inserted between `print` fields.
    pub(super) ofs: Value<'a>,
    /// Output record separator. Default `"\n"`. Appended after each `print`.
    pub(super) ors: Value<'a>,
    /// GNU extension: working precision for arbitrary-precision floats. Default
    /// `53`.
    pub(super) prec: Value<'a>,
    /// GNU extension: rounding mode for arbitrary-precision arithmetic. Default
    /// `"N"` (IEEE-754 roundTiesToEven).
    pub(super) roundmode: Value<'a>,
    /// Input record separator. Default `"\n"`. Examined when reading records.
    pub(super) rs: Value<'a>,
    /// GNU extension: input text that matched `RS` for the last record read.
    pub(super) rt: Value<'a>,
    /// Start index (1-based) of the last `match()` hit; `0` if none. Set by
    /// `match()`.
    pub(super) rstart: Value<'a>,
    /// Length of the last `match()` hit (`-1` after a failed match). Set by
    /// `match()`.
    pub(super) rlength: Value<'a>,
    /// Subscript separator for multi-dimensional array keys. Default `"\034"`.
    /// Read when building compound array indices.
    pub(super) subsep: Value<'a>,
    /// GNU extension: gettext text domain for localized strings. Default
    /// `"messages"`.
    pub(super) textdomain: Value<'a>,
}

// TODO: variable `NF` should probably live here. Maybe this should just live
// inside the symbol table and also hold `FS`, `FPAT`, and `FIELDWIDTHS` but the
// borrow checker might complain.
#[derive(Debug, Default)]
pub struct Record {
    raw: Vec<u8>,
    fields: Option<Vec<Span>>,
    /// Indexed like `fields`: what each field was assigned, if anything.
    field_kinds: Vec<FieldKind>,
    /// What `$0` was assigned; a record rebuilt from its fields is text.
    dollar_zero_kind: FieldKind,
    split_mode: SplitMode,
    /// Parsed `FIELDWIDTHS` designators; filled on assignment, used per record.
    fieldwidths: Vec<FieldWidth>,
}

/// How a field reads back: from its text, or as the value it was assigned.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum FieldKind {
    /// Split from the record: a numeric string if it looks like a number.
    #[default]
    Input,
    Text,
    Number(f64),
}

impl FieldKind {
    fn of(val: &Value) -> Self {
        if val.is_plain_string() {
            Self::Text
        } else if val.is_number() {
            Self::Number(val.to_num())
        } else {
            Self::Input
        }
    }
}

// TODO: add variants for overridden modes (GNU CSV ext) and/or to `ExecMode`.
#[derive(Clone, Copy, Debug, Default)]
enum SplitMode {
    #[default]
    FsWhitespace,
    FsRegex,
    FsSingleChar(char),
    FsCharOrNewline(char),
    FsFieldPerChar,
    FsPosixEmpty,
    Fpat,
    Fieldwidths,
}

impl<'a, T> RawSymbolTable<'a, T> {
    pub(super) fn new_in(arena: &'a Bump) -> Self {
        Self(IndexMap::new_in(arena))
    }

    pub(super) fn register(&mut self, ident: Identifier, value: T) -> UserNonLocal {
        if let Some(index) = self.0.get_index_of(&ident) {
            UserNonLocal(index.try_into().unwrap())
        } else {
            UserNonLocal(self.0.insert_full(ident, value).0.try_into().unwrap())
        }
    }

    #[inline(always)]
    pub(super) fn get_index(&self, var: UserNonLocal) -> Option<&T> {
        self.0.get_index(var.0 as usize).map(|x| x.1)
    }

    #[inline(always)]
    pub(super) fn get_index_mut(&mut self, var: UserNonLocal) -> Option<&mut T> {
        self.0.get_index_mut(var.0 as usize).map(|x| x.1)
    }

    #[inline(always)]
    pub(super) fn lookup(&mut self, ident: Identifier) -> Option<(UserNonLocal, &mut T)> {
        self.0
            .get_index_of(&ident)
            .map(|ix| (UserNonLocal(ix.try_into().unwrap()), &mut self.0[ix]))
    }

    #[inline(always)]
    pub(super) fn contains(&self, ident: Identifier) -> bool {
        self.0.contains_key(&ident)
    }

    #[inline(always)]
    pub(super) fn get_id(&self, ident: Identifier) -> Option<UserNonLocal> {
        self.0
            .get_index_of(&ident)
            .map(|ix| UserNonLocal(ix.try_into().unwrap()))
    }
}

impl<'a> SymbolTable<'a> {
    pub fn new_in(arena: &'a Bump) -> Self {
        Self {
            user: RawSymbolTable::new_in(arena),
            functions: RawSymbolTable::new_in(arena),
            // Static / well-known defaults; I/O-driven values stay at their
            // pre-input zeros/empties until the reader wires them up.
            argc: Value::new_int(0),
            argind: Value::new_int(0),
            argv: Value::empty_array(),
            binmode: Value::new_int(0),
            convfmt: Value::new_str(b"%.6g"),
            errno: Value::new_str(b""),
            fieldwidths: Value::new_str(b""),
            filename: Value::new_str(b""),
            fnr: Value::new_int(0),
            fpat: Value::new_str(b"[^[:space:]]+"),
            fs: Value::new_str(b" "),
            ignorecase: Value::new_int(0),
            lint: Value::new_int(0),
            nr: Value::new_int(0),
            ofmt: Value::new_str(b"%.6g"),
            ofs: Value::new_str(b" "),
            ors: Value::new_str(b"\n"),
            prec: Value::new_int(53),
            roundmode: Value::new_str(b"N"),
            rs: Value::new_str(b"\n"),
            rt: Value::new_str(b""),
            rstart: Value::new_int(0),
            rlength: Value::new_int(0),
            subsep: Value::new_str(b"\x1c"),
            textdomain: Value::new_str(b"messages"),
        }
    }

    /// Populate `ARGC` / `ARGV` from a process argument list (`ARGV[0]` is the
    /// program name). Indices are decimal strings, as in AWK.
    pub fn set_argc_argv<I, S>(&mut self, args: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<[u8]>,
    {
        let mut map = ArrayMap::default();
        let mut n = 0;
        for arg in args {
            map.insert(
                n.to_string().into_bytes(),
                Value::new_string(arg.as_ref().into()),
            );
            n += 1;
        }
        self.argc = Value::new_int(n);
        self.argv = Value::new_array(map);
    }

    #[inline(always)]
    pub(super) fn user_mut(&mut self, var: UserNonLocal) -> &mut Value<'a> {
        self.user.get_index_mut(var).unwrap()
    }

    #[inline(always)]
    pub(super) fn user(&self, var: UserNonLocal) -> &Value<'a> {
        self.user.get_index(var).unwrap()
    }

    #[inline(always)]
    pub fn register_user_var(&mut self, var: Identifier) -> UserNonLocal {
        self.user.register(var, Value::new_untyped())
    }

    /// Registers a hidden global for the interpreter's own state, such as the
    /// open flag of a range rule. Its name starts with `@`, which no awk
    /// identifier can contain, so no program can name it.
    pub fn register_internal_var(&mut self, name: &str) -> Identifier {
        let ident = Identifier {
            namespace: StaticInterner::intern_ident("awk"),
            literal: StaticInterner::intern_ident(&format!("@{name}")),
        };
        self.register_user_var(ident);
        ident
    }

    /// Reserve a function name before its body is lowered so variable uses can
    /// detect the shared function/variable name space.
    #[inline(always)]
    pub fn reserve_user_fun(&mut self, name: Identifier) -> UserNonLocal {
        self.functions.register(name, None)
    }

    #[inline(always)]
    pub fn is_user_fun(&self, name: Identifier) -> bool {
        self.functions.contains(name)
    }

    #[inline(always)]
    pub fn register_user_fun(&mut self, name: Identifier, fun: Function) -> UserNonLocal {
        if let Some((nl, f)) = self.functions.lookup(name) {
            *f = Some(fun);
            nl
        } else {
            self.functions.register(name, Some(fun))
        }
    }

    #[inline(always)]
    pub fn get_user_fun(&mut self, name: Identifier) -> UserNonLocal {
        self.functions.register(name, None)
    }

    #[inline(always)]
    pub fn user_var_id(&self, name: Identifier) -> Option<UserNonLocal> {
        self.user.get_id(name)
    }

    pub fn get_btin(&self, var: BuiltInVar) -> &Value<'a> {
        match var {
            BuiltInVar::Nr => &self.nr,
            BuiltInVar::Fs => &self.fs,
            BuiltInVar::Fpat => &self.fpat,
            BuiltInVar::Fieldwidths => &self.fieldwidths,
            BuiltInVar::Rs => &self.rs,
            BuiltInVar::Rt => &self.rt,
            BuiltInVar::Ofs => &self.ofs,
            BuiltInVar::Ors => &self.ors,
            BuiltInVar::Filename => &self.filename,
            BuiltInVar::Argc => &self.argc,
            BuiltInVar::Argv => &self.argv,
            BuiltInVar::Subsep => &self.subsep,
            BuiltInVar::Fnr => &self.fnr,
            BuiltInVar::Argind => &self.argind,
            BuiltInVar::Ofmt => &self.ofmt,
            BuiltInVar::Rstart => &self.rstart,
            BuiltInVar::Rlength => &self.rlength,
            _ => todo!(),
        }
    }

    pub fn get_btin_mut(&mut self, var: BuiltInVar) -> &mut Value<'a> {
        match var {
            BuiltInVar::Nr => &mut self.nr,
            BuiltInVar::Fs => &mut self.fs,
            BuiltInVar::Fpat => &mut self.fpat,
            BuiltInVar::Fieldwidths => &mut self.fieldwidths,
            BuiltInVar::Rs => &mut self.rs,
            BuiltInVar::Rt => &mut self.rt,
            BuiltInVar::Ofs => &mut self.ofs,
            BuiltInVar::Ors => &mut self.ors,
            BuiltInVar::Filename => &mut self.filename,
            BuiltInVar::Argc => &mut self.argc,
            BuiltInVar::Argv => &mut self.argv,
            BuiltInVar::Subsep => &mut self.subsep,
            BuiltInVar::Fnr => &mut self.fnr,
            BuiltInVar::Argind => &mut self.argind,
            BuiltInVar::Ofmt => &mut self.ofmt,
            BuiltInVar::Rstart => &mut self.rstart,
            BuiltInVar::Rlength => &mut self.rlength,
            _ => todo!(),
        }
    }
}

impl Record {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn nf<'a>(
        &mut self,
        symbols: &mut SymbolTable<'a>,
        mode: ExecMode,
    ) -> Result<Value<'a>, RegexError> {
        let fields = self.split_fields_raw(symbols, mode)?;
        Ok(Value::new_int(fields.len() as i32 - 1))
    }

    pub fn enable_fs_splitting(&mut self, fs: &Value, rs: &Value, mode: ExecMode) {
        self.split_mode = SplitMode::from_fs(fs, rs, mode);
    }

    /// Follows `RS` for the splitting mode: in paragraph mode (`RS = ""`) a
    /// newline also separates fields when `FS` is a single character.
    pub fn sync_rs_splitting(&mut self, rs: &Value) {
        self.split_mode = match self.split_mode {
            SplitMode::FsSingleChar(c) | SplitMode::FsCharOrNewline(c) => {
                SplitMode::single_char(c, rs)
            }
            other => other,
        };
    }

    pub const fn enable_fpat_splitting(&mut self) {
        self.split_mode = SplitMode::Fpat;
    }

    /// Enables FIELDWIDTHS mode after validating/parsing `val` once.
    ///
    /// Returns `Err(())` for an invalid spec (caller should fatal like gawk).
    pub fn enable_fieldwidths_splitting(&mut self, val: &Value) -> Result<(), ()> {
        self.fieldwidths = parse_fieldwidths(&val.to_bytes()).ok_or(())?;
        self.split_mode = SplitMode::Fieldwidths;
        Ok(())
    }

    /// Splits the fields if unsplit and grants access to the inner buffer of
    /// spans of the record.
    fn split_fields_raw(
        &mut self,
        symbols: &mut SymbolTable,
        mode: ExecMode,
    ) -> Result<&mut Vec<Span>, RegexError> {
        Ok(if let Some(ref mut fields) = self.fields {
            fields
        } else if self.raw.is_empty() {
            // An empty record has no fields, whatever FS is
            self.init_fields().1
        } else {
            match self.split_mode {
                SplitMode::FsWhitespace => self.fs_whitespace_split(),
                SplitMode::FsRegex => {
                    return self.fs_regex_split(&symbols.fs.regex_source(mode), mode);
                }
                SplitMode::FsSingleChar(c) => self.fs_char_split(c),
                SplitMode::FsCharOrNewline(c) => self.fs_char_or_newline_split_utf8(c),
                SplitMode::FsFieldPerChar => self.fs_all_split(),
                SplitMode::FsPosixEmpty => self.fs_empty_posix_split(),
                SplitMode::Fpat => {
                    return self.fpat_regex_split(&symbols.fpat.regex_source(mode), mode);
                }
                SplitMode::Fieldwidths => self.fieldwidths_split(),
            }
        })
    }

    /// Fixed-width splitting via `FIELDWIDTHS` (gawk extension).
    ///
    /// Uses the designators cached at assignment time. Counts are in **bytes**
    /// (matching `LANG=C` gawk). A skip that reaches EOF still yields one empty
    /// field for that designator (including a trailing `*`).
    fn fieldwidths_split(&mut self) -> &mut Vec<Span> {
        let specs = self.fieldwidths.clone();
        let (raw, buf) = self.init_fields();
        let len = raw.len();
        let mut pos = 0usize;

        for spec in specs {
            if pos >= len {
                break;
            }

            if spec.skip > 0 {
                pos = pos.saturating_add(spec.skip as usize).min(len);
            }

            match spec.kind {
                FieldWidthKind::Rest => {
                    // Empty when skip already consumed the record (gawk: NF=1, `$1=""`).
                    buf.push(Span::from(pos..len));
                    break;
                }
                FieldWidthKind::Width(width) => {
                    let width = width as usize;
                    if pos >= len {
                        // A leading skip consumed the rest of the record: still
                        // materialize an empty field, then stop.
                        buf.push(Span::from(pos..pos));
                        break;
                    }
                    let end = pos.saturating_add(width).min(len);
                    buf.push(Span::from(pos..end));
                    let got = end - pos;
                    pos = end;
                    if got < width {
                        break;
                    }
                }
            }
        }
        buf
    }

    /// Initializes fields and assigns `$0`. Reuses existing buffer allocation.
    /// Used to be yet another monad, but we don't need to wrap everything in
    /// closures if we already have the `Option` monad internally.
    fn init_fields(&mut self) -> (&mut Vec<u8>, &mut Vec<Span>) {
        self.field_kinds.clear();
        let buf = self.fields.get_or_insert_default();
        buf.clear();
        buf.push(Span::from(0..self.raw.len())); // $0
        (&mut self.raw, buf)
    }

    /// For `FS = " "`, splitting is magic and splits by one or more neighboring
    /// ASCII whitespace values (including newlines and tabs). Naïve byte
    /// searching and iterator magic is also more efficient than regex.
    fn fs_whitespace_split(&mut self) -> &mut Vec<Span> {
        let (raw, buf) = self.init_fields();
        buf.extend(
            memchr3_iter(b' ', b'\t', b'\n', raw)
                .map(to_span)
                .coalesce(|a, b| (a.end == b.start).then_some(b.since(a.start)).ok_or((a, b)))
                .split_by(raw.len())
                // Leading and trailing blanks don't start or end a field
                .filter(|span| !span.is_empty()),
        );
        buf
    }

    /// Splits on a character or a newline (paragraph mode).
    fn fs_char_or_newline_split_utf8(&mut self, c: char) -> &mut Vec<Span> {
        let mut bytes = [0; 4];
        let bytes = c.encode_utf8(&mut bytes).as_bytes();
        let last_i = bytes.len() - 1;
        let last = bytes[last_i];
        let (raw, buf) = self.init_fields();

        buf.extend(
            memchr2_iter(last, b'\n', raw)
                .filter_map(|i| {
                    if raw[i] == b'\n' {
                        return Some(to_span(i));
                    }
                    let span = Span::from(i.saturating_sub(last_i)..i + 1);
                    raw[span.ix()].ends_with(bytes).then_some(span)
                })
                .split_by(raw.len()),
        );
        buf
    }

    /// Splits on a one-byte character or a newline (C paragraph mode).
    // TODO: to be used once we have distinct C & UTF-8 split modes.
    fn _fs_char_or_newline_split_c(&mut self, c: u8) -> &mut Vec<Span> {
        let (raw, buf) = self.init_fields();
        buf.extend(memchr2_iter(c, b'\n', raw).map(to_span).split_by(raw.len()));
        buf
    }

    /// Splits with a naïve byte search. Faster than running a regex engine.
    fn fs_char_split(&mut self, c: char) -> &mut Vec<Span> {
        let mut bytes = [0; 4];
        let bytes = c.encode_utf8(&mut bytes).as_bytes();
        let last_i = bytes.len() - 1;
        let last = bytes[last_i];
        let (raw, buf) = self.init_fields();

        buf.extend(
            memchr_iter(last, raw)
                .map(|i| Span::from(i.saturating_sub(last_i)..i + 1))
                .filter(|&span| raw[span.ix()].ends_with(bytes))
                .split_by(raw.len()),
        );
        buf
    }

    /// Splits the record into fields via the regex engine with `FS` as the
    /// value separator.
    //
    /// # Note:
    /// A null match never separates fields: it is skipped and the search goes
    /// on after it. For `FS = "ab|()"`:
    ///   * `$0 = "abc def"` is split as `$1 = ""`, `$2 = "c def"`.
    ///   * `$0 = "12 34"` is split as `$1 = "12 34"`.
    ///   * `$0 = "xxab12"` is split as `$1 = "xx"`, `$2 = "12"`.
    fn fs_regex_split(&mut self, fs: &[u8], mode: ExecMode) -> Result<&mut Vec<Span>, RegexError> {
        let (raw, buf) = self.init_fields();
        regex::automaton(fs, mode, false)?
            .find_iter(&raw)
            .map(|m| m.map(|m| Span::new(m.start as u32, m.end as u32)))
            .process_results(|matches| {
                let matches = matches.filter(|s| !s.is_empty());
                buf.extend(split_by(matches, raw.len()));
            })?;
        Ok(buf)
    }

    /// In non-POSIX mode, GNU gives each UTF-8 code point its own field.
    /// Invalid UTF-8 parts are encoded as raw bytes.
    fn fs_all_split(&mut self) -> &mut Vec<Span> {
        let (raw, buf) = self.init_fields();
        let mut offset = 0;

        for chunk in raw.utf8_chunks() {
            let (valid, invalid) = (chunk.valid(), chunk.invalid());
            let f_valid = |(i, c): (usize, char)| Span::from(offset + i..offset + i + c.len_utf8());

            buf.extend(valid.char_indices().map(f_valid));
            offset += valid.len();

            buf.extend((offset..offset + invalid.len()).map(to_span));
            offset += invalid.len();
        }
        buf
    }

    /// In POSIX mode, GNU emulates One True AWK when the string value of `FS`
    /// is empty. This is assigning all the record to `$1`.
    fn fs_empty_posix_split(&mut self) -> &mut Vec<Span> {
        let (raw, buf) = self.init_fields();
        buf.reserve_exact(1);
        buf.push(Span::from(0..raw.len()));
        buf
    }

    /// Essentially like the `FS` version, but without calculating the span
    /// intersections via [`SplitByExt::split_by`].
    fn fpat_regex_split(
        &mut self,
        fpat: &[u8],
        mode: ExecMode,
    ) -> Result<&mut Vec<Span>, RegexError> {
        let (raw, buf) = self.init_fields();
        regex::automaton(fpat, mode, false)?
            .find_iter(&raw)
            .map(|m| m.map(|m| Span::new(m.start as u32, m.end as u32)))
            .process_results(|matches| buf.extend(matches))?;
        Ok(buf)
    }

    /// Gets access to the byte span of the `n`th field. Splits if unsplit.
    fn get_raw(
        &mut self,
        n: usize,
        symbols: &mut SymbolTable,
        mode: ExecMode,
    ) -> Result<Option<&[u8]>, RegexError> {
        let span = self.split_fields_raw(symbols, mode)?.get(n).copied();
        Ok(span.and_then(|span| self.raw.get(span.ix())))
    }

    /// Materializes the value of the `n`th field. Splits the fields if unsplit.
    /// A field assigned a string or a number reads back as one; otherwise it is
    /// a numeric string if it looks like a number.
    pub fn get_val<'a>(
        &mut self,
        n: usize,
        symbols: &mut SymbolTable<'a>,
        mode: ExecMode,
    ) -> Result<Value<'a>, RegexError> {
        let kind = if n == 0 {
            self.dollar_zero_kind
        } else {
            self.field_kinds.get(n).copied().unwrap_or_default()
        };
        self.get_raw(n, symbols, mode).map(|val| match (val, kind) {
            (Some(_), FieldKind::Number(num)) => Value::new_num(num),
            (Some(val), FieldKind::Text) => Value::new_string(val.into()),
            (Some(val), FieldKind::Input) => Value::new_input_string(val.into()),
            (None, _) => Value::new_str(b""),
        })
    }

    /// Overwrites the `n`th field with `val`, and reconstructs the record with
    /// `OFS` as the field separator. Also updates the inner field spans; this
    /// is load-bearing since field-splitting isn't necessarily idempotent.
    pub fn write_field(
        &mut self,
        val: Value,
        n: usize,
        symbols: &mut SymbolTable,
        mode: ExecMode,
    ) -> Result<(), RegexError> {
        if n == 0 {
            self.write_record_raw(val);
            Ok(())
        } else {
            self.write_field_raw(&val, n, symbols, mode)
        }
    }

    /// Rewrites the entire record and invalidates the field splits.
    fn write_record_raw(&mut self, val: Value) {
        self.fields = None;
        self.field_kinds.clear();
        self.dollar_zero_kind = FieldKind::of(&val);
        self.raw.clear();
        val.write_string(&mut self.raw);
    }

    /// Writes to a field and reconstructs the record. Check the doc comment of
    /// the public function for more details.
    fn write_field_raw(
        &mut self,
        val: &Value,
        n: usize,
        symbols: &mut SymbolTable,
        mode: ExecMode,
    ) -> Result<(), RegexError> {
        let fields = take(self.split_fields_raw(symbols, mode)?);
        self.reconstruct(n, Some(val), false, symbols, fields);

        Ok(())
    }

    /// Truncates or extends the record when writing to `NF`.
    pub fn resize(
        &mut self,
        n: usize,
        symbols: &mut SymbolTable,
        mode: ExecMode,
    ) -> Result<(), RegexError> {
        let fields = take(self.split_fields_raw(symbols, mode)?);
        self.reconstruct(n, None, true, symbols, fields);

        Ok(())
    }

    /// Rebuilds the record with `OFS` as field separator, truncating or
    /// extending on demand and updating the field spans. Also takes a new
    /// value to be written. Writes the data to [`Self`] at the end.
    fn reconstruct(
        &mut self,
        at: usize,
        new: Option<&Value>,
        truncate: bool,
        symbols: &mut SymbolTable,
        mut fields: Vec<Span>,
    ) {
        // If writing out-of-bounds, we grow the record by one OFS each and
        // materialize empty fields. This is partly why re-splitting isn't
        // idempotent, as a regex engine could eat up the consecutive FSs.
        if at >= fields.len() {
            let raw_len = self.raw.len();
            fields.resize(at + 1, Span::from(raw_len..raw_len));
        } else if truncate {
            fields.truncate(at + 1);
        }
        let kind = new.map_or(FieldKind::Input, FieldKind::of);
        if !self.field_kinds.is_empty() || kind != FieldKind::Input {
            self.field_kinds.resize(fields.len(), FieldKind::Input);
            if new.is_some() {
                self.field_kinds[at] = kind;
            }
        }

        let mut ofs = SmallVec::<[u8; 16]>::new_const();
        symbols.ofs.write_string(&mut ofs);
        let val_size = new.map(Value::string_size_hint).unwrap_or_default();
        let mut buf = Vec::with_capacity(self.raw.len() + val_size + ofs.len());

        for (i, span) in fields.iter_mut().enumerate().skip(1) {
            if i > 1 {
                buf.extend_from_slice(&ofs);
            }

            let start = buf.len();
            match new {
                Some(val) if i == at => val.write_string(&mut buf),
                _ => buf.extend_from_slice(&self.raw()[span.ix()]),
            }
            *span = Span::from(start..buf.len());
        }
        fields[0] = Span::from(0..buf.len());
        // A record rebuilt from its fields is a string, as in gawk and onetrue.
        self.dollar_zero_kind = FieldKind::Text;

        self.raw = buf;
        self.fields = Some(fields);
    }

    /// Grants access to the record's byte slice.
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    pub fn clear(&mut self) {
        self.raw.clear();
        self.fields = None;
        self.field_kinds.clear();
        self.dollar_zero_kind = FieldKind::Input;
    }

    pub fn write_new(&mut self) -> &mut Vec<u8> {
        self.clear();
        &mut self.raw
    }
}

impl SplitMode {
    fn from_fs(fs: &Value, rs: &Value, mode: ExecMode) -> Self {
        match &*fs.to_bytes() {
            b" " => Self::FsWhitespace,
            // `@/./` is any character, not a literal dot.
            _ if fs.is_regex() => Self::FsRegex,
            fs if let Some(c) = exactly_one_char(fs) => Self::single_char(c, rs),
            b"" if let ExecMode::Posix = mode => Self::FsPosixEmpty,
            b"" => Self::FsFieldPerChar,
            _ => Self::FsRegex,
        }
    }

    fn single_char(c: char, rs: &Value) -> Self {
        // BUG(gawk): in paragraph mode, gawk only adds newline as a field
        // separator for a single-byte FS, even if in the current locale it is
        // a single codepoint. Instead, we use the "proper" behavior since this
        // will most likely be fixed in a future version of gawk.
        // Report:
        // <https://lists.gnu.org/archive/html/bug-gawk/2026-12/msg00002.html>
        if c != '\n' && rs.to_bytes().is_empty() {
            Self::FsCharOrNewline(c)
        } else {
            Self::FsSingleChar(c)
        }
    }
}

trait SplitByExt {
    fn split_by(self, len: usize) -> impl Iterator<Item = Span>;
}

impl<T> SplitByExt for T
where
    T: Iterator<Item = Span>,
{
    fn split_by(self, len: usize) -> impl Iterator<Item = Span> {
        split_by(self, len)
    }
}

fn split_by(iter: impl Iterator<Item = Span>, len: usize) -> impl Iterator<Item = Span> {
    once(Span::new(0, 0))
        .chain(iter)
        .chain(once(Span::from(len..len)))
        .tuple_windows()
        .map(|(prev, next)| Span::from(prev.end..next.start))
}

#[inline]
const fn to_span(start: usize) -> Span {
    Span { start: start as u32, end: start as u32 + 1 }
}

#[derive(Clone, Copy, Debug)]
enum FieldWidthKind {
    Width(u32),
    Rest,
}

#[derive(Clone, Copy, Debug)]
struct FieldWidth {
    skip: u32,
    kind: FieldWidthKind,
}

/// Parses a `FIELDWIDTHS` value into skip/width designators.
///
/// Grammar: blank-separated tokens, each `width`, `skip:width`, `*`, or
/// `skip:*`. `*` / `skip:*` may appear only as the final token. Returns `None`
/// for invalid specs (negative/zero widths, misplaced `*`, junk, etc.).
fn parse_fieldwidths(spec: &[u8]) -> Option<Vec<FieldWidth>> {
    let mut specs = Vec::<FieldWidth>::new();
    for token in spec
        .split(|&b| matches!(b, b' ' | b'\t'))
        .filter(|t| !t.is_empty())
    {
        if specs
            .last()
            .is_some_and(|s| matches!(s.kind, FieldWidthKind::Rest))
        {
            return None;
        }
        specs.push(parse_fieldwidths_token(token)?);
    }
    Some(specs)
}

fn parse_fieldwidths_token(token: &[u8]) -> Option<FieldWidth> {
    if token == b"*" {
        return Some(FieldWidth { skip: 0, kind: FieldWidthKind::Rest });
    }

    if let Some(colon) = memchr::memchr(b':', token) {
        let skip = parse_fieldwidths_u32(&token[..colon])?;
        if skip == 0 {
            return None;
        }
        let rest = &token[colon + 1..];
        if rest == b"*" {
            Some(FieldWidth { skip, kind: FieldWidthKind::Rest })
        } else {
            let width = parse_fieldwidths_u32(rest)?;
            (width != 0).then_some(FieldWidth { skip, kind: FieldWidthKind::Width(width) })
        }
    } else {
        let width = parse_fieldwidths_u32(token)?;
        (width != 0).then_some(FieldWidth { skip: 0, kind: FieldWidthKind::Width(width) })
    }
}

/// Parses a whole token as an optional-`+` unsigned integer (no trailing junk).
fn parse_fieldwidths_u32(bytes: &[u8]) -> Option<u32> {
    let mut i = 0;
    if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
    }
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return None;
    }

    let mut n = 0u32;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(u32::from(bytes[i] - b'0'))?;
        i += 1;
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_table_builtin_defaults() {
        let arena = Bump::new();
        let st = SymbolTable::new_in(&arena);

        assert_eq!(st.argc, Value::new_int(0));
        assert_eq!(st.argind, Value::new_int(0));
        assert!(st.argv.is_array());
        assert_eq!(st.binmode, Value::new_int(0));
        assert_eq!(st.convfmt, Value::new_str(b"%.6g"));
        assert_eq!(st.errno, Value::new_str(b""));
        assert_eq!(st.fieldwidths, Value::new_str(b""));
        assert_eq!(st.filename, Value::new_str(b""));
        assert_eq!(st.fnr, Value::new_int(0));
        assert_eq!(st.fpat, Value::new_str(b"[^[:space:]]+"));
        assert_eq!(st.fs, Value::new_str(b" "));
        assert_eq!(st.ignorecase, Value::new_int(0));
        assert_eq!(st.lint, Value::new_int(0));
        assert_eq!(st.nr, Value::new_int(0));
        assert_eq!(st.ofmt, Value::new_str(b"%.6g"));
        assert_eq!(st.ofs, Value::new_str(b" "));
        assert_eq!(st.ors, Value::new_str(b"\n"));
        assert_eq!(st.prec, Value::new_int(53));
        assert_eq!(st.roundmode, Value::new_str(b"N"));
        assert_eq!(st.rs, Value::new_str(b"\n"));
        assert_eq!(st.rt, Value::new_str(b""));
        assert_eq!(st.rstart, Value::new_int(0));
        assert_eq!(st.rlength, Value::new_int(0));
        assert_eq!(st.subsep, Value::new_str(b"\x1c"));
        assert_eq!(st.textdomain, Value::new_str(b"messages"));
    }

    #[test]
    fn set_argc_argv_populates_argc_and_argv() {
        let arena = Bump::new();
        let mut st = SymbolTable::new_in(&arena);
        st.set_argc_argv([b"awk".as_slice(), b"a.txt", b"b.txt"]);

        assert_eq!(st.argc, Value::new_int(3));
        assert!(st.argv.is_array());

        assert_eq!(
            st.argv.get_array_elem(b"0"),
            Some(Value::new_string(b"awk".as_slice().into()))
        );
        assert_eq!(
            st.argv.get_array_elem(b"1"),
            Some(Value::new_string(b"a.txt".as_slice().into()))
        );
        assert_eq!(
            st.argv.get_array_elem(b"2"),
            Some(Value::new_string(b"b.txt".as_slice().into()))
        );
        assert_eq!(st.argv.array_len(), Some(3));
    }

    #[test]
    fn parse_fieldwidths_basic_and_extensions() {
        let specs = parse_fieldwidths(b"2 3 4").unwrap();
        assert_eq!(specs.len(), 3);
        assert!(matches!(
            specs.as_slice(),
            [
                FieldWidth { skip: 0, kind: FieldWidthKind::Width(2) },
                FieldWidth { skip: 0, kind: FieldWidthKind::Width(3) },
                FieldWidth { skip: 0, kind: FieldWidthKind::Width(4) },
            ]
        ));

        let specs = parse_fieldwidths(b"3:2 1:2 *").unwrap();
        assert!(matches!(
            specs.as_slice(),
            [
                FieldWidth { skip: 3, kind: FieldWidthKind::Width(2) },
                FieldWidth { skip: 1, kind: FieldWidthKind::Width(2) },
                FieldWidth { skip: 0, kind: FieldWidthKind::Rest },
            ]
        ));

        let specs = parse_fieldwidths(b"2:*").unwrap();
        assert!(matches!(
            specs.as_slice(),
            [FieldWidth { skip: 2, kind: FieldWidthKind::Rest }]
        ));

        assert!(parse_fieldwidths(b"").unwrap().is_empty());
        assert!(parse_fieldwidths(b"  2  3  ").is_some());
        assert!(parse_fieldwidths(b"+2 +3").is_some());

        assert!(parse_fieldwidths(b"2 -1 2").is_none());
        assert!(parse_fieldwidths(b"2 0 2").is_none());
        assert!(parse_fieldwidths(b"0:2").is_none());
        assert!(parse_fieldwidths(b"2 * 2").is_none());
        assert!(parse_fieldwidths(b"2 x 2").is_none());
        assert!(parse_fieldwidths(b"2.5 2").is_none());
    }

    #[test]
    fn internal_vars_are_at_prefixed_and_distinct() {
        let arena = Bump::new();
        let mut st = SymbolTable::new_in(&arena);

        let a = st.register_internal_var("range0");
        let b = st.register_internal_var("range1");
        assert_ne!(a, b);
        assert!(StaticInterner::resolve_ident(a.literal, |s| s.starts_with('@')));
        assert!(StaticInterner::resolve_ident(b.literal, |s| s == "@range1"));
        assert!(st.user_var_id(a).is_some());
    }
}

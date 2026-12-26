// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

// TODO: More regex helpers/utilities, otherwise merge into another module.

use std::{borrow::Cow, rc::Rc};

use hashbrown::HashMap;
use memchr::memchr;
use minrx::{BuildError, Regex, RegexBuilder};

use crate::{
    ExecMode,
    vm::{
        VmSettings,
        types::{AwkRegex, Value},
    },
};

const DYNAMIC_REGEX_LIMIT: usize = 256;

/// Regexes built from strings at runtime, keyed by the string as written.
#[derive(Default)]
pub struct RegexCache(HashMap<Vec<u8>, Rc<AwkRegex>>);

impl RegexCache {
    /// Regex values are returned as is, since they hold their own automaton.
    pub fn resolve(&mut self, pattern: &Value, mode: ExecMode) -> Rc<AwkRegex> {
        if let Some(regex) = pattern.as_regex() {
            return regex.clone();
        }
        let bytes = pattern.to_bytes();
        if let Some(regex) = self.0.get(bytes.as_ref()) {
            return regex.clone();
        }
        if self.0.len() >= DYNAMIC_REGEX_LIMIT {
            self.0.clear();
        }
        let source = pattern.regex_source(mode);
        let regex = Rc::new(AwkRegex::new(source.as_ref().into()));
        self.0.insert(bytes.into_owned(), regex.clone());
        regex
    }
}

pub fn automaton(
    pattern: &[u8],
    VmSettings { mode, icase }: VmSettings,
) -> Result<Regex, BuildError> {
    let builder = RegexBuilder::new()
        .case_insensitive(icase)
        .escapes_in_brackets(true);
    match mode {
        // On POSIX mode, gawk does not enable brace compat or other extensions.
        // TODO: C-locale-dependant native encoding? Must test.
        ExecMode::Posix => builder.build(pattern),
        _ => builder
            .brace_compat(true)
            .bsd_extensions(true)
            .gnu_extensions(true)
            .build(translate_word_boundary(pattern)),
    }
}

fn translate_word_boundary(pattern: &[u8]) -> Cow<'_, [u8]> {
    let mut out = Cow::Borrowed(pattern);
    let mut start = 0;
    while let Some(i) = memchr(b'\\', &pattern[start..]) {
        let escaped = start + i + 1;
        // BUG(gawk): `[\y]` matches a `b`, as this is done in brackets too.
        if pattern.get(escaped) == Some(&b'y') {
            out.to_mut()[escaped] = b'b';
        }
        start = pattern.len().min(escaped + 1);
    }
    out
}

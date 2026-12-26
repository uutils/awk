use parser::Span;
use rc_vec::RcVec;

use super::{
    Interpreter,
    symbols::Record,
    types::{ArrayMap, Value},
};
use crate::{
    ExecMode,
    builtins::{BuiltinError, require_args},
    exactly_one_char,
};

impl<'a> Interpreter<'a> {
    pub(crate) fn split(&mut self, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
        let max_args = if self.mode == ExecMode::Posix { 3 } else { 4 };
        let args = require_args(args, 2, max_args)?;
        if args[0].is_array() || args.get(2).is_some_and(Value::is_array) {
            return Err(BuiltinError::ArrayAsScalar);
        }
        let (array, seps) = (&args[1], args.get(3));
        if seps.is_some_and(|seps| array.contains_array(seps) || seps.contains_array(array)) {
            return Err(BuiltinError::OverlappingArrays);
        }
        let mut array = array.array_mut().ok_or(BuiltinError::ScalarAsArray)?;
        let seps = seps
            .map(|seps| seps.array_mut().ok_or(BuiltinError::ScalarAsArray))
            .transpose()?;

        let text = &*args[0].to_bytes();
        let mut pieces = Vec::new();
        if !text.is_empty() {
            self.split_text(text, args.get(2), &mut pieces)?;
        }

        let elements = pieces.iter().map(|piece| &text[piece.ix()]);
        fill(&mut array, pieces.len(), (1..).zip(elements));
        if let Some(mut seps) = seps {
            let gaps = (0..=pieces.len()).filter_map(|i| {
                let start = i.checked_sub(1).map_or(0, |prev| pieces[prev].ix().end);
                let end = pieces.get(i).map_or(text.len(), |next| next.ix().start);
                let is_inner = 0 < i && i < pieces.len();
                (is_inner || start < end).then(|| (i, &text[start..end]))
            });
            fill(&mut seps, pieces.len() + 1, gaps);
        }
        Ok(Value::new_num(pieces.len() as f64))
    }

    fn split_text(
        &mut self,
        text: &[u8],
        separator: Option<&Value<'a>>,
        pieces: &mut Vec<Span>,
    ) -> Result<(), BuiltinError> {
        let icase = self.symbols.ignore_case(self.mode);
        let fs = separator.unwrap_or(&self.symbols.fs).clone();
        match &*fs.to_bytes() {
            b"" if separator.is_none() && self.mode == ExecMode::Posix => {
                pieces.push(Span::from(0..text.len()));
            }
            b"" => Record::fs_all_split(text, pieces),
            // BUG(gawk): a variable set to `@/ /` splits like `" "`, unlike a literal `@/ /`.
            b" " if separator.is_none() || !fs.is_regex() => {
                Record::fs_whitespace_split(text, pieces);
            }
            fs_bytes
                if let Some(c) = exactly_one_char(fs_bytes)
                    && (!icase && is_literal(c) || !fs.is_regex() && (c.is_ascii() || !icase)) =>
            {
                Record::fs_char_split(text, pieces, c);
            }
            _ => {
                let fs = self.regex_for(fs.clone());
                if let Some(regex) = fs.regex(self.mode, icase)? {
                    Record::fs_regex_split(text, pieces, regex)?;
                }
            }
        }
        Ok(())
    }
}

fn is_literal(c: char) -> bool {
    c.is_ascii() && !r"\^$.[]|()*+?{}".contains(c)
}

fn fill<'t>(array: &mut ArrayMap, len: usize, items: impl Iterator<Item = (usize, &'t [u8])>) {
    array.clear();
    array.shrink_to(4 * len);
    array.reserve(len);
    for (i, item) in items {
        let key = itoa::Buffer::new().format(i).into();
        array.insert(key, Value::new_input_string(RcVec::from(item)));
    }
}

// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::num::NonZeroU64;

use memchr::memchr2;
use minrx::{MatchError, Regex};
use parser::PlacingFunction;
use smallvec::SmallVec;

use crate::vm::types::VecAdaptor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Escapes {
    Sub,
    Posix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece<'r> {
    Text(&'r [u8]),
    Match,
}

#[derive(Debug)]
pub(crate) struct Replacement<'r>(SmallVec<[Piece<'r>; 4]>);

#[derive(Clone, Copy, Debug)]
pub(crate) enum Which {
    All,
    Nth(NonZeroU64),
}

impl From<PlacingFunction> for Which {
    fn from(fun: PlacingFunction) -> Self {
        match fun {
            PlacingFunction::Sub => Self::Nth(NonZeroU64::MIN),
            PlacingFunction::Gsub => Self::All,
        }
    }
}

impl<'r> Replacement<'r> {
    pub(crate) fn parse(repl: &'r [u8], escapes: Escapes) -> Self {
        let mut pieces = SmallVec::new();
        let mut push = |piece| {
            if piece != Piece::Text(b"") {
                pieces.push(piece);
            }
        };
        let mut text = 0;
        let mut pos = 0;

        while let Some(found) = memchr2(b'\\', b'&', &repl[pos..]) {
            let at = pos + found;
            if repl[at] == b'&' {
                push(Piece::Text(&repl[text..at]));
                push(Piece::Match);
                pos = at + 1;
                text = pos;
                continue;
            }
            match escapes {
                Escapes::Sub => {
                    let run = repl[at..].iter().take_while(|&&b| b == b'\\').count();
                    pos = at + run;
                    if repl.get(pos) == Some(&b'&') {
                        push(Piece::Text(&repl[text..at + run / 2]));
                        text = pos;
                        pos += run % 2;
                    } else if run >= 4 {
                        // gawk halves each group of four, and keeps shorter runs as they are.
                        push(Piece::Text(&repl[text..at + run / 4 * 2 + run % 4]));
                        text = pos;
                    }
                }
                Escapes::Posix => match repl.get(at + 1) {
                    Some(b'\\' | b'&') => {
                        push(Piece::Text(&repl[text..at]));
                        text = at + 1;
                        pos = at + 2;
                    }
                    _ => pos = at + 1,
                },
            }
        }
        push(Piece::Text(&repl[text..]));
        Self(pieces)
    }

    fn write(&self, matched: &[u8], out: &mut impl VecAdaptor<u8>) {
        for piece in &self.0 {
            match piece {
                Piece::Text(text) => out.extend_from_slice(text),
                Piece::Match => out.extend_from_slice(matched),
            }
        }
    }
}

pub(crate) fn substitute(
    regex: &Regex,
    replacement: &Replacement,
    which: Which,
    subject: &[u8],
    out: &mut impl VecAdaptor<u8>,
) -> Result<usize, MatchError> {
    let mut seen = 0;
    let mut replaced = 0;
    let mut copied = 0;
    let mut prev_end = None;

    for found in regex.find_iter(subject) {
        let found = found?;
        let is_empty = found.start == found.end;
        if is_empty && prev_end == Some(found.start) {
            continue;
        }
        prev_end = Some(found.end);
        seen += 1;
        if let Which::Nth(n) = which
            && seen < n.get()
        {
            continue;
        }

        if replaced == 0 {
            out.reserve(subject.len());
        }
        out.extend_from_slice(&subject[copied..found.start]);
        replacement.write(&subject[found.start..found.end], out);
        copied = found.end;
        replaced += 1;
        if matches!(which, Which::Nth(_)) || copied == subject.len() {
            break;
        }
    }
    if replaced > 0 {
        out.extend_from_slice(&subject[copied..]);
    }
    Ok(replaced)
}

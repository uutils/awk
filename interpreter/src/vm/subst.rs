// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use memchr::memchr2;
use minrx::{Match, MatchError, RegexError};
use smallvec::SmallVec;

use crate::vm::types::VecAdaptor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Escapes {
    Sub,
    Posix,
    Gensub,
}

pub(super) type Groups<'s> = [&'s [u8]; 10];

pub(super) fn no_groups(matched: &[u8]) -> Groups<'_> {
    let mut groups = Groups::default();
    groups[0] = matched;
    groups
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece<'r> {
    Text(&'r [u8]),
    Group(u8),
}

#[derive(Debug)]
pub(super) struct Replacement<'r>(SmallVec<[Piece<'r>; 4]>);

#[derive(Clone, Copy, Debug)]
pub(super) enum Which {
    All,
    Nth(u64),
}

impl<'r> Replacement<'r> {
    pub(super) fn parse(repl: &'r [u8], escapes: Escapes) -> Self {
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
                push(Piece::Group(0));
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
                        push(Piece::Text(&repl[text..at + run / 4 * 2 + run % 4]));
                        text = pos;
                    }
                }
                Escapes::Posix | Escapes::Gensub => match (repl.get(at + 1), escapes) {
                    (Some(digit @ b'0'..=b'9'), Escapes::Gensub) => {
                        push(Piece::Text(&repl[text..at]));
                        push(Piece::Group(digit - b'0'));
                        pos = at + 2;
                        text = pos;
                    }
                    (Some(b'\\' | b'&'), _) | (Some(_), Escapes::Gensub) => {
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

    pub(super) fn has_groups(&self) -> bool {
        self.0.iter().any(|p| matches!(p, Piece::Group(1..)))
    }

    fn write(&self, groups: &Groups, out: &mut impl VecAdaptor<u8>) {
        for piece in &self.0 {
            out.extend_from_slice(match *piece {
                Piece::Text(text) => text,
                Piece::Group(n) => groups[usize::from(n)],
            });
        }
    }
}

pub(super) fn substitute<'s>(
    matches: impl Iterator<Item = Result<Match, MatchError>>,
    replacement: &Replacement,
    which: Which,
    subject: &'s [u8],
    groups_of: impl Fn(Match) -> Result<Groups<'s>, RegexError>,
    out: &mut impl VecAdaptor<u8>,
) -> Result<usize, RegexError> {
    let mut seen = 0;
    let mut replaced = 0;
    let mut copied = 0;

    for found in matches {
        let found = found?;
        let is_empty = found.start == found.end;
        if is_empty && replaced > 0 && found.start == copied {
            continue;
        }
        seen += 1;
        if let Which::Nth(n) = which
            && seen < n
        {
            continue;
        }

        if replaced == 0 {
            out.reserve(subject.len());
        }
        out.extend_from_slice(&subject[copied..found.start]);
        replacement.write(&groups_of(found)?, out);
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

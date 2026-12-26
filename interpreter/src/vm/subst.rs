// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::num::NonZeroU64;

use memchr::{memchr2, memmem};
use minrx::{Match, MatchError, RegexError};
use parser::PlacingFunction;
use smallvec::SmallVec;

use crate::vm::{
    VmSettings,
    types::{AwkRegex, VecAdaptor},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Escapes {
    Sub,
    Posix,
    Gensub,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece<'r> {
    Text(&'r [u8]),
    Group(u8),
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
                        // gawk halves each group of four, and keeps shorter runs as they are.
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

    fn has_groups(&self) -> bool {
        self.0.iter().any(|p| matches!(p, Piece::Group(1..)))
    }

    fn write(&self, subject: &[u8], groups: &[Option<Match>], out: &mut impl VecAdaptor<u8>) {
        for piece in &self.0 {
            match *piece {
                Piece::Text(text) => out.extend_from_slice(text),
                Piece::Group(n) => {
                    if let Some(Some(group)) = groups.get(usize::from(n)) {
                        out.extend_from_slice(&subject[group.start..group.end]);
                    }
                }
            }
        }
    }
}

pub(crate) fn substitute(
    pattern: &AwkRegex,
    settings: VmSettings,
    replacement: &Replacement,
    which: Which,
    subject: &[u8],
    out: &mut impl VecAdaptor<u8>,
) -> Result<usize, RegexError> {
    let count = if let Some(text) = pattern.literal(settings.icase) {
        let matches = memmem::find_iter(subject, text).map(|start| {
            let end = start + text.len();
            Ok([Some(Match { start, end })])
        });
        splice(matches, replacement, which, subject, out)?
    } else if replacement.has_groups() {
        let matches = pattern.automaton(settings)?.captures_iter(subject);
        splice(matches, replacement, which, subject, out)?
    } else {
        let matches = pattern.automaton(settings)?.find_iter(subject);
        let matches = matches.map(|m| Ok([Some(m?)]));
        splice(matches, replacement, which, subject, out)?
    };
    Ok(count)
}

fn splice(
    matches: impl Iterator<Item = Result<impl AsRef<[Option<Match>]>, MatchError>>,
    replacement: &Replacement,
    which: Which,
    subject: &[u8],
    out: &mut impl VecAdaptor<u8>,
) -> Result<usize, MatchError> {
    let mut seen = 0;
    let mut replaced = 0;
    let mut copied = 0;

    for groups in matches {
        let groups = groups?;
        let groups = groups.as_ref();
        let Some(Some(found)) = groups.first() else {
            continue;
        };
        let is_empty = found.start == found.end;
        if is_empty && replaced > 0 && found.start == copied {
            continue;
        }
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
        replacement.write(subject, groups, out);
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

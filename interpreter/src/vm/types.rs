// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{
    borrow::Cow,
    cell::{OnceCell, RefCell},
    cmp::Ordering,
    fmt::Display,
    hash::{Hash, Hasher},
    hint::cold_path,
    ops::{Add, BitXor, Deref, Div, Mul, Rem, Sub},
    rc::Rc,
};

use ahash::RandomState;
use derive_more::{Debug, Deref, DerefMut, Display, From};
use hashbrown::HashMap;
use minrx::{Match, Regex, RegexError};
use parser::{BlobId, StaticInterner};
use rc_vec::{RcVec, unique_rc::UniqRc};
use smallvec::SmallVec;

use crate::{
    ExecMode,
    vm::{regex, subst::Groups},
};

#[inline(always)]
const fn likely(b: bool) -> bool {
    if !b {
        cold_path();
    }
    b
}

/// Newtype wrapping the actual type representation. This is so we can ensure
/// we aren't relying on implementation details across the codebase, so
/// changing the type representation details does not have much fallout.
#[derive(Clone, Debug, Display, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct Value<'a>(AwkValue<'a>);

#[derive(Clone, Debug)]
#[allow(dead_code)]
enum AwkValue<'a> {
    Float(AwkNum),
    String(Rc<AwkStr>),
    Str(&'a AwkStr),
    Regex(Rc<AwkRegex>),
    StrNum(Rc<AwkStrNum>),
    Array(Rc<RefCell<ArrayMap<'a>>>),
    Bool(AwkBool),
    Int(AwkInt),
    Untyped,
    Unassigned,
    /// The keys a `for (k in a)` loop visits. Only ever held in a register.
    Keys(Rc<[Value<'a>]>),
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Display, From)]
pub struct AwkNum(f64);

const fn is_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r')
}

/// The numeric value of a string, read the way awk reads it: leading blanks
/// are skipped and the longest prefix that is a decimal number counts, so
/// `" 12 "` is 12, `"3x"` is 3 and `"x"` is 0. Like gawk, `inf` and `nan`
/// are only recognized with a sign and nothing else but blanks around them.
pub(crate) fn str_to_num(s: &[u8]) -> f64 {
    number_prefix(s).map_or(0., |(num, _)| num)
}

/// The value of a numeric string, one that looks like a number with only
/// blanks around it, such as `" 12 "` or `"1e2"` but not `"3x"` or `""`.
pub(crate) fn numeric_string_value(s: &[u8]) -> Option<f64> {
    let (num, end) = number_prefix(s)?;
    s[end..].iter().copied().all(is_blank).then_some(num)
}

/// The number that `s` starts with after its leading blanks, and where it
/// ends in `s`. `None` if there is no number there.
fn number_prefix(s: &[u8]) -> Option<(f64, usize)> {
    let start = s.iter().copied().take_while(|&b| is_blank(b)).count();
    let s = &s[start..];
    let digits = |from: usize| {
        s.get(from..)
            .map_or(0, |t| t.iter().take_while(|b| b.is_ascii_digit()).count())
    };

    let mut end = usize::from(matches!(s.first(), Some(b'+' | b'-')));
    let int = digits(end);
    end += int;
    let mut frac = 0;
    if s.get(end) == Some(&b'.') {
        frac = digits(end + 1);
        end += 1 + frac;
    }
    if int + frac == 0 {
        return signed_special(s).map(|num| (num, start + s.len()));
    }
    if matches!(s.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(s.get(end + 1), Some(b'+' | b'-')));
        let exp = digits(end + 1 + sign);
        if exp > 0 {
            end += 1 + sign + exp;
        }
    }
    let num = str::from_utf8(&s[..end])
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0.);
    Some((num, start + end))
}

/// `+inf`, `-inf`, `+nan` or `-nan`, in any case, followed only by blanks.
fn signed_special(s: &[u8]) -> Option<f64> {
    let (sign, rest) = s.split_first()?;
    let negative = match sign {
        b'+' => false,
        b'-' => true,
        _ => return None,
    };
    let (word, tail) = rest.split_at_checked(3)?;
    if !tail.iter().copied().all(is_blank) {
        return None;
    }
    let value = if word.eq_ignore_ascii_case(b"inf") {
        f64::INFINITY
    } else if word.eq_ignore_ascii_case(b"nan") {
        f64::NAN
    } else {
        return None;
    };
    Some(if negative { -value } else { value })
}

#[repr(transparent)]
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AwkStr([u8]);

/// A numeric string: text from outside the program, such as a `-v` value,
/// that looks like a number. It prints as its text but compares as a number
/// against numbers and other numeric strings.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct AwkStrNum {
    num: AwkNum,
    str: Rc<AwkStr>,
}

#[derive(Debug)]
struct AwkRegex {
    #[debug(skip)]
    automata: [OnceCell<Regex>; 2],
    #[debug(skip)]
    after_byte: [OnceCell<Regex>; 2],
    src: Rc<AwkStr>,
}

#[repr(transparent)]
#[derive(Clone, Debug, Default, Deref, DerefMut)]
pub struct ArrayMap<'a>(HashMap<Vec<u8>, Value<'a>, RandomState>);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deref, Display, PartialEq, Eq, PartialOrd, Ord, Hash, From)]
pub struct AwkInt(i32);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deref, Display, PartialEq, Eq, PartialOrd, Ord, Hash, From)]
struct AwkBool(bool);

impl<'a> Value<'a> {
    #[inline(always)]
    pub fn new_num(f: impl Into<AwkNum>) -> Self {
        Self(AwkValue::Float(f.into()))
    }

    #[inline(always)]
    pub fn new_int(i: impl Into<AwkInt>) -> Self {
        Self(AwkValue::Int(i.into()))
    }

    #[inline(always)]
    pub const fn new_str(slice: &'a [u8]) -> Self {
        Self(AwkValue::Str(AwkStr::new(slice)))
    }

    #[inline(always)]
    pub fn new_string(vec: RcVec<u8>) -> Self {
        Self(AwkValue::String(
            AwkStr::new_rc(RcVec::into_uniq_slice(vec)).into(),
        ))
    }

    /// A string from outside the program, such as a `-v` value: a numeric
    /// string if it looks like a number, and a plain string otherwise.
    pub fn new_input_string(vec: RcVec<u8>) -> Self {
        let Some(num) = numeric_string_value(&vec) else {
            return Self::new_string(vec);
        };
        Self(AwkValue::StrNum(Rc::new(AwkStrNum {
            num: AwkNum(num),
            str: AwkStr::new_rc(RcVec::into_uniq_slice(vec)).into(),
        })))
    }

    pub fn new_regex(vec: RcVec<u8>) -> Self {
        Self(AwkValue::Regex(Rc::new(AwkRegex {
            automata: Default::default(),
            after_byte: Default::default(),
            src: AwkStr::new_rc(RcVec::into_uniq_slice(vec)).into(),
        })))
    }

    pub fn new_regex_ref(blob: BlobId) -> Self {
        Self::new_regex(StaticInterner::resolve(blob, |s| s.into()))
    }

    #[inline(always)]
    pub fn new_array(arr: ArrayMap<'a>) -> Self {
        Self(AwkValue::Array(Rc::new(RefCell::new(arr))))
    }

    #[inline(always)]
    pub const fn new_untyped() -> Self {
        Self(AwkValue::Untyped)
    }

    #[inline(always)]
    pub const fn new_unassigned() -> Self {
        Self(AwkValue::Unassigned)
    }

    #[inline(always)]
    pub fn empty_array() -> Self {
        Self(AwkValue::empty_array())
    }

    #[inline(always)]
    pub fn to_int(&self) -> i32 {
        self.0.to_int()
    }

    #[inline(always)]
    pub fn to_num(&self) -> f64 {
        self.0.to_num()
    }

    #[inline(always)]
    pub fn to_bool(&self) -> bool {
        self.0.to_bool()
    }

    #[inline(always)]
    pub fn as_str(&self) -> Option<&[u8]> {
        self.0.as_str()
    }

    #[inline(always)]
    pub fn scalar_context(&mut self) -> Option<&mut Self> {
        self.0.scalar_context().map(Self::from_ref_mut)
    }

    #[inline(always)]
    pub fn array_context(&mut self) -> Option<&mut Self> {
        self.0.array_context().map(Self::from_ref_mut)
    }

    #[inline(always)]
    pub const fn type_of(&self) -> Self {
        Self(self.0.type_of())
    }

    #[inline(always)]
    pub fn write_string(&self, out: &mut impl VecAdaptor<u8>) {
        self.0.write_string(out);
    }

    /// True for a string value, which `%c` formats as its first character.
    #[inline(always)]
    pub const fn is_textual(&self) -> bool {
        matches!(
            self.0,
            AwkValue::String(_) | AwkValue::Str(_) | AwkValue::Regex(_)
        )
    }

    #[inline(always)]
    pub fn string_size_hint(&self) -> usize {
        self.0.string_size_hint()
    }

    pub fn to_bytes(&self) -> Cow<'_, [u8]> {
        if let Some(s) = self.as_str() {
            s.into()
        } else {
            let mut buf = Vec::with_capacity(self.string_size_hint());
            self.write_string(&mut buf);
            buf.into()
        }
    }

    pub const fn is_regex(&self) -> bool {
        matches!(self, Self(AwkValue::Regex(_)))
    }

    /// If the regex is dynamic, we must do a lexer pass.
    pub fn regex_source(&self, mode: ExecMode) -> Cow<'_, [u8]> {
        let strict = mode == ExecMode::Posix;
        match self.to_bytes() {
            bytes if self.is_regex() => bytes,
            Cow::Borrowed(bytes) => lexer::unescape_regex(bytes, strict),
            Cow::Owned(bytes) => lexer::unescape_regex(&bytes, strict).into_owned().into(),
        }
    }

    pub fn matches_regex(
        &self,
        pattern: &Self,
        mode: ExecMode,
        icase: bool,
    ) -> Result<bool, RegexError> {
        self.0.matches_regex(&pattern.0, mode, icase)
    }

    pub fn regex(&self, mode: ExecMode, icase: bool) -> Result<Option<&Regex>, RegexError> {
        match &self.0 {
            AwkValue::Regex(pattern) => pattern.automaton(mode, icase).map(Some),
            _ => Ok(None),
        }
    }

    pub fn literal_regex(&self, icase: bool) -> Option<&[u8]> {
        let AwkValue::Regex(pattern) = &self.0 else {
            return None;
        };
        let is_literal = |b: &u8| b.is_ascii() && !br"\^$.[]|()*+?{}".contains(b);
        (!icase && !pattern.is_empty() && pattern.iter().all(is_literal)).then_some(pattern)
    }

    pub fn first_groups<'s>(
        &self,
        subject: &'s [u8],
        mode: ExecMode,
        icase: bool,
    ) -> Result<Option<(Match, Groups<'s>)>, RegexError> {
        let Some(regex) = self.regex(mode, icase)? else {
            return Ok(None);
        };
        let captures = regex.captures(subject)?.unwrap_or_default();
        let first = captures.first().copied().flatten();
        Ok(first.map(|found| (found, groups_from(subject, &captures))))
    }

    pub fn later_groups<'s>(
        &self,
        subject: &'s [u8],
        found: Match,
        mode: ExecMode,
        icase: bool,
    ) -> Result<Groups<'s>, RegexError> {
        let AwkValue::Regex(pattern) = &self.0 else {
            return Ok(Groups::default());
        };
        let subject = &subject[found.start - 1..];
        let captures = pattern.after_byte(mode, icase)?.captures(subject)?;
        let captures = captures
            .as_deref()
            .and_then(|c| c.get(1..))
            .unwrap_or_default();
        debug_assert_eq!(
            captures
                .first()
                .copied()
                .flatten()
                .map(|m| (m.start, m.end)),
            Some((1, 1 + found.end - found.start))
        );
        Ok(groups_from(subject, captures))
    }

    pub fn into_text(self) -> Self {
        match self.0 {
            AwkValue::Float(_) | AwkValue::Int(_) | AwkValue::Bool(_) | AwkValue::Regex(_) => {
                Self::new_string(self.to_bytes().as_ref().into())
            }
            _ => self,
        }
    }

    /// Find the first non-empty match of this regex `Value` in `haystack`.
    ///
    /// Compiles and caches the automaton on `AwkRegex` (same path as
    /// `matches_regex`). Returns `Ok(None)` if `self` is not a regex value.
    pub fn find_nonempty_match(
        &self,
        haystack: &[u8],
        mode: ExecMode,
    ) -> Result<Option<std::ops::Range<usize>>, RegexError> {
        let Some(re) = self.regex(mode, false)? else {
            return Ok(None);
        };
        for m in re.find_iter(haystack) {
            let m = m?;
            let range: std::ops::Range<usize> = m.range().into();
            if !range.is_empty() {
                return Ok(Some(range));
            }
        }
        Ok(None)
    }

    pub fn array_len(&self) -> Option<usize> {
        self.0.array_len()
    }

    pub const fn is_array(&self) -> bool {
        matches!(self, Self(AwkValue::Array(_)))
    }

    pub fn array_insert(&mut self, key: Vec<u8>, val: Self) -> Option<()> {
        self.0.array_insert(key, val.0)
    }

    pub fn array_remove(&mut self, key: &[u8]) -> Option<()> {
        self.0.array_remove(key)
    }

    pub fn reset_array(&mut self) -> Option<()> {
        self.0.reset_array()
    }

    pub fn get_array_elem(&mut self, key: &[u8]) -> Option<Self> {
        self.0.get_array_elem(key)
    }

    pub fn has_array_elem(&mut self, key: &[u8]) -> Option<bool> {
        self.0.has_array_elem(key)
    }

    pub fn array_elem_aoa(&mut self, key: Vec<u8>) -> Option<Self> {
        self.0.array_elem_aoa(key)
    }

    pub fn array_keys(&mut self) -> Option<Self> {
        self.0.array_keys()
    }

    /// The `i`th key of a value made by [`Self::array_keys`].
    pub fn key_at(&self, i: usize) -> Option<Self> {
        match &self.0 {
            AwkValue::Keys(keys) => keys.get(i).cloned(),
            _ => None,
        }
    }

    fn from_ref_mut<'r>(mut val: &'r mut AwkValue<'a>) -> &'r mut Self {
        // SAFETY: relies on `Value` having the same layout as `AwkValue`.
        unsafe { &mut **(&raw mut val).cast::<&'r mut Self>() }
    }
}

impl<'a> AwkValue<'a> {
    /// Called when loading a variable's value. Forces subsequent uses to be
    /// typed as an AWK scalar (anything that's not an array, basically).
    #[inline(always)]
    fn scalar_context(&mut self) -> Option<&mut Self> {
        match self {
            Self::Untyped => *self = Self::Unassigned,
            Self::Array(_) => return None,
            _ => {}
        }
        Some(self)
    }

    #[inline(always)]
    fn array_context(&mut self) -> Option<&mut Self> {
        match self {
            Self::Untyped => *self = Self::empty_array(),
            Self::Array(_) => {}
            _ => return None,
        }
        Some(self)
    }

    pub fn empty_array() -> Self {
        Self::Array(Rc::new(RefCell::new(ArrayMap(HashMap::with_hasher(
            RandomState::new(),
        )))))
    }

    fn to_bool(&self) -> bool {
        match self {
            &Self::Float(AwkNum(f)) => f != 0.,
            &Self::Int(AwkInt(n)) => n != 0,
            &Self::Bool(AwkBool(b)) => b,
            Self::String(str) => !str.is_empty(),
            Self::StrNum(s) => s.num.0 != 0.,
            _ => false,
        }
    }

    fn to_num(&self) -> f64 {
        match self {
            &Self::Float(AwkNum(f)) => f,
            &Self::Int(AwkInt(n)) => n as f64,
            &Self::Bool(AwkBool(b)) => b as usize as f64,
            Self::String(s) => str_to_num(s),
            Self::Str(s) => str_to_num(s),
            Self::StrNum(s) => s.num.0,
            _ => 0.,
        }
    }

    fn to_int(&self) -> i32 {
        if let &Self::Int(AwkInt(int)) = self {
            return int;
        }
        self.to_num().trunc() as i32
    }

    fn as_str(&self) -> Option<&[u8]> {
        match self {
            Self::String(s) => Some(s),
            Self::Str(s) => Some(s),
            Self::Regex(r) => Some(&r.src),
            Self::StrNum(s) => Some(&s.str),
            _ => None,
        }
    }

    fn matches_regex(
        &self,
        pattern: &Self,
        mode: ExecMode,
        icase: bool,
    ) -> Result<bool, RegexError> {
        let mut subject = Vec::with_capacity(self.string_size_hint());
        self.write_string(&mut subject);
        let Self::Regex(pattern) = pattern else {
            unreachable!("the caller compiles dynamic patterns")
        };
        Ok(pattern.automaton(mode, icase)?.is_match(&subject)?)
    }

    fn as_array(&mut self) -> Option<Rc<RefCell<ArrayMap<'a>>>> {
        let Self::Array(arr) = self.array_context()? else {
            unreachable!("array_context() leaves an Array variant on success")
        };
        Some(Rc::clone(arr))
    }

    fn array_len(&self) -> Option<usize> {
        if let Self::Array(arr) = self {
            Some(arr.borrow().len())
        } else {
            None
        }
    }

    fn array_insert(&mut self, key: Vec<u8>, val: Self) -> Option<()> {
        self.as_array()?.borrow_mut().insert(key, Value(val));
        Some(())
    }

    fn array_remove(&mut self, key: &[u8]) -> Option<()> {
        self.as_array()?.borrow_mut().remove(key);
        Some(())
    }

    fn reset_array(&mut self) -> Option<()> {
        *self.as_array()?.borrow_mut() = ArrayMap::default();
        Some(())
    }

    /// Read an element. As in POSIX awk, referencing an element that does not
    /// exist creates it, uninitialized.
    fn get_array_elem(&mut self, key: &[u8]) -> Option<Value<'a>> {
        self.as_array().map(|arr| {
            arr.borrow_mut()
                .entry_ref(key)
                .or_insert_with(Value::new_untyped)
                .clone()
        })
    }

    fn has_array_elem(&mut self, key: &[u8]) -> Option<bool> {
        self.as_array().map(|arr| arr.borrow().get(key).is_some())
    }

    // TODO: sort by `PROCINFO["sorted_in"]` once `PROCINFO` exists.
    fn array_keys(&mut self) -> Option<Value<'a>> {
        let arr = self.as_array()?;
        let keys = arr
            .borrow()
            .keys()
            .map(|key| Value::new_string(key.as_slice().into()))
            .collect();
        Some(Value(Self::Keys(keys)))
    }

    fn array_elem_aoa(&mut self, key: Vec<u8>) -> Option<Value<'a>> {
        self.as_array().map(|arr| {
            arr.borrow_mut()
                .entry(key)
                .and_modify(|x| {
                    x.array_context();
                })
                .or_insert_with(|| Value::new_array(ArrayMap::default()))
                .clone()
        })
    }

    fn write_string(&self, out: &mut impl VecAdaptor<u8>) {
        if let Some(s) = self.as_str() {
            out.extend_from_slice(s);
            return;
        }
        match self {
            // TODO: NaN and infinities.
            // An integral value is written as an integer, as by "%d" (POSIX),
            // so 2^64 and 1e16 keep all their digits and -0 is "0".
            Self::Float(f) if f.0.is_finite() && f.0.fract() == 0.0 => {
                let n = if f.0 == 0.0 { 0.0 } else { f.0 };
                out.extend_from_slice(format!("{n:.0}").as_bytes());
            }
            Self::Float(f) => {
                let mut buf = zmij::Buffer::new();
                let s = buf.format(f.0);
                out.extend_from_slice(s.strip_suffix(".0").unwrap_or(s).as_bytes());
            }
            Self::Int(i) => {
                let mut buf = itoa::Buffer::new();
                out.extend_from_slice(buf.format(i.0).as_bytes());
            }
            &Self::Bool(AwkBool(false)) => out.push(b'0'),
            &Self::Bool(AwkBool(true)) => out.push(b'1'),
            Self::Array(_) => panic!("Attempted to use array in scalar context!"),
            _ => {}
        }
    }

    fn string_size_hint(&self) -> usize {
        match self {
            _ if let Some(s) = self.as_str() => s.len(),
            Self::Regex(r) => r.len(),
            Self::Float(_) | Self::Int(_) => 8,
            Self::Bool(_) => 1,
            _ => 0,
        }
    }

    const fn type_of(&self) -> Self {
        let name: &'static [u8] = match self {
            Self::Int(_) | Self::Float(_) | Self::Bool(_) => b"number",
            Self::String(_) | Self::Str(_) => b"string",
            Self::StrNum(_) => b"strnum",
            Self::Regex(_) => b"regexp",
            Self::Array(_) => b"array",
            Self::Untyped | Self::Keys(_) => b"untyped",
            Self::Unassigned => b"unassigned",
        };
        Self::Str(AwkStr::new(name))
    }
}

impl AwkStr {
    const fn new<'a>(slice: &'a [u8]) -> &'a Self {
        // SAFETY: it is repr(transparent). There's no safe way around it :/
        unsafe { &*std::ptr::from_ref(&slice).cast::<&'a Self>() }
    }

    fn new_rc(ptr: UniqRc<[u8]>) -> UniqRc<Self> {
        // SAFETY: it is repr(transparent). There's no safe way around it :/
        unsafe { std::mem::transmute::<UniqRc<[u8]>, UniqRc<Self>>(ptr) }
    }
}

impl<'a> Add for &'_ Value<'a> {
    type Output = Value<'a>;

    fn add(self, rhs: Self) -> Self::Output {
        Value::new_num(AwkNum(self.to_num() + rhs.to_num()))
    }
}

impl<'a> Sub for &'_ Value<'a> {
    type Output = Value<'a>;

    fn sub(self, rhs: Self) -> Self::Output {
        Value::new_num(AwkNum(self.to_num() - rhs.to_num()))
    }
}

impl<'a> Mul for &'_ Value<'a> {
    type Output = Value<'a>;

    fn mul(self, rhs: Self) -> Self::Output {
        Value::new_num(AwkNum(self.to_num() * rhs.to_num()))
    }
}

impl<'a> Div for &'_ Value<'a> {
    type Output = Option<Value<'a>>;

    fn div(self, rhs: Self) -> Self::Output {
        let rhs = rhs.to_num();
        likely(rhs != 0.).then(|| Value::new_num(AwkNum(self.to_num() / rhs)))
    }
}

impl<'a> BitXor for &'_ Value<'a> {
    type Output = Value<'a>;

    fn bitxor(self, rhs: Self) -> Self::Output {
        Value::new_num(AwkNum(self.to_num().powf(rhs.to_num())))
    }
}

impl<'a> Rem for &'_ Value<'a> {
    type Output = Option<Value<'a>>;

    fn rem(self, rhs: Self) -> Self::Output {
        let rhs = rhs.to_num();
        likely(rhs != 0.).then(|| Value::new_num(AwkNum(self.to_num() % rhs)))
    }
}

impl AwkValue<'_> {
    /// Whether comparing with `other` is numeric because of a numeric string:
    /// one compares as a number against a number, another numeric string or
    /// an uninitialized value, and as a string against a string.
    fn is_numeric_against_strnum(&self, other: &Self) -> bool {
        let numeric = |v: &Self| {
            matches!(
                v,
                Self::Float(_)
                    | Self::Int(_)
                    | Self::Bool(_)
                    | Self::StrNum(_)
                    | Self::Untyped
                    | Self::Unassigned
            )
        };
        matches!((self, other), (Self::StrNum(_), _) | (_, Self::StrNum(_)))
            && numeric(self)
            && numeric(other)
    }
}

impl PartialEq for AwkValue<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            // Numeric comparisons
            (&Self::Float(AwkNum(lhs)), &Self::Float(AwkNum(rhs))) => lhs == rhs,
            (&Self::Int(AwkInt(lhs)), &Self::Int(AwkInt(rhs))) => lhs == rhs,
            (&Self::Int(AwkInt(lhs)), &Self::Float(AwkNum(rhs)))
            | (&Self::Float(AwkNum(rhs)), &Self::Int(AwkInt(lhs))) => rhs == lhs as f64,
            (&Self::Bool(AwkBool(lhs)), &Self::Bool(AwkBool(rhs))) => lhs == rhs,
            (&Self::Float(AwkNum(f)), &Self::Bool(AwkBool(b)))
            | (&Self::Bool(AwkBool(b)), &Self::Float(AwkNum(f))) => b && f == 1.,
            (&Self::Int(AwkInt(f)), &Self::Bool(AwkBool(b)))
            | (&Self::Bool(AwkBool(b)), &Self::Int(AwkInt(f))) => b && f == 1,
            // An uninitialized value compares as 0 against a number
            (Self::Untyped | Self::Unassigned, Self::Float(_) | Self::Int(_) | Self::Bool(_))
            | (Self::Float(_) | Self::Int(_) | Self::Bool(_), Self::Untyped | Self::Unassigned) => {
                self.to_num() == other.to_num()
            }
            _ if self.is_numeric_against_strnum(other) => self.to_num() == other.to_num(),
            // String-based comparisons
            _ if let (Some(lhs), Some(rhs)) = (self.as_str(), other.as_str()) => lhs == rhs,
            (&Self::Float(AwkNum(f)), _) if let Some(s) = other.as_str() => {
                f.to_string().as_bytes() == s
            }
            (_, &Self::Float(AwkNum(f))) if let Some(s) = self.as_str() => {
                f.to_string().as_bytes() == s
            }
            (&Self::Int(AwkInt(i)), _) if let Some(s) = other.as_str() => {
                i.to_string().as_bytes() == s
            }
            (_, &Self::Int(AwkInt(i))) if let Some(s) = self.as_str() => {
                i.to_string().as_bytes() == s
            }
            (&Self::Bool(AwkBool(b)), _) if let Some(s) = other.as_str() => {
                (if b { b"1" } else { b"0" }) == s
            }
            (_, &Self::Bool(AwkBool(b))) if let Some(s) = self.as_str() => {
                (if b { b"1" } else { b"0" }) == s
            }
            // True on empty string value.
            (Self::Untyped | Self::Unassigned, _) if let Some(s) = other.as_str() => s.is_empty(),
            (_, Self::Untyped | Self::Unassigned) if let Some(s) = self.as_str() => s.is_empty(),
            (Self::Untyped | Self::Unassigned, Self::Untyped | Self::Unassigned) => true,
            (Self::Untyped | Self::Unassigned, _) | (_, Self::Untyped | Self::Unassigned) => false,
            (Self::Array(_), _) | (_, Self::Array(_)) => {
                panic!("Attempted to use array in scalar context!")
            }
            _ => unreachable!(),
        }
    }
}

impl PartialOrd for AwkValue<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            // Numeric comparisons
            (&Self::Float(AwkNum(lhs)), Self::Float(AwkNum(rhs))) => lhs.partial_cmp(rhs),
            (&Self::Int(AwkInt(lhs)), Self::Int(AwkInt(rhs))) => lhs.partial_cmp(rhs),
            (&Self::Int(AwkInt(lhs)), Self::Float(AwkNum(rhs))) => (lhs as f64).partial_cmp(rhs),
            (Self::Float(AwkNum(lhs)), &Self::Int(AwkInt(rhs))) => lhs.partial_cmp(&(rhs as f64)),
            (&Self::Bool(AwkBool(lhs)), Self::Bool(AwkBool(rhs))) => lhs.partial_cmp(rhs),
            (&Self::Float(AwkNum(f)), &Self::Bool(AwkBool(b))) => {
                f.partial_cmp(&(b as usize as f64))
            }
            (&Self::Bool(AwkBool(b)), Self::Float(AwkNum(f))) => (b as usize as f64).partial_cmp(f),
            (&Self::Int(AwkInt(n)), &Self::Bool(AwkBool(b))) => n.partial_cmp(&(b as i32)),
            (&Self::Bool(AwkBool(b)), Self::Int(AwkInt(f))) => (b as i32).partial_cmp(f),
            (Self::Untyped | Self::Unassigned, Self::Float(_) | Self::Int(_) | Self::Bool(_))
            | (Self::Float(_) | Self::Int(_) | Self::Bool(_), Self::Untyped | Self::Unassigned) => {
                self.to_num().partial_cmp(&other.to_num())
            }
            _ if self.is_numeric_against_strnum(other) => {
                self.to_num().partial_cmp(&other.to_num())
            }
            // String-based comparisons
            (_, _) if let (Some(lhs), Some(rhs)) = (self.as_str(), other.as_str()) => {
                lhs.as_ref().partial_cmp(rhs)
            }
            (&Self::Float(AwkNum(f)), _) if let Some(s) = other.as_str() => {
                f.to_string().as_bytes().partial_cmp(s)
            }
            (_, &Self::Float(AwkNum(f))) if let Some(s) = self.as_str() => {
                s.partial_cmp(f.to_string().as_bytes())
            }
            (&Self::Int(AwkInt(i)), _) if let Some(s) = other.as_str() => {
                i.to_string().as_bytes().partial_cmp(s)
            }
            (_, &Self::Int(AwkInt(i))) if let Some(s) = self.as_str() => {
                s.partial_cmp(i.to_string().as_bytes())
            }
            (&Self::Bool(AwkBool(b)), _) if let Some(s) = other.as_str() => {
                (if b { b"1" } else { b"0" }).as_ref().partial_cmp(s)
            }
            (_, &Self::Bool(AwkBool(b))) if let Some(s) = self.as_str() => {
                s.as_ref().partial_cmp(if b { b"1" } else { b"0" })
            }
            (Self::Untyped | Self::Unassigned, _) if let Some(s) = other.as_str() => {
                b"".as_ref().partial_cmp(s)
            }
            (_, Self::Untyped | Self::Unassigned) if let Some(s) = self.as_str() => {
                s.as_ref().partial_cmp(b"")
            }
            (Self::Array(_), _) | (_, Self::Array(_)) => {
                panic!("Attempted to use array in scalar context!")
            }
            (Self::Untyped | Self::Unassigned, Self::Untyped | Self::Unassigned) => {
                b"".partial_cmp(b"")
            }
            // Copying comparisons
            (lhs, rhs) => {
                let mut str_buf: Vec<u8> = Vec::new();
                str_buf.reserve_exact(lhs.string_size_hint() + rhs.string_size_hint());
                lhs.write_string(&mut str_buf);
                let midpoint = str_buf.len();
                rhs.write_string(&mut str_buf);
                str_buf[0..midpoint].partial_cmp(&str_buf[midpoint..])
            }
        }
    }
}

impl Eq for AwkNum {}
#[allow(clippy::derive_ord_xor_partial_ord)]
impl Ord for AwkNum {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.partial_cmp(&other.0).unwrap_or(Ordering::Less)
    }
}

impl Hash for AwkNum {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.0.to_bits());
    }
}

impl Display for AwkValue<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            AwkValue::Int(n) => <_ as Display>::fmt(n, f),
            AwkValue::Float(n) => <_ as Display>::fmt(n, f),
            AwkValue::String(s) => write!(f, "{}", String::from_utf8_lossy(s)),
            AwkValue::Str(s) => write!(f, "{}", String::from_utf8_lossy(s)),
            AwkValue::StrNum(s) => write!(f, "{}", String::from_utf8_lossy(&s.str)),
            AwkValue::Regex(s) => write!(f, "/{}/", String::from_utf8_lossy(s)),
            &AwkValue::Bool(AwkBool(b)) => write!(f, "{}", b as usize),
            AwkValue::Array(_) | AwkValue::Untyped | AwkValue::Unassigned | AwkValue::Keys(_) => {
                Ok(())
            }
        }
    }
}

impl Deref for AwkStr {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn groups_from<'s>(subject: &'s [u8], captures: &[Option<Match>]) -> Groups<'s> {
    let mut groups = Groups::default();
    for (group, capture) in groups.iter_mut().zip(captures) {
        if let Some(m) = capture {
            *group = &subject[m.start..m.end];
        }
    }
    groups
}

impl AwkRegex {
    fn automaton(&self, mode: ExecMode, icase: bool) -> Result<&Regex, RegexError> {
        let slot = &self.automata[usize::from(icase)];
        if let Some(re) = slot.get() {
            return Ok(re);
        }
        let re = regex::automaton(self, mode, icase)?;
        Ok(slot.get_or_init(|| re))
    }

    fn after_byte(&self, mode: ExecMode, icase: bool) -> Result<&Regex, RegexError> {
        let slot = &self.after_byte[usize::from(icase)];
        if let Some(re) = slot.get() {
            return Ok(re);
        }
        let re = regex::automaton(&[b"^.(", &**self, b")"].concat(), mode, icase)?;
        Ok(slot.get_or_init(|| re))
    }
}

impl Deref for AwkRegex {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.src
    }
}

impl From<f64> for Value<'_> {
    fn from(value: f64) -> Self {
        Value::new_num(value)
    }
}

impl From<bool> for Value<'_> {
    fn from(value: bool) -> Self {
        Value::new_num(value as usize as f64)
    }
}

impl From<i32> for Value<'_> {
    fn from(value: i32) -> Self {
        Value::new_int(value)
    }
}

impl From<RcVec<u8>> for Value<'_> {
    fn from(value: RcVec<u8>) -> Self {
        Value::new_string(value)
    }
}

pub trait VecAdaptor<T> {
    fn push(&mut self, e: T);
    fn extend_from_slice(&mut self, slice: &[T]);
    fn reserve(&mut self, additional: usize);
}

impl VecAdaptor<u8> for Vec<u8> {
    #[inline(always)]
    fn push(&mut self, e: u8) {
        self.push(e);
    }

    #[inline(always)]
    fn extend_from_slice(&mut self, slice: &[u8]) {
        self.extend_from_slice(slice);
    }

    #[inline(always)]
    fn reserve(&mut self, additional: usize) {
        self.reserve(additional);
    }
}

impl VecAdaptor<u8> for RcVec<u8> {
    #[inline(always)]
    fn push(&mut self, e: u8) {
        self.push(e);
    }
    #[inline(always)]
    fn extend_from_slice(&mut self, slice: &[u8]) {
        self.extend_from_slice(slice);
    }

    #[inline(always)]
    fn reserve(&mut self, additional: usize) {
        self.reserve(additional);
    }
}

impl<const N: usize> VecAdaptor<u8> for SmallVec<[u8; N]> {
    #[inline(always)]
    fn push(&mut self, e: u8) {
        self.push(e);
    }

    #[inline(always)]
    fn extend_from_slice(&mut self, slice: &[u8]) {
        self.extend_from_slice(slice);
    }

    #[inline(always)]
    fn reserve(&mut self, additional: usize) {
        self.reserve(additional);
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn str_value_reads_the_leading_number() {
        assert_eq!(Value::new_str(b" 3x").to_num(), 3.);
    }

    #[test]
    fn literal_regexes_match_only_their_text() {
        let every_byte: Vec<u8> = (0..=u8::MAX).collect();
        let mut literals = 0;
        for byte in 0..=u8::MAX {
            for pattern in [vec![byte], vec![b'x', byte, b'1']] {
                let haystack = [&every_byte[..], &pattern[..]].concat();
                let regex = Value::new_regex(pattern.as_slice().into());
                let Some(text) = regex.literal_regex(false) else {
                    continue;
                };
                literals += 1;
                assert_eq!(text, pattern);
                for mode in [ExecMode::Gnu, ExecMode::Posix] {
                    let found: Vec<_> = regex
                        .regex(mode, false)
                        .unwrap()
                        .unwrap()
                        .find_iter(&haystack)
                        .map(|m| m.unwrap().start)
                        .collect();
                    let expected: Vec<_> = memchr::memmem::find_iter(&haystack, text).collect();
                    assert_eq!(found, expected, "{pattern:?}");
                }
            }
        }
        assert_eq!(literals, 2 * (128 - r"\^$.[]|()*+?{}".len()));
        assert!(
            Value::new_regex(b"a".as_slice().into())
                .literal_regex(true)
                .is_none()
        );
        assert!(
            Value::new_regex(b"".as_slice().into())
                .literal_regex(false)
                .is_none()
        );
    }
}

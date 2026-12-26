// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{fmt::Debug, num::NonZeroUsize, ops::RangeInclusive, vec::Vec as StdVec};

use ahash::RandomState;
use bumpalo::{Bump, boxed::Box, collections::Vec};
use derive_more::Display;
use either::Either;
use hashbrown::HashMap;
use lexer::{BlobId, IdentId, Span, Token};

use crate::{AriadneSpan, DiagnosticStore, Parser, ParsingError, Result, lex::TokenExt};

/// The AST for an AWK program. It is divided in the different kinds of rules
/// and the user functions. Also includes metadata and diagnostics. This AST is
/// incrementally parsed for each file and merged together; AST nodes metadata
/// allow telling them apart.
#[derive(Debug)]
pub struct Ast<'a> {
    pub loads: Vec<'a, BlobId>,
    pub begin: Vec<'a, Body<'a>>,
    pub end: Vec<'a, Body<'a>>,
    pub begin_file: Vec<'a, Body<'a>>,
    pub end_file: Vec<'a, Body<'a>>,
    pub rules: Vec<'a, Rule<'a>>,
    pub functions: FunctionTable<'a>,
    pub ns_metadata: MetadataStore<IdentId, usize>,
    pub loc_metadata: MetadataStore<AriadneSpan>,
    pub diagnostics: DiagnosticStore,
}

pub type FunctionTable<'a> = HashMap<Identifier, Function<'a>, RandomState, &'a Bump>;

/// An user rule. These are top-level items of the basic form `expr? { body }`
/// or ranges `expr, expr { body }`.
#[derive(Debug)]
pub struct Rule<'a> {
    pub pattern: Option<RulePattern<'a>>,
    pub actions: Option<Body<'a>>,
}

/// An indivisible part of the syntax. Includes primitives and variables.
#[derive(Clone)]
pub enum Atom {
    Variable(Variable),
    String(BlobId),
    Integer(i32),
    Number(f64),
    BigInt(),
    BigFloat(),
    Regex(BlobId),
    TypedRegex(BlobId),
}

/// The "trigger" of a rule (simple exprs or ranges).
pub enum RulePattern<'a> {
    Expression(Expr<'a>),
    Range(Expr<'a>, Expr<'a>),
}

/// These are the patterns of special rules, which have special semantics.
/// Includes BEGIN, END, BEGINFILE and ENDFILE.
#[derive(Debug, Clone)]
pub enum SpecialPattern {
    Begin,
    End,
    BeginFile,
    EndFile,
}

/// An AWK identifier has two parts, its namespace and literal parts. The
/// namespace is usually implicit, while the literal is always explicit. These
/// are separated with a path spec `::` in the grammar.
#[derive(PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
pub struct Identifier {
    pub namespace: IdentId,
    pub literal: IdentId,
}

/// User variables + all native ones. Only useful because some have special
/// semantics and the VM benefits greatly from filtering them.
#[repr(u32)]
#[derive(Clone, Copy, Display)]
#[display(rename_all = "UPPERCASE")]
pub enum Variable {
    User(Identifier) = 0,
    Nr,
    Nf,
    Fs,
    Fpat,
    Fieldwidths,
    Rs,
    Rt,
    Ofs,
    Ors,
    Filename,
    Argc,
    Argv,
    Subsep,
    Fnr,
    Argind,
    Ofmt,
    Rstart,
    Rlength,
    Ignorecase,
    Environ,
    Symtab,
    Functab,
    Procinfo,
}

pub enum Expr<'a> {
    Leaf(Atom, MetaId),
    Node(Box<'a, ExprNode<'a>>, MetaId),
}

pub struct Body<'a>(pub Vec<'a, Statement<'a>>);
pub type Pattern<'a> = Either<RulePattern<'a>, SpecialPattern>;

#[derive(Debug)]
pub enum ExprNode<'a> {
    Parenthesized(Expr<'a>),
    FunctionCall(Identifier, Vec<'a, Expr<'a>>),
    SpawnUserFunction(Identifier, Vec<'a, Expr<'a>>),
    IndirectCall(Variable, Vec<'a, Expr<'a>>),
    BuiltinCall(BuiltinFunction, Vec<'a, Expr<'a>>),
    PlacingCall(PlacingFunction, Vec<'a, Expr<'a>>, Place<'a>),
    JoinTask(Expr<'a>),
    Yield,
    UnaryOperation(UnaryOperator, Expr<'a>),
    BinaryOperation(BinaryOperator, Expr<'a>, Expr<'a>),
    UnaryPlaceOperation(UnaryPlaceOperator, Place<'a>),
    BinaryPlaceOperation(BinaryPlaceOperator, Place<'a>, Expr<'a>),
    ArrayIndex(ArrayPlace<'a>),
    InArray(ArrayPlace<'a>, Vec<'a, Expr<'a>>),
    Ternary(Expr<'a>, Expr<'a>, Expr<'a>),
    Getline(Getline<'a>),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum UnaryOperator {
    Record,
    Negation,
    ToInt,
    Negative,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum BinaryOperator {
    Concat,
    Eq,
    NEq,
    Gt,
    Lt,
    LtE,
    GtE,
    And,
    Or,
    Matches,
    MatchesNot,
    Add,
    Subtract,
    Multiply,
    Divide,
    Raise,
    Modulo,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum UnaryPlaceOperator {
    IncrementL,
    DecrementL,
    IncrementR,
    DecrementR,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum BinaryPlaceOperator {
    Assignment,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    PowAssign,
    ModAssign,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ArrayOperator {
    Index,
    In,
}

/// Essentially lvalues. To the interpreter, these do not produce a value, but
/// get theirs modified. A place is a subset of all expressions.
pub enum Place<'a> {
    Record(Expr<'a>),
    Variable(Variable),
    Array(ArrayPlace<'a>),
}

pub struct ArrayPlace<'a>(pub Variable, pub Vec<'a, Vec<'a, Expr<'a>>>);

/// The different kind of redirection I/O that are supported.
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Redirection {
    WriteFile,
    AppendFile,
    PipeIn,
    CoprocessIn,
}

#[derive(Debug, Clone, Copy)]
pub enum WriteKind {
    Pipe,
    /// GNU Extension, `|&`.
    Coprocess,
}

#[derive(Debug)]
pub enum Getline<'a> {
    // getline (var)?
    FromInput(Option<GetlineTarget<'a>>),
    // getline (var)? < (file)
    FromFile(Option<GetlineTarget<'a>>, Expr<'a>),
    // (expr) | getline (var)?
    PipeOut(Option<GetlineTarget<'a>>, Expr<'a>),
    // (expr) |& getline (var)?
    CoprocessOut(Option<GetlineTarget<'a>>, Expr<'a>),
}

/// The place that `getline` stores a record in.
pub struct GetlineTarget<'a> {
    pub place: Place<'a>,
    /// A `++` or `--` after a field, as in `getline $1++`.
    pub step: Option<UnaryPlaceOperator>,
}

pub enum Statement<'a> {
    Simple(SimpleStatement<'a>),
    If {
        condition: Expr<'a>,
        then_body: Body<'a>,
        else_body: Option<Body<'a>>,
        metadata: MetaId,
    },
    While {
        condition: Expr<'a>,
        then_body: Body<'a>,
        metadata: MetaId,
    },
    DoWhile {
        then_body: Body<'a>,
        condition: Expr<'a>,
        metadata: MetaId,
    },
    For {
        init: Option<SimpleStatement<'a>>,
        condition: Option<Expr<'a>>,
        update: Option<SimpleStatement<'a>>,
        body: Body<'a>,
        metadata: MetaId,
    },
    ForEach {
        variable: Variable,
        array: ArrayPlace<'a>,
        body: Body<'a>,
        metadata: MetaId,
    },
    Switch {
        scrutinee: Expr<'a>,
        branches: Vec<'a, (Atom, Body<'a>)>,
        default: Option<(Body<'a>, usize)>,
        metadata: MetaId,
    },
    Break(MetaId),
    Continue(MetaId),
    Return(Option<Expr<'a>>, MetaId),
    Next(MetaId),
    NextFile(MetaId),
    Exit(Option<Expr<'a>>, MetaId),
}

/// A strict subset of statements that can be executed in for loops initial and
/// update clauses.
pub enum SimpleStatement<'a> {
    Expression(Expr<'a>, MetaId),
    Command {
        name: Command,
        args: Vec<'a, Expr<'a>>,
        redirection: Option<(Redirection, Expr<'a>)>,
        metadata: MetaId,
    },
    Delete(Variable, MetaId),
    DeleteElement(ArrayPlace<'a>, MetaId),
}

/// Our [`Function`] structs are anonymous because the name resides in the
/// [`FunctionTable`]'s key'.
#[derive(Debug)]
pub struct Function<'a> {
    pub args: Vec<'a, Identifier>,
    pub body: Body<'a>,
}

/// An exhaustive list of built-in functions, as they have special grammar and
/// semantics (of course they do).
#[repr(u8)]
#[derive(Debug, Clone, Copy, Display)]
#[display(rename_all = "lowercase")]
pub enum BuiltinFunction {
    Length,
    Substr,
    Split,
    Sub,
    Gsub,
    Match,
    Index,
    Sprintf,
    Toupper,
    Tolower,
    Gensub,
    Patsplit,
    Strtonum,
    Close,
    Fflush,
    System,
    Int,
    Sqrt,
    Exp,
    Log,
    Sin,
    Cos,
    Atan2,
    Rand,
    Srand,
    Systime,
    Mktime,
    Strftime,
    Typeof,
    Isarray,
    Asort,
    Asorti,
    And,
    Or,
    Xor,
    Compl,
    Lshift,
    Rshift,
}

impl BuiltinFunction {
    pub const fn takes_arrays(self) -> bool {
        matches!(
            self,
            Self::Length
                | Self::Typeof
                | Self::Isarray
                | Self::Split
                | Self::Patsplit
                | Self::Match
                | Self::Asort
                | Self::Asorti
        )
    }
}

/// A subset of [`BuiltinFunction`] whose last argument is passed by-reference
/// and may be written back to. This means the VM must defer operand fetch for
/// this last argument and execute different code, so they are specialized.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display)]
#[display(rename_all = "lowercase")]
pub enum PlacingFunction {
    Sub = BuiltinFunction::Sub as u8,
    Gsub = BuiltinFunction::Gsub as u8,
}

/// Magic `print`/`printf` statements.
#[repr(u8)]
#[derive(Debug, Clone, Copy, Display)]
#[display(rename_all = "lowercase")]
pub enum Command {
    Print,
    Printf,
}

impl<'a> Expr<'a> {
    pub fn leaf(from: impl Into<Atom>, parser: &mut Parser<'a>, span: Span) -> Self {
        let span = AriadneSpan(parser.file.clone(), span);
        let metadata = parser.ast.loc_metadata.store(span);
        Self::Leaf(from.into(), metadata)
    }

    pub fn node(op: impl Into<ExprNode<'a>>, parser: &mut Parser<'a>, span: Span) -> Self {
        let span = AriadneSpan(parser.file.clone(), span);
        let metadata = parser.ast.loc_metadata.store(span);
        Self::Node(Box::new_in(op.into(), parser.arena), metadata)
    }
}

impl UnaryOperator {
    pub const fn expr(self, a: Expr) -> ExprNode {
        ExprNode::UnaryOperation(self, a)
    }
}

impl BinaryOperator {
    pub const fn expr<'a>(self, a: Expr<'a>, b: Expr<'a>) -> ExprNode<'a> {
        ExprNode::BinaryOperation(self, a, b)
    }
}

impl UnaryPlaceOperator {
    pub const fn expr(self, a: Place) -> ExprNode {
        ExprNode::UnaryPlaceOperation(self, a)
    }
}

impl BinaryPlaceOperator {
    pub const fn expr<'a>(self, a: Place<'a>, b: Expr<'a>) -> ExprNode<'a> {
        ExprNode::BinaryPlaceOperation(self, a, b)
    }
}

impl<'a> From<Getline<'a>> for ExprNode<'a> {
    fn from(value: Getline<'a>) -> Self {
        Self::Getline(value)
    }
}

impl Expr<'_> {
    pub fn take(&mut self) -> Self {
        std::mem::replace(self, Self::Leaf(Atom::Number(0.), MetaId::default()))
    }
}

impl Variable {
    /// The built-in variable a token names, as in `NR` or `FS`.
    pub const fn built_in(token: &Token) -> Option<Self> {
        Some(match token {
            Token::NrVariable => Self::Nr,
            Token::NfVariable => Self::Nf,
            Token::FsVariable => Self::Fs,
            Token::FpatVariable => Self::Fpat,
            Token::FieldwidthsVariable => Self::Fieldwidths,
            Token::RsVariable => Self::Rs,
            Token::RtVariable => Self::Rt,
            Token::OfsVariable => Self::Ofs,
            Token::OrsVariable => Self::Ors,
            Token::FilenameVariable => Self::Filename,
            Token::ArgcVariable => Self::Argc,
            Token::ArgvVariable => Self::Argv,
            Token::SubsepVariable => Self::Subsep,
            Token::FnrVariable => Self::Fnr,
            Token::OfmtVariable => Self::Ofmt,
            Token::RstartVariable => Self::Rstart,
            Token::RlengthVariable => Self::Rlength,
            Token::IgnorecaseVariable => Self::Ignorecase,
            Token::EnvironVariable => Self::Environ,
            Token::ProcinfoVariable => Self::Procinfo,
            Token::SymtabVariable => Self::Symtab,
            Token::FunctabVariable => Self::Functab,
            _ => return None,
        })
    }
}

impl From<Identifier> for Variable {
    fn from(value: Identifier) -> Self {
        Self::User(value)
    }
}

impl From<Variable> for Atom {
    fn from(value: Variable) -> Self {
        Self::Variable(value)
    }
}

impl From<Variable> for Place<'_> {
    fn from(value: Variable) -> Self {
        Self::Variable(value)
    }
}

impl From<f64> for Atom {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl UnaryOperator {
    pub fn parse(value: &Token, span: Span) -> Result<Self> {
        match value {
            Token::Record => Ok(Self::Record),
            Token::Negation => Ok(Self::Negation),
            Token::Plus => Ok(Self::ToInt),
            Token::Minus => Ok(Self::Negative),
            _ => Err(ParsingError::UnexpectedToken(
                span,
                "expected an unary operator.".into(),
            )),
        }
    }
}

impl BinaryOperator {
    pub fn parse(value: &Token, span: Span) -> Result<Self> {
        match value {
            Token::EqualTo => Ok(Self::Eq),
            Token::NotEqualTo => Ok(Self::NEq),
            Token::GreaterThan => Ok(Self::Gt),
            Token::LesserThan => Ok(Self::Lt),
            Token::GreaterOrEqualThan => Ok(Self::GtE),
            Token::LesserOrEqualThan => Ok(Self::LtE),
            Token::Matching => Ok(Self::Matches),
            Token::NotMatching => Ok(Self::MatchesNot),
            Token::Plus => Ok(Self::Add),
            Token::Minus => Ok(Self::Subtract),
            Token::Star => Ok(Self::Multiply),
            Token::Slash => Ok(Self::Divide),
            Token::Circumflex => Ok(Self::Raise),
            Token::BooleanAnd => Ok(Self::And),
            Token::BooleanOr => Ok(Self::Or),
            Token::Percent => Ok(Self::Modulo),
            t if t.is_expr_start() => Ok(Self::Concat),
            _ => Err(ParsingError::UnexpectedToken(
                span,
                "expected a binary operator.".into(),
            )),
        }
    }
}

impl UnaryPlaceOperator {
    pub const fn parse_prefix(value: &Token, span: Span) -> Result<Self> {
        match value {
            Token::Increment => Ok(Self::IncrementL),
            Token::Decrement => Ok(Self::DecrementL),
            _ => Err(ParsingError::OperatorExpectsVariable(span)),
        }
    }

    pub const fn parse_suffix(value: &Token, span: Span) -> Result<Self> {
        match value {
            Token::Increment => Ok(Self::IncrementR),
            Token::Decrement => Ok(Self::DecrementR),
            _ => Err(ParsingError::OperatorExpectsVariable(span)),
        }
    }
}

impl BinaryPlaceOperator {
    pub fn parse(value: &Token, span: Span) -> Result<Self> {
        match value {
            Token::Assignment => Ok(Self::Assignment),
            Token::PlusAssign => Ok(Self::AddAssign),
            Token::MinusAssign => Ok(Self::SubAssign),
            Token::StarAssign => Ok(Self::MulAssign),
            Token::SlashAssign => Ok(Self::DivAssign),
            Token::CaretAssign => Ok(Self::PowAssign),
            Token::PercentAssign => Ok(Self::ModAssign),
            _ => Err(ParsingError::UnexpectedToken(
                span,
                "expected a place operator.".into(),
            )),
        }
    }
}

impl ArrayOperator {
    pub fn parse(value: &Token, span: Span) -> Result<Self> {
        match value {
            Token::OpenBracket => Ok(Self::Index),
            Token::In => Ok(Self::In),
            _ => Err(ParsingError::UnexpectedToken(
                span,
                "expected an array operator.".into(),
            )),
        }
    }
}

impl<'a> Place<'a> {
    /// Attempts to lower an expression into a place; on error returns it back.
    pub fn try_lower_from(expr: Expr<'a>) -> Result<Self, Expr<'a>> {
        match expr {
            Expr::Leaf(Atom::Variable(var), _) => Ok(Self::Variable(var)),
            Expr::Node(node, _)
                if matches!(
                    &*node,
                    &ExprNode::UnaryOperation(UnaryOperator::Record, _) | &ExprNode::ArrayIndex(_)
                ) =>
            {
                match Box::into_inner(node) {
                    ExprNode::UnaryOperation(_, index) => Ok(Self::Record(index)),
                    ExprNode::ArrayIndex(array) => Ok(Self::Array(array)),
                    _ => unreachable!("Box is magic; handled awkwardly in the match guard."),
                }
            }
            _ => Err(expr),
        }
    }
}

impl Redirection {
    pub const fn parse(value: &Token) -> Option<Self> {
        match value {
            Token::GreaterThan => Some(Self::WriteFile),
            Token::AppendPipe => Some(Self::AppendFile),
            Token::Pipe => Some(Self::PipeIn),
            Token::DoublePipe => Some(Self::CoprocessIn),
            _ => None,
        }
    }
}

impl WriteKind {
    pub const fn parse(value: &Token) -> Option<Self> {
        match value {
            Token::Pipe => Some(Self::Pipe),
            Token::DoublePipe => Some(Self::Coprocess),
            _ => None,
        }
    }

    pub const fn expr_getline<'a>(
        self,
        target: Option<GetlineTarget<'a>>,
        expr: Expr<'a>,
    ) -> Getline<'a> {
        match self {
            Self::Pipe => Getline::PipeOut(target, expr),
            Self::Coprocess => Getline::CoprocessOut(target, expr),
        }
    }
}

impl TryFrom<BuiltinFunction> for PlacingFunction {
    type Error = ();

    fn try_from(value: BuiltinFunction) -> Result<Self, Self::Error> {
        match value {
            BuiltinFunction::Sub => Ok(Self::Sub),
            BuiltinFunction::Gsub => Ok(Self::Gsub),
            _ => Err(()),
        }
    }
}

impl BuiltinFunction {
    /// How many arguments the parser accepts.
    pub const fn arity(self) -> RangeInclusive<usize> {
        match self {
            Self::Rand | Self::Systime => 0..=0,
            Self::Length | Self::Fflush | Self::Srand => 0..=1,
            Self::Strftime => 0..=3,
            // gawk checks these at runtime.
            Self::Sprintf | Self::And | Self::Or | Self::Xor => 0..=usize::MAX,
            Self::Toupper
            | Self::Tolower
            | Self::Strtonum
            | Self::System
            | Self::Int
            | Self::Sqrt
            | Self::Exp
            | Self::Log
            | Self::Sin
            | Self::Cos
            | Self::Isarray
            | Self::Compl => 1..=1,
            Self::Close | Self::Mktime | Self::Typeof => 1..=2,
            Self::Asort | Self::Asorti => 1..=3,
            Self::Index | Self::Atan2 | Self::Lshift | Self::Rshift => 2..=2,
            Self::Substr | Self::Match | Self::Sub | Self::Gsub => 2..=3,
            Self::Split | Self::Patsplit => 2..=4,
            Self::Gensub => 3..=4,
        }
    }
}

impl From<PlacingFunction> for BuiltinFunction {
    fn from(value: PlacingFunction) -> Self {
        match value {
            PlacingFunction::Sub => Self::Sub,
            PlacingFunction::Gsub => Self::Gsub,
        }
    }
}

impl PlacingFunction {
    /// The arity of the function before it takes a target place.
    #[inline(always)]
    pub const fn reg_arity(self) -> u8 {
        2
    }
}

#[derive(Debug, Clone)]
pub struct MetadataStore<T, E = ()> {
    storage: StdVec<(E, T)>,
    epoch: E,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetaId(NonZeroUsize);

impl Default for MetaId {
    fn default() -> Self {
        Self(NonZeroUsize::MIN)
    }
}

impl<T, E: Copy + Default> MetadataStore<T, E> {
    pub fn new() -> Self {
        Self { storage: StdVec::new(), epoch: E::default() }
    }

    pub fn store(&mut self, value: T) -> MetaId {
        self.storage.push((self.epoch, value));
        MetaId(std::num::NonZero::new(self.storage.len()).unwrap())
    }

    pub fn get(&self, index: MetaId) -> Option<&(E, T)> {
        self.storage.get(index.0.get() - 1)
    }

    pub fn iter(&self) -> impl Iterator<Item = &(E, T)> {
        self.storage.iter()
    }
}

// We have specialization at home.
impl<T, E: std::ops::AddAssign + From<u8>> MetadataStore<T, E> {
    pub fn tick(&mut self) {
        self.epoch += E::from(1u8);
    }
}

impl<T, E> std::ops::Index<MetaId> for MetadataStore<T, E> {
    type Output = T;

    fn index(&self, index: MetaId) -> &Self::Output {
        &self.storage[index.0.get() - 1].1
    }
}

impl<T> Default for MetadataStore<T> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Ternary;

mod binding_powers {
    pub const BP_GROUPING: u8 = 32; // [, (, ), ]
    pub const BP_RECORD: u8 = 30; // $
    pub const BP_INC_DEC: u8 = 28; // ++, --
    pub const BP_RAISE: (u8, u8) = (27, 26); // ^, **
    pub const BP_UNARY: u8 = 24; // +, -, !
    pub const BP_MULTI: (u8, u8) = (20, 21); // *, /, %
    pub const BP_ADDITION: (u8, u8) = (18, 19); // +, -
    pub const BP_CONCAT: (u8, u8) = (16, 17);
    pub const BP_CMP: (u8, u8) = (14, 15); // < <= == != > >= >> | |&
    pub const BP_MATCH: (u8, u8) = (12, 13); // ~, !~
    pub const BP_IN: (u8, u8) = (10, 11); // in
    pub const BP_AND: (u8, u8) = (8, 9); // &&
    pub const BP_OR: (u8, u8) = (6, 7); // ||
    pub const BP_TERNARY: (u8, u8) = (4, 3); // ?, :
    pub const BP_ASSIGN: (u8, u8) = (2, 1); // =, {+, -, *, /, %, ^, **}=
}

pub trait BindingPower {
    type Bp;
    fn binding_power(&self) -> Self::Bp;
}

impl BindingPower for BinaryOperator {
    type Bp = (u8, u8);
    fn binding_power(&self) -> Self::Bp {
        match self {
            Self::Concat => binding_powers::BP_CONCAT,
            Self::Eq | Self::NEq | Self::Gt | Self::Lt | Self::LtE | Self::GtE => {
                binding_powers::BP_CMP
            }
            Self::And => binding_powers::BP_AND,
            Self::Or => binding_powers::BP_OR,
            Self::Matches | Self::MatchesNot => binding_powers::BP_MATCH,
            Self::Add => binding_powers::BP_ADDITION,
            Self::Subtract => binding_powers::BP_ADDITION,
            Self::Multiply => binding_powers::BP_MULTI,
            Self::Divide => binding_powers::BP_MULTI,
            Self::Raise => binding_powers::BP_RAISE,
            Self::Modulo => binding_powers::BP_MULTI,
        }
    }
}

impl BindingPower for UnaryPlaceOperator {
    type Bp = u8;
    fn binding_power(&self) -> Self::Bp {
        binding_powers::BP_INC_DEC
    }
}

impl BindingPower for BinaryPlaceOperator {
    type Bp = (u8, u8);
    fn binding_power(&self) -> Self::Bp {
        binding_powers::BP_ASSIGN
    }
}

impl BindingPower for ArrayOperator {
    type Bp = (u8, u8);
    fn binding_power(&self) -> Self::Bp {
        match self {
            Self::Index => (binding_powers::BP_GROUPING, 0),
            Self::In => binding_powers::BP_IN,
        }
    }
}

impl BindingPower for UnaryOperator {
    type Bp = u8;
    fn binding_power(&self) -> Self::Bp {
        match self {
            Self::Record => binding_powers::BP_RECORD,
            Self::Negation => binding_powers::BP_UNARY,
            Self::ToInt => binding_powers::BP_UNARY,
            Self::Negative => binding_powers::BP_UNARY,
        }
    }
}

impl BindingPower for Ternary {
    type Bp = (u8, u8);
    fn binding_power(&self) -> Self::Bp {
        binding_powers::BP_TERNARY
    }
}

impl<'a> From<Vec<'a, Statement<'a>>> for Body<'a> {
    fn from(value: Vec<'a, Statement<'a>>) -> Self {
        Self(value)
    }
}

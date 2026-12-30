// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::vec::Vec;

use bumpalo::{Bump, collections::CollectIn};
use lexer::{BlobId, StaticInterner};
use proptest::prelude::*;

use crate::{
    ArrayPlace, Ast, Body, ExprNode, MetaId, Place, Rule,
    ast::{
        Atom, BinaryOperator, BinaryPlaceOperator, Command, Expr, Getline, GetlineTarget,
        Identifier, RulePattern, SimpleStatement, Statement, UnaryOperator, UnaryPlaceOperator,
        Variable,
    },
};

/// Owned, lifetime-free description of a program fragment for property testing.
#[derive(Clone, Debug)]
pub struct GenProgram {
    pub rules: Vec<GenRule>,
    pub begin: Option<GenBody>,
}

#[derive(Clone, Debug)]
pub struct GenRule {
    pub pattern: Option<GenPattern>,
    pub body: GenBody,
}

#[derive(Clone, Debug)]
pub enum GenPattern {
    Expr(GenExpr),
    Regex(u8),
}

#[derive(Clone, Debug)]
pub struct GenBody {
    pub statements: Vec<GenStatement>,
}

#[derive(Clone, Debug)]
pub enum GenStatement {
    Print(Vec<GenExpr>),
    Expr(GenExpr),
    If { condition: GenExpr, then_body: GenBody, else_body: Option<GenBody> },
    While { condition: GenExpr, body: GenBody },
}

#[derive(Clone, Debug)]
pub enum GenExpr {
    Atom(GenAtom),
    Unary(UnaryOperator, Box<Self>),
    Binary(BinaryOperator, Box<Self>, Box<Self>),
    Assign(GenPlace, Box<Self>),
    Index(u8, Box<Self>),
    Getline(GenGetline, Option<GenTarget>, Box<Self>),
}

#[derive(Clone, Copy, Debug)]
pub enum GenTarget {
    Var(u8),
    Field(u8, Option<UnaryPlaceOperator>),
}

#[derive(Clone, Copy, Debug)]
pub enum GenGetline {
    Input,
    File,
    Pipe,
    Coprocess,
}

#[derive(Clone, Debug)]
pub enum GenAtom {
    SmallInt(i8),
    Var(u8),
    String(u8),
}

#[derive(Clone, Debug)]
pub enum GenPlace {
    Var(u8),
}

impl<'a> Expr<'a> {
    fn leaf_nm(from: impl Into<Atom>) -> Self {
        Self::Leaf(from.into(), MetaId::default())
    }

    pub fn node_nm(op: impl Into<ExprNode<'a>>, arena: &'a Bump) -> Self {
        use bumpalo::boxed::Box;

        Self::Node(Box::new_in(op.into(), arena), MetaId::default())
    }
}

pub fn gen_program() -> impl Strategy<Value = GenProgram> {
    (
        prop::option::of(gen_body()),
        prop::collection::vec(gen_rule(), 1..=3),
    )
        .prop_map(|(begin, rules)| GenProgram { rules, begin })
}

fn gen_rule() -> impl Strategy<Value = GenRule> {
    (prop::option::of(gen_pattern()), gen_body())
        .prop_map(|(pattern, body)| GenRule { pattern, body })
}

fn gen_pattern() -> impl Strategy<Value = GenPattern> {
    prop_oneof![
        2 => gen_expr().prop_map(GenPattern::Expr),
        1 => (0u8..4).prop_map(GenPattern::Regex),
    ]
}

fn gen_body() -> impl Strategy<Value = GenBody> {
    prop::collection::vec(gen_statement(), 1..=4).prop_map(|statements| GenBody { statements })
}

fn gen_simple_body() -> impl Strategy<Value = GenBody> {
    prop::collection::vec(gen_simple_statement(), 1..=3)
        .prop_map(|statements| GenBody { statements })
}

fn gen_simple_statement() -> impl Strategy<Value = GenStatement> {
    prop_oneof![
        2 => prop::collection::vec(gen_leaf(), 0..=3).prop_map(GenStatement::Print),
        1 => gen_expr().prop_map(GenStatement::Expr),
    ]
}

fn gen_statement() -> impl Strategy<Value = GenStatement> {
    prop_oneof![
        3 => prop::collection::vec(gen_leaf(), 0..=3).prop_map(GenStatement::Print),
        2 => gen_expr().prop_map(GenStatement::Expr),
        1 => (
            gen_expr(),
            gen_simple_body(),
            prop::option::of(gen_simple_body()),
        )
            .prop_map(|(condition, then_body, else_body)| GenStatement::If {
                condition,
                then_body,
                else_body,
            }),
        1 => (gen_expr(), gen_simple_body())
            .prop_map(|(condition, body)| GenStatement::While { condition, body }),
    ]
}

fn gen_leaf() -> impl Strategy<Value = GenExpr> {
    prop_oneof![
        (0i8..=127)
            .prop_map(GenAtom::SmallInt)
            .prop_map(GenExpr::Atom),
        (0u8..4).prop_map(GenAtom::Var).prop_map(GenExpr::Atom),
        (0u8..3).prop_map(GenAtom::String).prop_map(GenExpr::Atom),
    ]
}

fn gen_arithmetic_binary_operator() -> impl Strategy<Value = BinaryOperator> {
    prop_oneof![
        Just(BinaryOperator::Multiply),
        Just(BinaryOperator::Add),
        Just(BinaryOperator::Subtract),
        Just(BinaryOperator::And),
        Just(BinaryOperator::Or),
    ]
}

fn gen_cmp_binary_operator() -> impl Strategy<Value = BinaryOperator> {
    prop_oneof![
        Just(BinaryOperator::Eq),
        Just(BinaryOperator::NEq),
        Just(BinaryOperator::Lt),
        Just(BinaryOperator::Gt),
        Just(BinaryOperator::LtE),
        Just(BinaryOperator::GtE),
    ]
}

fn gen_arithmetic_expr() -> impl Strategy<Value = GenExpr> {
    gen_leaf().prop_recursive(3, 32, 8, |inner| {
        prop_oneof![
            2 => inner
                .clone()
                .prop_map(|e| GenExpr::Unary(UnaryOperator::Negation, Box::new(e))),
            2 => (gen_arithmetic_binary_operator(), inner.clone(), inner.clone())
                .prop_map(|(op, a, b)| GenExpr::Binary(op, Box::new(a), Box::new(b))),
            1 => (gen_place(), inner.clone())
                .prop_map(|(place, rhs)| GenExpr::Assign(place, Box::new(rhs))),
            1 => (0u8..4, inner.clone())
                .prop_map(|(var, idx)| GenExpr::Index(var, Box::new(idx))),
            1 => (gen_getline(), prop::option::of(gen_target()), inner)
                .prop_map(|(kind, place, e)| GenExpr::Getline(kind, place, Box::new(e))),
        ]
    })
}

fn gen_expr() -> impl Strategy<Value = GenExpr> {
    prop_oneof![
        4 => gen_arithmetic_expr(),
        1 => (
            gen_cmp_binary_operator(),
            gen_arithmetic_expr(),
            gen_arithmetic_expr(),
        )
            .prop_map(|(op, a, b)| GenExpr::Binary(op, Box::new(a), Box::new(b))),
    ]
}

fn gen_getline() -> impl Strategy<Value = GenGetline> {
    prop_oneof![
        Just(GenGetline::Input),
        Just(GenGetline::File),
        Just(GenGetline::Pipe),
        Just(GenGetline::Coprocess),
    ]
}

fn gen_target() -> impl Strategy<Value = GenTarget> {
    let step = prop_oneof![
        Just(UnaryPlaceOperator::IncrementR),
        Just(UnaryPlaceOperator::DecrementR),
    ];
    prop_oneof![
        (0u8..4).prop_map(GenTarget::Var),
        (0u8..4, prop::option::of(step)).prop_map(|(n, step)| GenTarget::Field(n, step)),
    ]
}

fn gen_place() -> impl Strategy<Value = GenPlace> {
    (0u8..4).prop_map(GenPlace::Var)
}

pub fn materialize<'a>(program: &GenProgram, arena: &'a Bump) -> Ast<'a> {
    let mut ast = Ast::new(arena);
    if let Some(body) = &program.begin {
        ast.begin.push(materialize_body(body, arena));
    }
    for rule in &program.rules {
        ast.rules.push(materialize_rule(rule, arena));
    }
    ast
}

fn materialize_rule<'a>(rule: &GenRule, arena: &'a Bump) -> Rule<'a> {
    Rule {
        pattern: rule
            .pattern
            .as_ref()
            .map(|pat| materialize_pattern(pat, arena)),
        actions: Some(materialize_body(&rule.body, arena)),
    }
}

fn materialize_pattern<'a>(pattern: &GenPattern, arena: &'a Bump) -> RulePattern<'a> {
    match pattern {
        GenPattern::Expr(expr) => RulePattern::Expression(materialize_expr(expr, arena)),
        GenPattern::Regex(n) => {
            RulePattern::Expression(Expr::leaf_nm(Atom::Regex(regex_slice(*n))))
        }
    }
}

fn materialize_body<'a>(body: &GenBody, arena: &'a Bump) -> Body<'a> {
    Body(
        body.statements
            .iter()
            .map(|s| materialize_statement(s, arena))
            .collect_in(arena),
    )
}

fn materialize_statement<'a>(stmnt: &GenStatement, arena: &'a Bump) -> Statement<'a> {
    match stmnt {
        GenStatement::Print(args) => Statement::Simple(SimpleStatement::Command {
            name: Command::Print,
            args: args
                .iter()
                .map(|e| materialize_expr(e, arena))
                .collect_in(arena),
            redirection: None,
            metadata: MetaId::default(),
        }),
        GenStatement::Expr(expr) => Statement::Simple(SimpleStatement::Expression(
            materialize_expr(expr, arena),
            MetaId::default(),
        )),
        GenStatement::If { condition, then_body, else_body } => Statement::If {
            condition: materialize_expr(condition, arena),
            then_body: materialize_body(then_body, arena),
            else_body: else_body.as_ref().map(|body| materialize_body(body, arena)),
            metadata: MetaId::default(),
        },
        GenStatement::While { condition, body } => Statement::While {
            condition: materialize_expr(condition, arena),
            then_body: materialize_body(body, arena),
            metadata: MetaId::default(),
        },
    }
}

fn materialize_expr<'a>(expr: &GenExpr, arena: &'a Bump) -> Expr<'a> {
    match expr {
        GenExpr::Atom(atom) => Expr::leaf_nm(materialize_atom(atom)),
        GenExpr::Unary(op, inner) => Expr::node_nm(op.expr(materialize_expr(inner, arena)), arena),
        GenExpr::Binary(op, a, b) => Expr::node_nm(
            op.expr(materialize_expr(a, arena), materialize_expr(b, arena)),
            arena,
        ),
        GenExpr::Assign(place, rhs) => Expr::node_nm(
            BinaryPlaceOperator::Assignment
                .expr(materialize_place(place), materialize_expr(rhs, arena)),
            arena,
        ),
        GenExpr::Index(var, idx) => Expr::node_nm(
            ExprNode::ArrayIndex(ArrayPlace(
                materialize_var(*var),
                bumpalo::vec![in arena; bumpalo::vec![in arena; materialize_expr(idx, arena)]],
            )),
            arena,
        ),
        GenExpr::Getline(kind, place, operand) => {
            let place = place.map(materialize_target);
            let operand = materialize_expr(operand, arena);
            let getline = match kind {
                GenGetline::Input => Getline::FromInput(place),
                GenGetline::File => Getline::FromFile(place, operand),
                GenGetline::Pipe => Getline::PipeOut(place, operand),
                GenGetline::Coprocess => Getline::CoprocessOut(place, operand),
            };
            Expr::node_nm(getline, arena)
        }
    }
}

fn materialize_place<'a>(place: &GenPlace) -> Place<'a> {
    match place {
        GenPlace::Var(v) => Place::Variable(materialize_var(*v)),
    }
}

fn materialize_target<'a>(target: GenTarget) -> GetlineTarget<'a> {
    match target {
        GenTarget::Var(v) => GetlineTarget {
            place: Place::Variable(materialize_var(v)),
            step: None,
        },
        GenTarget::Field(n, step) => GetlineTarget {
            place: Place::Record(Expr::leaf_nm(Atom::Integer(i32::from(n)))),
            step,
        },
    }
}

fn materialize_atom(atom: &GenAtom) -> Atom {
    match atom {
        GenAtom::SmallInt(n) => Atom::Integer(i32::from(*n)),
        GenAtom::Var(v) => Atom::Variable(materialize_var(*v)),
        GenAtom::String(n) => Atom::String(text_slice(&format!("s{n}"))),
    }
}

fn materialize_var(index: u8) -> Variable {
    Variable::User(ident(index))
}

fn ident(index: u8) -> Identifier {
    let literal = match index % 4 {
        0 => "a",
        1 => "b",
        2 => "c",
        _ => "d",
    };
    Identifier {
        namespace: StaticInterner::awk_ident(),
        literal: StaticInterner::intern_ident(literal),
    }
}

fn text_slice(content: &str) -> BlobId {
    StaticInterner::intern(content.as_bytes())
}

fn regex_slice(index: u8) -> BlobId {
    text_slice(&format!("p{index}"))
}

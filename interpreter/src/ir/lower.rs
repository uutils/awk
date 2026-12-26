// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

mod utils;

use std::{
    array,
    fmt::{self, Display},
    mem::{DropGuard, replace},
    ops::{Deref, DerefMut},
    vec::Vec as StdVec,
};

use bumpalo::{Bump, collections::Vec};
use parser::{
    AriadneSpan, ArrayPlace, Ast, Atom, BinaryOperator, BinaryPlaceOperator, Body, Command, Expr,
    ExprNode, Function as AstFunction, FunctionTable, Getline, GetlineTarget, Identifier, MetaId,
    Place, PlacingFunction, Rule, RulePattern, SimpleStatement, Statement, StaticInterner,
    UnaryOperator, UnaryPlaceOperator, Variable,
};
use smallvec::SmallVec;

use crate::{
    CodeRange, LoweringError,
    ir::{
        Arg, ConstNonLocal, Instruction, IxWidth, Label, PlaceTy, Reg, RegWidth, UserNonLocal,
        lower::utils::{
            CallConv, LinearRegRange, RegAlloc, ResolvedPlace, RtType, TypedArg, TypedPlace,
            may_clobber_vars,
        },
    },
    vm::{Consts, Function, SymbolTable, types::Value},
};

#[derive(Debug)]
pub struct Bytecode<'a> {
    pub code: Vec<'a, Instruction>,
    pub metadata: StdVec<Option<MetaId>>,
    pub(crate) funs_label: Label,
    pub(crate) begin_label: Label,
    pub(crate) begin_file_label: Label,
    pub(crate) end_file_label: Label,
    pub(crate) end_label: Label,
    pub(crate) rules_label: Label,
    pub(crate) rules_end_label: Label,
    pub needs_concurrency: bool,
}

pub struct CodeGen<'a> {
    pub(crate) arena: &'a Bump,
    pub(crate) bc: Bytecode<'a>,
    pub(crate) consts: Consts<'a>,
    pub(crate) symbols: SymbolTable<'a>,
    pub(crate) regs: RegAlloc,
    current_metadata: Option<MetaId>,
    break_exits: Option<SmallVec<[Label; 4]>>,
    continue_label: Option<Label>,
    local_args: SmallVec<[UserNonLocal; 4]>,
    /// First name-space error found while lowering (function vs variable).
    lowering_error: Option<(MetaId, LoweringError)>,
}

impl<'a> CodeGen<'a> {
    fn emit(&mut self, code: Instruction) -> Label {
        self.bc.code.push(code);
        self.bc.metadata.push(self.current_metadata);
        Label((self.bc.code.len() - 1) as IxWidth)
    }

    pub fn new(arena: &'a Bump) -> Self {
        Self {
            arena,
            bc: Bytecode::with_capacity_in(64, arena),
            consts: Consts::new_in(arena),
            symbols: SymbolTable::new_in(arena),
            regs: RegAlloc::new(),
            current_metadata: None,
            break_exits: None,
            continue_label: None,
            local_args: SmallVec::new(),
            lowering_error: None,
        }
    }

    pub fn lower_ast(&mut self, ast: &Ast) -> Result<(), (AriadneSpan, LoweringError)> {
        // Populate the function name space before any bodies or rules so
        // `TypedPlace::new_user` can reject function names used as variables.
        for &name in ast.functions.keys() {
            self.symbols.reserve_user_fun(name);
        }

        self.bc.funs_label = Label(self.bc.len());
        self.lower_functions(&ast.functions);

        self.bc.begin_label = self.lower_special_rules(&ast.begin);
        self.bc.begin_file_label = self.lower_special_rules(&ast.begin_file);
        self.bc.end_file_label = self.lower_special_rules(&ast.end_file);
        self.bc.end_label = self.lower_special_rules(&ast.end);
        self.bc.rules_label = Label(self.bc.len());
        let reads_input = !ast.rules.is_empty()
            || !ast.begin_file.is_empty()
            || !ast.end_file.is_empty()
            || !ast.end.is_empty();
        if reads_input {
            self.emit(Instruction::ReadRecord);
            for rule in &ast.rules {
                self.lower_rule(rule);
            }
            let to = self.bc.rules_label;
            self.bc.rules_end_label = self.emit(Instruction::Jump { to });
        } else {
            self.bc.rules_end_label = self.bc.rules_label;
        }

        if let Some((meta, err)) = self.lowering_error.take() {
            return Err((ast.loc_metadata[meta].clone(), err));
        }
        Ok(())
    }

    pub(super) fn fail_namespace(&mut self, err: LoweringError) {
        if self.lowering_error.is_none() {
            self.lowering_error = Some((self.current_metadata.unwrap_or_default(), err));
        }
    }

    pub(super) fn is_local_name(&self, ident: Identifier) -> bool {
        self.symbols
            .user_var_id(ident)
            .is_some_and(|nl| self.get_local_arg(nl).is_some())
    }

    fn lower_special_rules(&mut self, rules: &[Body]) -> Label {
        let start_label = Label(self.bc.len());
        for body in rules {
            self.lower_body(body);
        }
        start_label
    }

    fn lower_rule(&mut self, Rule { pattern, actions }: &Rule) -> Label {
        let start_label = Label(self.bc.len());
        if let Some(pattern) = pattern {
            match pattern {
                RulePattern::Expression(expr) => {
                    self.emit_branch(expr, |this| this.lower_actions(actions.as_ref()));
                }
                RulePattern::Range(start, end) => {
                    self.lower_range_rule(start, end, actions.as_ref());
                }
            }
        } else {
            self.lower_actions(actions.as_ref());
        }
        start_label
    }

    /// A range `start, end` runs its actions on each record from one that
    /// matches `start` through the next one that matches `end`, both included.
    /// Whether a range is open is kept in a hidden global variable, which no
    /// program can name. `end` is tested on the record that opens the range
    /// too, and `start` only while it is closed.
    fn lower_range_rule(&mut self, start: &Expr, end: &Expr, actions: Option<&Body>) {
        let ident = self
            .symbols
            .register_internal_var(&format!("range{}", self.bc.len()));
        let open = Variable::User(ident);

        let (mut this, reg) = self.alloc_reg();
        // reg = open || start, so `start` is only evaluated while closed.
        this.lower_atom_into(&Atom::Variable(open), reg);
        this.emit_branch_reg_unless(reg, |this| this.lower_expr_into(start, reg));
        this.emit_branch_reg(reg, |this| {
            // open = !end: an `end` match closes the range, this record included.
            this.lower_expr_into(end, reg);
            let (arg, ty) = TypedArg::new_reg(reg).into_arg();
            this.emit(Instruction::Negation { dest: reg, arg, ty });
            this.store_place(&Place::Variable(open), reg, TypedArg::new_reg(reg));
            this.lower_actions(actions);
        });
    }

    fn lower_actions(&mut self, actions: Option<&Body>) {
        if let Some(actions) = actions {
            self.lower_body(actions);
        } else {
            let (mut this, reg) = self.alloc_reg();
            let (arg, ty) = TypedArg::new_imm(0).into_arg();
            this.emit(Instruction::LoadF { dest: reg, arg, ty });

            this.emit(Instruction::OutputCall {
                start: reg,
                end: Reg(reg.0 + 1),
                cmd: Command::Print,
                redir: None,
            });
        }
    }

    fn lower_functions(&mut self, functions: &FunctionTable) {
        for (&name, AstFunction { args, body }) in functions {
            let start = self.bc.len();
            let (arity, hwm_regs) = self.lower_fun_body(args, body);
            self.emit(Instruction::ReturnUnassigned);

            let code = CodeRange(start..self.bc.len());
            self.symbols
                .register_user_fun(name, Function { arity, hwm_regs, code });
        }
    }

    fn lower_fun_body(&mut self, args: &[Identifier], body: &Body) -> (RegWidth, RegWidth) {
        debug_assert_eq!(self.regs.reg_pointer, 0);
        debug_assert!(self.local_args.is_empty());
        // The VM dynamically allocates new regs in each stack frame, so we can
        // restore the hwm mark at the end and save on registers.
        let old_hwm = self.regs.hwm;

        // intern the arguments
        self.local_args
            .extend(args.iter().map(|&arg| self.symbols.register_user_var(arg)));

        let arity = RegWidth::try_from(args.len()).expect("Too many args!");
        self.regs.clone().scope(self, |this| {
            this.regs.reserve(arity);
            this.lower_body(body);
        });
        self.local_args.clear();

        (arity, replace(&mut self.regs.hwm, old_hwm))
    }

    fn lower_body(&mut self, body: &Body) {
        for stmnt in &body.0 {
            self.lower_statement(stmnt);
        }
    }

    fn lower_statement(&mut self, stmnt: &Statement) {
        match stmnt {
            Statement::If { condition, then_body, else_body, metadata } => {
                let this = &mut *self.with_metadata(*metadata);
                let state = this.regs.clone();
                let (if_label, ()) = this.emit_branch(condition, |this| this.lower_body(then_body));

                if let Some(else_body) = else_body {
                    this.bc.nth(if_label).push_end_label();
                    this.emit_jump(|this| {
                        state.scope(this, |this| this.lower_body(else_body));
                    });
                }
            }
            Statement::While { condition, then_body, metadata } => {
                let this = &mut *self.with_metadata(*metadata);
                let cond_label = this.following_instr(0);
                this.emit_branch(condition, |this| {
                    // Wrap loop-back so `break` jumps past the entire loop.
                    let this = &mut *this.with_break();

                    this.with_continue_label(cond_label).lower_body(then_body);
                    this.emit(Instruction::Jump { to: cond_label });
                });
            }
            Statement::DoWhile { then_body, condition, metadata } => {
                let this = &mut *self.with_metadata(*metadata);
                // Layout so the continue target (condition) is known before the body:
                //   jmp body
                // continue:
                //   cond; brif body, end
                // body:
                //   ...; jmp continue
                let this = &mut *this.with_break();
                let (branch, continue_label) = this.emit_jump(|this| {
                    let continue_label = this.following_instr(0);
                    let (mut this, cond_reg) = this.alloc_reg();
                    this.lower_expr_into(condition, cond_reg);
                    let then_label = this.following_instr(1);
                    let branch = this.emit(Instruction::br(cond_reg, then_label));
                    (branch, continue_label)
                });

                this.with_continue_label(continue_label)
                    .lower_body(then_body);
                this.emit(Instruction::Jump { to: continue_label });

                let end_label = this.following_instr(0);
                this.bc.nth(branch).set_label(end_label);
            }
            Statement::For { init, condition, update, body, metadata } => {
                let this = &mut *self.with_metadata(*metadata);
                if let Some(stmnt) = init {
                    this.lower_simple_statement(stmnt);
                }

                // Layout so continue jumps to the update clause (gawk/POSIX):
                //   init; jmp cond
                // continue: update
                // cond: brif body / end; body; jmp continue
                let continue_label = this.emit_jump(|this| {
                    let continue_label = this.following_instr(0);
                    if let Some(stmnt) = update {
                        this.lower_simple_statement(stmnt);
                    }
                    continue_label
                });

                let lower_for_body = |this: &mut Self| {
                    let this = &mut *this.with_break();

                    this.with_continue_label(continue_label).lower_body(body);
                    this.emit(Instruction::Jump { to: continue_label });
                };

                match condition {
                    Some(condition) => {
                        this.emit_branch(condition, lower_for_body);
                    }
                    None => lower_for_body(this),
                }
            }
            Statement::Simple(stmnt) => self.lower_simple_statement(stmnt),
            Statement::Switch { scrutinee, branches, default, metadata } => {
                self.with_metadata(*metadata)
                    .lower_switch(scrutinee, branches, default.as_ref());
            }
            Statement::ForEach { variable, array, body, metadata } => {
                let this = &mut *self.with_metadata(*metadata);
                let (mut this, [keys, idx, cond, key]) = this.alloc_regs();

                // The keys are snapshotted up front, so the body may add or delete elements.
                this.lower_for_in_keys(array, keys);
                this.lower_atom_into(&Atom::Integer(0), idx);

                let loop_label = this.following_instr(0);
                this.emit(Instruction::ForInNext { cond, key, keys, idx });
                this.emit_branch_reg(cond, |this| {
                    let (mut this, scratch) = this.alloc_reg();
                    this.store_place(&Place::Variable(*variable), scratch, TypedArg::new_reg(key));

                    // Wrap loop-back so `break` jumps past the entire loop.
                    let this = &mut *this.with_break();
                    this.with_continue_label(loop_label).lower_body(body);
                    this.emit(Instruction::Jump { to: loop_label });
                });
            }
            Statement::Break(metadata) => {
                let this = &mut *self.with_metadata(*metadata);
                // Parser rejects `break` outside a loop or switch (#75).
                let jump = this.emit(Instruction::Jump { to: Label(0) });
                match this.break_exits.as_mut() {
                    Some(exits) => exits.push(jump),
                    None => unreachable!("break outside loop or switch"),
                }
            }
            Statement::Continue(metadata) => {
                let this = &mut *self.with_metadata(*metadata);
                // Parser rejects `continue` outside a loop (#75).
                let Some(to) = this.continue_label else {
                    unreachable!("continue outside loop");
                };
                this.emit(Instruction::Jump { to });
            }
            Statement::Exit(Some(expr), metadata) => {
                let this = &mut *self.with_metadata(*metadata);
                let (mut this, dest) = this.alloc_reg();
                this.lower_expr_into(expr, dest);

                let (arg, ty) = TypedArg::new_reg(dest).into_arg();
                this.emit(Instruction::Exit { arg, ty });
            }
            Statement::Exit(None, metadata) => {
                self.with_metadata(*metadata).emit(Instruction::ExitKeep);
            }
            Statement::Return(Some(expr), metadata) => {
                let this = &mut *self.with_metadata(*metadata);
                let (mut this, dest) = this.alloc_reg();
                this.lower_expr_into(expr, dest);

                let (arg, ty) = TypedArg::new_reg(dest).into_arg();
                this.emit(Instruction::Return { arg, ty });
            }
            Statement::Return(None, metadata) => {
                self.with_metadata(*metadata)
                    .emit(Instruction::ReturnUnassigned);
            }
            Statement::Next(metadata) => {
                self.with_metadata(*metadata).emit(Instruction::Next);
            }
            Statement::NextFile(metadata) => {
                self.with_metadata(*metadata).emit(Instruction::NextFile);
            }
        }
    }

    fn lower_simple_statement(&mut self, stmnt: &SimpleStatement) {
        match stmnt {
            SimpleStatement::Expression(expr, metadata) => {
                let this = &mut *self.with_metadata(*metadata);
                if let Expr::Node(node, metadata) = expr
                    && let &ExprNode::SpawnUserFunction(name, ref args) = node.as_ref()
                {
                    this.with_metadata(*metadata)
                        .lower_spawn(name, args, |start, end, name| {
                            Instruction::SpawnDetachedTask { start, end, name }
                        });
                } else {
                    this.lower_expr(expr);
                }
            }
            SimpleStatement::Command { name, args, redirection, metadata } => {
                let this = &mut *self.with_metadata(*metadata);
                let (range, redir) =
                    this.alloc_reg_range_patched::<false, _>(RtType::Scalar, args, |this| {
                        redirection.as_ref().map(|(r, expr)| {
                            let (mut this, redir_reg) = this.alloc_reg();
                            this.lower_expr_into(expr, redir_reg);
                            *r
                        })
                    });
                let (start, end) = range.as_range();
                this.emit(Instruction::OutputCall { start, end, cmd: *name, redir });
                this.regs.free_many(range);
            }
            SimpleStatement::DeleteElement(place, metadata) => {
                self.with_metadata(*metadata).lower_delete_element(place);
            }
            SimpleStatement::Delete(var, metadata) => {
                let this = &mut *self.with_metadata(*metadata);
                let (arg, ty) = TypedPlace::new_var(this, var).into_place();
                this.emit(Instruction::DeleteA { arg, ty });
            }
        }
    }

    fn lower_delete_element(&mut self, ArrayPlace(var, indices): &ArrayPlace) {
        let (arg, ty) = TypedPlace::new_var(self, var).into_place();
        let ranges: SmallVec<[_; 2]> = indices
            .iter()
            .map(|index| self.gen_reg_range(RtType::Scalar, index))
            .collect();
        {
            let (mut this, [cond, tmp]) = self.alloc_regs();
            this.emit_delete(arg, ty, cond, tmp, &ranges);
        }
        for range in ranges.into_iter().rev() {
            self.regs.free_many(range);
        }
    }

    fn emit_delete(
        &mut self,
        arg: Arg,
        ty: PlaceTy,
        cond: Reg,
        tmp: Reg,
        ranges: &[LinearRegRange],
    ) {
        let Some((range, rest)) = ranges.split_first() else {
            return;
        };
        let (start, end) = range.as_range();
        if rest.is_empty() {
            self.emit(Instruction::DeleteP { arg, ty, start, end });
            return;
        }
        self.emit(Instruction::InA { dest: cond, arg, start, end, ty });
        self.emit_branch_reg(cond, |this| {
            this.emit(Instruction::IndexA { dest: tmp, arg, start, end, ty });
            let (arg, ty) = TypedPlace::new_reg(tmp).into_place();
            this.emit_delete(arg, ty, cond, tmp, rest);
        });
    }

    fn lower_switch(
        &mut self,
        scrutinee: &Expr,
        branches: &[(Atom, Body)],
        default: Option<&(Body, usize)>,
    ) {
        let scr = self.regs.alloc();
        self.lower_expr_into(scrutinee, *scr);
        let cmp = self.regs.alloc();

        let default_pos = default.map_or(branches.len(), |(_, pos)| *pos);
        let mut pending_branches = SmallVec::<[_; 8]>::new();
        for (i, (atom, _)) in branches.iter().enumerate() {
            pending_branches.push(self.emit_switch_case_match(*scr, *cmp, atom, i));
        }
        let no_match_jump = self.emit(Instruction::Jump { to: Label(0) });

        let mut case_labels = SmallVec::<[_; 8]>::new();
        case_labels.resize(branches.len(), Label(0));
        let mut default_label = None;

        // One break scope for all cases so `break` skips fall-through (gawk/C).
        {
            let this = &mut *self.with_break();
            for (i, (_, body)) in branches.iter().enumerate().take(default_pos) {
                case_labels[i] = Label(this.bc.len());
                this.lower_body(body);
            }

            if let Some((body, _)) = default {
                default_label = Some(Label(this.bc.len()));
                this.lower_body(body);
            }

            for (i, (_, body)) in branches.iter().enumerate().skip(default_pos) {
                case_labels[i] = Label(this.bc.len());
                this.lower_body(body);
            }
        }

        let end_switch = self.following_instr(0);

        for (br_label, case_ix) in pending_branches {
            self.bc.nth(br_label).set_then_label(case_labels[case_ix]);
        }

        let no_match_target = default_label.unwrap_or(end_switch);
        self.bc.nth(no_match_jump).set_label(no_match_target);
        self.regs.free(cmp);
        self.regs.free(scr);
    }

    fn emit_switch_case_match(
        &mut self,
        scr: Reg,
        cmp: Reg,
        case: &Atom,
        case_ix: usize,
    ) -> (Label, usize) {
        let (lhs, tyl) = TypedArg::new_reg(scr).into_arg();

        match case {
            &Atom::Regex(r) | &Atom::TypedRegex(r) => {
                let (rhs, tyr) = TypedArg::new_cnt(self, Value::new_regex_ref(r)).into_arg();
                self.emit(Instruction::Matches { dest: cmp, lhs, rhs, tyl, tyr });
            }
            atom => {
                let (mut this, case_val) = self.lower_atom(atom);
                let (rhs, tyr) = case_val.into_arg();
                this.emit(Instruction::Eq { dest: cmp, lhs, rhs, tyl, tyr });
            }
        }

        let br_label = self.emit(Instruction::Branch {
            condition: cmp,
            then_label: Label(0),
            else_label: self.following_instr(1),
        });
        (br_label, case_ix)
    }

    fn lower_expr(&mut self, expr: &Expr) -> (impl DerefMut<Target = Self>, TypedArg) {
        self.lower_expr_stable(expr, false)
    }

    /// Lowers an expression, keeping a node's leaf variable in a scratch register to prevent
    /// clobbing if `snapshot` is set.
    fn lower_expr_stable(
        &mut self,
        expr: &Expr,
        snapshot: bool,
    ) -> (impl DerefMut<Target = Self>, TypedArg) {
        self.alloc_operand(move |this, dest| match expr {
            Expr::Leaf(atom, metadata) => {
                let mut this = this.with_metadata(*metadata);
                if snapshot && matches!(atom, Atom::Variable(_)) {
                    this.lower_atom_into(atom, dest);
                    TypedArg::new_reg(dest)
                } else {
                    this.lower_atom_arg(atom, dest)
                }
            }
            Expr::Node(_, _) => {
                this.lower_expr_into(expr, dest);
                TypedArg::new_reg(dest)
            }
        })
    }

    fn lower_atom(&mut self, atom: &Atom) -> (impl DerefMut<Target = Self>, TypedArg) {
        self.alloc_operand(|this, dest| this.lower_atom_arg(atom, dest))
    }

    /// Handles allocation and deallocation of registers for placing operands.
    fn alloc_operand(
        &mut self,
        f: impl FnOnce(&mut Self, Reg) -> TypedArg,
    ) -> (impl DerefMut<Target = Self>, TypedArg) {
        let dest = self.regs.alloc();
        let arg = f(self, *dest);

        let scratch = *dest;
        let owned = if arg.as_reg().is_some_and(|reg| reg == scratch) {
            Some(dest)
        } else {
            self.regs.free(dest);
            None
        };

        let guard = Scope::new(self, move |this| {
            if let Some(dest) = owned {
                this.regs.free(dest);
            }
        });
        (guard, arg)
    }

    fn lower_atom_arg(&mut self, atom: &Atom, dest: Reg) -> TypedArg {
        match atom {
            Atom::Variable(var) => TypedArg::new_var(self, var),
            &Atom::Integer(n) => TypedArg::new_imm(n),
            &Atom::Number(n) => TypedArg::new_immf(self, n),
            &Atom::String(s) => TypedArg::new_cnt(
                self,
                Value::new_string(StaticInterner::resolve(s, |s| s.into())),
            ),
            &Atom::TypedRegex(s) => TypedArg::new_cnt(self, Value::new_regex_ref(s)),
            &Atom::Regex(r) => {
                // A bare `/re/` is `$0 ~ /re/`
                let (arg, ty) = TypedArg::new_imm(0).into_arg();
                self.emit(Instruction::LoadF { dest, arg, ty });
                let (rhs, tyr) = TypedArg::new_cnt(self, Value::new_regex_ref(r)).into_arg();
                let (lhs, tyl) = TypedArg::new_reg(dest).into_arg();
                self.emit(Instruction::Matches { dest, rhs, lhs, tyr, tyl });
                TypedArg::new_reg(dest)
            }
            Atom::BigInt() => todo!(),
            Atom::BigFloat() => todo!(),
        }
    }

    fn lower_atom_into(&mut self, atom: &Atom, dest: Reg) {
        let arg = self.lower_atom_arg(atom, dest);

        if arg.as_reg().is_none_or(|reg| reg != dest) {
            let (arg, ty) = arg.into_arg();
            self.emit(Instruction::CopyS { dest, arg, ty });
        }
    }

    fn lower_expr_into(&mut self, expr: &Expr, dest: Reg) {
        match expr {
            Expr::Leaf(atom, metadata) => {
                self.with_metadata(*metadata).lower_atom_into(atom, dest);
            }
            Expr::Node(node, metadata) => {
                let this = &mut *self.with_metadata(*metadata);
                match node.as_ref() {
                    ExprNode::UnaryOperation(op, expr) => {
                        let (mut this, src) = this.lower_expr(expr);
                        this.emit(Instruction::from_unary(*op, dest, src));
                    }
                    ExprNode::BinaryOperation(op, lhs, rhs) => match op {
                        BinaryOperator::And => this.lower_and_into(lhs, rhs, dest),
                        BinaryOperator::Or => this.lower_or_into(lhs, rhs, dest),
                        BinaryOperator::Concat => this.lower_cats_into(lhs, rhs, dest),
                        _ => this.lower_binop_general(*op, lhs, rhs, dest),
                    },
                    ExprNode::Ternary(condition, true_then, false_then) => {
                        let state = this.regs.clone();
                        let (if_label, state) = this.emit_branch(condition, |this| {
                            this.lower_expr_into(true_then, dest);
                            state
                        });
                        this.bc.nth(if_label).push_end_label();
                        this.emit_jump(|this| {
                            state.scope(this, |this| this.lower_expr_into(false_then, dest));
                        });
                    }
                    ExprNode::BinaryPlaceOperation(op, place, expr) => {
                        let (mut this, val) = this.lower_expr(expr);

                        let Some(bin_op) = lower_assign_ops(*op) else {
                            this.store_place(place, dest, val);
                            return;
                        };

                        this.with_resolved_place(place, |this, resolved| {
                            let (mut this, lhs_reg) = this.alloc_reg();
                            let lhs = this.load_resolved(resolved, place, lhs_reg).into();
                            let arg = TypedArg::new_reg(dest);

                            this.emit(Instruction::from_binary(bin_op, dest, lhs, val));
                            this.store_resolved(resolved, place, dest, arg);
                        });
                    }
                    // Use optimized path for variables and records. Cannot
                    // be used for arrays because the stores aren't trivial.
                    ExprNode::UnaryPlaceOperation(op, place)
                        if matches!(place, Place::Variable(_)) =>
                    {
                        let (arg, ty) = this.load_place(dest, place).into_place();
                        match op {
                            UnaryPlaceOperator::IncrementL => {
                                this.emit(Instruction::IncrementPre { dest, arg, ty });
                            }
                            UnaryPlaceOperator::IncrementR => {
                                this.emit(Instruction::IncrementPost { dest, arg, ty });
                            }
                            UnaryPlaceOperator::DecrementL => {
                                this.emit(Instruction::DecrementPre { dest, arg, ty });
                            }
                            UnaryPlaceOperator::DecrementR => {
                                this.emit(Instruction::DecrementPost { dest, arg, ty });
                            }
                        }
                    }
                    // Unoptimized path for values in arrays.
                    ExprNode::UnaryPlaceOperation(op, place) => {
                        this.with_resolved_place(place, |this, resolved| {
                            let lhs = this.load_resolved(resolved, place, dest).into();
                            let (zero, one) = (TypedArg::new_imm(0), TypedArg::new_imm(1));
                            let add = BinaryOperator::Add;
                            let bn = unary_place_to_binop(*op);

                            match op {
                                UnaryPlaceOperator::IncrementL | UnaryPlaceOperator::DecrementL => {
                                    let arg = TypedArg::new_reg(dest);
                                    this.emit(Instruction::from_binary(bn, dest, lhs, one));
                                    this.store_resolved(resolved, place, dest, arg);
                                }
                                UnaryPlaceOperator::IncrementR | UnaryPlaceOperator::DecrementR => {
                                    this.emit(Instruction::from_binary(add, dest, lhs, zero));
                                    let (mut this, tmp) = this.alloc_reg();
                                    let arg = TypedArg::new_reg(tmp);
                                    this.emit(Instruction::from_binary(bn, tmp, lhs, one));
                                    this.store_resolved(resolved, place, tmp, arg);
                                }
                            }
                        });
                    }
                    ExprNode::Parenthesized(expr) => this.lower_expr_into(expr, dest),
                    ExprNode::ArrayIndex(place) => {
                        this.load_chained_index(dest, place);
                    }
                    ExprNode::InArray(array, test) => {
                        let (lhs, tyl) = if array.1.is_empty() {
                            // Elide copies
                            TypedPlace::new_var(this, &array.0).into_place()
                        } else {
                            // Copy to-be-tested array into a register.
                            this.resolve_array_place(dest, array, |this, arg, ty, range| {
                                let (start, end) = range;
                                let instr = Instruction::IndexA { dest, arg, start, end, ty };
                                this.emit(instr);
                            });
                            TypedPlace::new_reg(dest).into_place()
                        };

                        if let [test] = test.as_slice() {
                            // One-dimensional test.
                            let (mut this, test) = this.lower_expr(test);
                            let (rhs, tyr) = test.into_arg();

                            this.emit(Instruction::In { dest, lhs, rhs, tyr, tyl });
                        } else {
                            // Lower multi-dimensional test
                            let (arg, ty) = (lhs, tyl);
                            let (mut this, range) = this.alloc_reg_range(RtType::Scalar, test);
                            let (start, end) = range;
                            this.emit(Instruction::InA { dest, arg, start, end, ty });
                        }
                    }
                    &ExprNode::FunctionCall(name, ref args) => {
                        if this.is_local_name(name) {
                            this.fail_namespace(LoweringError::NonFunctionCall(
                                name.literal.to_string(),
                            ));
                        }
                        let name = this.symbols.get_user_fun(name);
                        let range = this.gen_call_convention(RtType::Any, args);
                        let (start, end) = range.as_range();
                        this.emit(Instruction::UserCall { dest, start, end, name });
                        this.regs.free_many(range);
                    }
                    &ExprNode::BuiltinCall(fun, ref args) => {
                        // Bypasses regular variable look-ups on type-info funs.
                        let (mut this, (start, end)) = this.alloc_reg_range(fun, args);
                        this.emit(Instruction::IntrinsicCall { dest, start, end, fun });
                    }
                    &ExprNode::PlacingCall(fun, ref args, ref place) => {
                        this.lower_placing_call(fun, dest, args, place);
                    }
                    ExprNode::IndirectCall(var, args) => {
                        let range = this.gen_call_convention(RtType::Any, args);
                        let (start, end) = range.as_range();
                        let (name, ty) = TypedPlace::new_var(this, var).into_arg();
                        this.emit(Instruction::IndirectCall { dest, start, end, name, ty });
                        this.regs.free_many(range);
                    }
                    &ExprNode::SpawnUserFunction(name, ref args) => {
                        this.lower_spawn(name, args, |start, end, name| {
                            Instruction::SpawnUserTask { dest, start, end, name }
                        });
                    }
                    ExprNode::JoinTask(id) => {
                        let (mut this, id) = this.lower_expr(id);
                        let (arg, ty) = id.into_arg();
                        this.emit(Instruction::JoinTask { dest, arg, ty });
                    }
                    ExprNode::Yield => {
                        this.emit(Instruction::Yield { dest });
                    }
                    ExprNode::Getline(Getline::FromInput(place)) => {
                        this.emit_getline(dest, place.as_ref(), |lhs, tyl| {
                            Instruction::GetlineInput { dest, lhs, tyl }
                        });
                    }
                    ExprNode::Getline(Getline::FromFile(place, file)) => {
                        this.lower_expr_into(file, dest);
                        let (rhs, tyr) = TypedArg::new_reg(dest).into_arg();
                        let instr =
                            |lhs, tyl| Instruction::GetlineFile { dest, lhs, rhs, tyl, tyr };
                        this.emit_getline(dest, place.as_ref(), instr);
                    }
                    ExprNode::Getline(Getline::PipeOut(place, pipe)) => {
                        this.lower_expr_into(pipe, dest);
                        let (rhs, tyr) = TypedArg::new_reg(dest).into_arg();
                        let instr =
                            |lhs, tyl| Instruction::GetlinePipe { dest, lhs, rhs, tyl, tyr };
                        this.emit_getline(dest, place.as_ref(), instr);
                    }
                    ExprNode::Getline(Getline::CoprocessOut(place, coprocess)) => {
                        this.lower_expr_into(coprocess, dest);
                        let (rhs, tyr) = TypedArg::new_reg(dest).into_arg();
                        let instr =
                            |lhs, tyl| Instruction::GetlineCoproc { dest, lhs, rhs, tyl, tyr };
                        this.emit_getline(dest, place.as_ref(), instr);
                    }
                }
            }
        }
    }

    /// Resolves a place and allows performing multiple operations on it.
    /// Mostly, useful for places whose resolving has side-effects, like
    /// `array[f(x)] += 1`, which would otherwise evaluate `f(x)` twice.
    fn with_resolved_place<T>(
        &mut self,
        place: &Place,
        f: impl FnOnce(&mut Self, ResolvedPlace) -> T,
    ) -> T {
        match place {
            Place::Record(expr) => {
                let (mut this, reg) = self.alloc_reg();
                this.lower_expr_into(expr, reg);
                f(&mut this, ResolvedPlace::Record(reg))
            }
            Place::Variable(_) => f(self, ResolvedPlace::Variable),
            Place::Array(place) => self.load_array_place(place, |this, arg, ty, range| {
                f(this, ResolvedPlace::Index { arg, ty, range })
            }),
        }
    }

    /// Loads the current value of an already-resolved place into `dest`.
    fn load_resolved(&mut self, resolved: ResolvedPlace, place: &Place, dest: Reg) -> TypedPlace {
        match resolved {
            ResolvedPlace::Record(reg) => {
                let (arg, ty) = TypedArg::new_reg(reg).into_arg();
                self.emit(Instruction::LoadF { dest, arg, ty });
                TypedPlace::new_reg(dest)
            }
            ResolvedPlace::Variable => self.load_place(dest, place),
            ResolvedPlace::Index { arg, ty, range: (start, end) } => {
                self.emit(Instruction::IndexS { dest, arg, ty, start, end });
                TypedPlace::new_reg(dest)
            }
        }
    }

    /// Stores `src` into an already-resolved place.
    fn store_resolved(&mut self, resolved: ResolvedPlace, place: &Place, dest: Reg, src: TypedArg) {
        match resolved {
            ResolvedPlace::Record(reg) => {
                let (arg, ty) = src.into_arg();
                let (src, tys) = TypedArg::new_reg(reg).into_arg();
                self.emit(Instruction::StoreF { dest, src, tys, arg, ty });
            }
            ResolvedPlace::Variable => self.store_place(place, dest, src),
            ResolvedPlace::Index { arg: lhs, ty: tyl, range: (start, end) } => {
                let (rhs, tyr) = src.into_arg();
                self.emit(Instruction::Insert { dest, lhs, rhs, start, end, tyl, tyr });
            }
        }
    }

    fn load_place(&mut self, dest: Reg, place: &Place) -> TypedPlace {
        match place {
            Place::Record(expr) => {
                self.lower_expr_into(expr, dest);
                let (arg, ty) = TypedArg::new_reg(dest).into_arg();
                self.emit(Instruction::LoadF { dest, arg, ty });
                TypedPlace::new_reg(dest)
            }
            Place::Variable(var) => TypedPlace::new_var(self, var),
            Place::Array(place) => self.load_chained_index(dest, place),
        }
    }

    fn store_place(&mut self, place: &Place, dest: Reg, src: TypedArg) {
        let (arg, ty) = src.into_arg();
        match place {
            Place::Record(expr) => {
                let (mut this, rec) = self.lower_expr(expr);
                let (src, tys) = rec.into_arg();
                this.emit(Instruction::StoreF { dest, src, tys, arg, ty });
            }
            &Place::Variable(Variable::User(ident)) => {
                let t_arg = TypedPlace::new_user(self, ident);
                let (var, ty_place) = t_arg.into_place();

                match ty_place {
                    PlaceTy::Reg => {
                        // SAFETY: `TypedPlace::new_user` pairs `PlaceTy::Reg` only with `reg`.
                        let var_reg = unsafe { var.reg };
                        self.emit(Instruction::CopyP { dest: var_reg, arg, ty });
                        if var_reg != dest {
                            let (arg, ty) = TypedArg::new_reg(var_reg).into_arg();
                            self.emit(Instruction::CopyP { dest, arg, ty });
                        }
                    }
                    PlaceTy::UserVal | PlaceTy::BtInVal => {
                        self.emit(Instruction::StoreS { dest, ty_place, var, arg, ty });
                    }
                }
            }
            Place::Variable(var) => {
                let (var, ty_place) = TypedPlace::new_var(self, var).into_place();
                self.emit(Instruction::StoreS { dest, ty_place, var, arg, ty });
            }
            Place::Array(place) => {
                self.load_array_place(place, |this, lhs, tyl, (start, end)| {
                    let (rhs, tyr) = (arg, ty);
                    this.emit(Instruction::Insert { dest, lhs, rhs, start, end, tyl, tyr });
                });
            }
        }
    }

    /// Emits `dest = ForInKeys(array)` for `for (k in array)`. A subscripted array,
    /// as in `for (k in a[1])`, is first loaded into `dest`, as an array of arrays.
    fn lower_for_in_keys(&mut self, array @ ArrayPlace(var, indices): &ArrayPlace, dest: Reg) {
        if indices.is_empty() {
            let (arg, ty) = TypedPlace::new_var(self, var).into_place();
            self.emit(Instruction::ForInKeys { dest, arg, ty });
        } else {
            self.resolve_array_place(dest, array, |this, arg, ty, (start, end)| {
                this.emit(Instruction::IndexA { dest, arg, start, end, ty });
            });
            let (arg, ty) = TypedPlace::new_reg(dest).into_place();
            self.emit(Instruction::ForInKeys { dest, arg, ty });
        }
    }

    fn load_chained_index(&mut self, dest: Reg, place: &ArrayPlace) -> TypedPlace {
        self.resolve_array_place(dest, place, |this, arg, ty, (start, end)| {
            this.emit(Instruction::IndexS { dest, arg, start, end, ty });
        });
        TypedPlace::new_reg(dest)
    }

    /// Mainly equivalent to [`Self::load_array_place`], but reuses a scratch
    /// register `dest`.
    fn resolve_array_place<T>(
        &mut self,
        dest: Reg,
        ArrayPlace(var, indices): &ArrayPlace,
        f: impl FnOnce(&mut Self, Arg, PlaceTy, (Reg, Reg)) -> T,
    ) -> T {
        let (mut arg, mut ty) = TypedPlace::new_var(self, var).into_place();
        let (last, indices) = indices.split_last().unwrap();

        // This is an empty loop for non array-of-arrays.
        for index in indices {
            let (mut this, (start, end)) = self.alloc_reg_range(RtType::Scalar, index);
            this.emit(Instruction::IndexA { dest, arg, start, end, ty });
            (arg, ty) = TypedPlace::new_reg(dest).into_place();
        }
        let (mut this, range) = self.alloc_reg_range(RtType::Scalar, last);
        f(&mut this, arg, ty, range)
    }

    /// Directly loads simple arrays, and allocates a register to load arrays
    /// of arrays.
    fn load_array_place<T>(
        &mut self,
        place @ ArrayPlace(var, indices): &ArrayPlace,
        f: impl FnOnce(&mut Self, Arg, PlaceTy, (Reg, Reg)) -> T,
    ) -> T {
        if let [index] = &indices[..] {
            let (arg, ty) = TypedPlace::new_var(self, var).into_place();
            let (mut this, range) = self.alloc_reg_range(RtType::Scalar, index);
            return f(&mut this, arg, ty, range);
        }
        let (mut this, tmp) = self.alloc_reg();
        this.resolve_array_place(tmp, place, f)
    }

    fn lower_binop_general(&mut self, op: BinaryOperator, lhs: &Expr, rhs: &Expr, dest: Reg) {
        let needs_copy = matches!(lhs, Expr::Leaf(Atom::Variable(_), _)) && may_clobber_vars(rhs);
        let (mut this, lhs) = self.lower_expr_stable(lhs, needs_copy);
        let (mut this, rhs) = this.lower_expr(rhs);
        this.emit(Instruction::from_binary(op, dest, lhs, rhs));
    }

    fn lower_and_into(&mut self, lhs: &Expr, rhs: &Expr, dest: Reg) {
        let (if_label, ()) = self.emit_branch(lhs, |this| {
            let (mut this, rhs_reg) = this.alloc_reg();
            this.lower_expr_into(rhs, rhs_reg);
            this.truthify(dest, rhs_reg);
        });
        self.bc.nth(if_label).push_end_label();
        self.emit_jump(|this| {
            let (arg, ty) = TypedArg::new_imm(0).into_arg();
            this.emit(Instruction::CopyP { dest, arg, ty });
        });
    }

    fn lower_or_into(&mut self, lhs: &Expr, rhs: &Expr, dest: Reg) {
        let (if_label, ()) = self.emit_branch(lhs, |this| {
            let (arg, ty) = TypedArg::new_imm(1).into_arg();
            this.emit(Instruction::CopyP { dest, arg, ty });
        });
        self.bc.nth(if_label).push_end_label();
        self.emit_jump(|this| {
            let (mut this, rhs_reg) = this.alloc_reg();
            this.lower_expr_into(rhs, rhs_reg);
            this.truthify(dest, rhs_reg);
        });
    }

    fn lower_cats_into(&mut self, lhs: &Expr, rhs: &Expr, dest: Reg) {
        fn recurse(this: &mut CodeGen, lhs: &Expr, rhs: &Expr, depth: RegWidth) -> LinearRegRange {
            let range = if let Expr::Node(lhs, _) = lhs
                && let ExprNode::BinaryOperation(BinaryOperator::Concat, lhs, rhs) = lhs.as_ref()
            {
                recurse(this, lhs, rhs, depth + 1)
            } else {
                let range = this.regs.alloc_many(depth + 2); // Accounts for `lhs` and `rhs`.
                this.lower_expr_into(lhs, range.as_range().0);
                range
            };
            let dest = Reg((range.as_range().1.0 - 1) - depth);
            this.lower_expr_into(rhs, dest);
            range
        }

        if let Expr::Node(cat, _) = lhs
            && let ExprNode::BinaryOperation(BinaryOperator::Concat, _, _) = cat.as_ref()
        {
            let range = recurse(self, lhs, rhs, 0);
            let (start, end) = range.as_range();

            self.emit(Instruction::ConcatMany { dest, start, end });
            self.regs.free_many(range);
        } else {
            self.lower_binop_general(BinaryOperator::Concat, lhs, rhs, dest);
        }
    }

    fn lower_placing_call(
        &mut self,
        fun: PlacingFunction,
        dest: Reg,
        args: &[Expr],
        place: &Place,
    ) {
        let (mut this, (start, end)) = self.alloc_reg_range(fun, args);
        match place {
            Place::Record(Expr::Leaf(Atom::Integer(0), _)) => {
                this.emit(Instruction::IntrinsicCall { dest, start, end, fun: fun.into() });
            }
            // Variable fast path.
            Place::Variable(var) => {
                let (place, ty) = TypedPlace::new_var(&mut this, var).into_place();
                this.emit(Instruction::PlacingCall { dest, start, end, place, ty, fun });
            }
            // General path (explicit record fields, array places). it's a
            // multi-instruction process we need to branch not to clobber data.
            _ => this.with_resolved_place(place, |this, resolved| {
                let (mut this, tmp) = this.alloc_reg();
                let src = TypedPlace::new_reg(tmp);
                let (place_arg, ty) = src.into_place();

                if let ResolvedPlace::Record(reg) = resolved {
                    let (arg, ty) = TypedArg::new_reg(reg).into_arg();
                    this.emit(Instruction::TouchF { dest: tmp, arg, ty });
                } else {
                    this.load_resolved(resolved, place, tmp);
                }
                this.emit(Instruction::PlacingCall { dest, start, end, place: place_arg, ty, fun });

                // Branch on `retval > 0`.
                let (mut this, changed) = this.alloc_reg();
                let (lhs, tyl) = TypedArg::new_reg(dest).into_arg();
                let (rhs, tyr) = TypedArg::new_imm(0).into_arg();
                this.emit(Instruction::Gt { dest: changed, lhs, rhs, tyl, tyr });

                this.emit_branch_reg(changed, |this| {
                    this.store_resolved(resolved, place, tmp, src.into());
                });
            }),
        }
    }

    /// Coerce `src` to an integer truth value (0 or 1), as gawk does via `mkbool()`.
    fn truthify(&mut self, dest: Reg, src: Reg) {
        let (arg, ty) = TypedArg::new_reg(src).into_arg();
        self.emit(Instruction::Negation { dest, arg, ty });

        let (arg, ty) = TypedArg::new_reg(dest).into_arg();
        self.emit(Instruction::Negation { dest, arg, ty });
    }

    fn emit_branch_reg<T>(
        &mut self,
        condition: Reg,
        cb: impl FnOnce(&mut Self) -> T,
    ) -> (Label, T) {
        let then_label = self.following_instr(1);
        let if_label = self.emit(Instruction::br(condition, then_label));
        let res = cb(self);
        let next = self.following_instr(0);
        self.bc.nth(if_label).set_label(next);
        (if_label, res)
    }

    fn emit_branch<T>(
        &mut self,
        condition_expr: &Expr,
        cb: impl FnOnce(&mut Self) -> T,
    ) -> (Label, T) {
        let (mut this, condition) = self.alloc_reg();
        this.lower_expr_into(condition_expr, condition);
        this.emit_branch_reg(condition, cb)
    }

    fn emit_branch_reg_unless<T>(
        &mut self,
        condition: Reg,
        cb: impl FnOnce(&mut Self) -> T,
    ) -> (Label, T) {
        let else_label = self.following_instr(1);
        let if_label =
            self.emit(Instruction::Branch { then_label: Label(0), else_label, condition });
        let res = cb(self);
        let next = self.following_instr(0);
        self.bc.nth(if_label).set_then_label(next);
        (if_label, res)
    }

    fn emit_jump<T>(&mut self, cb: impl FnOnce(&mut Self) -> T) -> T {
        let label = self.emit(Instruction::Jump { to: Label(0) });
        let res = cb(self);
        let next = self.following_instr(0);
        self.bc.nth(label).set_label(next);
        res
    }

    /// Allocates a register range for `args`, returning a guard that frees it
    /// when dropped, alongside the range itself. The guard derefs to `Self`,
    /// so `let (mut this, range) = ..;` keeps lowering.
    fn alloc_reg_range(
        &mut self,
        typeck: impl CallConv,
        args: &[Expr],
    ) -> (impl DerefMut<Target = Self>, (Reg, Reg)) {
        let range = self.gen_reg_range(typeck, args);
        let rg = range.as_range();
        (Scope::new(self, move |this| this.regs.free_many(range)), rg)
    }

    fn gen_reg_range(&mut self, typeck: impl CallConv, args: &[Expr]) -> LinearRegRange {
        self.alloc_reg_range_patched::<false, _>(typeck, args, |_| {})
            .0
    }

    fn gen_call_convention(&mut self, typeck: impl CallConv, args: &[Expr]) -> LinearRegRange {
        self.alloc_reg_range_patched::<true, _>(typeck, args, |_| {})
            .0
    }

    fn alloc_reg_range_patched<const TOP_OF_STACK: bool, T>(
        &mut self,
        typeck: impl CallConv,
        args: &[Expr],
        extra: impl FnOnce(&mut CodeGen) -> T,
    ) -> (LinearRegRange, T) {
        // TODO: Nicer error reporting.
        let args_len = RegWidth::try_from(args.len()).expect("too many call args");

        let range = if TOP_OF_STACK {
            self.regs.alloc_many_top(args_len)
        } else {
            self.regs.alloc_many(args_len)
        };
        let (call_start, _) = range.as_range();

        let ret = self.regs.clone().scope(self, |this| {
            for ((i, arg), rt_ty) in args.iter().enumerate().zip(typeck.convention(args_len)) {
                let dest = Reg(call_start.0 + i as RegWidth);
                // Bypass Copy instruction for variables here, so we do not get
                // scalar context shenanigans in the VM.
                if let Expr::Leaf(Atom::Variable(var), _) = arg {
                    let instr = match rt_ty {
                        RtType::Scalar | RtType::Regex => {
                            let (arg, ty) = TypedPlace::new_var(this, var).into_arg();
                            Instruction::CopyS { dest, arg, ty }
                        }
                        RtType::Array => {
                            let (arg, ty) = TypedPlace::new_var(this, var).into_place();
                            Instruction::CopyA { dest, arg, ty }
                        }
                        RtType::Any => {
                            let (arg, ty) = TypedPlace::new_var(this, var).into_arg();
                            Instruction::CopyP { dest, arg, ty }
                        }
                    };
                    this.emit(instr);
                } else if let (RtType::Regex, Expr::Leaf(Atom::Regex(r), _)) = (rt_ty, arg) {
                    let (arg, ty) = TypedArg::new_cnt(this, Value::new_regex_ref(*r)).into_arg();
                    this.emit(Instruction::CopyS { dest, arg, ty });
                } else {
                    this.lower_expr_into(arg, dest);
                }
            }
            extra(this)
        });

        (range, ret)
    }

    fn lower_spawn(
        &mut self,
        name: Identifier,
        args: &[Expr],
        instr: impl FnOnce(Reg, Reg, UserNonLocal) -> Instruction,
    ) {
        if self.is_local_name(name) {
            self.fail_namespace(LoweringError::NonFunctionCall(name.literal.to_string()));
        }
        self.bc.needs_concurrency = true;
        let name = self.symbols.get_user_fun(name);
        let range = self.gen_call_convention(RtType::Any, args);
        let (start, end) = range.as_range();
        self.emit(instr(start, end, name));
        self.regs.free_many(range);
    }

    fn emit_getline(
        &mut self,
        dest: Reg,
        target: Option<&GetlineTarget>,
        f: impl FnOnce(Arg, PlaceTy) -> Instruction,
    ) {
        // fast path; the VM never writes on EOF
        if let Some(GetlineTarget { place: Place::Variable(var), .. }) = target {
            let (arg, ty) = TypedPlace::new_var(self, var).into_place();
            self.emit(f(arg, ty));
            return;
        }

        let record = Place::Record(Expr::Leaf(
            Atom::Integer(0),
            self.current_metadata.unwrap_or_default(),
        ));
        let place = target.map_or(&record, |target| &target.place);

        // gawk evaluates the place eagerly, so even if getline hits EOF, side
        // effects still trigger. We do this by using `ResolvedPlace` and
        // branching on `dest`.
        self.with_resolved_place(place, |this, resolved| {
            let (mut this, read) = this.alloc_reg();
            let (arg, ty) = TypedPlace::new_reg(read).into_place();

            // BUG(gawk): `getline $1++` stores the old value plus one instead of
            // the record, and aborts if the old value was a number.
            if let Some(op) = target.and_then(|target| target.step) {
                let (mut this, old) = this.alloc_reg();
                let lhs = this.load_resolved(resolved, place, old).into();
                this.emit(f(arg, ty));
                let one = TypedArg::new_imm(1);
                this.emit(Instruction::from_binary(
                    unary_place_to_binop(op),
                    old,
                    lhs,
                    one,
                ));
                this.store_resolved(resolved, place, old, TypedArg::new_reg(old));
                return;
            }
            this.emit(f(arg, ty));

            let (mut this, did_read) = this.alloc_reg();
            let (lhs, tyl) = TypedArg::new_reg(dest).into_arg();
            let (rhs, tyr) = TypedArg::new_imm(0).into_arg();
            this.emit(Instruction::Gt { dest: did_read, lhs, rhs, tyl, tyr });

            this.emit_branch_reg(did_read, |this| {
                this.store_resolved(resolved, place, read, TypedArg::new_reg(read));
            });
        });
    }

    fn register_const(&mut self, value: Value<'a>) -> ConstNonLocal {
        let nl = ConstNonLocal(self.consts.0.len() as IxWidth);
        self.consts.0.push(value);
        nl
    }

    fn following_instr(&self, nth: IxWidth) -> Label {
        Label(self.bc.len() + nth)
    }

    pub fn bytecode(&mut self) -> Bytecode<'a> {
        replace(&mut self.bc, Bytecode::with_capacity_in(0, self.arena))
    }

    /// Sets the current metadata until the returned guard is dropped.
    fn with_metadata(&mut self, metadata: MetaId) -> impl DerefMut<Target = Self> {
        let old = self.current_metadata.replace(metadata);
        Scope::new(self, move |this| this.current_metadata = old)
    }

    /// Momentarily overrides [`Self::break_exits`], so each `break` statement for the loop is
    /// recorded. Once this is dropped, they are patched to jump to the latest instruction.
    fn with_break(&mut self) -> impl DerefMut<Target = Self> {
        let prev = self.break_exits.replace(SmallVec::new());
        Scope::new(self, move |this| {
            let end = this.following_instr(0);
            if let Some(exits) = this.break_exits.take() {
                for jump in exits {
                    this.bc.nth(jump).set_label(end);
                }
            }
            this.break_exits = prev;
        })
    }

    /// Momentarily overrides [`Self::continue_label`], where continue
    /// statements jump, for the duration of the returned guard.
    fn with_continue_label(&mut self, label: Label) -> impl DerefMut<Target = Self> {
        let prev = self.continue_label.replace(label);
        Scope::new(self, move |this| this.continue_label = prev)
    }

    fn get_local_arg(&self, sym: UserNonLocal) -> Option<Reg> {
        self.local_args
            .iter()
            .enumerate()
            .find_map(|(i, &nl)| (nl == sym).then_some(Reg(i as RegWidth)))
    }

    /// Allocates a register that is freed when the returned self guard is dropped.
    pub fn alloc_reg(&mut self) -> (impl DerefMut<Target = Self>, Reg) {
        let reg = self.regs.alloc();
        let id = *reg;
        (Scope::new(self, move |this| this.regs.free(reg)), id)
    }

    /// Allocates `N` contiguous registers that are freed when the returned self guard is dropped.
    fn alloc_regs<const N: usize>(&mut self) -> (impl DerefMut<Target = Self>, [Reg; N]) {
        let range = self.regs.alloc_many(N as RegWidth);
        let (start, _) = range.as_range();
        let regs = array::from_fn(|i| Reg(start.0 + i as RegWidth));
        (
            Scope::new(self, move |this| this.regs.free_many(range)),
            regs,
        )
    }
}

impl<'a> Bytecode<'a> {
    fn with_capacity_in(cap: usize, arena: &'a Bump) -> Self {
        Self {
            code: Vec::with_capacity_in(cap, arena),
            metadata: StdVec::with_capacity(cap),
            begin_label: Label(0),
            begin_file_label: Label(0),
            end_file_label: Label(0),
            end_label: Label(0),
            rules_label: Label(0),
            rules_end_label: Label(0),
            funs_label: Label(0),
            needs_concurrency: false,
        }
    }

    pub(crate) fn len(&self) -> IxWidth {
        self.code.len() as IxWidth
    }

    fn nth(&mut self, label: Label) -> &mut Instruction {
        &mut self.code[label.0 as usize]
    }

    pub const fn begin_code(&self) -> CodeRange {
        CodeRange(self.begin_label.0..self.begin_file_label.0)
    }

    pub const fn begin_file_code(&self) -> CodeRange {
        CodeRange(self.begin_file_label.0..self.end_file_label.0)
    }

    pub const fn end_file_code(&self) -> CodeRange {
        CodeRange(self.end_file_label.0..self.end_label.0)
    }

    pub const fn end_code(&self) -> CodeRange {
        CodeRange(self.end_label.0..self.rules_label.0)
    }

    /// Runs the rules on a single record.
    pub const fn rules_code(&self) -> CodeRange {
        CodeRange(self.rules_label.0..self.rules_end_label.0)
    }

    /// Runs the rules on every record left in the current input.
    pub fn rules_loop_code(&self) -> CodeRange {
        CodeRange(self.rules_label.0..self.len())
    }

    pub const fn funs_code(&self) -> CodeRange {
        CodeRange(self.funs_label.0..self.begin_label.0)
    }
}

impl Instruction {
    pub(super) const fn from_unary(op: UnaryOperator, dest: Reg, arg: TypedArg) -> Self {
        let (arg, ty) = arg.into_arg();
        match op {
            UnaryOperator::Record => Self::LoadF { dest, arg, ty },
            UnaryOperator::Negation => Self::Negation { dest, arg, ty },
            UnaryOperator::ToInt => Self::ToInt { dest, arg, ty },
            UnaryOperator::Negative => Self::Negative { dest, arg, ty },
        }
    }

    pub(super) fn from_binary(op: BinaryOperator, dest: Reg, lhs: TypedArg, rhs: TypedArg) -> Self {
        let ((lhs, tyl), (rhs, tyr)) = (lhs.into_arg(), rhs.into_arg());
        match op {
            BinaryOperator::Concat => Self::Concat { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Eq => Self::Eq { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::NEq => Self::NEq { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Gt => Self::Gt { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Lt => Self::Lt { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::LtE => Self::LtE { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::GtE => Self::GtE { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::And | BinaryOperator::Or => {
                unreachable!("&& and || are lowered with branches")
            }
            BinaryOperator::Matches => Self::Matches { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::MatchesNot => Self::MatchesNot { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Add => Self::Add { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Subtract => Self::Subtract { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Multiply => Self::Multiply { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Divide => Self::Divide { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Raise => Self::Raise { dest, lhs, rhs, tyl, tyr },
            BinaryOperator::Modulo => Self::Modulo { dest, lhs, rhs, tyl, tyr },
        }
    }
}

const fn lower_assign_ops(op: BinaryPlaceOperator) -> Option<BinaryOperator> {
    match op {
        BinaryPlaceOperator::Assignment => None,
        BinaryPlaceOperator::AddAssign => Some(BinaryOperator::Add),
        BinaryPlaceOperator::SubAssign => Some(BinaryOperator::Subtract),
        BinaryPlaceOperator::MulAssign => Some(BinaryOperator::Multiply),
        BinaryPlaceOperator::DivAssign => Some(BinaryOperator::Divide),
        BinaryPlaceOperator::PowAssign => Some(BinaryOperator::Raise),
        BinaryPlaceOperator::ModAssign => Some(BinaryOperator::Modulo),
    }
}

const fn unary_place_to_binop(op: UnaryPlaceOperator) -> BinaryOperator {
    match op {
        UnaryPlaceOperator::IncrementL | UnaryPlaceOperator::IncrementR => BinaryOperator::Add,
        UnaryPlaceOperator::DecrementL | UnaryPlaceOperator::DecrementR => BinaryOperator::Subtract,
    }
}

impl Display for Bytecode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let n = self.code.len().checked_ilog10().unwrap_or(0) as usize + 1;

        writeln!(f, "Bytecode: {{")?;
        for (i, e) in self.code.iter().enumerate() {
            write!(f, "{i:0n$}: {e}")?;
        }
        write!(f, "}}")
    }
}

/// [`DropGuard`] shim so we don't have to double-derefence, only removes syntactic noise.
#[repr(transparent)]
#[must_use = "dropping the guard immediately cleans up"]
struct Scope<'s, T, F: FnOnce(&'s mut T)>(DropGuard<&'s mut T, F>);

impl<'s, T, F: FnOnce(&'s mut T)> Scope<'s, T, F> {
    fn new(inner: &'s mut T, clean_up: F) -> Self {
        Self(DropGuard::new(inner, clean_up))
    }
}

impl<'s, T, F: FnOnce(&'s mut T)> Deref for Scope<'s, T, F> {
    type Target = T;

    fn deref(&self) -> &T {
        *self.0
    }
}

impl<'s, T, F: FnOnce(&'s mut T)> DerefMut for Scope<'s, T, F> {
    fn deref_mut(&mut self) -> &mut T {
        *self.0
    }
}

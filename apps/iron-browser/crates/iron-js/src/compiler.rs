//! Compiler: [`crate::ast::Program`] in, [`crate::bytecode::Chunk`] out.
//!
//! Each function call creates one environment; block scopes do not. Names are
//! therefore resolved to `(hops, slot)`: `hops` counts function boundaries
//! between the use and the declaration, and `slot` is the position inside that
//! function's environment. A name found nowhere becomes a global.
//!
//! Short-circuiting operators compile to jumps instead of instructions that
//! would force both sides to run: `a && b` evaluates `b` only when `a` is
//! truthy, and the value of the expression stays on the stack.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;

use alloc::vec::Vec;

use crate::JsError;
use crate::ast::*;
use crate::bytecode::{Chunk, FunctionProto, Op};

struct Scope {
    names: Vec<(String, u16)>,
    /// Names declared with `let`/`const` here: they start in the TDZ.
    lets: Vec<String>,
    is_function: bool,
    /// This scope is backed by a real environment at run time.
    is_env: bool,
}

struct LoopContext {
    label: Option<String>,
    breaks: Vec<usize>,
    continues: Vec<usize>,
    continue_target: Option<usize>,
    is_loop: bool,
    /// Iteration environments already active outside this loop.
    env_layers: u16,
    /// Whether this loop owns an iteration environment of its own.
    own_env: bool,
    /// `finally` blocks (and handlers) active when the loop was entered.
    finalizer_depth: usize,
    handler_depth: usize,
}

enum Resolved {
    Local(u16),
    Outer(u16, u16),
    Global,
}

pub struct Compiler {
    scopes: Vec<Scope>,
    loops: Vec<LoopContext>,
    /// Bodies of the `finally` blocks that are being compiled.
    finalizers: Vec<Vec<Stmt>>,
    /// Number of exception handlers registered by the code being compiled.
    handler_depth: usize,
    chunk: Chunk,
    /// Slots used by the function being compiled, parameters included.
    slot_count: u16,
    /// Counter for compiler-generated temporaries.
    temp_counter: u16,
    /// Slot holding the completion value of the script, if it has one.
    program_result: Option<u16>,
    /// Label of the loop about to be compiled (`out: for (…)`).
    pending_label: Option<String>,
    /// Whether this code runs in strict mode.
    strict: bool,
    /// Iteration environments currently active in this function.
    env_layers: u16,
    /// Slots of this function that hold `let`/`const` bindings.
    let_slots: Vec<u16>,
    /// Script-level `let`/`const` names (they live as globals, in the TDZ).
    program_lets: Vec<String>,
    /// A module's imported bindings, read from their exporter at each use.
    imports: BTreeMap<String, (usize, Option<String>)>,
}

impl Compiler {
    pub fn new() -> Compiler {
        Compiler {
            imports: BTreeMap::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            finalizers: Vec::new(),
            handler_depth: 0,
            chunk: Chunk::default(),
            slot_count: 0,
            temp_counter: 0,
            program_result: None,
            pending_label: None,
            strict: false,
            env_layers: 0,
            let_slots: Vec::new(),
            program_lets: Vec::new(),
        }
    }

    /// Compile a whole script. The script body is a function of its own.
    /// A script whose value is the module's factory function.
    pub fn compile_module(module: crate::parser::Module) -> Result<Chunk, JsError> {
        let program = Program {
            body: alloc::vec![Stmt::Expr(Expr::Function(Box::new(module.function)))],
        };
        Compiler::compile_with(&program, module.imports)
    }

    pub fn compile_program(program: &Program) -> Result<Chunk, JsError> {
        Compiler::compile_with(program, BTreeMap::new())
    }

    fn compile_with(
        program: &Program,
        imports: BTreeMap<String, (usize, Option<String>)>,
    ) -> Result<Chunk, JsError> {
        let mut compiler = Compiler::new();
        compiler.imports = imports;
        compiler.scopes.push(Scope {
            names: Vec::new(),
            lets: Vec::new(),
            is_function: true,
            is_env: false,
        });
        // Slot 0 is `this`, as in a function: at the top level of a classic
        // script it is the page's `window` (set by the host through
        // `Engine::set_global_this`).
        compiler.declare("this");
        compiler.statements(&program.body)?;
        if let Some(slot) = compiler.program_result {
            compiler.chunk.push(Op::GetLocal(slot));
        } else {
            compiler.chunk.push(Op::Undefined);
        }
        compiler.chunk.push(Op::Return);
        compiler.chunk.n_locals = compiler.slot_count;
        compiler.chunk.let_slots = core::mem::take(&mut compiler.let_slots);
        Ok(compiler.chunk)
    }

    // ------------------------------------------------------------------ scopes

    fn push_block(&mut self) {
        self.scopes.push(Scope {
            names: Vec::new(),
            lets: Vec::new(),
            is_function: false,
            is_env: false,
        });
    }

    /// Declare a `let`/`const` binding: its slot starts uninitialised.
    fn declare_let(&mut self, name: &str) -> u16 {
        let slot = self.declare(name);
        if let Some(scope) = self.scopes.last_mut()
            && !scope.lets.iter().any(|existing| existing == name)
        {
            scope.lets.push(String::from(name));
        }
        if !self.let_slots.contains(&slot) {
            self.let_slots.push(slot);
        }
        slot
    }

    /// `var` is function-scoped: declare every declaration in nested blocks
    /// before compiling statements, so a closure compiled earlier still sees
    /// the slot. Nested functions and classes are separate scopes.
    fn hoist_vars(&mut self, body: &[Stmt]) {
        for statement in body {
            self.hoist_vars_stmt(statement);
        }
    }

    fn hoist_vars_stmt(&mut self, statement: &Stmt) {
        match statement {
            Stmt::Var(declaration) if declaration.kind == VarKind::Var => {
                for declarator in &declaration.decls {
                    self.declare_var_pattern(&declarator.pattern);
                }
            }
            // Function and class names too, also inside blocks: a function
            // compiled earlier must not resolve them as globals.
            Stmt::Function(function) => {
                if let Some(name) = &function.name {
                    self.declare_var(name);
                }
            }
            Stmt::Class(class) => {
                if let Some(name) = &class.name {
                    self.declare_var(name);
                }
            }
            Stmt::Block(body) => self.hoist_vars(body),
            Stmt::If {
                consequent,
                alternate,
                ..
            } => {
                self.hoist_vars_stmt(consequent);
                if let Some(alternate) = alternate {
                    self.hoist_vars_stmt(alternate);
                }
            }
            Stmt::For { init, body, .. } => {
                if let Some(ForInit::Var(declaration)) = init
                    && declaration.kind == VarKind::Var
                {
                    for declarator in &declaration.decls {
                        self.declare_var_pattern(&declarator.pattern);
                    }
                }
                self.hoist_vars_stmt(body);
            }
            Stmt::ForInOf { left, body, .. } => {
                if let ForInit::Var(declaration) = left
                    && declaration.kind == VarKind::Var
                {
                    for declarator in &declaration.decls {
                        self.declare_var_pattern(&declarator.pattern);
                    }
                }
                self.hoist_vars_stmt(body);
            }
            Stmt::While { body, .. }
            | Stmt::DoWhile { body, .. }
            | Stmt::Labeled { body, .. }
            | Stmt::With { body, .. } => self.hoist_vars_stmt(body),
            Stmt::Try {
                block,
                handler,
                finalizer,
            } => {
                self.hoist_vars(block);
                if let Some(handler) = handler {
                    self.hoist_vars(&handler.body);
                }
                if let Some(finalizer) = finalizer {
                    self.hoist_vars(finalizer);
                }
            }
            Stmt::Switch { cases, .. } => {
                for case in cases {
                    self.hoist_vars(&case.body);
                }
            }
            _ => {}
        }
    }

    fn declare_var_pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Ident(name) => {
                self.declare_var(name);
            }
            Pattern::Array(elements) => {
                for element in elements.iter().flatten() {
                    self.declare_var_pattern(element);
                }
            }
            Pattern::Object(props) => {
                for prop in props {
                    match prop {
                        ObjectPatternProp::Key { value, .. } => self.declare_var_pattern(value),
                        ObjectPatternProp::Rest(name)
                        | ObjectPatternProp::Shorthand { name, .. } => {
                            self.declare_var(name);
                        }
                    }
                }
            }
            Pattern::Rest(inner) => self.declare_var_pattern(inner),
            Pattern::Default { target, .. } => self.declare_var_pattern(target),
        }
    }

    fn declare_pattern_lets(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Ident(name) => {
                self.declare_let(name);
            }
            Pattern::Array(elements) => {
                for element in elements.iter().flatten() {
                    self.declare_pattern_lets(element);
                }
            }
            Pattern::Object(props) => {
                for prop in props {
                    match prop {
                        ObjectPatternProp::Key { value, .. } => self.declare_pattern_lets(value),
                        ObjectPatternProp::Rest(name) => {
                            self.declare_let(name);
                        }
                        ObjectPatternProp::Shorthand { name, .. } => {
                            self.declare_let(name);
                        }
                    }
                }
            }
            Pattern::Rest(inner) => self.declare_pattern_lets(inner),
            Pattern::Default { target, .. } => self.declare_pattern_lets(target),
        }
    }

    /// Is `name` a block-scoped binding that may still be in the TDZ?
    fn is_let_binding(&self, name: &str) -> bool {
        for scope in self.scopes.iter().rev() {
            if scope.names.iter().any(|(own, _)| own == name) {
                return scope.lets.iter().any(|own| own == name);
            }
        }
        self.program_lets.iter().any(|own| own == name)
    }

    /// A scope the VM backs with a new environment (loop iterations).
    fn push_env_block(&mut self) {
        self.scopes.push(Scope {
            names: Vec::new(),
            lets: Vec::new(),
            is_function: false,
            is_env: true,
        });
    }

    fn push_function(&mut self) {
        self.scopes.push(Scope {
            names: Vec::new(),
            lets: Vec::new(),
            is_function: true,
            is_env: false,
        });
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    /// Declare `name` in the current block, giving it a new slot.
    fn declare(&mut self, name: &str) -> u16 {
        let index = self.scopes.len().saturating_sub(1);
        self.declare_in(index, name)
    }

    fn declare_in(&mut self, index: usize, name: &str) -> u16 {
        // `var` hoisting and the parameter list can name the same variable;
        // it is one slot.
        if let Some((_, slot)) = self.scopes[index].names.iter().find(|(own, _)| own == name) {
            return *slot;
        }
        let slot = self.slot_count;
        self.slot_count += 1;
        self.scopes[index].names.push((String::from(name), slot));
        slot
    }

    /// `var` belongs to the nearest function (or the program), never to a
    /// block such as a `for` head or a nested `{}`.
    fn declare_var(&mut self, name: &str) -> u16 {
        let index = self
            .scopes
            .iter()
            .rposition(|scope| scope.is_function)
            .unwrap_or(0);
        self.declare_in(index, name)
    }

    /// A slot the compiler uses to keep a value across evaluation.
    fn temporary(&mut self) -> u16 {
        self.temp_counter += 1;
        let name = alloc::format!(" $t{}", self.temp_counter);
        self.declare(&name)
    }

    fn resolve(&self, name: &str) -> Resolved {
        let mut hops = 0u16;
        for scope in self.scopes.iter().rev() {
            if let Some((_, slot)) = scope
                .names
                .iter()
                .rev()
                .find(|(existing, _)| existing == name)
            {
                return if hops == 0 {
                    Resolved::Local(*slot)
                } else {
                    Resolved::Outer(hops, *slot)
                };
            }
            if scope.is_function || scope.is_env {
                hops += 1;
            }
        }
        Resolved::Global
    }

    // -------------------------------------------------------------- statements

    /// The right assignment op for the current mode.
    fn set_prop_op(&self) -> Op {
        if self.strict {
            Op::SetPropStrict
        } else {
            Op::SetProp
        }
    }

    fn statements(&mut self, body: &[Stmt]) -> Result<(), JsError> {
        // `var`, `let` and function declarations exist before the first
        // statement: `var` initialised, `let`/`const` in the TDZ.
        for statement in body {
            if let Stmt::Var(declaration) = statement {
                for declarator in &declaration.decls {
                    if declaration.kind == VarKind::Var {
                        // Script-level `var`s are globals, not frame slots.
                        let inside_function = self
                            .scopes
                            .iter()
                            .rposition(|scope| scope.is_function)
                            .unwrap_or(0)
                            > 0;
                        if inside_function && let Pattern::Ident(name) = &declarator.pattern {
                            self.declare_var(name);
                        }
                    } else if self.scopes.len() == 1 {
                        if let Pattern::Ident(name) = &declarator.pattern {
                            let index = self.chunk.string(name);
                            self.chunk.push(Op::GlobalTdz(index));
                            if !self.program_lets.iter().any(|own| own == name) {
                                self.program_lets.push(name.clone());
                            }
                        }
                    } else {
                        self.declare_pattern_lets(&declarator.pattern);
                    }
                }
            }
        }
        for statement in body {
            if matches!(statement, Stmt::Function(_)) {
                self.statement(statement)?;
            }
        }
        for statement in body {
            if matches!(statement, Stmt::Function(_)) {
                continue;
            }
            self.statement(statement)?;
        }
        Ok(())
    }

    fn statement(&mut self, statement: &Stmt) -> Result<(), JsError> {
        match statement {
            Stmt::Empty | Stmt::Debugger => Ok(()),
            Stmt::Block(body) => {
                self.push_block();
                let result = self.statements(body);
                self.pop_scope();
                result
            }
            Stmt::Expr(expr) => {
                self.expression(expr)?;
                if self.scopes.len() == 1 {
                    let slot = match self.program_result {
                        Some(slot) => slot,
                        None => {
                            let slot = self.temporary();
                            self.program_result = Some(slot);
                            slot
                        }
                    };
                    self.chunk.push(Op::SetLocal(slot));
                }
                self.chunk.push(Op::Pop);
                Ok(())
            }
            Stmt::Var(declaration) => self.var_declaration(declaration),
            Stmt::Function(function) => {
                let name = function
                    .name
                    .clone()
                    .ok_or_else(|| JsError::new("anonymous function declaration", 0, 0))?;
                let proto = self.compile_function(function)?;
                let index = self.chunk.function(proto);
                self.chunk.push(Op::MakeClosure(index));
                self.store_binding(&name);
                self.chunk.push(Op::Pop);
                Ok(())
            }
            Stmt::Class(class) => {
                self.expression(&Expr::Class(class.clone()))?;
                if let Some(name) = &class.name {
                    self.store_binding(name)
                }
                self.chunk.push(Op::Pop);
                Ok(())
            }
            Stmt::If {
                test,
                consequent,
                alternate,
            } => {
                self.expression(test)?;
                let to_else = self.chunk.emit_jump(Op::JumpIfFalse(0));
                self.chunk.push(Op::Pop);
                self.statement(consequent)?;
                match alternate {
                    Some(alternate) => {
                        let to_end = self.chunk.emit_jump(Op::Jump(0));
                        self.chunk.patch_jump(to_else);
                        self.chunk.push(Op::Pop);
                        self.statement(alternate)?;
                        self.chunk.patch_jump(to_end);
                    }
                    None => {
                        self.chunk.patch_jump(to_else);
                        self.chunk.push(Op::Pop);
                    }
                }
                Ok(())
            }
            Stmt::While { test, body } => {
                let start = self.chunk.len();
                self.expression(test)?;
                let exit = self.chunk.emit_jump(Op::JumpIfFalse(0));
                self.chunk.push(Op::Pop);
                self.loops.push(LoopContext {
                    label: self.pending_label.take(),
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_target: Some(start),
                    is_loop: true,
                    env_layers: self.env_layers,
                    own_env: false,
                    finalizer_depth: self.finalizers.len(),
                    handler_depth: self.handler_depth,
                });
                self.statement(body)?;
                self.chunk.emit_loop(start);
                self.close_loop(exit, true)
            }
            Stmt::DoWhile { body, test } => {
                let start = self.chunk.len();
                self.loops.push(LoopContext {
                    label: self.pending_label.take(),
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_target: None,
                    is_loop: true,
                    env_layers: self.env_layers,
                    own_env: false,
                    finalizer_depth: self.finalizers.len(),
                    handler_depth: self.handler_depth,
                });
                self.statement(body)?;
                let continue_target = self.chunk.len();
                if let Some(context) = self.loops.last_mut() {
                    context.continue_target = Some(continue_target);
                }
                self.expression(test)?;
                let exit = self.chunk.emit_jump(Op::JumpIfFalse(0));
                self.chunk.push(Op::Pop);
                self.chunk.emit_loop(start);
                self.close_loop(exit, true)
            }
            Stmt::For {
                init,
                test,
                update,
                body,
            } => {
                let let_head = matches!(
                    init,
                    Some(ForInit::Var(declaration))
                        if declaration.kind != VarKind::Var
                            && declaration
                                .decls
                                .iter()
                                .all(|declarator| matches!(declarator.pattern, Pattern::Ident(_)))
                );
                if let_head {
                    return self.for_let_loop(init, test, update, body);
                }
                self.push_block();
                if let Some(init) = init {
                    match init {
                        ForInit::Var(declaration) => self.var_declaration(declaration)?,
                        ForInit::Expr(expr) => {
                            self.expression(expr)?;
                            self.chunk.push(Op::Pop);
                        }
                    }
                }
                let start = self.chunk.len();
                let mut conditional_exit = None;
                if let Some(test) = test {
                    self.expression(test)?;
                    conditional_exit = Some(self.chunk.emit_jump(Op::JumpIfFalse(0)));
                    self.chunk.push(Op::Pop);
                }
                self.loops.push(LoopContext {
                    label: self.pending_label.take(),
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_target: None,
                    is_loop: true,
                    env_layers: self.env_layers,
                    own_env: false,
                    finalizer_depth: self.finalizers.len(),
                    handler_depth: self.handler_depth,
                });
                self.statement(body)?;
                let update_target = self.chunk.len();
                if let Some(context) = self.loops.last_mut() {
                    context.continue_target = Some(update_target);
                }
                if let Some(update) = update {
                    self.expression(update)?;
                    self.chunk.push(Op::Pop);
                }
                self.chunk.emit_loop(start);
                match conditional_exit {
                    Some(exit) => self.close_loop(exit, true)?,
                    None => {
                        // `for (;;)`: `break` jumps to the end.
                        let exit = self.chunk.emit_jump(Op::Jump(0));
                        self.close_loop(exit, false)?;
                    }
                }
                self.pop_scope();
                Ok(())
            }
            Stmt::ForInOf {
                left,
                right,
                of,
                body,
            } => {
                let let_head = matches!(
                    left,
                    ForInit::Var(declaration)
                        if declaration.kind != VarKind::Var
                            && declaration
                                .decls
                                .iter()
                                .all(|declarator| matches!(declarator.pattern, Pattern::Ident(_)))
                );
                if let_head {
                    self.for_in_of_let(left, right, *of, body)
                } else {
                    self.for_in_of(left, right, *of, body)
                }
            }
            Stmt::Return(argument) => {
                if self.scopes.len() == 1 {
                    return Err(JsError::new("return outside a function", 0, 0));
                }
                match argument {
                    Some(argument) => self.expression(argument)?,
                    None => {
                        self.chunk.push(Op::Undefined);
                    }
                }
                self.emit_finalizers(0)?;
                if self.handler_depth > 0 {
                    self.chunk.push(Op::PopHandlers(self.handler_depth as u16));
                }
                self.chunk.push(Op::Return);
                Ok(())
            }
            Stmt::Throw(argument) => {
                self.expression(argument)?;
                self.chunk.push(Op::Throw);
                Ok(())
            }
            Stmt::Break(label) => {
                let index = self.find_loop(label.as_deref(), false)?;
                let finalizer_depth = self.loops[index].finalizer_depth;
                let handler_depth = self.loops[index].handler_depth;
                self.emit_finalizers(finalizer_depth)?;
                let pop = self.handler_depth.saturating_sub(handler_depth);
                if pop > 0 {
                    self.chunk.push(Op::PopHandlers(pop as u16));
                }
                let layers = self.env_layers.saturating_sub(self.loops[index].env_layers);
                for _ in 0..layers {
                    self.chunk.push(Op::LoopExit);
                }
                let position = self.chunk.emit_jump(Op::Jump(0));
                self.loops[index].breaks.push(position);
                Ok(())
            }
            Stmt::Continue(label) => {
                let index = self.find_loop(label.as_deref(), true)?;
                let finalizer_depth = self.loops[index].finalizer_depth;
                let handler_depth = self.loops[index].handler_depth;
                self.emit_finalizers(finalizer_depth)?;
                let pop = self.handler_depth.saturating_sub(handler_depth);
                if pop > 0 {
                    self.chunk.push(Op::PopHandlers(pop as u16));
                }
                let keep = self.loops[index].env_layers + u16::from(self.loops[index].own_env);
                let layers = self.env_layers.saturating_sub(keep);
                for _ in 0..layers {
                    self.chunk.push(Op::LoopExit);
                }
                let position = self.chunk.emit_jump(Op::Jump(0));
                self.loops[index].continues.push(position);
                Ok(())
            }
            Stmt::Try {
                block,
                handler,
                finalizer,
            } => self.try_statement(block, handler, finalizer),
            Stmt::Switch {
                discriminant,
                cases,
            } => self.switch_statement(discriminant, cases),
            Stmt::Labeled { label, body } => {
                let is_loop = matches!(
                    **body,
                    Stmt::For { .. }
                        | Stmt::ForInOf { .. }
                        | Stmt::While { .. }
                        | Stmt::DoWhile { .. }
                );
                if is_loop {
                    self.pending_label = Some(label.clone());
                    return self.statement(body);
                }
                self.loops.push(LoopContext {
                    label: Some(label.clone()),
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_target: None,
                    is_loop: false,
                    env_layers: self.env_layers,
                    own_env: false,
                    finalizer_depth: self.finalizers.len(),
                    handler_depth: self.handler_depth,
                });
                self.statement(body)?;
                let exit = self.chunk.len();
                let context = self.loops.pop().expect("labelled context");
                for position in context.breaks {
                    self.patch_to(position, exit);
                }
                Ok(())
            }
            Stmt::With { object, body } => {
                // The body sees the globals of the object through the ordinary
                // global lookup; a full `with` scope is out of scope here.
                self.expression(object)?;
                self.chunk.push(Op::Pop);
                self.statement(body)
            }
        }
    }

    fn patch_to(&mut self, position: usize, target: usize) {
        let offset = target as i32 - (position as i32 + 1);
        match &mut self.chunk.code[position] {
            Op::Jump(operand)
            | Op::JumpIfFalse(operand)
            | Op::JumpIfTrue(operand)
            | Op::IterNext(_, operand)
            | Op::ForInNext(_, operand) => *operand = offset,
            _ => {}
        }
    }

    /// `for (const x of …)` / `for (let k in …)`: the body runs in a fresh
    /// environment each iteration, so closures keep that iteration's value.
    fn for_in_of_let(
        &mut self,
        left: &ForInit,
        right: &Expr,
        of: bool,
        body: &Stmt,
    ) -> Result<(), JsError> {
        let spec_index = self.chunk.loop_envs.len() as u32;
        self.chunk.loop_envs.push(crate::bytecode::LoopEnv {
            size: 0,
            copy: Vec::new(),
        });
        self.push_env_block();
        self.chunk.push(Op::LoopEnter(spec_index));
        // The iterator state lives in the loop environment and is copied into
        // each iteration, so `IterNext` always finds it in the current frame.
        self.expression(right)?;
        self.chunk
            .push(if of { Op::IterNew } else { Op::ForInKeys });
        let iter = self.temporary();
        self.chunk.push(Op::SetLocal(iter));
        self.chunk.push(Op::Pop);

        let declaration = match left {
            ForInit::Var(declaration) => declaration,
            ForInit::Expr(_) => return Err(JsError::new("invalid for-in declaration", 0, 0)),
        };
        let name = match declaration
            .decls
            .first()
            .map(|declarator| &declarator.pattern)
        {
            Some(Pattern::Ident(name)) => name.clone(),
            _ => return Err(JsError::new("invalid for-in declaration", 0, 0)),
        };
        let slot = self.declare_let(&name);

        self.loops.push(LoopContext {
            label: self.pending_label.take(),
            breaks: Vec::new(),
            continues: Vec::new(),
            continue_target: None,
            is_loop: true,
            env_layers: self.env_layers,
            own_env: true,
            finalizer_depth: self.finalizers.len(),
            handler_depth: self.handler_depth,
        });
        self.env_layers += 1;

        let step = self.chunk.len();
        // Every iteration starts with a copy of the previous one (also right
        // after the first), then takes the next value.
        self.chunk.push(Op::LoopNext(spec_index));
        let done = self.chunk.emit_jump(if of {
            Op::IterNext(iter, 0)
        } else {
            Op::ForInNext(iter, 0)
        });
        self.chunk.push(Op::SetLocal(slot));
        self.chunk.push(Op::Pop);
        self.statement(body)?;
        if let Some(context) = self.loops.last_mut() {
            context.continue_target = Some(step);
        }
        self.chunk.emit_loop(step);

        let exit_label = self.chunk.len();
        self.patch_to(done, exit_label);
        self.chunk.push(Op::LoopExit);
        self.env_layers -= 1;
        let size = self.slot_count;
        if let Some(spec) = self.chunk.loop_envs.get_mut(spec_index as usize) {
            spec.size = size;
            spec.copy = alloc::vec![(slot, slot), (iter, iter)];
        }
        let unreachable = self.chunk.emit_jump(Op::Jump(0));
        self.close_loop(unreachable, false)?;
        self.pop_scope();
        Ok(())
    }

    /// `for (let i = …; …; …)`: each iteration gets its own environment, so
    /// closures created in the body keep that iteration's value.
    fn for_let_loop(
        &mut self,
        init: &Option<ForInit>,
        test: &Option<Expr>,
        update: &Option<Expr>,
        body: &Stmt,
    ) -> Result<(), JsError> {
        let spec_index = self.chunk.loop_envs.len() as u32;
        self.chunk.loop_envs.push(crate::bytecode::LoopEnv {
            size: 0,
            copy: Vec::new(),
        });

        self.push_env_block();
        self.chunk.push(Op::LoopEnter(spec_index));
        if let Some(ForInit::Var(declaration)) = init {
            self.var_declaration(declaration)?;
        }
        let start = self.chunk.len();
        let mut conditional_exit = None;
        if let Some(test) = test {
            self.expression(test)?;
            conditional_exit = Some(self.chunk.emit_jump(Op::JumpIfFalse(0)));
            self.chunk.push(Op::Pop);
        }
        self.loops.push(LoopContext {
            label: self.pending_label.take(),
            breaks: Vec::new(),
            continues: Vec::new(),
            continue_target: None,
            is_loop: true,
            env_layers: self.env_layers,
            own_env: true,
            finalizer_depth: self.finalizers.len(),
            handler_depth: self.handler_depth,
        });
        self.env_layers += 1;
        self.statement(body)?;
        let update_target = self.chunk.len();
        if let Some(context) = self.loops.last_mut() {
            context.continue_target = Some(update_target);
        }
        self.chunk.push(Op::LoopNext(spec_index));
        if let Some(update) = update {
            self.expression(update)?;
            self.chunk.push(Op::Pop);
        }
        self.chunk.emit_loop(start);

        let exit_label = self.chunk.len();
        if let Some(exit) = conditional_exit {
            self.patch_to(exit, exit_label);
        }
        self.chunk.push(Op::LoopExit);
        self.env_layers -= 1;
        let unreachable = self.chunk.emit_jump(Op::Jump(0));
        // The head's variables live in this environment: their slots are the
        // ones the body may look up at hop 0.
        let slots: Vec<u16> = self
            .scopes
            .last()
            .map(|scope| scope.names.iter().map(|(_, slot)| *slot).collect())
            .unwrap_or_default();
        let size = self.slot_count;
        if let Some(spec) = self.chunk.loop_envs.get_mut(spec_index as usize) {
            spec.size = size;
            spec.copy = slots.iter().map(|slot| (*slot, *slot)).collect();
        }
        self.close_loop(unreachable, false)?;
        self.pop_scope();
        Ok(())
    }

    fn close_loop(&mut self, exit: usize, conditional: bool) -> Result<(), JsError> {
        let context = self.loops.pop().expect("loop context");
        let target = self.chunk.len();
        for position in context.breaks {
            self.patch_to(position, target);
        }
        for position in context.continues {
            match context.continue_target {
                Some(continue_target) => self.patch_to(position, continue_target),
                None => return Err(JsError::new("`continue` outside a loop", 0, 0)),
            }
        }
        if conditional {
            self.chunk.patch_jump(exit);
        } else {
            self.patch_to(exit, target);
        }
        Ok(())
    }

    fn find_loop(&self, label: Option<&str>, is_continue: bool) -> Result<usize, JsError> {
        for (index, context) in self.loops.iter().enumerate().rev() {
            match label {
                Some(label) => {
                    if context.label.as_deref() == Some(label) {
                        if is_continue && !context.is_loop {
                            return Err(JsError::new("`continue` needs a loop label", 0, 0));
                        }
                        return Ok(index);
                    }
                }
                None => {
                    // A labelled loop is still the target of a bare jump.
                    if context.is_loop || (!is_continue && context.label.is_none()) {
                        return Ok(index);
                    }
                }
            }
        }
        Err(JsError::new(
            if is_continue {
                "`continue` outside a loop"
            } else {
                "`break` outside a loop"
            },
            0,
            0,
        ))
    }

    /// Store the value on top of the stack into `name`, leaving it there. At
    /// script level the binding is a global, so it outlives the script.
    fn store_binding(&mut self, name: &str) {
        let function_scope = self
            .scopes
            .iter()
            .rposition(|scope| scope.is_function)
            .unwrap_or(0);
        if function_scope == 0 {
            let index = self.chunk.string(name);
            self.chunk.push(Op::DefineGlobal(index));
        } else {
            let slot = self.declare_var(name);
            self.chunk.push(Op::SetLocal(slot));
        }
    }

    fn var_declaration(&mut self, declaration: &VarDecl) -> Result<(), JsError> {
        if declaration.kind != VarKind::Var && self.scopes.len() > 1 {
            for declarator in &declaration.decls {
                self.declare_pattern_lets(&declarator.pattern);
            }
        }
        for declarator in &declaration.decls {
            match &declarator.pattern {
                Pattern::Ident(name) => {
                    match &declarator.init {
                        Some(init) => self.expression(init)?,
                        None => {
                            self.chunk.push(Op::Undefined);
                        }
                    }
                    if declaration.kind == VarKind::Var || self.scopes.len() == 1 {
                        self.store_binding(name);
                    } else {
                        let slot = self.declare_let(name);
                        self.chunk.push(Op::SetLocal(slot));
                    }
                    self.chunk.push(Op::Pop);
                }
                pattern => {
                    match &declarator.init {
                        Some(init) => self.expression(init)?,
                        None => {
                            self.chunk.push(Op::Undefined);
                        }
                    }
                    let source = self.temporary();
                    self.chunk.push(Op::SetLocal(source));
                    self.chunk.push(Op::Pop);
                    self.destructure(pattern, source)?;
                }
            }
        }
        Ok(())
    }

    // --------------------------------------------------------------- patterns

    fn destructure(&mut self, pattern: &Pattern, source: u16) -> Result<(), JsError> {
        match pattern {
            Pattern::Ident(name) => {
                self.chunk.push(Op::GetLocal(source));
                self.store_binding(name);
                self.chunk.push(Op::Pop);
            }
            Pattern::Default { target, value } => {
                // Use the default only when the source is undefined.
                let use_default = self.temporary();
                self.chunk.push(Op::GetLocal(source));
                self.chunk.push(Op::Undefined);
                self.chunk.push(Op::StrictEq);
                let skip = self.chunk.emit_jump(Op::JumpIfFalse(0));
                self.chunk.push(Op::Pop);
                self.expression(value)?;
                self.chunk.push(Op::SetLocal(use_default));
                self.chunk.push(Op::Pop);
                self.destructure(target, use_default)?;
                let end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(skip);
                self.chunk.push(Op::Pop);
                self.destructure(target, source)?;
                self.chunk.patch_jump(end);
            }
            Pattern::Array(elements) => {
                // Any iterable (a `Set`, `map.entries()`) is spread first.
                let list = self.temporary();
                self.chunk.push(Op::NewArray);
                self.chunk.push(Op::GetLocal(source));
                self.chunk.push(Op::ArrayPushSpread);
                self.chunk.push(Op::SetLocal(list));
                self.chunk.push(Op::Pop);
                let source = list;
                for (index, element) in elements.iter().enumerate() {
                    let element = match element {
                        Some(element) => element,
                        None => continue,
                    };
                    if let Pattern::Rest(inner) = element {
                        // The rest is `source.slice(index)`.
                        let slot = self.temporary();
                        self.chunk.push(Op::GetLocal(source));
                        self.chunk.push(Op::Dup);
                        let key = self.chunk.string("slice");
                        self.chunk.push(Op::Const(key));
                        self.chunk.push(Op::GetProp);
                        let index = self.chunk.number(index as f64);
                        self.chunk.push(Op::Const(index));
                        self.chunk.push(Op::CallMethod(1));
                        self.chunk.push(Op::SetLocal(slot));
                        self.chunk.push(Op::Pop);
                        self.destructure(inner, slot)?;
                        continue;
                    }
                    let slot = self.temporary();
                    self.chunk.push(Op::GetLocal(source));
                    let key = self.chunk.number(index as f64);
                    self.chunk.push(Op::Const(key));
                    self.chunk.push(Op::GetProp);
                    self.chunk.push(Op::SetLocal(slot));
                    self.chunk.push(Op::Pop);
                    self.destructure(element, slot)?;
                }
            }
            Pattern::Object(props) => {
                for prop in props {
                    match prop {
                        ObjectPatternProp::Key { key, value } => {
                            let slot = self.temporary();
                            self.chunk.push(Op::GetLocal(source));
                            self.push_prop_key(key)?;
                            self.chunk.push(Op::GetProp);
                            self.chunk.push(Op::SetLocal(slot));
                            self.chunk.push(Op::Pop);
                            self.destructure(value, slot)?;
                        }
                        ObjectPatternProp::Shorthand { name, default } => {
                            let slot = self.temporary();
                            self.chunk.push(Op::GetLocal(source));
                            let key = self.chunk.string(name);
                            self.chunk.push(Op::Const(key));
                            self.chunk.push(Op::GetProp);
                            self.chunk.push(Op::SetLocal(slot));
                            self.chunk.push(Op::Pop);
                            match default {
                                Some(default) => {
                                    let pattern = Pattern::Default {
                                        target: Box::new(Pattern::Ident(name.clone())),
                                        value: default.clone(),
                                    };
                                    self.destructure(&pattern, slot)?;
                                }
                                None => {
                                    let target = self.declare(name);
                                    self.chunk.push(Op::GetLocal(slot));
                                    self.chunk.push(Op::SetLocal(target));
                                    self.chunk.push(Op::Pop);
                                }
                            }
                        }
                        ObjectPatternProp::Rest(name) => {
                            // A copy of the source without the keys taken before.
                            self.chunk.push(Op::NewObject);
                            self.chunk.push(Op::GetLocal(source));
                            self.chunk.push(Op::ObjectAssign);
                            for taken in props {
                                match taken {
                                    ObjectPatternProp::Key { key, .. } => {
                                        self.chunk.push(Op::Dup);
                                        self.push_prop_key(key)?;
                                    }
                                    ObjectPatternProp::Shorthand { name, .. } => {
                                        self.chunk.push(Op::Dup);
                                        let key = self.chunk.string(name);
                                        self.chunk.push(Op::Const(key));
                                    }
                                    ObjectPatternProp::Rest(_) => continue,
                                }
                                self.chunk.push(Op::Delete);
                                self.chunk.push(Op::Pop);
                            }
                            self.store_binding(name);
                            self.chunk.push(Op::Pop);
                        }
                    }
                }
            }
            Pattern::Rest(inner) => self.destructure(inner, source)?,
        }
        Ok(())
    }

    fn for_in_of(
        &mut self,
        left: &ForInit,
        right: &Expr,
        of: bool,
        body: &Stmt,
    ) -> Result<(), JsError> {
        self.push_block();
        self.expression(right)?;
        self.chunk
            .push(if of { Op::IterNew } else { Op::ForInKeys });
        let iter = self.temporary();
        self.chunk.push(Op::SetLocal(iter));
        self.chunk.push(Op::Pop);
        self.loops.push(LoopContext {
            label: self.pending_label.take(),
            breaks: Vec::new(),
            continues: Vec::new(),
            continue_target: None,
            is_loop: true,
            env_layers: self.env_layers,
            own_env: false,
            finalizer_depth: self.finalizers.len(),
            handler_depth: self.handler_depth,
        });
        let step = self.chunk.len();
        let done = self.chunk.emit_jump(if of {
            Op::IterNext(iter, 0)
        } else {
            Op::ForInNext(iter, 0)
        });

        let value = self.temporary();
        self.chunk.push(Op::SetLocal(value));
        self.chunk.push(Op::Pop);
        match left {
            ForInit::Var(declaration) => {
                if let Some(declarator) = declaration.decls.first() {
                    match &declarator.pattern {
                        Pattern::Ident(name) => {
                            let slot = if declaration.kind == VarKind::Var {
                                match self.resolve(name) {
                                    Resolved::Local(slot) => slot,
                                    _ => self.declare(name),
                                }
                            } else {
                                self.declare_let(name)
                            };
                            self.chunk.push(Op::GetLocal(value));
                            self.chunk.push(Op::SetLocal(slot));
                            self.chunk.push(Op::Pop);
                        }
                        pattern => self.destructure(pattern, value)?,
                    }
                }
            }
            ForInit::Expr(target) => self.assign_expression(target, value)?,
        }

        self.statement(body)?;
        if let Some(context) = self.loops.last_mut() {
            context.continue_target = Some(step);
        }
        self.chunk.emit_loop(step);
        self.close_loop(done, true)?;
        self.pop_scope();
        Ok(())
    }

    /// Assign the value held in `source` to `target`.
    fn assign_expression(&mut self, target: &Expr, source: u16) -> Result<(), JsError> {
        match target {
            Expr::Ident(name) => {
                let resolved = self.resolve(name);
                self.chunk.push(Op::GetLocal(source));
                self.store_resolved(&resolved, name);
                self.chunk.push(Op::Pop);
                Ok(())
            }
            Expr::Member {
                object, property, ..
            } => {
                let object_slot = self.temporary();
                let key_slot = self.temporary();
                self.expression(object)?;
                self.chunk.push(Op::SetLocal(object_slot));
                self.chunk.push(Op::Pop);
                self.push_key(property)?;
                self.chunk.push(Op::SetLocal(key_slot));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(Op::GetLocal(source));
                self.chunk.push(self.set_prop_op());
                self.chunk.push(Op::Pop);
                Ok(())
            }
            // `[a, b.c] = …` and `({x, y: z = 1} = …)`.
            Expr::Array(elements) => {
                for (index, element) in elements.iter().enumerate() {
                    let Some(element) = element else { continue };
                    let slot = self.temporary();
                    self.chunk.push(Op::GetLocal(source));
                    if let Expr::Spread(rest) = element {
                        // The rest is `source.slice(index)`.
                        self.chunk.push(Op::Dup);
                        let key = self.chunk.string("slice");
                        self.chunk.push(Op::Const(key));
                        self.chunk.push(Op::GetProp);
                        let start = self.chunk.number(index as f64);
                        self.chunk.push(Op::Const(start));
                        self.chunk.push(Op::CallMethod(1));
                        self.chunk.push(Op::SetLocal(slot));
                        self.chunk.push(Op::Pop);
                        self.assign_expression(rest, slot)?;
                    } else {
                        let key = self.chunk.number(index as f64);
                        self.chunk.push(Op::Const(key));
                        self.chunk.push(Op::GetProp);
                        self.chunk.push(Op::SetLocal(slot));
                        self.chunk.push(Op::Pop);
                        self.assign_expression(element, slot)?;
                    }
                }
                Ok(())
            }
            Expr::Object(props) => {
                for prop in props {
                    let slot = self.temporary();
                    self.chunk.push(Op::GetLocal(source));
                    let target = match prop {
                        ObjectProp::KeyValue { key, value } => {
                            self.push_prop_key(key)?;
                            value.clone()
                        }
                        ObjectProp::Shorthand(name) => {
                            let key = self.chunk.string(name);
                            self.chunk.push(Op::Const(key));
                            Expr::Ident(name.clone())
                        }
                        _ => return Err(JsError::new("invalid assignment target", 0, 0)),
                    };
                    self.chunk.push(Op::GetProp);
                    self.chunk.push(Op::SetLocal(slot));
                    self.chunk.push(Op::Pop);
                    self.assign_expression(&target, slot)?;
                }
                Ok(())
            }
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } => {
                let chosen = self.temporary();
                self.chunk.push(Op::GetLocal(source));
                self.chunk.push(Op::Undefined);
                self.chunk.push(Op::StrictEq);
                let skip = self.chunk.emit_jump(Op::JumpIfFalse(0));
                self.chunk.push(Op::Pop);
                self.expression(value)?;
                self.chunk.push(Op::SetLocal(chosen));
                self.chunk.push(Op::Pop);
                self.assign_expression(target, chosen)?;
                let end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(skip);
                self.chunk.push(Op::Pop);
                self.assign_expression(target, source)?;
                self.chunk.patch_jump(end);
                Ok(())
            }
            _ => Err(JsError::new("invalid assignment target", 0, 0)),
        }
    }

    /// Runs `body` with the pending `finally` blocks emitted inline before an
    /// abrupt completion (`return`, `break`, `continue`).
    fn emit_finalizers(&mut self, from: usize) -> Result<(), JsError> {
        let saved = self.finalizers.clone();
        let mut depth = saved.len();
        while depth > from {
            depth -= 1;
            let body = saved[depth].clone();
            self.finalizers.truncate(depth);
            self.push_block();
            self.statements(&body)?;
            self.pop_scope();
        }
        self.finalizers = saved;
        Ok(())
    }

    fn try_statement(
        &mut self,
        block: &[Stmt],
        handler: &Option<CatchHandler>,
        finalizer: &Option<Vec<Stmt>>,
    ) -> Result<(), JsError> {
        if finalizer.is_none() {
            let catch_position = self.chunk.push(Op::PushHandler(0));
            self.handler_depth += 1;
            self.push_block();
            self.statements(block)?;
            self.pop_scope();
            self.chunk.push(Op::PopHandler);
            self.handler_depth -= 1;
            let jump_over_handler = self.chunk.emit_jump(Op::Jump(0));
            let catch_start = self.chunk.len();
            if let Op::PushHandler(operand) = &mut self.chunk.code[catch_position] {
                *operand = catch_start as u32;
            }
            if let Some(handler) = handler {
                self.push_block();
                match &handler.param {
                    Some(pattern) => {
                        let thrown = self.temporary();
                        self.chunk.push(Op::SetLocal(thrown));
                        self.chunk.push(Op::Pop);
                        self.destructure(pattern, thrown)?;
                    }
                    None => {
                        self.chunk.push(Op::Pop);
                    }
                }
                self.statements(&handler.body)?;
                self.pop_scope();
            }
            self.chunk.patch_jump(jump_over_handler);
            return Ok(());
        }

        let finally_position = self.chunk.push(Op::PushFinally(0));
        self.handler_depth += 1;
        let catch_position = handler
            .as_ref()
            .map(|_| self.chunk.push(Op::PushHandler(0)));
        if catch_position.is_some() {
            self.handler_depth += 1;
        }
        if let Some(finalizer) = finalizer {
            self.finalizers.push(finalizer.clone());
        }
        self.push_block();
        self.statements(block)?;
        self.pop_scope();
        if catch_position.is_some() {
            self.chunk.push(Op::PopHandler);
            self.handler_depth -= 1;
        }
        let body_exit = self.chunk.emit_jump(Op::Jump(0));

        let catch_start = self.chunk.len();
        if let Some(position) = catch_position
            && let Op::PushHandler(operand) = &mut self.chunk.code[position]
        {
            *operand = catch_start as u32;
        }
        if let Some(handler) = handler {
            self.push_block();
            match &handler.param {
                Some(pattern) => {
                    let thrown = self.temporary();
                    self.chunk.push(Op::SetLocal(thrown));
                    self.chunk.push(Op::Pop);
                    self.destructure(pattern, thrown)?;
                }
                None => {
                    self.chunk.push(Op::Pop);
                }
            }
            self.statements(&handler.body)?;
            self.pop_scope();
        }
        let catch_exit = self.chunk.emit_jump(Op::Jump(0));

        let finally_start = self.chunk.len();
        self.chunk.patch_jump(body_exit);
        self.chunk.patch_jump(catch_exit);
        if let Op::PushFinally(operand) = &mut self.chunk.code[finally_position] {
            *operand = finally_start as u32;
        }
        self.finalizers.pop();
        self.chunk.push(Op::FinallyBegin);
        if let Some(finalizer) = finalizer {
            self.push_block();
            self.statements(finalizer)?;
            self.pop_scope();
        }
        self.chunk.push(Op::FinallyComplete);
        self.handler_depth -= 1;
        Ok(())
    }

    fn switch_statement(
        &mut self,
        discriminant: &Expr,
        cases: &[SwitchCase],
    ) -> Result<(), JsError> {
        self.expression(discriminant)?;
        let mut case_jumps: Vec<usize> = Vec::new();
        for case in cases {
            let jump = match &case.test {
                Some(test) => {
                    self.chunk.push(Op::Dup);
                    self.expression(test)?;
                    self.chunk.push(Op::StrictEq);
                    let jump = self.chunk.emit_jump(Op::JumpIfTrue(0));
                    self.chunk.push(Op::Pop);
                    jump
                }
                None => usize::MAX,
            };
            case_jumps.push(jump);
        }
        self.chunk.push(Op::Pop);
        let no_match = self.chunk.emit_jump(Op::Jump(0));

        self.loops.push(LoopContext {
            label: None,
            breaks: Vec::new(),
            continues: Vec::new(),
            continue_target: None,
            is_loop: false,
            env_layers: self.env_layers,
            own_env: false,
            finalizer_depth: self.finalizers.len(),
            handler_depth: self.handler_depth,
        });

        let mut default_position = None;
        for (index, case) in cases.iter().enumerate() {
            let body_start = self.chunk.len();
            if case_jumps[index] == usize::MAX {
                default_position = Some(body_start);
            } else {
                self.chunk.patch_jump(case_jumps[index]);
            }
            self.chunk.push(Op::Pop);
            self.push_block();
            self.statements(&case.body)?;
            self.pop_scope();
        }

        let end = self.chunk.len();
        self.patch_to(no_match, default_position.unwrap_or(end));
        let context = self.loops.pop().expect("switch context");
        for position in context.breaks {
            self.patch_to(position, end);
        }
        Ok(())
    }

    // ------------------------------------------------------------- expressions

    fn expression(&mut self, expr: &Expr) -> Result<(), JsError> {
        match expr {
            Expr::BigInt(value) => {
                let index = self.chunk.big_int(*value);
                self.chunk.push(Op::Const(index));
            }
            Expr::Number(value) => {
                let index = self.chunk.number(*value);
                self.chunk.push(Op::Const(index));
            }
            Expr::Str(value) => {
                let index = self.chunk.string(value);
                self.chunk.push(Op::Const(index));
            }
            Expr::Bool(true) => {
                self.chunk.push(Op::True);
            }
            Expr::Bool(false) => {
                self.chunk.push(Op::False);
            }
            Expr::Null => {
                self.chunk.push(Op::Null);
            }
            Expr::Ident(name) => {
                if name == "undefined" {
                    self.chunk.push(Op::Undefined);
                } else {
                    let resolved = self.resolve(name);
                    match self.imports.get(name) {
                        Some((index, export)) if matches!(resolved, Resolved::Global) => {
                            let mut value = crate::parser::namespace(*index);
                            if let Some(export) = export {
                                value = crate::parser::property(value, export);
                            }
                            self.expression(&value)?;
                        }
                        _ => self.load_resolved(&resolved, name),
                    }
                }
            }
            Expr::This => {
                let resolved = self.resolve("this");
                self.load_resolved(&resolved, "this");
            }
            Expr::Super => {
                self.expression(&Expr::This)?;
                self.chunk.push(Op::SuperBase);
            }
            Expr::Regex { pattern, flags } => {
                let pattern = pattern.clone();
                let flags = flags.clone();
                let pattern_index = self.chunk.string(&pattern);
                self.chunk.push(Op::Const(pattern_index));
                let flags_index = self.chunk.string(&flags);
                self.chunk.push(Op::Const(flags_index));
                self.chunk.push(Op::MakeRegExp);
            }
            Expr::Array(elements) => {
                self.chunk.push(Op::NewArray);
                for element in elements {
                    match element {
                        Some(Expr::Spread(inner)) => {
                            self.expression(inner)?;
                            self.chunk.push(Op::ArrayPushSpread);
                        }
                        Some(element) => {
                            self.expression(element)?;
                            self.chunk.push(Op::ArrayPush);
                        }
                        None => {
                            self.chunk.push(Op::Undefined);
                            self.chunk.push(Op::ArrayPush);
                        }
                    }
                }
            }
            Expr::Object(props) => {
                self.chunk.push(Op::NewObject);
                for prop in props {
                    match prop {
                        ObjectProp::KeyValue { key, value } => {
                            self.push_prop_key(key)?;
                            self.expression(value)?;
                            self.chunk.push(Op::ObjectSet);
                        }
                        ObjectProp::Shorthand(name) => {
                            let index = self.chunk.string(name);
                            self.chunk.push(Op::Const(index));
                            self.expression(&Expr::Ident(name.clone()))?;
                            self.chunk.push(Op::ObjectSet);
                        }
                        ObjectProp::Method {
                            key,
                            function,
                            kind,
                        } => {
                            self.push_prop_key(key)?;
                            let proto = self.compile_function(function)?;
                            let index = self.chunk.function(proto);
                            self.chunk.push(Op::MakeClosure(index));
                            self.chunk.push(match kind {
                                MethodKind::Get => Op::DefineGetter,
                                MethodKind::Set => Op::DefineSetter,
                                _ => Op::ObjectSet,
                            });
                        }
                        ObjectProp::Spread(inner) => {
                            self.expression(inner)?;
                            self.chunk.push(Op::ObjectAssign);
                        }
                    }
                }
            }
            Expr::Function(function) => {
                let proto = self.compile_function(function)?;
                let index = self.chunk.function(proto);
                self.chunk.push(Op::MakeClosure(index));
            }
            Expr::Class(class) => {
                let default = Function {
                    name: class.name.clone(),
                    params: Vec::new(),
                    body: FunctionBody::Block(Vec::new()),
                    is_arrow: false,
                    is_async: false,
                    is_generator: false,
                };
                let constructor = class
                    .members
                    .iter()
                    .find(|member| member.kind == MethodKind::Constructor)
                    .map(|member| member.function.as_ref())
                    .unwrap_or(&default);
                let fields: Vec<Stmt> = class
                    .members
                    .iter()
                    .filter(|member| member.kind == MethodKind::Field)
                    .filter_map(|member| match &member.function.body {
                        FunctionBody::Block(body) => body.first().cloned(),
                        FunctionBody::Expr(_) => None,
                    })
                    .collect();
                let mut constructor = constructor.clone();
                if !fields.is_empty()
                    && let FunctionBody::Block(body) = &mut constructor.body
                {
                    let is_super = |statement: &Stmt| {
                        matches!(statement, Stmt::Expr(Expr::Call { callee, .. })
                            if matches!(**callee, Expr::Super))
                    };
                    // A derived class with no constructor passes its arguments up.
                    if class.super_class.is_some()
                        && !class
                            .members
                            .iter()
                            .any(|member| member.kind == MethodKind::Constructor)
                    {
                        constructor.params =
                            alloc::vec![Pattern::Rest(Box::new(Pattern::Ident("@@args".into())))];
                        body.push(Stmt::Expr(Expr::Call {
                            callee: Box::new(Expr::Super),
                            args: alloc::vec![Argument::Spread(Expr::Ident("@@args".into()))],
                            optional: false,
                        }));
                    }
                    // Fields exist once `super()` has returned.
                    let at = body.iter().position(is_super).map_or(0, |i| i + 1);
                    body.splice(at..at, fields);
                }
                let proto = self.compile_function(&constructor)?;
                let index = self.chunk.function(proto);
                self.chunk.push(Op::MakeClosure(index));

                if let Some(parent) = &class.super_class {
                    self.expression(parent)?;
                    self.chunk.push(Op::ClassExtend);
                }

                for member in &class.members {
                    if matches!(member.kind, MethodKind::Constructor | MethodKind::Field) {
                        continue;
                    }
                    if member.kind == MethodKind::Static {
                        // `SuperCall` calls with the value below as `this`.
                        self.chunk.push(Op::Dup);
                        let proto = self.compile_function(&member.function)?;
                        let index = self.chunk.function(proto);
                        self.chunk.push(Op::MakeClosure(index));
                        self.chunk.push(Op::SuperCall(0));
                        self.chunk.push(Op::Pop);
                        continue;
                    }
                    if member.is_static {
                        self.chunk.push(Op::Dup);
                    } else {
                        self.chunk.push(Op::Dup);
                        let key = self.chunk.string("prototype");
                        self.chunk.push(Op::Const(key));
                        self.chunk.push(Op::GetProp);
                    }
                    self.push_prop_key(&member.key)?;
                    let proto = self.compile_function(&member.function)?;
                    let index = self.chunk.function(proto);
                    self.chunk.push(Op::MakeClosure(index));
                    self.chunk.push(match member.kind {
                        MethodKind::Get => Op::DefineGetter,
                        MethodKind::Set => Op::DefineSetter,
                        _ => Op::ObjectSet,
                    });
                    self.chunk.push(Op::Pop);
                }
            }
            Expr::Unary { op, arg } => {
                self.expression(arg)?;
                self.chunk.push(match op {
                    UnaryOp::Minus => Op::Neg,
                    UnaryOp::Plus => Op::Pos,
                    UnaryOp::Not => Op::Not,
                    UnaryOp::BitNot => Op::BitNot,
                    UnaryOp::Typeof => Op::Typeof,
                    UnaryOp::Void => Op::Void,
                    UnaryOp::Delete => Op::Delete,
                });
            }
            Expr::Update { op, prefix, arg } => self.update(*op, *prefix, arg)?,
            Expr::Binary { op, left, right } => {
                self.expression(left)?;
                match op {
                    BinaryOp::LogicalAnd => {
                        let end = self.chunk.emit_jump(Op::JumpIfFalse(0));
                        self.chunk.push(Op::Pop);
                        self.expression(right)?;
                        self.chunk.patch_jump(end);
                    }
                    BinaryOp::LogicalOr => {
                        let end = self.chunk.emit_jump(Op::JumpIfTrue(0));
                        self.chunk.push(Op::Pop);
                        self.expression(right)?;
                        self.chunk.patch_jump(end);
                    }
                    BinaryOp::Nullish => {
                        let to_right = self.chunk.emit_jump(Op::JumpIfNullish(0));
                        let end = self.chunk.emit_jump(Op::Jump(0));
                        self.chunk.patch_jump(to_right);
                        self.chunk.push(Op::Pop);
                        self.expression(right)?;
                        self.chunk.patch_jump(end);
                    }
                    op => {
                        self.expression(right)?;
                        self.chunk.push(binary_op(*op));
                    }
                }
            }
            Expr::Assign { op, target, value } => self.assignment(*op, target, value)?,
            Expr::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.expression(test)?;
                let to_alternate = self.chunk.emit_jump(Op::JumpIfFalse(0));
                self.chunk.push(Op::Pop);
                self.expression(consequent)?;
                let to_end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(to_alternate);
                self.chunk.push(Op::Pop);
                self.expression(alternate)?;
                self.chunk.patch_jump(to_end);
            }
            Expr::Call {
                callee,
                args,
                optional,
            } => self.call(callee, args, *optional)?,
            Expr::New { callee, args } => {
                self.expression(callee)?;
                let mut spread = 0u8;
                for argument in args {
                    match argument {
                        Argument::Expr(argument) => self.expression(argument)?,
                        Argument::Spread(argument) => {
                            self.expression(argument)?;
                            spread += 1;
                        }
                    }
                }
                let plain = (args.len() - spread as usize) as u8;
                self.chunk.push(if spread == 0 {
                    Op::New(plain)
                } else {
                    Op::NewSpread(plain, spread)
                });
            }
            Expr::Member {
                object,
                property,
                optional,
            } if matches!(**object, Expr::Super) => {
                self.expression(&Expr::This)?;
                self.push_key(property)?;
                self.chunk.push(Op::SuperGet);
            }
            Expr::Member {
                object,
                property,
                optional,
            } => {
                if *optional {
                    self.expression(object)?;
                    self.chunk.push(Op::Dup);
                    let nullish = self.chunk.emit_jump(Op::JumpIfNullish(0));
                    self.chunk.push(Op::Pop);
                    self.push_key(property)?;
                    self.chunk.push(Op::GetProp);
                    let end = self.chunk.emit_jump(Op::Jump(0));
                    self.chunk.patch_jump(nullish);
                    self.chunk.push(Op::Pop);
                    self.chunk.push(Op::Pop);
                    self.chunk.push(Op::Undefined);
                    self.chunk.patch_jump(end);
                } else {
                    self.expression(object)?;
                    self.push_key(property)?;
                    self.chunk.push(Op::GetProp);
                }
            }
            Expr::Sequence(items) => {
                if items.is_empty() {
                    self.chunk.push(Op::Undefined);
                }
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        self.chunk.push(Op::Pop);
                    }
                    self.expression(item)?;
                }
            }
            Expr::Template(template) => self.template(template)?,
            Expr::TaggedTemplate { tag, template } => {
                self.expression(tag)?;
                self.expression(&Expr::Template(template.clone()))?;
                self.chunk.push(Op::Call(1));
            }
            Expr::Spread(inner) => self.expression(inner)?,
            Expr::Await(inner) => {
                self.expression(inner)?;
                self.chunk.push(Op::Await);
            }
            Expr::YieldStar(inner) => {
                self.expression(inner)?;
                self.chunk.push(Op::YieldStar);
            }
            Expr::Yield(inner) => {
                match inner {
                    Some(inner) => self.expression(inner)?,
                    None => {
                        self.chunk.push(Op::Undefined);
                    }
                }
                self.chunk.push(Op::Yield);
            }
        }
        Ok(())
    }

    fn push_key(&mut self, property: &MemberProperty) -> Result<(), JsError> {
        match property {
            MemberProperty::Named(name) => {
                let index = self.chunk.string(name);
                self.chunk.push(Op::Const(index));
            }
            MemberProperty::Computed(expr) => self.expression(expr)?,
        }
        Ok(())
    }

    fn push_prop_key(&mut self, key: &PropKey) -> Result<(), JsError> {
        match key {
            PropKey::Ident(name) | PropKey::Str(name) => {
                let index = self.chunk.string(name);
                self.chunk.push(Op::Const(index));
            }
            PropKey::Number(number) => {
                let index = self.chunk.number(*number);
                self.chunk.push(Op::Const(index));
            }
            PropKey::Computed(expr) => self.expression(expr)?,
        }
        Ok(())
    }

    fn template(&mut self, template: &TemplateLiteral) -> Result<(), JsError> {
        let first = self.chunk.string(&template.quasis[0]);
        self.chunk.push(Op::Const(first));
        for (index, expression) in template.expressions.iter().enumerate() {
            self.expression(expression)?;
            self.chunk.push(Op::ToText);
            self.chunk.push(Op::Add);
            if let Some(quasi) = template.quasis.get(index + 1) {
                let constant = self.chunk.string(quasi);
                self.chunk.push(Op::Const(constant));
                self.chunk.push(Op::Add);
            }
        }
        Ok(())
    }

    fn call(&mut self, callee: &Expr, args: &[Argument], optional: bool) -> Result<(), JsError> {
        if matches!(callee, Expr::Super) {
            self.expression(&Expr::This)?;
            self.chunk.push(Op::Dup);
            self.chunk.push(Op::SuperBase);
            let key = self.chunk.string("constructor");
            self.chunk.push(Op::Const(key));
            self.chunk.push(Op::GetProp);
            if args.iter().any(|a| matches!(a, Argument::Spread(_))) {
                // `[this, constructor, …]` is the layout of a method call.
                let mut spread = 0u8;
                for argument in args {
                    match argument {
                        Argument::Expr(argument) => self.expression(argument)?,
                        Argument::Spread(argument) => {
                            self.expression(argument)?;
                            spread += 1;
                        }
                    }
                }
                let plain = (args.len() - spread as usize) as u8;
                self.chunk.push(Op::CallMethodSpread(plain, spread));
                return Ok(());
            }
            for argument in args {
                match argument {
                    Argument::Expr(argument) => self.expression(argument)?,
                    Argument::Spread(_) => {
                        return Err(JsError::new("spread in super() is not supported", 0, 0));
                    }
                }
            }
            self.chunk.push(Op::SuperCall(args.len() as u8));
            return Ok(());
        }
        if let Expr::Member {
            object, property, ..
        } = callee
        {
            self.expression(object)?;
            self.chunk.push(Op::Dup);
            self.push_key(property)?;
            self.chunk.push(Op::GetProp);
            let nullish = if optional {
                self.chunk.push(Op::Dup);
                Some(self.chunk.emit_jump(Op::JumpIfNullish(0)))
            } else {
                None
            };
            if nullish.is_some() {
                self.chunk.push(Op::Pop);
            }
            let mut spread = 0u8;
            for argument in args {
                match argument {
                    Argument::Expr(argument) => self.expression(argument)?,
                    Argument::Spread(argument) => {
                        self.expression(argument)?;
                        spread += 1;
                    }
                }
            }
            let plain = (args.len() - spread as usize) as u8;
            self.chunk.push(if spread == 0 {
                Op::CallMethod(plain)
            } else {
                Op::CallMethodSpread(plain, spread)
            });
            if let Some(nullish) = nullish {
                let end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(nullish);
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::Undefined);
                self.chunk.patch_jump(end);
            }
            return Ok(());
        }

        self.expression(callee)?;
        let nullish = if optional {
            self.chunk.push(Op::Dup);
            Some(self.chunk.emit_jump(Op::JumpIfNullish(0)))
        } else {
            None
        };
        if nullish.is_some() {
            self.chunk.push(Op::Pop);
        }
        let mut spread = 0u8;
        for argument in args {
            match argument {
                Argument::Expr(argument) => self.expression(argument)?,
                Argument::Spread(argument) => {
                    self.expression(argument)?;
                    spread += 1;
                }
            }
        }
        let plain = (args.len() - spread as usize) as u8;
        self.chunk.push(if spread == 0 {
            Op::Call(plain)
        } else {
            Op::CallSpread(plain, spread)
        });
        if let Some(nullish) = nullish {
            let end = self.chunk.emit_jump(Op::Jump(0));
            self.chunk.patch_jump(nullish);
            self.chunk.push(Op::Pop);
            self.chunk.push(Op::Pop);
            self.chunk.push(Op::Undefined);
            self.chunk.patch_jump(end);
        }
        Ok(())
    }

    fn update(&mut self, op: UpdateOp, prefix: bool, arg: &Expr) -> Result<(), JsError> {
        let step = match op {
            UpdateOp::Inc => Op::Inc,
            UpdateOp::Dec => Op::Dec,
        };
        let old_slot = self.temporary();
        let new_slot = self.temporary();

        // The object and the key run once, however often they are used.
        let member = match arg {
            Expr::Member {
                object, property, ..
            } => {
                let slots = (self.temporary(), self.temporary());
                self.expression(object)?;
                self.chunk.push(Op::SetLocal(slots.0));
                self.chunk.push(Op::Pop);
                self.push_key(property)?;
                self.chunk.push(Op::SetLocal(slots.1));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(slots.0));
                self.chunk.push(Op::GetLocal(slots.1));
                self.chunk.push(Op::GetProp);
                Some(slots)
            }
            _ => {
                self.expression(arg)?;
                None
            }
        };
        self.chunk.push(Op::ToNumeric);
        self.chunk.push(Op::SetLocal(old_slot));
        self.chunk.push(Op::Pop);
        self.chunk.push(Op::GetLocal(old_slot));
        self.chunk.push(step);
        self.chunk.push(Op::SetLocal(new_slot));
        self.chunk.push(Op::Pop);

        match (arg, member) {
            (Expr::Ident(name), _) => {
                let resolved = self.resolve(name);
                self.chunk.push(Op::GetLocal(new_slot));
                self.store_resolved(&resolved, name);
                self.chunk.push(Op::Pop);
            }
            (_, Some((object_slot, key_slot))) => {
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(Op::GetLocal(new_slot));
                self.chunk.push(self.set_prop_op());
                self.chunk.push(Op::Pop);
            }
            _ => return Err(JsError::new("invalid target for `++`/`--`", 0, 0)),
        }

        self.chunk
            .push(Op::GetLocal(if prefix { new_slot } else { old_slot }));
        Ok(())
    }

    fn load_resolved(&mut self, resolved: &Resolved, name: &str) {
        match resolved {
            Resolved::Local(slot) => {
                self.chunk.push(Op::GetLocal(*slot));
            }
            Resolved::Outer(hops, slot) => {
                self.chunk.push(Op::GetOuter(*hops, *slot));
            }
            Resolved::Global => {
                let index = self.chunk.string(name);
                self.chunk.push(Op::GetGlobal(index));
            }
        }
        // Reading an uninitialised `let` is a `ReferenceError`, not
        // `undefined`.
        if self.is_let_binding(name) {
            let index = self.chunk.string(name);
            self.chunk.push(Op::TdzCheck(index));
        }
    }

    fn store_resolved(&mut self, resolved: &Resolved, name: &str) {
        match resolved {
            Resolved::Local(slot) => {
                self.chunk.push(Op::SetLocal(*slot));
            }
            Resolved::Outer(hops, slot) => {
                self.chunk.push(Op::SetOuter(*hops, *slot));
            }
            Resolved::Global => {
                let index = self.chunk.string(name);
                self.chunk.push(Op::SetGlobal(index));
            }
        }
    }

    fn assignment(&mut self, op: AssignOp, target: &Expr, value: &Expr) -> Result<(), JsError> {
        if op == AssignOp::Assign {
            match target {
                Expr::Ident(name) => {
                    self.expression(value)?;
                    let resolved = self.resolve(name);
                    self.store_resolved(&resolved, name);
                }
                Expr::Member {
                    object, property, ..
                } => {
                    self.expression(object)?;
                    self.push_key(property)?;
                    self.expression(value)?;
                    self.chunk.push(self.set_prop_op());
                }
                Expr::Array(_) | Expr::Object(_) => {
                    // The value of the assignment is the whole right side.
                    let source = self.temporary();
                    self.expression(value)?;
                    self.chunk.push(Op::SetLocal(source));
                    self.chunk.push(Op::Pop);
                    self.assign_expression(target, source)?;
                    self.chunk.push(Op::GetLocal(source));
                }
                _ => return Err(JsError::new("invalid assignment target", 0, 0)),
            }
            return Ok(());
        }

        // `&&=`, `||=` and `??=` only evaluate the right side when the left
        // one does not decide the result.
        if matches!(
            op,
            AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::Nullish
        ) {
            return self.logical_assignment(op, target, value);
        }

        let binary = match op {
            AssignOp::Add => Op::Add,
            AssignOp::Sub => Op::Sub,
            AssignOp::Mul => Op::Mul,
            AssignOp::Div => Op::Div,
            AssignOp::Mod => Op::Mod,
            AssignOp::Pow => Op::Pow,
            AssignOp::Shl => Op::Shl,
            AssignOp::Shr => Op::Shr,
            AssignOp::UShr => Op::UShr,
            AssignOp::BitAnd => Op::BitAnd,
            AssignOp::BitOr => Op::BitOr,
            AssignOp::BitXor => Op::BitXor,
            AssignOp::Assign => Op::Add,
            // Handled above, before this table.
            AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::Nullish => Op::Add,
        };

        match target {
            Expr::Ident(name) => {
                let resolved = self.resolve(name);
                self.load_resolved(&resolved, name);
                self.expression(value)?;
                self.chunk.push(binary);
                self.store_resolved(&resolved, name);
                Ok(())
            }
            Expr::Member {
                object, property, ..
            } => {
                let object_slot = self.temporary();
                let key_slot = self.temporary();
                let result_slot = self.temporary();
                self.expression(object)?;
                self.chunk.push(Op::SetLocal(object_slot));
                self.chunk.push(Op::Pop);
                self.push_key(property)?;
                self.chunk.push(Op::SetLocal(key_slot));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(Op::GetProp);
                self.expression(value)?;
                self.chunk.push(binary);
                self.chunk.push(Op::SetLocal(result_slot));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(Op::GetLocal(result_slot));
                self.chunk.push(self.set_prop_op());
                Ok(())
            }
            _ => Err(JsError::new("invalid assignment target", 0, 0)),
        }
    }

    /// `a &&= b`, `a ||= b`, `a ??= b`: read the target once and only evaluate
    /// the right side when the current value does not already decide it.
    fn logical_assignment(
        &mut self,
        op: AssignOp,
        target: &Expr,
        value: &Expr,
    ) -> Result<(), JsError> {
        // The instruction peeks: it jumps when the value on top decides that
        // the right side must run.
        let test = match op {
            AssignOp::LogicalAnd => Op::JumpIfTrue(0),
            AssignOp::LogicalOr => Op::JumpIfFalse(0),
            _ => Op::JumpIfNullish(0),
        };
        match target {
            Expr::Ident(name) => {
                let resolved = self.resolve(name);
                self.load_resolved(&resolved, name);
                self.chunk.push(Op::Dup);
                let assign = self.chunk.emit_jump(test);
                self.chunk.push(Op::Pop);
                let end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(assign);
                self.chunk.push(Op::Pop);
                self.expression(value)?;
                self.store_resolved(&resolved, name);
                self.chunk.patch_jump(end);
            }
            Expr::Member {
                object, property, ..
            } => {
                let object_slot = self.temporary();
                let key_slot = self.temporary();
                self.expression(object)?;
                self.chunk.push(Op::SetLocal(object_slot));
                self.chunk.push(Op::Pop);
                self.push_key(property)?;
                self.chunk.push(Op::SetLocal(key_slot));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(Op::GetProp);
                self.chunk.push(Op::Dup);
                let assign = self.chunk.emit_jump(test);
                self.chunk.push(Op::Pop);
                let end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(assign);
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.expression(value)?;
                self.chunk.push(self.set_prop_op());
                self.chunk.patch_jump(end);
            }
            _ => return Err(JsError::new("invalid assignment target", 0, 0)),
        }
        Ok(())
    }

    // --------------------------------------------------------------- functions

    fn compile_function(&mut self, function: &Function) -> Result<FunctionProto, JsError> {
        let outer_chunk = core::mem::take(&mut self.chunk);
        let outer_loops = core::mem::take(&mut self.loops);
        // A function in a labelled loop's head must not steal its label.
        let outer_label = self.pending_label.take();
        let outer_slots = self.slot_count;
        let outer_env_layers = self.env_layers;
        let outer_lets = core::mem::take(&mut self.let_slots);
        let outer_finalizers = core::mem::take(&mut self.finalizers);
        let outer_handler_depth = self.handler_depth;
        self.handler_depth = 0;
        self.env_layers = 0;
        self.slot_count = 0;

        self.push_function();
        if !function.is_arrow {
            self.declare("this");
            self.declare("arguments");
        }
        // Every parameter owns exactly one slot, in order, because the caller
        // places the arguments at `base + index`. A destructuring parameter
        // keeps the argument in its slot and unpacks it in the prologue below.
        let mut patterns: Vec<(u16, Pattern)> = Vec::new();
        for parameter in &function.params {
            match parameter {
                Pattern::Ident(name) => {
                    self.declare(name);
                }
                pattern => {
                    let slot = self.temporary();
                    patterns.push((slot, pattern.clone()));
                }
            }
        }
        if let Some(name) = &function.name {
            self.declare(name);
        }
        // Parameters own their slots first; hoisted `var`s come after them.
        if let FunctionBody::Block(body) = &function.body {
            self.hoist_vars(body);
        }
        for (slot, pattern) in &patterns {
            self.destructure(pattern, *slot)?;
        }

        match &function.body {
            FunctionBody::Block(body) => {
                let outer_strict = self.strict;
                self.strict = outer_strict || has_use_strict(body);
                self.statements(body)?;
                self.strict = outer_strict;
                self.chunk.push(Op::Undefined);
                self.chunk.push(Op::Return);
            }
            FunctionBody::Expr(expr) => {
                self.expression(expr)?;
                self.chunk.push(Op::Return);
            }
        }

        let mut chunk = core::mem::replace(&mut self.chunk, outer_chunk);
        self.loops = outer_loops;
        self.pending_label = outer_label;
        self.finalizers = outer_finalizers;
        self.handler_depth = outer_handler_depth;
        self.env_layers = outer_env_layers;
        let locals = self.slot_count;
        self.slot_count = outer_slots;
        self.pop_scope();

        chunk.n_locals = locals;
        chunk.let_slots = core::mem::take(&mut self.let_slots);
        self.let_slots = outer_lets;
        chunk.n_params = function.params.len() as u16;
        chunk.name = function.name.clone();
        Ok(FunctionProto {
            chunk,
            is_arrow: function.is_arrow,
            is_generator: function.is_generator,
            is_async: function.is_async,
        })
    }
}

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

fn binary_op(op: BinaryOp) -> Op {
    match op {
        BinaryOp::Add => Op::Add,
        BinaryOp::Sub => Op::Sub,
        BinaryOp::Mul => Op::Mul,
        BinaryOp::Div => Op::Div,
        BinaryOp::Mod => Op::Mod,
        BinaryOp::Pow => Op::Pow,
        BinaryOp::Lt => Op::Lt,
        BinaryOp::Gt => Op::Gt,
        BinaryOp::Le => Op::Le,
        BinaryOp::Ge => Op::Ge,
        BinaryOp::Eq => Op::Eq,
        BinaryOp::Ne => Op::Ne,
        BinaryOp::StrictEq => Op::StrictEq,
        BinaryOp::StrictNe => Op::StrictNe,
        BinaryOp::BitAnd => Op::BitAnd,
        BinaryOp::BitOr => Op::BitOr,
        BinaryOp::BitXor => Op::BitXor,
        BinaryOp::Shl => Op::Shl,
        BinaryOp::Shr => Op::Shr,
        BinaryOp::UShr => Op::UShr,
        BinaryOp::In => Op::In,
        BinaryOp::Instanceof => Op::Instanceof,
        // Handled with jumps in `expression`.
        BinaryOp::LogicalAnd | BinaryOp::LogicalOr | BinaryOp::Nullish => Op::Add,
    }
}

/// `"use strict"` as the first statement of a body.
fn has_use_strict(body: &[Stmt]) -> bool {
    match body.first() {
        Some(Stmt::Expr(Expr::Str(text))) => text == "use strict",
        _ => false,
    }
}

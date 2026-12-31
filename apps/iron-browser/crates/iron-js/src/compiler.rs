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
use alloc::collections::BTreeSet;
use alloc::rc::Rc;
use alloc::string::String;

use alloc::vec::Vec;

use crate::JsError;
use crate::ast::*;
use crate::bytecode::{Captured, Chunk, FunctionProto, Lazy, Op};
use crate::names::{self, Name, NameMap, Names};

/// What a scope knows of a name.
#[derive(Clone, Copy, Default)]
struct Variable {
    /// `None` when it is declared elsewhere, or was and does not count here.
    slot: Option<u16>,
    /// A `let` or `const` whose declaration has not been compiled yet: reading
    /// it may find it in the TDZ. After it, no check is needed.
    is_let: bool,
    /// Nobody may assign it after its declaration.
    is_const: bool,
}

#[derive(Default)]
struct Scope {
    names: NameMap<Variable>,
    is_function: bool,
    /// This scope receives `var` declarations (function scope or separate body varEnv).
    is_var: bool,
    /// This scope is backed by a real environment at run time.
    is_env: bool,
    /// Something in this function reads its `arguments`.
    uses_arguments: bool,
    /// In a way that a plain list of them would not do for.
    whole_arguments: bool,
    /// The object of a `with` whose properties are names here.
    with: Option<With>,
}

impl Scope {
    fn function() -> Self {
        Scope {
            is_function: true,
            is_var: true,
            ..Scope::default()
        }
    }

    fn slot(&self, name: Name) -> Option<u16> {
        self.names.get(name)?.slot
    }

    fn has(&self, name: Name) -> bool {
        self.slot(name).is_some()
    }

    fn is_let(&self, name: Name) -> bool {
        self.names.get(name).is_some_and(|v| v.is_let)
    }

    fn is_const(&self, name: Name) -> bool {
        self.names.get(name).is_some_and(|v| v.is_const)
    }

    /// The names it declares, and their slots.
    fn declared(&self) -> impl Iterator<Item = (Name, u16)> {
        self.names
            .iter()
            .filter_map(|(name, v)| Some((name, v.slot?)))
    }

    fn variable(&mut self, name: Name) -> &mut Variable {
        self.names.entry(name, Variable::default())
    }
}

#[derive(Clone, Copy)]
struct With {
    /// The variable that holds the object.
    variable: Name,
    /// The object stands for the names around a direct `eval`, not for a
    /// `with` of the page: functions found in it get no `this`.
    is_eval: bool,
    /// The object holds the `var`s a sloppy direct `eval` adds to a function.
    vars: bool,
}

struct LoopContext {
    label: Option<Name>,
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
    /// The iterator of a `for…of`: its slot, and the environments active there.
    iterator: Option<(u16, u16)>,
}

/// A `finally` block and what was around its `try`.
#[derive(Clone)]
struct Finalizer {
    body: Vec<Stmt>,
    scopes: usize,
    loops: usize,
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
    /// The `finally` blocks of the `try` statements being compiled.
    finalizers: Vec<Finalizer>,
    /// Number of exception handlers registered by the code being compiled.
    handler_depth: usize,
    chunk: Chunk,
    /// Slots used by the function being compiled, parameters included.
    slot_count: u16,
    /// Counter for compiler-generated temporaries.
    temp_counter: u16,
    /// Compiling parameter initializers where `arguments` is already bound.
    binds_arguments: bool,
    /// Slot holding the completion value of the script, if it has one.
    program_result: Option<u16>,
    /// Label of the loop about to be compiled (`out: for (…)`).
    pending_label: Option<Name>,
    /// Name for the anonymous function or class about to be compiled.
    pending_name: Option<Name>,
    /// Block functions that are `var`s too, by address.
    annex: BTreeSet<usize>,
    /// The function about to be compiled is a declaration: its name belongs to
    /// the scope around it.
    is_declaration: bool,
    /// Where a nullish value leaves the optional chains being compiled, with
    /// one value on the stack or with two.
    chains: Vec<[Vec<usize>; 2]>,
    /// Whether this code runs in strict mode.
    strict: bool,
    /// The function being compiled is an `async function*`.
    async_generator: bool,
    /// Iteration environments currently active in this function.
    env_layers: u16,
    /// Slots of this function that hold `let`/`const` bindings.
    let_slots: Vec<u16>,
    /// The class being compiled has fields, which its constructor creates.
    has_fields: bool,
    /// Whether the class being compiled has private methods or accessors.
    has_private: bool,
    /// Where the source calls `eval`.
    evals: Vec<usize>,
    /// Where the stack was at the start.
    stack: usize,
    /// For a direct `eval`: the code around may call `super()`, or is a field
    /// initialiser. `next_*` is for the function about to be compiled.
    super_call: bool,
    in_field: bool,
    /// Compiling `eval` code, and the names it declares for itself, which come
    /// before those of the code around.
    eval: bool,
    eval_own: BTreeSet<Name>,
    next_super_call: bool,
    next_field: bool,
    /// The next function creates the fields before anything else.
    fields_first: bool,
    /// A module's imported bindings, read from their exporter at each use.
    imports: Rc<NameMap<(usize, Option<Name>)>>,
    source: Rc<str>,
    script: Rc<Script>,
    /// Those of `script`, for as long as this compiles.
    names: Names,
    /// Some scope has a `with`.
    any_with: bool,
    /// Lists of instructions to write the next functions in.
    spare: Vec<Vec<Op>>,
}

/// A parameter, with or without a default, called `arguments`.
fn is_arguments(pattern: &Pattern) -> bool {
    match pattern {
        Pattern::Ident(name) => *name == names::ARGUMENTS,
        Pattern::Default { target, .. } | Pattern::Rest(target) => is_arguments(target),
        _ => false,
    }
}

impl Compiler {
    pub fn new() -> Compiler {
        Compiler {
            imports: Rc::default(),
            source: Rc::from(""),
            script: Rc::default(),
            names: Names::default(),
            any_with: false,
            spare: Vec::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            finalizers: Vec::new(),
            async_generator: false,
            handler_depth: 0,
            chunk: Chunk::default(),
            slot_count: 0,
            temp_counter: 0,
            program_result: None,
            pending_label: None,
            pending_name: None,
            annex: BTreeSet::new(),
            is_declaration: false,
            chains: Vec::new(),
            strict: false,
            env_layers: 0,
            binds_arguments: false,
            let_slots: Vec::new(),
            has_fields: false,
            has_private: false,
            evals: Vec::new(),
            stack: crate::stack_floor(crate::MAX_NEST_BYTES),
            super_call: false,
            in_field: false,
            eval: false,
            eval_own: BTreeSet::new(),
            next_super_call: false,
            next_field: false,
            fields_first: false,
        }
    }

    /// Compile a whole script. The script body is a function of its own.
    /// A script whose value is the module's factory function.
    pub fn compile_module(module: crate::parser::Module) -> Result<Chunk, JsError> {
        let program = Program {
            evals: Vec::new(),
            body: alloc::vec![Stmt::Expr(Expr::Function(Box::new(module.function)))],
            source: module.source,
            script: module.script,
        };
        Compiler::compile_with(&program, module.bindings, true)
    }

    pub fn compile_program(program: &Program, stack: usize) -> Result<Chunk, JsError> {
        let strict = has_use_strict(&program.body);
        Compiler::compile_in(program, NameMap::default(), strict, None, None, stack)
    }

    /// What the statements of `program` declare at its top with `var` or a
    /// function. A block function does not stand against a name in `taken`.
    fn vars_of(program: &Program, taken: Vec<Name>, strict: bool) -> Vec<Name> {
        let mut vars = Compiler::new();
        vars.scopes.push(Scope::function());
        vars.strict = strict;
        vars.hoist_vars(&program.body, taken);
        vars.scopes[0].declared().map(|(name, _)| name).collect()
    }

    /// The names eval code declares with `var` or a function.
    pub fn var_names_of(program: &Program) -> Vec<String> {
        let names = program.script.names.borrow();
        let mut vars: Vec<String> = (Compiler::vars_of(program, Vec::new(), false).into_iter())
            .map(|name| String::from(names.str(name)))
            .collect();
        vars.sort_unstable();
        vars
    }

    /// What a script declares at its top: lexical, `var`-scoped and function
    /// names. A block function does not stand against a name in `taken`.
    pub(crate) fn script_names(program: &Program, taken: Vec<String>) -> [Vec<String>; 3] {
        let mut names = program.script.names.borrow_mut();
        let taken = taken.iter().map(|name| names.intern(name)).collect();
        let vars = Compiler::vars_of(program, taken, has_use_strict(&program.body));
        let functions = program
            .body
            .iter()
            .filter(|s| matches!(s, Stmt::Function(_)));
        let text = |list: Vec<Name>| list.iter().map(|&n| String::from(names.str(n))).collect();
        let mut vars: Vec<String> = text(vars);
        vars.sort_unstable();
        [
            text(lexical_names(&program.body)),
            vars,
            text(functions.flat_map(crate::parser::declared_names).collect()),
        ]
    }

    /// The code of a direct `eval`. The global `scope` holds an object with
    /// the names it sees.
    pub fn compile_eval(
        program: &Program,
        scope: Option<&str>,
        strict: bool,
        binds_arguments: bool,
        stack: usize,
        outer_vars: bool,
    ) -> Result<Chunk, JsError> {
        // Parameter initializers cannot declare over the `arguments` in scope.
        if binds_arguments {
            if Compiler::vars_of(program, Vec::new(), false).contains(&names::ARGUMENTS) {
                let message = "SyntaxError: `arguments` cannot be declared here";
                return Err(JsError::new(String::from(message), 0, 0));
            }
        }
        let strict = strict || has_use_strict(&program.body);
        Compiler::compile_in(
            program,
            NameMap::default(),
            strict,
            scope,
            Some(outer_vars),
            stack,
        )
    }

    fn compile_with(
        program: &Program,
        imports: NameMap<(usize, Option<Name>)>,
        strict: bool,
    ) -> Result<Chunk, JsError> {
        let floor = crate::stack_floor(crate::MAX_NEST_BYTES);
        Compiler::compile_in(program, imports, strict, None, None, floor)
    }

    fn compile_in(
        program: &Program,
        imports: NameMap<(usize, Option<Name>)>,
        strict: bool,
        scope: Option<&str>,
        eval_vars: Option<bool>,
        stack: usize,
    ) -> Result<Chunk, JsError> {
        let mut compiler = Compiler::new();
        compiler.stack = stack;
        compiler.imports = Rc::new(imports);
        compiler.source = program.source.clone();
        compiler.script = program.script.clone();
        compiler.names = program.script.names.take();
        compiler.evals = program.evals.clone();
        let done = compiler.program(program, strict, scope, eval_vars);
        program.script.names.replace(compiler.names);
        done.map(|()| compiler.chunk)
    }

    fn program(
        &mut self,
        program: &Program,
        strict: bool,
        scope: Option<&str>,
        eval_vars: Option<bool>,
    ) -> Result<(), JsError> {
        self.strict = strict;
        self.scopes.push(Scope::function());
        // Slot 0 is `this`, as in a function: at the top level of a classic
        // script it is the page's `window` (set by the host through
        // `Engine::set_global_this`).
        self.declare(names::THIS);
        self.strict = strict;
        self.hoist_vars(&program.body, Vec::new());
        let mut hoisted: Vec<(u16, Name)> = core::mem::take(&mut self.scopes[0].names)
            .iter()
            .filter_map(|(name, v)| Some((v.slot?, name)))
            .collect();
        hoisted.sort_unstable();
        self.scopes[0].variable(names::THIS).slot = Some(0);
        let mut declared = hoisted.split_off(1);
        if !(eval_vars.is_some() && strict) {
            // A function's `eval` has declared them already, see `var_names_of`.
            let outer_vars = eval_vars == Some(true);
            for (_, name) in declared.drain(..) {
                if !outer_vars {
                    let index = self.text(name);
                    self.chunk
                        .push(Op::DeclareGlobal(index, eval_vars.is_some()));
                }
            }
        }
        self.slot_count = 1 + declared.len() as u16;
        if let Some(scope) = scope {
            let scope = self.names.intern(scope);
            let index = self.text(scope);
            self.chunk.push(Op::GetGlobal(index));
            self.enter_with(true);
        }
        // Eval code keeps what it declares to itself: `let`, and all if strict.
        self.eval = eval_vars.is_some();
        for (slot, name) in declared {
            self.eval_own.insert(name);
            self.scopes[0].variable(name).slot = Some(slot);
        }
        self.statements(&program.body).map_err(early)?;
        if let Some(slot) = self.program_result {
            self.chunk.push(Op::GetLocal(slot));
        } else {
            self.chunk.push(Op::Undefined);
        }
        self.chunk.push(Op::Return);
        self.chunk.n_locals = self.slot_count;
        self.chunk.let_slots = core::mem::take(&mut self.let_slots);
        self.chunk.fuse();
        Ok(())
    }

    /// The constant `name` is.
    fn text(&mut self, name: Name) -> u32 {
        self.chunk.string(name, &mut self.names)
    }

    // ------------------------------------------------------------------ scopes

    fn push_block(&mut self) {
        self.scopes.push(Scope::default());
    }

    /// Declare a `let`/`const` binding: its slot starts uninitialised.
    fn declare_let(&mut self, name: Name) -> u16 {
        let next = self.slot_count;
        let slot = self.declare(name);
        if let Some(scope) = self.scopes.last_mut() {
            scope.variable(name).is_let = true;
        }
        if slot == next || !self.let_slots.contains(&slot) {
            self.let_slots.push(slot);
        }
        slot
    }

    /// `var` is function-scoped: declare every declaration in nested blocks
    /// before compiling statements, so a closure compiled earlier still sees
    /// the slot. Nested functions and classes are separate scopes.
    /// `blocked`: the parameter names, which annex B leaves alone.
    fn hoist_vars(&mut self, body: &[Stmt], mut blocked: Vec<Name>) {
        blocked.extend(lexical_names(body));
        for statement in body {
            self.hoist_vars_stmt(statement, &mut blocked, false);
        }
    }

    /// `blocked` are the lexical names around; a function `nested` in a block
    /// only becomes a `var` too (annex B.3.3) when none of them is its own.
    fn hoist_block(&mut self, parts: &[&[Stmt]], blocked: &mut Vec<Name>) {
        let outer = blocked.len();
        for part in parts {
            blocked.extend(lexical_names(part));
        }
        let body = || parts.iter().copied().flatten();
        let here = blocked.len();
        for statement in body() {
            if let Stmt::Function(function) = statement {
                // Its own block's functions do not stand in its way.
                let own = blocked.split_off(here);
                self.hoist_vars_stmt(statement, blocked, true);
                blocked.extend(own);
                blocked.extend(function.name);
            }
        }
        for statement in body() {
            if !matches!(statement, Stmt::Function(_)) {
                self.hoist_vars_stmt(statement, blocked, true);
            }
        }
        blocked.truncate(outer);
    }

    fn hoist_vars_stmt(&mut self, statement: &Stmt, blocked: &mut Vec<Name>, nested: bool) {
        match statement {
            Stmt::Var(declaration) if declaration.kind == VarKind::Var => {
                for declarator in &declaration.decls {
                    self.declare_var_pattern(&declarator.pattern);
                }
            }
            // Function names too, also inside blocks: a function compiled
            // earlier must not resolve them as globals.
            Stmt::Function(function) => {
                let Some(name) = function.name else { return };
                if !nested {
                    self.declare_var(name);
                } else if !self.strict
                    && !function.is_async
                    && !function.is_generator
                    && !blocked.contains(&name)
                {
                    self.declare_var(name);
                    self.annex.insert(core::ptr::from_ref(&**function) as usize);
                }
            }
            Stmt::Block(body) | Stmt::FreshBlock(body) => self.hoist_block(&[body], blocked),
            Stmt::If {
                consequent,
                alternate,
                ..
            } => {
                self.hoist_vars_stmt(consequent, blocked, nested);
                let mut rest = alternate.as_deref();
                while let Some(Stmt::If {
                    consequent,
                    alternate,
                    ..
                }) = rest
                {
                    self.hoist_vars_stmt(consequent, blocked, nested);
                    rest = alternate.as_deref();
                }
                if let Some(last) = rest {
                    self.hoist_vars_stmt(last, blocked, nested);
                }
            }
            Stmt::For { init, body, .. } => {
                if let Some(ForInit::Var(declaration)) = init.as_deref()
                    && declaration.kind == VarKind::Var
                {
                    for declarator in &declaration.decls {
                        self.declare_var_pattern(&declarator.pattern);
                    }
                }
                let outer = blocked.len();
                if let Some(ForInit::Var(d)) = init.as_deref()
                    && d.kind != VarKind::Var
                {
                    d.decls
                        .iter()
                        .for_each(|d| crate::parser::bound(&d.pattern, blocked));
                }
                self.hoist_vars_stmt(body, blocked, nested);
                blocked.truncate(outer);
            }
            Stmt::ForInOf { left, body, .. } => {
                if let ForInit::Var(declaration) = &**left
                    && declaration.kind == VarKind::Var
                {
                    for declarator in &declaration.decls {
                        self.declare_var_pattern(&declarator.pattern);
                    }
                }
                let outer = blocked.len();
                if let ForInit::Var(d) = &**left
                    && d.kind != VarKind::Var
                {
                    d.decls
                        .iter()
                        .for_each(|d| crate::parser::bound(&d.pattern, blocked));
                }
                self.hoist_vars_stmt(body, blocked, nested);
                blocked.truncate(outer);
            }
            Stmt::While { body, .. }
            | Stmt::DoWhile { body, .. }
            | Stmt::Labeled { body, .. }
            | Stmt::With { body, .. } => self.hoist_vars_stmt(body, blocked, nested),
            Stmt::Try {
                block,
                handler,
                finalizer,
            } => {
                self.hoist_block(&[block], blocked);
                if let Some(handler) = handler {
                    let outer = blocked.len();
                    if let Some(param @ (Pattern::Array(_) | Pattern::Object(_))) = &handler.param {
                        crate::parser::bound(param, blocked);
                    }
                    self.hoist_block(&[&handler.body], blocked);
                    blocked.truncate(outer);
                }
                if let Some(finalizer) = finalizer {
                    self.hoist_block(&[finalizer], blocked);
                }
            }
            Stmt::Switch { cases, .. } => {
                // Its clauses are one block.
                let parts: Vec<&[Stmt]> = cases.iter().map(|case| &case.body[..]).collect();
                self.hoist_block(&parts, blocked);
            }
            _ => {}
        }
    }

    fn declare_var_pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Ident(name) => {
                self.declare_var(*name);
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
                            self.declare_var(*name);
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
                self.declare_let(*name);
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
                            self.declare_let(*name);
                        }
                        ObjectPatternProp::Shorthand { name, .. } => {
                            self.declare_let(*name);
                        }
                    }
                }
            }
            Pattern::Rest(inner) => self.declare_pattern_lets(inner),
            Pattern::Default { target, .. } => self.declare_pattern_lets(target),
        }
    }

    /// Is `name` a block-scoped binding that may still be in the TDZ?
    fn is_let_binding(&self, name: Name) -> bool {
        let mut scopes = self.scopes.iter().rev();
        let found = scopes.find_map(|scope| scope.names.get(name).filter(|v| v.slot.is_some()));
        found.is_some_and(|v| v.is_let)
    }

    /// A scope the VM backs with a new environment (loop iterations).
    fn push_env_block(&mut self) {
        self.scopes.push(Scope {
            is_env: true,
            ..Scope::default()
        });
    }

    fn push_var_block(&mut self) {
        self.scopes.push(Scope {
            is_var: true,
            ..Scope::default()
        });
    }

    fn push_function(&mut self) {
        self.scopes.push(Scope::function());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    /// Declare `name` in the current block, giving it a new slot.
    fn declare(&mut self, name: Name) -> u16 {
        let index = self.scopes.len().saturating_sub(1);
        self.declare_in(index, name)
    }

    fn declare_in(&mut self, index: usize, name: Name) -> u16 {
        // `var` hoisting and the parameter list can name the same variable;
        // it is one slot.
        let next = self.slot_count;
        let slot = *self.scopes[index].variable(name).slot.get_or_insert(next);
        self.slot_count += u16::from(slot == next);
        slot
    }

    /// `var` belongs to the nearest function or body varEnv (or the program),
    /// never to a block such as a `for` head or a nested `{}`.
    fn declare_var(&mut self, name: Name) -> u16 {
        let index = self
            .scopes
            .iter()
            .rposition(|scope| scope.is_var)
            .unwrap_or(0);
        self.declare_in(index, name)
    }

    /// A slot the compiler uses to keep a value across evaluation.
    fn temporary(&mut self) -> u16 {
        self.temp_counter += 1;
        self.declare(Name::temporary(u32::from(self.temp_counter)))
    }

    fn resolve(&self, name: Name) -> Resolved {
        let mut hops = 0u16;
        for scope in self.scopes.iter().rev() {
            if let Some(slot) = scope.slot(name) {
                return if hops == 0 {
                    Resolved::Local(slot)
                } else {
                    Resolved::Outer(hops, slot)
                };
            }
            if scope.is_function || scope.is_env {
                hops += 1;
            }
        }
        Resolved::Global
    }

    /// Makes the object on the stack the `with` object of the current scope.
    fn enter_with(&mut self, is_eval: bool) {
        if !is_eval {
            self.chunk.push(Op::ToObject);
        }
        let variable = alloc::format!(" with{}", self.scopes.len());
        let variable = self.names.intern(&variable);
        self.any_with = true;
        let slot = self.declare(variable);
        self.chunk.push(Op::SetLocal(slot));
        self.chunk.push(Op::Pop);
        if let Some(scope) = self.scopes.last_mut() {
            scope.with = Some(With {
                variable,
                is_eval,
                vars: false,
            });
        }
    }

    /// Where a direct `eval` in this function will keep the `var`s it adds.
    fn eval_vars(&mut self) -> Result<(), JsError> {
        let variable = alloc::format!("$iron_vars{}", self.scopes.len());
        let variable = self.names.intern(&variable);
        self.any_with = true;
        let slot = self.declare(variable);
        self.expression(&Expr::Object(alloc::vec![ObjectProp::KeyValue {
            key: PropKey::Ident(names::PROTO),
            value: Expr::Null,
        }]))?;
        self.chunk.push(Op::SetLocal(slot));
        self.chunk.push(Op::Pop);
        if let Some(scope) = self.scopes.last_mut() {
            scope.with = Some(With {
                variable,
                is_eval: true,
                vars: true,
            });
        }
        Ok(())
    }

    /// The `with` objects that may have `name`, before its own declaration.
    fn withs(&self, name: Name) -> Vec<With> {
        let mut found = Vec::new();
        if !self.any_with || self.names.str(name).starts_with([' ', '@']) {
            return found;
        }
        let hidden = matches!(name, names::THIS | names::NEW_TARGET);
        for scope in self.scopes.iter().rev() {
            if let Some(with) = &scope.with
                && (with.is_eval || !hidden)
                && !(with.is_eval && self.eval_own.contains(&name))
                // Eval's vars never cover a name the function declares.
                && !(with.vars && (hidden || scope.has(name)))
            {
                found.push(*with);
                if hidden {
                    break;
                }
            }
            if scope.has(name) {
                break;
            }
        }
        found
    }

    /// Emits `hit` for the first `with` object that has `name`, or else `miss`.
    /// Both leave one value more or the same on the stack.
    fn through_withs(
        &mut self,
        name: Name,
        mut hit: impl FnMut(&mut Compiler, &With, u32),
        miss: impl FnOnce(&mut Compiler),
    ) {
        let mut ends = Vec::new();
        for with in self.withs(name) {
            let key = self.text(name);
            self.chunk.push(Op::Const(key));
            self.load_with(&with);
            self.chunk
                .push(if with.is_eval { Op::In } else { Op::WithHas });
            let next = self.chunk.emit_jump(Op::JumpIfFalse(0));
            self.chunk.push(Op::Pop);
            hit(self, &with, key);
            ends.push(self.chunk.emit_jump(Op::Jump(0)));
            self.chunk.patch_jump(next);
            self.chunk.push(Op::Pop);
        }
        miss(self);
        for end in ends {
            self.chunk.patch_jump(end);
        }
    }

    /// `delete name`: a binding stays, a property of a `with` object or of the
    /// global one goes if it may.
    fn delete_name(&mut self, name: Name) {
        self.through_withs(
            name,
            |this, with, key| {
                this.load_with(with);
                this.chunk.push(Op::Const(key));
                this.chunk.push(Op::Delete(false));
            },
            |this| {
                if this.imports.contains(name) || !matches!(this.resolve(name), Resolved::Global) {
                    this.chunk.push(Op::False);
                    return;
                }
                let global = this.text(names::GLOBAL_THIS);
                let key = this.text(name);
                this.chunk.push(Op::GetGlobalOrUndefined(global));
                this.chunk.push(Op::Const(key));
                this.chunk.push(Op::Delete(false));
            },
        );
    }

    fn load_with(&mut self, with: &With) {
        let resolved = self.resolve(with.variable);
        self.load_plain(&resolved, with.variable);
    }

    /// Reads a property of a `with` object; with `method`, over its `this`.
    fn read_with(&mut self, with: &With, key: u32, method: bool) {
        if method && with.is_eval {
            self.chunk.push(Op::Undefined);
        }
        self.load_with(with);
        if method && !with.is_eval {
            self.chunk.push(Op::Dup);
        }
        self.chunk.push(Op::Const(key));
        self.chunk.push(if with.is_eval {
            Op::GetProp
        } else {
            Op::WithGet(self.strict)
        });
    }

    /// `eval(…)`, whose code sees the names around the call: each one goes with
    /// a pair of functions that read and write it.
    fn direct_eval(&mut self, args: &[Argument]) -> Result<(), JsError> {
        let mut seen: Vec<Name> = Vec::new();
        let skipped = self.scopes[0].with.is_none() && !self.eval;
        let text = |name: Name| self.names.str(name);
        for scope in &self.scopes[usize::from(skipped)..] {
            let mut here: Vec<Name> = scope.declared().map(|(name, _)| name).collect();
            here.retain(|&name| !text(name).starts_with([' ', '@']) && !seen.contains(&name));
            here.sort_unstable_by_key(|&name| text(name));
            seen.extend(here);
        }
        seen.extend(self.imports.iter().map(|(name, _)| name));
        let mut source = String::from("({'this':[()=>this],");
        for name in seen {
            match text(name) {
                "this" | "new.target" => {}
                name if name.starts_with("$iron_vars") => {}
                "arguments" => source.push_str("arguments:[()=>arguments],"),
                name => source.push_str(&alloc::format!(
                    "{name}:[()=>{name},$iron_v=>{name}=$iron_v],"
                )),
            }
        }
        let new_target = |scope: &Scope| scope.has(names::NEW_TARGET);
        if self.scopes.iter().any(new_target) {
            source.push_str("'new.target':[()=>new.target],");
        }
        for (set, marker) in [
            (self.strict, "'@strict':0,"),
            (self.super_call, "'@super':0,"),
            (self.in_field, "'@field':0,"),
        ] {
            if set {
                source.push_str(marker);
            }
        }
        // Innermost first: that one takes the new names.
        let vars: Vec<&str> = self
            .scopes
            .iter()
            .rev()
            .filter_map(|scope| scope.with.as_ref().filter(|with| with.vars))
            .map(|with| text(with.variable))
            .collect();
        if !vars.is_empty() {
            let list = vars.join(",");
            source.push_str(&alloc::format!("'@vars':[()=>[{list}]],"));
        }
        if self.binds_arguments {
            source.push_str("'@arguments':0,");
        }
        // A sloppy eval's `var` may not redeclare a lexical name on its way out.
        for scope in self.scopes.iter().rev() {
            // `is_let` ends once a name is initialised; its slot is kept.
            let mut lexical: Vec<&str> = (scope.declared())
                .filter(|&(name, slot)| {
                    scope.is_let(name) || scope.is_const(name) || self.let_slots.contains(&slot)
                })
                .map(|(name, _)| text(name))
                .collect();
            lexical.sort_unstable();
            for name in lexical {
                source.push_str(&alloc::format!("'@lex {name}':0,"));
            }
            if scope.is_function || scope.is_var {
                break;
            }
        }
        source.push_str("})");
        let context = crate::parser::EvalContext {
            new_target: true,
            ..Default::default()
        };
        let table = crate::parser::parse_eval_with(&source, &mut self.names, context, &|_| true)?;
        self.names = table.script.names.take();
        let index = self.text(names::IRON_EVAL);
        self.chunk.push(Op::GetGlobal(index));
        if let Some(Stmt::Expr(table)) = table.body.first() {
            self.expression(table)?;
        }
        let mut private_names: Vec<Name> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.declared().map(|(name, _)| name))
            .filter(|name| name.is_private())
            .collect();
        private_names.sort_by_key(|&name| self.names.str(name));
        for name in private_names {
            let marker = self.private_marker(name);
            self.chunk.push(Op::Const(marker));
            self.push_private_key(name);
            self.chunk.push(Op::ObjectSet);
        }
        let count = self.arguments(args)?.unwrap_or(1);
        self.chunk.push(Op::Call(count + 1));
        Ok(())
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

    fn declare_consts(&mut self, declaration: &VarDecl) {
        if declaration.kind == VarKind::Const
            && let Some(scope) = self.scopes.last_mut()
        {
            let mut found = Vec::new();
            for declarator in &declaration.decls {
                crate::parser::bound(&declarator.pattern, &mut found);
            }
            for name in found {
                scope.variable(name).is_const = true;
            }
        }
    }

    fn push_return(&mut self, tail: bool) {
        let tail = tail && self.strict && self.finalizers.is_empty();
        self.chunk
            .push(if tail { Op::TailReturn } else { Op::Return });
    }

    fn statements(&mut self, body: &[Stmt]) -> Result<(), JsError> {
        // Declarations exist before the first statement: `var` initialised,
        // `let`, `const` and `class` in the TDZ.
        for statement in body {
            if let Stmt::Var(declaration) = statement {
                self.declare_consts(declaration);
            }
            if let Stmt::Class(class) = statement
                && let Some(name) = class.name
            {
                if self.scopes.len() == 1 && !self.eval {
                    let index = self.text(name);
                    self.chunk.push(Op::GlobalTdz(index));
                } else {
                    if self.scopes.len() == 1 {
                        self.eval_own.insert(name);
                    }
                    self.declare_let(name);
                }
            }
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
                            self.declare_var(*name);
                        }
                    } else if self.scopes.len() == 1 && !self.eval {
                        if let Pattern::Ident(name) = &declarator.pattern {
                            let index = self.text(*name);
                            self.chunk.push(Op::GlobalTdz(index));
                        }
                    } else {
                        if self.scopes.len() == 1 {
                            let names = crate::parser::declared_names(statement);
                            self.eval_own.extend(names);
                        }
                        self.declare_pattern_lets(&declarator.pattern);
                    }
                }
            }
        }
        // In a block a function has a binding of that block.
        if self.scopes.last().is_some_and(|scope| !scope.is_function) {
            for statement in body {
                if let Stmt::Function(function) = statement
                    && let Some(name) = function.name
                {
                    self.declare(name);
                }
            }
        }
        for statement in body {
            if matches!(statement, Stmt::Function(_)) {
                self.statement(statement)?;
            }
        }
        for statement in body {
            if let Stmt::Function(function) = statement {
                // Where it is written, the `var` of annex B takes its value.
                if self
                    .annex
                    .contains(&(core::ptr::from_ref(&**function) as usize))
                    && let Some(name) = function.name
                {
                    self.copy_to_var(name);
                }
                continue;
            }
            self.statement(statement)?;
        }
        Ok(())
    }

    fn copy_to_var(&mut self, name: Name) {
        let inner = self.resolve(name);
        self.load_plain(&inner, name);
        let function = self
            .scopes
            .iter()
            .rposition(|scope| scope.is_function)
            .unwrap_or(0);
        let hidden: Vec<_> = self.scopes[function + 1..]
            .iter_mut()
            .map(|scope| core::mem::take(scope.variable(name)))
            .collect();
        let outer = self.resolve(name);
        // In `eval` code the var is one of the code around, behind its `with`.
        if self.eval {
            self.store_resolved(&outer, name);
        } else {
            self.store_slot(&outer, name);
        }
        self.chunk.push(Op::Pop);
        for (scope, entry) in self.scopes[function + 1..].iter_mut().zip(hidden) {
            *scope.variable(name) = entry;
        }
    }

    fn statement(&mut self, statement: &Stmt) -> Result<(), JsError> {
        self.descend()?;
        match statement {
            Stmt::Empty | Stmt::Debugger => Ok(()),
            Stmt::Block(body) => {
                self.push_block();
                let result = self.statements(body);
                self.pop_scope();
                result
            }
            Stmt::FreshBlock(body) => {
                let spec_index = self.chunk.loop_envs.len();
                self.chunk.loop_envs.push(crate::bytecode::LoopEnv {
                    start: self.slot_count,
                    end: 0,
                    copy: Vec::new(),
                });
                self.push_env_block();
                self.chunk.push(Op::LoopEnter(spec_index as u32));
                self.env_layers += 1;
                self.statements(body)?;
                self.env_layers -= 1;
                self.chunk.push(Op::LoopExit);
                self.chunk.loop_envs[spec_index].end = self.slot_count;
                self.pop_scope();
                Ok(())
            }
            Stmt::Expr(expr) => {
                // The value of a script or `eval` (ECMA-262 completion value).
                if !self.in_script_completion() {
                    return self.effect(expr);
                }
                self.expression(expr)?;
                self.store_completion();
                Ok(())
            }
            Stmt::Var(declaration) => self.var_declaration(declaration),
            Stmt::Function(function) => {
                let name = function
                    .name
                    .ok_or_else(|| JsError::new("anonymous function declaration", 0, 0))?;
                self.is_declaration = true;
                let proto = self.compile_function(function)?;
                let index = self.chunk.function(proto);
                self.chunk.push(Op::MakeClosure(index));
                self.store_binding(name);
                self.chunk.push(Op::Pop);
                Ok(())
            }
            Stmt::Class(class) => {
                self.descend()?;
                self.class(class)?;
                if let Some(name) = class.name {
                    self.store_binding(name)
                }
                self.chunk.push(Op::Pop);
                Ok(())
            }
            Stmt::If { .. } => self.if_chain(statement),
            Stmt::While { test, body } => {
                self.reset_completion();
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
                    iterator: None,
                });
                self.statement(body)?;
                self.chunk.emit_loop(start);
                self.close_loop(exit, true)
            }
            Stmt::DoWhile { body, test } => {
                self.reset_completion();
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
                    iterator: None,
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
                closures,
            } => {
                self.reset_completion();
                let let_head = *closures
                    && matches!(init.as_deref(), Some(ForInit::Var(declaration)) if declaration.kind != VarKind::Var);
                if let_head {
                    return self.for_let_loop(
                        init.as_deref(),
                        test.as_deref(),
                        update.as_deref(),
                        body,
                    );
                }
                self.push_block();
                if let Some(init) = init {
                    match &**init {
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
                    iterator: None,
                });
                self.statement(body)?;
                let update_target = self.chunk.len();
                if let Some(context) = self.loops.last_mut() {
                    context.continue_target = Some(update_target);
                }
                if let Some(update) = update {
                    self.effect(update)?;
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
                closures,
            } => {
                self.reset_completion();
                if *closures
                    && let ForInit::Var(declaration) = &**left
                    && declaration.kind != VarKind::Var
                {
                    self.for_in_of_let(declaration, right, *of, body)
                } else {
                    self.for_in_of(left, right, *of, body)
                }
            }
            Stmt::Return(argument) => {
                if self.scopes.len() == 1 {
                    return Err(JsError::new("return outside a function", 0, 0));
                }
                match argument {
                    Some(argument) => {
                        self.expression(argument)?;
                        self.await_generated();
                    }
                    None => {
                        self.chunk.push(Op::Undefined);
                    }
                }
                self.leave(0, 0, 0)?;
                let tail = argument.as_ref().is_some_and(calls_last) && self.handler_depth == 0;
                self.push_return(tail);
                Ok(())
            }
            Stmt::Throw(argument) => {
                self.expression(argument)?;
                self.chunk.push(Op::Throw);
                Ok(())
            }
            Stmt::Break(label) => {
                let index = self.find_loop(*label, false)?;
                let finalizer_depth = self.loops[index].finalizer_depth;
                let handler_depth = self.loops[index].handler_depth;
                self.leave(index, finalizer_depth, handler_depth)?;
                let layers = self.env_layers.saturating_sub(self.loops[index].env_layers);
                for _ in 0..layers {
                    self.chunk.push(Op::LoopExit);
                }
                let position = self.chunk.emit_jump(Op::Jump(0));
                self.loops[index].breaks.push(position);
                Ok(())
            }
            Stmt::Continue(label) => {
                let index = self.find_loop(*label, true)?;
                let finalizer_depth = self.loops[index].finalizer_depth;
                let handler_depth = self.loops[index].handler_depth;
                self.leave(index + 1, finalizer_depth, handler_depth)?;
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
                    self.pending_label = Some(*label);
                    return self.statement(body);
                }
                self.loops.push(LoopContext {
                    label: Some(*label),
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_target: None,
                    is_loop: false,
                    env_layers: self.env_layers,
                    own_env: false,
                    finalizer_depth: self.finalizers.len(),
                    handler_depth: self.handler_depth,
                    iterator: None,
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
                self.expression(object)?;
                self.reset_completion();
                self.push_block();
                self.enter_with(false);
                self.statement(body)?;
                self.pop_scope();
                Ok(())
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
    /// The expression a `for-in` or `for-of` walks: the names the loop
    /// declares are already in scope there, and not yet initialised.
    fn head_expression(
        &mut self,
        declaration: Option<&VarDecl>,
        right: &Expr,
    ) -> Result<(), JsError> {
        let Some(declaration) = declaration.filter(|d| d.kind != VarKind::Var) else {
            return self.expression(right);
        };
        self.push_block();
        for declarator in &declaration.decls {
            self.declare_pattern_lets(&declarator.pattern);
        }
        let result = self.expression(right);
        self.scopes.pop();
        result
    }

    fn for_in_of_let(
        &mut self,
        declaration: &VarDecl,
        right: &Expr,
        of: bool,
        body: &Stmt,
    ) -> Result<(), JsError> {
        let spec_index = self.chunk.loop_envs.len() as u32;
        self.chunk.loop_envs.push(crate::bytecode::LoopEnv {
            start: self.slot_count,
            end: 0,
            copy: Vec::new(),
        });
        self.push_env_block();
        self.chunk.push(Op::LoopEnter(spec_index));
        // The iterator state lives in the loop environment and is copied into
        // each iteration, so `IterNext` always finds it in the current frame.
        self.head_expression(Some(declaration), right)?;
        self.chunk
            .push(if of { Op::IterNew } else { Op::ForInKeys });
        let iter = self.temporary();
        self.chunk.push(Op::SetLocal(iter));
        self.chunk.push(Op::Pop);

        let Some(pattern) = declaration.decls.first().map(|first| &first.pattern) else {
            return Err(JsError::new("invalid for-in declaration", 0, 0));
        };
        self.declare_pattern_lets(pattern);
        if declaration.kind == VarKind::Const {
            self.declare_consts(declaration);
        }
        let value = self.temporary();

        let abort = of.then(|| self.guard_iterator());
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
            iterator: of.then_some((iter, self.env_layers + 1)),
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
        self.chunk.push(Op::SetLocal(value));
        self.chunk.push(Op::Pop);
        self.destructure(pattern, value)?;
        self.statement(body)?;
        if let Some(context) = self.loops.last_mut() {
            context.continue_target = Some(step);
        }
        self.chunk.emit_loop(step);

        let exit_label = self.chunk.len();
        self.patch_to(done, exit_label);
        self.chunk.push(Op::LoopExit);
        self.env_layers -= 1;
        let end = self.slot_count;
        if let Some(spec) = self.chunk.loop_envs.get_mut(spec_index as usize) {
            spec.end = end;
            spec.copy = alloc::vec![(iter, iter)];
        }
        let unreachable = self.chunk.emit_jump(Op::Jump(0));
        self.close_loop(unreachable, false)?;
        if let Some(abort) = abort {
            self.unguard_iterator(abort, iter);
        }
        self.pop_scope();
        Ok(())
    }

    /// `for (let i = …; …; …)`: each iteration gets its own environment, so
    /// closures created in the body keep that iteration's value.
    fn for_let_loop(
        &mut self,
        init: Option<&ForInit>,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
    ) -> Result<(), JsError> {
        let spec_index = self.chunk.loop_envs.len() as u32;
        self.chunk.loop_envs.push(crate::bytecode::LoopEnv {
            start: self.slot_count,
            end: 0,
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
            iterator: None,
        });
        self.env_layers += 1;
        self.statement(body)?;
        let update_target = self.chunk.len();
        if let Some(context) = self.loops.last_mut() {
            context.continue_target = Some(update_target);
        }
        self.chunk.push(Op::LoopNext(spec_index));
        if let Some(update) = update {
            self.effect(update)?;
        }
        self.chunk.emit_loop(start);

        let exit_label = self.chunk.len();
        if let Some(exit) = conditional_exit {
            self.patch_to(exit, exit_label);
            self.chunk.push(Op::Pop);
        }
        self.chunk.push(Op::LoopExit);
        self.env_layers -= 1;
        let unreachable = self.chunk.emit_jump(Op::Jump(0));
        // The head's variables live in this environment: their slots are the
        // ones the body may look up at hop 0.
        let slots: Vec<u16> = self
            .scopes
            .last()
            .map(|scope| scope.declared().map(|(_, slot)| slot).collect())
            .unwrap_or_default();
        let end = self.slot_count;
        if let Some(spec) = self.chunk.loop_envs.get_mut(spec_index as usize) {
            spec.end = end;
            spec.copy = slots.iter().map(|slot| (*slot, *slot)).collect();
        }
        self.close_loop(unreachable, false)?;
        self.pop_scope();
        Ok(())
    }

    fn close_loop(&mut self, exit: usize, conditional: bool) -> Result<(), JsError> {
        let context = self.loops.pop().expect("loop context");
        if conditional {
            // The test jumped here with its value still on the stack.
            self.chunk.patch_jump(exit);
            self.chunk.push(Op::Pop);
        }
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
        if !conditional {
            self.patch_to(exit, target);
        }
        Ok(())
    }

    fn find_loop(&self, label: Option<Name>, is_continue: bool) -> Result<usize, JsError> {
        for (index, context) in self.loops.iter().enumerate().rev() {
            match label {
                Some(label) => {
                    if context.label == Some(label) {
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
    fn store_binding(&mut self, name: Name) {
        self.through_withs(name, Compiler::write_with, |this| this.bind(name));
    }

    /// Writes the value on the stack to a `with` object, leaving it there.
    fn write_with(&mut self, with: &With, key: u32) {
        let value = self.temporary();
        self.chunk.push(Op::SetLocal(value));
        self.chunk.push(Op::Pop);
        self.load_with(with);
        self.chunk.push(Op::Const(key));
        self.chunk.push(Op::GetLocal(value));
        self.chunk.push(if with.is_eval {
            self.set_prop_op()
        } else {
            Op::WithSet(self.strict)
        });
    }

    fn bind(&mut self, name: Name) {
        if let Some(resolved) = self.resolve_here(name) {
            self.store_slot(&resolved, name);
            for scope in self.scopes.iter_mut().rev() {
                if scope.has(name) {
                    scope.variable(name).is_let = false;
                    break;
                }
            }
            return;
        }
        let function_scope = self
            .scopes
            .iter()
            .rposition(|scope| scope.is_function)
            .unwrap_or(0);
        if function_scope == 0 {
            let index = self.text(name);
            self.chunk.push(Op::DefineGlobal(index));
        } else {
            self.declare_var(name);
            let resolved = self.resolve(name);
            self.store_slot(&resolved, name);
        }
    }

    /// `name`, if the function being compiled declares it.
    fn resolve_here(&self, name: Name) -> Option<Resolved> {
        let mut hops = 0;
        for scope in self.scopes.iter().rev() {
            if let Some(slot) = scope.slot(name) {
                return Some(match hops {
                    0 => Resolved::Local(slot),
                    _ => Resolved::Outer(hops, slot),
                });
            }
            if scope.is_function {
                return None;
            }
            hops += u16::from(scope.is_env);
        }
        None
    }

    /// An expression whose value, when it is a nameless function, takes `name`.
    fn named(&mut self, value: &Expr, name: Name) -> Result<(), JsError> {
        let name = match name {
            names::STAR_DEFAULT => names::DEFAULT,
            name => name,
        };
        self.pending_name = nameless(value).then_some(name);
        self.expression(value)
    }

    fn var_declaration(&mut self, declaration: &VarDecl) -> Result<(), JsError> {
        if declaration.kind != VarKind::Var && (self.scopes.len() > 1 || self.eval) {
            for declarator in &declaration.decls {
                self.declare_pattern_lets(&declarator.pattern);
            }
        }
        for declarator in &declaration.decls {
            match &declarator.pattern {
                Pattern::Ident(name) => {
                    match &declarator.init {
                        Some(init) => self.named(init, *name)?,
                        // `var x;` exists since the start and keeps its value.
                        None if declaration.kind == VarKind::Var => continue,
                        None => {
                            self.chunk.push(Op::Undefined);
                        }
                    }
                    self.store_binding(*name);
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

    /// Starts stepping `source` for an array pattern. `guarded` when what is
    /// done with an element may throw or pause with the iterator still open:
    /// the pattern is then a `try` whose `finally` closes it.
    fn open_pattern(&mut self, source: u16, guarded: bool) -> (u16, Option<(usize, usize)>) {
        let steps = self.temporary();
        self.chunk.push(Op::GetLocal(source));
        self.chunk.push(Op::DestructureOpen);
        self.chunk.push(Op::SetLocal(steps));
        self.chunk.push(Op::Pop);
        let guard = guarded.then(|| {
            self.handler_depth += 2;
            let finally = self.chunk.push(Op::PushFinally(0));
            (finally, self.chunk.push(Op::PushHandler(0)))
        });
        (steps, guard)
    }

    /// Element `index` of an array pattern, or its rest, in a temporary.
    fn step_pattern(&mut self, steps: u16, index: usize, rest: bool) -> u16 {
        let slot = self.temporary();
        self.chunk.push(Op::GetLocal(steps));
        self.chunk.push(if rest {
            Op::IterRest(index as u32)
        } else {
            Op::IterStep(index as u32)
        });
        self.chunk.push(Op::SetLocal(slot));
        self.chunk.push(Op::Pop);
        slot
    }

    fn close_pattern(&mut self, (steps, guard): (u16, Option<(usize, usize)>)) {
        let Some((finally, catch)) = guard else {
            self.chunk.push(Op::IterClose(0, steps));
            return;
        };
        self.handler_depth -= 2;
        self.chunk.push(Op::PopHandler);
        let over = self.chunk.emit_jump(Op::Jump(0));
        // A throw closes here, where an error from closing is dropped.
        let target = self.chunk.len() as u32;
        if let Op::PushHandler(operand) = &mut self.chunk.code[catch] {
            *operand = target;
        }
        self.chunk.push(Op::IterAbort(steps));
        self.chunk.patch_jump(over);
        let target = self.chunk.len() as u32;
        if let Op::PushFinally(operand) = &mut self.chunk.code[finally] {
            *operand = target;
        }
        self.chunk.push(Op::FinallyBegin);
        self.chunk.push(Op::IterClose(0, steps));
        self.chunk.push(Op::FinallyComplete);
    }

    /// Evaluates the object and key of a member target ahead of the value that
    /// goes there, as the order of evaluation has it.
    fn reference_first(&mut self, target: &Expr) -> Result<Expr, JsError> {
        match target {
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } => Ok(Expr::Assign {
                op: AssignOp::Assign,
                target: Box::new(self.reference_first(target)?),
                value: value.clone(),
            }),
            Expr::Member {
                object,
                property,
                optional,
            } if !matches!(**object, Expr::Super) => {
                let object = self.hold(object)?;
                let property = match property {
                    MemberProperty::Computed(key) => {
                        MemberProperty::Computed(Box::new(self.hold(key)?))
                    }
                    named => named.clone(),
                };
                Ok(Expr::Member {
                    object: Box::new(object),
                    property,
                    optional: *optional,
                })
            }
            other => Ok(other.clone()),
        }
    }

    /// `expr`'s value, kept under a name of its own.
    fn hold(&mut self, expr: &Expr) -> Result<Expr, JsError> {
        self.expression(expr)?;
        let name = alloc::format!("@@ref{}", self.chunk.len());
        let name = self.names.intern(&name);
        let slot = self.declare(name);
        self.chunk.push(Op::SetLocal(slot));
        self.chunk.push(Op::Pop);
        Ok(Expr::Ident(name))
    }

    fn destructure(&mut self, pattern: &Pattern, source: u16) -> Result<(), JsError> {
        match pattern {
            Pattern::Ident(name) => {
                self.chunk.push(Op::GetLocal(source));
                self.store_binding(*name);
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
                match &**target {
                    Pattern::Ident(name) => self.named(value, *name)?,
                    _ => self.expression(value)?,
                }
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
                let simple = |e: &Option<Pattern>| matches!(e, None | Some(Pattern::Ident(_)));
                let open = self.open_pattern(source, !elements.iter().all(simple));
                for (index, element) in elements.iter().enumerate() {
                    match element {
                        // An elision still steps.
                        None => {
                            self.step_pattern(open.0, index, false);
                        }
                        Some(Pattern::Rest(inner)) => {
                            let slot = self.step_pattern(open.0, index, true);
                            self.destructure(inner, slot)?;
                        }
                        Some(element) => {
                            let slot = self.step_pattern(open.0, index, false);
                            self.destructure(element, slot)?;
                        }
                    }
                }
                self.close_pattern(open);
            }
            Pattern::Object(props) => {
                // `{} = null` reads nothing but still throws.
                if matches!(props.first(), None | Some(ObjectPatternProp::Rest(_))) {
                    let key = self.text(names::EMPTY);
                    for op in [Op::GetLocal(source), Op::Const(key), Op::GetProp, Op::Pop] {
                        self.chunk.push(op);
                    }
                }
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
                            let key = self.text(*name);
                            self.chunk.push(Op::Const(key));
                            self.chunk.push(Op::GetProp);
                            self.chunk.push(Op::SetLocal(slot));
                            self.chunk.push(Op::Pop);
                            match default {
                                Some(default) => {
                                    let pattern = Pattern::Default {
                                        target: Box::new(Pattern::Ident(*name)),
                                        value: default.clone(),
                                    };
                                    self.destructure(&pattern, slot)?;
                                }
                                None => self.destructure(&Pattern::Ident(*name), slot)?,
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
                                        let key = self.text(*name);
                                        self.chunk.push(Op::Const(key));
                                    }
                                    ObjectPatternProp::Rest(_) => continue,
                                }
                                self.chunk.push(Op::Delete(false));
                                self.chunk.push(Op::Pop);
                            }
                            self.store_binding(*name);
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
        let declaration = match left {
            ForInit::Var(declaration) => Some(declaration),
            _ => None,
        };
        self.head_expression(declaration, right)?;
        self.chunk
            .push(if of { Op::IterNew } else { Op::ForInKeys });
        let iter = self.temporary();
        self.chunk.push(Op::SetLocal(iter));
        self.chunk.push(Op::Pop);
        let abort = of.then(|| self.guard_iterator());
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
            iterator: of.then_some((iter, self.env_layers)),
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
                    if declaration.kind != VarKind::Var {
                        self.declare_pattern_lets(&declarator.pattern);
                    }
                    self.destructure(&declarator.pattern, value)?;
                    if declaration.kind == VarKind::Const {
                        self.declare_consts(declaration);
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
        self.close_loop(done, false)?;
        if let Some(abort) = abort {
            self.unguard_iterator(abort, iter);
        }
        self.pop_scope();
        Ok(())
    }

    /// Assign the value held in `source` to `target`.
    fn assign_expression(&mut self, target: &Expr, source: u16) -> Result<(), JsError> {
        match target {
            Expr::Ident(name) => {
                let resolved = self.resolve(*name);
                self.chunk.push(Op::GetLocal(source));
                self.store_resolved(&resolved, *name);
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
                let set = member_ops(object, self.strict)
                    .1
                    .unwrap_or(self.set_prop_op());
                self.chunk.push(set);
                self.chunk.push(Op::Pop);
                Ok(())
            }
            // `[a, b.c] = …` and `({x, y: z = 1} = …)`.
            Expr::Array(elements) => {
                let simple = |e: &Option<Expr>| matches!(e, None | Some(Expr::Ident(_)));
                let open = self.open_pattern(source, !elements.iter().all(simple));
                for (index, element) in elements.iter().enumerate() {
                    match element {
                        None => {
                            self.step_pattern(open.0, index, false);
                        }
                        Some(Expr::Spread(rest)) => {
                            let rest = self.reference_first(rest)?;
                            let slot = self.step_pattern(open.0, index, true);
                            self.assign_expression(&rest, slot)?;
                        }
                        Some(element) => {
                            let element = self.reference_first(element)?;
                            let slot = self.step_pattern(open.0, index, false);
                            self.assign_expression(&element, slot)?;
                        }
                    }
                }
                self.close_pattern(open);
                Ok(())
            }
            Expr::Object(props) => {
                // `({} = null)` reads nothing but still throws.
                if matches!(props.first(), None | Some(ObjectProp::Spread(_))) {
                    let key = self.text(names::EMPTY);
                    for op in [Op::GetLocal(source), Op::Const(key), Op::GetProp, Op::Pop] {
                        self.chunk.push(op);
                    }
                }
                for prop in props {
                    let slot = self.temporary();
                    self.chunk.push(Op::GetLocal(source));
                    let target = match prop {
                        ObjectProp::KeyValue { key, value } => {
                            self.push_prop_key(key)?;
                            // The key comes before the target's reference.
                            self.reference_first(value)?
                        }
                        ObjectProp::CoverInit { name, value } => {
                            let key = self.text(*name);
                            self.chunk.push(Op::Const(key));
                            self.reference_first(value)?
                        }
                        ObjectProp::Shorthand(name) => {
                            let key = self.text(*name);
                            self.chunk.push(Op::Const(key));
                            Expr::Ident(*name)
                        }
                        ObjectProp::Spread(target) => {
                            // A copy of the source without the keys before.
                            self.chunk.push(Op::NewObject);
                            self.chunk.push(Op::Swap);
                            self.chunk.push(Op::ObjectAssign);
                            for taken in props {
                                self.chunk.push(Op::Dup);
                                match taken {
                                    ObjectProp::KeyValue { key, .. } => self.push_prop_key(key)?,
                                    ObjectProp::Shorthand(name)
                                    | ObjectProp::CoverInit { name, .. } => {
                                        let key = self.text(*name);
                                        self.chunk.push(Op::Const(key));
                                    }
                                    _ => {
                                        self.chunk.push(Op::Pop);
                                        continue;
                                    }
                                }
                                self.chunk.push(Op::Delete(false));
                                self.chunk.push(Op::Pop);
                            }
                            self.chunk.push(Op::SetLocal(slot));
                            self.chunk.push(Op::Pop);
                            self.assign_expression(target, slot)?;
                            continue;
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
                match &**target {
                    Expr::Ident(name) => self.named(value, *name)?,
                    _ => self.expression(value)?,
                }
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

    /// A handler around a `for…of`, so that a throw ends its iterator.
    fn guard_iterator(&mut self) -> usize {
        self.handler_depth += 1;
        self.chunk.push(Op::PushHandler(0))
    }

    /// The end of the loop `guard_iterator` started, where `break` lands too.
    fn unguard_iterator(&mut self, guard: usize, iter: u16) {
        self.handler_depth -= 1;
        self.chunk.push(Op::PopHandler);
        let over = self.chunk.emit_jump(Op::Jump(0));
        let target = self.chunk.len() as u32;
        if let Op::PushHandler(operand) = &mut self.chunk.code[guard] {
            *operand = target;
        }
        self.chunk.push(Op::IterAbort(iter));
        self.chunk.patch_jump(over);
    }

    /// Ends the iterators of the loops, from `from` inwards, a jump leaves.
    fn close_iterators(&mut self, from: usize) {
        for (slot, layers) in self.loops[from..]
            .iter()
            .rev()
            .filter_map(|context| context.iterator)
        {
            let hops = self.env_layers - layers;
            self.chunk.push(Op::IterClose(hops, slot));
        }
    }

    fn pop_handlers_to(&mut self, depth: usize) {
        if self.handler_depth > depth {
            self.chunk
                .push(Op::PopHandlers((self.handler_depth - depth) as u16));
            self.handler_depth = depth;
        }
    }

    /// What `return`, `break` and `continue` do before they jump: end the
    /// iterators of the loops from `loops` on, run the `finally` blocks from
    /// `finalizers` on and drop the handlers above `handler_depth`.
    fn leave(
        &mut self,
        loops: usize,
        finalizers: usize,
        handler_depth: usize,
    ) -> Result<(), JsError> {
        let saved = self.finalizers.clone();
        let outer_handler_depth = self.handler_depth;
        let mut inner_loops = Vec::new();
        for finalizer in saved[finalizers..].iter().rev() {
            self.finalizers.pop();
            self.close_iterators(finalizer.loops);
            self.pop_handlers_to(finalizer.handler_depth);
            inner_loops.push(self.loops.split_off(finalizer.loops));
            // The block sees the names around its `try`, not the ones here.
            // The scopes stay, empty: their environments are still active.
            let hidden: Vec<_> = self.scopes[finalizer.scopes..]
                .iter_mut()
                .map(|scope| (core::mem::take(&mut scope.names), scope.with.take()))
                .collect();
            self.push_block();
            self.statements(&finalizer.body)?;
            self.pop_scope();
            for (scope, names) in self.scopes[finalizer.scopes..].iter_mut().zip(hidden) {
                (scope.names, scope.with) = names;
            }
        }
        self.close_iterators(loops);
        self.pop_handlers_to(handler_depth);
        for mut inner in inner_loops.into_iter().rev() {
            self.loops.append(&mut inner);
        }
        self.finalizers = saved;
        self.handler_depth = outer_handler_depth;
        Ok(())
    }

    fn try_statement(
        &mut self,
        block: &[Stmt],
        handler: &Option<CatchHandler>,
        finalizer: &Option<Vec<Stmt>>,
    ) -> Result<(), JsError> {
        self.reset_completion();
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
                self.reset_completion();
                self.push_block();
                match &handler.param {
                    Some(pattern) => {
                        let thrown = self.temporary();
                        // A plain catch parameter is not lexical to a sloppy `eval`.
                        match pattern {
                            Pattern::Ident(name) => {
                                self.declare(*name);
                            }
                            _ => self.declare_pattern_lets(pattern),
                        }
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

        if let Some(body) = finalizer {
            self.finalizers.push(Finalizer {
                body: body.clone(),
                scopes: self.scopes.len(),
                loops: self.loops.len(),
                handler_depth: self.handler_depth,
            });
        }
        let finally_position = self.chunk.push(Op::PushFinally(0));
        self.handler_depth += 1;
        let catch_position = handler
            .as_ref()
            .map(|_| self.chunk.push(Op::PushHandler(0)));
        if catch_position.is_some() {
            self.handler_depth += 1;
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
            self.reset_completion();
            self.push_block();
            match &handler.param {
                Some(pattern) => {
                    let thrown = self.temporary();
                    // A plain catch parameter is not lexical to a sloppy `eval`.
                    match pattern {
                        Pattern::Ident(name) => {
                            self.declare(*name);
                        }
                        _ => self.declare_pattern_lets(pattern),
                    }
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
            let saved = self.save_completion();
            self.push_block();
            self.statements(finalizer)?;
            self.pop_scope();
            self.restore_completion(saved);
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
        self.reset_completion();
        self.push_block();
        let value = self.temporary();
        self.expression(discriminant)?;
        self.chunk.push(Op::SetLocal(value));
        self.chunk.push(Op::Pop);
        let mut case_jumps: Vec<Option<usize>> = Vec::new();
        for case in cases {
            let Some(test) = &case.test else {
                case_jumps.push(None);
                continue;
            };
            self.chunk.push(Op::GetLocal(value));
            self.expression(test)?;
            self.chunk.push(Op::StrictEq);
            let next = self.chunk.emit_jump(Op::JumpIfFalse(0));
            self.chunk.push(Op::Pop);
            case_jumps.push(Some(self.chunk.emit_jump(Op::Jump(0))));
            self.chunk.patch_jump(next);
            self.chunk.push(Op::Pop);
        }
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
            iterator: None,
        });

        let mut default_position = None;
        for (index, case) in cases.iter().enumerate() {
            let body_start = self.chunk.len();
            match case_jumps[index] {
                Some(jump) => self.chunk.patch_jump(jump),
                None => default_position = Some(body_start),
            }
            self.statements(&case.body)?;
        }
        self.pop_scope();

        let end = self.chunk.len();
        self.patch_to(no_match, default_position.unwrap_or(end));
        let context = self.loops.pop().expect("switch context");
        for position in context.breaks {
            self.patch_to(position, end);
        }
        Ok(())
    }

    // ------------------------------------------------------------- expressions

    fn descend(&self) -> Result<(), JsError> {
        if crate::stack_mark() < self.stack {
            return Err(JsError::new(crate::TOO_DEEP, 0, 0));
        }
        Ok(())
    }

    fn in_script_completion(&self) -> bool {
        !self.scopes[1..].iter().any(|scope| scope.is_function)
    }

    fn completion_slot(&mut self) -> u16 {
        match self.program_result {
            Some(slot) => slot,
            None => {
                let slot = self.temporary();
                self.program_result = Some(slot);
                slot
            }
        }
    }

    fn store_completion(&mut self) {
        let slot = self.completion_slot();
        if self.env_layers == 0 {
            self.chunk.push(Op::SetLocal(slot));
        } else {
            self.chunk.push(Op::SetOuter(self.env_layers, slot));
        }
        self.chunk.push(Op::Pop);
    }

    fn reset_completion(&mut self) {
        if self.in_script_completion() {
            self.chunk.push(Op::Undefined);
            self.store_completion();
        }
    }

    fn save_completion(&mut self) -> Option<u16> {
        if !self.in_script_completion() {
            return None;
        }
        let slot = self.completion_slot();
        let saved = self.temporary();
        if self.env_layers == 0 {
            self.chunk.push(Op::GetLocal(slot));
        } else {
            self.chunk.push(Op::GetOuter(self.env_layers, slot));
        }
        self.chunk.push(Op::SetLocal(saved));
        self.chunk.push(Op::Pop);
        Some(saved)
    }

    fn restore_completion(&mut self, saved: Option<u16>) {
        if let Some(saved) = saved {
            self.chunk.push(Op::GetLocal(saved));
            self.store_completion();
        }
    }

    fn if_chain(&mut self, mut statement: &Stmt) -> Result<(), JsError> {
        self.reset_completion();
        let mut ends = Vec::new();
        while let Stmt::If {
            test,
            consequent,
            alternate,
        } = statement
        {
            self.expression(test)?;
            let to_else = self.chunk.emit_jump(Op::JumpIfFalse(0));
            self.chunk.push(Op::Pop);
            self.statement(consequent)?;
            ends.push(self.chunk.emit_jump(Op::Jump(0)));
            self.chunk.patch_jump(to_else);
            self.chunk.push(Op::Pop);
            match alternate {
                Some(alternate) => statement = alternate,
                None => break,
            }
        }
        if !matches!(statement, Stmt::If { .. }) {
            self.statement(statement)?;
        }
        for end in ends {
            self.chunk.patch_jump(end);
        }
        Ok(())
    }

    fn conditional_chain(&mut self, mut expr: &Expr) -> Result<(), JsError> {
        let mut ends = Vec::new();
        while let Expr::Conditional {
            test,
            consequent,
            alternate,
        } = expr
        {
            self.expression(test)?;
            let to_alternate = self.chunk.emit_jump(Op::JumpIfFalse(0));
            self.chunk.push(Op::Pop);
            self.expression(consequent)?;
            ends.push(self.chunk.emit_jump(Op::Jump(0)));
            self.chunk.patch_jump(to_alternate);
            self.chunk.push(Op::Pop);
            expr = alternate;
        }
        self.expression(expr)?;
        for end in ends {
            self.chunk.patch_jump(end);
        }
        Ok(())
    }

    fn binary_tail(&mut self, op: BinaryOp, right: &Expr) -> Result<(), JsError> {
        match op {
            BinaryOp::LogicalAnd | BinaryOp::LogicalOr => {
                let end = self.chunk.emit_jump(if op == BinaryOp::LogicalAnd {
                    Op::JumpIfFalse(0)
                } else {
                    Op::JumpIfTrue(0)
                });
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
                self.chunk.push(binary_op(op));
            }
        }
        Ok(())
    }

    fn expression(&mut self, expr: &Expr) -> Result<(), JsError> {
        self.descend()?;
        match expr {
            // Only in what is read again before it is compiled.
            Expr::Skimmed(_) => return Err(JsError::new("a function without its code", 0, 0)),
            Expr::BigInt(value) => {
                let index = self.chunk.big_int(value.clone());
                self.chunk.push(Op::Const(index));
            }
            Expr::Number(value) => {
                let index = self.chunk.number(*value);
                self.chunk.push(Op::Const(index));
            }
            Expr::Str(value) => {
                let index = self.text(*value);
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
                let name = *name;
                if name == names::ARGUMENTS
                    && let Some(scope) = self
                        .scopes
                        .iter_mut()
                        .rev()
                        .find(|scope| scope.has(names::ARGUMENTS))
                {
                    scope.uses_arguments = true;
                    scope.whole_arguments = true;
                }
                if name == names::UNDEFINED {
                    self.chunk.push(Op::Undefined);
                } else {
                    let resolved = self.resolve(name);
                    match self.imports.get(name).copied() {
                        Some((index, export)) if matches!(resolved, Resolved::Global) => {
                            let value = match export {
                                None => crate::parser::whole(index),
                                Some(names::DEFER_NAMESPACE) => {
                                    crate::parser::deferred_whole(index, &mut self.names)
                                }
                                Some(export) => {
                                    crate::parser::property(crate::parser::namespace(index), export)
                                }
                            };
                            self.expression(&value)?;
                        }
                        _ => self.load_resolved(&resolved, name),
                    }
                }
            }
            Expr::This => {
                let resolved = self.resolve(names::THIS);
                self.load_resolved(&resolved, names::THIS);
            }
            // `super.x` reads the parent with the current `this`; `member_ops`
            // chooses the instructions.
            Expr::Super => self.expression(&Expr::This)?,
            Expr::NewTarget => {
                let resolved = self.resolve(names::NEW_TARGET);
                self.load_resolved(&resolved, names::NEW_TARGET);
            }
            Expr::Chain(inner) => {
                self.chains.push([Vec::new(), Vec::new()]);
                self.expression(inner)?;
                let [one, two] = self.chains.pop().unwrap_or_default();
                let end = self.chunk.emit_jump(Op::Jump(0));
                if !two.is_empty() {
                    for jump in two {
                        self.chunk.patch_jump(jump);
                    }
                    self.chunk.push(Op::Pop);
                }
                for jump in one {
                    self.chunk.patch_jump(jump);
                }
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::Undefined);
                self.chunk.patch_jump(end);
            }
            Expr::Regex { pattern, flags } => {
                for text in [pattern, flags] {
                    let index = self.text(*text);
                    self.chunk.push(Op::Const(index));
                }
                self.chunk.push(Op::MakeRegExp);
            }
            Expr::Array(elements) => {
                self.chunk.push(Op::NewArray);
                for element in elements {
                    match element {
                        Some(Expr::Spread(inner)) => {
                            self.spread(inner)?;
                            self.chunk.push(Op::ArrayPushSpread);
                        }
                        Some(element) => {
                            self.expression(element)?;
                            self.chunk.push(Op::ArrayPush);
                        }
                        None => {
                            self.chunk.push(Op::ArrayHole);
                        }
                    }
                }
            }
            Expr::Object(props) => {
                self.chunk.push(Op::NewObject);
                let mut seen_proto = false;
                for prop in props {
                    match prop {
                        ObjectProp::KeyValue { key, value } => {
                            let name = match key {
                                PropKey::Ident(name) | PropKey::Str(name) => Some(*name),
                                _ => None,
                            };
                            if name == Some(names::PROTO) {
                                if seen_proto {
                                    return Err(JsError::new(
                                        "duplicate __proto__ property in object literal",
                                        0,
                                        0,
                                    ));
                                }
                                seen_proto = true;
                                self.expression(value)?;
                                self.chunk.push(Op::ObjectProto);
                                continue;
                            }
                            self.push_prop_key(key)?;
                            match name {
                                Some(name) => self.named(value, name)?,
                                None => {
                                    self.expression(value)?;
                                    if matches!(key, PropKey::Computed(_)) && nameless(value) {
                                        self.chunk.push(Op::NameFunction(0));
                                    }
                                }
                            }
                            self.chunk.push(Op::ObjectSet);
                        }
                        ObjectProp::CoverInit { .. } => {
                            return Err(JsError::new("unexpected `=` in object literal", 0, 0));
                        }
                        ObjectProp::Shorthand(name) => {
                            let index = self.text(*name);
                            self.chunk.push(Op::Const(index));
                            self.expression(&Expr::Ident(*name))?;
                            self.chunk.push(Op::ObjectSet);
                        }
                        ObjectProp::Method {
                            key,
                            function,
                            kind,
                        } => {
                            self.method(*kind, key, function, true)?;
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
            Expr::Class(class) => self.class(class)?,
            Expr::Unary {
                op: UnaryOp::Delete,
                arg,
            } => match &**arg {
                Expr::Member {
                    object,
                    property,
                    optional,
                } => {
                    self.expression(object)?;
                    self.leave_chain(*optional, 0)?;
                    self.push_key(property)?;
                    self.chunk.push(Op::Delete(self.strict));
                }
                Expr::Chain(inner) => {
                    self.expression(&Expr::Chain(Box::new(Expr::Unary {
                        op: UnaryOp::Delete,
                        arg: inner.clone(),
                    })))?;
                }
                Expr::Ident(name) => self.delete_name(*name),
                other => {
                    self.expression(other)?;
                    self.chunk.push(Op::Pop);
                    self.chunk.push(Op::True);
                }
            },
            Expr::Unary {
                op: UnaryOp::Typeof,
                arg,
            } if matches!(&**arg, Expr::Ident(name)
                if *name != names::UNDEFINED
                    && !self.imports.contains(*name)
                    && matches!(self.resolve(*name), Resolved::Global)) =>
            {
                if let Expr::Ident(name) = **arg {
                    self.through_withs(
                        name,
                        |this, with, key| this.read_with(with, key, false),
                        |this| {
                            let index = this.text(name);
                            this.chunk.push(Op::GetGlobalOrUndefined(index));
                        },
                    );
                }
                self.chunk.push(Op::Typeof);
            }
            Expr::Unary { op, arg } => {
                self.expression(arg)?;
                self.chunk.push(match op {
                    UnaryOp::Minus => Op::Neg,
                    UnaryOp::Plus => Op::Pos,
                    UnaryOp::Not => Op::Not,
                    UnaryOp::BitNot => Op::BitNot,
                    UnaryOp::Typeof => Op::Typeof,
                    UnaryOp::Void | UnaryOp::Delete => Op::Void,
                });
            }
            Expr::Update { op, prefix, arg } => self.update(*op, *prefix, arg)?,
            Expr::Binary { .. } => {
                let mut spine = Vec::new();
                let mut first = expr;
                while let Expr::Binary { op, left, right } = first {
                    spine.push((*op, right));
                    first = left;
                }
                if spine.last().is_some_and(|(op, _)| *op == BinaryOp::In)
                    && let Expr::Str(name) = *first
                    && name.is_private()
                {
                    self.push_private_key(name);
                } else {
                    self.expression(first)?;
                }
                while let Some((op, right)) = spine.pop() {
                    self.binary_tail(op, right)?;
                }
            }
            Expr::Assign { op, target, value } => self.assignment(*op, target, value)?,
            Expr::Conditional { .. } => self.conditional_chain(expr)?,
            Expr::Call { callee, args, .. }
                if matches!(**callee, Expr::Ident(names::EVAL))
                    && (self.scopes.len() > 1 || self.scopes[0].with.is_some() || self.eval)
                    && !args.is_empty()
                    && !args.iter().any(|arg| matches!(arg, Argument::Spread(_)))
                    && matches!(self.resolve(names::EVAL), Resolved::Global) =>
            {
                self.direct_eval(args)?;
            }
            Expr::Call {
                callee,
                args,
                optional,
            } => self.call(callee, args, *optional)?,
            Expr::New { callee, args } => {
                self.expression(callee)?;
                let count = self.arguments(args)?;
                self.chunk.push(match count {
                    Some(count) => Op::New(count),
                    None => Op::NewSpread,
                });
            }
            Expr::Member {
                object,
                property,
                optional,
            } => {
                let listed = match property {
                    MemberProperty::Named(name) => *name == names::LENGTH,
                    MemberProperty::Computed(key) => !matches!(**key, Expr::Str(_)),
                };
                if listed && self.list_arguments(object) {
                    self.leave_chain(*optional, 0)?;
                    self.push_key(property)?;
                    self.chunk.push(match property {
                        MemberProperty::Named(_) => Op::GetProp,
                        MemberProperty::Computed(_) => Op::GetArg,
                    });
                    return Ok(());
                }
                self.expression(object)?;
                self.leave_chain(*optional, 0)?;
                self.push_key(property)?;
                self.chunk.push(member_ops(object, self.strict).0);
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
                let method = self.callee(tag)?;
                let cached = self.chunk.emit_jump(Op::TagCached(0));
                for list in [&template.quasis, &template.raws] {
                    self.chunk.push(Op::NewArray);
                    for text in list {
                        let index = self.text(*text);
                        self.chunk.push(Op::Const(index));
                        self.chunk.push(Op::ArrayPush);
                    }
                }
                self.chunk.push(Op::TagStrings);
                self.chunk.patch_jump(cached);
                for value in &template.expressions {
                    self.expression(value)?;
                }
                let count = template.expressions.len() as u8 + 1;
                self.chunk.push(if method {
                    Op::CallMethod(count)
                } else {
                    Op::Call(count)
                });
            }
            Expr::Spread(inner) => self.expression(inner)?,
            Expr::Await(inner) => {
                self.expression(inner)?;
                self.chunk.push(Op::Await);
            }
            Expr::YieldStar(inner) if self.async_generator => self.yield_star_async(inner)?,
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
                self.await_generated();
                self.chunk.push(Op::Yield);
            }
        }
        Ok(())
    }

    /// An async generator waits for what it yields and returns.
    fn await_generated(&mut self) {
        if self.async_generator {
            self.chunk.push(Op::Await);
        }
    }

    /// `yield*` in an async generator: the machine drives the other iterator.
    fn yield_star_async(&mut self, inner: &Expr) -> Result<(), JsError> {
        let open = self.text(names::ASYNC_DELEGATE);
        self.chunk.push(Op::GetGlobal(open));
        self.expression(inner)?;
        self.chunk.push(Op::Call(1));
        self.chunk.push(Op::AsyncYieldStar);
        Ok(())
    }

    /// Where a direct `eval` finds the private name `name` of the code around.
    fn private_marker(&mut self, name: Name) -> u32 {
        let marker = alloc::format!("@private{}", &self.names.str(name)[2..]);
        let marker = self.names.intern(&marker);
        self.text(marker)
    }

    /// The constant of a key written out, which `SetField` takes.
    fn push_private_key(&mut self, name: Name) {
        let resolved = self.resolve(name);
        if !matches!(resolved, Resolved::Global) {
            self.load_plain(&resolved, name);
            return;
        }
        if self.eval
            && let Some(with) = self.scopes.first().and_then(|s| s.with)
        {
            self.load_with(&with);
            let marker = self.private_marker(name);
            self.chunk.push(Op::Const(marker));
            self.chunk.push(Op::GetProp);
            return;
        }
        let index = self.text(name);
        self.chunk.push(Op::Const(index));
    }

    fn field_name(&mut self, object: &Expr, property: &MemberProperty) -> Option<u32> {
        match property {
            MemberProperty::Named(name)
                if !name.is_private() && member_ops(object, self.strict).1.is_none() =>
            {
                Some(self.text(*name))
            }
            _ => None,
        }
    }

    fn push_key(&mut self, property: &MemberProperty) -> Result<(), JsError> {
        match property {
            MemberProperty::Named(name) => {
                if name.is_private() {
                    self.push_private_key(*name);
                } else {
                    let index = self.text(*name);
                    self.chunk.push(Op::Const(index));
                }
            }
            MemberProperty::Computed(expr) => match &**expr {
                Expr::Str(name)
                    if name.is_private()
                        && (!matches!(self.resolve(*name), Resolved::Global) || self.eval) =>
                {
                    self.push_private_key(*name);
                }
                _ => self.expression(expr)?,
            },
        }
        Ok(())
    }

    fn push_prop_key(&mut self, key: &PropKey) -> Result<(), JsError> {
        match key {
            PropKey::Ident(name) | PropKey::Str(name) => {
                if name.is_private() {
                    self.push_private_key(*name);
                } else {
                    let index = self.text(*name);
                    self.chunk.push(Op::Const(index));
                }
            }
            PropKey::Number(number) => {
                let index = self.chunk.number(*number);
                self.chunk.push(Op::Const(index));
            }
            PropKey::Computed(expr) => {
                self.expression(expr)?;
                self.chunk.push(Op::ToKey);
            }
        }
        Ok(())
    }

    fn template(&mut self, template: &TemplateLiteral) -> Result<(), JsError> {
        let first = self.text(template.quasis[0]);
        self.chunk.push(Op::Const(first));
        for (index, expression) in template.expressions.iter().enumerate() {
            self.expression(expression)?;
            self.chunk.push(Op::ToText);
            self.chunk.push(Op::Add);
            if let Some(quasi) = template.quasis.get(index + 1) {
                let constant = self.text(*quasi);
                self.chunk.push(Op::Const(constant));
                self.chunk.push(Op::Add);
            }
        }
        Ok(())
    }

    fn call(&mut self, callee: &Expr, args: &[Argument], optional: bool) -> Result<(), JsError> {
        if matches!(callee, Expr::Super) {
            self.chunk.push(Op::SuperCtor);
            // The default constructor hands its rest array straight up, so a
            // patched array iterator is not run. No source can name `@@args`.
            match args {
                [Argument::Spread(all @ Expr::Ident(name))] if *name == names::ARGS => {
                    self.expression(all)?;
                }
                _ => self.argument_list(args)?,
            }
            self.chunk.push(Op::SuperCall);
            // Fields exist once `super()` has returned.
            if self.has_fields {
                self.create_fields()?;
            }
            return Ok(());
        }
        let method = self.callee(callee)?;
        self.leave_chain(optional, usize::from(method))?;
        let count = self.arguments_to(Some(callee), args)?;
        self.chunk.push(match (count, method) {
            (Some(count), true) => Op::CallMethod(count),
            (Some(count), false) => Op::Call(count),
            (None, true) => Op::CallMethodSpread,
            (None, false) => Op::CallSpread,
        });
        Ok(())
    }

    /// Push what is called, after its `this` when it is a method (`true`).
    fn callee(&mut self, callee: &Expr) -> Result<bool, JsError> {
        let Expr::Member {
            object,
            property,
            optional,
        } = callee
        else {
            if let Expr::Ident(name) = *callee
                && !self.withs(name).is_empty()
            {
                let resolved = self.resolve(name);
                self.through_withs(
                    name,
                    |this, with, key| this.read_with(with, key, true),
                    |this| {
                        this.chunk.push(Op::Undefined);
                        this.load_plain(&resolved, name);
                    },
                );
                return Ok(true);
            }
            self.expression(callee)?;
            return Ok(false);
        };
        self.expression(object)?;
        self.leave_chain(*optional, 0)?;
        self.chunk.push(Op::Dup);
        self.push_key(property)?;
        self.chunk.push(member_ops(object, self.strict).0);
        Ok(true)
    }

    /// After `?.`: a nullish value on top ends the whole chain. `below` is what
    /// the chain keeps on the stack under it.
    fn leave_chain(&mut self, optional: bool, below: usize) -> Result<(), JsError> {
        if optional {
            let jump = self.chunk.emit_jump(Op::JumpIfNullish(0));
            let chain = self
                .chains
                .last_mut()
                .ok_or_else(|| JsError::new("`?.` outside a chain", 0, 0))?;
            chain[below].push(jump);
        }
        Ok(())
    }

    /// Pushes the `arguments` of this function, if `object` is them, for a use
    /// that a plain list serves as well.
    fn list_arguments(&mut self, object: &Expr) -> bool {
        const NAME: Name = names::ARGUMENTS;
        if !matches!(object, Expr::Ident(NAME)) || self.eval || !self.withs(NAME).is_empty() {
            return false;
        }
        let mut scopes = self.scopes.iter_mut().rev();
        let Some(scope) = scopes.find(|scope| scope.has(NAME)) else {
            return false;
        };
        // Not a parameter or a variable of that name.
        if !scope.is_function
            || scope.slot(NAME) != Some(1)
            || scope.slot(names::THIS) != Some(0)
            || scope.is_let(NAME)
        {
            return false;
        }
        scope.uses_arguments = true;
        let resolved = self.resolve(NAME);
        self.load_plain(&resolved, NAME);
        true
    }

    /// Pushes what a spread goes through.
    fn spread(&mut self, source: &Expr) -> Result<(), JsError> {
        match self.list_arguments(source) {
            true => Ok(()),
            false => self.expression(source),
        }
    }

    /// `f.apply(x, arguments)` and `f.call(arguments, …)`, the usual ways to
    /// hand them on.
    fn passes_arguments(&mut self, callee: &Expr, args: &[Argument], at: usize) -> bool {
        let Expr::Member {
            object,
            property: MemberProperty::Named(name),
            ..
        } = callee
        else {
            return false;
        };
        let first = match *name {
            names::APPLY if at == 1 && args.len() == 2 => false,
            names::CALL if at == 0 => true,
            _ => return false,
        };
        if matches!(**object, Expr::Super) {
            return false;
        }
        let Some(Argument::Expr(argument)) = args.get(at) else {
            return false;
        };
        if !self.list_arguments(argument) {
            return false;
        }
        self.chunk.push(Op::PassArgs(first));
        true
    }

    /// Push the arguments of a call. `None`: they are one array, because of a
    /// spread or because there are too many for the instruction.
    fn arguments(&mut self, args: &[Argument]) -> Result<Option<u8>, JsError> {
        self.arguments_to(None, args)
    }

    fn arguments_to(
        &mut self,
        callee: Option<&Expr>,
        args: &[Argument],
    ) -> Result<Option<u8>, JsError> {
        if args.len() > 200 || args.iter().any(|arg| matches!(arg, Argument::Spread(_))) {
            self.argument_list(args)?;
            return Ok(None);
        }
        for (at, argument) in args.iter().enumerate() {
            if let Argument::Expr(argument) = argument
                && !callee.is_some_and(|callee| self.passes_arguments(callee, args, at))
            {
                self.expression(argument)?;
            }
        }
        Ok(Some(args.len() as u8))
    }

    fn argument_list(&mut self, args: &[Argument]) -> Result<(), JsError> {
        self.chunk.push(Op::NewArray);
        for argument in args {
            match argument {
                Argument::Expr(argument) => {
                    self.expression(argument)?;
                    self.chunk.push(Op::ArrayPush);
                }
                Argument::Spread(argument) => {
                    self.spread(argument)?;
                    self.chunk.push(Op::ArrayPushSpread);
                }
            }
        }
        Ok(())
    }

    /// Run the class's field initialisers on `this`.
    fn create_fields(&mut self) -> Result<(), JsError> {
        self.expression(&Expr::This)?;
        if self.has_private {
            self.chunk.push(Op::InitPrivate);
        }
        self.chunk.push(Op::InitFields);
        self.chunk.push(Op::Pop);
        Ok(())
    }

    /// Define a method or accessor on the object on top of the stack.
    fn method(
        &mut self,
        kind: MethodKind,
        key: &PropKey,
        function: &Function,
        enumerable: bool,
    ) -> Result<(), JsError> {
        self.push_prop_key(key)?;
        if let PropKey::Ident(name) | PropKey::Str(name) = key {
            // A private method is called `#name`, without the key's prefix.
            let text = self.names.str(*name);
            let text = match text.strip_prefix("@@") {
                // Without what tells a shadowed name from the outer one.
                Some(private) if private.starts_with('#') => {
                    &private[..private[1..].find('#').map_or(private.len(), |i| i + 1)]
                }
                _ => text,
            };
            let named = match kind {
                MethodKind::Get => alloc::format!("get {text}"),
                MethodKind::Set => alloc::format!("set {text}"),
                _ if name.is_private() => String::from(text),
                _ => String::new(),
            };
            self.pending_name = Some(match named.is_empty() {
                true => *name,
                false => self.names.intern(&named),
            });
        }
        self.closure(function)?;
        if matches!(key, PropKey::Computed(_)) {
            self.chunk.push(Op::NameFunction(match kind {
                MethodKind::Get => 1,
                MethodKind::Set => 2,
                _ => 0,
            }));
        }
        self.chunk.push(match kind {
            MethodKind::Get => Op::DefineGetter(enumerable),
            MethodKind::Set => Op::DefineSetter(enumerable),
            _ => Op::DefineMethod(enumerable),
        });
        Ok(())
    }

    /// Push a function that does not see its own name.
    fn closure(&mut self, function: &Function) -> Result<(), JsError> {
        self.is_declaration = true;
        let proto = self.compile_function(function)?;
        let index = self.chunk.function(proto);
        self.chunk.push(Op::MakeClosure(index));
        Ok(())
    }

    /// Push a class.
    fn class(&mut self, class: &Class) -> Result<(), JsError> {
        let name = self.pending_name.take().or(class.name);
        let outer_strict = core::mem::replace(&mut self.strict, true);
        let function = |params, body| Function {
            span: 0..0,
            name: None,
            params,
            body: FunctionBody::Block(body),
            is_arrow: false,
            is_async: false,
            is_generator: false,
            lazy: None,
        };
        // A computed field name is evaluated once, with the class, and kept
        // in a local that the initialiser reads.
        let members = &class.members;
        let mut keys: Vec<(usize, Name, Box<Function>)> = Vec::new();
        for (index, member) in members.iter().enumerate() {
            if !matches!(member.kind, MethodKind::Field | MethodKind::Static)
                || !matches!(member.key, PropKey::Computed(_))
            {
                continue;
            }
            let mut function = member.function.clone();
            if let FunctionBody::Block(body) = &mut function.body
                && let Some(Stmt::Expr(Expr::Assign { target, .. })) = body.first_mut()
                && let Expr::Member { property, .. } = &mut **target
            {
                let name = self.names.intern(&alloc::format!("@@key{index}"));
                *property = MemberProperty::Computed(Box::new(Expr::Ident(name)));
                keys.push((index, name, function));
            }
        }
        let function_of = |index: usize| {
            let replaced = keys.iter().find(|key| key.0 == index);
            replaced.map_or(&members[index].function, |key| &key.2)
        };
        // Private methods and accessors are each object's own, given to it
        // where its fields are.
        let private_methods = members.iter().any(|member| {
            !member.is_static
                && matches!(
                    member.kind,
                    MethodKind::Method | MethodKind::Get | MethodKind::Set
                )
                && matches!(&member.key, PropKey::Ident(n) | PropKey::Str(n) if n.is_private())
        });
        let mut fields: Vec<Stmt> = members
            .iter()
            .enumerate()
            .filter(|(_, member)| member.kind == MethodKind::Field)
            .filter_map(|(index, _)| match &function_of(index).body {
                FunctionBody::Block(body) => body.first().cloned(),
                FunctionBody::Expr(_) => None,
            })
            .collect();
        if private_methods && fields.is_empty() {
            fields.push(Stmt::Expr(Expr::Ident(names::UNDEFINED)));
        }
        let is_derived = class.super_class.is_some();
        let default = if is_derived {
            // Without a constructor, the arguments go up.
            function(
                alloc::vec![Pattern::Rest(Box::new(Pattern::Ident(names::ARGS)))],
                alloc::vec![Stmt::Expr(Expr::Call {
                    callee: Box::new(Expr::Super),
                    args: alloc::vec![Argument::Spread(Expr::Ident(names::ARGS))],
                    optional: false,
                })],
            )
        } else {
            function(Vec::new(), Vec::new())
        };
        let constructor = class
            .members
            .iter()
            .find(|member| member.kind == MethodKind::Constructor)
            .map_or(&default, |member| member.function.as_ref());

        // The class's own name, for its members.
        self.push_block();
        let own_slot = class.name.map(|name| self.declare(name));

        // Each class evaluation creates fresh private keys/brands for its members.
        let mut private_seen = BTreeSet::new();
        for member in &class.members {
            if let PropKey::Ident(name) | PropKey::Str(name) = &member.key
                && name.is_private()
                && private_seen.insert(*name)
            {
                let slot = self.declare(*name);
                let index = self.text(*name);
                self.chunk.push(Op::NewPrivate(index));
                self.chunk.push(Op::SetLocal(slot));
                self.chunk.push(Op::Pop);
            }
        }

        let outer_private = core::mem::replace(&mut self.has_private, private_methods);
        let outer_fields =
            core::mem::replace(&mut self.has_fields, is_derived && !fields.is_empty());
        self.fields_first = !is_derived && !fields.is_empty();
        self.pending_name = name;
        self.is_declaration = true;
        self.next_super_call = is_derived;
        let mut proto = self.compile_function(constructor)?;
        proto.is_class = true;
        proto.span = class.span.clone();
        proto.is_derived = is_derived;
        let index = self.chunk.function(proto);
        self.chunk.push(Op::MakeClosure(index));
        self.has_fields = outer_fields;
        self.has_private = outer_private;

        if let Some(parent) = &class.super_class {
            self.expression(parent)?;
        }
        self.chunk.push(Op::DefineClass(is_derived));
        if let Some(slot) = own_slot {
            self.chunk.push(Op::SetLocal(slot));
        }

        let prototype = self.text(names::PROTOTYPE);
        for (index, member) in members.iter().enumerate() {
            if let Some((_, name, _)) = keys.iter().find(|key| key.0 == index)
                && let PropKey::Computed(expr) = &member.key
            {
                self.expression(expr)?;
                self.chunk.push(Op::ToKey);
                let slot = self.declare(*name);
                self.chunk.push(Op::SetLocal(slot));
                self.chunk.push(Op::Pop);
            }
            if matches!(
                member.kind,
                MethodKind::Constructor | MethodKind::Field | MethodKind::Static
            ) {
                continue;
            }
            self.chunk.push(Op::Dup);
            if !member.is_static {
                self.chunk.push(Op::Const(prototype));
                self.chunk.push(Op::GetProp);
            }
            self.method(member.kind, &member.key, &member.function, false)?;
            self.chunk.push(Op::Pop);
        }
        if private_methods {
            self.chunk.push(Op::HidePrivate);
        }
        if !fields.is_empty() {
            self.chunk.push(Op::Dup);
            self.chunk.push(Op::Const(prototype));
            self.chunk.push(Op::GetProp);
            self.next_field = true;
            self.method(
                MethodKind::Method,
                &PropKey::Ident(names::FIELDS),
                &function(Vec::new(), fields),
                false,
            )?;
            self.chunk.push(Op::Pop);
        }
        // Static fields and blocks run last, with the class as `this`.
        for (index, member) in members.iter().enumerate() {
            if member.kind == MethodKind::Static {
                self.method(
                    MethodKind::Method,
                    &PropKey::Ident(names::STATIC_BLOCK),
                    function_of(index),
                    false,
                )?;
                self.chunk.push(Op::Dup);
                self.chunk.push(Op::Dup);
                let key = self.text(names::STATIC_BLOCK);
                self.chunk.push(Op::Const(key));
                self.chunk.push(Op::GetProp);
                self.chunk.push(Op::CallMethod(0));
                self.chunk.push(Op::Pop);
            }
        }
        self.pop_scope();
        self.strict = outer_strict;
        Ok(())
    }

    /// An expression whose value nobody reads.
    fn effect(&mut self, expr: &Expr) -> Result<(), JsError> {
        match expr {
            Expr::Update { op, arg, .. } => self.update(*op, true, arg)?,
            _ => self.expression(expr)?,
        }
        self.chunk.push(Op::Pop);
        Ok(())
    }

    fn update(&mut self, op: UpdateOp, prefix: bool, arg: &Expr) -> Result<(), JsError> {
        let step = match op {
            UpdateOp::Inc => Op::Inc,
            UpdateOp::Dec => Op::Dec,
        };
        if let Expr::Ident(name) = *arg {
            let resolved = self.resolve(name);
            if !self.withs(name).is_empty() {
                let old_slot = self.temporary();
                let new_slot = self.temporary();
                self.through_withs(
                    name,
                    |this, with, key| {
                        this.load_with(with);
                        this.chunk.push(Op::Dup);
                        this.chunk.push(Op::Const(key));
                        this.chunk.push(if with.is_eval {
                            Op::GetProp
                        } else {
                            Op::WithGet(this.strict)
                        });
                        this.chunk.push(Op::ToNumeric);
                        this.chunk.push(Op::SetLocal(old_slot));
                        this.chunk.push(Op::Pop);
                        this.chunk.push(Op::GetLocal(old_slot));
                        this.chunk.push(step);
                        this.chunk.push(Op::SetLocal(new_slot));
                        this.chunk.push(Op::Pop);
                        this.chunk.push(Op::Const(key));
                        this.chunk.push(Op::GetLocal(new_slot));
                        this.chunk.push(if with.is_eval {
                            this.set_prop_op()
                        } else {
                            Op::WithSet(this.strict)
                        });
                        this.chunk.push(Op::Pop);
                        this.chunk
                            .push(Op::GetLocal(if prefix { new_slot } else { old_slot }));
                    },
                    |this| {
                        this.load_plain(&resolved, name);
                        this.chunk.push(Op::ToNumeric);
                        if !prefix {
                            this.chunk.push(Op::Dup);
                        }
                        this.chunk.push(step);
                        this.store_plain(&resolved, name);
                        if !prefix {
                            this.chunk.push(Op::Pop);
                        }
                    },
                );
                return Ok(());
            }
            self.load_resolved(&resolved, name);
            self.chunk.push(Op::ToNumeric);
            if !prefix {
                self.chunk.push(Op::Dup);
            }
            self.chunk.push(step);
            self.store_resolved(&resolved, name);
            if !prefix {
                self.chunk.push(Op::Pop);
            }
            return Ok(());
        }
        let Expr::Member {
            object, property, ..
        } = arg
        else {
            return Err(JsError::new("invalid target for `++`/`--`", 0, 0));
        };
        let old_slot = self.temporary();
        let new_slot = self.temporary();

        // The object and the key run once, however often they are used.
        let (object_slot, key_slot) = (self.temporary(), self.temporary());
        let (get, set) = member_ops(object, self.strict);
        self.expression(object)?;
        self.chunk.push(Op::SetLocal(object_slot));
        self.chunk.push(Op::Pop);
        self.push_key(property)?;
        if matches!(property, MemberProperty::Computed(_)) {
            self.chunk.push(Op::ToKeyFor(object_slot));
        }
        self.chunk.push(Op::SetLocal(key_slot));
        self.chunk.push(Op::Pop);
        self.chunk.push(Op::GetLocal(object_slot));
        self.chunk.push(Op::GetLocal(key_slot));
        self.chunk.push(get);
        self.chunk.push(Op::ToNumeric);
        self.chunk.push(Op::SetLocal(old_slot));
        self.chunk.push(Op::Pop);
        self.chunk.push(Op::GetLocal(old_slot));
        self.chunk.push(step);
        self.chunk.push(Op::SetLocal(new_slot));
        self.chunk.push(Op::Pop);

        self.chunk.push(Op::GetLocal(object_slot));
        self.chunk.push(Op::GetLocal(key_slot));
        self.chunk.push(Op::GetLocal(new_slot));
        self.chunk.push(set.unwrap_or(self.set_prop_op()));
        self.chunk.push(Op::Pop);

        self.chunk
            .push(Op::GetLocal(if prefix { new_slot } else { old_slot }));
        Ok(())
    }

    fn load_resolved(&mut self, resolved: &Resolved, name: Name) {
        self.through_withs(
            name,
            |this, with, key| this.read_with(with, key, false),
            |this| this.load_plain(resolved, name),
        );
    }

    fn load_plain(&mut self, resolved: &Resolved, name: Name) {
        match resolved {
            Resolved::Local(slot) => {
                self.chunk.push(Op::GetLocal(*slot));
            }
            Resolved::Outer(hops, slot) => {
                self.chunk.push(Op::GetOuter(*hops, *slot));
            }
            Resolved::Global => {
                let index = self.text(name);
                self.chunk.push(Op::GetGlobal(index));
            }
        }
        // Reading an uninitialised `let` is a `ReferenceError`, not
        // `undefined`.
        if self.is_let_binding(name) {
            let index = self.text(name);
            self.chunk.push(Op::TdzCheck(index));
        }
    }

    /// Assigns to a variable, unless it is constant.
    // shortcut: a script's constants are only known to that script.
    fn store_resolved(&mut self, resolved: &Resolved, name: Name) {
        self.through_withs(name, Compiler::write_with, |this| {
            this.store_plain(resolved, name);
        });
    }

    fn store_plain(&mut self, resolved: &Resolved, name: Name) {
        let owner = self
            .scopes
            .iter()
            .rfind(|scope| scope.has(name))
            .or(self.scopes.first());
        let imported = matches!(resolved, Resolved::Global) && self.imports.contains(name);
        if imported || owner.is_some_and(|scope| scope.is_const(name)) {
            self.chunk.push(Op::ConstAssign);
        } else {
            self.store_slot(resolved, name);
        }
    }

    fn store_slot(&mut self, resolved: &Resolved, name: Name) {
        match resolved {
            Resolved::Local(slot) => {
                self.chunk.push(Op::SetLocal(*slot));
            }
            Resolved::Outer(hops, slot) => {
                self.chunk.push(Op::SetOuter(*hops, *slot));
            }
            Resolved::Global => {
                let index = self.text(name);
                self.chunk.push(if self.strict {
                    Op::SetGlobalStrict(index)
                } else {
                    Op::SetGlobal(index)
                });
            }
        }
    }

    fn assignment(&mut self, op: AssignOp, target: &Expr, value: &Expr) -> Result<(), JsError> {
        if op == AssignOp::Assign {
            match target {
                Expr::Ident(name) => {
                    let resolved = self.resolve(*name);
                    let withs = self.withs(*name);
                    if !withs.is_empty() && withs.iter().any(|w| !w.is_eval) {
                        // Resolve target `with` object once (O(n) linear: RHS compiled once!).
                        let target_slot = self.temporary();
                        let eval_slot = self.temporary();
                        self.through_withs(
                            *name,
                            |this, with, _| {
                                this.load_with(with);
                                this.chunk.push(Op::SetLocal(target_slot));
                                this.chunk.push(Op::Pop);
                                this.chunk
                                    .push(if with.is_eval { Op::True } else { Op::False });
                                this.chunk.push(Op::SetLocal(eval_slot));
                                this.chunk.push(Op::Pop);
                            },
                            |this| {
                                this.chunk.push(Op::Undefined);
                                this.chunk.push(Op::SetLocal(target_slot));
                                this.chunk.push(Op::Pop);
                            },
                        );
                        let val_slot = self.temporary();
                        self.named(value, *name)?;
                        self.chunk.push(Op::SetLocal(val_slot));
                        self.chunk.push(Op::Pop);

                        self.chunk.push(Op::GetLocal(target_slot));
                        let miss = self.chunk.emit_jump(Op::JumpIfNullish(0));
                        self.chunk.push(Op::Pop);
                        let key = self.text(*name);
                        self.chunk.push(Op::GetLocal(eval_slot));
                        let not_eval = self.chunk.emit_jump(Op::JumpIfFalse(0));
                        self.chunk.push(Op::Pop);
                        self.chunk.push(Op::GetLocal(target_slot));
                        self.chunk.push(Op::Const(key));
                        self.chunk.push(Op::GetLocal(val_slot));
                        self.chunk.push(self.set_prop_op());
                        let done1 = self.chunk.emit_jump(Op::Jump(0));
                        self.chunk.patch_jump(not_eval);
                        self.chunk.push(Op::Pop);
                        self.chunk.push(Op::GetLocal(target_slot));
                        self.chunk.push(Op::Const(key));
                        self.chunk.push(Op::GetLocal(val_slot));
                        self.chunk.push(Op::WithSet(self.strict));
                        let done2 = self.chunk.emit_jump(Op::Jump(0));
                        self.chunk.patch_jump(miss);
                        self.chunk.push(Op::Pop);
                        self.chunk.push(Op::GetLocal(val_slot));
                        self.store_plain(&resolved, *name);
                        self.chunk.patch_jump(done1);
                        self.chunk.patch_jump(done2);
                        return Ok(());
                    }
                    // The reference is resolved before the value runs; a
                    // literal or a function cannot change the answer.
                    let early = (self.strict
                        && matches!(resolved, Resolved::Global)
                        && !self.imports.contains(*name)
                        && withs.is_empty()
                        && !matches!(
                            value,
                            Expr::Number(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Function(_)
                        ))
                    .then(|| self.text(*name));
                    if let Some(index) = early {
                        self.chunk.push(Op::ResolveGlobal(index));
                    }
                    self.named(value, *name)?;
                    if let Some(index) = early {
                        self.chunk.push(Op::CheckResolved(index));
                    }
                    self.store_resolved(&resolved, *name);
                }
                Expr::Member {
                    object, property, ..
                } => {
                    self.expression(object)?;
                    if let MemberProperty::Named(name) = property
                        && name.is_private()
                    {
                        self.private_check(*name);
                    }
                    let named = self.field_name(object, property);
                    if named.is_none() {
                        self.push_key(property)?;
                    }
                    self.expression(value)?;
                    let set = member_ops(object, self.strict)
                        .1
                        .unwrap_or(self.set_prop_op());
                    self.chunk.push(match named {
                        Some(name) => Op::SetField(name, self.strict),
                        None => set,
                    });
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
                // Inside `with`, one object is chosen for both the read and
                // the write.
                let result_slot = (!self.withs(*name).is_empty()).then(|| self.temporary());
                let (mut failed, mut result) = (Ok(()), Ok(()));
                self.through_withs(
                    *name,
                    |this, with, key| {
                        let Some(result_slot) = result_slot else {
                            return;
                        };
                        this.load_with(with);
                        this.chunk.push(Op::Dup);
                        this.chunk.push(Op::Const(key));
                        this.chunk.push(if with.is_eval {
                            Op::GetProp
                        } else {
                            Op::WithGet(this.strict)
                        });
                        if let Err(error) = this.expression(value) {
                            failed = Err(error);
                        }
                        this.chunk.push(binary);
                        this.chunk.push(Op::SetLocal(result_slot));
                        this.chunk.push(Op::Pop);
                        this.chunk.push(Op::Const(key));
                        this.chunk.push(Op::GetLocal(result_slot));
                        this.chunk.push(if with.is_eval {
                            this.set_prop_op()
                        } else {
                            Op::WithSet(this.strict)
                        });
                    },
                    |this| {
                        let resolved = this.resolve(*name);
                        this.load_plain(&resolved, *name);
                        let done = this.expression(value);
                        this.chunk.push(binary);
                        this.store_plain(&resolved, *name);
                        if let Err(error) = done {
                            result = Err(error);
                        }
                    },
                );
                failed.and(result)
            }
            Expr::Member {
                object, property, ..
            } => {
                // A name needs no temporaries: the object waits on the stack,
                // right under the operands, for the store.
                if let Some(name) = self.field_name(object, property) {
                    self.expression(object)?;
                    self.chunk.push(Op::Dup);
                    self.chunk.push(Op::Const(name));
                    self.chunk.push(Op::GetProp);
                    self.expression(value)?;
                    self.chunk.push(binary);
                    self.chunk.push(Op::SetField(name, self.strict));
                    return Ok(());
                }
                let object_slot = self.temporary();
                let key_slot = self.temporary();
                let result_slot = self.temporary();
                self.expression(object)?;
                self.chunk.push(Op::SetLocal(object_slot));
                self.chunk.push(Op::Pop);
                self.push_key(property)?;
                if matches!(property, MemberProperty::Computed(_)) {
                    self.chunk.push(Op::ToKeyFor(object_slot));
                }
                self.chunk.push(Op::SetLocal(key_slot));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(member_ops(object, self.strict).0);
                self.expression(value)?;
                self.chunk.push(binary);
                self.chunk.push(Op::SetLocal(result_slot));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(Op::GetLocal(result_slot));
                let set = member_ops(object, self.strict)
                    .1
                    .unwrap_or(self.set_prop_op());
                self.chunk.push(set);
                Ok(())
            }
            _ => Err(JsError::new("invalid assignment target", 0, 0)),
        }
    }

    /// Throws a `TypeError` unless the object on top has the private member.
    fn private_check(&mut self, name: Name) {
        self.chunk.push(Op::Dup);
        self.push_private_key(name);
        self.chunk.push(Op::Swap);
        self.chunk.push(Op::In);
        let there = self.chunk.emit_jump(Op::JumpIfTrue(0));
        // The one instruction that only throws a `TypeError`.
        self.chunk.push(Op::ConstAssign);
        self.chunk.patch_jump(there);
        self.chunk.push(Op::Pop);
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
                let resolved = self.resolve(*name);
                self.load_resolved(&resolved, *name);
                self.chunk.push(Op::Dup);
                let assign = self.chunk.emit_jump(test);
                self.chunk.push(Op::Pop);
                let end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(assign);
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::Pop);
                self.named(value, *name)?;
                self.store_resolved(&resolved, *name);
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
                if matches!(property, MemberProperty::Computed(_)) {
                    self.chunk.push(Op::ToKeyFor(object_slot));
                }
                self.chunk.push(Op::SetLocal(key_slot));
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.chunk.push(member_ops(object, self.strict).0);
                self.chunk.push(Op::Dup);
                let assign = self.chunk.emit_jump(test);
                self.chunk.push(Op::Pop);
                let end = self.chunk.emit_jump(Op::Jump(0));
                self.chunk.patch_jump(assign);
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::Pop);
                self.chunk.push(Op::GetLocal(object_slot));
                self.chunk.push(Op::GetLocal(key_slot));
                self.expression(value)?;
                let set = member_ops(object, self.strict)
                    .1
                    .unwrap_or(self.set_prop_op());
                self.chunk.push(set);
                self.chunk.patch_jump(end);
            }
            _ => return Err(JsError::new("invalid assignment target", 0, 0)),
        }
        Ok(())
    }

    // --------------------------------------------------------------- functions

    /// The function without its code, if that can wait for the first call.
    fn defer_function(&mut self, function: &Function) -> Option<FunctionProto> {
        let index = function.lazy?;
        if self.fields_first || self.scopes.iter().any(|scope| scope.with.is_some()) {
            return None;
        }
        let name = self.pending_name.take().or(function.name);
        let is_declaration = core::mem::take(&mut self.is_declaration);
        (self.next_super_call, self.next_field) = (false, false);
        let script = self.script.clone();
        let later = script.later.borrow();
        let row = later.functions[index as usize];
        // Each name once, however many functions inside use it.
        let mut wanted: Vec<Name> = later.names_in(index).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let mut imports = NameMap::default();
        for &name in &wanted {
            if let Some(import) = self.imports.get(name)
                && !self.scopes.iter().any(|scope| scope.has(name))
            {
                imports.insert(name, *import);
            }
        }
        if !imports.is_empty() {
            // Where the module keeps what it imports.
            wanted.push(names::MODULES);
        }
        let mut captured = Vec::new();
        let mut chunk = Chunk::default();
        for name in wanted {
            // One environment up: the function's own is the first.
            let mut hops = 1u16;
            let mut found = false;
            for scope in self.scopes.iter().rev() {
                if let Some(&Variable {
                    slot: Some(slot),
                    is_let,
                    is_const,
                }) = scope.names.get(name)
                {
                    captured.push(Captured {
                        name,
                        hops,
                        slot,
                        is_let,
                        is_const,
                    });
                    chunk.code.push(Op::GetOuter(hops, slot));
                    found = true;
                    break;
                }
                if scope.is_function || scope.is_env {
                    hops += 1;
                }
            }
            // The script's own `const`s are globals that must stay read-only.
            if !found
                && self
                    .scopes
                    .first()
                    .is_some_and(|scope| scope.is_const(name))
            {
                captured.push(Captured {
                    name,
                    hops: 0,
                    slot: 0,
                    is_let: false,
                    is_const: true,
                });
            }
        }
        captured.shrink_to_fit();
        chunk.name = self.function_name(name);
        chunk.at = function.span.start;
        chunk.script = self.source.as_ptr() as usize;
        chunk.n_params = row.n_params;
        Some(FunctionProto {
            chunk: Rc::new(chunk),
            source: self.source.clone(),
            span: function.span.clone(),
            is_arrow: function.is_arrow,
            is_generator: function.is_generator,
            is_async: function.is_async,
            is_class: false,
            is_derived: false,
            strict: self.strict || row.is_strict,
            uses_arguments: false,
            lists_arguments: false,
            length: row.length,
            rest: None,
            itself: None,
            mapped_params: Vec::new(),
            lazy: Some(Rc::new(Lazy {
                script: self.script.clone(),
                index,
                names: captured,
                imports: Rc::new(imports),
                name,
                is_declaration,
                strict: self.strict,
                compiled: Default::default(),
            })),
        })
    }

    /// What a function says it is called.
    fn function_name(&mut self, name: Option<Name>) -> Option<String> {
        let name = match name? {
            names::STAR_DEFAULT => names::DEFAULT,
            name => name,
        };
        Some(String::from(self.names.str(name)))
    }

    /// The code of a function `defer_function` left out.
    pub fn compile_deferred(
        stub: &FunctionProto,
        lazy: &Lazy,
        stack: usize,
    ) -> Result<FunctionProto, JsError> {
        let script = &lazy.script;
        let function =
            crate::parser::parse_later(&stub.source, script, lazy.index, lazy.strict, stack)?;
        let mut compiler = Compiler::new();
        compiler.source = stub.source.clone();
        compiler.script = script.clone();
        compiler.imports = lazy.imports.clone();
        compiler.strict = lazy.strict;
        compiler.stack = stack;
        compiler.is_declaration = lazy.is_declaration;
        compiler.pending_name = lazy.name;
        // The scopes around it, with only the names it may reach: one for each
        // environment, and the script's, which is never empty of scopes.
        let levels = lazy.names.iter().map(|n| n.hops).max().unwrap_or(0).max(1);
        for _ in 0..levels {
            compiler.push_function();
        }
        for known in &lazy.names {
            // The innermost is the last.
            let level = usize::from(levels - known.hops.max(1));
            let scope = match known.hops {
                0 => &mut compiler.scopes[0],
                _ => &mut compiler.scopes[level],
            };
            *scope.variable(known.name) = Variable {
                slot: (known.hops > 0).then_some(known.slot),
                is_let: known.is_let,
                is_const: known.is_const,
            };
        }
        compiler.names = script.names.take();
        let done = compiler.compile_function(&function);
        script.names.replace(core::mem::take(&mut compiler.names));
        done
    }

    fn compile_function(&mut self, function: &Function) -> Result<FunctionProto, JsError> {
        if let Some(stub) = self.defer_function(function) {
            return Ok(stub);
        }
        // The parser left its code out; here it is needed after all.
        let whole;
        let function = if let Some(index) = function.lazy {
            self.script.names.replace(core::mem::take(&mut self.names));
            let again = crate::parser::parse_later(
                &self.source,
                &self.script,
                index,
                self.strict,
                self.stack,
            );
            self.names = self.script.names.take();
            whole = again?;
            &whole
        } else {
            function
        };
        let name = self.pending_name.take().or(function.name);
        let name = self.function_name(name);
        let sees_itself = !core::mem::take(&mut self.is_declaration) && !function.is_arrow;
        let fields_first = core::mem::take(&mut self.fields_first);
        let outer_chunk = core::mem::take(&mut self.chunk);
        self.chunk.code = (self.spare.pop()).unwrap_or_else(|| Vec::with_capacity(128));
        self.chunk.constants.reserve(16);
        let outer_loops = core::mem::take(&mut self.loops);
        // A function in a labelled loop's head must not steal its label.
        let outer_label = self.pending_label.take();
        let outer_slots = self.slot_count;
        let outer_env_layers = self.env_layers;
        let outer_async_generator = core::mem::replace(
            &mut self.async_generator,
            function.is_async && function.is_generator,
        );
        let outer_lets = core::mem::take(&mut self.let_slots);
        let outer_finalizers = core::mem::take(&mut self.finalizers);
        let outer_handler_depth = self.handler_depth;
        self.handler_depth = 0;
        self.env_layers = 0;
        self.slot_count = 0;
        let outer_eval = (self.super_call, self.in_field);
        let next = (
            core::mem::take(&mut self.next_super_call),
            core::mem::take(&mut self.next_field),
        );
        if !function.is_arrow {
            (self.super_call, self.in_field) = next;
        }

        self.push_function();
        if !function.is_arrow {
            self.declare(names::THIS);
            self.declare(names::ARGUMENTS);
            self.declare(names::NEW_TARGET);
        }
        // Every parameter owns exactly one slot, in order, because the caller
        // places the arguments at `base + index`. A destructuring parameter
        // keeps the argument in its slot and unpacks it in the prologue below.
        let mut patterns: Vec<(u16, &Pattern)> = Vec::new();
        let mut rest = None;
        let mut length = None;
        // From the first default on, a parameter is uninitialised until its
        // turn: its argument waits in a temporary.
        // Unless no default can tell the difference, which costs less.
        let first_expr = function.params.iter().enumerate().position(|(index, p)| {
            pattern_has_expr(p)
                && !matches!(p, Pattern::Default { target, value }
                    if matches!(**target, Pattern::Ident(_))
                        && blind(value, &function.params[index..]))
        });
        let mut waiting: Vec<u16> = Vec::new();
        for (index, parameter) in function.params.iter().enumerate() {
            let (name, unpacks) = match parameter {
                Pattern::Ident(name) => (Some(*name), false),
                Pattern::Default { target, .. } => match &**target {
                    Pattern::Ident(name) => (Some(*name), true),
                    _ => (None, true),
                },
                Pattern::Rest(inner) => match &**inner {
                    Pattern::Ident(name) => (Some(*name), false),
                    _ => (None, true),
                },
                _ => (None, true),
            };
            if matches!(parameter, Pattern::Rest(_)) {
                rest = Some(index as u16);
            }
            if matches!(parameter, Pattern::Rest(_) | Pattern::Default { .. }) {
                length.get_or_insert(index as u16);
            }
            let slot = match name {
                Some(name) => {
                    // `(a, a)`, or a parameter called `arguments`: the last one
                    // takes the name.
                    if let Some(scope) = self.scopes.last_mut() {
                        *scope.variable(name) = Variable::default();
                    }
                    self.declare(name)
                }
                None => self.temporary(),
            };
            if first_expr.is_some_and(|first| index >= first) {
                waiting.push(slot);
                patterns.push((slot, parameter));
            } else if unpacks {
                patterns.push((slot, parameter));
            }
        }
        for (_, pattern) in &patterns {
            self.declare_var_pattern(pattern);
        }
        if first_expr.is_some() {
            // Only now: parameters own the first slots, in order.
            for (source, _) in &mut patterns {
                if waiting.contains(source) {
                    let argument = self.temporary();
                    self.chunk.push(Op::GetLocal(*source));
                    self.chunk.push(Op::SetLocal(argument));
                    self.chunk.push(Op::Pop);
                    *source = argument;
                }
            }
            let mut names = Vec::new();
            for parameter in &function.params {
                crate::parser::bound(parameter, &mut names);
            }
            let mut later = Vec::new();
            for parameter in &function.params[first_expr.unwrap_or(0)..] {
                crate::parser::bound(parameter, &mut later);
            }
            waiting.extend(
                later
                    .iter()
                    .filter_map(|name| match self.resolve_here(*name) {
                        Some(Resolved::Local(slot)) => Some(slot),
                        _ => None,
                    }),
            );
            waiting.sort_unstable();
            waiting.dedup();
            for slot in waiting {
                self.chunk.push(Op::Uninit);
                self.chunk.push(Op::SetLocal(slot));
                self.chunk.push(Op::Pop);
            }
            if let Some(scope) = self.scopes.last_mut() {
                for name in names {
                    scope.variable(name).is_let = true;
                }
            }
        }
        let mut itself = None;
        if sees_itself
            && let Some(name) = function.name
            && self.resolve_here(name).is_none()
        {
            itself = Some(self.declare(name));
        }
        if fields_first {
            self.create_fields()?;
        }
        // Separate body varEnv when formal parameters contain expressions
        // (ECMA-262 §10.2.11 step 27): parameter closures must not see body `var`s.
        let separate_body = matches!(&function.body, FunctionBody::Block(_))
            && function.params.iter().any(pattern_has_expr);
        if !separate_body && let FunctionBody::Block(body) = &function.body {
            let strict = self.strict;
            self.strict = strict || has_use_strict(body);
            let mut params = Vec::new();
            for parameter in &function.params {
                crate::parser::bound(parameter, &mut params);
            }
            self.hoist_vars(body, params);
            let sloppy = !self.strict;
            self.strict = strict;
            if sloppy && self.evals.iter().any(|at| function.span.contains(at)) {
                self.eval_vars()?;
            }
        }
        let outer_binds = self.binds_arguments;
        self.binds_arguments = self.resolve_here(names::ARGUMENTS).is_some()
            && (!function.is_arrow || function.params.iter().any(is_arguments));
        for (slot, pattern) in patterns {
            self.destructure(pattern, slot)?;
        }
        self.binds_arguments = outer_binds;
        if first_expr.is_some()
            && let Some(scope) = self.scopes.last_mut()
        {
            scope.names.values_mut().for_each(|v| v.is_let = false);
        }
        // A generator runs its parameters when called, and stops before the body.
        if function.is_generator {
            for op in [Op::Undefined, Op::Yield, Op::Pop] {
                self.chunk.push(op);
            }
        }

        if separate_body && let FunctionBody::Block(body) = &function.body {
            let strict = self.strict;
            self.strict = strict || has_use_strict(body);
            let params = self.scopes.len() - 1;
            self.push_var_block();
            self.hoist_vars(body, Vec::new());
            let mut body_vars: Vec<(Name, u16)> = self.scopes[params + 1].declared().collect();
            body_vars.sort_unstable_by_key(|v| self.names.str(v.0));
            for (name, body_slot) in body_vars {
                if let Some(param_slot) = self.scopes[params].slot(name) {
                    self.chunk.push(Op::GetLocal(param_slot));
                    self.chunk.push(Op::SetLocal(body_slot));
                    self.chunk.push(Op::Pop);
                }
            }
            let sloppy = !self.strict;
            self.strict = strict;
            if sloppy && self.evals.iter().any(|at| function.span.contains(at)) {
                self.eval_vars()?;
            }
        }

        let outer_strict = self.strict;
        match &function.body {
            FunctionBody::Block(body) => {
                self.strict = outer_strict || has_use_strict(body);
                self.statements(body)?;
                self.chunk.push(Op::Undefined);
                self.chunk.push(Op::Return);
            }
            FunctionBody::Expr(expr) => {
                self.expression(expr)?;
                self.push_return(calls_last(expr));
            }
        }

        if separate_body {
            self.pop_scope();
        }
        let strict = core::mem::replace(&mut self.strict, outer_strict);
        let uses_arguments = self.scopes.last().is_some_and(|scope| scope.uses_arguments);
        let mut lists_arguments = uses_arguments
            && !self
                .scopes
                .last()
                .is_some_and(|scope| scope.whole_arguments)
            && !self.evals.iter().any(|at| function.span.contains(at));
        let mut chunk = core::mem::replace(&mut self.chunk, outer_chunk);
        self.loops = outer_loops;
        self.pending_label = outer_label;
        self.finalizers = outer_finalizers;
        let derived = self.super_call;
        (self.super_call, self.in_field) = outer_eval;
        self.handler_depth = outer_handler_depth;
        self.env_layers = outer_env_layers;
        self.async_generator = outer_async_generator;
        let locals = self.slot_count;
        self.slot_count = outer_slots;
        self.pop_scope();

        let simple_params = function
            .params
            .iter()
            .all(|p| matches!(p, Pattern::Ident(_)));
        let mut mapped_params: Vec<Option<u16>> =
            if !strict && uses_arguments && !function.is_arrow && simple_params {
                let mut seen = BTreeSet::new();
                let mut slots = alloc::vec![None; function.params.len()];
                for (i, p) in function.params.iter().enumerate().rev() {
                    if let Pattern::Ident(name) = p
                        && seen.insert(*name)
                    {
                        slots[i] = Some(3 + i as u16);
                    }
                }
                slots
            } else {
                Vec::new()
            };
        // Without a write there is nothing to keep in step.
        lists_arguments &= !chunk.writes_arguments(&mapped_params);
        if lists_arguments {
            mapped_params.clear();
        }
        chunk.n_locals = locals;
        chunk.let_slots = core::mem::take(&mut self.let_slots);
        self.let_slots = outer_lets;
        chunk.n_params = function.params.len() as u16;
        chunk.name = name;
        chunk.at = function.span.start;
        chunk.script = self.source.as_ptr() as usize;
        // The instructions move to a list of their size, the long one is kept.
        let exact = chunk.code.as_slice().into();
        let mut code = core::mem::replace(&mut chunk.code, exact);
        code.clear();
        self.spare.push(code);
        // Only `super()` gives a function another `this`: compiled code has it
        // at hand without an environment.
        if !function.is_arrow && !derived {
            for op in &mut chunk.code {
                if *op == Op::GetLocal(0) {
                    *op = Op::This;
                }
            }
        }
        chunk.allocate_registers(&mapped_params, function.is_arrow);
        chunk.fuse();
        chunk.runs_through =
            !(function.is_generator || function.is_async) && mapped_params.is_empty();
        chunk.simple = chunk.runs_through && !uses_arguments;
        Ok(FunctionProto {
            chunk: Rc::new(chunk),
            source: self.source.clone(),
            span: function.span.clone(),
            is_arrow: function.is_arrow,
            is_generator: function.is_generator,
            is_async: function.is_async,
            is_class: false,
            is_derived: false,
            strict,
            uses_arguments,
            lists_arguments,
            length: length.unwrap_or(function.params.len() as u16),
            rest,
            itself,
            mapped_params,
            lazy: None,
        })
    }
}

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

/// The instructions that read and write a member of `object`; `None` for the
/// ordinary write of the current mode.
fn member_ops(object: &Expr, strict: bool) -> (Op, Option<Op>) {
    match object {
        Expr::Super => (Op::SuperGet, Some(Op::SuperSet(strict))),
        _ => (Op::GetProp, None),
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

fn pattern_has_expr(pattern: &Pattern) -> bool {
    match pattern {
        Pattern::Ident(_) => false,
        Pattern::Rest(inner) => pattern_has_expr(inner),
        Pattern::Default { .. } => true,
        Pattern::Array(items) => items.iter().flatten().any(pattern_has_expr),
        Pattern::Object(props) => props.iter().any(|p| match p {
            ObjectPatternProp::Key { key, value } => {
                matches!(key, PropKey::Computed(_)) || pattern_has_expr(value)
            }
            ObjectPatternProp::Shorthand { default, .. } => default.is_some(),
            ObjectPatternProp::Rest(_) => false,
        }),
    }
}

/// The names a statement list declares with `let`, `const` or `class`.
fn lexical_names(body: &[Stmt]) -> Vec<Name> {
    body.iter()
        .filter(|s| {
            matches!(s, Stmt::Class(_)) || matches!(s, Stmt::Var(d) if d.kind != VarKind::Var)
        })
        .flat_map(crate::parser::declared_names)
        .collect()
}

/// Whatever the compiler rejects is an early error.
fn early(mut error: JsError) -> JsError {
    if !error.message.contains("Error: ") {
        error.message.insert_str(0, "SyntaxError: ");
    }
    error
}

/// `"use strict"` as the first statement of a body.
pub(crate) fn has_use_strict(body: &[Stmt]) -> bool {
    match body.first() {
        Some(Stmt::Expr(Expr::Str(text))) => *text == names::USE_STRICT,
        _ => false,
    }
}

/// Whether evaluating `expr` cannot see the parameters `later`: it names none
/// of them and makes no closure or `eval` that could. `false` when unsure.
fn blind(expr: &Expr, later: &[Pattern]) -> bool {
    let blind = |expr| blind(expr, later);
    match expr {
        Expr::Number(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null => true,
        Expr::Ident(name) => {
            let mut names = Vec::new();
            for pattern in later {
                crate::parser::bound(pattern, &mut names);
            }
            !names.contains(name)
        }
        Expr::Binary { left, right, .. } => blind(left) && blind(right),
        Expr::Member {
            object,
            property: MemberProperty::Named(_),
            ..
        } => blind(object),
        Expr::Call { callee, args, .. } => {
            !matches!(**callee, Expr::Ident(names::EVAL))
                && blind(callee)
                && args
                    .iter()
                    .all(|a| matches!(a, Argument::Expr(a) if blind(a)))
        }
        _ => false,
    }
}

/// Whether the value of `expr` can be the value of a call, unchanged.
fn calls_last(expr: &Expr) -> bool {
    match expr {
        Expr::Call { .. } | Expr::TaggedTemplate { .. } => true,
        Expr::Conditional {
            consequent,
            alternate,
            ..
        } => calls_last(consequent) || calls_last(alternate),
        Expr::Binary {
            op: BinaryOp::LogicalAnd | BinaryOp::LogicalOr | BinaryOp::Nullish,
            right,
            ..
        } => calls_last(right),
        Expr::Sequence(list) => list.last().is_some_and(calls_last),
        _ => false,
    }
}

/// Whether `value` is a function or class without a name of its own.
fn nameless(value: &Expr) -> bool {
    match value {
        Expr::Function(function) => function.name.is_none(),
        Expr::Class(class) => class.name.is_none(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::Constant;

    /// What a deferred function is said to capture covers what its code does.
    #[test]
    fn a_stub_captures_what_the_code_reaches() {
        let pad = "/* ....................................................... */".repeat(4);
        let source = alloc::format!(
            "(function () {{ let a; const b = 1; var c, d, unused;
               function f(x = a) {{ {pad} let c; for (var i of [b]) {{ (() => i + c + d)(); }}
                 return {{ x, e() {{ return g }} }} }}
               {{ let g; function h() {{ {pad} return function () {{ return g + a }} }} }}
             }});"
        );
        let stack = crate::stack_floor(crate::MAX_NEST_BYTES);
        let program = crate::parser::parse_from(&source, stack).unwrap();
        let mut protos = alloc::vec![Compiler::compile_program(&program, stack).unwrap()];
        let mut stubs = 0;
        while let Some(chunk) = protos.pop() {
            for constant in &chunk.constants {
                let Constant::Function(proto) = constant else {
                    continue;
                };
                let Some(lazy) = &proto.lazy else {
                    protos.push((*proto.chunk).clone());
                    continue;
                };
                stubs += 1;
                let full = Compiler::compile_deferred(proto, lazy, stack).unwrap();
                let (mut said, mut used) = (BTreeSet::new(), BTreeSet::new());
                outer_slots(&proto.chunk, 1, &mut said);
                outer_slots(&full.chunk, 1, &mut used);
                assert!(said.is_superset(&used), "{said:?} {used:?}");
                assert!(!used.is_empty());
                protos.push((*full.chunk).clone());
            }
        }
        assert_eq!(stubs, 2);
    }

    fn outer_slots(chunk: &Chunk, depth: u16, found: &mut BTreeSet<(u16, u16)>) {
        for op in &chunk.code {
            if let Op::GetOuter(hops, slot) | Op::SetOuter(hops, slot) = *op
                && hops >= depth
            {
                found.insert((hops - depth, slot));
            }
        }
        for constant in &chunk.constants {
            if let Constant::Function(proto) = constant {
                outer_slots(&proto.chunk, depth + 1, found);
            }
        }
    }
}

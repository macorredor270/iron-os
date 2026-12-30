//! Execution of parsed commands, redirections and jobs.

use super::parser::{Node, Parser, Redir, assignment};
use super::{Flow, Job, Shell, TRAPPED, diagnostic, write};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use iron_rt::sys;

const MAX_DEPTH: usize = 500;
const MAX_JOBS: usize = 64;
const MAX_PIPELINE: usize = 64;
const MAX_SUBSTITUTION: usize = 4 << 20;
const F_GETFD: usize = 1;
const F_DUPFD_CLOEXEC: usize = 1030;

/// Descriptors to put back after a redirected builtin or compound command.
pub type Saved = Vec<(usize, Option<usize>)>;

fn restore(saved: Saved) {
    for (fd, copy) in saved.into_iter().rev() {
        match copy {
            Some(copy) => {
                let _ = sys::dup2(copy, fd);
                let _ = sys::close(copy);
            }
            None => {
                let _ = sys::close(fd);
            }
        }
    }
}

fn move_to(opened: usize, fd: usize) -> Result<(), i64> {
    if opened != fd {
        sys::dup2(opened, fd)?;
        let _ = sys::close(opened);
    }
    Ok(())
}

/// A descriptor from which `data` can be read.
fn text_descriptor(data: &str) -> Result<usize, i64> {
    let (read, write) = sys::pipe2(0)?;
    if data.len() <= 4096 {
        let _ = sys::write_all(write, data.as_bytes());
    } else {
        // Too big for the pipe buffer: a grandchild feeds it, so there is no zombie.
        match sys::fork()? {
            0 => {
                if matches!(sys::fork(), Ok(0)) {
                    let _ = sys::close(read);
                    let _ = sys::write_all(write, data.as_bytes());
                }
                sys::exit_group(0);
            }
            pid => {
                let _ = sys::waitpid(pid, 0);
            }
        }
    }
    let _ = sys::close(write);
    Ok(read)
}

/// Exit status of a raw wait4 status word.
pub fn exit_status(status: i32) -> i32 {
    let signal = status & 0x7f;
    if signal == 0 {
        (status >> 8) & 0xff
    } else {
        128 + signal
    }
}

/// The source of a command, for the job list.
fn label(node: &Node) -> String {
    match node {
        Node::Simple { words, .. } => words.join(" "),
        Node::Pipeline(commands) => commands.iter().map(label).collect::<Vec<_>>().join(" | "),
        _ => "shell".to_string(),
    }
}

impl Shell {
    /// Parses and runs source text one line at a time.
    pub fn source(&mut self, text: &str) {
        let mut text = text.to_string();
        loop {
            let aliases = self.aliases.clone();
            let mut parser = Parser::new(&text, &aliases);
            loop {
                let node = match parser.line() {
                    Ok(Some(node)) => node,
                    Ok(None) => return,
                    Err(error) => {
                        diagnostic(error);
                        self.status = 2;
                        if !self.interactive {
                            self.flow = Some(Flow::Abort);
                        }
                        return;
                    }
                };
                self.run(&node);
                if self.flow.is_some() {
                    return;
                }
                // Aliases defined by a line apply to the lines that follow it.
                if self.aliases != aliases {
                    break;
                }
            }
            text = parser.remaining();
        }
    }

    fn fail(&mut self, message: &str) {
        diagnostic(message);
        self.status = if message.ends_with("unbound variable") {
            127
        } else {
            1
        };
        // An expansion error ends a script and abandons an interactive command.
        self.flow = Some(Flow::Abort);
    }

    fn check_errexit(&mut self) {
        if self.status != 0 && self.guard == 0 && self.flow.is_none() {
            self.pseudo_trap(super::builtins::ERR);
        }
        if self.status != 0 && self.options.errexit && self.guard == 0 && self.flow.is_none() {
            self.exit(self.status);
        }
    }

    /// Runs the action of `trap ... ERR` or `RETURN`, never inside itself.
    fn pseudo_trap(&mut self, signal: usize) {
        if self.trapping {
            return;
        }
        if let Some(action) = self.traps.get(&signal).cloned() {
            let status = self.status;
            let flow = self.flow.take();
            self.trapping = true;
            self.source(&action);
            self.trapping = false;
            self.flow = self.flow.or(flow);
            self.status = status;
        }
    }

    /// Runs a condition: its failure does not trigger `set -e`.
    fn guarded(&mut self, node: &Node) -> i32 {
        self.guard += 1;
        self.run(node);
        self.guard -= 1;
        self.status
    }

    pub fn run_traps(&mut self) {
        let mut pending = TRAPPED.swap(0, Ordering::SeqCst);
        while pending != 0 {
            let signal = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if let Some(action) = self.traps.get(&signal).cloned() {
                let status = self.status;
                self.source(&action);
                self.status = status;
            } else if signal == 2 {
                self.status = 130;
                self.flow = Some(Flow::Abort);
            }
        }
    }

    /// Leaves the shell, running the EXIT trap once.
    pub fn exit(&mut self, status: i32) -> ! {
        self.status = status;
        if let Some(action) = self.traps.remove(&0) {
            self.flow = None;
            self.source(&action);
            if self.flow == Some(Flow::Exit) {
                sys::exit_group(self.status);
            }
        }
        sys::exit_group(status);
    }

    pub fn run(&mut self, node: &Node) {
        self.run_traps();
        if self.flow.is_some() || self.options.noexec {
            return;
        }
        let extras = self.extras.len();
        self.run_node(node);
        self.close_extras(extras);
    }

    fn run_node(&mut self, node: &Node) {
        let exec_here = core::mem::take(&mut self.exec_here);
        let background = core::mem::take(&mut self.background);
        match node {
            Node::Simple {
                assigns,
                words,
                redirs,
            } => {
                self.simple(assigns, words, redirs, exec_here, background);
                self.check_errexit();
            }
            Node::Pipeline(commands) => {
                if commands.len() > MAX_PIPELINE {
                    return self.fail("pipeline is too long");
                }
                let command = label(node);
                self.spawn(commands.len(), background, &command, &mut |shell, i| {
                    shell.exec_here = matches!(commands[i], Node::Simple { .. });
                    shell.run(&commands[i]);
                });
                self.check_errexit();
            }
            Node::Background(inner) => match **inner {
                Node::Simple { .. } | Node::Pipeline(_) => {
                    self.background = true;
                    self.run(inner);
                }
                _ => self.spawn(1, true, &label(inner), &mut |shell, _| shell.run(inner)),
            },
            Node::Subshell(inner) => {
                self.spawn(1, false, "( )", &mut |shell, _| shell.run(inner));
                self.check_errexit();
            }
            Node::Not(inner) => {
                self.status = i32::from(self.guarded(inner) == 0);
            }
            Node::AndOr(left, and, right) => {
                if (self.guarded(left) == 0) == *and {
                    self.run(right);
                }
            }
            Node::Seq(items) => {
                for item in items {
                    self.run(item);
                    if self.flow.is_some() {
                        break;
                    }
                }
            }
            Node::If { arms, otherwise } => {
                for (condition, body) in arms {
                    let truth = self.guarded(condition) == 0;
                    if self.flow.is_some() {
                        return;
                    }
                    if truth {
                        return self.run(body);
                    }
                }
                self.status = 0;
                if let Some(body) = otherwise {
                    self.run(body);
                }
            }
            Node::Loop {
                condition,
                body,
                until,
            } => {
                let mut status = 0;
                self.loops += 1;
                loop {
                    let truth = self.guarded(condition) == 0;
                    if self.flow.is_some() {
                        if self.leave_loop() {
                            break;
                        }
                        continue;
                    }
                    if truth == *until {
                        break;
                    }
                    self.run(body);
                    status = self.status;
                    if self.leave_loop() {
                        break;
                    }
                }
                self.loops -= 1;
                if self.flow.is_none() {
                    self.status = status;
                }
            }
            Node::For { name, words, body } => {
                let values = match words {
                    Some(words) => match self.fields(words) {
                        Ok(values) => values,
                        Err(error) => return self.fail(&error),
                    },
                    None => self.positional.clone(),
                };
                self.status = 0;
                self.loops += 1;
                for value in values {
                    if let Err(error) = self.set(name, &value) {
                        self.fail(&error);
                        break;
                    }
                    self.run(body);
                    if self.leave_loop() {
                        break;
                    }
                }
                self.loops -= 1;
            }
            Node::Select { name, words, body } => {
                let values = match words {
                    Some(words) => match self.fields(words) {
                        Ok(values) => values,
                        Err(error) => return self.fail(&error),
                    },
                    None => self.positional.clone(),
                };
                self.status = 0;
                if values.is_empty() {
                    return;
                }
                self.loops += 1;
                let mut menu = true;
                loop {
                    if core::mem::take(&mut menu) {
                        Shell::menu(&values);
                    }
                    write(2, &self.get("PS3").unwrap_or_else(|| "#? ".to_string()));
                    if self.read(&["-r".to_string()]) != 0 {
                        write(1, "\n");
                        self.status = 1;
                        break;
                    }
                    let reply = self.get("REPLY").unwrap_or_default();
                    if reply.is_empty() {
                        menu = true;
                        continue;
                    }
                    let place = reply.trim().parse::<usize>().unwrap_or(0);
                    let value = place.checked_sub(1).and_then(|i| values.get(i));
                    if let Err(error) = self.set(name, value.map_or("", String::as_str)) {
                        self.fail(&error);
                        break;
                    }
                    self.run(body);
                    if self.leave_loop() {
                        break;
                    }
                }
                self.loops -= 1;
            }
            Node::Time(inner, posix) => self.timed(inner, *posix),
            Node::ArithFor {
                init,
                condition,
                step,
                body,
            } => {
                if let Err(error) = self.arithmetic(init) {
                    return self.fail(&error);
                }
                let mut status = 0;
                self.loops += 1;
                loop {
                    self.run_traps();
                    if self.flow.is_some() {
                        break;
                    }
                    if !condition.trim().is_empty() {
                        match self.arithmetic(condition) {
                            Ok(0) => break,
                            Ok(_) => {}
                            Err(error) => {
                                self.fail(&error);
                                break;
                            }
                        }
                    }
                    self.run(body);
                    status = self.status;
                    if self.leave_loop() {
                        break;
                    }
                    if let Err(error) = self.arithmetic(step) {
                        self.fail(&error);
                        break;
                    }
                }
                self.loops -= 1;
                if self.flow.is_none() {
                    self.status = status;
                }
            }
            Node::Case { word, arms } => {
                let value = match self.single(word) {
                    Ok(value) => value,
                    Err(error) => return self.fail(&error),
                };
                self.status = 0;
                let mut falling = false;
                for (patterns, body, end) in arms {
                    let mut hit = falling;
                    for pattern in patterns {
                        if hit {
                            break;
                        }
                        match self.pattern(pattern) {
                            Ok(pattern) => hit = super::expand::match_name(&pattern, &value),
                            Err(error) => return self.fail(&error),
                        }
                    }
                    if hit {
                        self.run(body);
                        falling = *end == ";&";
                        if *end == ";;" || self.flow.is_some() {
                            break;
                        }
                    }
                }
            }
            Node::Function { name, body } => {
                self.functions.insert(name.clone(), body.clone());
                self.status = 0;
            }
            Node::Arith(text) => {
                match self.arithmetic(text) {
                    Ok(value) => self.status = i32::from(value == 0),
                    Err(error) => {
                        diagnostic(&error);
                        self.status = 1;
                    }
                }
                self.check_errexit();
            }
            Node::Cond(words) => {
                match self.condition(words) {
                    Ok(truth) => self.status = i32::from(!truth),
                    Err(error) => {
                        diagnostic(&error);
                        self.status = 2;
                    }
                }
                self.check_errexit();
            }
            Node::Redirected(inner, redirs) => match self.redirect(redirs) {
                Ok(saved) => {
                    self.run(inner);
                    restore(saved);
                }
                Err(error) => {
                    diagnostic(&error);
                    self.status = 1;
                    self.check_errexit();
                }
            },
        }
    }

    /// After a loop body: true when this loop must end.
    fn leave_loop(&mut self) -> bool {
        match self.flow {
            None => false,
            Some(Flow::Break(levels)) => {
                self.flow = (levels > 1).then(|| Flow::Break(levels - 1));
                true
            }
            Some(Flow::Continue(levels)) => {
                self.flow = (levels > 1).then(|| Flow::Continue(levels - 1));
                levels > 1
            }
            Some(_) => true,
        }
    }

    fn call(&mut self, body: &Node, args: &[String]) {
        if self.depth >= MAX_DEPTH {
            return self.fail("maximum function nesting exceeded");
        }
        self.depth += 1;
        let positional = core::mem::replace(&mut self.positional, args.to_vec());
        let loops = core::mem::take(&mut self.loops);
        self.locals.push(Vec::new());
        self.run(body);
        self.pseudo_trap(super::builtins::RETURN);
        if self.flow == Some(Flow::Return) {
            self.flow = None;
        }
        for (name, old) in self.locals.pop().unwrap_or_default().into_iter().rev() {
            self.put_back(name, old);
        }
        self.positional = positional;
        self.loops = loops;
        self.depth -= 1;
    }

    fn put_back(&mut self, name: String, old: Option<super::Variable>) {
        match old {
            Some(old) => self.variables.insert(name, old),
            None => self.variables.remove(&name),
        };
    }

    /// Source text that runs inside the shell (`eval`, `.`), with a depth limit.
    pub fn nested(&mut self, text: &str) {
        if self.depth >= MAX_DEPTH {
            return self.fail("maximum nesting exceeded");
        }
        self.depth += 1;
        self.status = 0;
        self.source(text);
        self.depth -= 1;
    }

    fn simple(
        &mut self,
        assigns: &[String],
        words: &[String],
        redirs: &[Redir],
        exec_here: bool,
        background: bool,
    ) {
        self.substituted = None;
        // `local a=$x` and friends do not split the value.
        let declaration = matches!(
            words.first().map(String::as_str),
            Some("export" | "local" | "declare" | "typeset" | "readonly")
        );
        let mut args = Vec::new();
        let mut declarations = Vec::new();
        for word in words {
            if declaration && !args.is_empty() && assignment(word).is_some() {
                declarations.push(word.clone());
            } else {
                match self.fields(core::slice::from_ref(word)) {
                    Ok(fields) => args.extend(fields),
                    Err(error) => return self.fail(&error),
                }
            }
        }
        if args.is_empty() {
            for assign in assigns {
                if self.options.xtrace {
                    write(2, &format!("+ {}\n", super::editor::escape(assign)));
                }
                if let Err(error) = self.assign(assign) {
                    return self.fail(&error);
                }
            }
            match self.redirect(redirs) {
                Ok(saved) => restore(saved),
                Err(error) => {
                    diagnostic(&error);
                    self.status = 1;
                    return;
                }
            }
            self.status = self.substituted.unwrap_or(0);
            return;
        }
        if self.options.xtrace {
            write(
                2,
                &format!("+ {}\n", super::editor::escape(&args.join(" "))),
            );
        }
        // Assignments before a command last only for that command.
        let mut temporary = Vec::new();
        for assign in assigns {
            let Some((name, ..)) = assignment(assign) else {
                continue;
            };
            temporary.push((name.to_string(), self.variables.get(name).cloned()));
            if let Err(error) = self.assign(assign) {
                return self.fail(&error);
            }
            self.export(name);
        }
        let function = self.functions.get(&args[0]).cloned();
        if function.is_some() || super::builtins::is_builtin(&args[0]) {
            if background {
                let command = args.join(" ");
                self.spawn(1, true, &command, &mut |shell, _| {
                    shell.run_internal(&function, &args, &declarations)
                });
            } else {
                match self.redirect(redirs) {
                    Ok(saved) => {
                        // `exec >file` keeps its redirections.
                        let persist = args.len() == 1 && args[0] == "exec";
                        self.run_internal(&function, &args, &declarations);
                        if persist {
                            for (_, copy) in saved {
                                if let Some(copy) = copy {
                                    let _ = sys::close(copy);
                                }
                            }
                        } else {
                            restore(saved);
                        }
                    }
                    Err(error) => {
                        diagnostic(&error);
                        self.status = 1;
                    }
                }
            }
        } else {
            let mut external = |shell: &mut Shell, _: usize| match shell.redirect(redirs) {
                Ok(_) => shell.exec(&args),
                Err(error) => {
                    diagnostic(&error);
                    shell.status = 126;
                }
            };
            if exec_here {
                external(self, 0);
            } else {
                let command = args.join(" ");
                self.spawn(1, background, &command, &mut external);
            }
        }
        for (name, old) in temporary.into_iter().rev() {
            self.put_back(name, old);
        }
    }

    fn run_internal(
        &mut self,
        function: &Option<Rc<Node>>,
        args: &[String],
        declarations: &[String],
    ) {
        match function {
            Some(body) => {
                self.calls.push(args[0].clone());
                self.call(body, &args[1..]);
                self.calls.pop();
            }
            None => self.builtin(args, declarations),
        }
        self.pipe = alloc::vec![self.status];
    }

    /// Replaces the process with a program; returns only by exiting.
    pub fn exec(&mut self, args: &[String]) -> ! {
        for signal in [2, sys::SIGTERM, sys::SIGTSTP, sys::SIGTTIN, sys::SIGTTOU] {
            // A signal ignored with `trap ''` stays ignored.
            if self.traps.get(&signal).is_none_or(|a| !a.is_empty()) {
                let _ = sys::sigaction(signal, 0, 0);
            }
        }
        let environment = self.environment();
        let environment: Vec<&str> = environment.iter().map(String::as_str).collect();
        let arguments: Vec<&str> = args.iter().map(String::as_str).collect();
        let program = &args[0];
        let Some(path) = self.search(program) else {
            diagnostic(&format!("{program}: command not found"));
            sys::exit_group(127);
        };
        let error = sys::execve_all(&path, &arguments, &environment);
        diagnostic(&format!("{program}: {}", sys::strerror(error)));
        sys::exit_group(if error == sys::ENOENT { 127 } else { 126 });
    }

    /// The path `execve` would use for a command name.
    pub fn search(&self, program: &str) -> Option<String> {
        if program.contains('/') {
            return Some(program.to_string());
        }
        let path = self.get("PATH").unwrap_or_else(|| "/bin".to_string());
        path.split(':').find_map(|directory| {
            let candidate = if directory.is_empty() {
                format!("./{program}")
            } else {
                format!("{}/{program}", directory.trim_end_matches('/'))
            };
            sys::fstatat(sys::AT_FDCWD, &candidate, true)
                .is_ok_and(|s| s.mode & 0o170_000 != 0o040_000)
                .then_some(candidate)
        })
    }

    fn redirect(&mut self, redirs: &[Redir]) -> Result<Saved, String> {
        let mut saved = Saved::new();
        for redir in redirs {
            if let Err(error) = self.redirect_one(redir, &mut saved) {
                restore(saved);
                return Err(error);
            }
        }
        Ok(saved)
    }

    fn redirect_one(&mut self, redir: &Redir, saved: &mut Saved) -> Result<(), String> {
        let target = match &redir.body {
            Some((body, expand)) => {
                let body = body.borrow().clone();
                if *expand { self.heredoc(&body)? } else { body }
            }
            None => self.single(&redir.target)?,
        };
        let failed = |e: i64| format!("{target}: {}", sys::strerror(e));
        let save = |saved: &mut Saved, fd: usize| {
            saved.push((fd, sys::fcntl(fd, F_DUPFD_CLOEXEC, 10).ok()));
        };
        let write_flags = sys::O_WRONLY | sys::O_CREAT;
        let open = |flags: usize| sys::openat(sys::AT_FDCWD, &target, flags, 0o666);
        let mut op = redir.op;
        if matches!(op, ">&" | "<&") {
            let number = target.parse::<usize>().ok();
            if number.is_some() || target == "-" {
                save(saved, redir.fd);
                match number {
                    Some(source) => {
                        sys::fcntl(source, F_GETFD, 0).map_err(failed)?;
                        if source != redir.fd {
                            sys::dup2(source, redir.fd).map_err(failed)?;
                        }
                    }
                    None => {
                        let _ = sys::close(redir.fd);
                    }
                }
                return Ok(());
            }
            op = "&>";
        }
        if op == ">"
            && self.options.noclobber
            && sys::fstatat(sys::AT_FDCWD, &target, true)
                .is_ok_and(|s| s.mode & 0o170_000 == 0o100_000)
        {
            return Err(format!("{target}: cannot overwrite existing file"));
        }
        save(saved, redir.fd);
        let opened = match op {
            "<" => open(sys::O_RDONLY),
            "<>" => open(sys::O_RDWR | sys::O_CREAT),
            ">" | ">|" | "&>" => open(write_flags | sys::O_TRUNC),
            ">>" | "&>>" => open(write_flags | sys::O_APPEND),
            "<<<" => text_descriptor(&format!("{target}\n")),
            _ => text_descriptor(&target),
        }
        .map_err(failed)?;
        move_to(opened, redir.fd).map_err(failed)?;
        if op.starts_with("&>") {
            save(saved, 2);
            sys::dup2(1, 2).map_err(failed)?;
        }
        Ok(())
    }

    /// State a forked copy of the shell must not inherit.
    pub fn enter_child(&mut self) {
        self.job_control = false;
        self.interactive = false;
        self.jobs.clear();
        TRAPPED.store(0, Ordering::SeqCst);
        self.traps.retain(|_, action| action.is_empty());
        for signal in [2, sys::SIGTSTP, sys::SIGTTIN, sys::SIGTTOU] {
            if !self.traps.contains_key(&signal) {
                let _ = sys::sigaction(signal, 0, 0);
            }
        }
        self.flow = None;
        self.status = 0;
    }

    pub fn substitute(&mut self, source: &str) -> Result<String, String> {
        if self.depth >= MAX_DEPTH {
            return Err("maximum nesting exceeded".to_string());
        }
        let failed = |e: i64| sys::strerror(e).to_string();
        // `$(<file)` needs no process.
        if let Some(word) = source.trim().strip_prefix('<').map(str::trim)
            && !word.is_empty()
            && !word.contains(['<', '(', ';', '|', '&', '\n', ' ', '>'])
        {
            let path = self.single(word)?;
            let text =
                super::read_script(&path).map_err(|e| format!("{path}: {}", sys::strerror(e)))?;
            self.substituted = Some(0);
            return Ok(text.trim_end_matches('\n').to_string());
        }
        let (read, write_end) = sys::pipe2(0).map_err(failed)?;
        let pid = match sys::fork().map_err(failed)? {
            0 => {
                let _ = sys::close(read);
                let _ = move_to(write_end, 1);
                self.enter_child();
                self.depth += 1;
                self.source(source);
                self.exit(self.status);
            }
            pid => pid,
        };
        let _ = sys::close(write_end);
        let mut data = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match sys::read(read, &mut chunk) {
                Ok(n) if n > 0 && data.len() < MAX_SUBSTITUTION => {
                    data.extend_from_slice(&chunk[..n])
                }
                Err(sys::EINTR) => {}
                _ => break,
            }
        }
        let _ = sys::close(read);
        let status = Shell::child_status(pid);
        self.status = status;
        self.substituted = Some(status);
        data.retain(|&b| b != 0);
        let mut text = String::from_utf8_lossy(&data).into_owned();
        text.truncate(text.trim_end_matches('\n').len());
        Ok(text)
    }

    // ----- jobs -----

    /// Forks `count` processes connected by pipes; process `i` runs `child(i)`
    /// and exits with its status. Sets `status`.
    fn spawn(
        &mut self,
        count: usize,
        background: bool,
        command: &str,
        child: &mut dyn FnMut(&mut Shell, usize),
    ) {
        match self.try_spawn(count, background, command, child) {
            Ok(status) => self.status = status,
            Err(error) => {
                diagnostic(sys::strerror(error));
                self.status = 1;
            }
        }
    }

    fn try_spawn(
        &mut self,
        count: usize,
        background: bool,
        command: &str,
        child: &mut dyn FnMut(&mut Shell, usize),
    ) -> Result<i32, i64> {
        if background && self.jobs.len() >= MAX_JOBS {
            return Err(sys::EAGAIN);
        }
        let close_all = |pipes: &[(usize, usize)]| {
            for &(read_fd, write_fd) in pipes {
                let _ = sys::close(read_fd);
                let _ = sys::close(write_fd);
            }
        };
        let mut pipes = Vec::new();
        // The last pair holds the children back until their group is set up.
        for _ in 0..count {
            match sys::pipe2(0) {
                Ok(pair) => pipes.push(pair),
                Err(error) => {
                    close_all(&pipes);
                    return Err(error);
                }
            }
        }
        let Some((barrier_read, barrier_write)) = pipes.pop() else {
            return Ok(0);
        };
        let mut children: Vec<isize> = Vec::new();
        let mut group = 0isize;
        let mut failed = None;
        for index in 0..count {
            match sys::fork() {
                Ok(0) => {
                    let _ = sys::close(barrier_write);
                    let mut token = [0u8; 1];
                    if !matches!(sys::read(barrier_read, &mut token), Ok(1)) {
                        sys::exit_group(125);
                    }
                    let _ = sys::close(barrier_read);
                    if index > 0 && sys::dup2(pipes[index - 1].0, 0).is_err() {
                        sys::exit_group(126);
                    }
                    if index + 1 < count && sys::dup2(pipes[index].1, 1).is_err() {
                        sys::exit_group(126);
                    }
                    close_all(&pipes);
                    self.enter_child();
                    child(self, index);
                    self.exit(self.status);
                }
                Ok(pid) if pid > 0 => {
                    children.push(pid);
                    if self.job_control {
                        if group == 0 {
                            group = pid;
                        }
                        failed = sys::setpgid(pid, group).err();
                    }
                }
                Ok(_) => failed = Some(sys::ECHILD),
                Err(error) => failed = Some(error),
            }
            if failed.is_some() {
                break;
            }
        }
        let _ = sys::close(barrier_read);
        close_all(&pipes);
        if failed.is_none() && !background && self.job_control {
            // Standard input may be a pipe (desktop terminal windows): without a
            // terminal there is no foreground group to hand over (ENOTTY = 25).
            match sys::tcsetpgrp(0, group as usize) {
                Ok(()) | Err(25) => {}
                Err(error) => failed = Some(error),
            }
        }
        if let Some(error) = failed {
            for &pid in &children {
                let _ = sys::kill(pid, sys::SIGTERM);
            }
            let _ = sys::close(barrier_write);
            for &pid in &children {
                let _ = sys::waitpid(pid, 0);
            }
            return Err(error);
        }
        let release = sys::write_all(barrier_write, &alloc::vec![1u8; count]);
        let _ = sys::close(barrier_write);
        release?;

        let mut job = Job {
            id: self.jobs.iter().map(|job| job.id).max().unwrap_or(0) + 1,
            pgid: group as usize,
            last: children.last().copied().unwrap_or(0),
            pids: children,
            command: command.to_string(),
            stopped: false,
            status: 0,
            failure: 0,
            terminal_modes: None,
            order: Vec::new(),
        };
        job.order = job.pids.iter().map(|pid| (*pid, 0)).collect();
        if background {
            self.last_background = job.last as usize;
            if self.job_control && self.interactive {
                write(1, &format!("[{}] {}\n", job.id, job.pgid));
            }
            self.jobs.push(job);
            return Ok(0);
        }
        let stopped = self.wait_job(&mut job);
        if self.job_control {
            if matches!(stopped, Ok(true)) {
                job.terminal_modes = sys::tcgetattr(0).ok();
            }
            // No terminal (pipe input): nothing to restore (ENOTTY = 25).
            let restored = sys::tcsetpgrp(0, self.pgid);
            if let Some(modes) = self.modes.as_ref() {
                sys::tcsetattr(0, modes)?;
            }
            match restored {
                Ok(()) | Err(25) => {}
                Err(error) => return Err(error),
            }
        }
        self.pipe = job.order.iter().map(|entry| entry.1).collect();
        let status = if self.options.pipefail && job.failure != 0 {
            job.failure
        } else {
            job.status
        };
        if stopped? {
            write(1, &format!("[{}] Stopped {}\n", job.id, job.command));
            self.jobs.push(job);
        } else if status == 130 && self.job_control {
            // Ctrl-C reached the foreground job only; it stops the shell's loops too.
            TRAPPED.fetch_or(1 << 2, Ordering::SeqCst);
        }
        Ok(status)
    }

    fn record(job: &mut Job, pid: isize, status: i32) {
        let status = exit_status(status);
        if pid == job.last {
            job.status = status;
        }
        if let Some(entry) = job.order.iter_mut().find(|entry| entry.0 == pid) {
            entry.1 = status;
        }
        if status != 0 {
            job.failure = status;
        }
    }

    /// Waits until every member exits or at least one member reports a stop.
    /// A continued event is consumed and waiting continues.
    fn wait_job(&mut self, job: &mut Job) -> Result<bool, i64> {
        while let Some(&pid) = job.pids.first() {
            match sys::waitpid(pid, sys::WUNTRACED | sys::WCONTINUED) {
                Ok((_, 0xffff)) => job.stopped = false,
                Ok((_, status)) if status & 0xff == 0x7f => {
                    job.stopped = true;
                    job.status = 128 + ((status >> 8) & 0x7f);
                    return Ok(true);
                }
                Ok((_, status)) => {
                    Self::record(job, pid, status);
                    job.pids.remove(0);
                }
                Err(sys::ECHILD) => {
                    job.pids.remove(0);
                }
                Err(sys::EINTR) => {
                    // A trapped signal interrupts `wait`.
                    if TRAPPED.load(Ordering::SeqCst) != 0 && !self.job_control {
                        return Ok(false);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    pub fn foreground(&mut self, index: usize) -> Result<(), i64> {
        let mut job = self.jobs.remove(index);
        let back = |shell: &Shell| {
            let _ = sys::tcsetpgrp(0, shell.pgid);
            if let Some(modes) = shell.modes.as_ref() {
                let _ = sys::tcsetattr(0, modes);
            }
        };
        let resume = (|| {
            sys::tcsetpgrp(0, job.pgid)?;
            if job.stopped
                && let Some(modes) = job.terminal_modes
            {
                sys::tcsetattr(0, &modes)?;
            }
            // Always resume after foregrounding. A fresh WUNTRACED event may not
            // yet have reached `reap`, so `job.stopped` can lag the kernel.
            sys::kill(-(job.pgid as isize), sys::SIGCONT)
        })();
        if let Err(error) = resume {
            back(self);
            self.jobs.push(job);
            return Err(error);
        }
        job.stopped = false;
        let stopped = self.wait_job(&mut job);
        if matches!(stopped, Ok(true)) {
            job.terminal_modes = sys::tcgetattr(0).ok();
        }
        back(self);
        self.status = job.status;
        match stopped {
            Ok(true) => {
                write(1, &format!("[{}] Stopped {}\n", job.id, job.command));
                self.jobs.push(job);
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(error) => {
                self.jobs.push(job);
                Err(error)
            }
        }
    }

    /// Waits for a background job and returns its status.
    pub fn wait_for(&mut self, index: usize) -> i32 {
        let mut job = self.jobs.remove(index);
        let stopped = self.wait_job(&mut job);
        let status = job.status;
        if matches!(stopped, Ok(true)) || !job.pids.is_empty() {
            self.jobs.push(job);
        }
        status
    }

    pub fn reap(&mut self) {
        let report = self.job_control;
        let done = &mut self.done;
        self.jobs.retain_mut(|job| {
            let mut child = 0;
            while child < job.pids.len() {
                let pid = job.pids[child];
                match sys::waitpid(pid, sys::WNOHANG | sys::WUNTRACED | sys::WCONTINUED) {
                    Ok((0, _)) | Err(sys::EINTR) => child += 1,
                    Ok((_, 0xffff)) => {
                        if job.stopped {
                            job.stopped = false;
                            write(1, &format!("[{}] Continued {}\n", job.id, job.command));
                        }
                        child += 1;
                    }
                    Ok((_, status)) if status & 0xff == 0x7f => {
                        if !job.stopped {
                            job.stopped = true;
                            write(1, &format!("[{}] Stopped {}\n", job.id, job.command));
                        }
                        child += 1;
                    }
                    Ok((_, status)) => {
                        Self::record(job, pid, status);
                        job.pids.remove(child);
                    }
                    Err(_) => {
                        job.pids.remove(child);
                    }
                }
            }
            if job.pids.is_empty() {
                if report {
                    write(1, &format!("[{}] Done {}\n", job.id, job.command));
                }
                // Kept so that a later `wait pid` still gets the status.
                if done.len() >= MAX_JOBS {
                    done.remove(0);
                }
                done.push((job.last, job.status));
            }
            !job.pids.is_empty()
        });
    }
}

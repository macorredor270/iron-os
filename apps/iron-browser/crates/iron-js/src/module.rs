//! ES modules inside the engine: the host says where source comes from and
//! `module.js` links and evaluates it.

use crate::JsError;
use crate::value::Value;
use crate::vm::{Engine, NativeFn};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

/// Resolves `specifier` as written in the module `referrer` and loads it,
/// giving back the module's unique key and its source.
pub type ModuleLoader = fn(&mut Engine, &str, &str) -> Result<(String, String), String>;

/// A script's `import()` resolves against this name.
#[derive(Clone)]
pub(crate) struct Modules {
    loader: ModuleLoader,
    base: String,
    run: Value,
}

fn text(engine: &Engine, args: &[Value], i: usize) -> String {
    args.get(i)
        .map_or_else(String::new, |v| v.to_js_string(engine.heap()))
}

/// `compile(source, key)`: the factory and what the linker must know about it.
fn compile(engine: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    let source = text(engine, args, 0);
    engine.set_next_origin(Some(Rc::from(text(engine, args, 1).as_str())));
    let (factory, links) = engine.compile_linked(&source)?;
    let name = |v: &Option<String>| v.as_deref().map_or(Value::Null, Value::str);
    let requests = links.requests.iter().map(|r| Value::str(r)).collect();
    let mut imports = Vec::new();
    for (request, imported) in links.imports.values() {
        if let Some(imported) = imported
            && imported != crate::parser::DEFER_NS
        {
            let pair = alloc::vec![Value::Number(*request as f64), Value::str(imported)];
            imports.push(crate::stdlib::make_array(engine, pair));
        }
    }
    let mut indirect = Vec::new();
    for (exported, request, imported) in &links.indirect {
        let entry = alloc::vec![
            Value::str(exported),
            Value::Number(*request as f64),
            name(imported),
        ];
        indirect.push(crate::stdlib::make_array(engine, entry));
    }
    let stars = links
        .stars
        .iter()
        .map(|&s| Value::Number(s as f64))
        .collect();
    let local = links.local.iter().map(|n| Value::str(n)).collect();
    let eager = links.eager.iter().map(|&e| Value::Bool(e)).collect();
    let parts = alloc::vec![
        factory,
        crate::stdlib::make_array(engine, requests),
        Value::Bool(links.is_async),
        crate::stdlib::make_array(engine, imports),
        crate::stdlib::make_array(engine, indirect),
        crate::stdlib::make_array(engine, stars),
        crate::stdlib::make_array(engine, local),
        crate::stdlib::make_array(engine, eager),
    ];
    Ok(crate::stdlib::make_array(engine, parts))
}

/// `load(specifier, referrer)`: `[key, source]`.
fn load(engine: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    let specifier = text(engine, args, 0);
    let referrer = text(engine, args, 1);
    let modules = engine.modules_host.clone();
    let Some(modules) = modules else {
        return Err(JsError::new("TypeError: no module loader", 0, 0));
    };
    let referrer = match referrer.as_str() {
        "" => &modules.base,
        other => other.strip_suffix("\0json").unwrap_or(other),
    };
    let (name, kind) = match specifier.strip_suffix("\0json") {
        Some(name) => (name, "\0json"),
        None => (specifier.as_str(), ""),
    };
    let (key, source) = (modules.loader)(engine, name, referrer)
        .map_err(|why| JsError::new(format!("TypeError: {why}"), 0, 0))?;
    let parts = alloc::vec![Value::str(&format!("{key}{kind}")), Value::str(&source)];
    Ok(crate::stdlib::make_array(engine, parts))
}

/// Takes `import()` over for scripts.
fn define(engine: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    let import = args.first().cloned().unwrap_or(Value::Undefined);
    engine.set_global_value("@@import", import);
    Ok(Value::Undefined)
}

impl Engine {
    /// Lets `import` load code. `base` is what a script's `import()` resolves
    /// against.
    pub fn set_module_loader(&mut self, loader: ModuleLoader, base: &str) -> Result<(), JsError> {
        let linker = self.eval(include_str!("module.js"))?;
        self.pin(linker.clone());
        let natives = [
            ("compile", compile as NativeFn),
            ("load", load),
            ("define", define),
        ]
        .map(|(name, f)| Value::Object(self.heap_mut().alloc_native(name, f)));
        let run = self.call_function(linker, Value::Undefined, natives.to_vec())?;
        self.pin(run.clone());
        self.modules_host = Some(Modules {
            loader,
            base: String::from(base),
            run,
        });
        Ok(())
    }

    /// Links and evaluates `source` as the module `key`, running the jobs it
    /// queues. `set_module_loader` comes first.
    pub fn eval_module(&mut self, key: &str, source: &str) -> Result<(), JsError> {
        let Some(modules) = self.modules_host.clone() else {
            return Err(JsError::new("TypeError: no module loader", 0, 0));
        };
        let args = alloc::vec![Value::str(key), Value::str(source)];
        let done = self.call_function(modules.run, Value::Undefined, args)?;
        self.pin(done.clone());
        self.run_microtasks()?;
        let Value::Object(promise) = done else {
            return Ok(());
        };
        match self.heap().get_property(promise, "$state") {
            Value::Number(2.0) => {
                let reason = self.heap().get_property(promise, "$value");
                Err(JsError {
                    thrown: Some(reason.clone()),
                    ..JsError::new(reason.to_js_string(self.heap()), 0, 0)
                })
            }
            _ => Ok(()),
        }
    }
}

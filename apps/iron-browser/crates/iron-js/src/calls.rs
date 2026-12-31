//! A function that a built-in calls for each element of a list: what can be
//! found out beforehand is, the first time.

use crate::JsError;
#[cfg(jit)]
use crate::jit::{Quick, Went};
use crate::value::Value;
use crate::vm::Engine;
#[cfg(jit)]
use crate::vm::Unwind;
use alloc::vec::Vec;

pub(crate) struct Calls<'a> {
    function: &'a Value,
    this: &'a Value,
    #[cfg(jit)]
    quick: Option<Quick>,
}

impl Engine {
    /// Runs `body`, which calls `function` with `this` any number of times.
    pub(crate) fn calling<R>(
        &mut self,
        function: &Value,
        this: &Value,
        body: impl FnOnce(&mut Engine, &mut Calls) -> R,
    ) -> R {
        #[cfg(jit)]
        let held = self.jit_held.len();
        let mut calls = Calls {
            function,
            this,
            #[cfg(jit)]
            quick: None,
        };
        let result = body(self, &mut calls);
        #[cfg(jit)]
        if calls.quick.is_some() {
            self.jit_runs.pop();
            self.jit_held.truncate(held);
        }
        result
    }
}

impl Calls<'_> {
    #[inline(always)]
    pub(crate) fn call<const N: usize>(
        &mut self,
        engine: &mut Engine,
        args: [Value; N],
    ) -> Result<Value, JsError> {
        #[cfg(jit)]
        {
            let mut result = Value::Undefined;
            match self.quickly(engine, &args, &mut result) {
                Went::Well => return Ok(result),
                Went::Wrong => return Err(self.thrown(engine)),
                Went::Nowhere => {}
            }
        }
        let args = engine.passing(args);
        self.slowly(engine, args)
    }

    /// The same with as many arguments as there are.
    pub(crate) fn call_with(
        &mut self,
        engine: &mut Engine,
        args: Vec<Value>,
    ) -> Result<Value, JsError> {
        #[cfg(jit)]
        {
            let mut result = Value::Undefined;
            match self.quickly(engine, &args, &mut result) {
                Went::Well => return Ok(result),
                Went::Wrong => return Err(self.thrown(engine)),
                Went::Nowhere => {}
            }
        }
        self.slowly(engine, args)
    }

    #[inline(never)]
    fn slowly(&mut self, engine: &mut Engine, args: Vec<Value>) -> Result<Value, JsError> {
        engine.call_function(self.function.clone(), self.this.clone(), args)
    }

    #[cfg(jit)]
    #[cold]
    #[inline(never)]
    fn thrown(&mut self, engine: &mut Engine) -> JsError {
        let nothing = || Unwind::Throw(Value::Undefined);
        let unwind = self.quick.as_mut().map_or_else(nothing, |q| q.thrown());
        engine.js_error(unwind)
    }

    #[cfg(jit)]
    #[inline]
    fn quickly(&mut self, engine: &mut Engine, args: &[Value], result: &mut Value) -> Went {
        if self.quick.is_none()
            && let Value::Object(id) = self.function
        {
            self.quick = Quick::new(engine, *id, self.this, false);
            // It is not moved from here on.
            if let Some(quick) = &self.quick {
                engine.jit_goes_on(quick.context());
            }
        }
        match &mut self.quick {
            Some(quick) => quick.call(engine, args, result),
            None => Went::Nowhere,
        }
    }
}

//! A realm's context (G90): a context of its agent's runtime with the
//! intrinsics QuickJS-ng's `JS_NewContext` gives, `DOMException` its own
//! whichever of the runtime's contexts it is.
//!
//! `JS_NewContext` adds `DOMException` only through its base64 intrinsic
//! (`JS_AddIntrinsicAToB`), which skips it once the class is registered
//! in the runtime: every context after a runtime's first had none, and
//! the bindings, which take it, could not start in it. rquickjs's
//! `Context::custom` with all its intrinsics adds `DOMException` to each
//! context, but not the base64 functions (`atob`, `btoa`), and its
//! intrinsics are sealed: so the one call that adds them is made here,
//! the js crate's fourth module that allows `unsafe`, reviewed.
//!
//! And a realm made as a run of another realm of its agent first reaches
//! its document (G90 phase 3 (b), `docs/design/same-origin-frames.md`):
//! that run holds the runtime's lock, which `Context::custom` takes, so
//! its context is made with QuickJS's own calls under the lock held, the
//! same intrinsics in the same order, and entered without taking it.
//! The module's second reviewed block.
//!
//! Two more calls that rquickjs 0.15 no longer makes, or makes otherwise
//! (RUSTSEC-2026-0709's update): one promise job run at a time
//! ([`run_job`]), and an `InternalError` of ours that a script can catch
//! ([`throw_internal`]).
//!
//! And the budget's stop made to hold ([`Calls`]): `new Promise` catches
//! even an uncatchable error of its executor.
//!
//! rquickjs keeps the prototypes of its classes, a Rust function's among
//! them, with each context, and frees them as the last [`Context`] of it
//! goes, though QuickJS's own context lives on while another realm holds
//! a function of it. So no Rust function may be made in a realm dropped:
//! what makes one once its realm is made makes it with [`function`],
//! which refuses such a realm.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;

use rquickjs::context::intrinsic::All;
use rquickjs::function::IntoJsFunc;
use rquickjs::{Context, Ctx, Exception, Function, Runtime, Value, qjs};

/// A new context of `runtime` with the intrinsics `JS_NewContext` gives,
/// `DOMException` its own.
pub(super) fn new_context(runtime: &Runtime) -> rquickjs::Result<Context> {
    let context = Context::custom::<All>(runtime)?;
    let added = context.with(|ctx| {
        // SAFETY: the context was made just now, by this runtime, on this
        // thread, and nothing has run in it; this is the call
        // `JS_NewContext` makes of each new context, after the intrinsics
        // `Context::custom` added (`DOMException` among them, so that this
        // call leaves it be). It returns nonzero only when it could not
        // allocate, which is an error here.
        unsafe { qjs::JS_AddIntrinsicAToB(ctx.as_raw().as_ptr()) }
    });
    if added != 0 {
        return Err(rquickjs::Error::Allocation);
    }
    Ok(context)
}

/// A new context of the runtime of `anchor`, a context of the agent,
/// made while a run of `held`, a context of that runtime, is under way
/// on this thread and holds the runtime's lock (G90 phase 3 (b)): the
/// intrinsics [`new_context`] gives, in rquickjs's `All` order and then
/// the base64 ones, each call's failure an allocation error. Made, the
/// runtime's heap limit becomes `limit`, its agent's with the new realm,
/// at once: the run goes on reaching more. `None` when `held` and
/// `anchor` are not of one runtime.
pub(super) fn new_context_locked(
    held: &Ctx<'_>,
    anchor: &Context,
    limit: usize,
) -> Option<rquickjs::Result<Context>> {
    let rt = anchor.get_runtime_ptr();
    // SAFETY: `held` exists only inside a `Context::with` of its runtime
    // on this thread, which holds that runtime's lock for as long as
    // `held` lives: the runtime is not in use by any other caller, and
    // this one does not reenter rquickjs while the calls below run. That
    // runtime is `anchor`'s (checked first), whose `Runtime` owns the new
    // context. The new context is fresh, nothing has run in it; the calls
    // are those `Context::custom` with `All` and `JS_NewContext` make,
    // each checked. `Context::from_raw` takes the one reference
    // `JS_NewContextRaw` gave: the `Context` frees it as it drops, which
    // rquickjs does at once when the lock is held on this thread (its
    // `drop_context`), so a failure below frees what was made. The limit
    // is a field each allocation reads (`malloc_state.malloc_limit`),
    // which `Runtime::set_memory_limit` sets as this does, under the lock.
    unsafe {
        if qjs::JS_GetRuntime(held.as_raw().as_ptr()) != rt {
            return None;
        }
        let raw = NonNull::new(qjs::JS_NewContextRaw(rt))?;
        let context = Context::from_raw(raw, anchor.runtime().clone());
        let ctx = raw.as_ptr();
        // `Context::custom`'s base objects and `All`, in their order, then
        // the base64 functions; each nonzero is an allocation failed.
        let mut failed = qjs::JS_AddIntrinsicBaseObjects(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicDate(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicEval(ctx) != 0;
        qjs::JS_AddIntrinsicRegExpCompiler(ctx);
        failed |= qjs::JS_AddIntrinsicRegExp(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicJSON(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicProxy(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicMapSet(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicTypedArrays(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicPromise(ctx) != 0;
        failed |= qjs::JS_AddPerformance(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicWeakRef(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicDOMException(ctx) != 0;
        failed |= qjs::JS_AddIntrinsicAToB(ctx) != 0;
        if failed {
            return Some(Err(rquickjs::Error::Allocation));
        }
        qjs::JS_SetMemoryLimit(rt, u64::try_from(limit).unwrap_or(u64::MAX));
        Some(Ok(context))
    }
}

/// The bytes `context`'s runtime held after the last collection it began
/// by itself: it begins the next at half as much again (`js_trigger_gc`).
/// Cheap, where `Runtime::memory_usage` goes over the whole heap.
pub(super) fn held_when_collected(context: &Context) -> usize {
    let next = context.with(|ctx| {
        // SAFETY: `ctx` is a live context, whose runtime outlives it, and
        // `with` holds that runtime's lock; the calls each read a field.
        unsafe { qjs::JS_GetGCThreshold(qjs::JS_GetRuntime(ctx.as_raw().as_ptr())) }
    });
    usize::try_from(next).unwrap_or(usize::MAX) / 3 * 2
}

/// Calls `f` in `context` while a run of `held`, a context of the same
/// runtime, is under way on this thread and holds the runtime's lock
/// (G90 phase 3 (b)), where `Context::with`, which takes the lock, would
/// panic: a realm made as it is reached installs its bindings so. `None`
/// when the two are not of one runtime.
pub(super) fn with_locked<R>(
    held: &Ctx<'_>,
    context: &Context,
    f: impl for<'js> FnOnce(Ctx<'js>) -> R,
) -> Option<R> {
    let raw = context.as_raw();
    // SAFETY: `held` exists only inside a `Context::with` of its runtime
    // on this thread, which holds that runtime's lock while `held` lives;
    // `context` is of that runtime (checked first), so the lock rquickjs
    // asks of `Ctx::from_raw` is held. The `Ctx` lives in `f` alone, whose
    // lifetime `'js` is its own and cannot leave it (`R` does not name
    // it), so it does not outlive the lock; it takes a reference to the
    // context, which it gives back as it drops.
    unsafe {
        if qjs::JS_GetRuntime(raw.as_ptr()) != qjs::JS_GetRuntime(held.as_raw().as_ptr()) {
            return None;
        }
        Some(f(Ctx::from_raw(raw)))
    }
}

/// Runs the next promise job queued in the runtime of `context`, if there
/// is one, and gives what `failed` makes of what it threw, in the context
/// it ran in, or `None` if it threw nothing. One job, not the queue as
/// rquickjs's `Ctx::drain_jobs` runs it: the caller looks at the run's
/// budget and lets go of what the job's natives left between two.
pub(super) fn run_job<R>(
    context: &Context,
    failed: impl for<'js> FnOnce(&Ctx<'js>, Value<'js>) -> R,
) -> Option<R> {
    context.with(|ctx| {
        let mut ran = std::ptr::null_mut();
        // SAFETY: `ctx` exists only inside this `Context::with`, which
        // holds the runtime's lock and has set its stack's top, as the
        // call asks; the runtime is the live context's own. A negative
        // answer is a job that threw, its exception left pending, and
        // `ran` the context it ran in, borrowed: checked for null, and
        // `Ctx::from_raw` takes a reference to it at once, under the same
        // lock, given back as it drops within this closure.
        let ran = unsafe {
            let rt = qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
            if qjs::JS_ExecutePendingJob(rt, &mut ran) >= 0 {
                return None;
            }
            Ctx::from_raw(NonNull::new(ran)?)
        };
        let thrown = ran.catch();
        Some(failed(&ran, thrown))
    })
}

/// `native` as a function of the realm of `ctx`, made after the realm
/// was, as a script runs. In a realm dropped, whose class prototypes
/// rquickjs has freed (the module's documentation), it is not made: the
/// realm's document is gone, as `super::gone_error` says.
pub(super) fn function<'js, P>(
    ctx: &Ctx<'js>,
    native: impl IntoJsFunc<'js, P> + 'js,
) -> rquickjs::Result<Function<'js>> {
    if super::realm_gone(ctx) {
        return Err(super::gone_error(ctx));
    }
    Function::new(ctx.clone(), native)
}

/// Throws the budget's stop from a native called past it, as QuickJS's
/// own interrupt throws it: no script catches it.
pub(super) fn throw_stopped(ctx: &Ctx<'_>) -> rquickjs::Error {
    Exception::throw_internal(ctx, "interrupted")
}

/// Throws an `InternalError` a script can catch, as every other error of
/// ours: QuickJS-ng makes each one uncatchable since 0.18, its own
/// (`interrupted`, `out of memory`) and an embedder's alike. Never the
/// budget's stop, which is [`throw_stopped`].
///
/// One exception to that rule: where the heap has no room left for the
/// error itself, QuickJS throws `null`, which a script catches. Of `out
/// of memory` that is let be: the script goes on, and the heap's limit
/// holds as before, each allocation past it failing again. The budget's
/// stop must not be caught, and has room made for it ([`Calls`]).
pub(super) fn throw_internal(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    let error = Exception::throw_internal(ctx, message);
    // SAFETY: `ctx` is live and its runtime's lock held while it is. The
    // call reads the runtime's pending exception, the one just thrown, and
    // clears one flag of it if it is an error object, else does nothing.
    unsafe { qjs::JS_ResetUncatchableError(ctx.as_raw().as_ptr()) };
    error
}

/// Whether an agent's scripts may call functions: not from the second
/// stop of a run until it ends. QuickJS's `Promise` constructor turns
/// any error of its executor into a rejection, the budget's stop too,
/// and each stop starts the count to the next interrupt check again:
/// `for (;;) new Promise(() => { for (;;) {} })` was never stopped
/// (found 2026-12-24). With every call refused, as a stack too deep is,
/// such a loop comes to its own check. The first stop, which nearly
/// every run ends with, refuses none, and its error has its stack.
///
/// And a stopped run has [`ROOM`] past its heap's limit for the stop's
/// own error: a heap filled to its last bytes has none, and QuickJS then
/// throws `null`, which any `catch` catches ([`throw_internal`]). Once a
/// run, however many stops it swallows: one that fills the room too may
/// catch a `null` yet, and is the renderer's own watch's to end.
#[derive(Default)]
pub(super) struct Calls {
    /// The runtime of the run under way, null before the first.
    runtime: Cell<*mut qjs::JSRuntime>,
    /// The bytes of stack its scripts have.
    stack: Cell<usize>,
    /// The highest a run began on its thread's stack, or the runtime was
    /// made: an address of a local there.
    top: Cell<usize>,
    /// Whether a run is under way, of any realm of the agent.
    open: Cell<bool>,
    /// Whether the run under way was stopped once.
    stopped: Cell<bool>,
    /// Whether calls are refused now, which the agent's natives know too
    /// (`Budget::refused`): an exception pending may then be a refusal
    /// QuickJS let go of.
    refused: Rc<Cell<bool>>,
    /// The agent's heap limit, which its realms made and gone change.
    heap: Rc<Cell<usize>>,
}

/// The heap a stopped run has past its limit until it ends: room for an
/// error, its message and the text of its stack.
const ROOM: usize = 256 << 10;

/// How far under the highest a run may begin and still have the stack's
/// top moved to it: more than the frames a runtime's making takes, and
/// nothing beside what a realm leaves the native code under its scripts
/// (`NATIVE_STACK`).
const NEAR: usize = 64 << 10;

impl Calls {
    /// The calls of an agent whose heap limit `heap` holds, and `refused`
    /// whether they are refused.
    pub(super) fn new(heap: Rc<Cell<usize>>, refused: Rc<Cell<bool>>) -> Calls {
        let here = 0_u8;
        Calls {
            heap,
            refused,
            top: Cell::new(std::ptr::addr_of!(here) as usize),
            ..Calls::default()
        }
    }

    /// The interrupt handler of the runtime `calls` is for: stops what
    /// `spent` says to stop, and refuses the calls after.
    pub(super) fn handler(
        calls: Rc<Calls>,
        mut spent: impl FnMut() -> bool + 'static,
    ) -> Box<dyn FnMut() -> bool> {
        Box::new(move || {
            let stop = spent();
            if stop {
                calls.make_room();
            }
            if stop && calls.stopped.replace(true) && !calls.refused.replace(true) {
                // One byte leaves no call room; what runs already is not
                // checked again.
                calls.give(1);
            }
            stop
        })
    }

    /// Sets the heap's limit [`ROOM`] above the agent's, for the error of
    /// a stop about to be thrown: the same at each stop of a run. The
    /// realm sets it back as the run ends.
    fn make_room(&self) {
        let limit = self.heap.get().saturating_add(ROOM);
        let runtime = self.runtime.get();
        if !runtime.is_null() {
            // SAFETY: as in [`Calls::give`], from the interrupt handler
            // alone. The call writes one field, which the next allocation
            // reads.
            unsafe { qjs::JS_SetMemoryLimit(runtime, limit as _) };
        }
    }

    /// Gives the runtime's scripts `stack` bytes of stack.
    fn give(&self, stack: usize) {
        let runtime = self.runtime.get();
        if !runtime.is_null() {
            // SAFETY: `runtime` is the agent's one runtime, taken from a
            // context of it as its run began ([`Calls::begin`]). This is
            // called while that run goes on, by the runtime's own
            // interrupt handler or by the realm that made the run, which
            // holds the agent, on the runtime's thread: it is alive and
            // no one else uses it. The call writes two fields of it, the
            // stack's size and limit, which the next call's check reads.
            unsafe { qjs::JS_SetMaxStackSize(runtime, stack as _) };
        }
    }

    /// A run of `context`'s runtime begins, of `stack` bytes.
    ///
    /// QuickJS measures its stack from the top it was last told, which
    /// without rquickjs's `parallel` is where its runtime was made. A run
    /// from higher up made its first calls above that top, and one byte
    /// under it refused none of them ([`Calls::handler`]): the loops above
    /// ran on till the heap was full (CI's Linux, 2026-12-24). So the top
    /// is where the run begins, if that is no more than [`NEAR`] under
    /// the highest yet: a run further down is under the top as it is, and
    /// scripts reach no deeper for it. Inlined, as what calls it is, so
    /// that the top is the frame's that then runs the script, and each
    /// call the script makes is under it.
    ///
    /// No run begins within another of its agent: the engine begins them
    /// all, and what a run calls of it holds no realm. One that did would
    /// pull the top down under the run it is in, which then had calls
    /// above it again: a debug build says so, and the top is left alone.
    #[inline(always)]
    pub(super) fn begin(&self, context: &Context, stack: usize) {
        let runtime = context.get_runtime_ptr();
        self.runtime.set(runtime);
        self.stack.set(stack);
        self.stopped.set(false);
        let within = self.open.replace(true);
        debug_assert!(!within, "a run began within another of its agent");
        let here = 0_u8;
        let here = std::ptr::addr_of!(here) as usize;
        if !within && here.saturating_add(NEAR) > self.top.get() {
            self.top.set(self.top.get().max(here));
            // SAFETY: `runtime` is the live runtime of `context`, borrowed
            // for the call, on its one thread, with none of its scripts
            // running: a run begins. The call writes two fields of it, the
            // stack's top, the address of the call's own frame, and the
            // limit from it, which the next call's check reads.
            unsafe { qjs::JS_UpdateStackTop(runtime) };
        }
    }

    /// The run under way has ended.
    pub(super) fn end(&self) {
        self.open.set(false);
    }

    /// The run is back in the engine's hands, at its end or for what it
    /// threw to be read, which takes calls: an error's stack is a
    /// getter's. Should reading it run the page's code, a stopped run's
    /// is refused again at the next check. An exception pending is a
    /// refusal's no one took: the run's own was taken before this.
    pub(super) fn allow(&self, ctx: &Ctx<'_>) {
        if self.refused.replace(false) {
            self.give(self.stack.get());
            drop(ctx.catch());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thrown error's message, and whether its realm is `ctx`'s.
    fn failed<'js>(ctx: &Ctx<'js>, thrown: Value<'js>) -> (String, bool) {
        let error = thrown.into_object().expect("an error");
        let here: rquickjs::Object<'js> = ctx.globals().get("Error").expect("its Error");
        let message = error.get("message").expect("its message");
        (message, error.is_instance_of(&here))
    }

    /// 250 stops, each caught by the promise it was made in, leave the
    /// heap's limit where the first put it. A thousand deep, CI's Windows
    /// ran out of these 8 MB of stack at 825.
    #[test]
    fn the_stops_of_a_run_make_room_in_the_heap_once() {
        const HEAP: usize = 64 << 20;
        let runtime = Runtime::new().expect("a runtime");
        runtime.set_memory_limit(HEAP);
        runtime.set_max_stack_size(8 << 20);
        let context = new_context(&runtime).expect("a context");
        let calls = Rc::new(Calls::new(Rc::new(Cell::new(HEAP)), Rc::default()));
        let limit = || runtime.memory_usage().malloc_limit;
        assert_eq!(limit(), HEAP as i64);
        let checks = Rc::new(Cell::new(0));
        let seen = checks.clone();
        let spent = move || {
            seen.set(seen.get() + 1);
            // Not before every promise is made.
            seen.get() > 20
        };
        runtime.set_interrupt_handler(Some(Calls::handler(calls.clone(), spent)));
        calls.begin(&context, 8 << 20);
        context.with(|ctx| {
            let run = ctx.eval::<(), _>(
                "function f(n) { new Promise(() => { if (n) f(n - 1); for (;;) {} }) } f(250)",
            );
            assert!(run.is_ok(), "each stop is its promise's");
            calls.allow(&ctx);
        });
        let stops = checks.get() - 20;
        assert!(stops >= 250, "{stops} stops");
        assert_eq!(limit(), (HEAP + ROOM) as i64, "after {stops} stops");
    }

    /// A run that began within another of its agent would be a fault of
    /// the engine's, said at once.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a run began within another of its agent")]
    fn a_run_within_a_run_panics_in_a_debug_build() {
        let runtime = Runtime::new().expect("a runtime");
        let context = new_context(&runtime).expect("a context");
        let calls = Calls::new(Rc::default(), Rc::default());
        calls.begin(&context, 8 << 20);
        calls.end();
        calls.begin(&context, 8 << 20);
        calls.begin(&context, 8 << 20);
    }

    /// One job a call, in the order queued, what one throws given in the
    /// realm it ran in, and nothing left pending.
    #[test]
    fn one_job_runs_a_call_and_what_it_throws_is_given() {
        let runtime = Runtime::new().expect("a runtime");
        let context = new_context(&runtime).expect("a context");
        let other = new_context(&runtime).expect("another");
        let ran = |context: &Context| -> i32 {
            context.with(|ctx| ctx.eval("globalThis.ran ?? 0").expect("it runs"))
        };
        assert_eq!(run_job(&context, failed), None);
        other.with(|ctx| {
            ctx.eval::<(), _>(
                "queueMicrotask(() => { globalThis.ran = 1; }); \
                 queueMicrotask(() => { throw new Error('second'); }); \
                 queueMicrotask(() => { globalThis.ran = 3; });",
            )
            .expect("it runs");
        });
        assert_eq!(run_job(&context, failed), None);
        assert_eq!(ran(&other), 1);
        assert_eq!(
            run_job(&context, failed),
            Some(("second".to_owned(), true)),
            "in the realm it ran in"
        );
        assert_eq!(ran(&other), 1);
        assert!(!context.with(|ctx| ctx.has_exception()));
        assert_eq!(run_job(&context, failed), None);
        assert_eq!(ran(&other), 3);
        assert!(!runtime.is_job_pending());
    }

    /// A job ended by an error no script catches leaves none pending, and
    /// the jobs after it run.
    #[test]
    fn a_job_ended_by_an_uncatchable_error_holds_up_no_other() {
        let runtime = Runtime::new().expect("a runtime");
        let context = new_context(&runtime).expect("a context");
        context.with(|ctx| {
            let stop = Function::new(ctx.clone(), |ctx: Ctx<'_>| -> rquickjs::Result<()> {
                Err(throw_stopped(&ctx))
            });
            ctx.globals().set("stop", stop).expect("set");
            ctx.eval::<(), _>(
                "globalThis.log = ''; \
                 const caught = () => { log += 'caught '; }; \
                 queueMicrotask(() => { try { stop(); } catch { caught(); } \
                                        finally { log += 'finally '; } }); \
                 Promise.resolve().then(() => stop()).catch(caught); \
                 queueMicrotask(() => { log += 'after'; });",
            )
            .expect("it runs");
        });
        let mut thrown = Vec::new();
        while runtime.is_job_pending() {
            thrown.extend(run_job(&context, failed));
            assert!(!context.with(|ctx| ctx.has_exception()), "taken off");
        }
        assert_eq!(thrown, vec![("interrupted".to_owned(), true); 2]);
        let log: String = context.with(|ctx| ctx.eval("log").expect("it runs"));
        assert_eq!(log, "after");
    }

    /// A function is made in a realm that lives and refused in one
    /// dropped, by the set `realm_gone` reads.
    #[test]
    fn no_function_is_made_in_a_realm_dropped() {
        let runtime = Runtime::new().expect("a runtime");
        let context = new_context(&runtime).expect("a context");
        context.with(|ctx| {
            // Of no realm of an agent's: as one dropped.
            assert!(crate::quickjs::realm_gone(&ctx));
            assert!(function(&ctx, || 7).is_err());
            let error = ctx.catch().into_object().expect("an error");
            let name: String = error.get("name").expect("its name");
            assert_eq!(name, "InvalidStateError");
        });
    }

    /// An `InternalError` of ours is caught by a script, its `finally`
    /// run; rquickjs's own is not.
    #[test]
    fn an_internal_error_of_ours_is_caught() {
        let runtime = Runtime::new().expect("a runtime");
        let context = new_context(&runtime).expect("a context");
        context.with(|ctx| {
            let ours =
                rquickjs::Function::new(ctx.clone(), |ctx: Ctx<'_>| -> rquickjs::Result<()> {
                    Err(throw_internal(&ctx, "the realm is gone"))
                });
            let theirs =
                rquickjs::Function::new(ctx.clone(), |ctx: Ctx<'_>| -> rquickjs::Result<()> {
                    Err(Exception::throw_internal(&ctx, "not caught"))
                });
            ctx.globals().set("ours", ours).expect("set");
            ctx.globals().set("theirs", theirs).expect("set");
            let caught: String = ctx
                .eval("let l = ''; try { ours(); } catch (e) { l += e; } finally { l += '!'; } l")
                .expect("caught");
            assert_eq!(caught, "InternalError: the realm is gone!");
            assert!(!ctx.has_exception());
            assert!(ctx.eval::<(), _>("try { theirs(); } catch {}").is_err());
            let _ = ctx.catch();
        });
    }

    /// The names a context's global holds, enumerable or not, and those
    /// of each of their values and of each value's prototype: one per
    /// line, sorted.
    const NAMES: &str = "(() => { const out = []; \
        const name = (k) => typeof k === 'symbol' ? '@' + k.description : k; \
        for (const k of Reflect.ownKeys(globalThis)) { \
          out.push(name(k)); \
          let v; try { v = globalThis[k]; } catch (e) { continue; } \
          if (v === null || (typeof v !== 'object' && typeof v !== 'function')) continue; \
          for (const j of Reflect.ownKeys(v)) out.push(name(k) + '.' + name(j)); \
          let p; try { p = v.prototype; } catch (e) { continue; } \
          if (p !== null && typeof p === 'object') \
            for (const j of Reflect.ownKeys(p)) out.push(name(k) + '.prototype.' + name(j)); \
        } \
        return out.sort().join('\\n'); })()";

    fn names(context: &Context) -> String {
        context.with(|ctx| ctx.eval::<String, _>(NAMES).expect("it runs"))
    }

    /// A runtime's second and third contexts made here hold what a first
    /// context `JS_NewContext` made holds, name for name: the base64
    /// functions and `DOMException` both.
    #[test]
    fn a_context_holds_what_js_new_context_gives_whichever_it_is() {
        let old_runtime = Runtime::new().expect("a runtime");
        let old = Context::full(&old_runtime).expect("a context");
        let expected = names(&old);
        assert!(expected.lines().any(|line| line == "atob"));
        assert!(expected.lines().any(|line| line == "DOMException"));
        let runtime = Runtime::new().expect("a runtime");
        let first = new_context(&runtime).expect("a context");
        let second = new_context(&runtime).expect("another");
        let third = new_context(&runtime).expect("a third");
        for (n, context) in [first, second, third].iter().enumerate() {
            let got = names(context);
            if got != expected {
                let missing: Vec<&str> = expected
                    .lines()
                    .filter(|l| !got.lines().any(|g| g == *l))
                    .collect();
                let extra: Vec<&str> = got
                    .lines()
                    .filter(|l| !expected.lines().any(|e| e == *l))
                    .collect();
                panic!("context {n}: missing {missing:?}, extra {extra:?}");
            }
            let thrown: String = context.with(|ctx| {
                ctx.eval(
                    "try { atob('*'); 'no' } catch (e) { String(e instanceof DOMException) + ' ' + e.name }",
                )
                .expect("it runs")
            });
            assert_eq!(thrown, "true InvalidCharacterError", "context {n}");
        }
    }

    /// A realm's context made under a run's held lock (G90 phase 3 (b))
    /// holds what one made eagerly does: its global's names in their
    /// order, those of `Object.prototype`, `Function.prototype` and
    /// `Array.prototype`, and the type of each; should rquickjs's `All`
    /// change, the order copied by hand fails here.
    #[test]
    fn a_context_made_under_a_held_lock_holds_what_an_eager_one_does() {
        const SHAPE: &str = "(() => { const out = []; \
            const name = (k) => typeof k === 'symbol' ? '@' + k.description : k; \
            const of = (o, at) => { for (const k of Reflect.ownKeys(o)) { \
              let t; try { t = typeof o[k]; } catch (e) { t = 'throws'; } \
              out.push(at + name(k) + ':' + t); } }; \
            of(globalThis, ''); of(Object.prototype, 'Object.prototype.'); \
            of(Function.prototype, 'Function.prototype.'); \
            of(Array.prototype, 'Array.prototype.'); \
            return out.join('\\n'); })()";
        let shape = |context: &Context| -> String {
            context.with(|ctx| ctx.eval::<String, _>(SHAPE).expect("it runs"))
        };
        let runtime = Runtime::new().expect("a runtime");
        let eager = new_context(&runtime).expect("a context");
        let second = new_context(&runtime).expect("another");
        let reached = eager
            .with(|held| new_context_locked(&held, &eager, 0))
            .expect("of one runtime")
            .expect("a context");
        let expected = shape(&second);
        assert!(expected.lines().any(|line| line == "atob:function"));
        assert!(expected.lines().any(|line| line == "DOMException:function"));
        assert_eq!(shape(&reached), expected);
        // Entered under the held lock, it runs as when entered itself.
        let answer = eager.with(|held| {
            with_locked(&held, &reached, |ctx| {
                ctx.eval::<String, _>("typeof atob + ' ' + [1, 2].map(x => x * 2)")
                    .expect("it runs")
            })
        });
        assert_eq!(answer.as_deref(), Some("function 2,4"));
        // Another runtime's context is refused.
        let other = Runtime::new().expect("another runtime");
        let elsewhere = new_context(&other).expect("a context");
        assert!(
            eager
                .with(|held| new_context_locked(&held, &elsewhere, 0))
                .is_none()
        );
        assert!(
            eager
                .with(|held| with_locked(&held, &elsewhere, |_| ()))
                .is_none()
        );
    }
}

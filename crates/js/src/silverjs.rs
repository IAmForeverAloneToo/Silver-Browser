//! SilverJS (SilverJS's design note, phase J5): the second backend,
//! behind the `silverjs` feature and `SILVER_JS_ENGINE=silverjs`;
//! QuickJS-ng stays the default.
//!
//! J5.1's skeleton: an agent of SilverJS's, its realms, a classic
//! script run in one with the host lent to its natives, and a stub
//! bootstrap of `console` and `document.title` over three natives
//! (`consoleMessage`, `title`, `setTitle`). The real bootstrap, every
//! other native, modules and tasks come with J5.2 to J5.6 (SilverJS's
//! docs/j5.md); until then a module is refused with a [`ScriptError`]
//! that says so, and a task runs nothing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use silverjs::agent::{Agent as Sj, AgentOptions, Local, Outcome, Scope};
use silverjs::{JsResult, RealmId, Thrown};

use crate::{
    Completion, ConsoleKind, ConsoleLevel, ConsoleRecord, Death, ErrorKind, Limits, Member,
    ModuleRequest, ModuleScript, Realm, RealmKind, Script, ScriptEngine, ScriptError,
    ScriptingHost, Task,
};

/// SilverJS, which the `silverjs` feature builds in.
#[derive(Debug, Clone, Copy, Default)]
pub struct SilverJs;

impl ScriptEngine for SilverJs {
    fn realm_of<H: ScriptingHost>(
        &self,
        kind: RealmKind,
        limits: Limits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Realm<H>>, ScriptError> {
        let agent = Agent::new(limits, stop);
        Ok(Box::new(SilverJsRealm::new(&kind, &agent)?))
    }
}

impl SilverJs {
    /// A new agent: one SilverJS agent its realms share, its heap under
    /// `limits`, one budget and one interrupt check, which `stop` stops.
    pub fn agent<H: ScriptingHost>(
        &self,
        limits: Limits,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<Agent<H>, ScriptError> {
        Ok(Agent::new(limits, stop))
    }

    /// A new realm of `kind` in `agent`, sharing its heap.
    pub fn realm_in<H: ScriptingHost>(
        &self,
        agent: &Agent<H>,
        kind: RealmKind,
        secure: bool,
    ) -> Result<Box<dyn Realm<H>>, ScriptError> {
        let _ = secure;
        Ok(Box::new(SilverJsRealm::new(&kind, agent)?))
    }
}

/// The interrupt checks a run may take: SilverJS asks its hook once every
/// so many steps, a run's [`Limits::steps`] between them all.
const STEPS_PER_CHECK: u32 = 10_000;

/// An agent (HTML section 8.1.2.1, G90): the SilverJS agent its realms
/// share. A run never reaches a document with no realm yet (G90 phase 3
/// (b)) on SilverJS until J5.4: no realm is made by a reach.
pub struct Agent<H: ScriptingHost> {
    core: Rc<Core<H>>,
}

impl<H: ScriptingHost> Clone for Agent<H> {
    fn clone(&self) -> Self {
        Agent {
            core: Rc::clone(&self.core),
        }
    }
}

struct Core<H: ScriptingHost> {
    agent: RefCell<Sj>,
    limits: Limits,
    /// The interrupt checks left to the run under way.
    checks: Rc<Cell<u32>>,
    /// Whether the run under way was stopped for its budget.
    out_of_budget: Rc<Cell<bool>>,
    realms: Cell<usize>,
    members: Rc<Cell<usize>>,
    unborn: RefCell<HashMap<u32, H>>,
    dead: Cell<Option<Death>>,
}

impl<H: ScriptingHost> Agent<H> {
    fn new(limits: Limits, stop: Option<Arc<AtomicBool>>) -> Agent<H> {
        let mut agent = Sj::new(AgentOptions {
            heap_limit: limits.heap,
            ..AgentOptions::default()
        });
        let checks = Rc::new(Cell::new(0));
        let out_of_budget = Rc::new(Cell::new(false));
        let (left, out) = (Rc::clone(&checks), Rc::clone(&out_of_budget));
        agent.set_interrupt(Some(Box::new(move || {
            if stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed)) {
                return true;
            }
            let n = left.get();
            if n == 0 {
                out.set(true);
                return true;
            }
            left.set(n - 1);
            false
        })));
        Agent {
            core: Rc::new(Core {
                agent: RefCell::new(agent),
                limits,
                checks,
                out_of_budget,
                realms: Cell::new(0),
                members: Rc::new(Cell::new(0)),
                unborn: RefCell::new(HashMap::new()),
                dead: Cell::new(None),
            }),
        }
    }

    /// A handle that does not keep the agent.
    pub fn downgrade(&self) -> WeakAgent<H> {
        WeakAgent(Rc::downgrade(&self.core))
    }

    /// Whether `other` is this very agent.
    pub fn same(&self, other: &Agent<H>) -> bool {
        Rc::ptr_eq(&self.core, &other.core)
    }

    /// Whether any realm is made in it.
    pub fn has_realms(&self) -> bool {
        self.core.realms.get() > 0
    }

    /// How many realms are made in it.
    pub fn realm_count(&self) -> usize {
        self.core.realms.get()
    }

    /// Lends the document of frame `frame`, which has no realm; no run
    /// reaches it on SilverJS yet, so it is taken back as lent.
    pub fn lend_unborn(&self, frame: u32, host: H) {
        self.core.unborn.borrow_mut().insert(frame, host);
    }

    /// The document lent for frame `frame`.
    pub fn take_unborn(&self, frame: u32) -> Option<H> {
        self.core.unborn.borrow_mut().remove(&frame)
    }

    /// No realm is made by a reach on SilverJS yet.
    pub fn take_made(&self, frame: u32) -> Option<Box<dyn Realm<H>>> {
        let _ = frame;
        None
    }

    /// No realm is made by a reach on SilverJS yet.
    pub fn has_made(&self, frame: u32) -> bool {
        let _ = frame;
        false
    }

    /// The documents still lent as unborn.
    pub fn drop_unclaimed(&self) -> (usize, Vec<(u32, H)>) {
        let unborn = std::mem::take(&mut *self.core.unborn.borrow_mut());
        (0, unborn.into_iter().collect())
    }

    /// The heap it may hold.
    pub fn heap_limit(&self) -> usize {
        self.core.limits.heap
    }

    /// Whether more than one document is of it, or more than one realm.
    pub fn shared(&self) -> bool {
        self.core.members.get() > 1 || self.core.realms.get() > 1
    }

    /// A document's place in the agent, for as long as it is kept.
    pub fn join(&self) -> Member {
        self.core
            .members
            .set(self.core.members.get().saturating_add(1));
        Member(Rc::clone(&self.core.members))
    }
}

/// An agent not kept ([`Agent::downgrade`]).
pub struct WeakAgent<H: ScriptingHost>(std::rc::Weak<Core<H>>);

impl<H: ScriptingHost> WeakAgent<H> {
    /// The agent, while a realm of it lives.
    pub fn upgrade(&self) -> Option<Agent<H>> {
        self.0.upgrade().map(|core| Agent { core })
    }
}

/// The skeleton's bootstrap (J5.1): `console` and `document.title` over
/// the three natives, `window` and `self` the global. The real one (the
/// QuickJS backend's `bootstrap*.js`) needs `DOMException` and every
/// native, J5.2's.
const BOOTSTRAP: &str = r#"(function (natives, global) {
  'use strict';
  function text(v) {
    try { return String(v); } catch (e) { return Object.prototype.toString.call(v); }
  }
  function method(level) {
    return function (...args) { natives.consoleMessage(level, args.map(text).join(' ')); };
  }
  global.console = {
    log: method('log'), info: method('info'), warn: method('warn'),
    error: method('error'), debug: method('debug'),
  };
  var document = {};
  Object.defineProperty(document, 'title', {
    get: function () { return natives.title(); },
    set: function (v) { natives.setTitle(String(v)); },
    enumerable: true, configurable: true,
  });
  global.document = document;
  global.window = global;
  global.self = global;
})"#;

/// A realm of SilverJS's: its global, its natives, the host lent to them
/// while a run of it is under way.
pub struct SilverJsRealm<H: ScriptingHost> {
    core: Rc<Core<H>>,
    realm: RealmId,
    host: Rc<RefCell<Option<H>>>,
}

impl<H: ScriptingHost> SilverJsRealm<H> {
    fn new(kind: &RealmKind, agent: &Agent<H>) -> Result<SilverJsRealm<H>, ScriptError> {
        let _ = kind;
        let core = Rc::clone(&agent.core);
        let host: Rc<RefCell<Option<H>>> = Rc::new(RefCell::new(None));
        let first = core.realms.get() == 0;
        let made = core.agent.borrow_mut().scope(|scope| {
            let realm = if first {
                scope.current_realm()
            } else {
                scope.new_realm()
            }
            .map_err(|e| thrown_error(scope, e, ""))?;
            scope
                .in_realm(realm, |scope| install(scope, &host))
                .map_err(|e| thrown_error(scope, e, ""))?;
            Ok(realm)
        });
        let realm = made?;
        core.realms.set(core.realms.get() + 1);
        Ok(SilverJsRealm { core, realm, host })
    }

    /// Runs `f` in the realm, `host` lent to the natives meanwhile.
    fn with_host<T>(
        &mut self,
        host: &mut H,
        f: impl FnOnce(&mut Scope<'_>, &str) -> T,
        url: &str,
    ) -> T {
        *self.host.borrow_mut() = Some(std::mem::take(host));
        self.core.out_of_budget.set(false);
        self.core
            .checks
            .set((self.core.limits.steps / STEPS_PER_CHECK).max(1));
        let realm = self.realm;
        let r = self
            .core
            .agent
            .borrow_mut()
            .scope(|scope| scope.in_realm(realm, |scope| f(scope, url)));
        *host = self.host.borrow_mut().take().unwrap_or_default();
        r
    }
}

impl<H: ScriptingHost> Drop for SilverJsRealm<H> {
    fn drop(&mut self) {
        self.core
            .realms
            .set(self.core.realms.get().saturating_sub(1));
    }
}

/// The natives and the bootstrap, installed in the realm `scope` is in.
fn install<'s, H: ScriptingHost>(
    scope: &mut Scope<'s>,
    host: &Rc<RefCell<Option<H>>>,
) -> JsResult<'s, ()> {
    let natives = scope.object(None).map_err(|_| Thrown::Terminated)?;
    let lent = Rc::clone(host);
    let console = scope.native_function("consoleMessage", 2, move |scope, _, args| {
        let level = args.first().map(|&a| scope.to_text(a)).transpose()?;
        let text = args.get(1).map(|&a| scope.to_text(a)).transpose()?;
        let level = match level.as_deref() {
            Some("info") => ConsoleLevel::Info,
            Some("warn") => ConsoleLevel::Warn,
            Some("error") => ConsoleLevel::Error,
            Some("debug") => ConsoleLevel::Debug,
            _ => ConsoleLevel::Log,
        };
        if let Some(h) = lent.borrow_mut().as_mut() {
            h.console_record(ConsoleRecord {
                level,
                kind: ConsoleKind::default(),
                text: text.unwrap_or_default(),
                previews: String::new(),
                stack: Vec::new(),
            });
        }
        Ok(scope.undefined())
    })?;
    let lent = Rc::clone(host);
    let title = scope.native_function("title", 0, move |scope, _, _| {
        let text = lent
            .borrow_mut()
            .as_mut()
            .map(|h| h.title())
            .unwrap_or_default();
        scope.string(&text).map_err(|_| Thrown::Terminated)
    })?;
    let lent = Rc::clone(host);
    let set_title = scope.native_function("setTitle", 1, move |scope, _, args| {
        let text = args.first().map(|&a| scope.to_text(a)).transpose()?;
        if let Some(h) = lent.borrow_mut().as_mut() {
            h.set_title(text.unwrap_or_default());
        }
        Ok(scope.undefined())
    })?;
    for (name, f) in [
        ("consoleMessage", console),
        ("title", title),
        ("setTitle", set_title),
    ] {
        let key = scope.key(name);
        scope.set_property(natives, key, f)?;
    }
    let bootstrap = match scope.run_script_named(BOOTSTRAP, "silver://bootstrap.js") {
        Ok(Outcome::Value(f)) => f,
        Ok(Outcome::Threw(e)) => return Err(Thrown::Value(e)),
        Ok(Outcome::Terminated) | Err(_) => return Err(Thrown::Terminated),
    };
    let global = scope.global_object().map_err(|_| Thrown::Terminated)?;
    let undefined = scope.undefined();
    scope.call(bootstrap, undefined, &[natives, global])?;
    Ok(())
}

impl<H: ScriptingHost> Realm<H> for SilverJsRealm<H> {
    fn run(&mut self, script: &Script<'_>, host: &mut H) -> Result<Completion, ScriptError> {
        if let Some(death) = self.dead() {
            return Err(dead(death));
        }
        // Its first line where the document has it, as QuickJS's backend
        // pads an inline script.
        let padded;
        let source = if script.line > 1 {
            padded = format!("{}{}", "\n".repeat(script.line as usize - 1), script.source);
            &padded[..]
        } else {
            script.source
        };
        let budget = Rc::clone(&self.core.out_of_budget);
        self.with_host(
            host,
            |scope, url| match scope.run_script_named(source, url) {
                Ok(Outcome::Value(v)) => {
                    let undefined = scope.undefined();
                    Ok(match scope.string_text(v) {
                        Some(s) => Completion::String(s),
                        None if scope.same(v, undefined) => Completion::Undefined,
                        None => Completion::Other,
                    })
                }
                Ok(Outcome::Threw(e)) => Err(thrown_error(scope, Thrown::Value(e), url)),
                Ok(Outcome::Terminated) => Err(stopped(budget.get(), url)),
                Err(e) => Err(ScriptError {
                    kind: ErrorKind::Exception,
                    message: format!("SyntaxError: {e}"),
                    url: url.to_owned(),
                    line: 0,
                    column: 0,
                    stack: Vec::new(),
                }),
            },
            script.url,
        )
    }

    fn module_requests(
        &mut self,
        url: &str,
        source: &str,
    ) -> Result<Vec<ModuleRequest>, ScriptError> {
        let _ = source;
        Err(not_yet("modules", url))
    }

    fn run_module(&mut self, script: &ModuleScript<'_>, host: &mut H) -> Result<(), ScriptError> {
        let _ = host;
        Err(not_yet("modules", script.url))
    }

    fn enter(&mut self, task: &Task, host: &mut H) -> Result<bool, ScriptError> {
        // Events, timers and the other tasks come with the bindings (J5.4):
        // until then a task dispatches nothing, so cancels nothing.
        let _ = (task, host);
        Ok(false)
    }

    fn checkpoint(&mut self, host: &mut H) -> Vec<ScriptError> {
        // SilverJS's runs drain their jobs as they end (J5.2 hands them
        // to this checkpoint).
        let _ = self.with_host(host, |scope, _| scope.run_jobs().is_ok(), "");
        Vec::new()
    }

    fn heap(&self) -> usize {
        self.core.agent.borrow().heap_stats().bytes
    }

    fn collect(&mut self) {
        self.core.agent.borrow_mut().collect();
    }

    fn dead(&self) -> Option<Death> {
        self.core.dead.get()
    }
}

/// A thrown value as the host reports it: `Name: message`, where it was
/// thrown and its stack.
fn thrown_error(scope: &mut Scope<'_>, thrown: Thrown<'_>, url: &str) -> ScriptError {
    let e: Local<'_> = match thrown {
        Thrown::Value(e) => e,
        Thrown::Terminated => return stopped(false, url),
    };
    let mut read = |name: &str| -> Option<String> {
        let key = scope.key(name);
        let v = scope.get_property(e, key).ok()?;
        let undefined = scope.undefined();
        if scope.same(v, undefined) {
            return None;
        }
        scope.to_text(v).ok()
    };
    let name = read("name");
    let message = read("message");
    let stack = read("stack").unwrap_or_default();
    let message = match (name, message) {
        (Some(n), Some(m)) if !m.is_empty() => format!("{n}: {m}"),
        (Some(n), _) => n,
        (None, _) => scope.to_text(e).unwrap_or_default(),
    };
    let frames = crate::quickjs::parse_stack(&stack);
    let (at, line, column) = frames
        .first()
        .map(|f| (f.url.clone(), f.line, f.column))
        .unwrap_or_else(|| (url.to_owned(), 0, 0));
    ScriptError {
        kind: ErrorKind::Exception,
        message,
        url: at,
        line,
        column,
        stack: frames,
    }
}

fn stopped(budget: bool, url: &str) -> ScriptError {
    ScriptError {
        kind: ErrorKind::Budget,
        message: if budget {
            "the script ran out of its step budget".into()
        } else {
            "the script was stopped".into()
        },
        url: url.to_owned(),
        line: 0,
        column: 0,
        stack: Vec::new(),
    }
}

fn dead(death: Death) -> ScriptError {
    let _ = death;
    ScriptError {
        kind: ErrorKind::Dead,
        message: "the realm can run nothing more".into(),
        url: String::new(),
        line: 0,
        column: 0,
        stack: Vec::new(),
    }
}

/// What the skeleton does not run yet, and says so.
fn not_yet(what: &str, url: &str) -> ScriptError {
    ScriptError {
        kind: ErrorKind::Exception,
        message: format!("SilverJS runs no {what} yet (J5.1's skeleton)"),
        url: url.to_owned(),
        line: 0,
        column: 0,
        stack: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use silverjs::agent::{Agent as Sj, AgentOptions, Local, Scope};

    use super::SilverJs;
    use crate::tests::Recorder;
    use crate::{Completion, ConsoleLevel, ErrorKind, Limits, RealmKind, Script, ScriptEngine};

    fn script(source: &str) -> Script<'_> {
        Script {
            source,
            url: "https://example.com/page.html",
            line: 1,
            muted: false,
            base: "",
            options: 0,
        }
    }

    #[test]
    fn a_pages_script_runs_with_console_and_the_documents_title() {
        let mut realm = SilverJs
            .realm_of::<Recorder>(RealmKind::Window, Limits::default(), None)
            .expect("a realm");
        let mut host = Recorder {
            title: "before".into(),
            ..Recorder::default()
        };
        let done = realm
            .run(
                &script("console.log('hi', 1 + 1); console.warn('w'); document.title = 'x' + document.title; window === self && document.title"),
                &mut host,
            )
            .expect("ran");
        assert_eq!(done, Completion::String("xbefore".into()));
        assert_eq!(host.title, "xbefore");
        assert_eq!(
            host.console,
            vec![
                (ConsoleLevel::Log, "hi 2".to_owned()),
                (ConsoleLevel::Warn, "w".to_owned())
            ]
        );
    }

    #[test]
    fn a_scripts_error_and_its_budget_are_reported() {
        let mut realm = SilverJs
            .realm_of::<Recorder>(RealmKind::Window, Limits::default(), None)
            .expect("a realm");
        let mut host = Recorder::default();
        let err = realm
            .run(&script("\nnull.x"), &mut host)
            .expect_err("threw");
        assert_eq!(err.kind, ErrorKind::Exception);
        assert!(err.message.starts_with("TypeError: "), "{}", err.message);
        assert_eq!(err.line, 2);
        let err = realm
            .run(&script("for (;;) {}"), &mut host)
            .expect_err("stopped");
        assert_eq!(err.kind, ErrorKind::Budget);
        // The realm runs again after.
        assert!(realm.run(&script("1"), &mut host).is_ok());
    }

    /// The j54a probe's script (Chrome 158.0.8127.108 ran it from
    /// `http://127.0.0.1:PORT/probe.js`, its last line writing the facts
    /// to the page), which this runs from the same URL.
    const SHIMS_PROBE: &str = r#"function where() { return new Error('x').stack; }
function desc(d) { return d ? ('value' in d ? 'data ' + typeof d.value : 'accessor') + ' ' + (d.writable ? 'w' : '-') + (d.enumerable ? 'e' : '-') + (d.configurable ? 'c' : '-') : 'none'; }
var facts = {
  stack: where(),
  stackOwn: desc(Object.getOwnPropertyDescriptor(new Error('y'), 'stack')),
  stackProto: desc(Object.getOwnPropertyDescriptor(Error.prototype, 'stack')),
  stackSetNumber: (function () { var e = new Error('z'); e.stack = 5; return typeof e.stack + ' ' + e.stack; })(),
  nativeText: Math.max.toString(),
  functionText: (function named(a) { return a; }).toString(),
  toStringText: Function.prototype.toString.toString(),
  boundText: Function.prototype.toString.call(function f() {}.bind(null)),
  dateShape: [Date.length, Date.name, Date.prototype.constructor === Date, typeof Date.now(), Date.now() % 1 === 0, typeof Date(), Object.getOwnPropertyNames(Date).join(' ')].join(),
  errorKeys: Object.getOwnPropertyNames(Error).join(),
  stackTraceLimit: Error.stackTraceLimit + ' ' + desc(Object.getOwnPropertyDescriptor(Error, 'stackTraceLimit')),
  prepareStackTrace: String('prepareStackTrace' in Error),
};
"#;

    /// What Chrome 158.0.8127.108 gave for it.
    const SHIMS_CHROME: &str = r#"{
 "stack": "Error: x\n    at where (http://127.0.0.1:PORT/probe.js:1:27)\n    at http://127.0.0.1:PORT/probe.js:4:10",
 "stackOwn": "accessor --c",
 "stackProto": "none",
 "stackSetNumber": "number 5",
 "nativeText": "function max() { [native code] }",
 "functionText": "function named(a) { return a; }",
 "toStringText": "function toString() { [native code] }",
 "boundText": "function () { [native code] }",
 "dateShape": "7,Date,true,number,true,string,length name prototype now parse UTC",
 "errorKeys": "length,name,prototype,captureStackTrace,isError,stackTraceLimit",
 "stackTraceLimit": "10 data number wec",
 "prepareStackTrace": "false"
}"#;

    /// The probe's facts, as JSON, in `scope`'s realm.
    fn shims_facts(scope: &mut Scope<'_>) -> String {
        let source = format!("{SHIMS_PROBE}JSON.stringify(facts, null, 1)");
        match scope.run_classic(&source, "http://127.0.0.1:PORT/probe.js") {
            silverjs::Classic::Value(v) => scope.to_text(v).unwrap_or_default(),
            _ => panic!("the probe ran"),
        }
    }

    /// `source`'s value, run as the classic script at `url`.
    fn shims_made<'s>(scope: &mut Scope<'s>, source: &str, url: &str) -> Local<'s> {
        match scope.run_classic(source, url) {
            silverjs::Classic::Value(v) => v,
            _ => panic!("{url} ran"),
        }
    }

    /// J5.4a: the bindings, the same for every engine, run on SilverJS
    /// with none of QuickJS-ng's shims (quickjs/prelude.js): with the
    /// real bootstrap loaded, an error's stack, functions' text, `Date`
    /// and Error's own properties are SilverJS's own, and read as Chrome
    /// 158.0.8127.108 gives them (the j54a probe). The natives are stubs
    /// and the engine's stack state a stand-in until J5.4b gives
    /// SilverJS's own.
    #[test]
    fn the_bindings_run_on_silverjs_with_none_of_quickjss_shims() {
        let mut agent = Sj::new(AgentOptions {
            web_platform: Some("Window"),
            ..AgentOptions::default()
        });
        agent.scope(|scope| {
            let before = shims_facts(scope);
            let bootstrap = shims_made(scope, crate::bindings::BOOTSTRAP, "bootstrap");
            let natives = shims_made(
                scope,
                "new Proxy({}, { get: () => function () {} })",
                "test-natives",
            );
            let engine = shims_made(
                scope,
                "({ stackLimit: Object.getOwnPropertyDescriptor({ get v() { return Error.stackTraceLimit; },                  set v(n) { Error.stackTraceLimit = n; } }, 'v'),                  prepareStack: Object.getOwnPropertyDescriptor({ get v() { return undefined; }, set v(f) {} }, 'v'),                  errorStack: function () { return this.stack; }, traceNulls() {} })",
                "test-engine",
            );
            let global = scope.global_object().expect("the global");
            let undefined = scope.undefined();
            let entries = scope.call(bootstrap, undefined, &[natives, global, engine]);
            assert!(entries.is_ok(), "the bootstrap loaded");
            let after = shims_facts(scope);
            assert_eq!(after, before, "the bootstrap changed none of them");
            assert_eq!(after, SHIMS_CHROME);
        });
    }
}

//! A script the size of a site's player code loads in the default memory,
//! and under a limit that is too small it ends in the memory limit.
//!
//! The script is generated here: 2.6 MB of ordinary minified code, a few
//! thousand small modules inside one function, the way a bundler writes them.
//! Every module differs a little from the others, and one function at the end
//! reaches into all of them, so the answer it gives shows the whole script
//! was loaded and runs.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use allmedia_js::{JsError, Limits, Sandbox, Value};

/// The size the generated script is at least: a little more than the player
/// code the default limits are chosen for.
const SCRIPT_BYTES: usize = 2_600_000;

/// The default limits, but with time to spare. A busy machine can need longer
/// than the default two seconds to load a script of this size, and how long
/// that takes is not what is tested: `measure_what_the_large_script_costs`
/// prints it.
fn roomy() -> Limits {
    Limits {
        time_per_call: Duration::from_secs(120),
        ..Limits::default()
    }
}

/// What makes one generated module different from the next.
struct Module {
    index: usize,
}

impl Module {
    /// The text each module keeps and its functions work on.
    fn key(&self) -> String {
        format!("key{}", self.index)
    }

    fn multiplier(&self) -> usize {
        self.index % 7 + 2
    }

    /// The module's table of numbers.
    fn table(&self) -> Vec<usize> {
        (0..self.index % 5 + 3)
            .map(|place| (self.index * 31 + place * 17) % 1000)
            .collect()
    }

    /// The module as minified source: an object with data and methods, a
    /// function with a `switch`, a regular expression, `try`/`catch`, a
    /// getter, closures and a constructor with a prototype.
    fn write(&self, out: &mut String) {
        let index = self.index;
        let key = self.key();
        let multiplier = self.multiplier();
        let table = self
            .table()
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let _ = write!(
            out,
            "var m{index}=function(){{\
             var a={{k:\"{key}\",t:[{table}],\
             f:function(b,c){{return b*{multiplier}+c}},\
             g:function(d){{for(var e=0,h=0;h<d.length;h++)e=(e*31+d.charCodeAt(h))%65521;return e}}}};\
             function q(r){{switch(r%4){{\
             case 0:return a.f(r,{index});\
             case 1:return a.g(a.k);\
             case 2:try{{return JSON.parse('{{\"v\":'+r+\"}}\").v}}catch(s){{return-1}}\
             default:return/^[a-z]+\\d+$/.test(a.k)?a.t.length:0}}}}\
             var u={{get n(){{return a.t.reduce(function(x,y){{return x+y}},0)}},\
             w:function(v){{return v.split(\"\").reverse().join(\"\")+a.k}},\
             y:[function(v){{return v+1}},function(v){{return v*2}},function(v){{return v-{index}}}],\
             z:\"Module {index} could not be started: the value was missing or of the wrong kind.\"}};\
             function P(v){{this.v=v;this.o=null}}\
             P.prototype.next=function(){{return this.o||(this.o=new P(this.v+{multiplier}))}};\
             P.prototype.toString=function(){{return\"[P \"+this.v+\"]\"}};\
             q.u=u;q.P=P;return q}}();l.push(m{index});"
        );
    }

    /// What the module's `q` returns for `r`, worked out here.
    fn q(&self, r: usize) -> usize {
        match r % 4 {
            0 => r * self.multiplier() + self.index,
            1 => self
                .key()
                .bytes()
                .fold(0, |hash, byte| (hash * 31 + usize::from(byte)) % 65521),
            2 => r,
            _ => self.table().len(),
        }
    }
}

/// A script of at least `bytes` bytes, and how many modules it holds. It
/// defines two global functions: `total(n)`, which asks every module, and
/// `tail(text, index)`, which asks one.
fn large_script(bytes: usize) -> (String, usize) {
    let mut source = String::with_capacity(bytes + 4096);
    source.push_str("var player={};(function(g){var l=[];");
    let mut modules = 0;
    while source.len() < bytes {
        Module { index: modules }.write(&mut source);
        modules += 1;
    }
    source.push_str(
        "g.total=function(n){for(var s=0,i=0;i<l.length;i++)s+=l[i](n+i);return s};\
         g.tail=function(v,i){return l[i].u.w(v)+\"/\"+l[i].u.n+\"/\"+new l[i].P(i).next()};\
         })(player);\
         function total(n){return player.total(n)}\
         function tail(v,i){return player.tail(v,i)}",
    );
    (source, modules)
}

/// What `total(n)` must return for a script of `modules` modules.
fn expected_total(n: usize, modules: usize) -> usize {
    (0..modules)
        .map(|index| Module { index }.q(n + index))
        .sum()
}

/// What `tail(text, index)` must return.
fn expected_tail(text: &str, index: usize) -> String {
    let module = Module { index };
    let reversed: String = text.chars().rev().collect();
    let sum: usize = module.table().iter().sum();
    format!(
        "{reversed}{}/{sum}/[P {}]",
        module.key(),
        index + module.multiplier()
    )
}

#[test]
fn the_generator_writes_what_it_says() {
    let (source, modules) = large_script(20_000);
    assert!(source.len() >= 20_000);
    let mut js = Sandbox::new(roomy()).expect("a sandbox");
    js.run(&source).expect("the small script loads");
    for n in [0, 1, 2, 3, 10] {
        assert_eq!(
            js.call("total", &[Value::from(n as f64)]),
            Ok(Value::from(expected_total(n, modules) as f64)),
            "total({n})"
        );
    }
    assert_eq!(
        js.call("tail", &[Value::from("abc"), Value::from(4)]),
        Ok(Value::from(expected_tail("abc", 4)))
    );
}

#[test]
fn a_script_of_two_and_a_half_megabytes_loads_under_the_default_memory_limit() {
    let (source, modules) = large_script(SCRIPT_BYTES);
    assert!(source.len() >= 2_500_000, "{} bytes", source.len());
    let mut js = Sandbox::new(roomy()).expect("a sandbox");
    js.run(&source)
        .expect("the script fits the default memory limit");
    assert_eq!(
        js.call("total", &[Value::from(7)]),
        Ok(Value::from(expected_total(7, modules) as f64))
    );
    let last = modules - 1;
    assert_eq!(
        js.call(
            "tail",
            &[Value::from("signature"), Value::from(last as f64)]
        ),
        Ok(Value::from(expected_tail("signature", last)))
    );
    assert!(!js.is_poisoned());
}

#[test]
fn the_same_script_under_a_limit_too_small_ends_in_the_memory_limit() {
    let (source, _) = large_script(SCRIPT_BYTES);
    // From far too little to almost enough: the script runs out while it is
    // being read, while it is being compiled, and while its modules are
    // being set up.
    for megabytes in [1, 2, 3, 4, 6, 8, 12] {
        let mut js = Sandbox::new(Limits {
            memory_bytes: megabytes * 1024 * 1024,
            ..roomy()
        })
        .expect("a sandbox");
        assert_eq!(
            js.run(&source),
            Err(JsError::MemoryLimit),
            "{megabytes} MiB"
        );
        assert!(js.is_poisoned());
        assert_eq!(js.eval("1 + 1"), Err(JsError::Poisoned));
        // The process carries on: the next sandbox works.
        let mut fresh = Sandbox::new(roomy()).expect("a sandbox");
        assert_eq!(fresh.eval("6 * 7"), Ok(Value::from(42)));
    }
}

#[test]
fn a_script_too_large_for_its_limit_never_loads_by_halves() {
    let (source, _) = large_script(SCRIPT_BYTES);
    // Limits at odd distances, so that the request the engine cannot meet is
    // a different one each time. Almost always the outcome is the memory
    // limit. When the failing request is the one for more room for compiled
    // code, the engine's parser goes on for a moment with what it has and
    // can report a syntax error for this valid script instead: on aarch64
    // macOS the limit of 14,379,222 bytes is such a case, one of 330 tried.
    // Either way nothing of the script has run.
    let limits = (0..12)
        .map(|index| 300_000 + index * 3_777_777)
        .chain([14_379_222]);
    for memory_bytes in limits {
        let mut js = Sandbox::new(Limits {
            memory_bytes,
            ..roomy()
        })
        .expect("a sandbox");
        match js.run(&source) {
            Err(JsError::MemoryLimit) => assert!(js.is_poisoned(), "{memory_bytes}"),
            Err(JsError::Syntax { .. }) => {
                assert!(!js.is_poisoned(), "{memory_bytes}");
                assert_eq!(
                    js.eval("typeof player + ' ' + typeof total"),
                    Ok(Value::from("undefined undefined")),
                    "{memory_bytes}"
                );
            }
            other => panic!("{memory_bytes} bytes: {other:?}"),
        }
    }
    let mut fresh = Sandbox::new(roomy()).expect("a sandbox");
    assert_eq!(fresh.eval("6 * 7"), Ok(Value::from(42)));
}

/// Prints what the generated script costs: the smallest memory limit it
/// loads under, and how long loading takes. The numbers in the README and in
/// the docs of `Limits` come from here.
///
/// ```text
/// cargo test -p allmedia-js --test large_script -- --ignored --nocapture measure
/// ```
#[test]
#[ignore = "a measurement, not a check: it prints numbers"]
fn measure_what_the_large_script_costs() {
    let (source, modules) = large_script(SCRIPT_BYTES);
    let roomy = Limits {
        memory_bytes: 1024 * 1024 * 1024,
        ..roomy()
    };
    let loads = |memory_bytes: usize| {
        let mut js = Sandbox::new(Limits {
            memory_bytes,
            ..roomy
        })
        .expect("a sandbox");
        js.run(&source).is_ok() && js.call("total", &[Value::from(7)]).is_ok()
    };
    let (mut too_small, mut enough) = (0_usize, roomy.memory_bytes);
    assert!(loads(enough));
    while enough - too_small > 16 * 1024 {
        let middle = too_small + (enough - too_small) / 2;
        if loads(middle) {
            enough = middle;
        } else {
            too_small = middle;
        }
    }
    let mut js = Sandbox::new(roomy).expect("a sandbox");
    let started = Instant::now();
    js.run(&source).expect("the script loads");
    let loading = started.elapsed();
    let started = Instant::now();
    js.call("total", &[Value::from(7)]).expect("the call");
    let calling = started.elapsed();
    println!(
        "{} bytes of source in {modules} modules: loads under {} KiB ({:.1} times the source), \
         loading takes {loading:?}, one call into every module {calling:?}",
        source.len(),
        enough / 1024,
        enough as f64 / source.len() as f64,
    );
}

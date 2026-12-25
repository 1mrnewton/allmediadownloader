//! The kind of work the sandbox is for: a script defines a function that
//! scrambles a string by fixed steps, and Rust calls it.
//!
//! The scripts below were written for these tests. Each has a Rust twin
//! that does the same steps, and the two must agree.

use allmedia_js::{Limits, Sandbox, Value};

/// A scrambler in the shape such scripts usually have: a helper object with
/// three small operations and a function that applies them with fixed
/// numbers.
const SCRAMBLE_JS: &str = r"
var steps = {
    flip: function (list) {
        list.reverse();
    },
    trade: function (list, place) {
        var first = list[0];
        list[0] = list[place % list.length];
        list[place % list.length] = first;
    },
    cut: function (list, count) {
        list.splice(0, count);
    }
};

var scramble = function (text) {
    var list = text.split('');
    steps.cut(list, 2);
    steps.flip(list, 41);
    steps.trade(list, 37);
    steps.cut(list, 3);
    steps.trade(list, 11);
    steps.flip(list, 7);
    steps.trade(list, 64);
    return list.join('');
};
";

fn trade(list: &mut [char], place: usize) {
    let other = place % list.len();
    list.swap(0, other);
}

fn cut(list: &mut Vec<char>, count: usize) {
    list.drain(..count.min(list.len()));
}

fn scramble(text: &str) -> String {
    let mut list: Vec<char> = text.chars().collect();
    cut(&mut list, 2);
    list.reverse();
    trade(&mut list, 37);
    cut(&mut list, 3);
    trade(&mut list, 11);
    list.reverse();
    trade(&mut list, 64);
    list.into_iter().collect()
}

/// A second scrambler that works through a table of operations picked by
/// number, with rotation and arithmetic on character codes.
const TURN_JS: &str = r"
function turn(text) {
    var table = [
        function (list, n) {
            n = ((n % list.length) + list.length) % list.length;
            list.unshift.apply(list, list.splice(list.length - n, n));
        },
        function (list, n) {
            for (var i = 0; i < list.length; i += n) {
                var j = Math.min(i + n, list.length) - 1;
                var kept = list[i];
                list[i] = list[j];
                list[j] = kept;
            }
        },
        function (list, n) {
            var alphabet = 'abcdefghijklmnopqrstuvwxyz';
            for (var i = 0; i < list.length; i++) {
                var at = alphabet.indexOf(list[i]);
                if (at >= 0) {
                    list[i] = alphabet.charAt((at + n + i) % alphabet.length);
                }
            }
        },
        function (list, n) {
            list.push(String(list.length * n));
        }
    ];
    var program = [0, 5, 1, 3, 2, 9, 0, -4, 3, 17, 1, 4, 2, 2];
    var list = text.split('');
    for (var step = 0; step < program.length; step += 2) {
        table[program[step]](list, program[step + 1]);
    }
    return list.join('');
}
";

fn turn(text: &str) -> String {
    const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyz";
    // The list holds strings, because one step pushes a whole number onto it
    // as a single element.
    let mut list: Vec<String> = text.chars().map(String::from).collect();
    let program: [(usize, i64); 7] = [(0, 5), (1, 3), (2, 9), (0, -4), (3, 17), (1, 4), (2, 2)];
    for (operation, n) in program {
        match operation {
            0 => {
                let length = list.len() as i64;
                let by = (((n % length) + length) % length) as usize;
                list.rotate_right(by);
            }
            1 => {
                let n = n as usize;
                let mut i = 0;
                while i < list.len() {
                    let j = (i + n).min(list.len()) - 1;
                    list.swap(i, j);
                    i += n;
                }
            }
            2 => {
                for (i, item) in list.iter_mut().enumerate() {
                    let found = if item.chars().count() == 1 {
                        ALPHABET.find(item.as_str())
                    } else {
                        None
                    };
                    if let Some(at) = found {
                        let moved = (at + n as usize + i) % ALPHABET.len();
                        *item = ALPHABET[moved..=moved].to_owned();
                    }
                }
            }
            _ => list.push((list.len() as i64 * n).to_string()),
        }
    }
    list.concat()
}

/// Strings of the kind such functions are fed: long, letters and digits and
/// a few signs, no two alike.
fn samples() -> Vec<String> {
    let alphabet: Vec<char> = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_="
        .chars()
        .collect();
    let mut samples = vec![
        "AOq0QJ8wRQIhAL4bXc3M9u7pZk1TfN2sVhY6eWdGtRyUjIoPlKmNbVcXz".to_owned(),
        "the quick brown fox jumps over the lazy dog 0123456789".to_owned(),
        "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz".to_owned(),
    ];
    // A fixed, simple sequence so the test is the same on every run.
    let mut state: u32 = 0x2545_f491;
    for length in [70, 96, 103, 128, 160] {
        let mut text = String::new();
        for _ in 0..length {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            text.push(alphabet[(state >> 16) as usize % alphabet.len()]);
        }
        samples.push(text);
    }
    samples
}

#[test]
fn the_scrambler_gives_the_same_result_as_the_same_steps_in_rust() {
    let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
    js.run(SCRAMBLE_JS).expect("load the script");
    for sample in samples() {
        let from_script = js
            .call("scramble", &[Value::from(sample.as_str())])
            .expect("call");
        assert_eq!(from_script, Value::from(scramble(&sample)), "{sample}");
    }
}

#[test]
fn the_scrambler_changes_its_input_and_keeps_all_but_five_characters() {
    let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
    js.run(SCRAMBLE_JS).expect("load the script");
    let sample = &samples()[0];
    let result = js
        .call("scramble", &[Value::from(sample.as_str())])
        .expect("call");
    let result = result.as_str().expect("a string");
    assert_ne!(result, sample);
    assert_eq!(result.len(), sample.len() - 5);
}

#[test]
fn the_table_driven_scrambler_gives_the_same_result_as_the_same_steps_in_rust() {
    let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
    js.run(TURN_JS).expect("load the script");
    for sample in samples() {
        let from_script = js
            .call("turn", &[Value::from(sample.as_str())])
            .expect("call");
        assert_eq!(from_script, Value::from(turn(&sample)), "{sample}");
    }
}

#[test]
fn both_scramblers_live_in_one_sandbox_and_can_be_chained() {
    let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
    js.run(SCRAMBLE_JS).expect("load the first script");
    js.run(TURN_JS).expect("load the second script");
    for sample in samples() {
        let once = js
            .call("scramble", &[Value::from(sample.as_str())])
            .expect("call");
        let twice = js.call("turn", &[once]).expect("call");
        assert_eq!(twice, Value::from(turn(&scramble(&sample))), "{sample}");
    }
}

#[test]
fn a_thousand_calls_reuse_the_loaded_script() {
    let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
    js.run(SCRAMBLE_JS).expect("load the script");
    let sample = samples().remove(4);
    let expected = Value::from(scramble(&sample));
    let argument = [Value::from(sample.as_str())];
    for _ in 0..1000 {
        assert_eq!(js.call("scramble", &argument).expect("call"), expected);
    }
}

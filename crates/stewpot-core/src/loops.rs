//! Finds an agent that goes in circles within a turn (STB-4).
//!
//! Stopping an agent that works well is worse than letting one circle a little longer. So the model
//! is first told what it does, which is often enough, and the turn ends only if it goes on.

use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;
use std::time::Duration;

/// A call that took this long was work or a wait, as when an agent asks whether a build is done.
/// Repeating those is allowed [`PATIENCE`] times as often.
const SLOW: Duration = Duration::from_secs(2);
const PATIENCE: usize = 10;
/// Longest round of calls looked for.
const ROUND: usize = 4;
/// Shortest error that says what went wrong. `grep` finding nothing is not one.
const TELLING: usize = 15;

/// One finished call.
pub(crate) struct Seen<'a> {
    /// The tool and its input.
    pub signature: &'a str,
    pub tool: &'a str,
    /// It ran, or tried to. Refused calls are counted elsewhere (POL-14).
    pub ran: bool,
    pub ok: bool,
    pub output: &'a str,
    pub took: Duration,
    /// Path, and the hash of the content before and after.
    pub changes: &'a [(String, String, String)],
}

#[derive(Debug, PartialEq)]
pub(crate) enum Circle {
    /// Tell the model.
    Warn(String),
    /// End the turn.
    Stop(String),
}

/// What the calls of one turn looked like.
#[derive(Default)]
pub(crate) struct Watch {
    /// Call with result, and whether it was slow.
    calls: VecDeque<(u64, bool)>,
    /// The last error, by tool, and how often it came in a row.
    error: (u64, usize),
    /// By call: its last failure, and how often it came whatever happened in between.
    failing: HashMap<u64, (u64, usize)>,
    /// Contents each file has had.
    contents: HashMap<String, Vec<String>>,
    /// Edits in a row that brought back an earlier content.
    undone: usize,
}

fn hash(parts: &[&str]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

/// Output without times, which differ in every run.
fn timeless(s: &str) -> String {
    static TIME: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\d+(\.\d+)?\s?(ns|µs|us|ms|s|secs?|seconds?|m|min)\b|\d+:\d\d(:\d\d)?(\.\d+)?").expect("a fixed pattern"));
    TIME.replace_all(s, "_").into_owned()
}

fn level(n: usize, warn: usize, stop: usize, what: String) -> Option<Circle> {
    match n {
        n if n >= stop => Some(Circle::Stop(what)),
        n if n == warn => Some(Circle::Warn(what)),
        _ => None,
    }
}

impl Watch {
    pub(crate) fn see(&mut self, c: &Seen) -> Option<Circle> {
        let mut found = [self.rounds(c), self.errors(c), self.edits(c)];
        found.sort_by_key(|f| match f {
            Some(Circle::Stop(_)) => 0,
            Some(Circle::Warn(_)) => 1,
            None => 2,
        });
        found.into_iter().next().flatten()
    }

    /// The same calls in turn, each with the result it had before.
    fn rounds(&mut self, c: &Seen) -> Option<Circle> {
        self.calls.push_back((hash(&[c.signature, c.output]), c.took >= SLOW));
        if self.calls.len() > ROUND * 5 * PATIENCE {
            self.calls.pop_front();
        }
        let all: Vec<_> = self.calls.iter().rev().collect();
        (1..=ROUND.min(all.len())).find_map(|len| {
            let same = all.iter().enumerate().skip(len).take_while(|(i, x)| x.0 == all[i - len].0).count();
            let times = 1 + same / len;
            // Just after a whole round, so that each is judged once.
            if same % len != 0 {
                return None;
            }
            let patience = if all[..len].iter().any(|x| x.1) { PATIENCE } else { 1 };
            let what = match len {
                1 => format!("the same call gave the same result {times} times in a row"),
                n => format!("the same {n} calls gave the same results {times} times in turn"),
            };
            level(times, 3 * patience, 5 * patience, what)
        })
    }

    /// The same error again and again.
    fn errors(&mut self, c: &Seen) -> Option<Circle> {
        if !c.ran {
            return None;
        }
        let call = hash(&[c.signature]);
        if c.ok {
            self.error.1 = 0;
            self.failing.remove(&call);
            return None;
        }
        let text = timeless(c.output);
        // One command that keeps failing the same way, however much was changed in between.
        let now = hash(&[&text]);
        let f = self.failing.entry(call).or_default();
        *f = (now, if f.0 == now { f.1 + 1 } else { 1 });
        let runs = level(f.1, 6, 12, format!("the same call failed in exactly the same way {} times, whatever was changed in between", f.1));

        // Different attempts with nothing but this error.
        let said = text.trim_start_matches("(no output)");
        let said = said.rfind("\n[exit ").map_or(said, |i| &said[..i]).trim();
        let error = hash(&[c.tool, &text]);
        self.error = match (said.len() >= TELLING && c.took < SLOW, self.error) {
            (false, _) => (0, 0),
            (true, (e, n)) if e == error => (e, n + 1),
            _ => (error, 1),
        };
        let row = level(self.error.1, 4, 7, format!("{} calls in a row ended with the same error", self.error.1));
        match (&runs, &row) {
            (Some(Circle::Stop(_)), _) | (_, None) => runs,
            _ => row,
        }
    }

    /// Edits that go back and forth. Only tools that report what they changed can be judged.
    fn edits(&mut self, c: &Seen) -> Option<Circle> {
        for (path, before, after) in c.changes.iter().filter(|(_, a, b)| a != b) {
            let had = self.contents.entry(path.clone()).or_default();
            if !had.contains(before) {
                had.push(before.clone());
            }
            if had.contains(after) {
                self.undone += 1;
            } else {
                had.push(after.clone());
                self.undone = 0;
            }
        }
        if c.changes.is_empty() {
            return None;
        }
        level(self.undone, 3, 5, format!("the last {} edits only brought back contents the files had before", self.undone))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(5);

    /// Signature, success, output.
    fn run(w: &mut Watch, (sig, ok, output): (&str, bool, &str), took: Duration) -> Option<Circle> {
        w.see(&Seen { signature: sig, tool: sig.split('|').next().unwrap(), ran: true, ok, output, took, changes: &[] })
    }

    fn edit(w: &mut Watch, path: &str, before: &str, after: &str) -> Option<Circle> {
        let changes = [(path.to_string(), before.to_string(), after.to_string())];
        w.see(&Seen { signature: &format!("edit|{path}{before}{after}"), tool: "edit", ran: true, ok: true, output: "edited", took: QUICK, changes: &changes })
    }

    /// After how many calls the first warning and the stop came.
    fn ends(calls: impl IntoIterator<Item = Option<Circle>>) -> (Option<usize>, Option<usize>) {
        let (mut warned, mut stopped) = (None, None);
        for (i, c) in calls.into_iter().enumerate() {
            match c {
                Some(Circle::Warn(_)) => _ = warned.get_or_insert(i + 1),
                Some(Circle::Stop(_)) => _ = stopped.get_or_insert(i + 1),
                None => {}
            }
        }
        (warned, stopped)
    }

    #[test]
    fn repeated_calls_and_rounds_of_calls_are_found() {
        let w = &mut Watch::default();
        assert_eq!(ends((0..8).map(|_| run(w, ("read|a", true, "x"), QUICK))), (Some(3), Some(5)));
        for len in 2..=ROUND {
            let w = &mut Watch::default();
            let names: Vec<_> = (0..len).map(|i| format!("read|{i}")).collect();
            let got = ends((0..len * 6).map(|i| run(w, (&names[i % len], true, "x"), QUICK)));
            assert_eq!(got, (Some(3 * len), Some(5 * len)), "rounds of {len}");
        }
    }

    #[test]
    fn asking_until_something_is_done_is_no_loop() {
        // It waits, or there is something new each time.
        let w = &mut Watch::default();
        assert_eq!(ends((0..29).map(|_| run(w, ("shell|sleep 5; status", true, "pending"), LONG))), (None, None));
        assert_eq!(ends((0..30).map(|_| run(w, ("shell|sleep 5; status", true, "pending"), LONG))), (Some(1), Some(21)), "but not for ever");
        let w = &mut Watch::default();
        assert_eq!(ends((0..100).map(|i| run(w, ("shell|status", true, &format!("{i}%")), QUICK))), (None, None));
        let w = &mut Watch::default();
        let round = [("shell|sleep 5", LONG), ("shell|status", QUICK)];
        assert_eq!(ends((0..50).map(|i| run(w, (round[i % 2].0, true, "pending"), round[i % 2].1))), (None, None));
    }

    #[test]
    fn tests_that_run_again_after_a_change_are_no_loop() {
        let w = &mut Watch::default();
        let mut got = vec![];
        for i in 0..40 {
            got.push(edit(w, "a.rs", &format!("v{i}"), &format!("v{}", i + 1)));
            got.push(run(w, ("shell|cargo test", false, &format!("{} tests failed in 1.{i} s\n[exit 1]", 40 - i)), QUICK));
        }
        assert_eq!(ends(got), (None, None));
        // Passing the same way each time is fine too.
        let got: Vec<_> = (40..80).flat_map(|i| [edit(w, "a.rs", &format!("v{i}"), &format!("v{}", i + 1)), run(w, ("shell|cargo test", true, "all passed"), QUICK)]).collect();
        assert_eq!(ends(got), (None, None));
    }

    #[test]
    fn a_failure_no_change_helps_against_is_found() {
        let w = &mut Watch::default();
        let mut got = vec![];
        for i in 0..14 {
            edit(w, "a.rs", &format!("v{i}"), &format!("v{}", i + 1));
            got.push(run(w, ("shell|cargo test", false, &format!("error: no such field, in {i}.2 s\n[exit 1]")), LONG));
        }
        assert_eq!(ends(got), (Some(6), Some(12)));
    }

    #[test]
    fn the_same_error_from_different_attempts_is_found() {
        let w = &mut Watch::default();
        assert_eq!(ends((0..8).map(|i| run(w, (&format!("edit|{i}"), false, "old_string was not found in a.rs"), QUICK))), (Some(4), Some(7)));
        // Searches that find nothing, different errors, and a success in between.
        let w = &mut Watch::default();
        assert_eq!(ends((0..20).map(|i| run(w, (&format!("shell|grep {i}"), false, "(no output)\n[exit 1]"), QUICK))), (None, None));
        assert_eq!(ends((0..20).map(|i| run(w, (&format!("read|{i}"), false, &format!("no such file: src/{i}.rs")), QUICK))), (None, None));
        let mixed = (0..20).map(|i| run(w, (&format!("edit|{i}"), i % 3 == 0, "old_string was not found in a.rs"), QUICK));
        assert_eq!(ends(mixed), (None, None));
    }

    #[test]
    fn edits_that_go_back_and_forth_are_found() {
        let w = &mut Watch::default();
        let two = [("a", "b"), ("b", "a")];
        assert_eq!(ends((0..8).map(|i| edit(w, "f", two[i % 2].0, two[i % 2].1))), (Some(4), Some(6)));
        // Breaking something to see a test fail, and putting it back, for one file after the other.
        let w = &mut Watch::default();
        let got = (0..10).flat_map(|i| [("a", "b"), ("b", "a")].map(|(x, y)| (format!("f{i}"), x, y))).map(|(f, x, y)| edit(w, &f, x, y)).collect::<Vec<_>>();
        assert_eq!(ends(got), (None, None));
    }
}

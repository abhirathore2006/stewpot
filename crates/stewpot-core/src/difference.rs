//! Unified diffs. A line ends in a line feed and in nothing else.
//!
//! `similar` by itself also ends a line at a lone carriage return, and writes the next line of the
//! diff right behind that. A line that is added could so look like the end of one that stays.

use std::time::Duration;

use similar::{DiffTag, TextDiff};

/// Lines without a change around those with one.
const AROUND: usize = 3;

/// The lines of a text, each with its end.
pub(crate) fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// A unified diff of two texts. Empty when they are the same.
pub(crate) fn unified(names: (&str, &str), before: &str, after: &str) -> String {
    let (a, b) = (lines(before), lines(after));
    let bare = |l: &str| l.strip_suffix('\n').unwrap_or(l).to_string();
    unified_as(names, (&a, &b), None, |i| bare(a[i]), |i| bare(b[i]))
}

/// The same for lines that are shown otherwise than they are: `was` and `is` give one, without its
/// end. After `within`, the comparison may be longer than needed, and is still right.
pub(crate) fn unified_as(names: (&str, &str), (a, b): (&[&str], &[&str]), within: Option<Duration>, was: impl Fn(usize) -> String, is: impl Fn(usize) -> String) -> String {
    let mut how = TextDiff::configure();
    if let Some(t) = within {
        how.timeout(t);
    }
    let groups = how.diff_slices(a, b).grouped_ops(AROUND);
    // A name with a line feed in it would add lines of its own.
    let name = |n: &str| n.replace(|c: char| c.is_control(), "\u{fffd}");
    let mut out = String::new();
    for ops in &groups {
        let (Some(first), Some(last)) = (ops.first(), ops.last()) else { continue };
        if out.is_empty() {
            out = format!("--- {}\n+++ {}\n", name(names.0), name(names.1));
        }
        out.push_str(&format!("@@ -{} +{} @@\n", range(first.old_range().start, last.old_range().end), range(first.new_range().start, last.new_range().end)));
        let mut line = |sign: char, text: String, raw: &str| {
            out.push(sign);
            out.push_str(&text);
            out.push_str(if raw.ends_with('\n') { "\n" } else { "\n\\ No newline at end of file\n" });
        };
        for op in ops {
            let (tag, old, new) = op.as_tag_tuple();
            if tag == DiffTag::Equal {
                old.for_each(|i| line(' ', was(i), a[i]));
                continue;
            }
            old.for_each(|i| line('-', was(i), a[i]));
            new.for_each(|i| line('+', is(i), b[i]));
        }
    }
    out
}

/// How many lines were added and removed. Like a difference `within` a time, it can be more than needed.
pub(crate) fn count(before: &str, after: &str, within: Duration) -> (u32, u32) {
    let (a, b) = (lines(before), lines(after));
    let mut out = (0, 0);
    for op in TextDiff::configure().timeout(within).diff_slices(&a, &b).ops() {
        let (tag, old, new) = op.as_tag_tuple();
        if tag != DiffTag::Equal {
            out = (out.0 + new.len() as u32, out.1 + old.len() as u32);
        }
    }
    out
}

fn range(from: usize, to: usize) -> String {
    match to - from {
        0 => format!("{from},0"),
        1 => format!("{}", from + 1),
        n => format!("{},{n}", from + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_of_lines_is_the_usual_one() {
        let numbers = |skip: usize| (1..=20).filter(|n| *n != skip).map(|n| format!("{n}\n")).collect::<String>();
        for (a, b) in [("a\nb\n", "a\nc\n"), ("", "x\ny"), ("x\ny", "x\ny\n"), ("x\r\ny\r\n", "x\r\nz\r\n"), ("x\n", ""), ("same\n", "same\n"), (&numbers(3), &numbers(17))] {
            let usual = TextDiff::from_lines(a, b).unified_diff().context_radius(3).header("a/f", "b/f").to_string();
            assert_eq!(unified(("a/f", "b/f"), a, b), usual, "{a:?} {b:?}");
        }
    }

    #[test]
    fn every_added_line_starts_a_line_of_the_diff() {
        let d = unified(("a/f", "b/f"), "one\rtwo\n", "one\revil\ntwo\n");
        assert_eq!(d, "--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n-one\rtwo\n+one\revil\n+two\n");
        let d = unified(("a/f\n+evil", "b/f"), "", "x\n");
        assert_eq!(d, "--- a/f\u{fffd}+evil\n+++ b/f\n@@ -0,0 +1 @@\n+x\n");
    }
}

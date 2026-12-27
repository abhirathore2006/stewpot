//! Numbers from few attempts, and what they do and do not say.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Attempt, Outcome, Results};

/// A drop this unlikely to be chance counts as worse.
const UNLIKELY: f64 = 0.05;

/// Where the true pass rate probably is, going by `passed` of `n`: the 95% interval of Wilson.
pub fn interval(passed: u32, n: u32) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let (n, p, z) = (f64::from(n), f64::from(passed) / f64::from(n), 1.96f64);
    let mid = p + z * z / (2.0 * n);
    let half = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt();
    let all = 1.0 + z * z / n;
    (((mid - half) / all).max(0.0), ((mid + half) / all).min(1.0))
}

/// How likely it is to see so few passes now, or fewer, if nothing changed (Fisher's exact test, one side).
pub fn chance((k0, n0): (u32, u32), (k1, n1): (u32, u32)) -> f64 {
    let ln = |n: u32| (1..=n).map(|i| f64::from(i).ln()).sum::<f64>();
    let choose = |n: u32, k: u32| ln(n) - ln(k) - ln(n - k);
    let (k, n) = (k0 + k1, n0 + n1);
    let least = k.saturating_sub(n0);
    let p: f64 = (least..=k1.min(k)).map(|i| (choose(n1, i) + choose(n0, k - i) - choose(n, k)).exp()).sum();
    p.min(1.0)
}

/// Middle, least and most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spread {
    /// The middle one.
    pub median: f64,
    /// The least.
    pub min: f64,
    /// The most.
    pub max: f64,
}

impl Spread {
    fn of(mut v: Vec<f64>) -> Spread {
        v.sort_by(f64::total_cmp);
        let n = v.len();
        if n == 0 {
            return Spread::default();
        }
        Spread { median: (v[(n - 1) / 2] + v[n / 2]) / 2.0, min: v[0], max: v[n - 1] }
    }
}

/// One variant, over all tasks or in one.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Summary {
    /// The variant.
    pub variant: String,
    /// The task; without one, all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Attempts that were judged.
    pub judged: u32,
    /// Attempts where every check held.
    pub passed: u32,
    /// Attempts that say nothing, because the model or this computer failed.
    pub errors: u32,
    /// Attempts that were not finished or not begun.
    pub missing: u32,
    /// Where the pass rate probably is, with 95% confidence.
    pub interval: (f64, f64),
    /// Tokens of one attempt.
    pub tokens: Spread,
    /// Answers of the model in one attempt.
    pub steps: Spread,
    /// Seconds of one attempt, without the checks.
    pub seconds: Spread,
    /// Cost of one attempt, when the price is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<Spread>,
    /// Calls that needed a person and were refused.
    pub needed_person: u32,
}

/// Sum up attempts, first over all tasks and then for each.
pub fn sum_up(attempts: &[Attempt], variants: &[String], tasks: &[String]) -> Vec<Summary> {
    let mut out = vec![];
    for v in variants {
        for task in std::iter::once(None).chain(tasks.iter().map(Some)) {
            let mine: Vec<&Attempt> = attempts.iter().filter(|a| a.variant == *v && task.is_none_or(|t| a.task == *t)).collect();
            let count = |f: &dyn Fn(Outcome) -> bool| mine.iter().filter(|a| f(a.outcome)).count() as u32;
            let judged: Vec<&&Attempt> = mine.iter().filter(|a| a.outcome.judged()).collect();
            let spread = |f: &dyn Fn(&Attempt) -> f64| Spread::of(judged.iter().map(|a| f(a)).collect());
            let costs: Option<Vec<f64>> = judged.iter().map(|a| a.figures.usage.cost_usd).collect();
            let passed = count(&|o| o == Outcome::Passed);
            out.push(Summary {
                variant: v.clone(),
                task: task.cloned(),
                judged: judged.len() as u32,
                passed,
                errors: count(&|o| o == Outcome::Error),
                missing: count(&|o| matches!(o, Outcome::Interrupted | Outcome::NotRun)),
                interval: interval(passed, judged.len() as u32),
                tokens: spread(&|a| a.figures.usage.total_tokens() as f64),
                steps: spread(&|a| f64::from(a.figures.steps)),
                seconds: spread(&|a| a.figures.duration_ms as f64 / 1000.0),
                cost_usd: costs.filter(|c| !c.is_empty()).map(Spread::of),
                needed_person: mine.iter().map(|a| a.needed_person).sum(),
            });
        }
    }
    out
}

/// What a comparison comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Fewer passes, and hardly by chance.
    Worse,
    /// Fewer passes, which can be chance.
    Lower,
    /// As many.
    Same,
    /// More passes. This does not say whether it can be chance.
    Higher,
    /// They have no judged attempts at the same tasks.
    NotComparable,
}

/// One variant now and before.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Compared {
    /// The variant.
    pub variant: String,
    /// The variant it is compared with.
    pub before: String,
    /// Passed and judged attempts before, at the tasks both have.
    pub then: (u32, u32),
    /// The same now.
    pub now: (u32, u32),
    /// How likely it is to see so few passes if nothing changed.
    pub chance: f64,
    /// What that comes to.
    pub verdict: Verdict,
    /// Tasks that always passed and now never do, with at least three attempts each time.
    pub broken: Vec<String>,
    /// Tasks that are left out, because they changed or only one of the results has them.
    pub left_out: Vec<String>,
}

/// Compare results with earlier ones, variant by variant. When both have only one, their names do not matter.
pub fn compare(old: &Results, new: &Results) -> Vec<Compared> {
    let hashes = |r: &Results| r.tasks.iter().map(|t| (t.name.clone(), t.hash.clone())).collect::<BTreeMap<_, _>>();
    let (then, now) = (hashes(old), hashes(new));
    let single = old.variants.len() == 1 && new.variants.len() == 1;
    let counts = |r: &Results, variant: &str, task: &str| {
        let mine = r.attempts.iter().filter(|a| a.variant == variant && a.task == task && a.outcome.judged());
        mine.fold((0, 0), |(k, n), a| (k + u32::from(a.outcome == Outcome::Passed), n + 1))
    };
    new.variants
        .iter()
        .map(|v| {
            let before = if single { old.variants[0].name.clone() } else { v.name.clone() };
            let (mut a, mut b, mut broken, mut left_out) = ((0, 0), (0, 0), vec![], vec![]);
            for t in then.keys().chain(now.keys()).collect::<BTreeSet<_>>() {
                let (x, y) = (counts(old, &before, t), counts(new, &v.name, t));
                if then.get(t) != now.get(t) || x.1 == 0 || y.1 == 0 {
                    left_out.push(t.clone());
                    continue;
                }
                if x.0 == x.1 && y.0 == 0 && x.1 >= 3 && y.1 >= 3 {
                    broken.push(t.clone());
                }
                a = (a.0 + x.0, a.1 + x.1);
                b = (b.0 + y.0, b.1 + y.1);
            }
            let (chance, rate) = (chance(a, b), |(k, n): (u32, u32)| f64::from(k) / f64::from(n.max(1)));
            let verdict = if a.1 == 0 {
                Verdict::NotComparable
            } else if !broken.is_empty() || rate(b) < rate(a) && chance <= UNLIKELY + 1e-9 {
                Verdict::Worse
            } else if (rate(b) - rate(a)).abs() < 1e-9 {
                Verdict::Same
            } else if rate(b) < rate(a) {
                Verdict::Lower
            } else {
                Verdict::Higher
            };
            Compared { variant: v.name.clone(), before, then: a, now: b, chance, verdict, broken, left_out }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn few_attempts_say_little() {
        let near = |a: f64, b: f64| (a - b).abs() < 0.005;
        let (lo, hi) = interval(3, 3);
        assert!(near(lo, 0.44) && near(hi, 1.0), "{lo} {hi}");
        let (lo, hi) = interval(5, 10);
        assert!(near(lo, 0.237) && near(hi, 0.763), "{lo} {hi}");
        assert_eq!(interval(0, 0), (0.0, 1.0));
        // Known values of the test.
        assert!(near(chance((3, 3), (0, 3)), 0.05));
        assert!(near(chance((1, 1), (0, 1)), 0.5));
        assert!(near(chance((9, 10), (4, 10)), 0.0286));
        assert!(near(chance((2, 5), (2, 5)), 0.738));
        assert!(near(chance((0, 3), (3, 3)), 1.0));
    }

    #[test]
    fn a_median_has_a_spread() {
        assert_eq!(Spread::of(vec![4.0, 1.0, 2.0, 3.0]), Spread { median: 2.5, min: 1.0, max: 4.0 });
        assert_eq!(Spread::of(vec![]), Spread::default());
    }
}

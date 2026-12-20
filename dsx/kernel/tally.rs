//! Durations of one step that happens many times, said as one line per [`Tally::EVERY`] of them:
//! how many, the median, the 90th percentile, the longest and the sum. A line per occurrence
//! would cost the boot more than the steps it measures, as there are thousands of them.

use std::sync::Mutex;
use std::time::Duration;

/// The durations of one step, in microseconds, since the last line.
pub struct Tally {
    name: &'static str,
    taken: Mutex<Vec<u64>>,
}

impl Tally {
    /// How many durations each line covers.
    pub const EVERY: usize = 256;

    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            taken: Mutex::new(Vec::new()),
        }
    }

    /// Notes that the step took `took`, and says the line once it has [`Self::EVERY`].
    pub fn add(&self, took: Duration) {
        self.add_value(took.as_micros() as u64);
    }

    /// Notes a value that is no duration (a count), said in the same line's shape.
    pub fn add_value(&self, value: u64) {
        let full = {
            let mut taken = self.taken.lock().unwrap_or_else(|held| held.into_inner());
            taken.push(value);
            if taken.len() < Self::EVERY {
                return;
            }
            std::mem::take(&mut *taken)
        };
        eprintln!("{}", line(self.name, full));
    }
}

/// The line for `values` of the step `name`.
fn line(name: &str, mut values: Vec<u64>) -> String {
    values.sort_unstable();
    let n = values.len();
    let at = |part: usize| values[(n * part / 100).min(n - 1)];
    format!(
        "tally {name}: n={n} median {} p90 {} max {} sum {}",
        at(50),
        at(90),
        values[n - 1],
        values.iter().sum::<u64>()
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_line_gives_median_p90_max_and_sum() {
        let line = super::line("step us", (1..=10).collect());
        assert_eq!(line, "tally step us: n=10 median 6 p90 10 max 10 sum 55");
    }
}

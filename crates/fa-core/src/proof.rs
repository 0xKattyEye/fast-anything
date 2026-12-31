//! What comparing two versions of the code measures. No comparison counts without a control:
//! timing is read against the original timed against itself.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// A different return value.
    #[default]
    Result,
    /// A different exception, or one where there was none (or none where there was one).
    Exception,
    /// A different change to an argument or the receiver.
    Mutation,
    /// It reached outside for something the original never asked, or no longer makes a write the
    /// original made.
    Effects,
    Timeout,
    /// The process running the candidate died.
    Crash,
}

/// Repeated measurements of one side.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Samples {
    pub wall_s: Vec<f64>,
    pub cpu_s: Vec<f64>,
    pub peak_rss_bytes: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Standing {
    Faster,
    Slower,
    /// The difference is inside the noise.
    #[default]
    Same,
}

/// Original against candidate on one workload, runs interleaved so drift hits both alike.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AbResult {
    pub workload: String,
    pub base: Samples,
    pub candidate: Samples,
    /// The original timed against itself in the same session: what "no change" looks like here.
    pub control: Samples,
    /// Median original time over median candidate time: 2.0 means twice as fast.
    pub speedup: f64,
    /// 95% interval of `speedup`.
    pub ci_low: f64,
    pub ci_high: f64,
    /// How far two sets of runs of the same code differ on this machine, as a share (0.02 = 2%).
    pub noise: f64,
    /// Median candidate peak memory over median original peak memory.
    pub memory_ratio: Option<f64>,
    pub standing: Standing,
}

impl AbResult {
    /// The share of wall time saved: 0.5 for a 2x speedup, negative when slower.
    pub fn gain(&self) -> f64 {
        if self.speedup > 0.0 { 1.0 - 1.0 / self.speedup } else { 0.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gains_are_the_share_of_time_saved() {
        let ab = AbResult { speedup: 2.0, ..AbResult::default() };
        assert_eq!(ab.gain(), 0.5);
        assert!(AbResult { speedup: 0.8, ..AbResult::default() }.gain() < 0.0);
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Standing {
    Faster,
    Slower,
    /// The difference is inside the noise.
    #[default]
    Same,
}

#[cfg(test)]
mod tests {}

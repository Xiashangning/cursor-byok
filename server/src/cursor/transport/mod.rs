//! Owns request-ID-scoped Local output and the Official route marker.

mod handle;
mod inbox;
mod output;
mod registry;
mod remote_git;

pub use handle::{HiddenShellOutput, TransportHandle};
pub use inbox::{Insert, OrderedInbox};
pub use output::{OutputHub, OutputReceiver, PollReceiver};
pub use registry::{TransportRegistry, TransportRoute};
pub use remote_git::BidiRemoteGit;

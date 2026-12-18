//! Port of Chatry's EventEmitter bus (`egress.<platform>`).

use crate::umf::Envelope;
use tokio::sync::broadcast;

#[derive(Debug, Clone)]
pub enum BusMsg {
    Egress { target: String, envelope: Envelope },
}

pub type Bus = broadcast::Sender<BusMsg>;

/// Create a broadcast bus with capacity 1024.
#[must_use]
pub fn new_bus() -> Bus {
    broadcast::channel(1024).0
}

//! Port of Chatry's `BaseAdapter`: one async trait for every platform.
//!
//! Egress envelopes are validated before dispatch; Discord is the only live
//! ingress gateway today, Stoat/Fluxer use the HTTP shim for egress only.

use crate::bus::BusMsg;
use crate::error::Result;
use crate::umf::{validate_envelope, Envelope};
use std::sync::Arc;
use tokio::sync::broadcast;

pub mod discord;
pub mod http_shim;

pub use discord::DiscordAdapter;
pub use http_shim::HttpShimAdapter;

/// Port of `BaseAdapter` (start/stop/processEgress).
///
/// Methods take `&self` so one `Arc<A>` can serve the gateway task, the
/// egress loop and graceful shutdown at once.
#[expect(
    async_fn_in_trait,
    reason = "single-crate binary; Send-ness verified at spawn sites"
)]
pub trait Adapter: Send + Sync + 'static {
    fn platform_name(&self) -> &'static str;

    /// Connect and start listening (ingress). Skip quietly when unconfigured,
    /// mirroring Chatry's warn-and-skip on missing tokens.
    async fn start(&self) -> Result<()>;

    async fn stop(&self) -> Result<()>;

    /// Handle one validated egress envelope addressed to this platform.
    async fn process_egress(&self, envelope: &Envelope) -> Result<()>;
}

/// Per-adapter egress consumer: filters `Egress{target == platform}`,
/// re-validates (port of the `init` guard in `BaseAdapter`), and dispatches.
pub async fn egress_loop<A: Adapter>(adapter: Arc<A>, mut rx: broadcast::Receiver<BusMsg>) {
    loop {
        let msg = match rx.recv().await {
            Ok(m) => m,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(
                    "[{}] bus lagged, skipped {n} messages",
                    adapter.platform_name()
                );
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        };
        let crate::bus::BusMsg::Egress { target, envelope } = msg;
        if target != adapter.platform_name() {
            continue;
        }
        if !validate_envelope(&envelope) {
            tracing::error!(
                "[{}] invalid UMF envelope dropped on egress",
                adapter.platform_name()
            );
            continue;
        }
        if let Err(e) = adapter.process_egress(&envelope).await {
            tracing::error!("[{}] process_egress failed: {e}", adapter.platform_name());
        }
    }
}

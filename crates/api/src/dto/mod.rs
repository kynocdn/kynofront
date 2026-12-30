//! The data-transfer objects of the API.
//!
//! * [`write`] — the peer-block request bodies.
//! * [`views`] — the response shapes, with the credentials removed.

pub mod views;
pub mod write;

pub use views::{
    BadbotsSettingsView, DnsProviderView, InstanceView, PeerBlockView, ProviderStatusView,
    ProvidersView, SiteOriginAllowView, SiteProviderView, SiteRateLimitBotsView, SiteRateLimitView,
    TunView, TunnelNodeView,
};
pub use write::{PeerBlockBatchDto, PeerBlockDto};

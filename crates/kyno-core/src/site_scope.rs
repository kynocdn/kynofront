//! Site scope — the set of one site's own domain literals.
//!
//! The scope carries a *restricted* copy of the router's domain
//! index: only the selected site's own domain literals (exact FQDNs
//! and wildcard literals), each pointing at that site. A row belongs
//! to the site when its host resolves through the full router index —
//! the same [`site_of_host`] rule the router uses, including wildcard
//! longest-suffix precedence — so the request-time decision and the
//! query-time grouping can never drift.
//!
//! The restricted map is small (one entry per domain of one site) and
//! the `Arc<Site>` clones are cheap, which is what makes it safe to
//! hand across the `spawn_blocking` boundary. The full index is kept
//! only for the precedence lookup: a broader wildcard of this site must
//! not claim a host that another site's more specific wildcard owns.
//!
//! The type is **shared**: the referer log's `RefererSiteFilter` is a
//! type alias of it, so the two readers cannot grow two copies of the
//! same rule.

use std::collections::HashMap;
use std::sync::Arc;

use crate::index::site_of_host;
use crate::types::Site;

/// Scope a query to one site's configured domains.
#[derive(Clone, Debug, Default)]
pub struct SiteScope {
    /// The site's name. Kept for display and for the admin URL.
    pub site: String,
    /// Domain index restricted to the site's own domains.
    pub domains: HashMap<String, Arc<Site>>,
    /// The router's full index, used to resolve wildcard precedence.
    all: HashMap<String, Arc<Site>>,
}

impl SiteScope {
    /// Build the scope for `site` out of the router's domain index.
    ///
    /// A site with no configured domain yields an empty scope, which
    /// matches no row — the honest answer for "this site has no
    /// domains, so it received no traffic".
    pub fn from_index(site: &str, domain: &HashMap<String, Arc<Site>>) -> Self {
        let domains = domain
            .iter()
            .filter(|(_, s)| s.name == site)
            .map(|(d, s)| (d.clone(), s.clone()))
            .collect();
        Self {
            site: site.to_string(),
            domains,
            all: domain.clone(),
        }
    }

    /// Does `host` belong to this site?
    pub fn matches(&self, host: &str) -> bool {
        site_of_host(&self.all, host).is_some_and(|site| site.name == self.site)
    }
}

#[cfg(test)]
mod tests;

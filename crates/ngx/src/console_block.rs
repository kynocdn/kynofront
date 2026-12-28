//! The block reporter — the node tells the KynoCDN Console what it
//! blocked (issue #437).
//!
//! A gateway rejects clients with its per-site rate limiter, and the
//! record of those rejections lives only in that process's memory. In a
//! fleet — several gateways managed by one KynoCDN Console — an attacker
//! who trips the limit of a site on one node is free to send the same
//! traffic to the next one, which knows nothing about it.
//!
//! This module closes half of that loop: the node **reports** the
//! clients its limiter blocked, and the console turns the reports into
//! the peer blocks the other nodes enforce (see
//! `docs/design/peer-blocks.md`).
//!
//! ## What the report carries
//!
//! The **per-site** rejection record, not the merged cross-site view:
//! the evidence behind a block is a per-site event, and a report that
//! named the site that rejected the client *last* would blame the
//! wrong site.
//!
//! ## The rules
//!
//! * **Once per episode.** A client rejected five hundred times in one
//!   episode is reported **once**; a client whose row aged out and was
//!   created again is a new episode and is reported again.
//! * **Only locally-produced blocks.** A block enforced because a peer
//!   said so is never reported back — it would be dispatched again,
//!   and the fleet would keep re-blocking a client it has already
//!   blocked.
//! * **The channel's credentials.** The report carries the node key as
//!   the bearer credential, the timestamp and the nonce — exactly the
//!   three headers every other request on the channel carries. It
//!   carries no access token and no hostname: the bearer credential
//!   *is* the node's identity.
//!
//! ## What never happens here
//!
//! A console that is down, refuses the report or answers with an
//! error changes nothing about the gateway's forwarding (invariant 6).
//! The reporter is a background concern: it never touches the request
//! path, and it never holds a lock the request path needs.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use api::client::NodeClient;
use pangolin_core::ratelimit::BlockedRecord;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::console_client::{Backoff, endpoint};
use crate::runtime::{Service, ServiceContext};

/// The endpoint the node reports to, relative to the console API base.
pub const BLOCK_REPORT_PATH: &str = "rate_limit/blocks";

/// How often the reporter looks for clients it has not reported.
const REPORT_TICK: Duration = Duration::from_secs(5);

/// How many entries one report carries.
///
/// A site under attack would otherwise bury the console in requests:
/// the report is one **batch** per episode, not one request per
/// rejection. The rest of the entries wait for the next tick.
const MAX_REPORT_ENTRIES: usize = 200;

/// How long one report request may take.
const REPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// The body of a block report.
#[derive(Debug, Clone, Serialize)]
pub struct BlockReport {
    /// The clients the local limiter blocked.
    pub blocks: Vec<BlockReportEntry>,
}

/// One rejected client of one site.
#[derive(Debug, Clone, Serialize)]
pub struct BlockReportEntry {
    /// The client address.
    pub ip: String,
    /// The site whose limiter rejected the client.
    pub site: String,
    /// The verdict of the most recent rejection: `429` over a limit,
    /// `403` a blacklist rule matched.
    pub status: u16,
    /// How many `403` answers the site gave that client.
    pub rule_blocks: u64,
    /// How many `429` answers the site gave that client.
    pub throttled: u64,
    /// The moment of the site's first rejection of that client.
    pub first_blocked_at: chrono::DateTime<chrono::Utc>,
    /// The client's country, as the provider reported it.
    pub country: Option<String>,
    /// The client's region, as the provider reported it.
    pub region: Option<String>,
    /// The registry id of the verified known bot the client was
    /// identified as.
    pub bot_name: Option<String>,
    /// The user agent of the most recent rejection that carried one.
    pub user_agent: Option<String>,
}

/// The settings the reporter needs to dial.
#[derive(Debug, Clone)]
struct ReportTarget {
    /// The node key — the reporter's identity on the channel.
    node_key: String,
    /// The console API base address.
    console_api: String,
}

/// Why a report could not be sent.
enum Failure {
    /// The console will never take a report: it does not implement the
    /// endpoint, or it refuses the node's credentials. The reporter
    /// stops and says so once.
    Permanent(anyhow::Error),
    /// The console refused **this** report.
    ///
    /// The batch is **not** marked as reported: a console that rejects
    /// a body today may accept it after an upgrade, and the evidence
    /// of the episode must not be lost in the meantime. The reporter
    /// waits and offers the batch again.
    Refused(anyhow::Error),
    /// The report could not be sent. It is retried after a backoff.
    Transient(anyhow::Error),
}

/// The episodes the reporter has already reported.
///
/// The key is the site and the client address; the value is the
/// identity of the episode — the moment the blocked-clients row was
/// created. A row that is created again (after it aged out) carries a
/// new identity, and the client is reported once more: **once per
/// episode**, not once per rejection.
type Reported = HashMap<(String, IpAddr), Instant>;

/// The gateway's service that reports the blocked clients to the
/// KynoCDN Console.
pub struct ConsoleBlockService {
    app: Arc<pangolin_core::App>,
    http: reqwest::Client,
}

impl ConsoleBlockService {
    /// Build the service.
    pub fn new(app: Arc<pangolin_core::App>) -> anyhow::Result<Self> {
        let http = crate::http_client::build_request_client(REPORT_TIMEOUT)?;
        Ok(Self { app, http })
    }

    /// Run the reporter until the shutdown is cancelled.
    async fn run_reporter(&self, shutdown: CancellationToken) {
        let mut backoff = Backoff::default();
        let mut reported: Reported = Reported::new();
        // The node key the reporter stopped on. None means the
        // reporter is running. A permanent refusal is permanent **for
        // that credential**: a rotated node key is a new credential,
        // and the reporter tries again with it.
        let mut stopped: Option<String> = None;
        let mut ticker = tokio::time::interval(REPORT_TICK);
        // A tick that was missed must not fire a burst of reports
        // when the task wakes up again.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {}
            }
            // The settings are read every tick: the operator can fix
            // the console's address or rotate the node key while the
            // gateway runs, and the reporter picks the change up on
            // the next tick.
            let Some(target) = self.target().await else {
                // The node is not managed by the console: it never
                // dials (the console has no fleet to share the report
                // with).
                continue;
            };
            if stopped.as_deref() == Some(target.node_key.as_str()) {
                // The console refused this credential, and it will
                // refuse the same credential again.
                continue;
            }
            match self.report_once(&target, &mut reported).await {
                Ok(()) => backoff.reset(),
                Err(Failure::Permanent(e)) => {
                    // The console does not implement the endpoint, or
                    // it refuses the node's credentials. Neither will
                    // change on its own: the reporter stops and says
                    // so **once**, and the node keeps serving.
                    log::warn!("console: the block report is refused — the reporter stops: {e}");
                    stopped = Some(target.node_key.clone());
                }
                Err(Failure::Refused(e)) => {
                    // The console refused **this** batch. The refusal
                    // is about the batch, not about the endpoint, so
                    // the reporter goes on — and the batch is not
                    // marked as reported, so the evidence survives a
                    // console that is upgraded later.
                    log::warn!("console: a block report was refused: {e}");
                    if wait(&shutdown, backoff.next()).await {
                        break;
                    }
                }
                Err(Failure::Transient(e)) => {
                    log::warn!("console: a block report could not be sent: {e}");
                    if wait(&shutdown, backoff.next()).await {
                        break;
                    }
                }
            }
        }
    }

    /// One tick: collect the records and send them.
    async fn report_once(
        &self,
        target: &ReportTarget,
        reported: &mut Reported,
    ) -> Result<(), Failure> {
        let records = self.app.rate_limiter.local_blocked_records();
        // The episodes the node knows about right now. A record that
        // is gone has ended its episode, and a client rejected again
        // afterwards is reported once more.
        let live: std::collections::HashSet<(String, IpAddr)> = records
            .iter()
            .map(|record| (record.site.clone(), record.ip))
            .collect();
        reported.retain(|key, _| live.contains(key));

        let pending: Vec<&BlockedRecord> = records
            .iter()
            .filter(|record| {
                reported
                    .get(&(record.site.clone(), record.ip))
                    .is_none_or(|episode| *episode != record.episode)
            })
            .collect();
        if pending.is_empty() {
            return Ok(());
        }

        let batch: Vec<&BlockedRecord> = pending.into_iter().take(MAX_REPORT_ENTRIES).collect();
        let report = BlockReport {
            blocks: batch.iter().map(|record| entry_of(record)).collect(),
        };

        // A refused batch is **not** marked as reported: the
        // evidence of the episode survives, and the reporter offers
        // it again after the backoff.
        self.post(target, &report).await?;

        // The batch is reported: the episodes are remembered, and the
        // next rejection of the same client is not reported again.
        for record in &batch {
            reported.insert((record.site.clone(), record.ip), record.episode);
        }
        Ok(())
    }

    /// The settings the reporter dials with.
    ///
    /// `None` when the console does not manage this node: the
    /// reporter never dials then — it has no node key, or the console
    /// switch is off.
    async fn target(&self) -> Option<ReportTarget> {
        let row = self
            .app
            .with_db_or(|db| pangolin_core::db::get_api_config(db).unwrap_or(None))
            .await?;
        if !row.console_enabled {
            return None;
        }
        let node_key = row.node_key.trim().to_string();
        if node_key.is_empty() {
            return None;
        }
        Some(ReportTarget {
            node_key,
            console_api: row.effective_console_api().to_string(),
        })
    }

    /// Post one report to the console.
    async fn post(&self, target: &ReportTarget, report: &BlockReport) -> Result<(), Failure> {
        // A **local** misconfiguration is not a refusal of the
        // endpoint: the operator can fix the console's address or the
        // node key while the gateway runs, and the reporter picks the
        // fix up on the next tick. It is therefore transient, not
        // permanent.
        let endpoint = endpoint(&target.console_api, BLOCK_REPORT_PATH).map_err(|e| {
            Failure::Transient(anyhow::anyhow!("the console API is not usable: {e}"))
        })?;
        let body = serde_json::to_vec(report)
            .map_err(|e| Failure::Permanent(anyhow::anyhow!("the report is not JSON: {e}")))?;
        let client = NodeClient::new(target.node_key.clone())
            .map_err(|e| Failure::Transient(anyhow::anyhow!("the node key is not usable: {e}")))?;
        let request = client.post(&endpoint.target, &body);

        // The report carries the three credentials and nothing else:
        // the access token belongs to the connect request, and the
        // hostname is not a credential at all (issue #366).
        let mut builder = self
            .http
            .post(endpoint.url.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
        for (name, value) in request.headers.iter() {
            builder = builder.header(name, value);
        }
        let response = builder.send().await.map_err(|e| {
            Failure::Transient(anyhow::anyhow!(
                "the block report to {} failed: {e}",
                endpoint.url
            ))
        })?;
        classify(response.status())
    }
}

/// Wait for the delay, or until the shutdown is cancelled.
///
/// true when the shutdown fired — the caller stops.
async fn wait(shutdown: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        _ = shutdown.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

/// What the node does with the console's answer to a report.
///
/// * `2xx` — the report was taken.
/// * `404` and `405` — the console does not implement the endpoint.
///   The reporter stops: it will never be taken.
/// * `401` and `403` — the credentials are refused. The reporter
///   stops for the same reason.
/// * `408`, `429` and `5xx` — try again after a backoff.
/// * any other `4xx` — the console refused **this** batch. It is
///   dropped; the reporter goes on.
fn classify(status: reqwest::StatusCode) -> Result<(), Failure> {
    if status.is_success() {
        return Ok(());
    }
    let message = anyhow::anyhow!("the console refused the block report: {status}");
    if status == reqwest::StatusCode::NOT_FOUND
        || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
        || status == reqwest::StatusCode::UNAUTHORIZED
        || status == reqwest::StatusCode::FORBIDDEN
    {
        return Err(Failure::Permanent(message));
    }
    if status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        return Err(Failure::Transient(message));
    }
    Err(Failure::Refused(message))
}

/// The report entry of one blocked record.
fn entry_of(record: &BlockedRecord) -> BlockReportEntry {
    BlockReportEntry {
        ip: record.ip.to_string(),
        site: record.site.clone(),
        status: record.status,
        rule_blocks: record.rule_blocks,
        throttled: record.throttled,
        first_blocked_at: record.first_blocked_at,
        country: record.country.clone(),
        region: record.region.clone(),
        bot_name: record.bot_name.clone(),
        user_agent: record.user_agent.clone(),
    }
}

#[cfg(test)]
mod tests;

#[async_trait::async_trait]
impl Service for ConsoleBlockService {
    fn name(&self) -> &'static str {
        "pangolin-console-block"
    }

    async fn run(&self, ctx: ServiceContext) -> anyhow::Result<()> {
        self.run_reporter(ctx.shutdown).await;
        Ok(())
    }
}

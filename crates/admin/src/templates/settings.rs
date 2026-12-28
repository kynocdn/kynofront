//! Settings page template — `/settings`.
//!
//! Single-page form for the `system_config` singleton
//! (fix-client-ip + issue #115 + issue #122). Renders the current
//! provider, the gateway-header switch, the first-level header keys,
//! the global origin-guard default and the state of every provider's
//! published range list, and re-renders with an inline error message
//! if the POST handler rejects the operator's input. CSRF is enforced
//! globally in `lib.rs`.

use askama::Template;

use crate::i18n::Lang;
use pangolin_core::ChannelState;

use crate::routes::provider::ProviderRangeStatus;

/// One provider of the registry, as the settings page shows it.
///
/// The list is built from `pangolin_core::provider::ProviderKey::all`
/// — a provider added to the registry appears here without touching
/// the template.
#[derive(Debug, Clone)]
pub struct ProviderOption {
    /// The registry key (the value the form posts).
    pub key: &'static str,
    /// The display label.
    pub label: String,
    /// The explanation shown under the label.
    pub description: String,
}

/// `/settings` page — operator-facing editor for the system_config
/// singleton (fix-client-ip).
///
/// The page carries four panels — the gateway settings, the log
/// settings, the IP reputation settings and the KynoCDN Console
/// channel's — and shows one of them at a time (issue #364, issue
/// #424). The tab is a **link** (`/settings?tab=…`), not a client-side
/// switch, so a deep link, a refresh and the back button all work
/// without any JavaScript.
#[derive(Template)]
#[template(path = "pages/settings/edit.html")]
pub struct SettingsTemplate<'a> {
    /// The registry key of the selected provider.
    pub provider: &'a str,
    /// Every provider of the registry — the radio group is built from
    /// this list.
    pub providers: Vec<ProviderOption>,
    /// Master switch for the four `P-*` gateway headers. When
    /// unchecked the headers are not added to forwarded requests —
    /// their names are still stripped, so a client can never
    /// impersonate them.
    pub pgl_headers_enabled: bool,
    /// The first-level header carrying the visitor's IP. Empty when
    /// not configured.
    pub client_ip_header: &'a str,
    /// The first-level header carrying the country code. Empty when
    /// not configured.
    pub client_country_header: &'a str,
    /// The first-level header carrying the region code. Empty when
    /// not configured.
    pub client_region_header: &'a str,
    /// The global default of the origin guard: whether a site that
    /// does not override it refuses requests whose TCP peer is
    /// outside its allowlist.
    pub origin_guard_enabled: bool,
    /// The state of every provider's published range list.
    pub provider_ranges: Vec<ProviderRangeStatus>,
    /// The total number of origin-guard rejections, across every
    /// provider.
    pub guard_rejections: u64,
    /// RFC-3339 timestamp of the last successful update. Shown as
    /// a small "Last updated" line under the form so operators can
    /// tell at a glance how stale the config is.
    pub updated_at: String,
    /// The node's own version of the global configuration (issue
    /// #273).
    pub revision: i64,
    /// The version the KynoCDN Console last pushed. The two differ once
    /// something changed the configuration locally.
    pub synced_revision: i64,
    /// The log-retention settings (issue #406, issue #424).
    ///
    /// The five values live on the `system_config` row. They have a
    /// panel of their own — the log settings tab — because the
    /// settings page had no entry point that says "logs" (issue #424).
    pub log_retention: LogRetentionView,
    /// The IP reputation settings (issue #141).
    ///
    /// The settings live in the database, not in `ngx.yml` — the only
    /// credential they carry is a provider API key.
    pub badbots: BadbotsSettingsView,
    /// The KynoCDN Console API's connection settings (issue #185).
    pub dashboard: ConsoleApiView,
    /// The KynoCDN Console channel's connection status (issue #368).
    ///
    /// The status block is a fragment of its own — the panel polls it
    /// — so it is rendered from a view of its own and not from the
    /// settings view.
    pub console_status: ConsoleStatusView,
    /// The tab the page shows: `"gateway"`, `"logs"`,
    /// `"reputation"` or `"dashboard"`.
    ///
    /// The value is decided on the server — the tab bar is a set of
    /// links, so the page that comes back is the one the operator
    /// asked for.
    pub active_tab: &'a str,
    /// `Some(msg)` when the **gateway** panel is re-rendered after a
    /// failed POST; `None` on the initial GET and on a successful
    /// POST (which 302s back to this URL).
    pub error: Option<&'a str>,
    /// The error of the **log** panel, when its own form was
    /// rejected (issue #424).
    pub logs_error: Option<&'a str>,
    /// The error of the **IP reputation** panel, when its own form
    /// was rejected. A page with three forms needs one slot per
    /// form, or the message ends up in a panel the operator did not
    /// submit.
    pub badbots_error: Option<&'a str>,
    /// The error of the **KynoCDN Console** panel, when its own form was
    /// rejected.
    pub dashboard_error: Option<&'a str>,
    /// Active-nav tag, always `"settings"`.
    pub active_nav: &'a str,
    /// The interface language this page is rendered in.
    pub lang: Lang,
}

/// The log-retention settings as the settings page renders them
/// (issue #406, issue #424).
///
/// The four retentions are counted in days and the cleanup interval
/// in seconds — the unit the row stores them in.
#[derive(Clone, Debug)]
pub struct LogRetentionView {
    /// How many days of access-log files are kept.
    pub access_retention_days: u32,
    /// How many days of bot-log files are kept.
    pub bot_retention_days: u32,
    /// How many days of referer-log files are kept.
    pub referer_retention_days: u32,
    /// How many days of rolled process-log files are kept.
    ///
    /// The process log is the gateway's own log file (`log.file`),
    /// not one of the three JSONL streams — it is rolled daily and
    /// cleaned by the same worker (issue #424).
    pub process_retention_days: u32,
    /// How often the cleanup worker sweeps the directories, in
    /// seconds.
    pub cleanup_interval_secs: u64,
    /// The largest retention the form accepts, in days.
    ///
    /// The bound lives in the parser
    /// (`MAX_RETENTION_DAYS`); the template takes it from here so
    /// that the form and the server share one number.
    pub max_retention_days: u32,
    /// The three directories the retention applies to.
    pub dirs: LogDirsView,
    /// The process log's own file (`log.file`), when the operator
    /// configured one.
    ///
    /// `None` means "stderr only": there is no file to roll and
    /// nothing to delete (issue #424).
    pub process_path: Option<String>,
}

/// The three log directories, as the card names them.
///
/// The paths come from the YAML configuration — the card shows them
/// read-only, because the operator cannot move a log directory from
/// the settings page.
#[derive(Clone, Debug)]
pub struct LogDirsView {
    /// The access log's directory.
    pub access: String,
    /// The bot log's directory.
    pub bot: String,
    /// The referer log's directory.
    pub referer: String,
}

/// The IP reputation settings as the settings page renders them.
///
/// The API keys **are** part of this view: the form shows the stored
/// key in a masked field the operator can reveal, so a key that was
/// pasted into the wrong field can be read back instead of being
/// retyped from the provider's console.
///
/// The masking is a **display** concern — the field carries the true
/// value and submits the true value.
#[derive(Clone)]
pub struct BadbotsSettingsView {
    /// Whether the reputation check runs.
    pub enabled: bool,
    /// The evidence policy — `"strict"` or `"lenient"`.
    pub evidence_policy: &'static str,
    /// The stored AbuseIPDB key, in cleartext — the field masks it.
    ///
    /// `None` when the row carries no key: the field is then empty and
    /// the placeholder says "not configured".
    pub abuseipdb_api_key: Option<String>,
    /// The stored CrowdSec key, in cleartext — the field masks it.
    ///
    /// `None` when the row carries no key.
    pub crowdsec_api_key: Option<String>,
    /// RFC-3339 timestamp of the last successful update.
    pub updated_at: String,
    /// The node's own version of the reputation configuration
    /// (issue #273).
    pub revision: i64,
    /// The version the KynoCDN Console last pushed. The two differ once
    /// something changed the configuration locally.
    pub synced_revision: i64,
}

impl BadbotsSettingsView {
    /// The AbuseIPDB key as the field shows it — empty when the row
    /// carries none.
    pub fn abuseipdb_key(&self) -> &str {
        self.abuseipdb_api_key.as_deref().unwrap_or_default()
    }

    /// The CrowdSec key as the field shows it — empty when the row
    /// carries none.
    pub fn crowdsec_key(&self) -> &str {
        self.crowdsec_api_key.as_deref().unwrap_or_default()
    }
}

/// The view without the credentials.
///
/// The keys are in cleartext in this view, so a `{:?}` must not put
/// either of them into a log line: every field but the two keys is
/// printed, and the keys are reported as present or not.
impl std::fmt::Debug for BadbotsSettingsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BadbotsSettingsView")
            .field("enabled", &self.enabled)
            .field("evidence_policy", &self.evidence_policy)
            .field(
                "abuseipdb_api_key",
                &self.abuseipdb_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "crowdsec_api_key",
                &self.crowdsec_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field("updated_at", &self.updated_at)
            .field("revision", &self.revision)
            .field("synced_revision", &self.synced_revision)
            .finish()
    }
}

/// The KynoCDN Console settings as the settings page renders them
/// (issue #185, reworked by issue #262, reworked again by issue #364,
/// issue #366, issue #368 and issue #423).
///
/// The credentials are rendered **in cleartext**: the operator has to
/// be able to read the node key the gateway generated and the access
/// token the console handed them. The page that carries them is
/// served with `Cache-Control: no-store`.
#[derive(Clone)]
pub struct ConsoleApiView {
    /// The id this node is known by in the console: the machine's
    /// hostname, read at runtime.
    pub node_id: String,
    /// The KynoCDN Console API base address, as the operator
    /// configured it.
    ///
    /// The field is **never empty** (issue #423, R5): the stored
    /// address, or the built-in default when the row carries none —
    /// a row edited by hand may still be empty.
    pub console_api: String,
    /// The node key, in cleartext — the node's own credential on the
    /// channel.
    ///
    /// It is shown as **text**, not as a field: the operator cannot
    /// type a key any more (issue #368) — the gateway generates it,
    /// and the operator may only rotate it.
    pub node_key: String,
    /// Whether a node key is configured.
    pub has_node_key: bool,
    /// The organisation's access token, in cleartext — the enrolment
    /// token the KynoCDN Console issued.
    pub access_token: String,
    /// Whether the operator may rotate the node key.
    ///
    /// A rotation without an access token would lock the node out of
    /// its own channel: the console cannot enrol the new key, and
    /// the old one is gone from the database (issue #368).
    pub can_rotate: bool,
    /// Whether the KynoCDN Console is enabled for this node
    /// (issue #423).
    ///
    /// A node the console manages dials it and runs the commands it
    /// receives; a node the console does not manage dials nobody.
    pub console_enabled: bool,
    /// Whether the address in force puts the channel on the wire in
    /// clear text — a plain-HTTP address that leaves the machine.
    ///
    /// The protocol does not forbid such an address (issue #366), but
    /// the operator has to be told: the credentials **and** the command
    /// stream travel in clear text there.
    pub plaintext_remote: bool,
    /// The notice of the last action, if any — the text the panel
    /// shows.
    ///
    /// The admin UI has no flash mechanism (issue #368): the success
    /// of a save, a rotation or a manual reconnect travels in the
    /// query string of the redirect, and the panel reads it back.
    pub notice: Option<String>,
}

/// The view without the credentials.
///
/// The node key and the access token are in cleartext in this view, so
/// a `{:?}` must not put either of them into a log line: every field
/// but the two credentials is printed, and the credentials are
/// reported as present or not.
impl std::fmt::Debug for ConsoleApiView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleApiView")
            .field("node_id", &self.node_id)
            .field("console_api", &self.console_api)
            .field("node_key", &"<redacted>")
            .field("has_node_key", &self.has_node_key)
            .field("access_token", &"<redacted>")
            .field("can_rotate", &self.can_rotate)
            .field("plaintext_remote", &self.plaintext_remote)
            .field("notice", &self.notice)
            .finish()
    }
}

/// The KynoCDN Console channel's connection status, as the status block
/// shows it (issue #368).
///
/// The block is polled by htmx: the operator must not have to reload
/// the page to see the channel come up. The same view is rendered
/// into the page and served as the polled fragment.
#[derive(Clone, Debug)]
pub struct ConsoleStatusView {
    /// Where the channel is: offline, connecting or online.
    pub state: ChannelState,
    /// When the last successful handshake happened. Empty when there
    /// was none yet.
    pub last_handshake_at: String,
    /// The last error the channel ran into. Empty when there was
    /// none.
    pub last_error: String,
    /// Whether the channel has anything to dial with at all.
    ///
    /// Without a credential the node does not dial: the block says so
    /// instead of showing a channel that is merely down.
    pub configured: bool,
}

impl ConsoleStatusView {
    /// Whether the channel holds a verified subscription.
    pub fn is_online(&self) -> bool {
        self.state.is_online()
    }

    /// Whether the channel is dialing.
    pub fn is_connecting(&self) -> bool {
        self.state == ChannelState::Connecting
    }
}

/// The connection status block — the fragment the panel polls.
///
/// The template is rendered twice: into the settings page and on its
/// own, for the poll. The fields are named the way the settings page
/// names them, so the page can `{% include %}` the fragment.
#[derive(Template)]
#[template(path = "views/settings/_console_status.html")]
pub struct ConsoleStatusTemplate {
    /// The status, as the block shows it.
    pub console_status: ConsoleStatusView,
    /// The interface language this block is rendered in.
    pub lang: Lang,
}

//! The certificate providers — the node's two certificate paths (issue
//! #371, renamed by issue #423).
//!
//! Both paths share one ACME engine; they differ in **who decides
//! whether a certificate is issued**:
//!
//! * [`LocalCertProvider`] — the node the console does not manage. It
//!   decides itself and issues from its own DNS credentials. It never
//!   talks to the console.
//! * [`ConsoleCertProvider`] — the node the console manages. It asks
//!   the console for a **permit** before every issuance, publishes the
//!   result to the console's central store, and installs the
//!   certificates the console hands down.
//!
//! The **trigger** is the node's own renewal loop on both paths: the
//! node knows its renewal window and the console must not guess it.
//!
//! The installation logic is shared: the material is validated, the
//! blob is written atomically, the row is upserted with
//! `source = 'central'`, the parsed-certificate cache is invalidated
//! and the link cache is relinked — in that order, so a handshake
//! never sees a half-installed certificate.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kyno_core::cert_provider::{CertError, CertInstall, CertProvider, CertView, EnsureOutcome};
use kyno_core::{App, CertErrorClass, CertStatus, create_dir_0750_async};
use openssl::pkey::{Id, PKey};
use openssl::x509::X509;
use tokio::io::AsyncWriteExt;

use crate::acme::AcmeState;
use crate::console_cert::{ConsoleCert, HeldMaterial, NOT_ISSUER_DELAY_SECS};

/// Refuse a domain that is not filename-safe.
///
/// The provider joins the domain onto `acme.cert_dir`; the router also
/// decodes a path segment after splitting it, so a traversal string can
/// arrive here intact. Refusing it before any file is touched keeps the
/// sink safe even when a caller forgets to validate.
fn require_filename_safe_domain(domain: &str) -> Result<(), CertError> {
    if kyno_core::is_filename_safe_domain(domain) {
        Ok(())
    } else {
        Err(CertError::Invalid(format!(
            "'{domain}' is not a filename-safe domain"
        )))
    }
}

/// The blob file name of a certificate, by its key type.
///
/// The ECDSA blob is the plain name and the RSA blob carries the
/// `+rsa` suffix — the convention the TLS layer already follows when
/// it looks a certificate up on disk. Callers refuse a non-filename-safe
/// domain first, so the result is one normal path component.
fn blob_filename(domain: &str, key_type: Id) -> String {
    debug_assert!(
        kyno_core::is_filename_safe_domain(domain),
        "blob_filename called with a non-filename-safe domain: {domain:?}"
    );
    match key_type {
        Id::RSA => format!("{domain}+rsa"),
        _ => domain.to_string(),
    }
}

/// The SAN names of a leaf certificate.
///
/// Only the DNS names count: an IP or an e-mail SAN does not map onto
/// a domain of this gateway.
fn sans_of(leaf: &X509) -> Vec<String> {
    leaf.subject_alt_names()
        .iter()
        .flatten()
        .filter_map(|name| name.dnsname().map(|dns| dns.to_string()))
        .collect()
}

/// The Unix timestamp of an ASN.1 time.
fn asn1_unix(time: &openssl::asn1::Asn1TimeRef) -> Option<i64> {
    let epoch = openssl::asn1::Asn1Time::from_unix(0).ok()?;
    let diff = epoch.diff(time).ok()?;
    Some(diff.days as i64 * 86_400 + diff.secs as i64)
}

/// Validate the material a KynoDash handed down.
///
/// Four things have to hold, and each of them is a reason to refuse
/// the material rather than to store it:
///
/// 1. the blob parses — a private key and at least one certificate;
/// 2. the private key belongs to the leaf certificate;
/// 3. the leaf's SANs cover the name the certificate is filed under;
/// 4. the certificate has not expired.
fn validate_blob(
    blob: &str,
    domain: &str,
) -> Result<(PKey<openssl::pkey::Private>, X509, Vec<String>), CertError> {
    let (key_pem, cert_pems) = crate::tls::split_blob(blob)
        .map_err(|e| CertError::Invalid(format!("the certificate does not parse: {e}")))?;
    let key = PKey::private_key_from_pem(key_pem.as_bytes())
        .map_err(|e| CertError::Invalid(format!("the private key does not parse: {e}")))?;
    let leaf_pem = cert_pems
        .first()
        .ok_or_else(|| CertError::Invalid("the blob carries no certificate".to_string()))?;
    let leaf = X509::from_pem(leaf_pem.as_bytes())
        .map_err(|e| CertError::Invalid(format!("the leaf certificate does not parse: {e}")))?;

    // The key has to belong to the leaf: a blob that pairs a key with
    // somebody else's certificate cannot serve.
    let leaf_key = leaf
        .public_key()
        .map_err(|e| CertError::Invalid(format!("the leaf's public key does not parse: {e}")))?;
    if !key.public_eq(&leaf_key) {
        return Err(CertError::Invalid(
            "the private key does not belong to the leaf certificate".to_string(),
        ));
    }

    let sans = sans_of(&leaf);
    if !kyno_core::cert_provider::covers(&sans, domain) {
        return Err(CertError::Invalid(format!(
            "the certificate does not cover '{domain}' — it covers {sans:?}"
        )));
    }

    let not_after = asn1_unix(leaf.not_after()).ok_or_else(|| {
        CertError::Invalid("the leaf certificate carries an invalid expiry".to_string())
    })?;
    let now = chrono::Utc::now().timestamp();
    if not_after <= now {
        return Err(CertError::Invalid(format!(
            "the certificate expired at {}",
            chrono::DateTime::from_timestamp(not_after, 0)
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| not_after.to_string())
        )));
    }

    Ok((key, leaf, sans))
}

/// Install a certificate blob the KynoDash handed down.
///
/// The installation **overwrites** the certificate the node holds: one
/// fleet, one certificate. A material that fails the validation
/// changes nothing at all — no blob, no row, no cache invalidation.
pub async fn install_blob(
    app: &Arc<App>,
    parsed_certs: &Arc<crate::cert_cache::ParsedCertCache>,
    domain: &str,
    blob: &str,
) -> Result<CertView, CertError> {
    require_filename_safe_domain(domain)?;
    let (key, leaf, sans) = validate_blob(blob, domain)?;

    let cert_dir = app.cert_manager.cert_dir.clone();
    // The directory exists in production (the process creates it at
    // startup) — but a node whose directory was removed by hand must
    // not fail the installation for that.
    if let Err(e) = create_dir_0750_async(&cert_dir).await {
        return Err(CertError::Storage(format!(
            "the certificate directory could not be created: {e}"
        )));
    }
    let filename = blob_filename(domain, key.id());
    let path = cert_dir.join(&filename);
    // The other spelling of the same certificate is removed: a
    // certificate's primary domain has exactly one blob.
    let other = cert_dir.join(blob_filename(
        domain,
        if key.id() == Id::RSA { Id::EC } else { Id::RSA },
    ));

    // The write is atomic: the blob is written under a fresh temporary
    // name in the same directory and renamed over the target, so a
    // handshake never reads a half-written file. A fresh name (pid +
    // counter) ensures a `.tmp` left by an earlier crashed install is
    // never truncated and renamed into service; the temp this run
    // creates is born 0600 (issue #482).
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = cert_dir.join(format!(".{filename}.{}.{seq}.tmp", std::process::id()));
        match options.open(&candidate).await {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(CertError::Storage(format!(
                    "the blob could not be written: {e}"
                )));
            }
        }
    };
    file.write_all(blob.as_bytes())
        .await
        .map_err(|e| CertError::Storage(format!("the blob could not be written: {e}")))?;
    file.flush()
        .await
        .map_err(|e| CertError::Storage(format!("the blob could not be written: {e}")))?;
    drop(file);
    tokio::fs::rename(&tmp, &path)
        .await
        .map_err(|e| CertError::Storage(format!("the blob could not be installed: {e}")))?;
    if other != path {
        let _ = tokio::fs::remove_file(&other).await;
    }

    let not_before = asn1_unix(leaf.not_before()).ok_or_else(|| {
        CertError::Invalid("the leaf certificate carries an invalid issuance date".to_string())
    })?;
    let not_before = chrono::DateTime::from_timestamp(not_before, 0).ok_or_else(|| {
        CertError::Invalid("the leaf certificate carries an invalid issuance date".to_string())
    })?;
    let not_after = asn1_unix(leaf.not_after()).ok_or_else(|| {
        CertError::Invalid("the leaf certificate carries an invalid expiry".to_string())
    })?;
    let not_after = chrono::DateTime::from_timestamp(not_after, 0).ok_or_else(|| {
        CertError::Invalid("the leaf certificate carries an invalid expiry".to_string())
    })?;

    let row = kyno_core::Cert {
        domain: domain.to_string(),
        cert_file: path.to_string_lossy().into_owned(),
        key_file: path.to_string_lossy().into_owned(),
        expires_at: Some(not_after),
        created_at: not_before,
        sans: sans.clone(),
        // The blob came from the KynoDash's central store.
        source: "central".to_string(),
        acme_dns_provider: None,
        acme_account_id: None,
        issued_at: not_before.timestamp(),
        status: CertStatus::Issued,
        started_at: None,
        last_error: None,
        next_retry_at: None,
        error_class: None,
        attempt_count: 0,
        order_url: None,
    };

    {
        // The write and the relink belong to one connection: the row
        // has to be there before the links are derived from it.
        let cert_links = app.cert_links.clone();
        let row_for_db = row.clone();
        let domain_for_relink = domain.to_string();
        app.with_db_res(move |conn| {
            kyno_core::db::upsert_cert(conn, &row_for_db)?;
            if let Err(e) = cert_links.relink_for_cert(conn, &domain_for_relink) {
                log::warn!("cert_links: relink for {domain_for_relink} failed: {e}");
            }
            Ok(())
        })
        .await
        .map_err(|e| {
            CertError::Storage(format!("the certificate row could not be written: {e}"))
        })?;
    }

    // The cached parse of the old blob is worthless from now on: the
    // next handshake parses the new one.
    parsed_certs.invalidate(domain);
    parsed_certs.invalidate_blob(&filename);

    Ok(CertView::of(&row, Some(blob.as_bytes())))
}

/// Withdraw a certificate.
///
/// Idempotent: withdrawing a certificate the node does not hold is not
/// an error.
pub async fn remove_blob(
    app: &Arc<App>,
    parsed_certs: &Arc<crate::cert_cache::ParsedCertCache>,
    domain: &str,
) -> anyhow::Result<()> {
    require_filename_safe_domain(domain)?;
    let cert_dir = app.cert_manager.cert_dir.clone();
    {
        let cert_links = app.cert_links.clone();
        let domain = domain.to_string();
        app.with_db_res(move |conn| {
            let _ = kyno_core::db::delete_cert(conn, &domain);
            if let Err(e) = cert_links.relink_for_cert(conn, &domain) {
                log::warn!("cert_links: relink for {domain} failed: {e}");
            }
            Ok(())
        })
        .await?;
    }
    for name in [domain.to_string(), format!("{domain}+rsa")] {
        let _ = tokio::fs::remove_file(cert_dir.join(&name)).await;
    }
    parsed_certs.invalidate(domain);
    parsed_certs.invalidate_blob(domain);
    parsed_certs.invalidate_blob(&format!("{domain}+rsa"));
    Ok(())
}

/// The certificate the node holds for `domain`, if any.
async fn stored_cert(app: &Arc<App>, domain: &str) -> Option<kyno_core::Cert> {
    let domain = domain.to_string();
    app.with_db_or(move |conn| kyno_core::db::get_cert(conn, &domain).unwrap_or(None))
        .await
}

/// The outcome of an issuance attempt, read off the certificate row.
///
/// The row is what the renewal loop and the KynoDash both look at, so
/// the outcome is derived from it rather than from a second source of
/// truth.
fn outcome_of(before: Option<&kyno_core::Cert>, after: Option<&kyno_core::Cert>) -> EnsureOutcome {
    let Some(after) = after else {
        return EnsureOutcome::Skipped("the certificate row is gone".to_string());
    };
    if after.status != CertStatus::Issued {
        let reason = after
            .last_error
            .clone()
            .unwrap_or_else(|| format!("the certificate is {}", after.status.as_str()));
        return EnsureOutcome::Skipped(reason);
    }
    // A fresh issuance moves the row's issuance time; an attempt that
    // found a valid certificate leaves it alone.
    let fresh = match before {
        None => true,
        Some(before) => {
            before.issued_at != after.issued_at || before.expires_at != after.expires_at
        }
    };
    if fresh {
        EnsureOutcome::Issued
    } else {
        EnsureOutcome::Ready
    }
}

/// The standalone node's certificate provider.
pub struct LocalCertProvider {
    app: Arc<App>,
    acme: Arc<AcmeState>,
}

impl LocalCertProvider {
    /// Build the provider.
    pub fn new(app: Arc<App>, acme: Arc<AcmeState>) -> Self {
        Self { app, acme }
    }
}
#[async_trait::async_trait]
impl CertProvider for LocalCertProvider {
    async fn ensure_cert(&self, domain: &str) -> anyhow::Result<EnsureOutcome> {
        require_filename_safe_domain(domain)?;
        let before = stored_cert(&self.app, domain).await;
        self.acme.ensure_domain(&self.app, domain).await?;
        let after = stored_cert(&self.app, domain).await;
        Ok(outcome_of(before.as_ref(), after.as_ref()))
    }

    async fn challenge_response(&self, token: &str) -> Option<String> {
        // The standalone node answers from its own file — it never
        // asks anybody.
        match crate::acme::read_http01_challenge(&self.app.cert_manager.cert_dir, token).await {
            Ok(answer) => answer,
            Err(e) => {
                // A read error is not a "not found": the operator has
                // to see it, so it goes into the log.
                log::error!("cert: the challenge {token} could not be read: {e}");
                None
            }
        }
    }

    async fn install_cert(&self, req: &CertInstall) -> Result<CertView, CertError> {
        install_blob(&self.app, &self.acme.parsed_certs(), &req.domain, &req.blob).await
    }

    async fn remove_cert(&self, domain: &str) -> anyhow::Result<()> {
        remove_blob(&self.app, &self.acme.parsed_certs(), domain).await
    }
}

/// Where a refusal came from.
///
/// The row says so: the KynoDash's refusal comes back on the
/// console's schedule, the node's own on the node's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefusalSource {
    /// The KynoDash refused the permit.
    Console,
    /// The node found out that it cannot sign the identifier.
    Node,
}

/// The cluster node's certificate provider.
pub struct ConsoleCertProvider {
    app: Arc<App>,
    acme: Arc<AcmeState>,
    dash: Arc<ConsoleCert>,
}

impl ConsoleCertProvider {
    /// Build the provider.
    pub fn new(app: Arc<App>, acme: Arc<AcmeState>, dash: Arc<ConsoleCert>) -> Self {
        Self { app, acme, dash }
    }

    /// The identifier a permit is asked for.
    ///
    /// The identifier is the **certificate's primary domain** — the
    /// certificate that covers the name, not the name itself. Two
    /// nodes that serve the same name therefore ask for the same
    /// identifier, and the KynoDash hands out one permit.
    ///
    /// A node that does not hold the certificate's own domain row
    /// cannot sign it: the node finds that out **before** it asks
    /// (see `sign_blocker`), and the node that does hold the row
    /// renews the certificate.
    async fn identifier_for(&self, domain: &str) -> anyhow::Result<String> {
        // The read runs on the blocking pool (issue #254). A lookup
        // that fails is treated as "no certificate covers this name" —
        // the identifier then is the name itself.
        let covering: Option<String> = self
            .app
            .with_db_or({
                let domain = domain.to_string();
                move |conn| kyno_core::cert_link::find_best_cert_for(conn, &domain).unwrap_or(None)
            })
            .await;
        Ok(covering.unwrap_or_else(|| domain.to_string()))
    }

    /// The material the node holds for the identifier: the digest of
    /// the blob and the expiry of the leaf inside it.
    ///
    /// `None` when the node holds nothing usable: no row, no blob, or
    /// a blob whose leaf does not parse. No digest is ever invented.
    ///
    /// The expiry is the **leaf's own** `notAfter`, not the row's:
    /// the console compares the expiry with the digest of the same
    /// bytes, so the pair has to describe one material — a row that
    /// lags behind the blob would make the node misreport what it
    /// holds.
    async fn held_material(
        &self,
        identifier: &str,
    ) -> Option<(String, chrono::DateTime<chrono::Utc>)> {
        let row = stored_cert(&self.app, identifier).await?;
        let blob = tokio::fs::read_to_string(&row.cert_file).await.ok()?;
        // An empty blob is not material: its digest would be the
        // digest of nothing.
        if blob.is_empty() {
            return None;
        }
        let view = CertView::of(&row, Some(blob.as_bytes()));
        let (_, not_after, _) = crate::acme::parse_blob_metadata(&blob).ok()?;
        Some((view.sha256, not_after))
    }

    /// Why the node cannot sign the identifier — `None` when it can.
    ///
    /// The identifier needs a `domains` row of its own with
    /// `auto_issue` enabled: the same condition
    /// `AcmeState::ensure_domain` imposes when the issuance runs.
    async fn sign_blocker(&self, identifier: &str) -> anyhow::Result<Option<String>> {
        let name = identifier.to_string();
        let row = self
            .app
            .with_db_res(move |conn| kyno_core::db::get_domain(conn, &name))
            .await
            .map_err(|e| {
                anyhow::anyhow!("the domain row of {identifier} could not be read: {e}")
            })?;
        Ok(match row {
            None => Some(format!(
                "the node has no domains row for {identifier} — it cannot sign it"
            )),
            Some(domain) if !domain.auto_issue => Some(format!(
                "the domains row for {identifier} does not have auto_issue enabled — \
                 the node cannot sign it"
            )),
            Some(_) => None,
        })
    }

    /// Whether the node holds a certificate it can still serve for the
    /// identifier.
    ///
    /// The leaf decides: a certificate that has expired is not one the
    /// node can serve, whatever the row says. A row that is not
    /// `issued` does not count either — the node does not consider
    /// that certificate its own.
    async fn holds_valid_certificate(&self, identifier: &str) -> bool {
        let Some(row) = stored_cert(&self.app, identifier).await else {
            return false;
        };
        if row.status != CertStatus::Issued {
            return false;
        }
        match self.held_material(identifier).await {
            Some((_, not_after)) => not_after > chrono::Utc::now(),
            None => false,
        }
    }

    /// The ceiling of a retry delay: the node's renewal tick.
    fn retry_ceiling_secs(&self) -> u64 {
        self.app.config.acme.renew_check_interval_hours.max(1) as u64 * 3600
    }

    /// Write the retryable state of a refused permit to the row of
    /// the **domain** the node was asked about.
    ///
    /// The domain's row and not the identifier's: the renewal loop
    /// decides whether it may try a name again from that row
    /// (`AcmeState::ensure_certs` reads the domain's row), so the
    /// schedule is only honoured there. And the identifier's row may
    /// be a **covering** certificate's row — flipping its status would
    /// drop that certificate from the candidates the identifier is
    /// resolved from (`cert_link::find_best_cert_for`), and the node
    /// would ask for its next permit under a different identifier.
    ///
    /// The state is written **only** when the node holds no valid
    /// certificate for the identifier: a node that holds one and is
    /// refused is normal operation — a peer holds the permit — and
    /// marking its row as failed would make the dashboard's failure
    /// counts meaningless. The certificate keeps serving either way:
    /// the handshake reads the blob from disk.
    async fn write_refusal(
        &self,
        domain: &str,
        identifier: &str,
        reason: &str,
        delay_secs: u64,
        source: RefusalSource,
    ) {
        if self.holds_valid_certificate(identifier).await {
            return;
        }
        // The row has to exist before it can carry the state.
        let cert_dir = self.app.cert_manager.cert_dir.clone();
        let name = domain.to_string();
        if let Err(e) = self
            .app
            .with_db_res(move |conn| kyno_core::db::ensure_pending_cert_row(conn, &name, &cert_dir))
            .await
        {
            log::warn!("cert: the certificate row of {domain} could not be created: {e}");
        }

        let attempts = stored_cert(&self.app, domain)
            .await
            .map(|row| row.attempt_count)
            .unwrap_or(0)
            + 1;
        let message = match source {
            RefusalSource::Console => format!(
                "cert: the permit for {identifier} was refused — {reason} \
                 (the console asked to come back in {delay_secs}s)"
            ),
            RefusalSource::Node => format!(
                "cert: the permit for {identifier} was refused — {reason} \
                 (the node comes back in {delay_secs}s)"
            ),
        };
        // The status of a certificate the node holds belongs to the
        // ACME engine: it is the engine that declares a certificate
        // failed when a renewal attempt fails. A refusal only says
        // that no permit was granted — it does not say that the
        // certificate is broken. And flipping an `issued` row would
        // drop it from the candidates the identifier is resolved from
        // (`cert_link::find_best_cert_for`): the node would ask for
        // its next permit under a different identifier and could sign
        // a second certificate for a name the fleet coordinates.
        let status = match stored_cert(&self.app, domain).await {
            Some(row) if row.status == CertStatus::Issued => CertStatus::Issued,
            _ => CertStatus::Failed,
        };
        let next_retry_at = chrono::Utc::now() + chrono::Duration::seconds(delay_secs as i64);
        let name = domain.to_string();
        let written = self
            .app
            .with_db_res(move |conn| {
                kyno_core::db::set_cert_failure(
                    conn,
                    &name,
                    status,
                    &message,
                    &CertErrorClass::Transient,
                    next_retry_at,
                    attempts,
                )
            })
            .await;
        // The refusal is the one thing the operator has to see, so a
        // write that does not happen is a warning, not a shrug.
        match written {
            Ok(true) => {}
            Ok(false) => {
                log::warn!("cert: the refusal of {domain} was not written — the row is gone")
            }
            Err(e) => log::warn!("cert: the refusal of {domain} could not be written: {e}"),
        }
    }
}

#[async_trait::async_trait]
impl CertProvider for ConsoleCertProvider {
    async fn ensure_cert(&self, domain: &str) -> anyhow::Result<EnsureOutcome> {
        require_filename_safe_domain(domain)?;
        // 0 — the identifier, and whether the node can sign it at all.
        //     The check comes **before** the permit: a permit the node
        //     will never use blocks the identifier for the console's
        //     permit lifetime, and the node takes a new one on every
        //     tick.
        let identifier = self.identifier_for(domain).await?;
        if let Some(reason) = self.sign_blocker(&identifier).await? {
            log::info!("cert: no permit for {identifier} — {reason}");
            app_event(
                &self.app,
                &format!("cert: no permit for {identifier} — {reason}"),
            );
            // The operator has to see why the identifier is not
            // signed: the row carries the reason and the moment the
            // node tries again.
            self.write_refusal(
                domain,
                &identifier,
                &reason,
                NOT_ISSUER_DELAY_SECS,
                RefusalSource::Node,
            )
            .await;
            return Ok(EnsureOutcome::Skipped(reason));
        }

        // 1 — the permit. The node does not decide whether it may
        //     issue: the KynoDash does (issue #371, R5). The
        //     request carries the material the node holds, so the
        //     console can tell a renewal from a first issuance.
        let held = self
            .held_material(&identifier)
            .await
            .map(|(sha256, not_after)| HeldMaterial {
                sha256,
                expires_at: not_after.to_rfc3339(),
            });
        let permit = self.dash.request_permit(&identifier, held.as_ref()).await?;
        if !permit.granted {
            let reason = permit.refusal();
            let delay = permit.retry_after(self.retry_ceiling_secs());
            log::info!("cert: no permit for {identifier} — {reason}");
            app_event(
                &self.app,
                &format!("cert: no permit for {identifier} — {reason}"),
            );
            // A refusal is a decision, not an error — but it has to
            // be visible, and it has to come back on the console's
            // own schedule.
            self.write_refusal(domain, &identifier, &reason, delay, RefusalSource::Console)
                .await;
            return Ok(EnsureOutcome::Skipped(reason));
        }

        // 2 — the local ACME run. The trigger is the node's own loop;
        //     the permit is the only thing the KynoDash decides.
        let before = stored_cert(&self.app, &identifier).await;
        self.acme.ensure_domain(&self.app, &identifier).await?;
        let after = stored_cert(&self.app, &identifier).await;

        // 3 — publish the result. The KynoDash stores it and hands it
        //     to the peers of the fleet.
        if let Some(cert) = after.as_ref()
            && let Ok(blob) = tokio::fs::read_to_string(&cert.cert_file).await
            && let Err(e) = self.dash.publish_cert(&identifier, &blob).await
        {
            // The certificate is on disk and in the row — the KynoDash
            // will pick it up with the next "poll → compare → reinstall"
            // round.
            log::warn!("cert: the certificate for {identifier} could not be published: {e}");
        }

        Ok(outcome_of(before.as_ref(), after.as_ref()))
    }

    async fn challenge_response(&self, token: &str) -> Option<String> {
        // The local file first: it is the issuer node's own copy, it
        // costs nothing, and it has no race (issue #371, R10).
        if let Some(local) =
            crate::acme::read_http01_challenge(&self.app.cert_manager.cert_dir, token)
                .await
                .ok()
                .flatten()
        {
            return Some(local);
        }
        // Not ours: the issuer is a peer, and the KynoDash holds the
        // challenge it published.
        match self.dash.pull_challenge(token).await {
            Ok(Some(answer)) => Some(answer),
            Ok(None) => None,
            Err(e) => {
                // The ACME validator retries a challenge it cannot
                // answer, so a failure here costs a round and not the
                // issuance.
                log::warn!("cert: the challenge {token} could not be pulled: {e}");
                None
            }
        }
    }

    async fn install_cert(&self, req: &CertInstall) -> Result<CertView, CertError> {
        install_blob(&self.app, &self.acme.parsed_certs(), &req.domain, &req.blob).await
    }

    async fn remove_cert(&self, domain: &str) -> anyhow::Result<()> {
        remove_blob(&self.app, &self.acme.parsed_certs(), domain).await
    }
}

/// Push a line into the activity feed.
///
/// The feed is what the operator (and the KynoDash) reads, so a
/// refusal has to be visible there and not only in the log.
fn app_event(app: &Arc<App>, message: &str) {
    app.add_event(kyno_core::EventType::Info {
        message: message.to_string(),
    });
}

/// The hook that publishes an http-01 challenge to the KynoDash.
///
/// The peers of a cluster node hold no copy of the challenge file, so
/// the issuer publishes it: the ACME validator may reach a peer, and
/// the peer pulls the answer from the KynoDash (issue #371, R9).
pub struct ChallengePublisherHandle {
    app: Arc<App>,
    dash: Arc<ConsoleCert>,
}

impl ChallengePublisherHandle {
    /// Build the hook.
    pub fn new(app: Arc<App>, dash: Arc<ConsoleCert>) -> Self {
        Self { app, dash }
    }
}

#[async_trait::async_trait]
impl crate::acme::ChallengePublisher for ChallengePublisherHandle {
    async fn publish(&self, domain: &str, token: &str, key_authorization: &str) {
        // A standalone node has no KynoDash to publish to — the
        // challenge is answered from its own file.
        let console_enabled = self
            .app
            .with_db_or(|db| kyno_core::db::get_api_config(db).unwrap_or(None))
            .await
            .is_some_and(|row| row.console_enabled);
        if !console_enabled {
            return;
        }
        if let Err(e) = self
            .dash
            .publish_challenge(domain, token, key_authorization)
            .await
        {
            // The validation may fail on the peer — the ACME server
            // retries. The node must not die for it.
            log::warn!("cert: the challenge {token} could not be published: {e}");
        }
    }
}

/// The certificate provider of this node.
///
/// It dispatches on the node's **console switch** (issue #371, renamed
/// by issue #423): the switch is changed on the settings page while the
/// process runs, so the provider cannot be picked once at startup — a
/// node the console starts to manage has to ask for permits right away,
/// and a node it stops managing has to issue locally again.
pub struct NodeCertProvider {
    local: Arc<LocalCertProvider>,
    cluster: Arc<ConsoleCertProvider>,
}

impl NodeCertProvider {
    /// Build the provider.
    pub fn new(app: Arc<App>, acme: Arc<AcmeState>, dash: Arc<ConsoleCert>) -> Arc<Self> {
        Arc::new(Self {
            local: Arc::new(LocalCertProvider::new(app.clone(), acme.clone())),
            cluster: Arc::new(ConsoleCertProvider::new(app, acme, dash)),
        })
    }

    /// Whether the console manages the node right now.
    ///
    /// The read runs on the blocking pool (issue #254). A row that
    /// cannot be read counts as "not managed": the node then keeps its
    /// certificates to itself, which is the safe side of the switch.
    async fn console_enabled(&self) -> bool {
        self.local
            .app
            .with_db_or(|db| kyno_core::db::get_api_config(db).unwrap_or(None))
            .await
            .is_some_and(|row| row.console_enabled)
    }

    /// The provider of the node's current mode.
    async fn current(&self) -> Arc<dyn CertProvider> {
        if self.console_enabled().await {
            self.cluster.clone()
        } else {
            self.local.clone()
        }
    }
}

#[async_trait::async_trait]
impl CertProvider for NodeCertProvider {
    async fn ensure_cert(&self, domain: &str) -> anyhow::Result<EnsureOutcome> {
        self.current().await.ensure_cert(domain).await
    }

    async fn challenge_response(&self, token: &str) -> Option<String> {
        self.current().await.challenge_response(token).await
    }

    async fn install_cert(&self, req: &CertInstall) -> Result<CertView, CertError> {
        // A node the console does not manage issues its own
        // certificates: it refuses a certificate the console pushes.
        if !self.console_enabled().await {
            return Err(CertError::WrongMode(
                "the KynoDash does not manage this node, so it does not accept \
                 certificates pushed from the console"
                    .to_string(),
            ));
        }
        self.cluster.install_cert(req).await
    }

    async fn remove_cert(&self, domain: &str) -> anyhow::Result<()> {
        self.current().await.remove_cert(domain).await
    }
}

#[cfg(test)]
mod tests;

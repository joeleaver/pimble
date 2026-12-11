//! Pimble Cloud: the accounts service (docs/CLOUD_CONTRACT.md, section C;
//! docs/CRYPTO_CONTRACT.md's "Accounts service endpoints" and "Data model
//! additions" for Phase 2a's end-to-end encryption).
//!
//! A library crate as well as the `pimble-cloud` binary so integration
//! tests (`tests/`) can build the axum [`Router`] directly, bind it to an
//! ephemeral port themselves, and drive it with a real HTTP client alongside
//! an in-process [`pimble_server::PimbleServer`] and a spawned `rhypedb`
//! server — see `tests/common/mod.rs`.

pub mod auth;
pub mod checkpoints;
pub mod claims;
pub mod config;
pub mod db;
pub mod devices;
pub mod error;
pub mod jwt;
pub mod kdf_decoy;
pub mod locks;
pub mod mail;
pub mod pimble;
pub mod ratelimit;
pub mod relay;
pub mod releases;
pub mod routes;
pub mod session;
pub mod state;
pub mod notify;
pub mod watches;
pub mod webpush;

use axum::Router;

/// How long startup waits for each service it depends on (the managed
/// RhypeDB, the hosted Pimble server) to accept connections. On jkbase they
/// start together with this one, so the first dial of a deployment is
/// usually refused; exiting there made the platform restart the service five
/// seconds later with an error line in every deployment's log.
pub(crate) const DEPENDENCY_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

use config::Config;
use db::RhypeDb;
use jwt::JwtSigner;
use pimble::PimbleService;
use releases::ReleasesCache;
use state::AppState;

/// Build the whole service's state (RhypeDB connection, Pimble server
/// connection, JWT signer, releases cache, mailer) without binding a
/// listener or building the router. Split out from [`build_router`] so
/// tests can hold onto the [`AppState`] (e.g. to reach the [`mail::LogMailer`]
/// through `AppState::mailer` — see `tests/integration.rs`) alongside the
/// router built from it.
pub async fn build_state(config: Config) -> anyhow::Result<AppState> {
    let mailer = mail::build_mailer(&config);
    build_state_with_mailer(config, mailer).await
}

/// Like [`build_state`], but with the mailer supplied rather than chosen
/// from `config` — lets a test substitute one that always fails, to cover
/// how a mail-provider failure is handled (`tests/integration.rs`).
pub async fn build_state_with_mailer(config: Config, mailer: std::sync::Arc<dyn mail::Mailer>) -> anyhow::Result<AppState> {
    let db = RhypeDb::connect(&config.rhypedb_addr).await?;
    // A pre-Phase-2a `User` row has no key material at all (docs/
    // CRYPTO_CONTRACT.md's migration note) and can never really log in
    // again; deleting it here means every request this process answers sees
    // a clean database, not just the ones that happen to hit the handlers'
    // own defensive checks for one. Never lets a startup failure follow
    // from this: a database this process can otherwise serve requests
    // against just fine must not crash-loop the whole service over a
    // best-effort cleanup, so any error here is logged at `error` and
    // startup continues regardless.
    match db.delete_legacy_users_without_keys().await {
        Ok(0) => {}
        Ok(deleted) => tracing::warn!(count = deleted, "deleted legacy pre-Phase-2a user(s) with no key material at startup"),
        Err(e) => tracing::error!(error = %e, "startup cleanup of legacy pre-Phase-2a users failed; continuing to start anyway"),
    }
    let pimble = PimbleService::connect(&config).await?;
    let signer = JwtSigner::from_config(&config);
    let releases = ReleasesCache::new(config.github_repo.clone(), config.releases_base_url.clone());
    Ok(AppState::new(config, db, pimble, signer, releases, mailer))
}

pub fn router_from_state(state: AppState) -> Router {
    routes::router(state)
}

/// Build the whole service and its router, without binding a listener.
/// `main` binds `config.port`; tests bind their own ephemeral port.
pub async fn build_router(config: Config) -> anyhow::Result<Router> {
    let state = build_state(config).await?;
    // The email fallback's job (docs/NOTIFICATIONS_CONTRACT.md section 4).
    // Here, not in `build_state`, so tests drive `notify::email_pass` with a
    // clock of their own.
    notify::spawn(state.clone());
    watches::spawn(state.clone());
    devices::spawn(state.clone());
    Ok(router_from_state(state))
}

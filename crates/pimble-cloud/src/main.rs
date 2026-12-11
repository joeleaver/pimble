use pimble_cloud::config::Config;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // `pimble-cloud --generate-vapid-key`: a new VAPID key pair for web push
    // (docs/NOTIFICATIONS_CONTRACT.md, wave 2), printed for the deployment's
    // secrets; nothing is started.
    if std::env::args().any(|a| a == "--generate-vapid-key") {
        let key = pimble_cloud::webpush::VapidKey::generate();
        println!("PIMBLE_VAPID_PRIVATE_KEY={}", key.private());
        println!("# public key (what browsers subscribe with): {}", key.public());
        return Ok(());
    }
    // `pimble-cloud --device-versions`: which Pimble each device ran at its
    // last `/token` in the last 30 days (docs/FORMAT_GATE_CONTRACT.md
    // section 7), read from the database `RHYPEDB_ADDR` names (through
    // `jkbase db proxy` for the deployed one, docs/DEPLOY.md); nothing is
    // started.
    if std::env::args().any(|a| a == "--device-versions") {
        let db = pimble_cloud::db::RhypeDb::connect(&Config::from_env().rhypedb_addr).await?;
        print!("{}", pimble_cloud::devices::table(&db.device_versions().await?));
        return Ok(());
    }
    // `RUST_LOG` still overrides this; started without it, the service
    // otherwise logs nothing at all — not even the LogMailer warning or the
    // verification link, since `fmt::init()`'s own default filter admits no
    // directives when the env var is unset.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let config = Config::from_env();
    let addr = format!("0.0.0.0:{}", config.port);

    let router = pimble_cloud::build_router(config).await?;

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("pimble-cloud listening on {}", addr);
    axum::serve(listener, router).await?;
    Ok(())
}

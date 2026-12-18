use nyokot::adapters::{egress_loop, Adapter, DiscordAdapter, HttpShimAdapter};
use nyokot::{bus, config, db, github, webhook};
use std::sync::Arc;
use std::time::Duration;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    dotenvy::dotenv().ok();

    if let Err(e) = run().await {
        tracing::error!("fatal: {e}");
        std::process::exit(1);
    }
}

async fn run() -> nyokot::error::Result<()> {
    let cfg = config::Config::from_env()?;
    let gh = Arc::new(github::GithubApp::new(
        cfg.github_app_id,
        &cfg.github_private_key_path,
        cfg.github_org.clone(),
    )?);
    let db = db::connect(&cfg.database_url).await?;

    let bus = bus::new_bus();
    let discord_rx = bus.subscribe();
    let stoat_rx = bus.subscribe();
    let fluxer_rx = bus.subscribe();
    let interval = Duration::from_secs(cfg.notify_interval_secs);

    // Adapters (each starts only if its token is configured).
    let discord = Arc::new(DiscordAdapter::new(
        cfg.discord_token.clone(),
        cfg.prefixes.clone(),
        db.clone(),
        gh.clone(),
        interval,
    ));
    let stoat = Arc::new(HttpShimAdapter::new(
        "stoat",
        cfg.stoat_token.clone(),
        &cfg.stoat_base_url,
        cfg.prefixes.clone(),
        db.clone(),
        interval,
    ));
    let fluxer = Arc::new(HttpShimAdapter::new(
        "fluxer",
        cfg.fluxer_token.clone(),
        &cfg.fluxer_base_url,
        cfg.prefixes.clone(),
        db.clone(),
        interval,
    ));

    discord.start().await?;
    stoat.start().await?;
    fluxer.start().await?;
    tokio::spawn(egress_loop(discord.clone(), discord_rx));
    tokio::spawn(egress_loop(stoat.clone(), stoat_rx));
    tokio::spawn(egress_loop(fluxer.clone(), fluxer_rx));

    // Webhook listener (verified BEFORE use — see webhook.rs).
    let wstate = webhook::WebhookState {
        secret: cfg.github_webhook_secret.clone(),
        db: db.clone(),
        bus: bus.clone(),
    };
    let listener = tokio::net::TcpListener::bind(&cfg.webhook_bind).await?;
    tracing::info!("webhook listening on {}", cfg.webhook_bind);
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, webhook::router(wstate)).await {
            tracing::error!("webhook server ended: {e}");
        }
    });
    tracing::info!("Ñyokot started.");

    // Graceful shutdown on SIGINT or SIGTERM.
    wait_for_shutdown().await;
    tracing::info!("shutdown signal received");
    if let Err(e) = discord.stop().await {
        tracing::error!("discord stop failed: {e}");
    }
    if let Err(e) = stoat.stop().await {
        tracing::error!("stoat stop failed: {e}");
    }
    if let Err(e) = fluxer.stop().await {
        tracing::error!("fluxer stop failed: {e}");
    }
    Ok(())
}

async fn wait_for_shutdown() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

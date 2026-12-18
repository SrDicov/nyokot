use nyokot::commands::parse;

fn with_prefixes(prefixes: &str) -> Vec<String> {
    // Mirrors Config::from_env parsing (pipe-separated so `,` can be a prefix).
    prefixes
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn pipe_separator_keeps_comma_prefix() {
    let px = with_prefixes("!|¡|.|,");
    assert_eq!(
        px,
        vec![
            "!".to_string(),
            "¡".to_string(),
            ".".to_string(),
            ",".to_string()
        ]
    );
    for p in [&px[0], &px[1], &px[2], &px[3]] {
        let cmd = format!("{p}help");
        assert!(parse(&px, &cmd).unwrap().is_ok(), "{cmd}");
    }
    // Old `/` prefix is gone with this config.
    assert!(parse(&px, "/help").is_none());
}

use nyokot::config::Config;
use nyokot::error::Error;

#[test]
fn config_from_env_fails_closed_and_parses_optional_values() {
    const KEYS: [&str; 10] = [
        "NYOKOT_PREFIXES",
        "DISCORD_TOKEN",
        "STOAT_TOKEN",
        "STOAT_BASE_URL",
        "FLUXER_TOKEN",
        "FLUXER_BASE_URL",
        "GITHUB_APP_ID",
        "GITHUB_PRIVATE_KEY_PATH",
        "GITHUB_WEBHOOK_SECRET",
        "GITHUB_ORG",
    ];
    let saved: Vec<(&str, Option<String>)> =
        KEYS.iter().map(|k| (*k, std::env::var(k).ok())).collect();
    for k in KEYS {
        std::env::remove_var(k);
    }
    assert!(matches!(
        Config::from_env(),
        Err(Error::MissingEnv("GITHUB_APP_ID"))
    ));
    std::env::set_var("GITHUB_APP_ID", "not-a-number");
    std::env::set_var("GITHUB_PRIVATE_KEY_PATH", "/tmp/key.pem");
    std::env::set_var("GITHUB_WEBHOOK_SECRET", "secret");
    assert!(matches!(Config::from_env(), Err(Error::InvalidConfig(_))));
    std::env::set_var("GITHUB_APP_ID", "123");
    std::env::set_var("GITHUB_WEBHOOK_SECRET", "  ");
    assert!(matches!(
        Config::from_env(),
        Err(Error::MissingEnv("GITHUB_WEBHOOK_SECRET"))
    ));
    std::env::set_var("GITHUB_WEBHOOK_SECRET", "secret");
    std::env::set_var("NYOKOT_PREFIXES", "|");
    assert!(matches!(Config::from_env(), Err(Error::InvalidConfig(_))));
    std::env::set_var("NYOKOT_PREFIXES", "!| , ");
    std::env::set_var("DISCORD_TOKEN", "   ");
    std::env::set_var("STOAT_TOKEN", "stoat-tok");
    let cfg = Config::from_env().unwrap();
    assert_eq!(cfg.prefixes, vec!["!".to_string(), ",".to_string()]);
    assert_eq!(cfg.discord_token, None);
    assert_eq!(cfg.stoat_token.as_deref(), Some("stoat-tok"));
    assert_eq!(cfg.github_app_id, 123);
    assert_eq!(cfg.notify_interval_secs, 1);
    for (k, v) in saved {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
}

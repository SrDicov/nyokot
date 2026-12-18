//! Command execution shared by all adapters.
//!
//! `handle_text` is the single entry point: platform gateways parse their
//! native event into (guild, channel, user, admin?, text) and call it.
//! `disconnect`/`pause`/`resume` are strictly per-channel and admins only.

use crate::commands::{help_text, parse, Command};
use crate::db::Db;
use crate::error::Result;
use std::future::Future;

/// Anything that can list account repos (real [`crate::github::GithubApp`]
/// in prod, a fake in tests).
pub trait RepoSource: Send + Sync {
    fn list_repos(&self) -> impl Future<Output = Result<Vec<(i64, String)>>> + Send;
}

pub struct Target<'a> {
    pub platform: &'a str,
    pub guild_id: &'a str,
    pub channel_id: &'a str,
}

/// Caller's permission level in the source server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Member,
}

/// Full inbound flow. Returns `None` when the text is not a command.
///
/// # Errors
/// Returns `None` only for non-command text; command failures are returned as
/// a user-facing message because every gateway replies with the returned text.
pub async fn handle_text<S: RepoSource>(
    db: &Db,
    gh: &S,
    prefixes: &[String],
    target: &Target<'_>,
    role: Role,
    text: &str,
) -> Option<String> {
    let cmd = parse(prefixes, text)?;
    let cmd = match cmd {
        Ok(c) => c,
        Err(e) => return Some(format!("Error: {e}")),
    };
    match cmd {
        Command::Help => Some(help_text(prefixes.first().map_or("/", String::as_str))),
        Command::Disconnect => {
            if role != Role::Admin {
                return Some("Only server admins can use this command.".into());
            }
            match crate::db::disconnect_channel(db, target.platform, target.channel_id).await {
                Ok(true) => Some("Channel unlinked. No further notifications here.".into()),
                Ok(false) => Some("This channel is not linked.".into()),
                Err(e) => {
                    tracing::error!("disconnect failed: {e}");
                    Some("Failed to disconnect. Try again later.".into())
                }
            }
        }
        Command::Pause => {
            if role != Role::Admin {
                return Some("Only server admins can use this command.".into());
            }
            match crate::db::set_paused(
                db,
                target.platform,
                target.channel_id,
                crate::db::PauseState::Paused,
            )
            .await
            {
                Ok(true) => Some("Notifications paused in this channel.".into()),
                Ok(false) => Some("This channel is not linked. Use `connect` first.".into()),
                Err(e) => {
                    tracing::error!("pause failed: {e}");
                    Some("Failed to pause. Try again later.".into())
                }
            }
        }
        Command::Resume => {
            if role != Role::Admin {
                return Some("Only server admins can use this command.".into());
            }
            match crate::db::set_paused(
                db,
                target.platform,
                target.channel_id,
                crate::db::PauseState::Active,
            )
            .await
            {
                Ok(true) => Some("Notifications resumed in this channel.".into()),
                Ok(false) => Some("This channel is not linked. Use `connect` first.".into()),
                Err(e) => {
                    tracing::error!("resume failed: {e}");
                    Some("Failed to resume. Try again later.".into())
                }
            }
        }
        Command::Connect(args) => {
            if role != Role::Admin {
                return Some("Only server admins can use this command.".into());
            }
            Some(execute_connect(db, gh, target, args).await)
        }
    }
}

async fn execute_connect<S: RepoSource>(
    db: &Db,
    gh: &S,
    target: &Target<'_>,
    args: crate::commands::ConnectArgs,
) -> String {
    // Validate BEFORE writing anything (no partial state on unknown repos).
    let mut resolved: Vec<(i64, String)> = vec![];
    if !args.all_repos {
        let all = match gh.list_repos().await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("github repo lookup failed: {e}");
                return "Failed to check repos on GitHub. Try again later.".into();
            }
        };
        let mut missing: Vec<String> = vec![];
        for r in &args.repos {
            let bare = r.rsplit('/').next().unwrap_or(r);
            let found = all.iter().find(|(_, full)| {
                full.eq_ignore_ascii_case(r)
                    || full
                        .rsplit('/')
                        .next()
                        .is_some_and(|n| n.eq_ignore_ascii_case(bare))
            });
            match found {
                Some((id, full)) => {
                    if !resolved.iter().any(|(rid, _)| *rid == *id) {
                        resolved.push((*id, full.clone()));
                    }
                }
                None => missing.push(r.clone()),
            }
        }
        if !missing.is_empty() {
            return format!(
                "Unknown repos in this org: {}. Nothing was saved.",
                missing.join(", ")
            );
        }
    }

    let repo_ids: Vec<i64> = resolved.iter().map(|(id, _)| *id).collect();
    let save: Result<()> = async {
        let mut tx = db.begin().await?;
        for (id, full) in &resolved {
            crate::db::cache_repo(&mut tx, *id, full).await?;
        }
        crate::db::ensure_guild_channel(
            &mut tx,
            target.platform,
            target.guild_id,
            target.channel_id,
        )
        .await?;
        crate::db::set_subscriptions(&mut tx, target.platform, target.channel_id, &args.kinds)
            .await?;
        crate::db::set_repo_filters(&mut tx, target.platform, target.channel_id, &repo_ids).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    if let Err(e) = save {
        tracing::error!("connect failed: {e}");
        return "Failed to link channel. Nothing was saved.".into();
    }

    let repos = if args.all_repos {
        "all repos".into()
    } else {
        args.repos.join(", ")
    };
    format!(
        "Linked! Notifying [{}] about {}.",
        args.kinds.join(", "),
        repos
    )
}

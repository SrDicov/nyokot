//! Discord adapter — the only fully live gateway (serenity 0.12).
//!
//! Ingress: `messageCreate` → shared [`crate::command_exec::handle_text`]
//! (admin-only `connect`; DMs ignored — server channels only).
//! Egress: paced [`Outbox`] → rich embed, truncated to Discord's hard limits
//! (title 256 / description 4096 / field 1024 / total 6000 / 25 fields).

use super::Adapter;
use crate::command_exec::{handle_text, Role, Target};
use crate::commands::{parse, Command};
use crate::db::Db;
use crate::error::{Error, Result};
use crate::github::truncate;
use crate::notifier::{Deliver, Outbox};
use crate::umf::Envelope;
use serenity::all::{
    ChannelId, Client, Colour, Context, CreateEmbed, CreateEmbedAuthor, CreateMessage,
    EventHandler, GatewayIntents, GuildId, Http, Message, Ready, ShardManager, UserId,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct DiscordAdapter {
    token: Option<String>,
    prefixes: Vec<String>,
    db: Db,
    gh: Arc<crate::github::GithubApp>,
    notify_interval: Duration,
    outbox: Mutex<Option<Outbox>>,
    shards: Mutex<Option<Arc<ShardManager>>>,
}

impl DiscordAdapter {
    /// Build the Discord adapter (gateway starts only if a token is set).
    #[must_use]
    pub fn new(
        token: Option<String>,
        prefixes: Vec<String>,
        db: Db,
        gh: Arc<crate::github::GithubApp>,
        notify_interval: Duration,
    ) -> Self {
        Self {
            token,
            prefixes,
            db,
            gh,
            notify_interval,
            outbox: Mutex::new(None),
            shards: Mutex::new(None),
        }
    }

    fn outbox_clone(&self) -> Option<Outbox> {
        self.outbox.lock().expect("outbox mutex poisoned").clone()
    }
}

struct Handler {
    prefixes: Vec<String>,
    db: Db,
    gh: Arc<crate::github::GithubApp>,
}

/// Pure admin decision: owner or any guild role with Administrator/Manage Guild.
///
/// `role_permission` maps a role id to its permissions (`None` = unknown role).
#[must_use]
pub fn has_admin_access<F>(
    user: UserId,
    owner: UserId,
    member_roles: &[serenity::all::RoleId],
    everyone: serenity::all::RoleId,
    role_permission: F,
) -> bool
where
    F: Fn(serenity::all::RoleId) -> Option<serenity::all::Permissions>,
{
    if owner == user {
        return true;
    }
    member_roles
        .iter()
        .chain(std::iter::once(&everyone))
        .filter_map(|r| role_permission(*r))
        .any(|p| p.administrator() || p.manage_guild())
}

async fn is_admin(ctx: &Context, guild: GuildId, user: UserId) -> bool {
    let (Ok(pg), Ok(member)) = (
        guild.to_partial_guild(&ctx.http).await,
        guild.member(&ctx.http, user).await,
    ) else {
        // Fail-closed: unverifiable caller is not an admin.
        return false;
    };
    // Guild-wide roles (ADMINISTRATOR bypasses channel overwrites anyway).
    let everyone = serenity::all::RoleId::new(guild.get());
    has_admin_access(user, pg.owner_id, &member.roles, everyone, |r| {
        pg.roles.get(&r).map(|role| role.permissions)
    })
}

#[serenity::async_trait]
impl EventHandler for Handler {
    async fn message(&self, ctx: Context, msg: Message) {
        if msg.author.bot {
            return;
        }
        let Some(guild_id) = msg.guild_id else { return }; // server channels only
        let needs_admin = matches!(
            parse(&self.prefixes, &msg.content),
            Some(Ok(Command::Connect(_)
                | Command::Disconnect
                | Command::Pause
                | Command::Resume))
        );
        let role = if needs_admin && is_admin(&ctx, guild_id, msg.author.id).await {
            Role::Admin
        } else {
            Role::Member
        };
        let target = Target {
            platform: "discord",
            guild_id: &guild_id.to_string(),
            channel_id: &msg.channel_id.to_string(),
        };
        let reply = handle_text(
            &self.db,
            self.gh.as_ref(),
            &self.prefixes,
            &target,
            role,
            &msg.content,
        )
        .await;
        if let Some(text) = reply {
            if let Err(e) = msg.channel_id.say(&ctx.http, text).await {
                tracing::error!("[discord] reply failed: {e}");
            }
        }
    }

    async fn ready(&self, _: Context, ready: Ready) {
        tracing::info!("[discord] connected as {}", ready.user.tag());
    }
}

fn build_message(env: &Envelope) -> CreateMessage {
    // Hard limits: title<=256, desc<=4096. Upstream text is pre-truncated.
    let title = truncate(
        env.body
            .title
            .clone()
            .unwrap_or_else(|| "GitHub update".into()),
        250,
    );
    let mut embed = CreateEmbed::new()
        .title(title)
        .description(truncate(env.body.text.clone(), 4000))
        .colour(Colour::new(env.body.color.unwrap_or(0x0058_65F2)));
    if let Some(url) = &env.body.url {
        if !url.is_empty() {
            embed = embed.url(url);
        }
    }
    embed = embed.author(CreateEmbedAuthor::new(format!(
        "{} / {}",
        env.head.source.platform, env.head.source.username
    )));
    CreateMessage::new().embed(embed)
}

impl Adapter for DiscordAdapter {
    fn platform_name(&self) -> &'static str {
        "discord"
    }

    async fn start(&self) -> Result<()> {
        let Some(token) = self.token.clone() else {
            tracing::warn!("DISCORD_TOKEN not set — discord adapter disabled.");
            return Ok(());
        };
        let http = Arc::new(Http::new(&token));

        let deliver: Deliver = Arc::new(move |env: Envelope| {
            let http = http.clone();
            Box::pin(async move {
                let ch: u64 = env
                    .head
                    .source
                    .channel_id
                    .parse()
                    .map_err(|_| Error::Umf("bad discord channel id".into()))?;
                ChannelId::new(ch)
                    .send_message(&http, build_message(&env))
                    .await?;
                Ok(())
            })
        });
        *self.outbox.lock().expect("outbox mutex poisoned") =
            Some(Outbox::spawn(self.notify_interval, deliver));

        let handler = Handler {
            prefixes: self.prefixes.clone(),
            db: self.db.clone(),
            gh: self.gh.clone(),
        };
        let intents = GatewayIntents::GUILDS
            | GatewayIntents::GUILD_MESSAGES
            | GatewayIntents::MESSAGE_CONTENT;
        let mut client = Client::builder(token, intents)
            .event_handler(handler)
            .await?;
        *self.shards.lock().expect("shards mutex poisoned") = Some(client.shard_manager.clone());
        tokio::spawn(async move {
            if let Err(e) = client.start().await {
                tracing::error!("[discord] gateway ended: {e}");
            }
        });
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        let shards = self.shards.lock().expect("shards mutex poisoned").clone();
        if let Some(shards) = shards {
            shards.shutdown_all().await;
        }
        let outbox = self.outbox.lock().expect("outbox mutex poisoned").take();
        if let Some(o) = outbox {
            o.shutdown(Duration::from_secs(5)).await;
        }
        tracing::info!("[discord] stopped");
        Ok(())
    }

    async fn process_egress(&self, envelope: &Envelope) -> Result<()> {
        match self.outbox_clone() {
            Some(o) => o.push(envelope.clone()).await,
            None => tracing::warn!("[discord] egress with no outbox (not started?)"),
        }
        Ok(())
    }
}

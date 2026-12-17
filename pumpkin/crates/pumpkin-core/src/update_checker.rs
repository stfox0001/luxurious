use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::Arc;
use std::time::Duration;

use pumpkin_util::PermissionLvl;
use pumpkin_util::text::{TextComponent, click::ClickEvent, color::NamedColor, hover::HoverEvent};
use serde::Deserialize;
use tracing::{debug, warn};

use crate::entity::player::Player;
use crate::server::Server;

const CARGO_PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The newest version, read from a GitHub "latest release" answer or from a small
/// `{"version", "url", "notes"}` file.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    #[serde(alias = "tag_name")]
    pub version: String,
    /// The page to open; a GitHub answer has the address of its API in `url`.
    html_url: Option<String>,
    url: Option<String>,
    notes: Option<String>,
}

impl UpdateInfo {
    /// The web page of the version, if the answer names one.
    #[must_use]
    pub fn page(&self) -> Option<&str> {
        self.html_url
            .as_deref()
            .or(self.url.as_deref())
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedVersion<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<&'a str>,
    build: Option<&'a str>,
}

impl<'a> ParsedVersion<'a> {
    fn parse(raw: &'a str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_prefix = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
        let (version_and_pre, build) = match without_prefix.split_once('+') {
            Some((vp, b)) => (vp, Some(b)),
            None => (without_prefix, None),
        };
        let (core, pre) = match version_and_pre.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (version_and_pre, None),
        };

        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
            pre,
            build,
        })
    }
}

fn compare_identifiers(a: &str, b: &str) -> Ordering {
    let mut iter_a = a.split(['.', '-']);
    let mut iter_b = b.split(['.', '-']);
    loop {
        match (iter_a.next(), iter_b.next()) {
            (Some(part_a), Some(part_b)) => {
                let ord = match (part_a.parse::<u64>(), part_b.parse::<u64>()) {
                    (Ok(num_a), Ok(num_b)) => num_a.cmp(&num_b),
                    _ => part_a.cmp(part_b),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

/// Returns `true` if `latest` represents a newer version than `current`.
#[must_use]
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (ParsedVersion::parse(current), ParsedVersion::parse(latest))
    else {
        return false;
    };

    let core_ord = (lat.major, lat.minor, lat.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != Ordering::Equal {
        return core_ord == Ordering::Greater;
    }

    let pre_ord = match (lat.pre, cur.pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(lat_pre), Some(cur_pre)) => compare_identifiers(lat_pre, cur_pre),
    };
    if pre_ord != Ordering::Equal {
        return pre_ord == Ordering::Greater;
    }

    if let (Some(lat_build), Some(cur_build)) = (lat.build, cur.build) {
        return compare_identifiers(lat_build, cur_build) == Ordering::Greater;
    }

    false
}

/// Reads the newest version from `url` and returns it if it is newer than `current_version`.
pub async fn check_for_updates_from_url(
    url: &str,
    current_version: &str,
    connect_timeout_ms: u32,
    read_timeout_ms: u32,
) -> Result<Option<UpdateInfo>, reqwest::Error> {
    let user_agent = format!("Luxurious/{CARGO_PKG_VERSION}");
    let client = pumpkin_auth::client_builder()
        .connect_timeout(Duration::from_millis(u64::from(connect_timeout_ms)))
        .timeout(Duration::from_millis(u64::from(read_timeout_ms)))
        .user_agent(&user_agent)
        .build()?;

    let update = client
        .get(url)
        .header(
            reqwest::header::ACCEPT,
            "application/vnd.github+json, application/json",
        )
        .send()
        .await?
        .error_for_status()?
        .json::<UpdateInfo>()
        .await?;

    if is_newer_version(current_version, &update.version) {
        Ok(Some(update))
    } else {
        Ok(None)
    }
}

/// Builds the chat message sent to operators when a new version is available.
#[must_use]
pub fn build_update_notification_message(update: &UpdateInfo) -> TextComponent {
    let mut message = TextComponent::text("[Luxurious] ")
        .color_named(NamedColor::Gold)
        .bold()
        .add_child(
            TextComponent::text("A new version is available: ").color_named(NamedColor::Yellow),
        )
        .add_child(
            TextComponent::text(update.version.clone())
                .color_named(NamedColor::Green)
                .bold(),
        )
        .add_child(
            TextComponent::text(format!(" (current: {CARGO_PKG_VERSION}) "))
                .color_named(NamedColor::Gray),
        );
    if let Some(page) = update.page() {
        message = message.add_child(
            TextComponent::text("[Open]")
                .color_named(NamedColor::Aqua)
                .bold()
                .underlined()
                .click_event(ClickEvent::OpenUrl {
                    url: Cow::from(page.to_owned()),
                })
                .hover_event(HoverEvent::show_text(TextComponent::text(format!(
                    "Click to open {page}"
                )))),
        );
    }
    if let Some(notes) = &update.notes {
        message = message
            .add_child(TextComponent::text(format!("\n{notes}")).color_named(NamedColor::Gray));
    }
    message
}

/// Sends an update notification in chat if the player is an operator and an update was found.
pub fn notify_update_if_op(server: &Server, player: &Player) {
    if !server.advanced_config.update_checker.notify_ops_on_join
        || player.permission_lvl.load() <= PermissionLvl::Zero
    {
        return;
    }

    if let Some(update) = server.available_update.get() {
        player.send_system_message(&build_update_notification_message(update));
    }
}

/// Starts a background task that asks the configured address once for a newer version. Without
/// an address nothing is asked.
pub fn start_update_checker(server: &Arc<Server>) {
    let config = &server.advanced_config.update_checker;
    let Some(url) = config.check_url().map(str::to_owned) else {
        debug!("No update check: `[update_checker]` is off or has no url.");
        return;
    };

    let connect_timeout = config.connect_timeout;
    let read_timeout = config.read_timeout;
    let notify_ops = config.notify_ops_on_join;
    let server_task = server.clone();

    server.spawn_task(async move {
        let result = tokio::select! {
            res = check_for_updates_from_url(
                &url,
                CARGO_PKG_VERSION,
                connect_timeout,
                read_timeout,
            ) => res,
            () = server_task.stop_token.cancelled() => return,
        };

        match result {
            Ok(Some(update)) => {
                warn!(
                    "A new Luxurious version is available: {} (current: {CARGO_PKG_VERSION}) {}",
                    update.version,
                    update.page().unwrap_or_default()
                );

                if notify_ops {
                    let msg = build_update_notification_message(&update);
                    server_task.for_each_player(|player| {
                        if player.permission_lvl.load() > PermissionLvl::Zero {
                            player.send_system_message(&msg);
                        }
                    });
                }

                let _ = server_task.available_update.set(update);
            }
            Ok(None) => {
                debug!("Luxurious is up to date ({CARGO_PKG_VERSION}).");
            }
            Err(err) => {
                debug!("Failed to check for a new Luxurious version: {err}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, response::IntoResponse, routing::get};

    #[test]
    fn version_comparison() {
        assert!(is_newer_version("0.2.0+26.3-26.51", "0.2.1+26.3-26.51"));
        assert!(is_newer_version("0.2.1+26.3-26.51", "v0.3.0+26.3-26.51"));
        assert!(is_newer_version("0.2.1+26.3-26.51", "0.2.1+26.3-26.60"));
        assert!(is_newer_version("0.1.0-dev+26.2-26.45", "0.1.0+26.2-26.45"));

        assert!(!is_newer_version("0.2.1+26.3-26.60", "0.2.1+26.3-26.60"));
        assert!(!is_newer_version("0.2.1+26.3-26.60", "0.2.1+26.3-26.51"));
        assert!(!is_newer_version("0.2.1+26.3-26.60", "0.2.0+26.3-26.60"));
        assert!(!is_newer_version(
            "0.1.0+26.2-26.45",
            "0.1.0-dev+26.2-26.45"
        ));
        assert!(!is_newer_version("0.2.1", "nightly"));
    }

    #[tokio::test]
    async fn check_for_updates_http() {
        let _ = rustls::crypto::ring::default_provider().install_default();

        let json = |body: &'static str| {
            get(move || async move {
                (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    body,
                )
                    .into_response()
            })
        };
        let app = Router::new()
            .route(
                "/releases/latest",
                json(
                    r#"{"url":"https://api.example.com/releases/1","html_url":"https://example.com/releases/1.1.0","tag_name":"v1.1.0+26.3"}"#,
                ),
            )
            .route(
                "/version.json",
                json(r#"{"version":"1.1.0","url":"https://example.com/dl","notes":"Fixes"}"#),
            )
            .route("/bad.json", json(r#"{"version":"1.1.0","url":"file:///x"}"#));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        for (path, version, page, notes) in [
            (
                "releases/latest",
                "v1.1.0+26.3",
                Some("https://example.com/releases/1.1.0"),
                None,
            ),
            (
                "version.json",
                "1.1.0",
                Some("https://example.com/dl"),
                Some("Fixes"),
            ),
            ("bad.json", "1.1.0", None, None),
        ] {
            let url = format!("http://127.0.0.1:{port}/{path}");
            let update = check_for_updates_from_url(&url, "1.0.0+26.3-26.63", 5000, 5000)
                .await
                .unwrap()
                .expect("newer");
            assert_eq!(update.version, version);
            assert_eq!(update.page(), page);
            assert_eq!(update.notes.as_deref(), notes);
            let text = build_update_notification_message(&update).get_text();
            assert!(text.starts_with("[Luxurious] ") && !text.contains("Pumpkin"));

            let same = check_for_updates_from_url(&url, "1.1.0+26.3-26.63", 5000, 5000)
                .await
                .unwrap();
            assert_eq!(same, None);
        }
    }
}

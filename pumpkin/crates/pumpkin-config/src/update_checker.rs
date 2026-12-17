use serde::{Deserialize, Serialize};

/// Configuration for checking for new Luxurious versions on startup.
#[derive(Deserialize, Serialize, Clone, Debug, toml_spanner::Toml)]
#[serde(default)]
#[toml(ignore_unknown_fields, recoverable)]
pub struct UpdateCheckerConfig {
    /// Whether to check for a new version on server startup. Needs a `url`.
    #[toml(default = Self::default().enabled)]
    pub enabled: bool,
    /// Where to read the newest version: a GitHub "latest release" API address, or a JSON file
    /// `{"version": "...", "url": "...", "notes": "..."}`. Empty: no check. Nothing is downloaded.
    #[toml(default = Self::default().url)]
    pub url: String,
    /// Whether to notify server operators in chat when they join if an update is available.
    #[toml(default = Self::default().notify_ops_on_join)]
    pub notify_ops_on_join: bool,
    /// Connection timeout in milliseconds.
    #[toml(default = Self::default().connect_timeout)]
    pub connect_timeout: u32,
    /// Read timeout in milliseconds.
    #[toml(default = Self::default().read_timeout)]
    pub read_timeout: u32,
}

impl Default for UpdateCheckerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            notify_ops_on_join: true,
            connect_timeout: 5000,
            read_timeout: 5000,
        }
    }
}

impl UpdateCheckerConfig {
    /// The address to ask, or `None` when no check is wanted.
    #[must_use]
    pub fn check_url(&self) -> Option<&str> {
        let url = self.url.trim();
        (self.enabled && !url.is_empty()).then_some(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_checker_default() {
        let config = UpdateCheckerConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.check_url(), None);
        assert!(config.notify_ops_on_join);
        assert_eq!(config.connect_timeout, 5000);
        assert_eq!(config.read_timeout, 5000);
    }

    #[test]
    fn update_checker_toml_deserialization() {
        let toml_str = r"
            enabled = false
            notify_ops_on_join = false
            connect_timeout = 3000
            read_timeout = 8000
        ";

        let config: UpdateCheckerConfig = toml::from_str(toml_str).unwrap();
        assert!(!config.enabled);
        assert!(!config.notify_ops_on_join);
        assert_eq!(config.connect_timeout, 3000);
        assert_eq!(config.read_timeout, 8000);
    }

    #[test]
    fn a_check_needs_both_enabled_and_a_url() {
        for (toml, expected) in [
            ("enabled = true", None),
            ("enabled = true\nurl = \"  \"", None),
            (
                "enabled = false\nurl = \"https://example.com/v.json\"",
                None,
            ),
            (
                "enabled = true\nurl = \"https://example.com/v.json\"",
                Some("https://example.com/v.json"),
            ),
        ] {
            let config: UpdateCheckerConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.check_url(), expected, "{toml}");
        }
    }
}

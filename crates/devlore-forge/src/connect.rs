//! Building a [`Forge`] handle from config: the backend named by
//! `forge.kind`, pointed at `forge.url` and `forge.repo`, acting with one
//! identity's token.
//!
//! | `forge.kind` | API base | `Authorization` |
//! | --- | --- | --- |
//! | `gitea` | `<forge.url>/api/v1` | `token <token>` |
//! | `github` | `https://api.github.com` | `Bearer <token>` |
//!
//! For `github`, `forge.url` may be unset or `https://github.com`; any
//! other URL (a GitHub Enterprise Server) is refused, so a token meant for
//! another server is never sent to `api.github.com`.
//!
//! GitHub's ETag cache goes on disk under `paths.cache` when that is set.

use std::sync::Arc;

use devlore_core::config::Config;
use devlore_core::config::model::ForgeKind;

use crate::error::{ForgeError, Result};
use crate::forge::Forge;
use crate::gitea::GiteaForge;
use crate::github::GitHubForge;
use crate::http::{HttpClient, Logger, ReqwestTransport, Token, Transport};

/// GitHub's REST API (GHES is out of scope for now).
pub const GITHUB_API: &str = crate::github::API_URL;

/// Where GitHub is shown when `forge.url` is unset.
pub const GITHUB_WEB: &str = "https://github.com";

/// The forge a project lives on, read from config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeTarget {
    pub kind: ForgeKind,
    /// `forge.url` as configured (no trailing `/`), or GitHub's web URL.
    pub url: String,
    pub owner: String,
    pub repo: String,
    /// `paths.cache`, `~` expanded, if set.
    pub cache_dir: Option<std::path::PathBuf>,
}

impl ForgeTarget {
    /// Reads `forge.kind`, `forge.url`, `forge.repo` and `paths.cache`.
    /// Fails when one the backend needs is missing.
    pub fn from_config(config: &Config) -> Result<Self> {
        let forge = config
            .forge
            .as_ref()
            .ok_or_else(|| ForgeError::invalid("forge is not configured (forge.kind)"))?;
        let kind = forge
            .kind
            .ok_or_else(|| ForgeError::invalid("forge.kind is not set"))?;
        let url = match (kind, forge.url.as_deref().filter(|u| !u.is_empty())) {
            (ForgeKind::Github, Some(url))
                if !url.trim_end_matches('/').eq_ignore_ascii_case(GITHUB_WEB) =>
            {
                return Err(ForgeError::invalid(format!(
                    "forge.url `{url}`: GitHub Enterprise Server is not supported; \
                     with forge.kind github, leave forge.url unset or set it to {GITHUB_WEB}"
                )));
            }
            (ForgeKind::Github, Some(_)) => GITHUB_WEB.to_string(),
            (ForgeKind::Gitea, Some(url)) => url.trim_end_matches('/').to_string(),
            (ForgeKind::Github, None) => GITHUB_WEB.to_string(),
            (ForgeKind::Gitea, None) => {
                return Err(ForgeError::invalid("forge.url is not set"));
            }
        };
        let full = forge
            .repo
            .as_deref()
            .ok_or_else(|| ForgeError::invalid("forge.repo is not set"))?;
        let (owner, repo) = full
            .split_once('/')
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
            .ok_or_else(|| {
                ForgeError::invalid(format!("forge.repo `{full}` is not `owner/name`"))
            })?;
        let cache_dir = config
            .paths
            .as_ref()
            .and_then(|p| p.cache.as_deref())
            .filter(|c| !c.is_empty())
            .map(crate::auth::expand_home);
        Ok(ForgeTarget {
            kind,
            url,
            owner: owner.to_string(),
            repo: repo.to_string(),
            cache_dir,
        })
    }

    /// The API base URL the backend talks to.
    pub fn api_base(&self) -> String {
        match self.kind {
            ForgeKind::Gitea => GiteaForge::api_url(&self.url),
            ForgeKind::Github => GITHUB_API.to_string(),
        }
    }

    /// The `Authorization` scheme the backend sends.
    pub fn auth_scheme(&self) -> &'static str {
        match self.kind {
            ForgeKind::Gitea => GiteaForge::TOKEN_SCHEME,
            ForgeKind::Github => "Bearer",
        }
    }

    /// An [`HttpClient`] for this forge over `transport`, acting with
    /// `token`, logging to `logger` if given.
    pub fn client(
        &self,
        transport: Arc<dyn Transport>,
        token: Token,
        logger: Option<Logger>,
    ) -> HttpClient {
        let mut http =
            HttpClient::new(transport, self.api_base()).with_token(self.auth_scheme(), token);
        if let Some(logger) = logger {
            http = http.with_logger(logger);
        }
        http
    }

    /// A handle on this forge's repo over `http`.
    pub fn forge(&self, http: HttpClient) -> Box<dyn Forge> {
        match self.kind {
            ForgeKind::Gitea => Box::new(GiteaForge::new(http, &self.owner, &self.repo)),
            ForgeKind::Github => {
                let mut forge = GitHubForge::new(http, &self.owner, &self.repo);
                if let Some(dir) = &self.cache_dir {
                    forge = forge.with_etag_cache_dir(dir.join("github-etags"));
                }
                Box::new(forge)
            }
        }
    }
}

/// A handle on `config`'s forge acting with `token` over the network.
pub fn connect(config: &Config, token: Token, logger: Option<Logger>) -> Result<Box<dyn Forge>> {
    let target = ForgeTarget::from_config(config)?;
    let transport = ReqwestTransport::new()?;
    Ok(target.forge(target.client(Arc::new(transport), token, logger)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use devlore_core::config::model;

    fn config(kind: ForgeKind, url: Option<&str>, repo: Option<&str>) -> Config {
        Config {
            forge: Some(model::Forge {
                kind: Some(kind),
                url: url.map(String::from),
                repo: repo.map(String::from),
                default_branch: None,
            }),
            ..Config::default()
        }
    }

    #[test]
    fn gitea_api_base_and_scheme() {
        let t = ForgeTarget::from_config(&config(
            ForgeKind::Gitea,
            Some("http://fynix-dev:3000/"),
            Some("Fynix/content-planner"),
        ))
        .unwrap();
        assert_eq!(t.url, "http://fynix-dev:3000");
        assert_eq!(t.api_base(), "http://fynix-dev:3000/api/v1");
        assert_eq!(t.auth_scheme(), "token");
        assert_eq!(
            (t.owner.as_str(), t.repo.as_str()),
            ("Fynix", "content-planner")
        );
    }

    #[test]
    fn github_defaults_its_url() {
        let t = ForgeTarget::from_config(&config(ForgeKind::Github, None, Some("a/b"))).unwrap();
        assert_eq!(t.url, GITHUB_WEB);
        assert_eq!(t.api_base(), GITHUB_API);
        assert_eq!(t.auth_scheme(), "Bearer");
    }

    #[test]
    fn github_accepts_only_github_com() {
        for url in [
            "https://github.com",
            "https://github.com/",
            "https://GitHub.com",
        ] {
            let t = ForgeTarget::from_config(&config(ForgeKind::Github, Some(url), Some("a/b")))
                .unwrap();
            assert_eq!(t.url, GITHUB_WEB, "{url}");
            assert_eq!(t.api_base(), GITHUB_API, "{url}");
        }
        for url in [
            "https://github.example.com",
            "https://github.example.com/api/v3",
            "http://github.com",
            "https://github.com/octo",
        ] {
            let err = ForgeTarget::from_config(&config(ForgeKind::Github, Some(url), Some("a/b")))
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("GitHub Enterprise Server is not supported"),
                "{url}: {err}"
            );
        }
    }

    #[test]
    fn missing_or_bad_keys_are_errors() {
        assert!(ForgeTarget::from_config(&Config::default()).is_err());
        assert!(ForgeTarget::from_config(&config(ForgeKind::Gitea, None, Some("a/b"))).is_err());
        assert!(ForgeTarget::from_config(&config(ForgeKind::Github, None, None)).is_err());
        assert!(ForgeTarget::from_config(&config(ForgeKind::Github, None, Some("ab"))).is_err());
    }
}

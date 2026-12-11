/// A repository's derived clone URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneUrl(String);

impl CloneUrl {
    /// The single derivation of a clone URL from its stored halves — used by
    /// [`crate::RepoLocator::clone_url`] and the worker re-deriving it from a claim.
    /// Strips one trailing slash from the base so the degenerate `file:///`
    /// forge root doesn't join into a doubled slash.
    pub fn join(base_url: &str, slug: &str) -> Self {
        let base = base_url.strip_suffix('/').unwrap_or(base_url);
        Self(format!("{base}/{slug}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn uses_tls(&self) -> bool {
        self.0.starts_with("https://")
    }
}

impl std::fmt::Display for CloneUrl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::CloneUrl;

    #[test]
    fn join_strips_exactly_one_trailing_slash() {
        assert_eq!(
            CloneUrl::join("https://example.com/", "owner/repo").as_str(),
            "https://example.com/owner/repo"
        );
        assert_eq!(
            CloneUrl::join("https://example.com//", "owner/repo").as_str(),
            "https://example.com//owner/repo"
        );
        assert_eq!(
            CloneUrl::join("file:///", "owner/repo").as_str(),
            "file:///owner/repo"
        );
    }

    #[test]
    fn tls_uses_the_existing_https_prefix_check() {
        let url = CloneUrl::join("https://example.com", "owner/repo");
        assert!(url.uses_tls());
        assert_eq!(url.to_string(), url.as_str());
        assert!(!CloneUrl::join("http://example.com", "owner/repo").uses_tls());
        assert!(!CloneUrl::join("file:///", "owner/repo").uses_tls());
        assert!(!CloneUrl::join("HTTPS://example.com", "owner/repo").uses_tls());
    }
}

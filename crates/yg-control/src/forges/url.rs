//! Validated Forge clone and API URLs.

/// A validated absolute URL identifying a Forge clone root or API root.
///
/// Validation uses [`url::Url`], while this value retains the input spelling.
/// That distinction is intentional: Forge URLs are database keys and appear on
/// the administrative wire surface, so parsing must not add a trailing slash,
/// lowercase a host, or otherwise change previously stored bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ForgeUrl(String);

impl ForgeUrl {
    /// Validate an absolute URL without changing its representation.
    pub fn parse(value: impl Into<String>) -> Result<Self, ForgeUrlParseError> {
        let value = value.into();
        let parsed = url::Url::parse(&value).map_err(|source| ForgeUrlParseError {
            value: value.clone(),
            reason: ForgeUrlParseReason::Parser(source),
        })?;
        let scheme = value.split_once("://").map(|(scheme, _)| scheme);
        let hierarchical = scheme.is_some_and(|scheme| {
            !scheme.is_empty()
                && scheme.bytes().enumerate().all(|(index, byte)| {
                    byte.is_ascii_alphabetic()
                        || (index > 0
                            && (byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.')))
                })
        });
        if !hierarchical || parsed.cannot_be_a_base() {
            return Err(ForgeUrlParseError {
                value,
                reason: ForgeUrlParseReason::Syntax(
                    "forge URLs must use an absolute hierarchical scheme such as https:// or file://",
                ),
            });
        }
        if value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
            || value.contains('\\')
        {
            return Err(ForgeUrlParseError {
                value,
                reason: ForgeUrlParseReason::Syntax(
                    "forge URLs must not contain whitespace or backslashes",
                ),
            });
        }
        // Workers append repository slugs textually, so a query or
        // fragment on the root would smuggle itself into every derived
        // clone and API URL.
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(ForgeUrlParseError {
                value,
                reason: ForgeUrlParseReason::Syntax(
                    "forge URLs must not carry a query or fragment",
                ),
            });
        }
        // Credentials belong in Forge token records, never persisted
        // inside a stored URL where they would propagate into derived
        // clone URLs, logs, and metrics labels.
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(ForgeUrlParseError {
                value,
                reason: ForgeUrlParseReason::Syntax("forge URLs must not embed credentials"),
            });
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl TryFrom<String> for ForgeUrl {
    type Error = ForgeUrlParseError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl AsRef<str> for ForgeUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::ops::Deref for ForgeUrl {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl PartialEq<&str> for ForgeUrl {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl std::fmt::Display for ForgeUrl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl From<ForgeUrl> for String {
    fn from(value: ForgeUrl) -> Self {
        value.into_string()
    }
}

/// An untyped URL rejected while entering or leaving the control plane.
#[derive(Debug)]
pub struct ForgeUrlParseError {
    value: String,
    reason: ForgeUrlParseReason,
}

#[derive(Debug)]
enum ForgeUrlParseReason {
    Parser(url::ParseError),
    Syntax(&'static str),
}

impl std::fmt::Display for ForgeUrlParseReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parser(source) => source.fmt(formatter),
            Self::Syntax(message) => formatter.write_str(message),
        }
    }
}

impl std::fmt::Display for ForgeUrlParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "invalid absolute forge URL {:?}: {}",
            self.value, self.reason
        )
    }
}

impl std::error::Error for ForgeUrlParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.reason {
            ForgeUrlParseReason::Parser(source) => Some(source),
            ForgeUrlParseReason::Syntax(_) => None,
        }
    }
}

impl sqlx::Type<sqlx::Postgres> for ForgeUrl {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <String as sqlx::Type<sqlx::Postgres>>::type_info()
    }

    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <String as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'row> sqlx::Decode<'row, sqlx::Postgres> for ForgeUrl {
    fn decode(value: sqlx::postgres::PgValueRef<'row>) -> Result<Self, sqlx::error::BoxDynError> {
        let value = <String as sqlx::Decode<sqlx::Postgres>>::decode(value)?;
        Ok(Self::try_from(value)?)
    }
}

#[cfg(test)]
mod tests {
    use super::ForgeUrl;

    #[test]
    fn forge_urls_accept_the_forms_persisted_by_registration_and_fixtures() {
        for value in [
            "https://github.com",
            "HTTPS://Mixed.Case",
            "http://git.corp.example:8443",
            "https://github.enterprise.example/api/v3",
            "file:///tmp/fixtures",
            "file:///",
        ] {
            let parsed = ForgeUrl::parse(value).expect("fixture URL should be valid");
            assert_eq!(
                parsed.as_str(),
                value,
                "the stored spelling must be retained"
            );
            assert_eq!(
                parsed.to_string(),
                value,
                "the wire spelling must be retained"
            );
        }
    }

    #[test]
    fn forge_urls_reject_untyped_or_malformed_roots() {
        for value in [
            "",
            "git.example.com",
            "://no-scheme-root",
            "https://host:bad",
            "https:example.com",
            "https:\\example.com",
            "https://example.com\n",
            "https://exa\tmple.com",
            "ssh:git@host/repo",
            "https://git.example?mirror=1",
            "https://git.example#frag",
            "https://token@git.example",
            "https://user:pass@git.example",
        ] {
            let error = ForgeUrl::parse(value).expect_err("malformed URL must be rejected");
            assert!(error.to_string().contains("invalid absolute forge URL"));
        }
    }
}

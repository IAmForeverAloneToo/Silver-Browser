//! Subresource Integrity (W3C SRI, gap batch D, D62): an `integrity`
//! attribute's or `fetch()` option's metadata, and whether a response's
//! body matches it. The hashes are those `csp` hashes a source with.

use crate::csp::{Hash, base64, digest, normalized_base64};
use crate::{NetworkError, Response, ResponseType};

/// The most entries a metadata list is read to.
pub const MAX_INTEGRITY_ENTRIES: usize = 64;

/// Parsed integrity metadata: the entries of the strongest algorithm
/// named, each its base64 value. Empty when nothing is to be checked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Integrity {
    strongest: Option<Hash>,
    values: Vec<String>,
}

impl Integrity {
    /// The metadata `text` gives (SRI section 3.3.3, "parse metadata"):
    /// tokens split at white space, each `algorithm-value` with options
    /// after a `?` ignored, those of no hash this checks passed over; the
    /// strongest algorithm's kept.
    pub fn parse(text: &str) -> Integrity {
        let mut entries: Vec<(Hash, String)> = Vec::new();
        for token in text.split_ascii_whitespace().take(MAX_INTEGRITY_ENTRIES) {
            let token = token.split_once('?').map_or(token, |(before, _)| before);
            let Some((algorithm, value)) = token.split_once('-') else {
                continue;
            };
            let hash = match algorithm.to_ascii_lowercase().as_str() {
                "sha256" => Hash::Sha256,
                "sha384" => Hash::Sha384,
                "sha512" => Hash::Sha512,
                _ => continue,
            };
            if !value.is_empty() {
                entries.push((hash, normalized_base64(value)));
            }
        }
        let strongest = entries.iter().map(|(hash, _)| *hash).max();
        Integrity {
            strongest,
            values: entries
                .into_iter()
                .filter(|(hash, _)| Some(*hash) == strongest)
                .map(|(_, value)| value)
                .collect(),
        }
    }

    /// Whether there is nothing to check: every body matches.
    pub fn is_empty(&self) -> bool {
        self.strongest.is_none()
    }

    /// Whether `body` matches (section 3.3.5): its digest by the
    /// strongest algorithm is one of the values.
    pub fn matches(&self, body: &[u8]) -> bool {
        let Some(hash) = self.strongest else {
            return true;
        };
        let actual = base64(&digest(hash, body));
        self.values.contains(&actual)
    }
}

/// `result`, the answer to a request whose metadata is `integrity`, held
/// to it (Fetch's main fetch step 22), whoever gave it: a body that does
/// not match, or one a script may not read, is a network error.
pub fn held(
    integrity: &str,
    result: Result<Response, NetworkError>,
) -> Result<Response, NetworkError> {
    let response = result?;
    let integrity = Integrity::parse(integrity);
    let refused = !integrity.is_empty()
        && (response.response_type == ResponseType::Opaque || !integrity.matches(&response.body));
    match refused {
        true => Err(NetworkError::Integrity),
        false => Ok(response),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strongest_algorithm_decides() {
        // "alert('Hello, world.');", SRI's own example.
        let body = b"alert('Hello, world.');";
        let sha384 = "sha384-H8BRh8j48O9oYatfu5AZzq6A9RINhZO5H16dQZngK7T62em8MUt1FLm52t+eX6xO";
        assert!(Integrity::parse(sha384).matches(body));
        assert!(!Integrity::parse(sha384).matches(b"alert(1)"));
        // A wrong weaker hash beside a right stronger one: the stronger.
        let both = format!("sha256-AAAA {sha384}?opt");
        assert!(Integrity::parse(&both).matches(body));
        // A wrong stronger hash fails, a right weaker one aside.
        let wrong =
            "sha512-AAAA sha384-H8BRh8j48O9oYatfu5AZzq6A9RINhZO5H16dQZngK7T62em8MUt1FLm52t+eX6xO";
        assert!(!Integrity::parse(wrong).matches(body));
        // Nothing to check: unknown algorithms, empty values, nothing.
        for empty in ["", "md5-abc", "sha256-", "  "] {
            assert!(Integrity::parse(empty).is_empty(), "{empty:?}");
            assert!(Integrity::parse(empty).matches(b"anything"));
        }
        // base64url is taken.
        let url = "sha384-H8BRh8j48O9oYatfu5AZzq6A9RINhZO5H16dQZngK7T62em8MUt1FLm52t-eX6xO";
        assert!(Integrity::parse(url).matches(body));
    }

    #[test]
    fn an_answer_is_held_to_its_requests_metadata() {
        let answer = |response_type| {
            let url = crate::Url::parse("blob:https://a.example/1").expect("a URL");
            let request = crate::Request::get(url, crate::Destination::Script);
            let mut response =
                crate::fetch::blob(&request, Some((b"alert(1)", "text/javascript")))?;
            response.response_type = response_type;
            Ok(response)
        };
        let right = format!("sha256-{}", base64(&digest(Hash::Sha256, b"alert(1)")));
        let wrong = format!("sha256-{}", base64(&digest(Hash::Sha256, b"alert(2)")));
        for kind in [ResponseType::Basic, ResponseType::Cors] {
            assert!(held(&right, answer(kind)).is_ok(), "{kind:?}");
            assert_eq!(
                held(&wrong, answer(kind)).err(),
                Some(NetworkError::Integrity)
            );
        }
        // One no script may read is refused before its bytes are looked
        // at: the right metadata and a wrong one end alike.
        for metadata in [&right, &wrong] {
            let refused = held(metadata, answer(ResponseType::Opaque)).err();
            assert_eq!(refused, Some(NetworkError::Integrity), "{metadata}");
        }
        // Nothing to hold it to: as it came, whatever its type.
        for metadata in ["", "md5-x", "sha256-"] {
            for kind in [
                ResponseType::Basic,
                ResponseType::Cors,
                ResponseType::Opaque,
            ] {
                let body = held(metadata, answer(kind)).map(|answer| answer.body);
                assert_eq!(
                    body.as_deref(),
                    Ok(&b"alert(1)"[..]),
                    "{metadata:?} {kind:?}"
                );
            }
        }
    }
}

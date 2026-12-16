//! Validation of resource names before they go into a URL path.
//!
//! A name can come from a server reply or from storage. A name with `..`, `?` or `%` could send
//! an authorized `DELETE` to a different resource.

use crate::error::ProviderError;

const MAX_NAME: usize = 512;

fn segment(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && text != "."
        && text != ".."
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
}

/// `runtimes/{id}`.
pub(crate) fn runtime_name(name: &str) -> Result<&str, ProviderError> {
    match name.strip_prefix("runtimes/") {
        Some(id) if segment(id) => Ok(name),
        _ => Err(ProviderError::InvalidArgument("runtime name")),
    }
}

/// `operations/{segment}(/{segment})*`.
pub(crate) fn operation_name(name: &str) -> Result<&str, ProviderError> {
    match name.strip_prefix("operations/") {
        Some(rest) if name.len() <= MAX_NAME && rest.split('/').all(segment) => Ok(name),
        _ => Err(ProviderError::InvalidArgument("operation name")),
    }
}

/// A runtime ID that Cockpit chooses: `uc-` and 32 lowercase hexadecimal digits.
pub(crate) fn runtime_id(id: &str) -> Result<&str, ProviderError> {
    match id.strip_prefix("uc-") {
        Some(hex)
            if hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Ok(id)
        }
        _ => Err(ProviderError::InvalidArgument("runtime ID")),
    }
}

/// A Google Cloud project ID.
pub(crate) fn project_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (6..=30).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[bytes.len() - 1] != b'-'
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_leave_their_collection() {
        assert!(runtime_name("runtimes/uc-0123").is_ok());
        assert!(operation_name("operations/a/b.c").is_ok());
        for bad in [
            "runtimes/",
            "runtimes/..",
            "runtimes/a/b",
            "runtimes/a?allowMissing=true",
            "runtimes/%2e%2e",
            "other/a",
        ] {
            assert!(runtime_name(bad).is_err(), "{bad}");
        }
        for bad in [
            "operations/",
            "operations/../x",
            "operations/a//b",
            "operations/a:wait",
        ] {
            assert!(operation_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn runtime_ids_and_projects_have_a_fixed_form() {
        assert!(runtime_id(&format!("uc-{}", "a1".repeat(16))).is_ok());
        for bad in [
            "uc-".to_string(),
            format!("uc-{}", "A1".repeat(16)),
            format!("uc-{}", "a".repeat(31)),
            "a".repeat(35),
        ] {
            assert!(runtime_id(&bad).is_err(), "{bad}");
        }
        assert!(project_id("research-lab"));
        for bad in [
            "",
            "abc",
            "Research-lab",
            "research-lab-",
            "1research",
            "a b c d e",
        ] {
            assert!(!project_id(bad), "{bad}");
        }
    }
}
